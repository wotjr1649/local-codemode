# run-code-fixes 기술 계약

상태: 초안(소유자 승인 전). 요구사항은 [intent](intent.md)다. 여기서 정한 동작은 마감 때 [run-code](../../specs/run-code.md)와 [native-gate](../../specs/native-gate.md)로 옮긴다.

## 1. 드라이브 변경 위반

- `run_code`는 회수 뒤 처리를 한 함수 `settle(session: &mut HostSession, report: CleanupReport) -> Cleanup`로 모은다. 이 함수는 `record_latch(session, report.cleanup)`를 지금처럼 부르고, `report.violation`이 참이면 `session.fail({VerificationFailed, Reaped, "drive set changed"})`를 부른 뒤 `report.cleanup`을 돌려준다.
- 먼저 있던 원인이나 취소가 이긴다. `fail`은 첫 원인을 유지하고, 취소가 있으면 `finish`가 `cancelled`·`timed_out`을 내며 위반은 원인이 없을 때만 `error`에 들어간다([ipc-protocol §5](../../specs/ipc-protocol.md#5-오류와-결과-상태), 겹친 오류).
- 원인·취소가 없으면 `HostSession::finish`가 `failed`를 내고 output을 내지 않는다. exit 1이다.
- 위반은 회수 뒤 드라이브 집합 비교이며, 목록을 다시 읽지 못한 경우도 위반이다(지금 `drives_changed`). 잠금은 쓰지 않는다. 회수가 Verified가 아니면 지금처럼 잠금이 따로 쓰인다(2026-12-10 소유자 결정, UI).
- 대안과 판단: (a) `CleanupFailed`로 보고 — 회수는 실제로 확인됐으므로 원인을 흐린다. (b) 위반 때 잠금 — 환경 사건 하나로 소유자 확인 전까지 모든 실행이 막힌다(소유자가 고르지 않음). (c) 이 안을 쓴다.

## 2. 중계 중 stdout 예산 초과

- `WorkerOutput::read`는 채널이 끊겼을 때(`Disconnected`) EOF를 돌려주기 전에 `wake`를 한 번 본다. `wake`가 `QuotaExceeded`·`TimedOut`을 주면 그 오류를 돌려주고, 아니면 지금처럼 `Ok(0)`이다.
- `wake`는 `bridged`일 때만 값을 주므로 fixture·conformance 읽기는 바뀌지 않는다(`output_wake` 그대로).
- 그 뒤는 지금 경로다: `run_bridged`가 `QuotaExceeded`를 출력 예산 위반으로 보고 `ResourceLimitExceeded`로 실패시킨다([run-code §5](../../specs/run-code.md#5-host-중계)).
- `drain`은 바꾸지 않는다. 예산 초과 뒤 읽기를 멈추는 것은 지금 설계(위반 표시 후 정지·회수)다.

## 3. Worker 미식별 진단

- 대상: `spawn_fixed_worker`에서 launcher 생성 뒤 Worker 식별(`find_worker`와 그 뒤 핸들 확인)이 `Fault::SetupFailed`로 실패한 경우뿐이다. launcher가 종료 코드 3으로 끝나 `NotEnforceable`이 된 경우는 지금처럼 줄을 내지 않는다(대개 launcher 진단 파일이 있다).
- Host는 `stop` **전에** 상태를 모으고, `stop` 뒤 자기 stderr에 정확히 한 줄을 낸다. 쓰기는 `write_all`로 하고 오류는 무시한다(`emit_stage`와 같다). 진단은 판정·오류·잠금에 쓰지 않는다.
  `codemode-diagnostic worker-unidentified run=RUN_ID why=timeout|launcher_exit|pids|handle denied_roots=seen|invalid|absent launcher=running|exited:CODE waited_ms=N`
  - `why`: 기한 초과(timeout), launcher가 3이 아닌 코드로 종료(launcher_exit), 외부 Job PID 목록을 못 읽거나 기대 모양이 아님(pids), Worker 핸들 열기·Job 소속·생성 시각 확인 실패(handle).
  - `denied_roots`: `FirstLine`의 값이 해석된 줄이면 seen, EOF·형식 오류·상한 초과로 끝났으면 invalid, 아직 없으면 absent. launcher는 이 줄을 `mxc_sdk::v1::spawn` 직전에 내므로, seen이면 멈춘 곳은 SDK 생성 안, absent면 그 전(목록 읽기·요청 구성·launcher 시작)이다. absent는 줄이 쓰였지만 Host의 stderr 읽기 스레드가 아직 받지 못한 짧은 경합일 수도 있다.
  - `launcher`: 상태를 모은 때의 launcher 상태. 종료했으면 10진 종료 코드.
  - `waited_ms`: launcher 생성부터 상태를 모은 때까지 밀리초(정수).
- 값은 위 닫힌 목록, 정수, run ID뿐이다. 경로·계정·SID·SDK 오류 문구는 싣지 않는다.
- 인터페이스: 상태 값 `Unidentified { why, denied_roots, launcher, waited_ms }`, 순수 함수 `worker_unidentified_line(&RunId, &Unidentified) -> String`, 쓰기 함수 `emit_unidentified(out: &mut impl Write, &RunId, &Unidentified)`. 실패 갈래는 이 둘만 부른다. `why`를 위해 비공개 `find_worker`와 그 뒤 핸들 확인은 `Fault`와 함께 사유(`why` 값)를 돌려준다(비공개 반환 형식만 바뀐다).
- 증명 범위: 형식과 쓰기는 단위 시험으로 보인다. 실패 갈래가 실제로 한 번 부르는지는 코드 검토로만 보이며, 이 실패를 일으킬 고정 fixture가 없으므로 Native 방출은 **미증명**으로 기록한다(PASS로 적지 않는다).
- 바뀌지 않는 것: 오류 `IsolationSetupFailed`·stage `Bootstrapping`, 잠금 기록, `STAGES`와 `codemode-stage` 줄, launcher 진단 파일 규칙, conformance 판정. 동결 harness는 이 줄을 단계 줄로 해석하지 않고 `host_stderr` 기록에만 담는다.
- 대안과 판단: (a) launcher가 단계마다 stderr 줄을 더 냄 — launcher 프로토콜과 `FirstLine` 해석이 바뀐다. (b) `STAGES`에 단계 추가 — lifecycle-fault controller(동결)의 표본이 바뀐다. (c) 이 안 — Host가 이미 가진 사실만 한 줄로 낸다. (c)를 쓴다.

## 4. 시험 공백

리뷰가 짚은 것과 위 변경의 시험이다. 각 시험은 보호하는 검사를 지운 고장 변형에서 실패해야 한다.

- worker `js.rs`: revoked Proxy 인자, plain object 안의 Proxy, 던지는 getter가 있는 plain object — 셋 다 panic 없이 끝나고, 앞의 것은 ToolCall 없이 `InvalidRequest`, 뒤 둘은 직렬화 예외가 `RuntimeError` 또는 잡힌 JS 예외가 된다.
- sandbox `policy_contract.rs`(가짜 backend): (1) 늦은 ToolResult 뒤 deadline 재판정이 `timed_out`, (2) `signalled` 분기가 Cancel, (3) 사용자 취소가 `cancelled`, (4) `enter(Running)` 실패 때 Start를 보내지 않음, (5) fixture 정책 거부, (6) 쓰기 실패 시험이 "tool result not delivered" 원인까지 단언. 출력 예산 위반 → `ResourceLimitExceeded`는 기존 `fake_bridged_run_fails_closed…` 시험이 덮는다.
- sandbox `windows/mod.rs` 단위: 실제 `drain`과 실제 `WorkerOutput`을 이어 예산을 넘기면 `bridged`에서 `QuotaExceeded`(위반 표시가 송신 종료보다 먼저임을 고정), `bridged`가 아니면 `Ok(0)`, `bridged`이고 신호가 있으면 `TimedOut`; `worker_unidentified_line`·`emit_unidentified` 형식(값이 닫힌 목록·정수·run ID뿐, 경로 구분자·드라이브 문자·SID 접두 없음, 쓰기 실패에도 panic 없음).
- cli `run_code.rs`: `settle`에 terminal Result까지 진행한 `HostSession`과 `CleanupReport{Verified, violation}`을 넣는다. 참이면 failed·`VerificationFailed`·`Reaped`·output 없음, 거짓이면 completed. 먼저 원인이 있으면 그 원인 유지, 취소가 있으면 `cancelled`. 시험은 Verified만 쓰며 실제 잠금 파일을 쓰지 않는다.

## 수용 기준과 단언

| 기준 | 시험 | 입력 | 기대 | 하지 않을 것 |
|---|---|---|---|---|
| AC-1 | C-12 `run_code` `settle` | terminal Result 뒤 `CleanupReport{Verified, violation}` | 참: failed·VerificationFailed·Reaped·output 없음 / 거짓: completed / 앞선 원인·취소 유지 | 실제 잠금 쓰기 |
| AC-2 | C-12 windows 단위, C-04 `fake_bridged_run_fails_closed…` | 실제 `drain` 예산 초과 + `bridged` | QuotaExceeded → ResourceLimitExceeded | 비중계 읽기 변화 |
| AC-3 | C-12 windows 단위 + 코드 검토 | `Unidentified` 값들, 실패하는 writer | 형식 한 줄, panic 없음 | 경로·SID 출력, 오류·stage·잠금 변화 |
| AC-4 | §4 시험과 고장 변형 | 검사 제거 | 해당 시험 FAILED | 시험 기대 약화 |
| AC-5 | run-code-slice T-6/T-7 명령 | 새 Release | 기존 판정과 같음 | 행 절차 우회 |
| AC-6 | 문서 검토 | run-code.md, native-gate.md | 결함 절 없음, 동작이 계약에 있음 | — |

## 바뀌는 계약

- [run-code](../../specs/run-code.md): §2 4에 드라이브 변경 위반 결과, §5에 끊긴 채널의 깨움 확인. "알려진 결함" 절 삭제.
- [native-gate](../../specs/native-gate.md): §4 실행 시 대조 (3) 회수의 드라이브 위반 결과(실행 실패, 잠금 없음)와 Worker 미식별 진단 줄 형식.

## 보존

- conformance 판정·harness, `STAGES`, 잠금 규칙, 오류 코드 집합, P0 상한, Worker 정적 import, Broker 인가: run-code-slice T-6/T-7 명령으로 확인(AC-5).
