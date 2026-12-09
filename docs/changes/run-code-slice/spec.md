# run-code-slice 상세 설계

상태: 초안(2026-12-09), 소유자 승인 전. 요구는 [intent](intent.md), 파일·명령은 [plan](plan.md)에 있다.

## 목표

`codemode run-code`가 주어진 JS를 관문 행으로 Ready를 확정한 새 Worker의 제한 엔진에서 실행하고, 도구 호출은 Mock Broker 인가로만 처리해 Host가 ExecutionResult를 낸다([intent](intent.md#원하는-결과)).

## 규칙

### 1. JS 런타임 비교

기준은 미리 정했고, 하나라도 미달이면 채택하지 않는다. 2026-12-09 1차 자료로 판정했다. 승부를 가른 기준은 셋이다.

| 기준 | rquickjs 0.15.0 (QuickJS-NG) | boa_engine 0.22.0 |
|---|---|---|
| 엔진 내부 메모리 상한 | `Runtime::set_memory_limit`. `rust-alloc`·`allocator` feature에서는 효과가 없다 [S-4] | `RuntimeLimits`의 공개 설정은 loop 반복·backtrace·stack·재귀뿐이다 [S-5]. **미달** |
| 엔진 내부 시간 상한 | `Runtime::set_interrupt_handler` [S-4] | 없음. loop 한도는 시간이 아니고 내장 연산이 이를 우회한다. **미달** |
| 상한 초과 시 결정적 거부 | 엔진 예외가 나고 `ResourceLimitExceeded`가 된다 | Job commit 종료나 Host deadline에 기대므로 `WorkerTerminated`·`timed_out`이 된다. **미달** |

나머지 기준은 둘 다 충족한다.
- 라이선스: MIT / Unlicense OR MIT [S-1][S-2].
- MSRV: 1.87 / 1.91.0으로 둘 다 1.100.1 이하다.
- Worker 경계: 둘 다 sandbox·MXC·MCP 의존이 없다.
- 유지 관리: 두 저장소 모두 활동 중이다 [S-6].
- 정적 import: plan C-16으로 판정한다.

rquickjs의 대가와 사실(T-1이 다시 확인한다):
- MSVC C 컴파일이 필요하다. build 의존 `cc`가 `quickjs.c`·`libregexp.c`·`libunicode.c`·`dtoa.c`만 빌드하므로 quickjs-libc(std/os)는 없다.
- `x86_64-pc-windows-msvc` 사전 바인딩이 있어 libclang이 필요 없다 [S-1][S-3].
- C 엔진의 메모리 안전성은 Rust 보장 밖이다. 그래서 엔진이 장악돼도 Native 경계가 유지된다는 전제([foundation spec §1](../local-codemode-foundation/spec.md#1-구조와-신뢰-경계))를 따르고, §6 강화를 더한다.

2026-12-09 소유자가 Q-1로 rquickjs를 채택했다.

### 2. 실행 경로

`codemode run-code --code FILE`은 G 모드 경로이며, 단계는 [ipc-protocol §1](../../specs/ipc-protocol.md#1-실행-상태)을 따른다. 설계는 일반 경로이지만, 이 change의 검증에서 실행하는 JS는 검토된 고정 자체 작성 fixture 6개(plan C-17)뿐이다. C-17을 다른 파일에 쓰지 않는다. 실제 JS와 모델이 생성한 JS의 실행은 native-gate E-07과 AGENTS.md에 따라, 소유자가 따로 범위를 승인할 때까지 범위 밖이다.

1. **Validated:** FILE은 UTF-8이고 64 KiB 이하다. Start의 `input`은 늘 `null`이므로 실행 입력 누계 1 MiB를 넘지 않는다. §4의 등록 파일을 읽어 검증한다. 실패하면 Worker 없이 `rejected`·`InvalidRequest`다.
2. **Probed–Ready:** 기존 P0 경로(`probe` → `prepare` → `spawn` → Hello → `verify_ready`)를 그대로 쓴다. 행 불일치·행 없음·`cleanup-uncertain*`·`stale-gate-row`이면 Worker 생성 전에 거부한다. Ready 전에는 코드를 보내지 않는다.
3. **Running:** Start는 `{profile_id:"P0", payload:{kind:"javascript", code, input:null}}`이고 세션은 `Profile::P0`이다. ToolCall은 §5로 중계한다.
4. **Stopping–Reaped:** 기존 `terminate_and_collect`를 쓴다. 결과는 `HostSession::finish`의 ExecutionResult를 JSON 한 줄로 stdout에 낸다. exit 0은 `completed`이면서 cleanup이 `verified`일 때뿐이고, 그 밖은 1이다. 오류 문구는 기존처럼 가린다.

### 3. Worker JS 표면(rquickjs 기준)

- 실행마다 Runtime 하나와 Context 하나를 쓰고, 끝나면 프로세스도 끝난다. 재사용하지 않는다.
- ECMAScript 표준 내장만 등록한다. 모듈 로더를 설정하지 않고, `loader`·`dyn-load`·`futures`·`allocator`·`rust-alloc`·`bindgen` feature도 쓰지 않는다.
- 전역은 `tools.call(server_id, tool_id, args)` 하나만 더한다. `tools.call`은 동기이며 ToolCall 하나를 보내고 ToolResult를 기다린다. `args`가 일반 객체가 아니면 ToolCall을 보내지 않고 `code="InvalidRequest"`인 `ToolCallError`를 던진다. `response_received`면 McpToolResult 객체(`content`, 있으면 `structuredContent`·`isError`)를 돌려준다. `not_dispatched`·`outcome_unknown`·`rpc_error`면 `name="ToolCallError"`이고 `code`에 ErrorCode 이름이나 `"RpcError"`를 담은 Error를 던진다.
- 결과: 스크립트 완료 값을 엔진 안 `JSON.stringify`로 직렬화해 `Result{output:{value, content:[]}}`로 보낸다. `undefined`는 `null`이 된다. 잡히지 않은 예외와 직렬화 실패는 `RuntimeError`(stage `Running`, 메시지 1 KiB)다.
- 상한: `set_memory_limit(64 MiB)`, `set_max_stack_size(256 KiB)`를 건다. stack 초과는 엔진 예외이며 잡히지 않으면 `RuntimeError`다. interrupt handler는 Start를 받은 때부터 4초가 지나면 중단한다. 메모리 초과와 중단은 `ResourceLimitExceeded`다. `tools.call` 대기 중에는 interrupt가 돌지 않으므로 Host 5초 deadline Cancel이 덮는다(기존 경로).
- 입력: Worker는 Start 하나, 기다리는 call_id에 맞는 ToolResult(최대 32), Cancel 하나만 받는다. 입력 누계는 Start·Cancel 프레임 상한 둘에 ToolResult 32개 상한(브리지 1 MiB와 envelope·길이 머리)을 더한 값이다. 그 밖의 프레임은 `VerificationFailed`다. 기존 27초 hard stop과 Cancel 종료 코드는 그대로다.
- `profile_id:"conformance"`의 JS 거부는 그대로다.

### 4. Mock Broker 등록·인가

- Mock Broker는 Host(cli) 안에 있다. Worker는 `server_id`·`tool_id`·`arguments` 데이터만 보낸다.
- 컴파일된 카탈로그는 서버 `mock`의 두 도구뿐이며, 실행 중에 서버나 도구를 더할 수 없다. `echo`는 `{content:[{type:"text", text:<args JSON>}], structuredContent:args}`를 돌려준다. `annotated`는 annotations `readOnlyHint:true`를 가진 같은 동작의 도구다. 둘 다 파일·네트워크·프로세스에 닿지 않는다.
- 등록 파일: git 제외 `.local/config/mock-broker.json`, 형식은 `{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"}]}`이다. 모르는 필드, 중복 항목, 카탈로그 밖 항목, link·reparse는 Validated 단계 거부다. 파일이 없으면 허용 목록이 비어 모두 거부된다. allow 항목이 없는 서버는 등록되지 않은 서버이고, 그 서버의 모든 호출은 거부된다. 루트는 관문 인정표와 같이 실행 중인 `codemode.exe`의 canonical 경로로만 정한다(cwd·환경 변수·프로젝트 내용은 쓰지 않는다). 실행 시작 때 한 번 읽어 고정한다.
- 판정: `authorize(&Registration, server_id, tool_id) -> bool`. 입력에 annotations·설명·도구 출력·Worker 표시가 없으므로 이들은 서명 수준에서 권한에 영향을 줄 수 없다. 허용되면 `mark_dispatched` 뒤 mock을 실행해 Response를 만든다. 거부되면 `NotDispatched{AuthorizationDenied, stage:"Running"}`이다.
- 예산: 도구 요청 32와 브리지 1 MiB(`HostSession` 누계), 실행 5초 deadline을 쓴다.

### 5. Host 중계

- `Backend::write(&mut self, process, frame: &[u8]) -> bool`(기본 false): Start 뒤 열린 입력 송신 스레드로 프레임 하나를 보낸다. Cancel과 같은 채널이다.
- `Sandbox::run_bridged(ready, session, payload, frames, broker)`: `run`과 같은 거부 조건(fixture 정책·conformance 세션)을 쓴다. Start를 `send`한 뒤 실행 deadline까지 `frames`를 읽어 `session.receive`에 넘긴다. ToolCall이면 `broker`를 부르고 `session.tool_result`의 프레임을 `write`한다. terminal 메시지나 EOF 뒤에는 `supervise`로 종료를 기다린다. deadline·신호는 기존 Cancel 경로로 간다. 프로토콜 위반은 `session.fail`과 정지 순서로 이어진다.

### 6. C 엔진 강화

2026-12-09 소유자가 고른 저비용 묶음이다. rquickjs와 QuickJS-NG 소스는 고치지 않는다.

- **고정:** `rquickjs = "=0.15.0"`이고 기본 feature(`std`)만 쓴다. 번들 QuickJS-NG는 rquickjs-sys 0.15.0의 submodule 커밋 `d06a85c`다 [S-3]. 버전 고정과 `Cargo.lock` `checksum`은 T-1 기록과 같아야 한다(plan C-06).
- **보안 권고:** T-1과 모든 버전 변경 때 공개 자료 세 곳을 읽는다. 새 도구는 설치하지 않는다. (1) RustSec `advisory-db` GitHub 저장소의 `crates/<이름>/`(lock에 든 모든 crate), (2) quickjs-ng/quickjs GitHub Security Advisories, (3) DelSkayn/rquickjs Security Advisories. 번들 커밋에 해당하는 미해결 권고가 있거나 확인할 수 없으면 채택을 보류한다(plan C-19). 결과는 증거 기록에만 둔다.
- **MSVC·링크 강화:**
  - `.cargo/config.toml`의 `[target.x86_64-pc-windows-msvc] rustflags`에 `-C control-flow-guard=checks`와 `-C link-arg=/CETCOMPAT`를 넣는다 [S-7]. 이 rustflags는 그 target의 모든 crate(MXC SDK 의존과 시험 바이너리 포함)에 적용된다.
  - 같은 파일 `[env]`에 `CFLAGS_x86_64_pc_windows_msvc = { value = "/guard:cf", force = true }`를 넣는다. 이 값은 cc가 빌드하는 모든 C 객체(MXC SDK 의존 포함)에 적용된다. cc는 `<var>_<target_with_underscores>` 형식을 읽고 [S-8], Cargo `[env]`는 build script에도 전달된다 [S-9].
  - `/GS`는 MSVC 기본값이다 [S-10]. `/GS-`가 없어야 한다.
  - CFG는 컴파일러 `/guard:cf`, 링커 `/GUARD:CF`, `/DYNAMICBASE`가 모두 필요하다 [S-11]. `/CETCOMPAT`는 x64 이미지를 CET Shadow Stack 호환으로 표시한다 [S-12].
  - 판정은 `dumpbin /headers /loadconfig`로 한다. 헤더에 "Guard", load config에 "CF Instrumented"와 "FID table present"가 있어야 한다 [S-13].
- **stack:** `set_max_stack_size(256 KiB)`(§3). JS는 Worker의 기존 fixture 실행 스레드(예약 2 MiB)에서 돈다. 깊은 재귀는 엔진 예외로 끝나고 프로세스가 죽지 않아야 한다.
- **경계 fixture:** 각 fixture의 결과 코드는 하나로 고정한다. 깊은 재귀는 `RuntimeError`, 거대 문자열·배열 할당은 `ResourceLimitExceeded`, 정규식 파국적 backtracking은 interrupt에 의한 `ResourceLimitExceeded`, 순환 객체 직렬화는 `RuntimeError`이고, 유한 횟수의 예외 폭주(throw/catch 반복)는 정상 완료한다. 어느 것도 crash가 없어야 한다. 소스에 고정한 자체 작성 문자열로, cargo test 프로세스에서 도는 검토된 자체 코드다. 생성 코드가 아니다.

## 수용 기준과 단언

기준은 [intent](intent.md#수용-기준) AC-1–AC-8이 소유한다. 검사·입력·기대는 [plan](plan.md#명령과-기대-단언)의 명령 표가 소유한다.

## 자료

- [S-1] crates.io API: rquickjs·rquickjs-core·rquickjs-sys 0.15.0
- [S-2] crates.io API: boa_engine 0.22.0
- [S-3] GitHub DelSkayn/rquickjs 태그 `v0.15.0`: `README.md`, `sys/build.rs`, `sys/src/bindings/`, `sys/quickjs`
- [S-4] docs.rs `rquickjs/0.15.0`: `Runtime`, `Context`
- [S-5] docs.rs `boa_engine/0.22.0`: `vm::RuntimeLimits`
- [S-6] GitHub repos 메타데이터
- [S-7] rustc book codegen `control-flow-guard`
- [S-8] docs.rs `cc` 환경 변수 절
- [S-9] Cargo config `[env]`
- [S-10]–[S-12] Microsoft Learn: `/GS`, `/guard:cf`, `/CETCOMPAT`
- [S-13] Microsoft Learn: "Control Flow Guard for platform security"

## 바뀌는 계약

- [ipc-protocol](../../specs/ipc-protocol.md) §2·§4: M0 규칙("M0 ToolCall 금지", "M0 도구 수 0", "M0는 javascript 거부")은 그대로 두고 P0 짝 규칙을 더한다: P0 `run-code`는 ToolCall 32회까지 허용, Worker 입력 순서(Start, ToolResult*, Cancel), javascript payload 허용(conformance는 계속 거부). §3: JS heap 64 MiB의 집행 수단은 엔진 메모리 한도이고, 엔진 시간 4초 행을 더한다. "미증명" 줄을 갱신한다.
- [decisions](../../specs/decisions.md): D-8 런타임 선택(Q-1 결과).
- [workspace](../../specs/workspace.md) §2: Worker 의존은 protocol과 고른 엔진(feature 고정)이고, C 빌드 입력(cc·MSVC)도 검토 대상이다. 공개 명령 `run-code`. 엔진 버전 정확 고정, §6 강화 플래그와 보안 권고 확인 규칙도 더한다.
- [native-gate](../../specs/native-gate.md) §5 런타임: Worker 정적 import 허용 집합을 적는다.
- 새 `docs/specs/run-code.md`: 이 spec의 §2–§5를 change를 닫을 때 옮긴다.

## 보존

- conformance 경로·fixture·시험 정책은 바뀌지 않고, conformance의 JS·ToolCall 거부도 유지한다(C-03, C-12).
- P0 상한 값, 행·잠금 fail-closed(C-04, C-08), Worker `#[link]` 목록 시험과 의존 경계(C-06, C-12)를 유지한다.
- C-13 `ConformanceEntry::open` 호출처는 여전히 1곳이다.
- 동결 회귀 10 case는 기존 예외 규칙 안에서 판정이 같아야 한다.
