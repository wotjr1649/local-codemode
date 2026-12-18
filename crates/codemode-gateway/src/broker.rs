//! The broker projects the exact operation intersection. Listings never add grants.
use crate::settings::{Host, LEARN_ID, Mode, Profile, SERVER_ID, Settings};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grant {
    EchoSynthetic,
    EchoFound,
    SlowEmpty,
    LearnSearch,
    LearnFetchByte,
    LearnFetchInt16,
    LearnFetchUint16,
}

pub(crate) const LEARN_SEARCH: &str = "microsoft_docs_search";
pub(crate) const LEARN_FETCH: &str = "microsoft_docs_fetch";
pub(crate) const LEARN_QUERY: &str = "System.Byte.MaxValue Field";
pub(crate) const LEARN_URLS: [&str; 3] = [
    "https://learn.microsoft.com/en-us/dotnet/api/system.byte.maxvalue?view=net-10.0",
    "https://learn.microsoft.com/en-us/dotnet/api/system.int16.maxvalue?view=net-10.0",
    "https://learn.microsoft.com/en-us/dotnet/api/system.uint16.maxvalue?view=net-10.0",
];

const LEARN_FETCH_GRANTS: [Grant; 3] = [
    Grant::LearnFetchByte,
    Grant::LearnFetchInt16,
    Grant::LearnFetchUint16,
];

impl Grant {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "echo-synthetic" => Self::EchoSynthetic,
            "echo-found" => Self::EchoFound,
            "slow-empty" => Self::SlowEmpty,
            "learn-search" => Self::LearnSearch,
            "learn-fetch-byte" => Self::LearnFetchByte,
            "learn-fetch-int16" => Self::LearnFetchInt16,
            "learn-fetch-uint16" => Self::LearnFetchUint16,
            _ => return None,
        })
    }

    pub(crate) fn learn(self) -> bool {
        matches!(
            self,
            Self::LearnSearch
                | Self::LearnFetchByte
                | Self::LearnFetchInt16
                | Self::LearnFetchUint16
        )
    }

    /// The grant a complete call tuple binds: the server ID is part of it, so `learn` and `synth` tuples never
    /// consume each other's decision. Arguments compare by exact decoded string equality.
    pub(crate) fn call(server: &str, tool: &str, args: &Map<String, Value>) -> Option<Self> {
        match (server, tool, args.len()) {
            (SERVER_ID, "slow", 0) => Some(Self::SlowEmpty),
            (SERVER_ID, "echo", 1) => match args.get("message")?.as_str()? {
                "synthetic" => Some(Self::EchoSynthetic),
                "found" => Some(Self::EchoFound),
                _ => None,
            },
            (LEARN_ID, LEARN_SEARCH, 1) => {
                (args.get("query")?.as_str()? == LEARN_QUERY).then_some(Self::LearnSearch)
            }
            (LEARN_ID, LEARN_FETCH, 1) => {
                let url = args.get("url")?.as_str()?;
                [
                    Self::LearnFetchByte,
                    Self::LearnFetchInt16,
                    Self::LearnFetchUint16,
                ]
                .into_iter()
                .zip(LEARN_URLS)
                .find_map(|(grant, own)| (url == own).then_some(grant))
            }
            _ => None,
        }
    }
}

/// One bit per complete operation, including its argument semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Grants(u8);

impl Grants {
    fn has(self, g: Grant) -> bool {
        self.0 & (1 << g as u8) != 0
    }

    /// The bits of the four Learn grants.
    const LEARN: u8 = (1 << Grant::LearnSearch as u8)
        | (1 << Grant::LearnFetchByte as u8)
        | (1 << Grant::LearnFetchInt16 as u8)
        | (1 << Grant::LearnFetchUint16 as u8);

    /// Whether the list holds only the grants of one downstream: Learn grants (`learn`), or none of them (`synth`).
    /// An empty list belongs to either.
    pub(crate) fn only(self, learn: bool) -> bool {
        if learn {
            self.0 & !Self::LEARN == 0
        } else {
            self.0 & Self::LEARN == 0
        }
    }

    pub(crate) fn insert(&mut self, g: Grant) -> bool {
        let fresh = !self.has(g);
        self.0 |= 1 << g as u8;
        fresh
    }

    pub(crate) fn effective(self, host: Self, profile: Self, server: Self, mode: Mode) -> Self {
        use Grant::*;
        let mut result = Self::default();
        for g in [
            EchoSynthetic,
            EchoFound,
            SlowEmpty,
            LearnSearch,
            LearnFetchByte,
            LearnFetchInt16,
            LearnFetchUint16,
        ] {
            // Only an H profile reaches Learn (Q4).
            let eligible = match g {
                g if g.learn() => mode == Mode::H && server.has(g),
                g => server.has(g),
            };
            if eligible && self.has(g) && host.has(g) && profile.has(g) {
                result.insert(g);
            }
        }
        result
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Selection {
    name: String,
    profile: Profile,
    grants: Grants,
    /// The one registered downstream: `synth` or `learn`.
    server: &'static str,
}

/// The v1 compatibility list or an immutable v2 profile and its projection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registration {
    servers: BTreeMap<String, Vec<String>>,
    selected: Option<Selection>,
}

impl From<&Settings> for Registration {
    fn from(settings: &Settings) -> Self {
        Self::from_settings(settings)
    }
}

impl Registration {
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.servers
            .iter()
            .flat_map(|(s, allow)| allow.iter().map(|t| (s.clone(), t.clone())))
            .collect()
    }

    pub fn from_settings(settings: &Settings) -> Self {
        Self::from_servers(&settings.servers)
    }

    pub(crate) fn from_servers(entries: &[crate::settings::ServerEntry]) -> Self {
        Self {
            servers: entries
                .iter()
                .map(|s| (s.server_id.clone(), s.allow.clone()))
                .collect(),
            selected: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn selected(name: &str, profile: Profile, grants: Grants) -> Self {
        Self::selected_for(SERVER_ID, name, profile, grants)
    }

    pub(crate) fn selected_for(
        server: &'static str,
        name: &str,
        profile: Profile,
        grants: Grants,
    ) -> Self {
        let mut allow = Vec::new();
        if server == LEARN_ID {
            if grants.has(Grant::LearnSearch) {
                allow.push(LEARN_SEARCH.to_owned());
            }
            if LEARN_FETCH_GRANTS.iter().any(|g| grants.has(*g)) {
                allow.push(LEARN_FETCH.to_owned());
            }
        } else {
            if grants.has(Grant::EchoSynthetic) || grants.has(Grant::EchoFound) {
                allow.push("echo".to_owned());
            }
            if grants.has(Grant::SlowEmpty) {
                allow.push("slow".to_owned());
            }
        }
        Self {
            servers: BTreeMap::from([(server.to_owned(), allow)]),
            selected: Some(Selection {
                name: name.to_owned(),
                profile,
                grants,
                server,
            }),
        }
    }

    pub(crate) fn v2(&self) -> bool {
        self.selected.is_some()
    }

    /// Whether the one registered downstream is `learn` (only a verified v2 `learn` file selects it).
    pub fn learn(&self) -> bool {
        self.selected.as_ref().is_some_and(|s| s.server == LEARN_ID)
    }

    /// The server ID of the one registered downstream (`synth` when none is registered).
    pub(crate) fn downstream_id(&self) -> &str {
        match &self.selected {
            Some(s) => s.server,
            None => self.servers.keys().next().map_or(SERVER_ID, String::as_str),
        }
    }

    /// The query and URL values the effective Learn grants permit, for narrowing the compiled descriptors.
    pub(crate) fn learn_values(&self) -> (Vec<&'static str>, Vec<&'static str>) {
        let Some(s) = self.selected.as_ref().filter(|s| s.server == LEARN_ID) else {
            return (Vec::new(), Vec::new());
        };
        let queries = s.grants.has(Grant::LearnSearch).then_some(LEARN_QUERY);
        let urls = LEARN_FETCH_GRANTS
            .iter()
            .zip(LEARN_URLS)
            .filter(|(g, _)| s.grants.has(**g))
            .map(|(_, url)| url);
        (queries.into_iter().collect(), urls.collect())
    }

    pub(crate) fn matches_profile(&self, name: &str, profile: Profile) -> bool {
        self.selected
            .as_ref()
            .is_none_or(|s| s.name == name && s.profile == profile)
    }

    pub(crate) fn echoes(&self) -> impl Iterator<Item = &'static str> {
        [
            (Grant::EchoSynthetic, "synthetic"),
            (Grant::EchoFound, "found"),
        ]
        .into_iter()
        .filter(|(g, _)| self.selected.as_ref().is_some_and(|s| s.grants.has(*g)))
        .map(|(_, s)| s)
    }

    pub(crate) fn allows_call(
        &self,
        p: &Principal,
        target: &Target,
        args: &Map<String, Value>,
    ) -> bool {
        self.evaluate(p, target, Some(args)) == Decision::Allow
    }

    fn evaluate(
        &self,
        p: &Principal,
        target: &Target,
        args: Option<&Map<String, Value>>,
    ) -> Decision {
        if let Some(selected) = &self.selected
            && (selected.profile.host != p.host || selected.profile.mode != p.mode)
        {
            return Decision::Deny;
        }
        let permitted = match target {
            Target::Run => args.is_none() && p.mode == Mode::G,
            Target::Server(id) => {
                args.is_none() && self.servers.get(id).is_some_and(|a| !a.is_empty())
            }
            Target::Tool(id, tool) => {
                self.servers.get(id).is_some_and(|a| a.contains(tool))
                    && match (&self.selected, args) {
                        (Some(s), Some(args)) => {
                            Grant::call(id, tool, args).is_some_and(|g| s.grants.has(g))
                        }
                        _ => true,
                    }
            }
        };
        if permitted {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// The profile's mode and Host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Principal {
    pub mode: Mode,
    /// The profile's Host in a version 1 or 2 start; a version 3 start has none.
    pub host: Option<Host>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Run,
    Server(String),
    Tool(String, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
}

/// Discovery and startup project the very same table used by invocation.
pub fn decide(registration: &Registration, principal: &Principal, target: &Target) -> Decision {
    registration.evaluate(principal, target, None)
}

/// An internal, single-use decision. The writer and simulated recipient both
/// require the exact owner and operation again at the point of use.
#[derive(Debug)]
pub(crate) struct Permit<T>(T);

impl<T: Eq> Permit<T> {
    pub(crate) fn issue(expected: T, observed: Option<&T>) -> Option<Self> {
        (observed == Some(&expected)).then_some(Self(expected))
    }

    pub(crate) fn matches(&self, actual: Option<&T>) -> bool {
        actual == Some(&self.0)
    }

    pub(crate) fn consume(self, actual: Option<&T>) -> bool {
        self.matches(actual)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ServerEntry;

    fn selected_grants(grants: Grants, mode: Mode) -> (Registration, Principal) {
        let profile = Profile {
            mode,
            host: Some(Host::Codex),
            record: false,
        };
        (
            Registration::selected("example", profile, grants),
            Principal {
                mode,
                host: profile.host,
            },
        )
    }

    #[test]
    fn n10_grant_matrix() {
        use Grant::*;
        let mut cases = 0;
        for (op, name, body) in [
            (
                EchoSynthetic,
                "echo",
                serde_json::json!({"message":"synthetic"}),
            ),
            (EchoFound, "echo", serde_json::json!({"message":"found"})),
            (SlowEmpty, "slow", serde_json::json!({})),
        ] {
            for bits in 0..32 {
                let layer = |n: u8| {
                    let mut set = Grants::default();
                    if bits & (1 << n) != 0 {
                        set.insert(op);
                    }
                    set
                };
                let active = layer(0).effective(layer(1), layer(2), layer(3), Mode::H);
                let (registration, p) = selected_grants(active, Mode::H);
                let mut args = body.as_object().unwrap().clone();
                if bits & 16 == 0 {
                    args.insert("extra".to_owned(), Value::Null);
                }
                assert_eq!(
                    registration.allows_call(&p, &tool(SERVER_ID, name), &args),
                    bits == 31
                );
                let wrong = Principal {
                    mode: p.mode,
                    host: Some(Host::ClaudeCode),
                };
                assert!(!registration.allows_call(&wrong, &tool(SERVER_ID, name), &args));
                cases += 1;
            }
        }
        assert_eq!(cases, 96);
        let mut nonempty = 0;
        for n in 0..4096 {
            let sets = [0, 3, 6, 9].map(|shift| Grants(((n >> shift) & 7) as u8));
            let effective = sets[0].effective(sets[1], sets[2], sets[3], Mode::H);
            for g in [EchoSynthetic, EchoFound, SlowEmpty] {
                assert_eq!(effective.has(g), sets.iter().all(|s| s.has(g)));
            }
            let (r, p) = selected_grants(effective, Mode::H);
            if decide(&r, &p, &server(SERVER_ID)) == Decision::Allow {
                nonempty += 1;
            }
        }
        assert_eq!(nonempty, 721);
    }

    /// J2: `run_code` is permitted by the G mode alone, with no grant consulted, and never with arguments.
    #[test]
    fn run_target_needs_only_mode_g() {
        for mode in [Mode::G, Mode::H] {
            for grants in [Grants::default(), Grants(0x7f)] {
                let (r, p) = selected_grants(grants, mode);
                let want = if mode == Mode::G {
                    Decision::Allow
                } else {
                    Decision::Deny
                };
                assert_eq!(decide(&r, &p, &Target::Run), want, "{mode:?} {grants:?}");
                assert!(!r.allows_call(&p, &Target::Run, &Map::new()));
            }
        }
        let legacy = Principal {
            mode: Mode::G,
            host: Some(Host::Codex),
        };
        assert_eq!(decide(&reg(&[]), &legacy, &Target::Run), Decision::Allow);
    }

    // Test-only closed labels. The same single-use permit guards the real writer.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Binding {
        principal: u8,
        tenant: u8,
        server: u8,
        audience: u8,
        operation: Grant,
        target: u8,
        generation: u8,
    }

    fn approved(n: u8) -> Binding {
        Binding {
            principal: n,
            tenant: n,
            server: n,
            audience: n,
            operation: Grant::EchoFound,
            target: n,
            generation: 1,
        }
    }

    #[test]
    fn n10_mock_identities() {
        let mut receipts = [0usize; 2];
        let mut authenticated = [0usize; 2];
        for n in 0..=1 {
            let expected = approved(n);
            let other = 1 - n;
            for actual in [
                expected,
                Binding {
                    principal: other,
                    ..expected
                },
                Binding {
                    tenant: other,
                    ..expected
                },
                Binding {
                    server: other,
                    ..expected
                },
                Binding {
                    audience: other,
                    ..expected
                },
                Binding {
                    operation: Grant::EchoSynthetic,
                    ..expected
                },
                approved(other),
            ] {
                if Permit::issue(expected, Some(&actual)).is_some() {
                    authenticated[actual.principal as usize] += 1;
                }
                let call = Permit::issue(expected, Some(&expected)).unwrap();
                if call.consume(Some(&actual)) {
                    receipts[actual.server as usize] += 1;
                }
            }
            assert!(Permit::issue(expected, None).is_none());
        }
        assert_eq!(authenticated, [1, 1]);
        assert_eq!(receipts, [1, 1]);
    }

    #[test]
    fn n10_target_generation() {
        let expected = approved(0);
        let moved = Binding {
            target: 1,
            ..expected
        };
        let returned = Binding {
            generation: 2,
            ..expected
        };
        let mut receipts = 0;
        for facts in [
            Some(expected),
            Some(moved),
            Some(returned),
            Some(approved(1)),
            None,
        ] {
            assert_eq!(
                Permit::issue(expected, facts.as_ref()).is_some(),
                facts == Some(expected)
            );
            let permit = Permit::issue(expected, Some(&expected)).unwrap();
            if permit.consume(facts.as_ref()) {
                receipts += 1;
            }
        }
        assert_eq!(receipts, 1);
    }

    fn reg(servers: &[(&str, &[&str])]) -> Registration {
        Registration::from_settings(&Settings {
            profiles: BTreeMap::new(),
            servers: servers
                .iter()
                .map(|(id, a)| ServerEntry {
                    server_id: (*id).into(),
                    allow: a.iter().map(|t| (*t).into()).collect(),
                })
                .collect(),
        })
    }

    fn server(id: &str) -> Target {
        Target::Server(id.into())
    }
    fn tool(id: &str, t: &str) -> Target {
        Target::Tool(id.into(), t.into())
    }

    fn learn_args(tool: &str, key: &str, value: &str) -> (String, Map<String, Value>) {
        let mut args = Map::new();
        args.insert(key.to_owned(), Value::String(value.to_owned()));
        (tool.to_owned(), args)
    }

    /// The four compiled tuples: (grant, tool, argument key, exact value).
    fn learn_tuples() -> [(Grant, &'static str, &'static str, &'static str); 4] {
        [
            (Grant::LearnSearch, LEARN_SEARCH, "query", LEARN_QUERY),
            (Grant::LearnFetchByte, LEARN_FETCH, "url", LEARN_URLS[0]),
            (Grant::LearnFetchInt16, LEARN_FETCH, "url", LEARN_URLS[1]),
            (Grant::LearnFetchUint16, LEARN_FETCH, "url", LEARN_URLS[2]),
        ]
    }

    fn learn_registration(grants: Grants, mode: Mode) -> (Registration, Principal) {
        let profile = Profile {
            mode,
            host: Some(Host::Codex),
            record: false,
        };
        (
            Registration::selected_for(LEARN_ID, "example", profile, grants),
            Principal {
                mode,
                host: profile.host,
            },
        )
    }

    fn all_learn() -> Grants {
        let mut set = Grants::default();
        for (g, ..) in learn_tuples() {
            set.insert(g);
        }
        set
    }

    #[test]
    fn learn_grants_parse_to_seven_distinct_bits() {
        let names = [
            ("echo-synthetic", Grant::EchoSynthetic),
            ("echo-found", Grant::EchoFound),
            ("slow-empty", Grant::SlowEmpty),
            ("learn-search", Grant::LearnSearch),
            ("learn-fetch-byte", Grant::LearnFetchByte),
            ("learn-fetch-int16", Grant::LearnFetchInt16),
            ("learn-fetch-uint16", Grant::LearnFetchUint16),
        ];
        let mut set = Grants::default();
        for (name, grant) in names {
            assert_eq!(Grant::parse(name), Some(grant), "{name}");
            assert!(set.insert(grant), "a fresh bit: {name}");
        }
        assert_eq!(set.0, 0x7f, "seven bits in one byte");
        for bad in [
            "learn-code-sample",
            "Learn-Search",
            "learn-search ",
            "learn",
            "",
        ] {
            assert_eq!(Grant::parse(bad), None, "{bad:?}");
        }
    }

    /// J2: every grant stays on its own side of the synth/Learn split.
    #[test]
    fn only_splits_each_grant_by_its_server() {
        use Grant::*;
        for g in [
            EchoSynthetic,
            EchoFound,
            SlowEmpty,
            LearnSearch,
            LearnFetchByte,
            LearnFetchInt16,
            LearnFetchUint16,
        ] {
            let mut one = Grants::default();
            one.insert(g);
            assert_eq!(one.only(true), g.learn(), "{g:?} in a Learn list");
            assert_eq!(one.only(false), !g.learn(), "{g:?} in a synth list");
        }
        assert!(Grants::default().only(true) && Grants::default().only(false));
    }

    #[test]
    fn learn_call_binds_one_exact_tuple_per_grant() {
        for (grant, tool, key, value) in learn_tuples() {
            let (_, args) = learn_args(tool, key, value);
            assert_eq!(Grant::call(LEARN_ID, tool, &args), Some(grant));
            // The same tuple under another server ID is nothing: the IDs never consume each other's decision.
            for other in [SERVER_ID, "Learn", "learn ", ""] {
                assert_eq!(Grant::call(other, tool, &args), None, "{other:?}");
            }
        }
        // A synth tuple is nothing for learn.
        let mut echo = Map::new();
        echo.insert("message".to_owned(), Value::String("synthetic".to_owned()));
        assert_eq!(Grant::call(LEARN_ID, "echo", &echo), None);
        assert_eq!(
            Grant::call(SERVER_ID, "echo", &echo),
            Some(Grant::EchoSynthetic)
        );
        assert_eq!(Grant::call(LEARN_ID, "slow", &Map::new()), None);
        assert_eq!(
            Grant::call(SERVER_ID, "slow", &Map::new()),
            Some(Grant::SlowEmpty)
        );
    }

    #[test]
    fn learn_call_refuses_everything_but_the_exact_values() {
        // The positive counterpart through the same route: the exact values are the only ones that pass.
        for (grant, tool, key, value) in learn_tuples() {
            let (_, args) = learn_args(tool, key, value);
            assert_eq!(Grant::call(LEARN_ID, tool, &args), Some(grant));
        }
        let fetch = LEARN_URLS[0];
        let mutated_urls = [
            fetch.to_uppercase(),
            format!(" {fetch}"),
            format!("{fetch} "),
            format!("{fetch}\n"),
            format!("{fetch}#frag"),
            format!("{fetch}&x=1"),
            fetch.replace("https://", "http://"),
            fetch.replace("learn.microsoft.com", "learn.microsoft.com."),
            fetch.replace("learn.microsoft.com", "example.com"),
            fetch.replace("net-10.0", "net-9.0"),
            fetch.replace("?view=net-10.0", ""),
            fetch.replace("maxvalue", "minvalue"),
            fetch.replace("system.byte", "system.%62yte"),
            fetch.replace("/api/", "/api//"),
            fetch.replace("maxvalue?", "maxvalue/?"),
            "https://learn.microsoft.com/en-us/dotnet/api/system.byte.maxvalue?view=net-10.0/"
                .to_owned(),
            String::new(),
        ];
        for url in &mutated_urls {
            let (tool, args) = learn_args(LEARN_FETCH, "url", url);
            assert_eq!(Grant::call(LEARN_ID, &tool, &args), None, "{url:?}");
        }
        let mutated_queries = [
            "system.byte.maxvalue field",
            "System.Byte.MaxValue  Field",
            " System.Byte.MaxValue Field",
            "System.Byte.MaxValue Field ",
            "System.Byte.MaxValue%20Field",
            "System.Byte.MaxValue",
            "",
        ];
        for query in mutated_queries {
            let (tool, args) = learn_args(LEARN_SEARCH, "query", query);
            assert_eq!(Grant::call(LEARN_ID, &tool, &args), None, "{query:?}");
        }
        // Extra, missing, null, non-string and non-object arguments, another key, another tool.
        let exact = |key: &str, value: Value| {
            let mut args = Map::new();
            args.insert(key.to_owned(), value);
            args
        };
        let mut extra = exact("query", Value::String(LEARN_QUERY.to_owned()));
        extra.insert("limit".to_owned(), Value::from(1));
        assert_eq!(Grant::call(LEARN_ID, LEARN_SEARCH, &extra), None);
        assert_eq!(Grant::call(LEARN_ID, LEARN_SEARCH, &Map::new()), None);
        assert_eq!(
            Grant::call(LEARN_ID, LEARN_SEARCH, &exact("query", Value::Null)),
            None
        );
        assert_eq!(
            Grant::call(LEARN_ID, LEARN_SEARCH, &exact("query", Value::from(1))),
            None
        );
        assert_eq!(
            Grant::call(
                LEARN_ID,
                LEARN_SEARCH,
                &exact("url", Value::String(LEARN_QUERY.to_owned()))
            ),
            None
        );
        assert_eq!(
            Grant::call(
                LEARN_ID,
                LEARN_FETCH,
                &exact("query", Value::String(LEARN_URLS[0].to_owned()))
            ),
            None
        );
        assert_eq!(
            Grant::call(
                LEARN_ID,
                "microsoft_code_sample_search",
                &exact("query", Value::String(LEARN_QUERY.to_owned()))
            ),
            None
        );
        // The search value is not a fetch value and the reverse.
        assert_eq!(
            Grant::call(
                LEARN_ID,
                LEARN_FETCH,
                &exact("url", Value::String(LEARN_QUERY.to_owned()))
            ),
            None
        );
        assert_eq!(
            Grant::call(
                LEARN_ID,
                LEARN_SEARCH,
                &exact("query", Value::String(LEARN_URLS[0].to_owned()))
            ),
            None
        );
    }

    #[test]
    fn n10_learn_grants() {
        for (grant, tool, key, value) in learn_tuples() {
            for bits in 0..32u8 {
                let layer = |n: u8| {
                    let mut set = Grants::default();
                    if bits & (1 << n) != 0 {
                        set.insert(grant);
                    }
                    set
                };
                let active = layer(0).effective(layer(1), layer(2), layer(3), Mode::H);
                let (registration, principal) = learn_registration(active, Mode::H);
                let (_, mut args) = learn_args(tool, key, value);
                // Bit 4 stands for "the arguments are exact": clear it by adding a key.
                if bits & 16 == 0 {
                    args.insert("extra".to_owned(), Value::Null);
                }
                assert_eq!(
                    registration.allows_call(&principal, &tool_target(LEARN_ID, tool), &args),
                    bits == 31,
                    "{grant:?} {bits:05b}"
                );
                let wrong_host = Principal {
                    mode: principal.mode,
                    host: Some(Host::ClaudeCode),
                };
                assert!(!registration.allows_call(
                    &wrong_host,
                    &tool_target(LEARN_ID, tool),
                    &args
                ));
                // G never reaches Learn, whatever the layers hold.
                let in_g = layer(0).effective(layer(1), layer(2), layer(3), Mode::G);
                assert_eq!(in_g, Grants::default(), "{grant:?} {bits:05b}");
            }
        }
    }

    #[test]
    fn learn_registration_lists_only_the_effective_tools() {
        let search_only = {
            let mut g = Grants::default();
            g.insert(Grant::LearnSearch);
            g
        };
        let fetch_only = {
            let mut g = Grants::default();
            g.insert(Grant::LearnFetchInt16);
            g
        };
        let pairs = |g: Grants| learn_registration(g, Mode::H).0.pairs();
        assert!(pairs(Grants::default()).is_empty());
        assert_eq!(
            pairs(search_only),
            [(LEARN_ID.to_owned(), LEARN_SEARCH.to_owned())]
        );
        assert_eq!(
            pairs(fetch_only),
            [(LEARN_ID.to_owned(), LEARN_FETCH.to_owned())]
        );
        assert_eq!(
            pairs(all_learn()),
            [
                (LEARN_ID.to_owned(), LEARN_SEARCH.to_owned()),
                (LEARN_ID.to_owned(), LEARN_FETCH.to_owned())
            ]
        );
        let (all, p_all) = learn_registration(all_learn(), Mode::H);
        assert_eq!(decide(&all, &p_all, &server(LEARN_ID)), Decision::Allow);
        assert_eq!(
            decide(&all, &p_all, &tool(LEARN_ID, LEARN_SEARCH)),
            Decision::Allow
        );
        assert_eq!(
            decide(&all, &p_all, &tool(LEARN_ID, LEARN_FETCH)),
            Decision::Allow
        );
        // Everything else has the one Deny: the sample search, an unknown tool, the synth server and its tools.
        for denied in [
            tool(LEARN_ID, "microsoft_code_sample_search"),
            tool(LEARN_ID, "nope"),
            tool(LEARN_ID, ""),
            tool(SERVER_ID, "echo"),
            tool(SERVER_ID, LEARN_SEARCH),
            server(SERVER_ID),
            server("other"),
            Target::Run,
        ] {
            assert_eq!(decide(&all, &p_all, &denied), Decision::Deny, "{denied:?}");
        }
        let (none, p_none) = learn_registration(Grants::default(), Mode::H);
        assert_eq!(decide(&none, &p_none, &server(LEARN_ID)), Decision::Deny);
        // One fetch grant lists the fetch tool but allows only its own URL.
        let (one, p_one) = learn_registration(fetch_only, Mode::H);
        let (_, own) = learn_args(LEARN_FETCH, "url", LEARN_URLS[1]);
        let (_, other) = learn_args(LEARN_FETCH, "url", LEARN_URLS[0]);
        assert!(one.allows_call(&p_one, &tool(LEARN_ID, LEARN_FETCH), &own));
        assert!(!one.allows_call(&p_one, &tool(LEARN_ID, LEARN_FETCH), &other));
    }

    #[test]
    fn learn_values_narrow_to_the_effective_grants() {
        let mut g = Grants::default();
        g.insert(Grant::LearnFetchUint16);
        g.insert(Grant::LearnFetchByte);
        let (r, _) = learn_registration(g, Mode::H);
        let (queries, urls) = r.learn_values();
        assert!(queries.is_empty());
        assert_eq!(urls, [LEARN_URLS[0], LEARN_URLS[2]]);
        let (r, _) = learn_registration(all_learn(), Mode::H);
        let (queries, urls) = r.learn_values();
        assert_eq!(queries, [LEARN_QUERY]);
        assert_eq!(urls, LEARN_URLS);
        assert!(r.learn());
        assert_eq!(r.downstream_id(), LEARN_ID);
        let (s, _) = selected_grants(Grants::default(), Mode::H);
        assert!(!s.learn());
        assert_eq!(s.downstream_id(), SERVER_ID);
        assert_eq!(reg(&[]).downstream_id(), SERVER_ID);
    }

    fn tool_target(id: &str, t: &str) -> Target {
        tool(id, t)
    }

    #[test]
    fn decision_rows() {
        let none = reg(&[]);
        let empty = reg(&[("synth", &[])]);
        let some = reg(&[("synth", &["echo", "fail"])]);
        for mode in [Mode::G, Mode::H] {
            for host in [Host::ClaudeCode, Host::Codex] {
                let p = Principal {
                    mode,
                    host: Some(host),
                };
                assert_eq!(decide(&none, &p, &server("synth")), Decision::Deny);
                assert_eq!(decide(&none, &p, &tool("synth", "echo")), Decision::Deny);
                assert_eq!(decide(&empty, &p, &server("synth")), Decision::Deny);
                assert_eq!(decide(&empty, &p, &tool("synth", "echo")), Decision::Deny);
                assert_eq!(decide(&some, &p, &server("synth")), Decision::Allow);
                assert_eq!(decide(&some, &p, &tool("synth", "echo")), Decision::Allow);
                assert_eq!(decide(&some, &p, &tool("synth", "fail")), Decision::Allow);
                // Denied and unknown tools and servers all give the same Deny.
                assert_eq!(decide(&some, &p, &tool("synth", "blocks")), Decision::Deny);
                assert_eq!(decide(&some, &p, &tool("synth", "nope")), Decision::Deny);
                assert_eq!(decide(&some, &p, &tool("synth", "")), Decision::Deny);
                assert_eq!(decide(&some, &p, &tool("other", "echo")), Decision::Deny);
                assert_eq!(decide(&some, &p, &server("other")), Decision::Deny);
            }
        }
    }
}
