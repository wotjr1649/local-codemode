//! C-04: 가짜 backend로 정책·capability·수명주기 전이를 검사한다.
//! fake_ 테스트의 결과는 OS/PSEC 강제 증거가 아니다. Native 호출·Worker 프로세스 실행 없음.

use std::time::Duration;

use codemode_protocol::{
    Cleanup, Envelope, ErrorCode, HostSession, Json, Message, Payload, Profile, ProfileId, RunId,
    Stage,
};
use codemode_sandbox::{
    Arch, Backend, Capability, ConformanceEntry, Fault, HostInfo, IsolatedWorker, Observation,
    Policy, Reap, RunOutcome, Sandbox, SandboxError, WindowsRelease,
};

#[test]
fn release_needs_both_build_family_and_display_version() {
    assert_eq!(
        WindowsRelease::classify(26200, "25H2"),
        WindowsRelease::H25H2
    );
    assert_eq!(
        WindowsRelease::classify(26100, "24H2"),
        WindowsRelease::H24H2
    );
    assert_eq!(
        WindowsRelease::classify(26200, "24H2"),
        WindowsRelease::Other
    );
    assert_eq!(
        WindowsRelease::classify(26300, "26H1"),
        WindowsRelease::Other
    );
}

/// plan §2-12: 릴리스·빌드 계열·x64와 릴리스별 하한(24H2·25H2 9278, 26H2 9550)으로만 판정한다.
/// 에디션은 HostInfo 입력이 아니므로 어떤 에디션이든 같은 판정이다(intent §5 결정).
#[test]
fn release_rule_covers_26h2_and_per_release_floors() {
    assert_eq!(
        WindowsRelease::classify(26300, "26H2"),
        WindowsRelease::H26H2
    );
    for (build, display) in [
        (26100, "26H2"),
        (26200, "26H2"),
        (26300, "24H2"),
        (26300, "25H2"),
        (26300, "26H1"),
        (26100, "25H2"),
        (26200, "24H2"),
    ] {
        assert_eq!(
            WindowsRelease::classify(build, display),
            WindowsRelease::Other,
            "{build} {display}"
        );
    }
    let host = |release, build, revision, arch| HostInfo {
        release,
        build,
        revision,
        arch,
    };
    let cases = [
        (host(WindowsRelease::H26H2, 26300, 9457, Arch::X64), false),
        (host(WindowsRelease::H26H2, 26300, 9549, Arch::X64), false),
        (host(WindowsRelease::H26H2, 26300, 9550, Arch::X64), true),
        (host(WindowsRelease::H26H2, 26300, 9974, Arch::X64), true),
        (host(WindowsRelease::H26H2, 26300, 9550, Arch::Arm64), false),
        (host(WindowsRelease::H26H2, 26200, 9999, Arch::X64), false),
        (host(WindowsRelease::H24H2, 26100, 9277, Arch::X64), false),
        (host(WindowsRelease::H24H2, 26100, 9278, Arch::X64), true),
        (host(WindowsRelease::H25H2, 26200, 9277, Arch::X64), false),
        (host(WindowsRelease::H25H2, 26200, 9278, Arch::X64), true),
        (host(WindowsRelease::H25H2, 26300, 9999, Arch::X64), false),
    ];
    for (h, supported) in cases {
        assert_eq!(h.is_supported(), supported, "{h:?}");
    }
}

struct Fake {
    host: HostInfo,
    caps: Vec<Capability>,
    /// 관문 인정표 행 일치(D-4). None은 probe 관측(이미지 잠금 등) 실패다.
    row: Option<bool>,
    prepare: Result<(), Fault>,
    spawn: Result<(), Fault>,
    seen: Observation,
    reap: Reap,
    clock: Duration,
    prepare_cost: Duration,
    observe_cost: Duration,
    run_cost: Duration,
    reap_cost: Duration,
    prepares: u32,
    spawned: u32,
    terminated: u32,
    delivered: Vec<Vec<u8>>,
    /// 생성마다 받은 정책의 launcher 종료 지연(child-deny-launcher-exit 전용 경로).
    delays: Vec<Option<Duration>>,
}

impl Fake {
    fn healthy() -> Self {
        Self {
            host: HostInfo {
                release: WindowsRelease::H25H2,
                build: 26200,
                revision: 9278,
                arch: Arch::X64,
            },
            // capabilities()는 실행별 관측분만 보고한다(D-4).
            caps: per_run(),
            row: Some(true),
            prepare: Ok(()),
            spawn: Ok(()),
            seen: Observation {
                alive: true,
                supervised: true,
                enforced: Policy::P0.required().to_vec(),
            },
            reap: Reap {
                process_gone: Some(true),
                resources_released: Some(true),
                violation: false,
            },
            clock: Duration::ZERO,
            prepare_cost: Duration::from_secs(1),
            observe_cost: Duration::ZERO,
            run_cost: Duration::from_secs(1),
            reap_cost: Duration::from_secs(1),
            prepares: 0,
            spawned: 0,
            terminated: 0,
            delivered: Vec::new(),
            delays: Vec::new(),
        }
    }
}

impl Backend for Fake {
    type Process = u32;
    type Output = std::io::Empty;

    fn now(&mut self) -> Duration {
        self.clock
    }
    fn host_info(&mut self) -> HostInfo {
        self.host
    }
    fn capabilities(&mut self) -> Vec<Capability> {
        self.caps.clone()
    }
    fn gate_row(&mut self) -> Option<bool> {
        self.row
    }
    fn prepare(&mut self, _: &Policy) -> Result<(), Fault> {
        self.clock += self.prepare_cost;
        self.prepares += 1;
        self.prepare
    }
    fn spawn_fixed_worker(&mut self, policy: &Policy, _: &RunId) -> Result<u32, Fault> {
        self.spawn?;
        self.delays.push(policy.launcher_exit_delay());
        self.spawned += 1;
        Ok(self.spawned)
    }
    fn observe(&mut self, _: &u32) -> Observation {
        self.clock += self.observe_cost;
        self.seen.clone()
    }
    fn take_output(&mut self, _: &mut u32) -> Option<std::io::Empty> {
        Some(std::io::empty())
    }
    fn deliver(&mut self, _: &mut u32, frame: &[u8], _: Duration) -> RunOutcome {
        self.clock += self.run_cost;
        self.delivered.push(frame.to_vec());
        RunOutcome::Finished
    }
    fn send(&mut self, _: &mut u32, frame: &[u8], _: Duration) -> bool {
        self.delivered.push(frame.to_vec());
        true
    }
    fn supervise(&mut self, _: &mut u32) -> RunOutcome {
        self.clock += self.run_cost;
        RunOutcome::Finished
    }
    fn terminate(&mut self, _: u32) -> Reap {
        self.clock += self.reap_cost;
        self.terminated += 1;
        self.reap
    }
}

const RUN: &str = "0123456789abcdef0123456789abcdef";

fn err(code: ErrorCode, stage: Stage) -> SandboxError {
    SandboxError { code, stage }
}

/// Worker Hello를 이미 받은 세션. Host Ready 확정은 Sandbox::run이 한다.
fn session(profile: Profile) -> HostSession {
    session_for(profile, RUN)
}

fn session_for(profile: Profile, run: &str) -> HostSession {
    let run_id = RunId::parse(run).unwrap();
    let mut s = HostSession::new(run_id.clone(), profile);
    let hello = Message::Hello {
        worker_build_id: "fixed-smoke-1".into(),
    };
    s.receive(Envelope {
        run_id,
        seq: 0,
        message: hello,
    })
    .unwrap();
    s
}

fn fixture() -> Payload {
    Payload::NativeFixture {
        fixture_id: "smoke".into(),
        input: Json::Null,
    }
}

struct Outcome {
    result: Result<RunOutcome, SandboxError>,
    cleanup: Option<Cleanup>,
    spawned: u32,
    terminated: u32,
    delivered: Vec<Vec<u8>>,
}

/// 전체 수명주기. 실패 지점 이후 단계는 실행되지 않으며 생성된 Worker는 항상 회수한다.
fn lifecycle_with(fake: Fake, mut s: HostSession, payload: Payload) -> Outcome {
    let mut sandbox = Sandbox::new(fake);
    let mut cleanup = None;
    let result = (|| {
        let caps = sandbox.probe(Policy::P0.required())?;
        let prepared = sandbox.prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())?;
        let mut worker = sandbox.spawn(prepared)?;
        let outcome = sandbox
            .verify_ready(&mut worker)
            .and_then(|ready| sandbox.run(ready, &mut s, payload));
        cleanup = Some(sandbox.terminate_and_collect(worker).cleanup);
        outcome
    })();
    let b = sandbox.backend();
    Outcome {
        result,
        cleanup,
        spawned: b.spawned,
        terminated: b.terminated,
        delivered: b.delivered.clone(),
    }
}

fn lifecycle(fake: Fake) -> Outcome {
    lifecycle_with(fake, session(Profile::M0), fixture())
}

#[test]
fn fake_healthy_lifecycle_delivers_one_validated_start_frame() {
    let o = lifecycle(Fake::healthy());
    assert_eq!(o.result, Ok(RunOutcome::Finished));
    assert_eq!(o.cleanup, Some(Cleanup::Verified));
    assert_eq!((o.spawned, o.terminated), (1, 1));
    assert_eq!(o.delivered.len(), 1);
    let env = codemode_protocol::decode(&o.delivered[0], codemode_protocol::Side::Host).unwrap();
    assert!(matches!(env.message, Message::Start { .. }));
}

#[test]
fn fake_unsupported_host_is_rejected_before_spawn() {
    let recorded_pc = HostInfo {
        release: WindowsRelease::H25H2,
        build: 26200,
        revision: 8873,
        arch: Arch::X64,
    };
    let hosts = [
        recorded_pc,
        HostInfo {
            arch: Arch::Arm64,
            revision: 9278,
            ..recorded_pc
        },
        HostInfo {
            release: WindowsRelease::H24H2,
            revision: 9278,
            ..recorded_pc
        },
        HostInfo {
            release: WindowsRelease::Other,
            build: 26300,
            revision: 9999,
            ..recorded_pc
        },
    ];
    for host in hosts {
        let o = lifecycle(Fake {
            host,
            ..Fake::healthy()
        });
        assert_eq!(
            o.result,
            Err(err(ErrorCode::UnsupportedHost, Stage::Probed)),
            "{host:?}"
        );
        assert_eq!((o.cleanup, o.spawned), (None, 0));
        assert!(o.delivered.is_empty());
    }
    let floor = HostInfo {
        release: WindowsRelease::H24H2,
        build: 26100,
        revision: 9278,
        arch: Arch::X64,
    };
    assert!(floor.is_supported());
}

fn per_run() -> Vec<Capability> {
    Policy::P0
        .required()
        .iter()
        .copied()
        .filter(|c| c.observed_per_run())
        .collect()
}

/// D-4: P0는 관문 인정표 행과 실행별 관측을 모두 요구한다. 하나라도 없으면 Worker를 만들지 않는다.
#[test]
fn fake_missing_row_or_per_run_observation_is_rejected_before_spawn() {
    let mut fakes: Vec<Fake> = per_run()
        .iter()
        .map(|missing| Fake {
            caps: per_run().into_iter().filter(|c| c != missing).collect(),
            ..Fake::healthy()
        })
        .collect();
    fakes.push(Fake {
        row: Some(false),
        ..Fake::healthy()
    });
    // 토큰·Job만으로는 PSEC·차단을 인정하지 않는다: 행 없이 모든 기능을 관측했다고 해도 거부한다.
    fakes.push(Fake {
        row: Some(false),
        caps: Policy::P0.required().to_vec(),
        ..Fake::healthy()
    });
    for fake in fakes {
        let o = lifecycle(fake);
        assert_eq!(
            o.result,
            Err(err(ErrorCode::MissingCapability, Stage::Probed))
        );
        assert_eq!(o.spawned, 0);
        assert!(o.delivered.is_empty());
    }
    assert_eq!(per_run().len(), 4);
    assert_eq!(codemode_sandbox::credited(&per_run(), true).len(), 9);
}

#[test]
fn fake_weaker_probe_cannot_prepare_p0() {
    let mut sandbox = Sandbox::new(Fake::healthy());
    let caps = sandbox.probe(&[Capability::NativePsec]).unwrap();
    assert_eq!(
        sandbox
            .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
            .unwrap_err(),
        err(ErrorCode::PolicyNotEnforceable, Stage::Prepared)
    );
    assert_eq!(sandbox.backend().spawned, 0);
}

#[test]
fn fake_limit_application_failure_stops_before_spawn() {
    for (fault, code) in [
        (Fault::NotEnforceable, ErrorCode::PolicyNotEnforceable),
        (Fault::SetupFailed, ErrorCode::IsolationSetupFailed),
    ] {
        let o = lifecycle(Fake {
            prepare: Err(fault),
            ..Fake::healthy()
        });
        assert_eq!(o.result, Err(err(code, Stage::Prepared)));
        assert_eq!(o.spawned, 0);
        assert!(o.delivered.is_empty());
    }
    let o = lifecycle(Fake {
        spawn: Err(Fault::SetupFailed),
        ..Fake::healthy()
    });
    assert_eq!(
        o.result,
        Err(err(ErrorCode::IsolationSetupFailed, Stage::Bootstrapping))
    );
    assert!(o.delivered.is_empty());
}

#[test]
fn fake_each_unobserved_capability_blocks_ready() {
    for missing in Policy::P0.required() {
        let enforced = Policy::P0
            .required()
            .iter()
            .copied()
            .filter(|c| c != missing)
            .collect();
        let seen = Observation {
            alive: true,
            supervised: true,
            enforced,
        };
        let o = lifecycle(Fake {
            seen,
            ..Fake::healthy()
        });
        assert_eq!(
            o.result,
            Err(err(ErrorCode::VerificationFailed, Stage::Ready)),
            "{missing:?}"
        );
        assert_eq!(
            (o.cleanup, o.terminated),
            (Some(Cleanup::Verified), 1),
            "spawned worker is still collected"
        );
        assert!(o.delivered.is_empty());
    }
}

#[test]
fn fake_lost_supervision_or_dead_worker_blocks_ready() {
    let ok = Fake::healthy().seen;
    for (seen, code) in [
        (
            Observation {
                supervised: false,
                ..ok.clone()
            },
            ErrorCode::VerificationFailed,
        ),
        (
            Observation { alive: false, ..ok },
            ErrorCode::WorkerTerminated,
        ),
    ] {
        let o = lifecycle(Fake {
            seen,
            ..Fake::healthy()
        });
        assert_eq!(o.result, Err(err(code, Stage::Ready)));
        assert_eq!(o.terminated, 1);
        assert!(o.delivered.is_empty());
    }
}

#[test]
fn fake_prepare_deadline_boundary() {
    let at_limit = lifecycle(Fake {
        prepare_cost: Duration::from_secs(10),
        ..Fake::healthy()
    });
    assert_eq!(at_limit.result, Ok(RunOutcome::Finished));

    let o = lifecycle(Fake {
        prepare_cost: Duration::from_secs(11),
        ..Fake::healthy()
    });
    assert_eq!(
        o.result,
        Err(err(ErrorCode::ResourceLimitExceeded, Stage::Bootstrapping))
    );
    assert_eq!(
        o.spawned, 0,
        "no Worker is created after the prepare deadline"
    );

    // 관측이 늦어 deadline을 넘기면 Ready가 아니다.
    let slow_observe = Fake {
        prepare_cost: Duration::from_secs(9),
        observe_cost: Duration::from_secs(2),
        ..Fake::healthy()
    };
    let o = lifecycle(slow_observe);
    assert_eq!(
        o.result,
        Err(err(ErrorCode::ResourceLimitExceeded, Stage::Ready))
    );
    assert_eq!(o.terminated, 1);
    assert!(o.delivered.is_empty());
}

#[test]
fn fake_run_deadline_is_separate_from_prepare() {
    // 준비에 6초를 써도 실행 5초는 Start(전달) 시점부터 따로 잰다.
    let slow_prepare = Fake {
        prepare_cost: Duration::from_secs(6),
        run_cost: Duration::from_secs(5),
        ..Fake::healthy()
    };
    assert_eq!(lifecycle(slow_prepare).result, Ok(RunOutcome::Finished));
    let slow_run = Fake {
        run_cost: Duration::from_secs(6),
        ..Fake::healthy()
    };
    assert_eq!(lifecycle(slow_run).result, Ok(RunOutcome::TimedOut));
}

#[test]
fn fake_payload_must_pass_host_session_validation() {
    let js = Payload::Javascript {
        code: "1".into(),
        input: Json::Null,
    };
    let o = lifecycle_with(Fake::healthy(), session(Profile::M0), js);
    assert_eq!(o.result, Err(err(ErrorCode::InvalidRequest, Stage::Ready)));
    assert!(o.delivered.is_empty());

    let big = Payload::Javascript {
        code: "x".repeat(64 * 1024 + 1),
        input: Json::Null,
    };
    let o = lifecycle_with(Fake::healthy(), session(Profile::P0), big);
    assert_eq!(
        o.result,
        Err(err(ErrorCode::ResourceLimitExceeded, Stage::Ready))
    );
    assert!(o.delivered.is_empty());

    // Worker Hello를 받지 않은 세션은 Ready가 될 수 없다.
    let no_hello = HostSession::new(RunId::parse(RUN).unwrap(), Profile::M0);
    let o = lifecycle_with(Fake::healthy(), no_hello, fixture());
    assert_eq!(
        o.result,
        Err(err(ErrorCode::VerificationFailed, Stage::Ready))
    );
    assert!(o.delivered.is_empty());
}

#[test]
fn fake_worker_accepts_only_one_payload() {
    let mut sandbox = Sandbox::new(Fake::healthy());
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let prepared = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
        .unwrap();
    let mut worker = sandbox.spawn(prepared).unwrap();
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    let mut s = session(Profile::M0);
    sandbox.run(ready, &mut s, fixture()).unwrap();
    assert_eq!(
        sandbox.verify_ready(&mut worker).unwrap_err(),
        err(ErrorCode::VerificationFailed, Stage::Ready)
    );
    let _ = sandbox.terminate_and_collect(worker);
    assert_eq!(sandbox.backend().delivered.len(), 1);
}

#[test]
fn fake_cleanup_needs_observed_exit_within_deadline() {
    let one = Duration::from_secs(1);
    let cases = [
        (Some(true), None, one, Cleanup::Unknown),
        (None, None, one, Cleanup::Unknown),
        (Some(false), Some(true), one, Cleanup::Failed),
        (Some(true), Some(false), one, Cleanup::Failed),
        (
            Some(true),
            Some(true),
            Duration::from_secs(6),
            Cleanup::Failed,
        ),
    ];
    for (process_gone, resources_released, reap_cost, expected) in cases {
        let reap = Reap {
            process_gone,
            resources_released,
            violation: false,
        };
        let o = lifecycle(Fake {
            reap,
            reap_cost,
            ..Fake::healthy()
        });
        assert_eq!(o.cleanup, Some(expected), "{reap:?} {reap_cost:?}");
    }
}

/// spec §6: 회수가 불확실하면(Failed·Unknown) 그 Sandbox는 새 실행을 Worker 생성 전에 CleanupFailed로 거부한다.
#[test]
fn fake_uncertain_cleanup_refuses_new_runs() {
    for (process_gone, resources_released, refused) in [
        (Some(true), Some(true), false),
        (Some(false), Some(true), true),
        (Some(true), None, true),
    ] {
        let mut sandbox = Sandbox::new(Fake {
            reap: Reap {
                process_gone,
                resources_released,
                violation: false,
            },
            reap_cost: Duration::from_secs(1),
            ..Fake::healthy()
        });
        let caps = sandbox.probe(Policy::P0.required()).unwrap();
        let prepared = sandbox
            .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
            .unwrap();
        let worker = sandbox.spawn(prepared).unwrap();
        let _ = sandbox.terminate_and_collect(worker);
        // 회수가 불확실하면 기능 확인 전에 probe부터 CleanupFailed로 거부한다.
        let probed = sandbox.probe(Policy::P0.required());
        if refused {
            assert_eq!(
                probed.unwrap_err(),
                err(ErrorCode::CleanupFailed, Stage::Probed),
                "{process_gone:?} {resources_released:?}"
            );
        } else {
            let next = sandbox.prepare(probed.unwrap(), Policy::P0, RunId::parse(RUN).unwrap());
            assert!(next.is_ok());
        }
    }
}

#[test]
fn fake_spawn_fault_refuses_new_runs() {
    let mut sandbox = Sandbox::new(Fake {
        spawn: Err(Fault::SetupFailed),
        ..Fake::healthy()
    });
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let later = sandbox.probe(Policy::P0.required()).unwrap();
    let prepared = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
        .unwrap();
    assert_eq!(
        sandbox.spawn(prepared).err(),
        Some(err(ErrorCode::IsolationSetupFailed, Stage::Bootstrapping))
    );
    // backend가 부분 회수 결과를 돌려주지 않으므로 이후 실행은 fail-closed로 거부한다.
    assert_eq!(
        sandbox.probe(Policy::P0.required()).unwrap_err(),
        err(ErrorCode::CleanupFailed, Stage::Probed)
    );
    assert_eq!(
        sandbox
            .prepare(later, Policy::P0, RunId::parse(RUN).unwrap())
            .unwrap_err(),
        err(ErrorCode::CleanupFailed, Stage::Prepared)
    );
}

#[test]
fn p0_policy_values_are_fixed() {
    let p = Policy::P0;
    assert_eq!(
        (p.process_memory_bytes(), p.max_processes()),
        (128 * 1024 * 1024, 1)
    );
    let d = p.deadlines();
    assert_eq!(
        (d.prepare, d.run, d.reap),
        (
            Duration::from_secs(10),
            Duration::from_secs(5),
            Duration::from_secs(5)
        )
    );
    assert_eq!(p.required().len(), 9);
}

#[test]
fn fake_session_of_another_run_is_not_delivered() {
    let other = RunId::parse("ffffffffffffffffffffffffffffffff").unwrap();
    let mut s = HostSession::new(other.clone(), Profile::M0);
    s.receive(Envelope {
        run_id: other,
        seq: 0,
        message: Message::Hello {
            worker_build_id: "fixed-smoke-1".into(),
        },
    })
    .unwrap();
    let o = lifecycle_with(Fake::healthy(), s, fixture());
    assert_eq!(
        o.result,
        Err(err(ErrorCode::VerificationFailed, Stage::Ready))
    );
    assert_eq!(o.terminated, 1);
    assert!(o.delivered.is_empty());
}

#[test]
fn fake_reap_violation_is_reported_apart_from_cleanup() {
    let mut sandbox = Sandbox::new(Fake {
        reap: Reap {
            process_gone: Some(true),
            resources_released: Some(true),
            violation: true,
        },
        ..Fake::healthy()
    });
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let prepared = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
        .unwrap();
    let worker = sandbox.spawn(prepared).unwrap();
    let report = sandbox.terminate_and_collect(worker);
    assert_eq!(
        (report.cleanup, report.violation),
        (Cleanup::Verified, true)
    );
}

/// D-4 시험 정책: 행 없이 실행별 관측만으로 준비하고, 컴파일된 fixture 하나만 conformance Start로 보낸다.
#[test]
fn fake_conformance_entry_runs_only_its_compiled_fixture() {
    let mut sandbox = Sandbox::new(Fake {
        row: Some(false),
        ..Fake::healthy()
    });
    let run = || RunId::parse(RUN).unwrap();
    let caps = sandbox
        .probe_conformance(&ConformanceEntry::open())
        .unwrap();
    assert_eq!(
        sandbox
            .prepare_conformance(&ConformanceEntry::open(), caps, "no-such-fixture", run())
            .unwrap_err(),
        err(ErrorCode::InvalidRequest, Stage::Prepared)
    );
    let caps = sandbox
        .probe_conformance(&ConformanceEntry::open())
        .unwrap();
    let prepared = sandbox
        .prepare_conformance(&ConformanceEntry::open(), caps, "smoke", run())
        .unwrap();
    let mut worker = sandbox.spawn(prepared).unwrap();
    // 일반 run은 시험 정책 Worker를 받지 않는다. fixture payload라도 거부한다.
    let js = Payload::Javascript {
        code: "1".into(),
        input: Json::Null,
    };
    for payload in [fixture(), js] {
        let ready = sandbox.verify_ready(&mut worker).unwrap();
        assert_eq!(
            sandbox
                .run(ready, &mut session(Profile::CONFORMANCE), payload)
                .unwrap_err(),
            err(ErrorCode::InvalidRequest, Stage::Ready)
        );
    }
    // 시험 세션이 아니면 conformance 실행도 거부한다.
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    assert_eq!(
        sandbox
            .run_conformance(
                &ConformanceEntry::open(),
                ready,
                &mut session(Profile::M0),
                Json::Null
            )
            .unwrap_err(),
        err(ErrorCode::InvalidRequest, Stage::Ready)
    );
    assert!(sandbox.backend().delivered.is_empty());
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    let outcome = sandbox.run_conformance(
        &ConformanceEntry::open(),
        ready,
        &mut session(Profile::CONFORMANCE),
        Json::Null,
    );
    assert_eq!(outcome, Ok(RunOutcome::Finished));
    let _ = sandbox.terminate_and_collect(worker);
    let delivered = &sandbox.backend().delivered;
    assert_eq!(delivered.len(), 1);
    let env = codemode_protocol::decode(&delivered[0], codemode_protocol::Side::Host).unwrap();
    assert_eq!(
        env.message,
        Message::Start {
            profile: ProfileId::Conformance,
            payload: fixture()
        }
    );
}

/// D-4: 일반 prepare/run 경로는 시험 정책을 받지 않는다. 시험 정책 값은 공개 생성자가 없고(Policy::P0뿐),
/// 시험 probe의 결과로는 P0를 준비할 수 없으며, P0 Worker는 conformance 실행을 받지 않는다.
#[test]
fn fake_general_path_refuses_conformance() {
    let mut sandbox = Sandbox::new(Fake {
        row: Some(false),
        ..Fake::healthy()
    });
    let caps = sandbox
        .probe_conformance(&ConformanceEntry::open())
        .unwrap();
    assert_eq!(
        sandbox
            .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
            .unwrap_err(),
        err(ErrorCode::PolicyNotEnforceable, Stage::Prepared)
    );
    assert_eq!(sandbox.backend().spawned, 0);

    let mut sandbox = Sandbox::new(Fake::healthy());
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let prepared = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
        .unwrap();
    let mut worker = sandbox.spawn(prepared).unwrap();
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    assert_eq!(
        sandbox
            .run_conformance(
                &ConformanceEntry::open(),
                ready,
                &mut session(Profile::CONFORMANCE),
                Json::Null
            )
            .unwrap_err(),
        err(ErrorCode::InvalidRequest, Stage::Ready)
    );
    // P0 Worker라도 시험 세션으로는 일반 run을 하지 않는다.
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    assert_eq!(
        sandbox
            .run(ready, &mut session(Profile::CONFORMANCE), fixture())
            .unwrap_err(),
        err(ErrorCode::InvalidRequest, Stage::Ready)
    );
    let _ = sandbox.terminate_and_collect(worker);
    assert!(sandbox.backend().delivered.is_empty());
}

#[test]
fn conformance_requires_only_per_run_capabilities() {
    let mut sandbox = Sandbox::new(Fake {
        row: Some(false),
        caps: per_run().into_iter().skip(1).collect(),
        ..Fake::healthy()
    });
    assert_eq!(
        sandbox
            .probe_conformance(&ConformanceEntry::open())
            .unwrap_err(),
        err(ErrorCode::MissingCapability, Stage::Probed)
    );
}

/// D-4·N6: 이미지 잠금이나 드라이브 관측이 실패하면 두 정책 모두 probe에서 MissingCapability로 거부한다.
#[test]
fn fake_failed_image_lock_refuses_both_policies_at_probe() {
    let mut sandbox = Sandbox::new(Fake {
        row: None,
        ..Fake::healthy()
    });
    let missing = err(ErrorCode::MissingCapability, Stage::Probed);
    assert_eq!(sandbox.probe(Policy::P0.required()).unwrap_err(), missing);
    assert_eq!(
        sandbox
            .probe_conformance(&ConformanceEntry::open())
            .unwrap_err(),
        missing
    );
    assert_eq!(sandbox.backend().spawned, 0);
    assert_eq!(
        codemode_sandbox::admit(true, &per_run(), None, &per_run(), false),
        Err(ErrorCode::MissingCapability)
    );
}

/// plan-5 B-03b 6: launcher를 먼저 끝내고 외부 Job 종료를 1초 늦추는 경로는 conformance 진입점의
/// child-deny-launcher-exit fixture로만 도달한다. P0와 다른 fixture의 Worker는 지연이 없다.
#[test]
fn fake_launcher_exit_delay_is_reachable_only_from_its_conformance_fixture() {
    assert_eq!(Policy::P0.launcher_exit_delay(), None);
    let mut sandbox = Sandbox::new(Fake::healthy());
    let run = || RunId::parse(RUN).unwrap();
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let prepared = sandbox.prepare(caps, Policy::P0, run()).unwrap();
    let worker = sandbox.spawn(prepared).unwrap();
    let _ = sandbox.terminate_and_collect(worker);
    for fixture in codemode_protocol::NATIVE_FIXTURES {
        let caps = sandbox
            .probe_conformance(&ConformanceEntry::open())
            .unwrap();
        let prepared = sandbox
            .prepare_conformance(&ConformanceEntry::open(), caps, fixture, run())
            .unwrap();
        let worker = sandbox.spawn(prepared).unwrap();
        let _ = sandbox.terminate_and_collect(worker);
    }
    let delays = &sandbox.backend().delays;
    assert_eq!(delays.len(), 1 + codemode_protocol::NATIVE_FIXTURES.len());
    assert_eq!(delays[0], None, "P0");
    for (fixture, delay) in codemode_protocol::NATIVE_FIXTURES.iter().zip(&delays[1..]) {
        let expected = (*fixture == "child-deny-launcher-exit").then_some(Duration::from_secs(1));
        assert_eq!(*delay, expected, "{fixture}");
    }
}

const RUN2: &str = "fedcba9876543210fedcba9876543210";

/// plan §2-17: P0 동시 Worker 한도는 Sandbox당 1이다. 첫 실행이 살아 있는 동안 두 번째 실행은 backend를
/// 건드리기 전, payload 전에 ResourceLimitExceeded(Prepared)로 거부되고 첫 실행은 영향받지 않는다.
#[test]
fn fake_second_run_while_active_is_refused_at_prepare_and_first_is_unaffected() {
    let mut sandbox = Sandbox::new(Fake::healthy());
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let first = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
        .unwrap();
    let mut worker = sandbox.spawn(first).unwrap();
    assert_eq!(Policy::P0.max_workers(), 1);

    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let refused = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN2).unwrap())
        .unwrap_err();
    assert_eq!(
        refused,
        err(ErrorCode::ResourceLimitExceeded, Stage::Prepared)
    );
    // 거부된 실행은 정책 적용·생성·전달 어디에도 닿지 않았다.
    let b = sandbox.backend();
    assert_eq!((b.prepares, b.spawned, b.delivered.len()), (1, 1, 0));

    // 첫 실행은 그대로 끝까지 간다.
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    let outcome = sandbox.run(ready, &mut session(Profile::M0), fixture());
    assert_eq!(outcome, Ok(RunOutcome::Finished));
    assert_eq!(
        sandbox.terminate_and_collect(worker).cleanup,
        Cleanup::Verified
    );
    let b = sandbox.backend();
    assert_eq!((b.spawned, b.terminated, b.delivered.len()), (1, 1, 1));

    // 회수된 뒤에는 새 실행이 허용된다.
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let next = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN2).unwrap())
        .unwrap();
    let worker = sandbox.spawn(next).unwrap();
    let _ = sandbox.terminate_and_collect(worker);
}

/// 두 실행을 모두 준비한 경우에도 두 번째 spawn은 Worker를 만들기 전에 거부된다(Bootstrapping).
#[test]
fn fake_second_spawn_while_active_is_refused_before_worker_creation() {
    let mut sandbox = Sandbox::new(Fake::healthy());
    let mut prepare = |run: &str| {
        let caps = sandbox.probe(Policy::P0.required()).unwrap();
        sandbox
            .prepare(caps, Policy::P0, RunId::parse(run).unwrap())
            .unwrap()
    };
    let (a, b) = (prepare(RUN), prepare(RUN2));
    let mut worker = sandbox.spawn(a).unwrap();
    assert_eq!(
        sandbox.spawn(b).unwrap_err(),
        err(ErrorCode::ResourceLimitExceeded, Stage::Bootstrapping)
    );
    assert_eq!(sandbox.backend().spawned, 1);
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    let outcome = sandbox.run(ready, &mut session(Profile::M0), fixture());
    assert_eq!(outcome, Ok(RunOutcome::Finished));
    assert_eq!(
        sandbox.terminate_and_collect(worker).cleanup,
        Cleanup::Verified
    );
    assert_eq!(sandbox.backend().delivered.len(), 1);
}

const RUN3: &str = "00112233445566778899aabbccddeeff";

fn spawn_conformance(
    sandbox: &mut Sandbox<Fake>,
    fixture: &str,
    run: &str,
) -> Result<IsolatedWorker<u32>, SandboxError> {
    let entry = ConformanceEntry::open();
    let caps = sandbox.probe_conformance(&entry)?;
    let prepared =
        sandbox.prepare_conformance(&entry, caps, fixture, RunId::parse(run).unwrap())?;
    sandbox.spawn(prepared)
}

fn started_fixture(frame: &[u8]) -> String {
    match codemode_protocol::decode(frame, codemode_protocol::Side::Host)
        .unwrap()
        .message
    {
        Message::Start {
            payload: Payload::NativeFixture { fixture_id, .. },
            ..
        } => fixture_id,
        other => panic!("{other:?}"),
    }
}

/// plan §2-15: conformance 전용 동시 2 프로필. concurrent-isolation의 두 fixture(cross-open·hold) Worker만 Sandbox당
/// 둘까지 살아 있고 셋째는 payload 전에 거부된다. B(hold)에 Start를 보낸 채로 A(cross-open)를 끝까지 돌린 뒤 B의
/// 감독을 마친다.
#[test]
fn fake_concurrent_profile_runs_two_workers_and_refuses_a_third() {
    let entry = ConformanceEntry::open();
    let mut sandbox = Sandbox::new(Fake {
        row: Some(false),
        ..Fake::healthy()
    });
    let mut a = spawn_conformance(&mut sandbox, "cross-open", RUN).unwrap();
    let mut b = spawn_conformance(&mut sandbox, "hold", RUN2).unwrap();
    assert_eq!(
        spawn_conformance(&mut sandbox, "hold", RUN3).unwrap_err(),
        err(ErrorCode::ResourceLimitExceeded, Stage::Prepared)
    );
    assert_eq!(sandbox.backend().spawned, 2);
    let ready_a = sandbox.verify_ready(&mut a).unwrap();
    let ready_b = sandbox.verify_ready(&mut b).unwrap();
    let mut session_b = session_for(Profile::CONFORMANCE, RUN2);
    let started = sandbox
        .start_conformance(&entry, ready_b, &mut session_b, Json::Object(Vec::new()))
        .unwrap();
    let mut session_a = session_for(Profile::CONFORMANCE, RUN);
    assert_eq!(
        sandbox.run_conformance(&entry, ready_a, &mut session_a, Json::Null),
        Ok(RunOutcome::Finished)
    );
    assert_eq!(sandbox.finish_conformance(started), RunOutcome::Finished);
    let order: Vec<String> = sandbox
        .backend()
        .delivered
        .iter()
        .map(|f| started_fixture(f))
        .collect();
    assert_eq!(order, ["hold", "cross-open"]);
    for worker in [a, b] {
        assert_eq!(
            sandbox.terminate_and_collect(worker).cleanup,
            Cleanup::Verified
        );
    }
    // 둘 다 회수되면 다시 둘까지 받는다.
    let a = spawn_conformance(&mut sandbox, "cross-open", RUN).unwrap();
    let b = spawn_conformance(&mut sandbox, "hold", RUN2).unwrap();
    let _ = (
        sandbox.terminate_and_collect(a),
        sandbox.terminate_and_collect(b),
    );
}

/// plan §2-15: 동시 프로필은 P0(Gateway당 1)와 다른 fixture의 한도를 바꾸지 않는다. P0나 다른 fixture Worker가
/// 살아 있으면 동시 프로필 fixture도 거부되고, 동시 프로필 밖의 Worker는 Start만 보내고 감독을 미루는 경로를 못 쓴다.
#[test]
fn fake_concurrent_profile_does_not_lift_p0_or_other_fixtures() {
    let entry = ConformanceEntry::open();
    let refused = err(ErrorCode::ResourceLimitExceeded, Stage::Prepared);
    let mut sandbox = Sandbox::new(Fake::healthy());
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    let prepared = sandbox
        .prepare(caps, Policy::P0, RunId::parse(RUN).unwrap())
        .unwrap();
    let p0 = sandbox.spawn(prepared).unwrap();
    for fixture in ["hold", "cross-open", "smoke"] {
        assert_eq!(
            spawn_conformance(&mut sandbox, fixture, RUN2).unwrap_err(),
            refused,
            "{fixture}"
        );
    }
    let _ = sandbox.terminate_and_collect(p0);
    let smoke = spawn_conformance(&mut sandbox, "smoke", RUN).unwrap();
    for fixture in ["hold", "cross-open", "smoke"] {
        assert_eq!(
            spawn_conformance(&mut sandbox, fixture, RUN2).unwrap_err(),
            refused,
            "{fixture}"
        );
    }
    let _ = sandbox.terminate_and_collect(smoke);
    // 동시 프로필 Worker가 먼저 있어도 P0는 둘째가 될 수 없다.
    let hold = spawn_conformance(&mut sandbox, "hold", RUN).unwrap();
    let caps = sandbox.probe(Policy::P0.required()).unwrap();
    assert_eq!(
        sandbox
            .prepare(caps, Policy::P0, RunId::parse(RUN2).unwrap())
            .unwrap_err(),
        refused
    );
    let _ = sandbox.terminate_and_collect(hold);
    assert_eq!(Policy::P0.max_workers(), 1);
    let mut smoke = spawn_conformance(&mut sandbox, "smoke", RUN).unwrap();
    let ready = sandbox.verify_ready(&mut smoke).unwrap();
    let started = sandbox.start_conformance(
        &entry,
        ready,
        &mut session_for(Profile::CONFORMANCE, RUN),
        Json::Null,
    );
    assert_eq!(
        started.err(),
        Some(err(ErrorCode::InvalidRequest, Stage::Ready))
    );
    let _ = sandbox.terminate_and_collect(smoke);
    assert!(sandbox.backend().delivered.is_empty());
}

/// 동시 프로필의 실행 deadline도 P0와 같다(5초). 감독을 마친 시점이 deadline을 넘으면 TimedOut이다.
#[test]
fn fake_concurrent_run_keeps_the_p0_run_deadline() {
    let entry = ConformanceEntry::open();
    let mut sandbox = Sandbox::new(Fake {
        run_cost: Duration::from_secs(6),
        ..Fake::healthy()
    });
    let mut b = spawn_conformance(&mut sandbox, "hold", RUN2).unwrap();
    let ready = sandbox.verify_ready(&mut b).unwrap();
    let mut session_b = session_for(Profile::CONFORMANCE, RUN2);
    let started = sandbox
        .start_conformance(&entry, ready, &mut session_b, Json::Object(Vec::new()))
        .unwrap();
    assert_eq!(sandbox.finish_conformance(started), RunOutcome::TimedOut);
    let _ = sandbox.terminate_and_collect(b);
}

/// plan §4 ipc-limits: Host 입력이 Start 프레임 상한을 넘으면 payload 전에 거부되고 Worker에는 아무것도 가지 않는다.
#[test]
fn fake_oversize_host_input_is_refused_before_any_payload() {
    let entry = ConformanceEntry::open();
    let mut sandbox = Sandbox::new(Fake {
        row: Some(false),
        ..Fake::healthy()
    });
    let mut worker = spawn_conformance(&mut sandbox, "ipc-limits-input", RUN).unwrap();
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    let pad = "a".repeat(codemode_protocol::limits::MAX_FRAME as usize);
    let input = Json::Object(vec![("pad".into(), Json::String(pad))]);
    assert_eq!(
        sandbox.run_conformance(
            &entry,
            ready,
            &mut session_for(Profile::CONFORMANCE, RUN),
            input
        ),
        Err(err(ErrorCode::ResourceLimitExceeded, Stage::Ready))
    );
    assert!(sandbox.backend().delivered.is_empty());
    let _ = sandbox.terminate_and_collect(worker);
}
