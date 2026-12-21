//! The committed allow-list (task 0100, decision D4).
//!
//! `allowlist.toml` next to `Cargo.toml` is compiled into the binary and parsed
//! once at cold start. An entry takes a contract out of the sweep's residual on
//! purpose; see the file header for the two entry kinds.

use serde::Deserialize;
use std::collections::HashSet;

/// The allow-list as checked in: `[[contract]]` and `[[wasm]]` entries.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AllowList {
    #[serde(default)]
    pub contract: Vec<ContractEntry>,
    #[serde(default)]
    pub wasm: Vec<WasmEntry>,
}

/// One contract, permanently allow-listed (routers, aggregators, non-AMM).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContractEntry {
    /// The contract's `C…` strkey.
    pub id: String,
    /// Informational only: the wasm hash seen when the entry was added. It
    /// does not widen the match to the whole family.
    #[serde(default)]
    pub wasm: Option<String>,
    pub reason: String,
    pub task: String,
}

/// A whole wasm family, allow-listed until `until` ships, or for good when
/// `not_a_venue` (task 0336).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WasmEntry {
    /// 64 lowercase hex characters.
    pub hash: String,
    pub reason: String,
    pub task: String,
    /// The task whose delivery removes this entry. Required (D4) unless
    /// `not_a_venue`.
    #[serde(default)]
    pub until: String,
    /// The family's code cannot be a market we price (a securities ledger,
    /// say), so no task will ever register it. Takes the place of `until`.
    #[serde(default)]
    pub not_a_venue: bool,
}

/// Why an allow-list was refused.
#[derive(Debug, thiserror::Error)]
pub enum AllowListError {
    #[error("allow-list is not valid TOML for the expected schema: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("allow-list entry refused: {0}")]
    Invalid(String),
}

fn require(who: &str, field: &str, value: &str) -> Result<(), AllowListError> {
    if value.trim().is_empty() {
        Err(AllowListError::Invalid(format!(
            "{who}: `{field}` is empty"
        )))
    } else {
        Ok(())
    }
}

/// Exactly 64 characters of `[0-9a-f]`.
fn is_wasm_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The allow-list compiled into the binary.
pub const EMBEDDED: &str = include_str!("../allowlist.toml");

impl AllowList {
    /// Parse an allow-list from TOML text and [`validate`](Self::validate) it.
    pub fn parse(src: &str) -> Result<Self, AllowListError> {
        let list: AllowList = toml::from_str(src)?;
        list.validate()?;
        Ok(list)
    }

    /// The allow-list compiled into the binary.
    pub fn embedded() -> Result<Self, AllowListError> {
        Self::parse(EMBEDDED)
    }

    /// Enforce the rules a list must meet before it may hide anything:
    /// - every entry has a non-empty `reason` and `task`;
    /// - every `[[wasm]]` entry has a non-empty `until` (D4: a permanent
    ///   family-wide ignore would hide the next pool of a real venue), or
    ///   `not_a_venue` and no `until` (task 0336);
    /// - every contract `id` is a valid `C…` strkey (an account key or a typo
    ///   would silently match nothing);
    /// - every hash, including a contract entry's informational `wasm`, is
    ///   exactly 64 lowercase hex characters (the SQL renders `lower(hex(…))`);
    /// - no contract id and no hash appears twice.
    ///
    /// Called by [`AllowList::parse`], so no unvalidated list reaches a sweep.
    pub fn validate(&self) -> Result<(), AllowListError> {
        let mut ids = HashSet::new();
        for e in &self.contract {
            let who = format!("[[contract]] {:?}", e.id);
            if stellar_strkey::Contract::from_string(&e.id).is_err() {
                return Err(AllowListError::Invalid(format!(
                    "{who}: id is not a valid contract (C…) strkey"
                )));
            }
            if let Some(w) = &e.wasm
                && !is_wasm_hash(w)
            {
                return Err(AllowListError::Invalid(format!(
                    "{who}: wasm {w:?} is not 64 lowercase hex characters"
                )));
            }
            require(&who, "reason", &e.reason)?;
            require(&who, "task", &e.task)?;
            if !ids.insert(e.id.as_str()) {
                return Err(AllowListError::Invalid(format!("{who}: duplicate id")));
            }
        }
        let mut hashes = HashSet::new();
        for e in &self.wasm {
            let who = format!("[[wasm]] {:?}", e.hash);
            if !is_wasm_hash(&e.hash) {
                return Err(AllowListError::Invalid(format!(
                    "{who}: hash is not 64 lowercase hex characters"
                )));
            }
            require(&who, "reason", &e.reason)?;
            require(&who, "task", &e.task)?;
            if !e.not_a_venue {
                require(&who, "until", &e.until)?;
            } else if !e.until.trim().is_empty() {
                return Err(AllowListError::Invalid(format!(
                    "{who}: `not_a_venue` and `until` are exclusive"
                )));
            }
            if !hashes.insert(e.hash.as_str()) {
                return Err(AllowListError::Invalid(format!("{who}: duplicate hash")));
            }
        }
        Ok(())
    }

    /// Entries no row matched, as `contract:<id>` / `wasm:<hash>`, in file
    /// order. Informational: a stale entry (especially an `until` entry after
    /// its task shipped) is a candidate for removal.
    pub fn unmatched_entries(&self, rows: &[crate::sweep::SweepRow]) -> Vec<String> {
        let hit: HashSet<String> = rows
            .iter()
            .filter_map(|r| self.match_row(&r.strkey, r.wasm.as_deref()))
            .collect();
        self.contract
            .iter()
            .map(|e| format!("contract:{}", e.id))
            .chain(self.wasm.iter().map(|e| format!("wasm:{}", e.hash)))
            .filter(|key| !hit.contains(key))
            .collect()
    }

    /// The entry that allow-lists a row, as `contract:<id>` or `wasm:<hash>`,
    /// or `None` when the row is unclassified. A contract entry wins over a
    /// wasm entry. An empty strkey (a contract BE has not resolved) never
    /// matches a contract entry.
    pub fn match_row(&self, strkey: &str, wasm: Option<&str>) -> Option<String> {
        if !strkey.is_empty()
            && let Some(e) = self.contract.iter().find(|e| e.id == strkey)
        {
            return Some(format!("contract:{}", e.id));
        }
        let wasm = wasm.filter(|w| !w.is_empty())?;
        self.wasm
            .iter()
            .find(|e| e.hash == wasm)
            .map(|e| format!("wasm:{}", e.hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUSHI_V3: &str = "003710b383f9da7d650a7f719a7be479110266427817ebbed61d924505fcd7c7";
    const SECURITIES_LEDGER: &str =
        "f3dd3edfd637a9654054181a9c47391ddafa723697b982698b3c9662a9df974e";
    const AQUARIUS_ROUTER: &str = "CBQDHNBFBZYE4MKPWBSJOPIYLW4SFSXAXUTSXJN76GNKYVYPCKWC6QUK";

    #[test]
    fn embedded_list_parses_with_the_seeded_entries() {
        let list = AllowList::embedded().expect("embedded allow-list parses");
        assert_eq!(list.contract.len(), 55, "{list:?}");
        assert_eq!(list.wasm.len(), 3, "{list:?}");
        // One permanent family-wide entry, the non-venue family (0336), and the
        // two temporary Curve StableSwap pool wasms (0360: the 2-coin one until
        // 0369, the 3-coin one until 0370). The
        // SushiSwap V3 (0290) and Comet BLND/USDC (0300) entries went in task
        // 0353, once both tasks had registered their pools.
        assert!(
            list.wasm
                .iter()
                .filter(|w| w.not_a_venue)
                .all(|w| w.hash == SECURITIES_LEDGER),
            "{list:?}"
        );
        assert!(
            list.wasm
                .iter()
                .filter(|w| !w.not_a_venue)
                .all(|w| w.until == "0369" || w.until == "0370"),
            "{list:?}"
        );
    }

    #[test]
    fn securities_ledger_family_is_allow_listed_by_wasm() {
        // The 2026-10-19 sweep (task 0336): four new instances of the wasm
        // 0334 allow-listed by one contract id, each paging on its own.
        let list = AllowList::embedded().unwrap();
        for id in [
            "CDU47AIU3BKKRTJBTPFHFXLVJG4BGNOXKDYUBDTKRIWAFP2RLWFKL4HV",
            "CAKQ6DWLPTKFDHYON346SBAYJJDTVO5DKTMZ7737HBF6NCGASIMOM4U2",
            "CCLN72NMUDZVXK6V6W5RQ4GHGHMX437G2FMGT6YKVNB7BAAH7XFLP5SZ",
            "CBZYHS2DVYAIOURIAXVUNTTAGTUXH3I4SWFWKN7FAKFKNOKLQ5LIR5YB",
            "CB4B4ELLM4YTF7HLITB52OFCYPGHPT763JZBHVUOD4AN4FJR7RWVZXJ6",
        ] {
            assert_eq!(
                list.match_row(id, Some(SECURITIES_LEDGER)),
                Some(format!("wasm:{SECURITIES_LEDGER}")),
                "{id}"
            );
        }
    }

    #[test]
    fn the_2026_11_02_emitters_are_allow_listed_by_contract() {
        // The sweep of 2026-11-02 (task 0338).
        let list = AllowList::embedded().unwrap();
        for id in [
            "CAF5RWQG5GSTEPD5XAKCUH2H77NWA4J6DNFT6TUP2NU6Q6VW3R6HCZYO",
            "CC5QR5OOQMCPVSL3SJMH7QESCFINWUMX3427CT4NIDBS3FRVDHAM4NAJ",
            "CAZE5GVMH5332L6FEGVPPDLEPVYUFGQB7ZOCH2OKKBJCBYZQ5FGKZN7L",
        ] {
            assert_eq!(
                list.match_row(id, None),
                Some(format!("contract:{id}")),
                "{id}"
            );
        }
    }

    #[test]
    fn the_0345_launchpads_are_allow_listed_by_contract() {
        // Task 0345: three launchpads whose 3-topic `trade` the ledger
        // processor took for an Aquarius pool's.
        let list = AllowList::embedded().unwrap();
        for id in [
            "CDJJA3CJRZHMKKW4XRRRIT7GVIL4C4AMS4E2OJ7ZHUL5IUYBAOX7H4XZ",
            "CDLXYTF3FA26BDZUFX7PGAIFG5VCGOEQZN4LRCB5Z5OUAKFHOEQUZH5T",
            "CDQ4LAKS4HZI2KBAMBY46SULO4V4JVOO2C7GMUGIZBX34BGYLYS5KLT7",
        ] {
            assert_eq!(
                list.match_row(id, None),
                Some(format!("contract:{id}")),
                "{id}"
            );
        }
    }

    #[test]
    fn the_next_spreadless_pool_still_pages() {
        // Task 0338 lists one pool of an AMM we do not index, not its family: a
        // new pool has to reach a human.
        let list = AllowList::embedded().unwrap();
        let spreadless = "ae835560f930e73b3ac8ce0ab2b26543b815eb6bb61b0d87b894f4dc8dc6e8df";
        assert_eq!(
            list.match_row(
                "CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2",
                Some(spreadless)
            ),
            None
        );
    }

    #[test]
    fn the_cdexkhtl_order_book_is_listed_but_its_next_instance_pages() {
        // Task 0345: a real order-book venue judged not worth indexing (2026-12-07),
        // listed by contract, not by wasm, so a new instance reaches a human.
        let list = AllowList::embedded().unwrap();
        let order_book = "d6cfa312819aecce6ced38499ac27c2fdf7cf8f549f915b346264ac2346b0cf9";
        let id = "CDEXKHTLZ24O7OIKNCUMA6I4KFINHOQQAHZ3RNYUH3THVKAFDLOGAXIS";
        assert_eq!(
            list.match_row(id, Some(order_book)),
            Some(format!("contract:{id}"))
        );
        assert_eq!(
            list.match_row(
                "CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2",
                Some(order_book)
            ),
            None
        );
    }

    #[test]
    fn a_new_pool_of_a_registered_family_pages_again() {
        // Task 0353 removed the temporary entries of 0290 (SushiSwap V3) and
        // 0300 (Comet BLND/USDC): their pools are registered, so a new pool of
        // either wasm that is not must reach a human. `CB3A6LUP…` is the Comet
        // sister pool left out of STATIC_POOLS because it has never traded.
        let list = AllowList::embedded().unwrap();
        for (id, wasm) in [
            (
                "CCR2CH4GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "003710b383f9da7d650a7f719a7be479110266427817ebbed61d924505fcd7c7",
            ),
            (
                "CCR2CH4GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "95a8e0018530226701ef8d31c7d4c2fe20ed9d7c303a14a70c3d96848ca4fa54",
            ),
            (
                "CB3A6LUPAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "8abc28913035c07411ed5d134e6bfeab4723d97ddd4d1a22a0605d35c94d1a36",
            ),
        ] {
            assert_eq!(list.match_row(id, Some(wasm)), None, "{wasm}");
        }
    }

    #[test]
    fn soroswap_factory_is_allow_listed() {
        // Its `[String("SoroswapFactory"), Symbol("new_pair")]` event matches
        // the sweep's `swap` filter; without this entry every new Soroswap pair
        // would page (found by the 2026-04 back-test, task 0100).
        let list = AllowList::embedded().unwrap();
        let factory = "CA4HEQTL2WPEUYKYKCDOHCDNIV4QHNJ7EL4J4NQ6VADP7SYHVRYZ7AW2";
        assert_eq!(
            list.match_row(factory, None),
            Some(format!("contract:{factory}"))
        );
    }

    #[test]
    fn the_2026_12_07_emitters_are_allow_listed_by_contract() {
        // Task 0353: the ten emitters of the 2026-12-07 sweep that 0345 did not
        // cover. Six wrap or repeat a pool's trade or price nothing; four are
        // tiny real AMMs listed as one market each, like 0338's Spreadless pool.
        let list = AllowList::embedded().unwrap();
        for id in [
            "CCVENFSVCBYDHVOACFZXMNNYVOZ3LKXPZYU5LUI4N7KTXOKRVYD7F3TR",
            "CCS7NB2PSGHZCEGR7BLVWM2OQW7S47ABWMJ6Q2A45BUSEW4WZVHA2DI4",
            "CBDQRFSKLR5535Y5MHHF25DUSKJHIB54EXLRTNZVDEI24JW3FIA5AUZX",
            "CDG3X6GSOC6YJEGSJU4ZWTQHKM2JO3G64J456RCBVJGNFTOFGQODSMLT",
            "CBOU2RGFYP465TEWUHWYORFIG5JA5K4HZ3JXGJXTYFMERMKYJOTLWB6P",
            "CCX2EEVMWOWHY65NOZBZACBIVR2ICNE2G4F56Z5Q2RHAADS5QW7ZPO3C",
            "CDEISYZM526FZJ4PDWNVKD7UHXFO4ATT46K47YTUQAOLWZQV64ANNBWU",
            "CCZVKHKUHHRTAGD6CF5ZSTXNVE657RNUBYXZ5B76S473RIT454EBFCAN",
            "CBJ34RNSDLZHKTSLMLJ3WLG5R3PZ5U353PWAXK7SVILNDO64PQ5CCTML",
            "CCPZ64XUKZ43PE2ZYKZTNU6C22NTOYAXEG5C2X277LOXNUAX4MNJO4HM",
        ] {
            assert_eq!(
                list.match_row(id, None),
                Some(format!("contract:{id}")),
                "{id}"
            );
        }
    }

    #[test]
    fn the_2026_12_09_emitters_are_allow_listed_by_contract() {
        // Task 0360: two lx_swap fee wrappers (one wasm per router they wrap)
        // and an OTC offer book, new after the 2026-12-07 sweep. Listed by
        // contract, so a further instance of any of these wasms still pages.
        let list = AllowList::embedded().unwrap();
        for (id, wasm) in [
            (
                "CBX6KRT74ZPSIJFNTOX2RWKVIGMWYDUE6ZNMHRZVEYSUIGDCT2IM4KYA",
                "b309d27970c3d7cba1cd8286ebe92e01be484e54667d2594e2afa28dc47bfe51",
            ),
            (
                "CD3GFAWOOD7H2I7HQYUSEVK4O57P2D4NP3FRWDXERJUNCTYL5LEX62RR",
                "e54550f24076a2f3616512b784ebe0115ebcc7143d8f6e658a52fd78da59adba",
            ),
            (
                "CBBVKTOTBDMGL4GBGI5W7KY6QJY6AK5UOB3H5U4MU2YQPY76VTGTCETA",
                "9a6408dbb50021cb0c9ac54e438e41c24bb636c0e870c6602b323be2f071df15",
            ),
        ] {
            assert_eq!(
                list.match_row(id, Some(wasm)),
                Some(format!("contract:{id}")),
                "{id}"
            );
            assert_eq!(
                list.match_row(
                    "CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2",
                    Some(wasm)
                ),
                None,
                "{wasm}"
            );
        }
    }

    #[test]
    fn the_2026_12_21_emitters_are_allow_listed_by_contract() {
        // Task 0360: the 12-14 and 12-21 sweeps. A launchpad, a perps
        // exchange, a Curve adapter, a Curve-backed swap service, a second
        // Spield market and the idle permissioned order book. Listed by
        // contract, so a further instance of any of these wasms still pages.
        let list = AllowList::embedded().unwrap();
        for (id, wasm) in [
            (
                "CB3NZHYFSDHB7NBXFVNQLU52SEQB222GSFX4ZY62HJWKCRT4E3N4M2TD",
                "280027b8a16ea4ab58697b3b95d29ee0caa7c439cf445b3f771ec1d10bb4df88",
            ),
            (
                "CDRF6L5VUMRXCAGJJ2OCE33JKUNCMXJGBJLH5GSKVBX7VQLRJOGFYSEZ",
                "ba3dd4aa6e201d633f3df5f9c4b7d8967dfc80eddd2ce92ccb582bff6a4a304a",
            ),
            (
                "CCTMKF4PIHIW6UKF3ETVNLE4Z3ZSGLI4HMDWVWCXKSHJHVZEILKGMG7O",
                "94eca264c076c3c585fe6710462a6d4d0109bf10c0bf6ac00342bd2b7d3018de",
            ),
            (
                "CD5OBDRQIL4FEZFGIAPNTRUZZWCMAXMOZVVUTMK3QZHDA2ILFR576GOL",
                "dffd505ea121ca25fe78acc4b341d41ab6d38c978d3bed31a75e7265e41491b6",
            ),
            (
                "CD5PCNVOWJPXHDCCV5EG2YUUMGQW5QCQNASHPX5SVUPJJ6GQNVKCW3P2",
                "9d7954af19be30c53548e6926a5ebe378527974eb6c67711a725b5836e4e3b13",
            ),
            (
                "CC3UY463ZNXWUL73G5AXBVJY7EUX4GGWA4MPUI5I6MQIQBTYSIHBOM3X",
                "4d6abb0d5dfae9b2450c694e123f1f4f2e614bd109c6b383a03d36d49b2b6bf8",
            ),
        ] {
            assert_eq!(
                list.match_row(id, Some(wasm)),
                Some(format!("contract:{id}")),
                "{id}"
            );
            assert_eq!(
                list.match_row(
                    "CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2",
                    Some(wasm)
                ),
                None,
                "{wasm}"
            );
        }
    }

    #[test]
    fn curve_pools_are_skipped_by_wasm_until_their_tasks() {
        // Task 0360: the sweep matches `exchange`, so the unregistered Curve
        // StableSwap pools would page. The 2-coin wasm is skipped until 0369
        // registers those pools (and removes its entry); the 3-coin one until
        // 0370 decides n-coin support, since 0369 indexes 2-coin pools only.
        let list = AllowList::embedded().unwrap();
        for (wasm, until) in [
            (
                "a14b7606884d4a493145600c1538052ef7fbd3ab509302c0be54dbeb06c96984",
                "0369",
            ),
            (
                "4cbbec8e3604da9fb1115949ca737f5c26641a9b580974bd37c0980e7192b631",
                "0370",
            ),
        ] {
            assert_eq!(
                list.match_row(
                    "CDBO7EYIJEORR5OFQ6S7CD53GLJXSQIKKABDIXDPGYRCINOXDHK35NJQ",
                    Some(wasm)
                ),
                Some(format!("wasm:{wasm}")),
                "{wasm}"
            );
            let entry = list.wasm.iter().find(|w| w.hash == wasm).expect(wasm);
            assert_eq!(entry.until, until, "{wasm}");
        }
    }

    #[test]
    fn the_next_hitz_or_spield_market_still_pages() {
        // Task 0353 lists these real AMMs one market at a time, not by family:
        // a new instance of their code has to reach a human.
        let list = AllowList::embedded().unwrap();
        for wasm in [
            "7dea47b29b9ab94c1ea78fa647afc7b7aa065d952cbbf38e3f326dec29547763",
            "3151df804357e5dc3d9fd6c97302f690a8996b34ccef032945754baf6af1fbe1",
            "9d7954af19be30c53548e6926a5ebe378527974eb6c67711a725b5836e4e3b13",
        ] {
            assert_eq!(
                list.match_row(
                    "CCCRWH6Q3FNP3I2I57BDLM5AFAT7O6OF6GKQOC6SSJNDAVRZ57SPHGU2",
                    Some(wasm)
                ),
                None,
                "{wasm}"
            );
        }
    }

    #[test]
    fn match_row_prefers_contract_then_wasm() {
        let list = AllowList::embedded().unwrap();
        assert_eq!(
            list.match_row(AQUARIUS_ROUTER, None),
            Some(format!("contract:{AQUARIUS_ROUTER}"))
        );
        assert_eq!(
            list.match_row("CCR2CH4G", Some(SECURITIES_LEDGER)),
            Some(format!("wasm:{SECURITIES_LEDGER}"))
        );
        assert_eq!(list.match_row("CXYZ", Some("8abc")), None);
        assert_eq!(list.match_row("", None), None);
    }

    const GOOD_ID: &str = "CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDH";

    fn contract_toml(id: &str, reason: &str, task: &str) -> String {
        format!("[[contract]]\nid = \"{id}\"\nreason = \"{reason}\"\ntask = \"{task}\"\n")
    }

    fn wasm_toml(hash: &str, until: Option<&str>) -> String {
        let until = until.map_or(String::new(), |u| format!("until = \"{u}\"\n"));
        format!("[[wasm]]\nhash = \"{hash}\"\nreason = \"r\"\ntask = \"0290\"\n{until}")
    }

    fn refused(src: &str) -> String {
        match AllowList::parse(src) {
            Ok(list) => panic!("accepted: {list:?}\n{src}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn embedded_list_validates() {
        AllowList::embedded().unwrap().validate().unwrap();
    }

    #[test]
    fn a_minimal_valid_list_parses() {
        let src = contract_toml(GOOD_ID, "router", "0285") + &wasm_toml(SUSHI_V3, Some("0290"));
        AllowList::parse(&src).unwrap();
    }

    #[test]
    fn wasm_entry_without_until_is_refused() {
        let e = refused(&wasm_toml(SUSHI_V3, None));
        assert!(e.contains(SUSHI_V3), "{e}");
        refused(&wasm_toml(SUSHI_V3, Some("")));
        refused(&wasm_toml(SUSHI_V3, Some("  ")));
    }

    #[test]
    fn not_a_venue_takes_the_place_of_until() {
        let entry = |extra: &str| {
            format!(
                "[[wasm]]\nhash = \"{SECURITIES_LEDGER}\"\nreason = \"r\"\ntask = \"0336\"\n{extra}"
            )
        };
        AllowList::parse(&entry("not_a_venue = true\n")).unwrap();
        let e = refused(&entry("not_a_venue = true\nuntil = \"0336\"\n"));
        assert!(e.contains("exclusive"), "{e}");
        refused(&entry("not_a_venue = false\n"));
    }

    #[test]
    fn duplicates_are_refused() {
        let e = refused(&(contract_toml(GOOD_ID, "a", "1") + &contract_toml(GOOD_ID, "b", "2")));
        assert!(e.contains(GOOD_ID), "{e}");
        refused(&(wasm_toml(SUSHI_V3, Some("0290")) + &wasm_toml(SUSHI_V3, Some("0290"))));
    }

    #[test]
    fn contract_id_must_be_a_contract_strkey() {
        // An account G-key that spells SWAP — the sweep's own false positive.
        let e = refused(&contract_toml(
            "GAA574QTUD4JAFCXNI2HKFTSWAPN5KQTR2UPB5OFRCYHEPCP7IGZ73DD",
            "r",
            "t",
        ));
        assert!(e.contains("GAA574"), "{e}");
        // A one-character typo breaks the checksum.
        refused(&contract_toml(
            "CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDA",
            "r",
            "t",
        ));
    }

    #[test]
    fn hashes_must_be_64_lowercase_hex() {
        refused(&wasm_toml(&SUSHI_V3.to_uppercase(), Some("0290")));
        refused(&wasm_toml(&SUSHI_V3[..63], Some("0290")));
        refused(&wasm_toml(&format!("{}g", &SUSHI_V3[..63]), Some("0290")));
        // The informational wasm on a contract entry is held to the same rule.
        let src = format!(
            "[[contract]]\nid = \"{GOOD_ID}\"\nwasm = \"{}\"\nreason = \"r\"\ntask = \"t\"\n",
            SUSHI_V3.to_uppercase()
        );
        refused(&src);
    }

    #[test]
    fn empty_reason_or_task_is_refused() {
        refused(&contract_toml(GOOD_ID, "", "0285"));
        refused(&contract_toml(GOOD_ID, "router", ""));
        refused(&contract_toml(GOOD_ID, " ", "0285"));
        refused(
            "[[wasm]]\nhash = \"003710b383f9da7d650a7f719a7be479110266427817ebbed61d924505fcd7c7\"\nreason = \"\"\ntask = \"0290\"\nuntil = \"0290\"\n",
        );
    }

    #[test]
    fn unknown_keys_are_refused() {
        refused(&(contract_toml(GOOD_ID, "r", "t") + "note = \"x\"\n"));
        refused("[[pool]]\nid = \"x\"\n");
    }

    #[test]
    fn unmatched_entries_lists_what_no_row_hit() {
        use crate::sweep::SweepRow;
        let list = AllowList::embedded().unwrap();
        let row = |strkey: &str, wasm: Option<&str>| SweepRow {
            strkey: strkey.into(),
            wasm: wasm.map(str::to_string),
            contract_surrogate: 1,
            events: 1,
            txs: 1,
            first_ledger: 1,
            last_ledger: 1,
            top_action: String::new(),
            top_shape: String::new(),
        };
        let rows = vec![
            row(AQUARIUS_ROUTER, None),
            row(
                "CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDH",
                None,
            ),
            row(
                "CDMIM23WOUL5CZBKX3GOA3V5R5AMVIMTCP52KCDQORWELAPLJ27WZCHL",
                None,
            ),
            row(
                "CAUF4DFYSX52L2KJ4J7OFW3WDQMEUDVXNB7PG5VIC4VVOA3BCLWXDO2E",
                None,
            ),
            row("CSOMELEDGER", Some(SECURITIES_LEDGER)),
        ];
        let unmatched = list.unmatched_entries(&rows);
        // The five entries the rows hit are never reported...
        for hit in [
            format!("contract:{AQUARIUS_ROUTER}"),
            "contract:CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDH".to_string(),
            "contract:CDMIM23WOUL5CZBKX3GOA3V5R5AMVIMTCP52KCDQORWELAPLJ27WZCHL".to_string(),
            "contract:CAUF4DFYSX52L2KJ4J7OFW3WDQMEUDVXNB7PG5VIC4VVOA3BCLWXDO2E".to_string(),
            format!("wasm:{SECURITIES_LEDGER}"),
        ] {
            assert!(!unmatched.contains(&hit), "{hit} reported: {unmatched:?}");
        }
        // ...and every other entry is, contracts and wasm families alike.
        assert_eq!(
            unmatched.len(),
            list.contract.len() + list.wasm.len() - 5,
            "{unmatched:?}"
        );
        for missed in [
            "contract:CA7RQDMMV6E53P5EDZA5GPWBZ33AMW2ZNO42XLI2RGRIAP4QXIARUOJQ",
            "contract:CA4HEQTL2WPEUYKYKCDOHCDNIV4QHNJ7EL4J4NQ6VADP7SYHVRYZ7AW2",
            "contract:CAZE5GVMH5332L6FEGVPPDLEPVYUFGQB7ZOCH2OKKBJCBYZQ5FGKZN7L",
        ] {
            assert!(unmatched.iter().any(|u| u == missed), "{missed} missing");
        }
    }
}
