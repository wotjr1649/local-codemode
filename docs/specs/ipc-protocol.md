# IPC v1·실행 상태·결과 계약

- 출처: `codemode-protocol`과 sandbox 정책에 구현된 순수 계약이다. codec 검사([C-03](conformance.md#c-03), conformance 프로필 포함), 정책 검사([C-04](conformance.md#c-04)), 프레임 메모리 회귀([C-11](conformance.md#c-11))가 이 계약을 확인한다.
- 이 문서는 Worker 프레임·메시지·실행 상태·오류의 형식과 P0 상한 값을 소유한다. Windows pipe 배치·Ready 관측은 [native-gate](native-gate.md)가, Native 생성·감독은 [native-gate §6](native-gate.md#6-생성감독)이, conformance case와 명령은 [conformance](conformance.md)가, Gateway/Broker 예산과 외부 호출 처리는 해당 후속 change spec이 소유한다. 결정 배경은 [decisions](decisions.md)다.
- 증명 범위: P0 값의 OS 강제와 Ready·Reaped 조건, Job 기반 집행은 Native 관문이 판정한다. 관문 인정표 행은 그 행의 키와 관문(N-01–N-09)으로 관측한 조합만 인정하며, 그 밖의 키·조합에는 아무것도 인정하지 않는다([native-gate §4](native-gate.md#4-기능-인정)). JavaScript payload와 ToolCall 중계의 Native 실행은 고정 fixture 7개([run-code §6](run-code.md#6-고정-fixture와-기대))까지만 확인 대상이다. 실제 MCP Broker의 외부 호출 처리는 구현되지 않았고 어떤 행도 이를 증명하지 않는다. 판정 결과는 증거 기록에 둔다. 현재 구현에서 run_id 결합은 이름 대조뿐이고(실제 pipe·프로세스 결합은 native-gate), JSON-RPC 오류는 code만 호출 보고에 남으며, 취소와 경쟁해 버린 ToolCall은 `calls`에 나타나지 않는다. fake backend 결과는 OS 증거가 아니다.

## 1. 실행 상태

| 상태 | 허용되는 효과 | 다음 상태/실패 |
|---|---|---|
| Validated | Host 요청·예산 검증, run ID 발급 | Probed / 거부 |
| Probed | OS/계층/기능 확인 | Prepared / 거부 |
| Prepared | 정책·pipe·전용 자원 준비, 제한 구성 | Bootstrapping / 정리 |
| Bootstrapping | 고정 Worker만 생성, Native 제한·감독 적용 | Ready / 종료·정리 |
| Ready | Host가 실제 계층·제한을 확인하고, 실행마다 관측할 수 없는 상속·전용 채널 등은 [D-4](decisions.md#d-4) 행 대조로 확인 | Running / 종료·정리 |
| Running | 이 시점부터 생성 코드/입력 전달, Broker 요청 가능 | Stopping |
| Stopping | 신규 호출 금지, 실행 종료·진행 중 호출 상태 수집 | Reaped / CleanupFailed |
| Reaped | 프로세스 소멸·핸들/전용 자원 회수 확인 | 최종 결과 1회 |

Worker가 보낸 Hello/Ready는 버전·생존 확인만 한다. Host는 자기 OS 관찰로 Ready 조건을 확정하며, 실행마다 관측할 수 없는 성질은 [D-4](decisions.md#d-4)의 행과 실행 시 대조로 대신한다. Ready 이전에는 코드·실제 도구 입력·인증 정보를 전송하지 않는다. 성공 결과도 Reaped 확인 전에는 최종 성공으로 보고하지 않는다.

## 2. 프레임과 envelope

프레임은 4바이트 big-endian 길이와 해당 길이의 UTF-8 JSON으로 한다. 최대 길이를 검증한 뒤에만 버퍼를 확보한다. 객체의 중복 key·알 수 없는 필드/메시지·비정상 UTF-8·불완전/과대 프레임·깊이 초과·버전 불일치·역순·중복 request ID·다른 run ID는 거부하고 종료한다. 길이 제한 외 JSON 깊이는 32, 누적 수신 바이트도 제한한다. 메시지당 처리 후 상태 전이를 확인한다.

공통 envelope는 `version=1`, `run_id`, `seq`, `kind`, `body`다. 각 송신 방향 seq는 0부터 정확히 1씩 증가한다. JSON 깊이 32는 envelope를 포함한 프레임 전체 기준이다. 메시지는 Worker `Hello`, Host `Start`, Worker `ToolCall`/`Result`, Host `ToolResult`/`Cancel`, 양방향 `Error`다. Hello는 한 번, Start는 Ready 이후 한 번, terminal Result/Error는 한 번이다. Native 관문 단계(M0)에서는 ToolCall이 금지이며 받으면 `VerificationFailed`다. P0 `run-code`([run-code](run-code.md))에서는 ToolCall을 실행마다 32회까지 허용하고, Worker는 Start 하나, 기다리는 call_id의 ToolResult(최대 32), Cancel 하나만 이 순서로 받으며 그 밖의 프레임은 `VerificationFailed`다. 호출 ID는 실행 내 유일하며 한도·큐를 소모한다. 종료 이후 응답·EOF·잘린 프레임은 성공으로 해석하지 않는다. Host crash에 대한 정리는 IPC EOF만 의존하지 않는다.

## 3. P0 상한

다음 값은 **초기 제품 프로필 P0 제안**이며([D-4](decisions.md#d-4) 시험 정책도 같은 값을 쓴다) 성능 보장이나 SDK가 제공하는 기능이라는 주장이 아니다. 소스/API에 근거한 강제 수단은 [native-gate](native-gate.md)가, 고정 Worker 시험은 [conformance](conformance.md)가 정하며 Native 관문에서 실제 강제를 검증한다. 강제 불가면 관문을 통과하지 못한다. 값 변경은 프로필 개정·관련 증거 재검토 대상이다. 모델/Worker가 값을 늘리거나 0/무제한으로 바꿀 수 없다.

| 항목 | P0 상한 | 집행/판정 |
|---|---:|---|
| 생성 코드 | 64 KiB | Host가 Start 이전 검증 |
| 한 프레임 | 1 MiB | 양측 decoder의 할당 전 검사 |
| 실행 입력 누계 | 1 MiB | 코드+초기 데이터; 브리지 유입은 별도 누계 |
| 결과/진단 및 브리지 응답 누계 | 각각 1 MiB / 실행 | Host가 원본 수신량부터 계산, 초과 즉시 실패; 자르며 성공시키지 않음 |
| 실행 wall time | 5초 | Start 시각부터 Host monotonic 감독; MCP 대기 포함 |
| 준비 / 종료 확인 | 각각 10초 / 5초 | 별도 monotonic deadline; 초과 시 실패/잔존 확인 |
| Worker 프로세스 메모리 | 128 MiB | Windows의 강제 가능한 process commit 지표(외부 Job의 프로세스별 commit 한도); Working Set 측정과 구분 |
| JS heap | 64 MiB | 엔진 메모리 한도(`set_memory_limit`), OS 메모리 한도와 함께 적용; 초과는 `ResourceLimitExceeded` |
| 엔진 시간 | 4초 | Worker의 엔진 interrupt, Start 수신부터; 초과는 `ResourceLimitExceeded`. `tools.call` 대기 중에는 돌지 않아 실행 wall time의 Host deadline Cancel이 덮음 |
| Worker 프로세스 수 | 1 | Worker 전용 Job 활성 프로세스 1로 OS가 생성 제한(외부 Job 2는 보조); 간접 생성 별도 차단 |
| 도구 요청 / 큐 / 동시 Worker | 32 / 32 / 1 | Host admission; M0 도구 수는 0, P0 `run-code`는 32; 초과는 즉시 거부. native-gate `concurrent-isolation`의 conformance 전용 프로필만 동시 Worker 2(다른 값은 같음, [D-6](decisions.md#d-6)) |

유휴 IPC의 느린 전송도 준비/실행 deadline을 넘길 수 없다. 무한한 프레임/작은 로그/알림도 누계와 시간을 소모한다. Host/다운스트림 브리지 메모리는 유한 큐·프레임·결과 상한으로 제한하며 Worker의 128 MiB에 포함됐다고 주장하지 않는다. 여러 Host 프로세스의 전역 동시성·외부 서버 메모리까지 한 프로세스 상한이 보장하지 않는다. 4/8/16 동시성은 별도 명시된 시험 프로필에서 검증하고 제품 프로필을 묵시적으로 확장하지 않는다. 프레임 codec 구현 때 측정한 1 MiB 프레임 decode의 Host 힙 증폭은 보존 용량 기준 최대 약 x16.5였다(할당기 오버헤드·decode 사본 제외). P0는 노드 수 상한을 두지 않고 이 증폭을 Host 브리지 메모리 계획에 포함하며, 측정 회귀 검사([C-11](conformance.md#c-11))로 x24 미만을 유지한다.

## 4. 메시지 본문과 상관관계

`run_id`는 Host가 생성한 128비트 난수의 소문자 hex 32자, `seq`와 `call_id`는 JSON 정수 `0..2^32-1`이다. call_id는 Worker가 0부터 증가시키며 되돌리거나 재사용하지 않는다. server_id/tool_id는 신뢰 설정에 귀속된 UTF-8 문자열 각 1–128바이트이며 제어 문자를 허용하지 않는다. JSON 값은 위 깊이/바이트 예산을 따른다. 아래 필드는 모두 필수이고 추가 필드는 거부한다. enum 분기에서 명시된 필드만 허용한다.

| kind / 방향 | body 계약 |
|---|---|
| Hello / W→H | `{protocol_version:1, worker_build_id:string}`. build ID는 최대 64 ASCII자 진단값이며 실제 binary 해시 확인을 대신하지 않음 |
| Start / H→W | `{profile_id:"P0"|"conformance", payload:Payload}`. `conformance`는 [D-4](decisions.md#d-4) 시험 정책이며 native_fixture만 허용한다. Payload는 `{kind:"native_fixture", fixture_id:string, input:Json}` 또는 후속 `{kind:"javascript", code:string, input:Json}`. fixture_id는 검토된 고정 자체 Worker manifest의 최대 64 ASCII자 ID만; 임의 실행 이미지/경로/명령 없음. M0는 javascript 거부. P0 `run-code`는 javascript 허용(`conformance`는 계속 거부) |
| ToolCall / W→H | `{call_id:u32, server_id:string, tool_id:string, arguments:JsonObject}` |
| ToolResult / H→W | `{call_id:u32, outcome:CallOutcome}`. CallOutcome은 `{status:"response_received", result:McpToolResult}` 또는 `{status:"not_dispatched"\|"outcome_unknown", error:ErrorBody}` |
| Result / W→H | `{output:{value:Json, content:ContentBlock[]}}`. 순수 연산은 content 빈 배열. JS 최종 반환은 이 output 구조로 검증하며 임의 객체를 자동 MCP 블록으로 승격하지 않음 |
| Cancel / H→W | `{reason:"user"\|"deadline"\|"shutdown"\|"violation"}`. 해당 run 전체 대상, 개별 도구 취소 통지는 Host가 별도 관리 |
| Error / 양방향 | ErrorBody는 `{code:ErrorCode, stage:string, message:string}`. stage는 위 상태 이름, message는 가린 UTF-8 최대 1 KiB. code는 §5의 닫힌 오류 목록이며 Worker는 자신의 입력/Runtime/자원 실패만 보고할 수 있음 |

`McpToolResult`는 협상 버전의 `content`와 선택 필드 `structuredContent`/`isError`/`_meta`를 손실 없이 보존한 객체다. ContentBlock은 해당 버전의 text/image/audio/resource_link/embedded resource 등을 구분하는 닫힌 union이다. JSON-RPC 오류는 tool isError로 바꾸지 않고 `{status:"response_received", rpc_error:{code:integer,message:string,data?:Json}}`라는 CallOutcome 분기로 운반한다. message/data는 가린 값이며 원격 오류 분류로도 보존한다. 미지원 버전/종류는 [gateway §5](gateway.md#5-mcpjs-단계별-기능과-보존)의 단계별 기능에 따라 명시 오류다. resource 도구 결과 보존은 resources/read 지원 선언이나 URI 자동 fetch를 뜻하지 않는다.

활성 호출 map은 Host가 실제 pipe/run과 call_id를 결합해 소유한다. 여러 호출의 ToolResult는 역순 도착해도 call_id에 귀속한다. 미발행 ID·중복 응답은 프로토콜 위반이며 한 번 완료된 호출을 재완료하지 않는다. Worker의 Result/Error가 활성 호출 중 도착하면 성공을 거부하고 Stopping으로 전환해 각 외부 호출의 확정/불명 상태를 수집한다. 취소 이후 늦은 결과는 Host의 증거 상태만 갱신하고 Worker에 전달하거나 실행을 성공으로 바꾸지 않는다. Error/Cancel 자체에 응답을 요구하는 루프는 없다.

최종 `ExecutionResult`는 **Host만** 생성하며 `{run_id, status, output?, error?, cleanup, calls}`를 담는다. status/cleanup은 §5 enum이고, calls는 call_id별 §5 외부 호출 상태·원격 오류 분류·가린 실패 정보를 포함한다. output은 정상 Result가 있어도 completed+cleanup verified일 때만 성공 출력으로 전달한다. 실패 시 존재했던 출력은 성공 결과로 공개하지 않고 가린 로컬 진단으로만 남긴다. Worker는 cleanup·외부 dispatch 상태를 확정할 수 없다. optional 필드가 없는 경우와 JSON null은 구분하고 codec 검사(C-03)에 이 계약을 그대로 반영한다.

## 5. 오류와 결과 상태

공통 Native 오류는 `UnsupportedHost`, `MissingCapability`, `PolicyNotEnforceable`, `IsolationSetupFailed`, `VerificationFailed`, `ResourceLimitExceeded`, `WorkerTerminated`, `CleanupFailed`다. 프로토콜 위반은 `VerificationFailed`의 단계/원인으로, Broker 거부는 별도 `AuthorizationDenied`, 인자 오류는 `InvalidRequest`, 지원하지 않는 MCP 기능은 `UnsupportedFeature`, JS 실행 예외는 `RuntimeError`로 구분한다. Worker가 보낼 수 있는 ErrorCode는 `InvalidRequest`/`VerificationFailed`/`ResourceLimitExceeded`/`RuntimeError`뿐이며 다른 코드나 잘못된 stage는 위반이다. OS별 상세 원인은 가린 로컬 증거에 남기고 오류 메시지로 비밀·개인 경로·도구 본문을 내보내지 않는다.

실행 결과는 `completed / rejected / cancelled / timed_out / failed`와 로컬 정리 `verified / failed / unknown`, 각 외부 호출 상태를 분리해 담는다. `completed`는 정리 verified와 정상 terminal 응답을 모두 요구한다. 겹친 오류는 정리 실패를 가리지 않고 원래 원인도 보존한다. 입출력 절단을 정상 성공으로 포장하지 않는다.

외부 호출은 `not_dispatched → dispatched → response_received`와 `cancel_requested`, `outcome_unknown`을 구분한다. Host가 쓰기 전 거부한 경우에만 not_dispatched다. 취소 뒤 미완료 호출은 cancel_requested를 유지한다. 회수 deadline을 넘기면 관측이 정상이어도 정리는 failed다. 전송 뒤 상태의 해석과 재시도 금지 같은 Broker 동작은 해당 후속 change spec이 소유한다.
