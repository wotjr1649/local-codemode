//! The broker projects the exact operation intersection. Listings never add grants.
use crate::settings::{Host, Mode, Profile, SERVER_ID, Settings};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grant {
    RunFixed,
    EchoSynthetic,
    EchoFound,
    SlowEmpty,
}

impl Grant {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "run-fixed" => Self::RunFixed,
            "echo-synthetic" => Self::EchoSynthetic,
            "echo-found" => Self::EchoFound,
            "slow-empty" => Self::SlowEmpty,
            _ => return None,
        })
    }

    fn call(tool: &str, args: &Map<String, Value>) -> Option<Self> {
        match (tool, args.len()) {
            ("slow", 0) => Some(Self::SlowEmpty),
            ("echo", 1) => match args.get("message")?.as_str()? {
                "synthetic" => Some(Self::EchoSynthetic),
                "found" => Some(Self::EchoFound),
                _ => None,
            },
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

    pub(crate) fn insert(&mut self, g: Grant) -> bool {
        let fresh = !self.has(g);
        self.0 |= 1 << g as u8;
        fresh
    }

    pub(crate) fn effective(self, host: Self, profile: Self, server: Self, mode: Mode) -> Self {
        use Grant::*;
        let mut result = Self::default();
        for g in [RunFixed, EchoSynthetic, EchoFound, SlowEmpty] {
            let local = g == RunFixed;
            let eligible = if local {
                mode == Mode::G
            } else {
                server.has(g)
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

    pub(crate) fn selected(name: &str, profile: Profile, grants: Grants) -> Self {
        let mut allow = Vec::new();
        if grants.has(Grant::EchoSynthetic) || grants.has(Grant::EchoFound) {
            allow.push("echo".to_owned());
        }
        if grants.has(Grant::SlowEmpty) {
            allow.push("slow".to_owned());
        }
        Self {
            servers: BTreeMap::from([(SERVER_ID.to_owned(), allow)]),
            selected: Some(Selection {
                name: name.to_owned(),
                profile,
                grants,
            }),
        }
    }

    pub(crate) fn v2(&self) -> bool {
        self.selected.is_some()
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
            Target::Run => {
                args.is_none()
                    && p.mode == Mode::G
                    && self
                        .selected
                        .as_ref()
                        .is_none_or(|s| s.grants.has(Grant::RunFixed))
            }
            Target::Server(id) => {
                args.is_none() && self.servers.get(id).is_some_and(|a| !a.is_empty())
            }
            Target::Tool(id, tool) => {
                self.servers.get(id).is_some_and(|a| a.contains(tool))
                    && match (&self.selected, args) {
                        (Some(s), Some(args)) => {
                            Grant::call(tool, args).is_some_and(|g| s.grants.has(g))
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
    pub host: Host,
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
            host: Host::Codex,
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
                    host: Host::ClaudeCode,
                };
                assert!(!registration.allows_call(&wrong, &tool(SERVER_ID, name), &args));
                cases += 1;
            }
        }
        assert_eq!(cases, 96);
        let mut nonempty = 0;
        for n in 0..4096 {
            let sets = [0, 3, 6, 9].map(|shift| Grants((((n >> shift) & 7) << 1) as u8));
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
        for mode in [Mode::G, Mode::H] {
            for bits in 0u8..8 {
                let set = |i: u8| Grants((bits >> i) & 1);
                let (r, p) = selected_grants(
                    set(0).effective(set(1), set(2), Grants::default(), mode),
                    mode,
                );
                assert_eq!(
                    decide(&r, &p, &Target::Run) == Decision::Allow,
                    bits == 7 && mode == Mode::G
                );
                assert!(r.pairs().is_empty());
            }
        }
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

    #[test]
    fn decision_rows() {
        let none = reg(&[]);
        let empty = reg(&[("synth", &[])]);
        let some = reg(&[("synth", &["echo", "fail"])]);
        for mode in [Mode::G, Mode::H] {
            for host in [Host::ClaudeCode, Host::Codex] {
                let p = Principal { mode, host };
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
