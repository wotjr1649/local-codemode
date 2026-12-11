//! R5: the one Broker decision. Inputs carry no annotation, description, output, argument content or Host claim.

use std::collections::BTreeMap;

use crate::settings::{Host, Mode, Settings};

/// Registered servers and their allowed tool ids, fixed from the settings at start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registration {
    servers: BTreeMap<String, Vec<String>>,
}

impl Registration {
    /// Every registered (server, tool) pair the allow lists name, in order.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.servers
            .iter()
            .flat_map(|(s, allow)| allow.iter().map(|t| (s.clone(), t.clone())))
            .collect()
    }

    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            servers: settings
                .servers
                .iter()
                .map(|s| (s.server_id.clone(), s.allow.clone()))
                .collect(),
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
    Server(String),
    Tool(String, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
}

/// `Server(id)` is allowed only for a registered server with a non-empty allow list; `Tool(id, t)` only when
/// `t` is in that list. Everything else is denied, with no distinction between unknown and not allowed.
pub fn decide(registration: &Registration, _principal: &Principal, target: &Target) -> Decision {
    // The principal is an input by contract (R5) but does not widen or narrow the decision in this change.
    let allowed = match target {
        Target::Server(id) => registration.servers.get(id).is_some_and(|a| !a.is_empty()),
        Target::Tool(id, tool) => registration
            .servers
            .get(id)
            .is_some_and(|a| a.contains(tool)),
    };
    if allowed {
        Decision::Allow
    } else {
        Decision::Deny
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ServerEntry;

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
