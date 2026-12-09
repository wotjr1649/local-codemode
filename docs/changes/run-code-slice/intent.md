# run-code-slice 요구사항과 범위

상태: 초안(2026-12-09), 소유자 승인 전. 기술 계약은 [spec](spec.md), 파일·명령·순서는 [plan](plan.md), 진행 상태는 git 제외 `.work/devflow/run-code-slice.md`가 소유한다.

## 문제

[native-gate](../native-gate/intent.md)는 이 PC 키에서 이름 붙은 남은 위험이 있는 PASS로 닫혔지만, Worker는 컴파일된 fixture만 실행한다. 제품의 G 모드 `run_code`([D-5](../../specs/decisions.md#d-5)), 곧 생성 JS를 새 Native Worker에서 돌리고 도구 호출은 Broker 인가를 거치는 경로는 한 번도 끝까지 동작하지 않았다. JS 엔진도 아직 고르지 않았다([foundation spec §9](../local-codemode-foundation/spec.md#9-mcp-및-제한-javascript의-단계별-기능)). [D-7](../../specs/decisions.md#d-7)은 서비스 경유 네트워크 남은 위험을 "FFI·OS 모듈 없는 제한 JS 런타임과 Broker 인가"로 보완한다고 정했으므로, 그 보완은 이 두 가지가 실제로 있어야 성립한다.

## 원하는 결과

출시 결과는 하나다. `codemode run-code`가 주어진 JS를 관문 인정표 행으로 Ready를 확정한 새 Worker의 제한 JS 엔진에서 엔진 내부 메모리·시간 상한과 함께 실행한다. Worker의 도구 호출은 기존 IPC v1로 Host의 Mock Broker에 전달되고, 등록 파일의 명시 허용 목록으로만 인가된다. Host는 회수 확인을 포함한 ExecutionResult를 출력한다. 이를 위해 JS 런타임을 고정 기준으로 비교해 하나를 고른다.

## 영향받는 사용자·시스템

- 소유자: CLI 사용자, Mock Broker 등록 파일 작성자, 상승 세션 실행과 관문 행 승인 주체.
- crates: worker(JS 엔진 의존 추가, JS 실행), sandbox(실행 중 프레임 중계), cli(`run-code`, Mock Broker), protocol(상수와 시험만, wire 형식은 그대로).
- git 제외 로컬 데이터: 새 `.local/config/mock-broker.json`, `.local/config/gate-table.json`의 새 키 행.
- Worker·CLI 이미지 해시가 바뀌므로 기존 관문 행은 새 Release와 맞지 않는다([native-gate §4](../../specs/native-gate.md#4-기능-인정)). 새 키로 행을 다시 써야 P0 Ready가 가능하다.

## 제약

- [AGENTS.md](../../../AGENTS.md): 생성 코드는 새 Worker에서만 실행한다. Worker는 sandbox·MXC·MCP·자격 증명에 의존하지 않는다. MXC Native PSEC만 쓰고 fallback·관리자 권한 상승은 없다. Broker는 등록부터 모든 경로를 인가하고, annotations·프로젝트 내용·도구 출력은 권한을 주거나 넓히지 못한다. 외부 진단 전송은 없다.
- 새 의존성은 빌드·실행 전에 출처·해시·build script·feature·라이선스를 검토해 신뢰를 기록한다([workspace §2](../../specs/workspace.md#2-cargo와-패키지-경계)).
- 생성 JS에는 FFI·동적 모듈·파일·네트워크·프로세스·Shell API를 노출하지 않는다(foundation spec §9 M1).
- P0 상한([ipc-protocol §3](../../specs/ipc-protocol.md#3-p0-상한))은 바꾸지 않는다: 코드 64 KiB, 실행 5초, JS heap 64 MiB, Worker commit 128 MiB, 도구 요청 32, 브리지 응답 누계 1 MiB.
- Worker 정적 import는 기준선 안에 머문다. 기준선은 현재 관문 행 키의 Release Worker(SHA-256 `c5632969b39f…`, 행 `worker_sha256`과 일치)의 PE import 표로, 2026-12-09 읽기 전용으로 해석했다(delay import 없음): KERNEL32, WS2_32, ADVAPI32, ntdll, bcryptprimitives, `api-ms-win-core-synch-l1-2-0`, VCRUNTIME140, `api-ms-win-crt-{string,runtime,math,stdio,locale,heap}-l1-1-0`. 여기에 더해도 되는 것은 `api-ms-win-crt-*`뿐이다(plan C-16).
- 생성 코드 범위: native-gate E-07(행이 있는 P0 Ready도 생성 코드 실행을 허가하지 않는다)과 AGENTS.md(검토된 고정 자체 코드만 실행)가 적용된다. 이 change가 실행하는 JS는 검토된 고정 자체 작성 fixture 6개(plan C-17)뿐이다. 실제 JS와 모델이 생성한 JS는 소유자가 따로 범위를 승인할 때까지 실행하지 않는다.
- conformance harness는 동결 상태다(native-gate plan §2-30 d). 새 case를 만들지 않는다.
- 과설계 금지: 문서마다 약 5000 tokens 이하로 쓰고, 출시 결과는 하나이며, 추측성 옵션을 두지 않는다.

## 결정

- 2026-12-09 소유자(UI): 이 ID 하나로 (a) 런타임 선정과 (b) 첫 수직 슬라이스를 함께 한다.
- 2026-12-09 소유자(UI) Q-1: 런타임은 rquickjs 0.15.0(QuickJS-NG)이다. 근거는 [spec §1](spec.md#1-js-런타임-비교)이다.
- 2026-12-09 소유자(UI) Q-2 승인: 브랜치는 `run-code-slice`(BASE `a280473`)이다. CLI는 `codemode run-code --code FILE` 하나이고 입력은 늘 `null`이며, MCP Gateway stdio는 M2로 미룬다. Mock Broker 등록 파일은 `.local/config/mock-broker.json`이고 루트 규칙은 관문 인정표와 같다. 엔진 내부 시간 상한은 4초다.
- 2026-12-09 소유자(UI): QuickJS C 코드에 저비용 강화 묶음을 적용한다(rquickjs 자체는 고치지 않는다). 묶음은 MSVC·링크 강화(CFG·`/GS`·CET 호환), 정확한 버전 고정과 checksum 기록, 엔진 stack 한도, 고정 경계 fixture 단위 시험, 공개 보안 권고 확인이다([spec §6](spec.md#6-c-엔진-강화)). fuzzing은 AGENTS.md 개정이 필요해 별도 change로 둔다.
- 신뢰 검토(plan T-1)를 통과하기 전에는 내려받기·빌드·실행을 하지 않는다.

## 열린 질문

없음.

## 수용 기준

- [ ] AC-1 spec §1 비교표가 고정 기준마다 1차 자료와 판정을 갖고, Q-1 결과가 decisions D-8로 기록된다.
- [ ] AC-2 허용된 mock 도구를 한 번 부르는 JS가 `completed`, cleanup `verified`, 호출 0번 `response_received`로 끝난다.
- [ ] AC-3 등록되지 않은 도구, readOnlyHint가 붙은 도구, 도구 출력 속 권한 문구 뒤의 호출이 모두 `AuthorizationDenied`·`not_dispatched`로 끝난다.
- [ ] AC-4 엔진 메모리 64 MiB를 넘거나 엔진 시간 4초를 넘는 JS가 `failed`·`ResourceLimitExceeded`·cleanup `verified`로 끝난다(`timed_out`·`WorkerTerminated`가 아니다).
- [ ] AC-5 JS 전역에 모듈·파일·네트워크·프로세스 API가 없고, Release Worker의 정적 import가 허용 집합 안이며, Worker 의존 트리에 sandbox·MXC·MCP·자격 증명이 없다.
- [ ] AC-6 행이 없거나 맞지 않거나 잠금이 있으면 Worker를 만들기 전에 거부하며 코드를 전송하지 않는다.
- [ ] AC-7 기존 순수 검사, 동결 회귀 10 case, 비상승·상승 `smoke`가 회귀하지 않고, 새 키 행은 기존 절차로만 쓴다.
- [ ] AC-8 spec §6 강화 규칙이 산출물·시험·권고 확인으로 확인된다(plan C-18–C-20).

## 범위 / 제외 / 의존·권한

- 범위: 런타임 비교·선정, `run-code` CLI(설계는 일반 경로, 이 change의 실행은 고정 fixture 6개만), Worker JS 실행과 엔진 상한, 동기 `tools.call`, Host의 ToolCall/ToolResult 중계, Mock Broker 등록·인가, 계약 갱신.
- 제외: fuzzing(AGENTS.md 개정 필요, 별도 change), rquickjs·QuickJS-NG 소스 수정, 고정 fixture 6개 밖의 JS(실제 JS·모델이 생성한 JS) 실행, 실제 MCP 서버, 네트워크, 인증, 자격 증명; MCP Gateway stdio·`search_tools`·`get_tool_definition`; H 모드; 요청 간 캐시와 Worker 재사용; 동시 Worker 2개 이상; Promise 기반 `tools.call`, 모듈, 타이머; text가 아닌 content 블록의 왕복; 다른 OS; N-10–N-12; 새 conformance case; 서비스 경유 남은 위험(native-gate §8 (7)) 자체의 해소.
- 의존: native-gate 마감 상태(행 절차와 회귀 묶음), T-1 신뢰 검토 기록, operator assignment와 `change-check`.
- 소유자 권한이 필요한 효과: 의존성 내려받기와 첫 빌드(T-1 뒤), 상승 세션 실행과 `host-nested`, 관문 행 승인, 커밋·푸시. 그 밖의 Native 실행은 승인된 plan 명령만 한다.
