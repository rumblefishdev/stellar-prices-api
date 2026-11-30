//! Completing an `action=issue` round-trip (task 0189).
//!
//! The callback arrives here holding a **fresh** Discord token — the
//! eligibility proof ADR 0010 §8 requires. This module asks Discord, right
//! now, whether the token's owner is a member of the Stellar guild and whether
//! their account is old enough, and only then hands off to the issue path
//! (`super::super::keys::issue_for`). Nothing is remembered: the next issue or
//! rework proves itself again.
//!
//! # Every outcome is a redirect, and every redirect target is a literal
//!
//! The visitor is mid-navigation (Discord sent them here), so the answer is a
//! `303` back to the portal. **Six of the eight are verdicts** — the outcomes
//! of a completed eligibility check, and the only ones this module produces:
//!
//! | query | meaning |
//! | --- | --- |
//! | `?issue=ok` | the key exists and is on the plan — the page reveals it |
//! | `?issue=not_member` | Discord confirmed no such membership (its own 10007/10004) |
//! | `?issue=pending_rules` | on the server, rules not accepted (Membership Screening, `pending: true`) — the remedy is a click on Discord, not an invite (task 0254) |
//! | `?issue=too_young&wait_secs=N` | account below the threshold; `N` is the wait, so the page's copy follows the operator's setting |
//! | `?issue=unknown` | membership could **not** be verified (throttle, outage, absent `pending`, unreadable parameter, or Discord failing the exchange or the identity read) — refused without accusation |
//! | `?issue=failed` | our key service could not produce a key — the control plane refused, or issuance is not wired on this deployment. Never a statement about the visitor |
//! | `?issue=capped&next_eligible_at=YYYY-MM-DD` | eligible, but the visitor revoked their key inside this quota period (task 0191); a new one is issued from the date. Nothing was written |
//!
//! `unknown` and `failed` are separate on purpose: one says "Discord could not
//! vouch for you, try shortly", the other says "you are fine, our key service
//! was not". Collapsing them would render an AWS incident as a doubt about the
//! visitor's membership.
//!
//! The other two — [`ISSUE_CANCELLED_QUERY`] and [`ISSUE_DENIED_QUERY`] — are
//! **not** verdicts: they are what happens when the round-trip ends before a
//! check can run. `cancelled` belongs to the callback alone; `denied` is
//! raised both there (Discord's own `invalid_scope` and friends) and here, by
//! [`refuse_issue_discord`], when the token response comes back with a scope
//! set our registration should never have granted. Both literals live in this
//! module so that every `?issue=` value is declared in one place. See their
//! own documentation for why they are two and not one.
//!
//! # Nothing on this path answers with an error page
//!
//! Every exit from the moment the callback knows it is completing an issue —
//! a refused exchange, a Discord outage, an unreadable parameter, a spent
//! budget, a control plane that will not create — is a `303` to one of the
//! literals above. The sign-in arm's `502 discord_unavailable` is deliberately
//! *not* reachable from here: the visitor is mid-navigation from a link on
//! their own dashboard, and a JSON body would strand them on an API URL with
//! nothing to read and nothing to press.
//!
//! The **key value never rides in a `Location`** — after `?issue=ok` the page
//! calls the reveal route, which is read-only and session-authorized.
//!
//! # The session is refreshed on every outcome past identity
//!
//! Identity was just proven, so even a refused visitor leaves signed in — a
//! non-member still legitimately holds reveal and usage (the epic's non-goal:
//! leaving the guild never forfeits an existing key). If a session for a
//! *different* account was present, the fresh identity simply replaces it —
//! the same rule the sign-in arm applies, so the key issued and the session
//! shown can never disagree about who the visitor is.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::response::Response;

use super::super::eligibility::{self, Eligibility, EligibilitySettings};
use super::super::keys::gateway::ISSUED_BY_PORTAL;
use super::super::keys::{self, IssueOutcome};
use super::super::usage::UsageCache;
#[cfg(test)]
use super::PORTAL_HOME;
use super::discord::{self, AccessToken, MemberLookup};
use super::secret::OauthSecret;
use super::session::{self, Session};
use super::state_token;
use super::{AuthState, cookies, redirect};
use crate::portal::keys::gateway::Gateway;
use crate::portal::sources::{Loaded, PortalSources};

/// See the module table. Literals, like `?signin=…` — the dynamic one is
/// [`too_young_query`], whose only variable part is a `u64` rendered in
/// decimal, so no request-derived byte can reach a `Location` header.
pub(super) const ISSUE_OK_QUERY: &str = "?issue=ok";
pub(super) const ISSUE_NOT_MEMBER_QUERY: &str = "?issue=not_member";
pub(super) const ISSUE_PENDING_RULES_QUERY: &str = "?issue=pending_rules";
pub(super) const ISSUE_UNKNOWN_QUERY: &str = "?issue=unknown";
pub(super) const ISSUE_FAILED_QUERY: &str = "?issue=failed";

/// The round-trip ended at Discord, before any check could run.
///
/// These two are **not** a seventh and eighth verdict. The six above are the
/// outcomes of a *completed* eligibility check; these are what happens when
/// the visitor never reaches one, and sign-in has had exactly this pair since
/// task 0186 (`?signin=cancelled` / `?signin=failed`). Issue had neither, so
/// its callback borrowed sign-in's — and those banners render only in the
/// signed-out branch, which an issue round-trip has by definition left. A
/// visitor who pressed "Get my API key" and changed their mind at Discord
/// came back to an unchanged dashboard with nothing said at all.
///
/// Kept apart from each other for the reason `failed` and `unknown` are kept
/// apart: "you changed your mind" and "our registration is wrong" are not the
/// same event and do not belong to the same person.
pub(super) const ISSUE_CANCELLED_QUERY: &str = "?issue=cancelled";
pub(super) const ISSUE_DENIED_QUERY: &str = "?issue=denied";

/// The first parameterised landing state: how long until the account clears
/// the threshold. Digits only, by type.
pub(super) fn too_young_query(wait_secs: u64) -> String {
    format!("?issue=too_young&wait_secs={wait_secs}")
}

/// The second (task 0191): when a revoked key's replacement can be issued.
/// `next_eligible_date` is `keys::cap`'s `YYYY-MM-DD` — digits and dashes by
/// construction from a `NaiveDate`, asserted here because it reaches a
/// `Location` header.
pub(super) fn capped_query(next_eligible_date: &str) -> String {
    debug_assert!(
        next_eligible_date
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'-')
    );
    format!("?issue=capped&next_eligible_at={next_eligible_date}")
}

/// Refuse to *start* an issue round-trip on a deployment that cannot finish
/// one — no OAuth credentials, no control plane, or no eligibility parameters.
///
/// A redirect, not the `503 keys_unconfigured` envelope this used to answer.
/// `/auth/login?action=issue` is reached by a top-level navigation from a link
/// on the dashboard, so a JSON body is a dead end: the visitor is left on an
/// API URL, with no page, no wording and nothing to click. `?issue=failed` is
/// the state that already means "your eligibility is not the problem, our key
/// service is" — which is exactly true here, and true *before* any check ran,
/// which is why that state's copy does not claim eligibility passed.
///
/// Loud in CloudWatch, because this is a deployment fault: the production
/// load yields all three sources or fails, and a failed load never reaches
/// here — `login` lands it on `?issue=failed` itself, after `get`'s one
/// `portal sources failed to load` line (review WR-04). So this line means a
/// partial fixture, or a state the load did not catch.
pub(super) fn refuse_issue_start(
    home: &str,
    oauth: bool,
    gateway: bool,
    settings: bool,
) -> Response {
    tracing::error!(
        oauth,
        gateway,
        settings,
        "an issue round-trip was started on a deployment that cannot complete one"
    );
    redirect(&format!("{home}{ISSUE_FAILED_QUERY}"), Vec::new())
}

/// Land a Discord failure that happened on an `action=issue` round-trip.
///
/// The sign-in arm answers these with `refuse_discord`'s `502` — a JSON
/// envelope worded "could not complete **sign-in**". On an issue round-trip
/// that is wrong twice over: the visitor pressed "get my API key" rather than
/// "sign in", and they are mid-navigation, so what they receive is a bare JSON
/// page with no link back rather than the dashboard state this module's whole
/// design is built around.
///
/// Which landing depends on whose fault the failure is, the same split
/// `unknown` and `denied` already carry elsewhere in this module:
///
/// - [`discord::DiscordError::UnexpectedScope`] is **our Developer Portal
///   registration drifting** from `discord::SCOPE` — the same fault Discord
///   reports as `invalid_scope` at the authorize step, which
///   `refuse_oauth_error` already lands on `?issue=denied`. One fault, one
///   landing, whichever half of the exchange notices it. "Try again shortly"
///   would be a lie: no amount of waiting fixes a registration.
/// - Everything else — unreachable, a non-2xx, an undecodable body — is
///   Discord not answering, which is precisely `?issue=unknown`: refuse
///   without saying anything about the visitor's membership.
pub(super) fn refuse_issue_discord(
    home: &str,
    stage: &str,
    error: discord::DiscordError,
    drop_pending: String,
) -> Response {
    let query = match error {
        discord::DiscordError::UnexpectedScope { .. } => ISSUE_DENIED_QUERY,
        _ => ISSUE_UNKNOWN_QUERY,
    };
    tracing::warn!(
        stage,
        error = %error,
        landing = query,
        "portal issue round-trip could not complete with Discord"
    );
    redirect(&format!("{home}{query}"), vec![drop_pending])
}

/// The whole callback's I/O budget, measured from the moment the request
/// arrived — **not** from the moment this module takes over.
///
/// `keys::RECONCILE_DEADLINE` is 10s and was sized for 0187, where the
/// reconciliation was essentially the entire request: "10s leaves the handler
/// ~5s of the function's budget". This path puts four more network calls in
/// front of it — the token exchange (4s), two Parameters and Secrets reads
/// (2s, **joined**, so they cost one wait and not two) and two Discord reads
/// (4s each) — so reusing that constant unchanged would let the worst case
/// reach ~24s against `apiHandler.timeoutSeconds` of **15**. The
/// `discord::REQUEST_TIMEOUT` docblock carries the sum that has to keep
/// holding — `4 + 2 + 4 + 4 = 14s` — and `budget_arithmetic_fits_the_lambda`
/// below pins it, so raising a term here fails a test rather than a visitor. Lambda would kill the invocation
/// with no response at all: the visitor gets API Gateway's bare `502` instead
/// of the designed `?issue=failed` redirect, an `Errors` datapoint is
/// recorded, and a key may exist that was never attached — precisely the
/// failure mode 0186's F7 and 0187's R1 both removed.
///
/// 12s of a 15s function leaves ~3s to serialize a redirect and for the
/// runtime to send it. The reconciler gets whatever survives; see
/// [`RECONCILE_FLOOR`] for what happens when that is not enough.
const ISSUE_BUDGET: Duration = Duration::from_secs(12);

/// How much of the token exchange's [`discord::REQUEST_TIMEOUT`] a lazy load
/// of the portal's sources may spend (task 0311), measured from arrival like
/// [`ISSUE_BUDGET`].
///
/// The sources load on the first portal request an execution environment
/// sees, and the callback can be that request: login and callback often land
/// on different environments. The arithmetic on `discord::REQUEST_TIMEOUT`
/// already spends 14 s of the 15 s invocation on the exchange, the parameter
/// reads and two Discord reads, leaving 1 s for the redirect and the runtime.
/// So the load does not get a term of its own: it comes OUT of the exchange,
/// which is given `REQUEST_TIMEOUT` minus the time already spent (review
/// WR-03). Load plus exchange stay 4 s, the sum stays 14 s, the margin 1 s.
///
/// Two seconds, not the 500 ms it first was: under the SSM slowness this
/// task exists for, a successful load (five reads, credentials, a retry)
/// routinely passes half a second, and every callback on a fresh environment
/// then failed. Past two seconds the exchange would get less than two, and a
/// callback lands on a retryable failure BEFORE the exchange instead. The
/// next attempt finds the sources loaded only if it reaches this execution
/// environment. `budget_arithmetic_fits_the_lambda` pins all of it.
pub(super) const SOURCES_ALLOWANCE: Duration = Duration::from_secs(2);

/// The least time worth starting a reconciliation with.
///
/// A reconciliation needs at least a list, and then either an adoption (one
/// more read) or a create and an attach. Beginning one with less than this
/// cannot end in a key at all, and starting control-plane writes that the
/// invocation will be killed part-way through is how an unattached orphan is
/// made. Below this the path lands on `?issue=failed` — which is the honest
/// answer: eligibility passed, our key service did not have time.
///
/// **Deliberately below [`keys::CREATE_FLOOR`] (4s), not an oversight.**
/// Between the two only an *adoption* can end in a key: `attempt` refuses to
/// start a create with less than `CREATE_FLOOR` left, because a create cut
/// off by the deadline leaves an enabled, unattached key its owner is shown
/// as one that answers `403`. Raising this floor to `CREATE_FLOOR + a list`
/// would save one `GetApiKeys` on a doomed first press and would cost every
/// returning press its recovery — a key already created by a previous
/// invocation is adopted in two reads, well inside 2s. The static assertion
/// below is what fails if the ordering is ever inverted by accident.
const RECONCILE_FLOOR: Duration = Duration::from_secs(2);

const _: () = assert!(
    RECONCILE_FLOOR.as_millis() <= keys::CREATE_FLOOR.as_millis(),
    "RECONCILE_FLOOR above CREATE_FLOOR would refuse adoptions that fit;      see the note on RECONCILE_FLOOR"
);

/// Everything the issue arm needs beyond what sign-in already carries.
///
/// The control-plane client and the eligibility settings live in `sources`,
/// the same lazily loaded cell `AuthState` holds (see `crate::portal::sources`).
/// Read only after the handler's own `AuthState` read succeeded, so in
/// production it is already loaded and answers at once; a fixture with
/// neither is "unwired", which every caller already refuses in its own words.
#[derive(Clone)]
pub struct IssueDeps {
    sources: PortalSources,
    pub(super) usage_cache: Option<UsageCache>,
    /// The same wall-clock ceiling 0187's handler put on the reconciliation.
    pub(super) deadline: Duration,
}

impl Default for IssueDeps {
    fn default() -> Self {
        Self {
            sources: PortalSources::ready(Loaded::default()),
            usage_cache: None,
            deadline: keys::RECONCILE_DEADLINE,
        }
    }
}

impl IssueDeps {
    pub fn new(
        gateway: Option<Gateway>,
        usage_cache: Option<UsageCache>,
        settings: Option<EligibilitySettings>,
    ) -> Self {
        Self {
            sources: PortalSources::ready(Loaded {
                gateway: gateway.map(Arc::new),
                settings: settings.map(Arc::new),
                ..Loaded::default()
            }),
            usage_cache,
            deadline: keys::RECONCILE_DEADLINE,
        }
    }

    /// Read the client and the settings from `sources` instead of the
    /// constructor's arguments — how `portal::apply` shares one cell.
    pub(crate) fn with_sources(mut self, sources: PortalSources) -> Self {
        self.sources = sources;
        self
    }

    /// The loaded sources, or none. Called only after the caller's own
    /// `AuthState` read succeeded, which in production is this same cell.
    pub(super) async fn loaded(&self) -> Loaded {
        self.sources.get().await.cloned().unwrap_or_default()
    }

    /// Shorten the deadline for tests — compiled out of the Lambda for the
    /// reason `KeysState::with_deadline` is: a deployed build must contain no
    /// way to set this to something that lets a slow control plane outlive
    /// the invocation.
    #[cfg(not(feature = "lambda"))]
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }
}

/// Whether an issue round-trip could complete with these sources.
pub(super) fn is_wired(loaded: &Loaded) -> bool {
    loaded.gateway.is_some() && loaded.settings.is_some()
}

/// Finish an `action=issue` callback: check, then issue, then land.
///
/// Runs after `state` verification, the code exchange and the granted-scope
/// check — `token` is the fresh, scope-verified token those produced. The
/// order below is load-bearing: the membership call borrows the token, the
/// identity read consumes it, and everything after holds no token at all.
///
/// `started` is stamped when the **request** arrived, not when this function
/// did: the exchange that ran before it spent from the same Lambda budget, so
/// a clock started here would not see the largest single call on the path.
/// See [`ISSUE_BUDGET`].
pub(super) async fn complete_issue(
    state: &AuthState,
    oauth: &OauthSecret,
    token: AccessToken,
    drop_pending: String,
    started: Instant,
) -> Response {
    let home = state.home.as_ref();
    // Resolve the two operator knobs first — per action, so an SSM change is
    // honoured without a redeploy. Failure is `unknown`, not a 5xx: the
    // visitor is mid-navigation, the fault is ours, and "could not verify"
    // is the honest refusal that does not accuse them of anything.
    let wiring = state.issue.loaded().await;
    let verified = match wiring.settings.as_deref() {
        None => {
            // `login` refuses `action=issue` on an unwired deployment, so
            // arriving here means the deployment changed under an in-flight
            // round-trip. Log it as ours; tell the visitor to retry.
            tracing::error!("an issue callback arrived with no eligibility settings wired");
            None
        }
        // Joined, as the sign-in path joins them (`auth/mod.rs`): read one
        // after the other they cost two `PARAMETER_TIMEOUT`s in the worst
        // case, and that is the 2s that put this callback at 16s against the
        // 15s invocation — the Lambda killed, a bare API Gateway 502, and
        // possibly a key created and never attached.
        Some(settings) => {
            match tokio::join!(settings.guild_id(), settings.min_account_age_minutes()) {
                (Ok(guild_id), Ok(min_age)) => Some((guild_id, min_age)),
                (guild, age) => {
                    for error in [guild.err(), age.err()].into_iter().flatten() {
                        tracing::error!(
                            error = %error,
                            "eligibility parameters could not be read; refusing without accusation"
                        );
                    }
                    None
                }
            }
        }
    };

    // The membership call BORROWS the token; the identity read then consumes
    // it. Asked in this order so that one round-trip serves both questions —
    // Discord does not re-prompt for consent on repeat authorisation, so this
    // whole detour cost the visitor a redirect, not a login.
    let member = match &verified {
        Some((guild_id, _)) => {
            let looked_up =
                discord::guild_member(&state.http, &state.endpoints, &token, guild_id).await;
            if let MemberLookup::NotMember { code: 10_004 } = looked_up {
                // "Unknown Guild" is far more likely to be OUR mis-seeded
                // parameter than the visitor's standing. Still rendered as
                // the spec says (0180 item 1 will settle the real shape),
                // but loud in CloudWatch so a config fault is visible on the
                // first refusal rather than after a support thread.
                tracing::warn!(
                    guild_id = %guild_id,
                    "membership check answered Unknown Guild (10004) — \
                     is the discord-guild-id parameter right?"
                );
            }
            Some(looked_up)
        }
        None => None,
    };

    let user = match discord::current_user(&state.http, &state.endpoints, token).await {
        Ok(user) => user,
        // No identity, no session, no verdict — but still a landing the page
        // can render rather than the sign-in arm's `502`: this visitor asked
        // for a key, and "we could not verify" is the honest thing to tell
        // someone whose Discord went quiet mid-check.
        Err(error) => return refuse_issue_discord(home, "identity read", error, drop_pending),
    };

    // Identity is proven: from here on every outcome carries a fresh session,
    // replacing whatever was there. See the module docs.
    let session = Session::issue(&user.id, &user.username, state_token::now_secs());
    let session_cookie = cookies::set(
        cookies::SESSION_COOKIE,
        &session.encode(&oauth.signing_key),
        cookies::SESSION_PATH,
        session::SESSION_TTL_SECS,
    );
    let land = |query: &str| {
        redirect(
            &format!("{home}{query}"),
            vec![drop_pending.clone(), session_cookie.clone()],
        )
    };

    let verdict = match (&verified, &member) {
        (Some((_, min_age)), Some(member)) => {
            eligibility::decide(member, &user.id, *min_age, eligibility::now_ms())
        }
        // Parameters unreadable — the membership question was never asked.
        _ => Eligibility::Unknown,
    };

    match verdict {
        Eligibility::NotMember => {
            tracing::info!(outcome = "not_member", "portal issue refused");
            land(ISSUE_NOT_MEMBER_QUERY)
        }
        Eligibility::PendingScreening => {
            tracing::info!(outcome = "pending_rules", "portal issue refused");
            land(ISSUE_PENDING_RULES_QUERY)
        }
        Eligibility::TooYoung { wait_secs } => {
            tracing::info!(outcome = "too_young", wait_secs, "portal issue refused");
            land(&too_young_query(wait_secs))
        }
        Eligibility::Unknown => {
            // The load-bearing warns (which check could not answer, and why)
            // fired where the answer was known; this line is the one that
            // says what the visitor was told.
            tracing::info!(
                outcome = "unknown",
                "portal issue refused without accusation"
            );
            land(ISSUE_UNKNOWN_QUERY)
        }
        Eligibility::Eligible => match issue(state, &user.id, started).await {
            // An explicit press lands on the welcome whether the key was
            // minted or adopted — the visitor asked for a key and has one.
            Issued { .. } => land(ISSUE_OK_QUERY),
            Capped { next_eligible_date } => land(&capped_query(&next_eligible_date)),
            Failed => land(ISSUE_FAILED_QUERY),
            Unwired => {
                tracing::error!("an eligible issue callback arrived with no control plane wired");
                land(ISSUE_FAILED_QUERY)
            }
        },
    }
}

/// What [`issue`] settled on — [`IssueOutcome`] plus the one case that is the
/// deployment's fault rather than the reconciler's, so each caller can land
/// it in its own words.
pub(super) enum Landing {
    Issued {
        created: bool,
    },
    Capped {
        next_eligible_date: String,
    },
    Failed,
    /// No control plane wired. Nothing was attempted.
    Unwired,
}
use Landing::*;

/// Run the reconciler for `user_id` inside what is left of the invocation.
///
/// The shared half of two callbacks: the explicit `action=issue` press
/// ([`complete_issue`]) and, since 2026-08-26, the sign-in round-trip
/// ([`after_sign_in`]). What each does with the answer differs; what it costs
/// and how it is bounded does not, and it lives once.
///
/// `started` is stamped when the **request** arrived — see [`ISSUE_BUDGET`].
async fn issue(state: &AuthState, user_id: &str, started: Instant) -> Landing {
    let wiring = state.issue.loaded().await;
    let Some(gateway) = wiring.gateway.as_deref() else {
        return Unwired;
    };

    // What is left of the invocation, not a constant. Everything before this
    // — the exchange, both parameter reads, both Discord reads — has already
    // been paid for out of the same budget.
    let remaining = ISSUE_BUDGET.saturating_sub(started.elapsed());
    if remaining < RECONCILE_FLOOR {
        tracing::error!(
            remaining_ms = remaining.as_millis() as u64,
            "eligibility passed but the invocation's budget is spent; \
             refusing to start a reconciliation that cannot finish"
        );
        return Failed;
    }
    // `min`, so the configured deadline stays an upper bound and the
    // `with_deadline` test seam keeps working.
    let deadline = remaining.min(state.issue.deadline);

    match keys::issue_for(gateway, user_id, deadline, ISSUED_BY_PORTAL).await {
        IssueOutcome::Issued { created, .. } => {
            // A key now exists, so a cached "no key" on the usage route is
            // false — same eviction the reveal performs, for the page this
            // redirect is about to land on.
            if let Some(cache) = &state.issue.usage_cache {
                cache.invalidate_no_key(user_id);
            }
            Issued { created }
        }
        IssueOutcome::Capped {
            next_eligible_date, ..
        } => Capped { next_eligible_date },
        IssueOutcome::Failed => Failed,
    }
}

/// The key half of a **sign-in** callback (Adam, 2026-08-26): the landing
/// query for a visitor who has just proved membership and identity.
///
/// **Why sign-in issues at all.** Task 0193's first acceptance criterion is
/// "first sign-in lands on the dashboard with the key visible and copyable;
/// returning shows the same key". Until this, sign-in proved identity and
/// stopped, and a first-timer met an empty dashboard with a button that ran
/// the whole round-trip again. This is that second round-trip folded into the
/// first, with two differences from an explicit press, both about what the
/// visitor is TOLD:
///
/// - An adopted key lands on the plain dashboard, not the welcome. `?issue=ok`
///   says "Your API Key is ready · Just issued", which is false of a key that
///   has existed for months; the dashboard's own reveal shows it.
/// - A revoked key lands plain too. The explicit press lands `?issue=capped`
///   because it is answering a request for a new key; a sign-in made no such
///   request, and the dashboard's `GET /key` renders the revoked card, which
///   is the screen for that account. And once the period has rolled the
///   reconciler simply mints one — which is exactly what that card's footer
///   promises ("sign in again to receive a new key automatically").
///
/// **Age is checked here, not at sign-in's gate.** Membership was proved
/// before the session was written (a non-member gets no session); a too-young
/// account IS signed in and lands `?issue=too_young`, because an account old
/// enough once is old enough forever and it is entitled to read the dashboard
/// while it waits. What it must not do is reach the reconciler: `issue_for`
/// adopts without an age check, so skipping `decide` here would mint a key for
/// exactly the account the threshold exists to refuse.
///
/// `Unwired` lands plain with an error line rather than `?issue=failed`: the
/// session is the sign-in's deliverable and it exists; the dashboard's own
/// issue control reaches `refuse_issue_start`, which reports the fault to the
/// visitor in the state that means "our key service, not you".
///
/// **`Failed` lands plain too** — the sign-in made no request for a key, and
/// `?issue=failed` on a returning member's dashboard sits next to the working
/// key `GET /key` reveals a moment later: a banner saying our key service
/// failed, over a key it plainly did not fail to keep. On a cold start the
/// budget can already be spent by the exchange, the parameter reads and two
/// Discord calls, which made this the common case, not the corner. A visitor
/// with no key meets the no-key dashboard, whose issue control runs the
/// explicit round-trip and reports its own `failed` when it earns one.
///
/// `min_age_minutes` is `None` when the parameter could not be read at
/// sign-in: the session still exists, but without the threshold there is no
/// safe verdict on age, so no key is issued and the landing is plain.
pub(super) async fn after_sign_in(
    state: &AuthState,
    member: &MemberLookup,
    user_id: &str,
    min_age_minutes: Option<u64>,
    started: Instant,
) -> String {
    let Some(min_age_minutes) = min_age_minutes else {
        tracing::warn!(
            "sign-in has no account-age threshold to check against; landing without a key"
        );
        return String::new();
    };
    match eligibility::decide(member, user_id, min_age_minutes, eligibility::now_ms()) {
        Eligibility::TooYoung { wait_secs } => {
            tracing::info!(outcome = "too_young", wait_secs, "sign-in issued no key");
            too_young_query(wait_secs)
        }
        // Membership was decided before the session was written; `decide`
        // re-derives the same answer from the same `MemberLookup`, so these
        // three arms are unreachable. Land plain rather than panic — the
        // dashboard's issue control will re-ask and land the real verdict.
        Eligibility::NotMember | Eligibility::PendingScreening | Eligibility::Unknown => {
            tracing::warn!("sign-in passed membership but `decide` did not; landing without a key");
            String::new()
        }
        Eligibility::Eligible => match issue(state, user_id, started).await {
            Issued { created: true } => ISSUE_OK_QUERY.to_string(),
            Issued { created: false } => String::new(),
            Capped { .. } => String::new(),
            Failed => {
                tracing::warn!("sign-in could not issue or adopt a key; landing without one");
                String::new()
            }
            Unwired => {
                tracing::error!(
                    "a sign-in callback arrived with no control plane wired; no key issued"
                );
                String::new()
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The slow-but-not-failing worst case of both callbacks — the token
    /// exchange, the two parameter reads (joined, so one wait), the
    /// membership read and the identity read — has to finish inside the
    /// invocation timeout, or Lambda kills it and the browser gets API
    /// Gateway's bare `502` in place of every screen this module lands on.
    /// The 15 is the portal's own budget, stricter than `apiHandler.timeoutSeconds` (29 s since task 0356, for the paid routes' settlement);
    /// raise a constant, or add a call, and this is what fails first.
    ///
    /// Since task 0311 a lazy load of the portal's sources can precede all of
    /// it. It adds no term: it is paid out of the exchange's own
    /// `REQUEST_TIMEOUT` (the callback passes the exchange what is left), and
    /// past [`SOURCES_ALLOWANCE`] the callback lands before the exchange. A
    /// load that fails outright is followed only by a redirect, so the whole
    /// `sources::LOAD_BUDGET` has to fit too.
    ///
    /// Pinned with the margin, not only `< 15 s` (review WR-03): the redirect
    /// has to be serialised and sent, and the runtime has overhead of its
    /// own, after the last timeout expires.
    #[test]
    fn budget_arithmetic_fits_the_lambda() {
        const LAMBDA_TIMEOUT: Duration = Duration::from_secs(15);
        const REDIRECT_MARGIN: Duration = Duration::from_secs(1);
        // Load + exchange, then the parameter reads, membership and identity.
        let worst = discord::REQUEST_TIMEOUT
            + crate::portal::eligibility::PARAMETER_TIMEOUT
            + discord::REQUEST_TIMEOUT * 2;
        assert!(
            worst + REDIRECT_MARGIN <= LAMBDA_TIMEOUT,
            "worst case {worst:?} leaves less than {REDIRECT_MARGIN:?} of {LAMBDA_TIMEOUT:?}"
        );
        // The allowance leaves the exchange a real timeout: at least half.
        assert!(
            discord::REQUEST_TIMEOUT.saturating_sub(SOURCES_ALLOWANCE)
                >= discord::REQUEST_TIMEOUT / 2
        );
        // And the reconciler's share is measured from arrival, so it cannot
        // extend the callback past the same line.
        assert!(ISSUE_BUDGET + REDIRECT_MARGIN <= LAMBDA_TIMEOUT);
        assert!(crate::portal::sources::LOAD_BUDGET + REDIRECT_MARGIN <= LAMBDA_TIMEOUT);
    }

    /// Every landing state is a distinct literal under the portal home,
    /// like `?signin=…` — extending `the_only_redirect_targets_are_the_portal
    /// _itself` to the issue flow.
    #[test]
    fn the_issue_landing_states_are_distinct_portal_literals() {
        let fixed = [
            ISSUE_OK_QUERY,
            ISSUE_NOT_MEMBER_QUERY,
            ISSUE_PENDING_RULES_QUERY,
            ISSUE_UNKNOWN_QUERY,
            ISSUE_FAILED_QUERY,
            // Pre-check landings. Distinct from each other and from every
            // verdict above — a cancelled press must never read as a refusal.
            ISSUE_CANCELLED_QUERY,
            ISSUE_DENIED_QUERY,
        ];
        for (i, a) in fixed.iter().enumerate() {
            assert!(a.starts_with("?issue="));
            assert!(format!("{PORTAL_HOME}{a}").starts_with("/api/prices-api/?"));
            for b in &fixed[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    /// The one dynamic landing state renders a `u64` and nothing else — no
    /// request-derived byte can reach the `Location` header through it.
    /// The capped landing renders a bare date and nothing else.
    #[test]
    fn the_capped_query_carries_a_bare_date() {
        assert_eq!(
            capped_query("2026-09-01"),
            "?issue=capped&next_eligible_at=2026-09-01"
        );
    }

    #[test]
    fn the_too_young_query_is_digits_only() {
        assert_eq!(too_young_query(173), "?issue=too_young&wait_secs=173");
        let rendered = too_young_query(u64::MAX);
        let (prefix, value) = rendered.split_once("wait_secs=").unwrap();
        assert_eq!(prefix, "?issue=too_young&");
        assert!(value.bytes().all(|b| b.is_ascii_digit()));
    }

    #[tokio::test]
    async fn issue_deps_default_to_unwired_with_the_production_deadline() {
        let deps = IssueDeps::default();
        assert!(!is_wired(&deps.loaded().await));
        assert_eq!(deps.deadline, keys::RECONCILE_DEADLINE);
    }
}
