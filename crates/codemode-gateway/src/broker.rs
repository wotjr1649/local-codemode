//! The broker decides every path from the registration (p4-server-registry S2): registration is the grant, and
//! listings, annotations, descriptions, tool output and arguments never add one.
use crate::settings::{Mode, Registry, ServerEntry};

/// The effective registered servers of the start, each with its transport and `allow` (S2).
#[derive(Clone, Debug, Default)]
pub struct Registration(Registry);

impl From<Registry> for Registration {
    fn from(registry: Registry) -> Self {
        Self(registry)
    }
}

impl Registration {
    pub fn registry(&self) -> &Registry {
        &self.0
    }

    /// The explicitly allowed (server, tool) pairs in ID order; a server whose `allow` is omitted adds none here.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.0
            .servers()
            .iter()
            .flat_map(|s| s.allow.iter().flatten().map(|t| (s.id.clone(), t.clone())))
            .collect()
    }

    fn entry(&self, id: &str) -> Option<&ServerEntry> {
        self.0.get(id)
    }

    /// Test registrations: each server with its explicit `allow` list.
    #[cfg(test)]
    pub(crate) fn listed(servers: &[(&str, &[&str])]) -> Self {
        Self(Registry::new(
            servers
                .iter()
                .map(|(id, allow)| ServerEntry {
                    id: (*id).to_owned(),
                    transport: crate::settings::Transport::Stdio {
                        command: (*id).to_owned(),
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    allow: Some(allow.iter().map(|t| (*t).to_owned()).collect()),
                    unresolved: false,
                    keep_alive: false,
                    parallel: true,
                })
                .collect(),
        ))
    }
}

/// The effective mode of the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Principal {
    pub mode: Mode,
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

/// The one decision function (S2): `Run` in mode G; `Server(id)` when `id` is effective and its `allow` is not `[]`;
/// `Tool(id, tool)` when `id` is effective, `tool` is not `*` and its `allow` is omitted or contains `tool`. Arguments
/// are not an input. Discovery, startup and invocation use this very table.
pub fn decide(registration: &Registration, principal: &Principal, target: &Target) -> Decision {
    let permitted = match target {
        Target::Run => principal.mode == Mode::G,
        Target::Server(id) => registration
            .entry(id)
            .is_some_and(|s| s.allow.as_ref().is_none_or(|a| !a.is_empty())),
        Target::Tool(id, tool) => {
            tool != "*"
                && registration
                    .entry(id)
                    .is_some_and(|s| s.allow.as_ref().is_none_or(|a| a.contains(tool)))
        }
    };
    if permitted {
        Decision::Allow
    } else {
        Decision::Deny
    }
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
    use crate::settings::Transport;

    fn server(id: &str) -> Target {
        Target::Server(id.into())
    }
    fn tool(id: &str, t: &str) -> Target {
        Target::Tool(id.into(), t.into())
    }

    /// Registered servers with an omitted (None) or explicit `allow`.
    fn registered(servers: &[(&str, Option<&[&str]>)]) -> Registration {
        Registration::from(Registry::new(
            servers
                .iter()
                .map(|(id, allow)| ServerEntry {
                    id: (*id).to_owned(),
                    transport: Transport::Stdio {
                        command: (*id).to_owned(),
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    allow: allow.map(|a| a.iter().map(|t| (*t).to_owned()).collect()),
                    unresolved: false,
                    keep_alive: false,
                    parallel: true,
                })
                .collect(),
        ))
    }

    /// J2: `run_code` is permitted by the G mode alone, whatever is registered.
    #[test]
    fn run_target_needs_only_mode_g() {
        for mode in [Mode::G, Mode::H] {
            for r in [
                Registration::default(),
                registered(&[
                    ("all", None),
                    ("none", Some(&[])),
                    ("some", Some(&["echo"])),
                ]),
            ] {
                let p = Principal { mode };
                let want = if mode == Mode::G {
                    Decision::Allow
                } else {
                    Decision::Deny
                };
                assert_eq!(decide(&r, &p, &Target::Run), want, "{mode:?} {r:?}");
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
        operation: u8,
        target: u8,
        generation: u8,
    }

    fn approved(n: u8) -> Binding {
        Binding {
            principal: n,
            tenant: n,
            server: n,
            audience: n,
            operation: 1,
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
                    operation: 2,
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

    #[test]
    fn decision_rows() {
        let none = Registration::listed(&[]);
        let empty = Registration::listed(&[("synth", &[])]);
        let some = Registration::listed(&[("synth", &["echo", "fail"])]);
        for mode in [Mode::G, Mode::H] {
            let p = Principal { mode };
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

    /// S2: every `allow` form against `Run`, `Server` and `Tool` in G and H. The decision takes no arguments, so no
    /// argument can grant or deny; the tool name `*` is never a tool.
    #[test]
    fn registration_is_the_grant() {
        let r = registered(&[
            ("all", None),
            ("none", Some(&[])),
            ("some", Some(&["echo", "fail"])),
        ]);
        let unresolved = {
            let mut entries = r.registry().servers().to_vec();
            entries.iter_mut().for_each(|s| s.unresolved = true);
            Registration::from(Registry::new(entries))
        };
        for mode in [Mode::G, Mode::H] {
            let p = Principal { mode };
            let run = if mode == Mode::G {
                Decision::Allow
            } else {
                Decision::Deny
            };
            // An unresolved server is decided exactly as a resolved one (S4).
            for r in [&r, &unresolved] {
                let rows = [
                    (Target::Run, run),
                    (server("all"), Decision::Allow),
                    (server("none"), Decision::Deny),
                    (server("some"), Decision::Allow),
                    (server("other"), Decision::Deny),
                    (server("*"), Decision::Deny),
                    (tool("all", "anything"), Decision::Allow),
                    (tool("all", "echo"), Decision::Allow),
                    (tool("all", "*"), Decision::Deny),
                    (tool("none", "echo"), Decision::Deny),
                    (tool("none", "*"), Decision::Deny),
                    (tool("some", "echo"), Decision::Allow),
                    (tool("some", "fail"), Decision::Allow),
                    (tool("some", "slow"), Decision::Deny),
                    (tool("some", "*"), Decision::Deny),
                    (tool("some", "Echo"), Decision::Deny),
                    (tool("other", "echo"), Decision::Deny),
                    (tool("*", "echo"), Decision::Deny),
                ];
                for (target, want) in rows {
                    assert_eq!(decide(r, &p, &target), want, "{mode:?} {target:?}");
                }
            }
        }
    }

    /// S2: a listing only enumerates. A tool an omitted `allow` permits is decided whether or not the server lists it
    /// (the server refuses it), and a listed tool an explicit `allow` lacks stays denied.
    #[test]
    fn a_listing_adds_no_grant() {
        let r = registered(&[("all", None), ("some", Some(&["echo"]))]);
        let p = Principal { mode: Mode::H };
        // What the servers list, and what a hostile listing claims about itself.
        let listing = ["echo", "unlisted-by-allow", "*", "fail"];
        for t in listing {
            assert_eq!(
                decide(&r, &p, &tool("all", t)),
                if t == "*" {
                    Decision::Deny
                } else {
                    Decision::Allow
                },
                "{t}"
            );
            assert_eq!(
                decide(&r, &p, &tool("some", t)),
                if t == "echo" {
                    Decision::Allow
                } else {
                    Decision::Deny
                },
                "{t}"
            );
        }
        // A tool the server never listed is still decided by the registration alone.
        assert_eq!(
            decide(&r, &p, &tool("all", "never-listed")),
            Decision::Allow
        );
        assert_eq!(
            decide(&r, &p, &tool("some", "never-listed")),
            Decision::Deny
        );
        // The announced pairs are the explicit ones only; a listing cannot extend them.
        assert_eq!(r.pairs(), [("some".to_owned(), "echo".to_owned())]);
    }
}
