//! Session and synth-copy harness of modes.rs, results.rs and budgets.rs: a plain Gateway (`Gateway::new`) behind
//! in-memory Host pipes (the synth copy is support/synth.rs). Items only some of those files use stay in the file that
//! uses them.

use std::sync::Arc;
use std::time::Duration;

use codemode_gateway::broker::{Principal, Registration};
use codemode_gateway::downstream::{Downstream, Launch};
use codemode_gateway::guard::{HostGuard, SessionEnd};
use codemode_gateway::job::FakeJob;
use codemode_gateway::record::{JobResult, Record};
use codemode_gateway::run::CoreLaunch;
use codemode_gateway::server::{Gateway, Sink, guard_answer};
use codemode_gateway::settings::{Host, Mode};
use codemode_gateway::start::HintResult;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::close::serve_ended;
use super::common::{MIB, calling_core, discovery_run, first_outcome, gateway_error};

pub const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_INFO: &str = "io.modelcontextprotocol/clientInfo";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rev {
    Legacy,
    Modern,
}

pub struct Session {
    pub ds: Arc<Downstream>,
    pub sink: Arc<Sink>,
    pub rev: Rev,
    pub name: String,
    to: DuplexStream,
    pub from: BufReader<DuplexStream>,
    serve: JoinHandle<SessionEnd>,
    next: u64,
    /// `notifications/tools/list_changed` the Gateway sent the Host between replies (server-scale S6).
    pub announced: u64,
}

/// A Gateway session with nothing sent yet; the client name is the Host's expected one.
pub fn raw(
    mode: Mode,
    host: Host,
    rev: Rev,
    registration: Registration,
    launch: Launch,
) -> Session {
    spawned(mode, host, rev, registration, launch, None)
}

/// As [`raw`], with a core for its runs when `core` is given.
fn spawned(
    mode: Mode,
    host: Host,
    rev: Rev,
    registration: Registration,
    launch: Launch,
    core: Option<CoreLaunch>,
) -> Session {
    let principal = Principal { mode };
    let ds = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        Arc::new(FakeJob(Ok(()))),
        launch,
    ));
    let sink = Sink::new(Record::new(
        "test",
        mode,
        HintResult::Unverified,
        JobResult::Ok,
    ));
    let (host_in, guard_in) = duplex(4 * MIB);
    let (guard_out, host_out) = duplex(4 * MIB);
    let guard = HostGuard::spawn(guard_in, guard_out, guard_answer(principal, sink.clone()));
    let gateway = match core {
        Some(core) => Gateway::with_core(registration, principal, ds.clone(), sink.clone(), core),
        None => Gateway::new(registration, principal, ds.clone(), sink.clone()),
    };
    let serve = tokio::spawn(async move {
        let end = gateway.clone().serve(guard).await;
        gateway.end_run().await;
        end
    });
    let name = match host {
        Host::ClaudeCode => "claude-code",
        Host::Codex => "codex-mcp-client",
    };
    Session {
        ds,
        sink,
        rev,
        name: name.into(),
        to: host_in,
        from: BufReader::new(host_out),
        serve,
        next: 1,
        announced: 0,
    }
}

/// A Claude Code session, initialized when the revision is 2025-11-25.
pub async fn session(mode: Mode, rev: Rev, registration: Registration, launch: Launch) -> Session {
    initialized(raw(mode, Host::ClaudeCode, rev, registration, launch)).await
}

/// As [`session`], with a core that calls what each run's code lists ([`calling_core`]).
#[allow(dead_code)] // used by the discovery rows of some test crates only
pub async fn calling_session(
    mode: Mode,
    rev: Rev,
    registration: Registration,
    launch: Launch,
) -> Session {
    let core = Some(calling_core());
    initialized(spawned(
        mode,
        Host::ClaudeCode,
        rev,
        registration,
        launch,
        core,
    ))
    .await
}

async fn initialized(mut s: Session) -> Session {
    if s.rev == Rev::Legacy {
        let name = s.name.clone();
        let r = s
            .initialize(json!({"name": name, "version": "1.0.0"}))
            .await;
        assert_eq!(r["result"]["protocolVersion"], "2025-11-25", "{r}");
    }
    s
}

impl Session {
    pub async fn send(&mut self, v: &Value) {
        let mut line = serde_json::to_vec(v).unwrap();
        line.push(b'\n');
        self.to.write_all(&line).await.unwrap();
    }

    /// The line of a tools/call (a 2026-07-28 session adds its `_meta`) and its id, without sending it.
    #[allow(dead_code)] // used by the late-input rows of some test crates only
    pub fn call_line(&mut self, name: &str, args: Value) -> (u64, Vec<u8>) {
        let id = self.id();
        let mut params = json!({"name": name, "arguments": args});
        if self.rev == Rev::Modern {
            params["_meta"] = self.meta();
        }
        let mut line = serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}),
        )
        .unwrap();
        line.push(b'\n');
        (id, line)
    }

    /// Writes bytes as they are (a line may arrive in pieces).
    #[allow(dead_code)] // used by the late-input rows of some test crates only
    pub async fn write_raw(&mut self, bytes: &[u8]) {
        self.to.write_all(bytes).await.unwrap();
    }

    /// The next line from the Gateway, as text.
    pub async fn recv_line(&mut self) -> String {
        let mut line = String::new();
        timeout(Duration::from_secs(60), self.from.read_line(&mut line))
            .await
            .expect("a Gateway line within 60 s")
            .unwrap();
        line
    }

    pub async fn recv(&mut self) -> Value {
        serde_json::from_str(&self.recv_line().await).unwrap()
    }

    /// Waits until the first collection sweep of the serve task has ended (server-scale S5): a search reads only the
    /// catalog.
    pub async fn settled(&self) {
        timeout(Duration::from_secs(60), self.ds.swept())
            .await
            .expect("the first sweep ends within 60 s");
    }

    /// One discovery operation from a run of a [`calling_session`]: its in-code result.
    #[allow(dead_code)] // used by the discovery rows of some test crates only
    pub async fn discover(&mut self, name: &str, args: Value) -> Value {
        let ran = self.call("run_code", discovery_run(name, &args)).await;
        first_outcome(&ran)
    }

    pub fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Request `_meta` of a 2026-07-28 request with this session's client name.
    pub fn meta(&self) -> Value {
        json!({META_VERSION: "2026-07-28", META_CAPS: {}, META_INFO: {"name": self.name, "version": "1.0.0"}})
    }

    pub async fn initialize(&mut self, client_info: Value) -> Value {
        let id = self.id();
        let mut params = json!({"protocolVersion": "2025-11-25", "capabilities": {}});
        if !client_info.is_null() {
            params["clientInfo"] = client_info;
        }
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": params}))
            .await;
        let r = self.recv().await;
        if r.get("result").is_some() {
            self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await;
        }
        r
    }

    /// One request with explicit params (a modern request's `_meta` must be in them); returns its response.
    pub async fn request_raw(&mut self, method: &str, params: Value) -> Value {
        let id = self.id();
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let r = self.recv().await;
            // An H session is told of a changed tool list whenever it changes, also while a request runs.
            if r["method"] == "notifications/tools/list_changed" {
                self.announced += 1;
                continue;
            }
            assert_eq!(r["id"], json!(id), "{r}");
            return r;
        }
    }

    /// One request; a 2026-07-28 session adds its `_meta`.
    pub async fn request(&mut self, method: &str, mut params: Value) -> Value {
        if self.rev == Rev::Modern {
            params["_meta"] = self.meta();
        }
        self.request_raw(method, params).await
    }

    pub async fn list(&mut self) -> Value {
        self.request("tools/list", json!({})).await
    }

    pub async fn call(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": args}))
            .await
    }

    /// Downstream tools/list, tools/call and cancel counts.
    pub fn sent(&self) -> [u64; 3] {
        let c = self.ds.counters();
        [&c.tools_list, &c.tools_call, &c.cancelled]
            .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn record(&self) -> Record {
        self.sink.record.lock().unwrap().clone()
    }

    /// Ends the session: Host EOF, synth shut down. Downstream cleanup runs before a serve task that did not end
    /// cleanly within 3 s, or a normal synth child whose exit was not confirmed, fails the test.
    pub async fn close(mut self) {
        let _ = self.to.shutdown().await;
        let ended = serve_ended(&mut self.serve).await;
        self.ds.shutdown().await;
        if let Err(why) = ended {
            panic!("{why}");
        }
        assert!(
            self.ds.exit_settled(),
            "the synth child exit was not confirmed; the test root is kept"
        );
    }
}

pub fn is_state(response: &Value, error: &str, state: Option<&str>) -> bool {
    gateway_error(response) == (error.to_owned(), state.map(str::to_owned))
}
