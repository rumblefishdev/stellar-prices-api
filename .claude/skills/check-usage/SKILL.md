---
name: check-usage
description: Check how many API requests a prices-api user made, per day, by their Discord id — read from AWS API Gateway usage plans on production. Use when asked e.g. "ile requestów zrobił user <id>", "sprawdź zużycie API", "usage użytkownika X", "how much has user X used the API", "is user X near their quota".
argument-hint: '<discord-id> [start YYYY-MM-DD] [end YYYY-MM-DD] [profile=<aws-profile>]'
metadata:
  internal: true
---

# /check-usage — API request usage of a user

Read-only. Reports, for each `discord-<id>-key` record of the user, the plan
it is on, the total requests in a window and every day with traffic.

## Inputs

- **Discord id** (snowflake, 17–20 digits). A username or e-mail is not
  enough; ask for the id.
- **Window**: optional `start` / `end` dates (`YYYY-MM-DD`, UTC, both
  inclusive). Default: the 30 days ending today. Translate "last week",
  "this month" etc. into dates yourself and say which you used.
- **AWS profile**: resolved exactly as in the `change-plan` skill — the one
  given in the request, else `$AWS_PROFILE`, else run
  `aws configure list-profiles` and **ask** (never pick one yourself). A
  read-only profile is enough. On an expired SSO token, tell the developer to
  run `! aws sso login --profile <profile>` and stop.

## Run

The Bash tool keeps no variables between calls, so export in the same call:

```bash
export AWS_PROFILE=<profile> AWS_REGION=eu-central-1
.claude/skills/check-usage/usage.sh <discord-id> [start] [end]
```

The script checks the account is `750702271865` and stops otherwise. It never
reads key values.

## Reading the result

- `get-usage` returns one `[used, remaining]` pair per day, per key, for that
  key **on that plan**. The script sums `used` and lists non-zero days.
- **Usage belongs to a key on a plan.** A key that was created recently
  (a new sign-in, or a rework / "Replace my key") or moved between plans
  (`change-plan`) has no history from before that. Always report the key's
  `created` date next to the totals, so an empty result is not read as "the
  user never used the API" when it only means "this key is new".
- "no requests in the window" with an enabled key on a plan is a real zero,
  not an error.
- A key on no plan of our stage, or on two, is an anomaly: report it and
  point to the `change-plan` skill / `docs/runbooks/manual-api-key-tier.md`.
- No `discord-<id>-key` record: the user never signed in to the portal.

## Rules

- Read-only. Never run anything that changes keys or plans from this skill.
- Never `--include-value(s)` and never `get-usage-plan-keys` (it returns
  plaintext key values).
- Set the profile only with a separate `export AWS_PROFILE=…` (see the
  `change-plan` skill's rules for why).
