# run-code 실행 계약

이 문서는 `run-code` 실행 경로, Worker JS 표면, Mock Broker 등록·인가와 Host 중계를 소유한다. 절 번호는 `run-code-slice` spec §2–§5와 같다. IPC 형식·공통 상태·오류·P0 상한은 [ipc-protocol](ipc-protocol.md), Native 지원·Ready·관문 행·잠금·격리와 남은 위험은 [native-gate](native-gate.md)를 따른다. 엔진 고정·의존 경계·빌드 강화는 [workspace §2](workspace.md#2-cargo와-패키지-경계)와 [D-8](decisions.md#d-8)을 따른다.

실행 검증 범위는 검토된 고정 자체 작성 fixture `echo`·`deny`·`memory`·`cpu`·`surface`·`throw` 6개뿐이다. 일반 경로의 존재나 P0 Ready는 다른 실제 JS·모델이 생성한 JS의 실행 허가가 아니다. 생성 JS는 소유자의 별도 범위 결정 전까지 범위 밖이다([native-gate intent](../changes/native-gate/intent.md) E-07, [관문 계약 §4](native-gate.md#4-기능-인정), [AGENTS.md](../../AGENTS.md)). 실제 MCP 서버·네트워크·인증·자격 증명, MCP Gateway stdio·`search_tools`·`get_tool_definition`, H 모드, 요청 간 캐시·Worker 재사용·동시 Worker 2개 이상, Promise 기반 `tools.call`·모듈·타이머, text 외 content 블록 왕복은 범위 밖이다. 검증 결과·관측·이력은 change spec과 증거 기록에 둔다.

## 2. 실행 경로

`codemode run-code --code FILE`은 G 모드 경로이며 [ipc-protocol §1](ipc-protocol.md#1-실행-상태)의 상태 전이를 따른다.

1. **Validated:** FILE은 UTF-8이고 코드 상한 64 KiB 이하다. Start의 `input`은 늘 `null`이므로 실행 입력 누계 1 MiB를 넘지 않는다. §4의 등록 파일도 검증한다. 실패하면 Worker 없이 `rejected`·`InvalidRequest`다.
2. **Probed–Ready:** P0의 `probe` → `prepare` → `spawn` → Hello → `verify_ready` 경로를 쓴다. 관문 행 없음·불일치, `cleanup-uncertain*`·`stale-gate-row` 잠금은 Worker 생성 전에 거부한다. 행·잠금·Ready 판정은 [native-gate §4](native-gate.md#4-기능-인정)를 따르며, Ready 전에는 코드를 보내지 않는다.
3. **Running:** 세션은 `Profile::P0`, Start는 `{profile_id:"P0", payload:{kind:"javascript", code, input:null}}`이다. ToolCall은 §5로 중계한다.
4. **Stopping–Reaped:** `terminate_and_collect`로 회수하고 `HostSession::finish`의 ExecutionResult를 stdout에 JSON 한 줄로 낸다. exit 0은 `completed`이면서 cleanup이 `verified`일 때뿐이며 나머지는 1이다. 오류 문구는 가린다. 결과·정리·호출 상태와 실패 시 출력 처리는 [ipc-protocol §4–§5](ipc-protocol.md#4-메시지-본문과-상관관계)를 따른다.

## 3. Worker JS 표면(rquickjs 기준)

- 실행마다 새 Worker에서 Runtime 하나와 Context 하나를 쓰고, 끝나면 프로세스도 끝난다. 재사용하지 않는다.
- ECMAScript 표준 내장만 등록한다. 모듈 로더를 설정하지 않고 `loader`·`dyn-load`·`futures`·`allocator`·`rust-alloc`·`bindgen` feature를 쓰지 않는다. JS에 FFI·동적 모듈·파일·네트워크·프로세스·Shell API를 노출하지 않는다.
- 전역에는 `tools.call(server_id, tool_id, args)` 하나만 더한다. 호출은 동기이며 ToolCall 하나를 보내고 ToolResult를 기다린다. `args`가 일반 객체(Proxy가 아니고 prototype이 엔진의 `Object.prototype`이거나 null)가 아니면 ToolCall을 보내지 않고 `code="InvalidRequest"`인 `ToolCallError`를 던진다.
- `response_received`면 McpToolResult 객체(`content`, 있으면 `structuredContent`·`isError`)를 돌려준다. `not_dispatched`·`outcome_unknown`·`rpc_error`면 `name="ToolCallError"`, `code`가 ErrorCode 이름 또는 `"RpcError"`인 Error를 던진다. wire 본문과 호출 상관관계는 [ipc-protocol §4](ipc-protocol.md#4-메시지-본문과-상관관계)를 따른다.
- 스크립트 완료 값을 엔진 안 `JSON.stringify`로 직렬화해 `Result{output:{value, content:[]}}`로 보낸다. `undefined`는 `null`이다. 잡히지 않은 예외와 직렬화 실패는 `RuntimeError`(stage `Running`, 메시지 최대 1 KiB)다.
- 엔진은 `set_memory_limit(64 MiB)`와 `set_max_stack_size(256 KiB)`를 적용한다. stack 초과는 엔진 예외이며 잡히지 않으면 `RuntimeError`다. interrupt handler는 Start 수신부터 4초가 지나면 중단하고, 메모리 초과와 중단은 `ResourceLimitExceeded`다. `tools.call` 대기 중에는 interrupt가 돌지 않으므로 Host의 5초 deadline Cancel이 덮는다. 공통 P0 예산과 OS 메모리 집행은 [ipc-protocol §3](ipc-protocol.md#3-p0-상한)을 따른다.
- Worker 입력은 Start 하나, 기다리는 `call_id`에 맞는 ToolResult(최대 32), Cancel 하나만 허용한다. 입력 누계 상한은 Start·Cancel 프레임 상한 둘(각각 길이 머리 포함)에 브리지 1 MiB를 더한 값이다. ToolResult는 Host `HostSession`이 길이 머리·envelope까지 세어 브리지 1 MiB 안으로 막는다. 그 밖의 프레임은 `VerificationFailed`다. 순서·run·seq 검증은 [ipc-protocol §2](ipc-protocol.md#2-프레임과-envelope)를 따른다. 기존 27초 hard stop과 Cancel 종료 코드를 유지한다.
- `profile_id:"conformance"`는 JS를 거부한다. 시험 정책을 JS 실행 경로로 쓰지 않는다.

## 4. Mock Broker 등록·인가

- Mock Broker는 Host(cli) 안에 둔다. Worker는 `server_id`·`tool_id`·`arguments` 데이터만 보내며 MCP·인가·자격 증명에 의존하지 않는다.
- 컴파일된 카탈로그는 서버 `mock`의 `echo`·`annotated` 두 도구뿐이다. 실행 중 서버나 도구를 더하지 않는다. `echo`는 `{content:[{type:"text", text:<args JSON>}], structuredContent:args}`를 돌려주고, `annotated`는 annotations `readOnlyHint:true`를 가진 같은 동작의 도구다. 둘 다 파일·네트워크·프로세스에 닿지 않는다.
- 등록 파일은 git 제외 `.local/config/mock-broker.json`이며 형식은 `{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"}]}`다. 모르는 필드·중복 항목·카탈로그 밖 항목·link·reparse는 Validated 단계에서 거부한다. 파일이 없으면 허용 목록이 비어 모든 호출을 거부한다. allow 항목이 없는 서버는 등록되지 않은 서버이며 그 서버의 모든 호출을 거부한다.
- 루트는 [관문 인정표의 루트 규칙](native-gate.md#4-기능-인정)과 같이 실행 중인 `codemode.exe`의 canonical 경로로만 정한다. cwd·환경 변수·프로젝트 내용을 쓰지 않는다. 등록 파일은 실행 시작 때 한 번 읽어 고정한다.
- 판정은 `authorize(&Registration, server_id, tool_id) -> bool`이다. 입력에 annotations·설명·도구 출력·Worker 표시가 없으므로 이들은 서명 수준에서 권한을 주거나 넓히지 못한다. 허용되면 `mark_dispatched` 뒤 mock을 실행해 Response를 만든다. 거부되면 `NotDispatched{AuthorizationDenied, stage:"Running"}`이다.
- 도구 요청 32, 브리지 응답 누계 1 MiB(`HostSession` 누계), 실행 deadline 5초를 적용한다. 예산·오류 상태는 [ipc-protocol §3–§5](ipc-protocol.md#3-p0-상한)를 따른다.

## 5. Host 중계

- `Backend::write(&mut self, process, frame: &[u8]) -> bool`의 기본값은 false다. Start 뒤 열린 입력 송신 스레드로 프레임 하나를 보내며 Cancel과 같은 채널을 쓴다.
- `Backend::bridge(&mut self, process)`의 기본값은 아무것도 하지 않는 것이다. `run_bridged`만 Start 전에 불러 그 Worker의 출력 읽기를 중계용으로 바꾼다. 막힌 읽기는 콘솔 제어 신호면 `TimedOut`, 출력 예산 위반이면 `QuotaExceeded`로 깬다. fixture·conformance 읽기는 부르지 않아 동작이 바뀌지 않는다.
- `Sandbox::run_bridged(ready, session, payload, frames, broker)`는 `run`과 같은 거부 조건(fixture 정책·conformance 세션)을 쓴다. Start를 `send`한 뒤 실행 deadline까지 `frames`를 읽어 `session.receive`에 넘긴다.
- ToolCall이면 §4의 인가를 거쳐 `broker`를 부르고 `session.tool_result`의 프레임을 `write`한다. terminal 메시지나 EOF 뒤에는 `supervise`로 종료를 기다린다. deadline·신호는 기존 Cancel 경로로 가고, 프로토콜 위반은 `session.fail`과 정지·회수 순서로 이어진다. EOF 자체를 정상 결과로 보지 않으며 최종 결과는 §2와 [ipc-protocol](ipc-protocol.md#5-오류와-결과-상태)을 따른다.

## 알려진 결함

2026-12-10 마감 리뷰에서 찾았고, 소유자 결정(UI)으로 실제 MCP 연결 전 다음 change에서 고친다.

- **드라이브 변경 위반 누락(§2 4):** `run-code`는 회수 결과의 `CleanupReport.violation`(probe 뒤 드라이브 변경)을 결과에 반영하지 않는다. 실행 중 드라이브가 붙거나 빠져도 `completed`·exit 0일 수 있다. conformance는 같은 신호로 판정을 막는다.
- **stdout 예산 초과 오류 코드(§5):** stdout이 출력 예산을 넘으면 읽기 스레드가 멈추며 송신 쪽을 닫아, 중계 읽기는 `QuotaExceeded`가 아닌 EOF를 본다. 실행은 실패로 닫히지만, 위 §5의 `QuotaExceeded` 깨움이 의도한 `ResourceLimitExceeded`([ipc-protocol §3·§5](ipc-protocol.md#3-p0-상한))가 아닌 EOF 경로의 오류가 된다. stderr 초과만 `QuotaExceeded`로 깬다.
