# Gateway·Broker 설계 입력

- 이 문서는 아직 구현하지 않은 Gateway·Broker(M2 이후)의 설계 입력이며 어떤 실행 권한도 주지 않는다. 해당 M2·M3 change spec이 다시 기술하고 승인한다(M4·M5 입력은 그 단계의 change spec이 다시 기술한다). 이 문서만으로 구현·실제 MCP 연결·실행 범위가 늘지 않는다.
- 현재 결정과 계약이 이 문서보다 앞선다: [D-5](decisions.md#d-5), [D-9](decisions.md#d-9)–[D-12](decisions.md#d-12), [product §3–§6](product.md#3-단계). M2 전까지는 [run-code §4](run-code.md#4-mock-broker-등록인가)(Mock Broker는 cli 안)와 IPC v1([ipc-protocol](ipc-protocol.md))이 유효하다. Gateway는 library crate `codemode-gateway`의 별도 실행 파일 `codemode-gateway.exe`이고, 관문 core `codemode.exe`와는 버전 있는 좁은 중계 계약으로만 통신한다([D-11](decisions.md#d-11)).

## 1. 실행 모드

- Gateway는 여러 프로젝트와 MCP 서버가 재사용하는 로컬 MCP 서버이며 개별 프로젝트나 downstream MCP 서버의 수정·Code Mode 구현을 요구하지 않는다([R-01](product.md#r-01)). Host 연결은 stdio이고 상주 서비스·웹 관리 서버는 만들지 않는다.
- 세션마다 코드 실행 소유자는 정확히 하나다. Host 내장 Code Mode(Claude Code·Codex)와 이 제품의 `run_code` 가운데 하나만 활성이어야 한다([D-5](decisions.md#d-5), [R-16](product.md#r-16)).

| 모드 | 공개 도구 | 생성 코드 실행 | 보안 주장 | 배포 조건 |
|---|---|---|---|---|
| G(기본) | `search_tools(query, cursor)`, `get_tool_definition(server_id, tool_id)`, `run_code(code, input)` 정확히 셋 | 새 Native Worker([native-gate](native-gate.md)) | Worker 격리는 관문 인정표 행(N-01–N-09, [native-gate §8](native-gate.md#8-수용-시험과-남은-위험))이 있는 조합에서만, Broker 인가는 [N-10](#n-10) PASS 뒤에만 | Host 내장 Code Mode OFF. 같은 downstream 서버를 Host에 직접 등록하지 않음 |
| H(선택, 사용자 설정) | Broker가 인가한 downstream 도구를 도구마다 개별 MCP 도구로. `run_code` 없음. `search_tools`·`get_tool_definition`은 M2 spec 개정·감사 전까지 노출하지 않음(§7 10) | 제품은 실행하지 않음. Worker 없음. 결과는 Host 코드로 흐름 | 코드 격리 주장 없음. Broker 인가·자격 증명 보관·요청별 예산만([N-10](#n-10)) | Host 내장 Code Mode ON 전제. 꺼져 있으면 Host가 Broker-direct 도구를 직접 호출하며 이는 허용·인가되지만 H 측정·주장에서 뺌. 같은 downstream 서버를 Host에 직접 등록하지 않음 |
| X(보류) | Codex `direct_only_tool_namespaces`로 G와 Host Code Mode를 섞는 방식 | — | — | 해당 Codex 기능이 안정될 때까지 보류하고, 안정된 뒤 다시 검토 |

- 한 세션에서 G와 H 도구 집합을 함께 노출하지 않는다. 모드는 세션 중 바뀌지 않으며, 모드 때문에 tools 변경 알림(listChanged)을 보내지 않는다.
- 어느 모드에도 Broker를 거치지 않는 경로는 없다. H의 Broker-direct 도구는 G와 같은 Broker 판정 함수(§2)와 요청별 admission·예산(§3)을 쓴다. Broker를 우회하는 passthrough는 만들지 않으며 이후 추가하는 경로도 공통 Broker를 거친다.
- 배포 조건은 제품이 강제할 수 없다. doctor는 확인할 수 있는 범위에서 경고하고 확인하지 못한 항목은 `UNVERIFIED`로 보고한다. Host에 같은 서버가 직접 등록되면 그 경로의 호출에는 Broker 보장이 없다.
- G에서 Host 내장 Code Mode가 켜져 있으면 Host 코드가 `run_code`를 부르는 중첩이 된다. Worker 보장은 약해지지 않지만 배포 조건 위반이며, 그 결과를 G 측정·주장에 쓰지 않는다.
- H에서는 Worker를 만들지 않으므로 Worker 격리([native-gate](native-gate.md))가 해당하지 않는다.

**모드 선택.**

- 모드는 신뢰된 사용자 수준 설정(프로필)의 단일 값이며 기본은 G다. 프로젝트 파일·`.mcp.json` 실행 인자·환경 변수·도구 출력·Worker는 모드를 정하거나 바꿀 수 없다. 실행 인자와 환경 변수는 설정값과 대조하는 힌트로만 쓴다.
- 프로필의 필드·위치·schema(기대 Host 포함)와 한 Gateway를 여러 Host가 함께 쓸 때의 처리는 M2에서 정한다(§7 12).
- 환경 변수 힌트는 프로세스 시작 때 한 번 대조한다. clientInfo는 그것을 실은 모든 요청에서 대조하며, 불일치면 거부하고 없으면 `UNVERIFIED`다. MCP 세대는 [product §4](product.md#4-mcp-버전-원칙)와 §9를 따른다.

| 힌트 대조 결과 | 처리 |
|---|---|
| 확정적 모순: G인데 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`을 상속함, 또는 clientInfo의 Host 이름이 프로필의 Host와 다름 | 시작(clientInfo는 그 요청)을 거부한다. 거부 메시지는 원인 변수와 해결 방법(shell 환경이나 사용자 설정에서 그 변수를 지우기, 또는 프로필을 H로 바꾸기)을 적는다. 이 규칙은 아래 알려진 오탐을 감수한다(소유자 결정) |
| 힌트 없음 | doctor가 `UNVERIFIED`로 보고하고 Gateway는 진행한다 |
| 힌트 일치 | 진행한다. 일치는 권한을 주지 않으며 배포 조건 충족의 증명도 아니다 |

| Host | 볼 수 있는 힌트 | 알려진 오탐·미탐 |
|---|---|---|
| Claude Code | stdio MCP 서버에 사용자 shell 환경을 기본으로 넘기므로 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`와 `CLAUDECODE`가 보일 수 있다. clientInfo는 Host가 스스로 신고한 값이다 | 오탐(값이 `1`이어도 Host Code Mode가 꺼진 경우): managed 설정의 `0`과 shell의 `1`이 함께 있음; `REPL` deny 규칙, `--disallowedTools REPL`, `--restricted`; 지원하지 않는 모델이나 표면(VS Code 패널, Desktop 앱, 비대화형 실행). 미탐: `~/.claude/settings.json`의 env에서만 켠 값(MCP 자식 프로세스에 전달되는지 UNVERIFIED); `CLAUDE_CODE_MCP_ALLOWLIST_ENV=1`이 그 변수를 걸러냄 |
| Codex | 공개 소스 rust-v0.174.0 분석 기준: stdio 서버 환경을 비운 뒤 `DEFAULT_ENV_VARS` 허용 목록, `mcp_servers.<id>.env_vars`로 지정한 변수, `mcp_servers.<id>.env` 값, CA 관련 변수만 넣고 상속 불가 변수를 제거하므로 모드 힌트가 없다. clientInfo는 `codex-mcp-client`로 신고한다 | 환경 변수 힌트 없음. 실제 동작은 §9에서 관측한다 |

## 2. 서버 등록·인가

- **등록:** 신뢰된 사용자/Host 설정에서만 서버 ID, 실행 이미지/인자 또는 원격 origin/허용 redirect, 계정/tenant/자격 증명 범위와 도구별 허용 대상을 등록한다. 저장소·Worker·MCP 응답은 서버를 덮거나 권한을 더할 수 없다([R-08](product.md#r-08)). 프로젝트의 임의 설정 파일을 탐색해 실행하거나 도구 결과의 endpoint·명령을 따라가지 않는다. 기존 MCP 프로세스의 시작 자체가 사용자 권한 실행이므로 시작 전에 구성의 출처와 승인 범위를 검증한다. 합성 서버도 고정 로컬 등록과 허용 목록 인가를 거친다([product §3](product.md#3-단계)).
- **자격 증명:** Gateway만 소유하며([D-11](decisions.md#d-11)) Worker·코드·동적 정의·로그에 넣지 않는다.
- **교집합 규칙:** 모든 호출은 `사용자 ∩ Host ∩ 세션 ∩ 서버 ∩ 도구`와 의미·인자·경로/원격 대상·예산의 교집합이다. 검색·정의 조회·직접 도구 경로(H Broker-direct 포함)·Worker·resource/prompt 라우팅에 같은 판정 함수를 적용한다. Worker 요청은 실행에 귀속한 실제 전용 IPC로 받은 것만 판정한다. 요청이 발견할 수 있는 도구도 인가 범위 안이어야 한다.
  - MCP annotations/설명·Worker의 승인 표시·Host 이름 문자열은 권한을 주지 않는다. Host가 스크립트나 `run_code`를 승인했거나 Host 권한 규칙(도구 이름 단위)이 허용했다는 사실도 개별 호출의 Broker 판정을 대신하거나 넓히지 않는다(MCP client best-practices(2026-07-28)의 "Approving the script does not grant blanket approval for every tool call"과 같은 원칙). schema 검사는 의미 검사를 대신하지 않는다.
  - core가 Gateway가 알린 허용 호출 집합 밖의 ToolCall을 거부해도 그 집합은 대조용이며 권한 근거가 아니다([D-11](decisions.md#d-11)).
- **첫 실제 연결:** 사전에 검토한 조회 서버/계정/대상/도구/인자만 허용한다(명시적으로 허용한 읽기 전용 범위, [R-09](product.md#r-09)).
  - 생성·수정·삭제·Shell·범용 코드 실행·파일 변경·권한 확대·임의 URL 탐색을 허용 목록에 우회 등록하지 않는다. 읽기 전용 주석이나 도구 이름을 보증으로 믿지 않으며, 쓰기처럼 보이지 않는 도구 이름도 효과를 검토한다.
  - 경로 도구는 정규화 뒤 최종 대상·링크·대소문자/별칭·변경 경쟁까지 서버의 실제 의미에 맞게 확인해야 한다. 원격 서버가 그 경계를 강제/확인할 수 없으면 그 도구는 초기 지원에서 뺀다.
  - downstream 서버 자체의 코드와 부작용까지 Worker 격리가 보호한다고 주장하지 않는다. 조회 결과와 서비스 자체 부작용 위험은 별도 승인 대상이다.
  - 실제 서버 연결은 구체 계정/도구 정책을 명시한 후속 change가 허용 범위를 확정한다. M4 진입에는 [N-10](#n-10) PASS와 그 정책(서버·실행 구성·계정·대상·도구·인자)의 소유자 확인이 필요하다.
- **서버 격리:** 서버별 세션·인증·token audience를 격리하고, 결과나 서버 변경 알림으로 이미 승인된 권한을 늘리지 않는다. tools/list 변경은 현재 메타데이터 무효화와 재검토를 일으킨다. 승인된 endpoint로의 호출에 제품 진단·다른 서버의 데이터/토큰을 섞지 않는다([R-13](product.md#r-13)).

## 3. 예산

- **admission:** Host 프로세스 전체에서 Gateway의 활성 요청은 1개, 대기 큐는 32개다. `search_tools`·`get_tool_definition`·`run_code`와 H의 Broker-direct 도구 호출이 모두 여기에 든다. Broker-direct 호출 하나가 요청 하나다. Host 코드가 병렬로 부른 호출도 활성 1·대기 32를 따르므로 직렬화되거나 대기 deadline으로 거부된다. 대기 요청도 접수부터 5초 안에 처리를 시작하지 못하면 거부한다.
- **요청 소유 budget:** 요청마다 입력 1 MiB·출력 1 MiB·브리지 수신 누계 1 MiB·downstream 요청 32회다. Worker/브리지의 바이트·호출 수는 이 budget에서 계속 누적하며 중간 단계 전이로 카운터를 초기화하지 않는다.
- **deadline:** `search_tools`·`get_tool_definition`·H Broker-direct 호출은 처리 시작부터 5초다. `run_code`는 입력 검증·probe·prepare·Ready까지 준비 10초, Start 전송 때 활성화하는 실행 5초(모든 MCP/브리지 대기 포함), 별도 회수 5초다. 대기 큐를 빼면 최대 단계 시간은 준비 10초+실행 5초+회수 5초이며, 준비에 6초 걸려도 성공한 Ready 뒤 실행 5초를 쓸 수 있다. 어느 단계가 일찍 끝나도 다른 단계의 상한을 늘리지 않는다. Host 입력 수신 전후의 느린 프레임도 admission/준비 deadline과 크기 한도로 제한한다.
- **차감:** `search_tools`의 tools/list 각 페이지, 정의 조회의 downstream 요청, 이후 인가된 resource/prompt 호출은 downstream 전송 1회씩 차감한다. 실제 전송이 없는 로컬 연산은 원격 호출 수를 차감하지 않아도 요청/큐/deadline/입출력 예산을 쓴다. 거부 요청에도 admission/입력 검사 비용과 한도를 적용하며 원격 호출 수는 전송 시작 때 차감한다. 초과하면 잘라서 성공하지 않고 명시 오류로 끝낸다. decoder/HTTP body도 누계 검사 전에 전체를 무제한 할당하지 않는다.
- **캐시 없음:** 요청 간 검색/정의 캐시를 두지 않는다([product §5](product.md#5-보류-항목과-해제-조건)). 처리 중 메타데이터는 그 요청의 수신/출력 예산 안에서만 보유하고 요청이 끝나면 버린다. 제품 캐시는 총 바이트/항목/퇴출 계약을 spec에 더한 뒤에만 도입한다. 성능 비교의 Host/모델 캐시는 제품 캐시와 구분해 계속 측정한다.
- **알림:** 비동기 변경/진행 알림은 활성 요청에 귀속할 수 있으면 그 수신 예산을 쓴다. 요청 밖 알림·control 메시지는 MCP 연결별 5초 고정 구간에 32개·1 MiB 상한과 큐 32개를 적용하고, 초과/파싱 위반이면 그 연결을 닫으며 재승인 전에는 자동 재시작하지 않는다. tools 변경으로 현재 메타데이터가 무효화되면 그 요청은 명시 오류로 끝내고 동기 무한 재탐색을 하지 않는다.
- **연결:** 세션별 허용 서버 연결은 최대 32개다. 주어진 연결/요청 밖에 별도 미계상 탐색 경로를 두지 않는다.
- **의미:** 반복 요청의 평생 총량을 제한하는 뜻은 아니다. 유한한 활성/대기/단위 요청·알림 상한과 요청 간 캐시 부재로 메모리·작업량을 통제한다. 모든 관련 한도는 P0의 일부이며([ipc-protocol §3](ipc-protocol.md#3-p0-상한)), core는 격리 정책·P0 상한·실행별 호출 예산을 Gateway 입력과 무관하게 정한다([D-11](decisions.md#d-11)).

## 4. 외부 호출 의미

- 외부 호출 상태와 실행 결과 상태의 목록은 [ipc-protocol §5](ipc-protocol.md#5-오류와-결과-상태)가 소유한다.
- 전송 시작 뒤 응답 손실·취소·서버 crash는 효과가 없었다고 추정하지 않는다. MCP cancellation 통지는 강제 종료·부작용 취소 보장이 아니다.
- 읽기 전용 호출도 자동 재실행하지 않으며, 사용자가 불명 상태를 보고 새로 요청하게 한다(비멱등·결과 불명 호출의 자동 재호출 금지, [product §5](product.md#5-보류-항목과-해제-조건) Replay).
- 외부 MCP 취소·확정 결과·결과 불명은 Worker 종료와 구분한다([R-12](product.md#r-12)). 외부 서버를 종료하는 권한은 Worker 종료 권한과 다르다.

## 5. MCP·JS 단계별 기능과 보존

| 단계 | 제공·검증 | 아직 제공하지 않는 기능의 처리 |
|---|---|---|
| M0 Native | 고정 자체 Worker, IPC·정책·예산·종료([native-gate](native-gate.md)) | JS/MCP 실행 없음 |
| M1 JS | [D-8](decisions.md#d-8) 엔진의 순수 연산·입출력, mock `tools.call`([run-code](run-code.md)) | JIT·FFI·동적 모듈/파일/네트워크/Shell/플러그인 없음 |
| M2 합성 Gateway | stdio Gateway의 점진적 검색·정의·코드 실행, 고정 합성 MCP 서버와 mock 브리지, H Broker-direct(mock)와 모드 선택·힌트 대조, §3 탐색/알림/큐 한도·무캐시·전체 결과 보존, 두 세대 계약 시험, 합성 도구만 쓰는 Host smoke(§9) | 실제 서버·인증 없음. 로컬 mock은 실제 MCP·인가 증거가 아니다 |
| M3 인가 | 서버 등록/시작/인증부터 모든 경로(H Broker-direct 포함)의 교집합, 인자/대상 의미, 위조·권한 확대·링크/경쟁, 대상/audience 격리, 취소·불명·자동 재시도 없음. 실제 계정 없이 합성 mock으로 [N-10](#n-10) 통과 | 실제 MCP는 여전히 차단 |
| M4 실제 조회 | 승인된 읽기 전용 서버 하나([product §3](product.md#3-단계)). downstream stdio/Streamable HTTP의 협상·페이지·변경 알림·text/image/audio/resource/structured·진행/취소·오류·인증/세션, [N-11](#n-11)과 공통 인가·예산 | resources/prompts는 명시적 미지원: 광고하지 않고 요청 시 표준 오류 |
| M5 Windows 검증판 | 두 Host의 실제 경로(G/H 모드별), 배포물·지원표·무전송·회귀, [N-12](#n-12) | 미검증 OS/CPU/Host 조합의 지원 선언 없음 |

- 실제 MCP 도구 이름과 입출력 schema는 M2 change가 고정한다. 전체 schema를 매번 context에 주입하지 않고 필요할 때만 정의를 돌려준다. 아직 고르지 않은 실제 서버 명령을 실행 가능한 것처럼 정하지 않는다.
- **호환 시험(M4–M5):** 초기화/버전 협상·capabilities, 페이지네이션, tools 변경 알림, JSON-RPC 오류와 tool isError 구분, text/image/audio/structured 결과, 진행·취소, 인증/세션 격리, transport 종료. 지원 세대는 [product §4](product.md#4-mcp-버전-원칙)와 [D-10](decisions.md#d-10)이고 실제 Host/SDK가 협상한 세대별 증거로 고정한다(§9). 지원 버전 불일치를 무시하지 않는다. Streamable HTTP의 origin/인증/세션 처리와 로컬 stdio 수명주기는 따로 검사한다.
- **보존:** 모든 콘텐츠 블록의 type/순서/메타데이터를 유지하는 명시적 중간 표현을 쓴다. Worker 경유 binary는 예산에 드는 base64/타입 정보로 처리하고 최종 MCP 응답에서 지원 타입으로 복원한다. URL을 자동 fetch하거나 image/audio를 text로 조용히 버리지 않는다. 버전/유형/크기를 처리할 수 없으면 dispatch 전에 거부하거나 응답 수신 뒤 명시적 오류로 표시하고, 이때 원격 효과 상태를 보존한다(성공 텍스트로 평탄화하지 않음). Runtime 간 변환과 보유한 정의에도 같은 한도를 적용한다. 결과 계층(개정별 MCP 어댑터·Gateway 제어 결과·Worker 데이터 계약)은 [D-11](decisions.md#d-11), 현재 IPC v1의 결과 형식은 [ipc-protocol §4](ipc-protocol.md#4-메시지-본문과-상관관계)다.
- **JS:** 제품을 Rust로 구현한다는 선택이 제3자 SDK/인터프리터의 내부 구현 언어까지 Rust로 보증하지 않는다. 신뢰된 Rust Native binding과 생성 JS의 FFI 금지는 구분한다. Runtime API를 숨긴 것만으로 Native 차단 시험을 대신하지 않는다. 엔진 선정 기준은 [workspace §2](workspace.md#2-cargo와-패키지-경계)다.

## 6. 주장 규칙과 측정

- **비교 조건:** O(Host Code Mode OFF, Gateway 없이 직접 MCP), Native(Host 내장 Code Mode가 MCP를 직접 호출), G(Host Code Mode OFF), H(Host Code Mode ON, Broker-direct). 비교 시점·비열등 여유·반복 횟수와 측정값의 위치는 [product §6](product.md#6-가치-측정)이다.
- Claude Code·Codex의 Host 버전·모델·모드 설정·작업 세트·반복 수를 고정해 기록하며, 결과는 그 버전에만 해당한다.
- 기준선은 직접 MCP, 두 Host의 동적 탐색, 고정 버전의 Host 내장 Code Mode다. 두 Host에서 전체 토큰(정의·재시도·one-shot 재주입 포함)·코드 생성/검색 overhead·캐시·결과 비용과 정확성·지연·메모리·동시성을 보고한다. Native 준비·JS·MCP·모델/검색/캐시 비용을 분리하고, 정확성이나 차단을 낮춰 목표를 맞추지 않는다. 정량 목표와 유한 부하 프로필은 후속 change가 고정하며, 동시성 프로필은 [product §5](product.md#5-보류-항목과-해제-조건)의 보류를 따른다(별도 시험 프로필 없이 동시 16을 켜지 않는다).
- G가 Host 내장 Code Mode보다 낫다는 주장은 다음을 모두 지킬 때만 쓴다.
  - 범위는 MCP 조합 작업이다. 고정 Host 버전·모델에서 작업 성공률과 전체 토큰이 측정 전에 승인한 마진 안에서 Host 내장 Code Mode 대비 비열등이어야 한다.
  - Worker 기동을 포함한 지연 p50/p95를 공개하고 5초 한도 실패는 따로 보고한다. G에서 Host Code Mode를 꺼서 Host 도구 작업이 잃는 혼합 세션 손실도 측정해 공개한다.
  - 보안 우위는 관문 인정표 행(N-01–N-09)과 [N-10](#n-10) PASS로 증명된 항목만 쓴다. Host Code Mode를 쓸 수 없는 표면은 실제로 통과한 조합만 지원표에 적는다.
- 주장하지 않는다: G가 Host Code Mode를 대체한다, 전반적으로 더 안전한 code mode다, 행이 생기기 전의 OS 격리, 토큰 절감 보장(절감률을 미리 약속하지 않는다), ZDR/HIPAA 준수, 측정하지 않은 버전에서의 우위.
- Cloudflare Code Mode·cmcp·Skarn의 Windows 비교는 미완료 별도 작업이며 완료로 처리하지 않는다. 그 범위·시점은 해당 작업의 change가 정하고, 그 프로젝트의 비신뢰 코드를 이 PC에서 실행하는 범위는 없다.

## 7. M2 설계 입력

사용자 결정 14차의 M2 설계 입력이다. 이 목록은 구현이나 계약 변경을 허가하지 않으며, M2 시작 때 M2 change spec으로 옮기고 독립 감사를 받는다. 같은 결정의 One-shot Worker와 생성 코드가 볼 수 있는 요청 간 상태·검색·정의 캐시 없음은 유지하며, 다시 여는 조건은 [product §2·§5](product.md#5-보류-항목과-해제-조건)가 소유한다.

1. Host 호출자용 오류 의미: 실패한 run을 `isError=true`로 돌려주고 Host만 만드는 ExecutionResult를 `structuredContent`에 담는 방식. G인데 Host Code Mode가 켜진 오설정(Host 코드가 `run_code`를 부르는 중첩)에서의 의미와 진단.
2. JS 오류 모델: `tools.call`은 실패를 타입이 있는 예외(status·code·detail)로 던진다. outcome_unknown은 별도 타입이며 자동 재시도하지 않는다. 한도 초과 오류는 관측 크기와 한도 종류를 담는다.
3. TS 선언: JSON Schema에서 생성한다. downstream 설명은 비신뢰 텍스트로 다뤄 길이 제한·이스케이프하고 권한을 주지 않는다.
4. 코드 안 탐색(search/describe): 같은 Broker 판정(§2)과 §3 예산을 쓰는 bridge 경로.
5. 한 실행 안에서 동시에 진행 중인 bridge 호출 수의 상한(동기 `tools.call` 유지와 Promise 병렬 호출 보류는 [product §5·§6](product.md#5-보류-항목과-해제-조건)).
6. 출처 분리: Gateway 상태와 downstream 콘텐츠를 구분한다(예: Gateway 상태는 `structuredContent` 필드에만 둔다).
7. 실행 5초 한도는 모든 MCP 대기를 포함한다. M4에서 실제 MCP로 다시 측정할 항목이다.
8. (대체됨) MCP 프로토콜 버전: [product §4](product.md#4-mcp-버전-원칙)와 [D-10](decisions.md#d-10)이 대체했다(최신 개정 우선·이전 세대 호환, 보수적 캐시 힌트, Host 세대는 관측으로만 판정). 협상 세대 관측은 §9다.
9. Host MCP 출력 한도: Claude Code는 `MAX_MCP_OUTPUT_TOKENS` 기본 25,000토큰이고 50,000자 넘는 텍스트는 파일로 저장한다. 제품 출력 1 MiB와의 관계를 정한다.
10. H 도구별 노출: 이름 규칙, 목록 크기, `search_tools`·`get_tool_definition` 병행 여부(정하기 전에는 노출하지 않음), Host 권한 규칙(도구 이름 단위)과의 관계. 예산 공백도 정한다:
    - Host가 시작한 tools/list 생성에 admission·예산을 적용하는가.
    - 캐시 없이 호출마다 정의를 다시 가져오는 비용과, 그것이 downstream 32회 예산 안에 드는가.
    - downstream 목록이 바뀌면 Host에 listChanged를 보내는가.
11. doctor: 같은 downstream 서버의 Host 직접 등록 경고, 모드 힌트 대조 결과(일치·모순·UNVERIFIED) 보고. 중복 등록 탐지는 Host 설정 파일(`~/.claude.json`, `.mcp.json`, `~/.codex/config.toml` 등)에서 서버 식별 필드만 읽는다. env·header 값은 해석·보관·출력하지 않는다. 형식을 해석할 수 없으면 UNVERIFIED다.
12. 모드 프로필: 필드·위치·schema(기대 Host 포함), 한 Gateway를 여러 Host가 함께 쓸 때의 처리([R-01](product.md#r-01)).

## 8. 인가·검증판 관문과 Host 지원표

- N-10은 인가·실제 MCP 전이 관문(M3 완료와 M4 진입 조건), N-11·N-12는 검증판(M5) 관문이다. Native 관문 N-01–N-09는 [native-gate §8](native-gate.md#8-수용-시험과-남은-위험)이다.
- 한 영역 안의 필수 세부 시험 하나라도 빠지면 그 영역은 미통과다. 아래 경로→입력→효과→판정→증거는 해당 change의 명령·fixture 설계 기준이며 실행 결과가 아니다. 판정 상태·증거 규칙은 [native-gate §1](native-gate.md#1-구조요구판정)을 따르며, 시도하지 않은 경로·없는 대상·관측 실패는 PASS가 아니다.

| 시험 | 경로·입력→효과/판정 | 필수 증거 |
|---|---|---|
| <a id="n-10"></a>N-10 인가 | 등록/시작/인증/탐색/도구(H Broker-direct 포함)/취소·모드 설정 출처→권한 교집합, 위조·범위 밖 차단, 불명 상태 보존, G/H 도구 합집합 없음, 확정 모순이면 시작 거부, 힌트 없으면 UNVERIFIED로 진행, 세션 중 모드 고정(모드용 listChanged 없음) | synthetic Mock 응답/인증/경로 경쟁, 경로별 호출 횟수, 부작용 중복 0, 모드별 tools/list |
| <a id="n-11"></a>N-11 MCP 보존 | 각 transport/협상/블록/오류/진행/취소/변경 알림→정확한 변환 또는 명시 미지원 | 양측 프레임·가린 결과 비교, 실제 두 Host 적합성 |
| <a id="n-12"></a>N-12 배포/측정 | 깨끗한 표준 사용자 환경의 같은 후보([D-6](decisions.md#d-6)), 두 Host, 반복/부하, 일반 MCP와 Host 내장 Code Mode 비교(G/H 모드별)→지원표/비용/정확성 | lock/commit/features/build/binary 해시, 실제 설치 요건, 고정 Host 버전/모델, 사전 승인 마진, 전체 토큰/캐시·latency/메모리 |

**Host 지원표.** 지원표 행의 공통 항목(릴리스·빌드·CPU·Host 버전/모드·에디션(속성)·산출물 해시)과 지원 판정은 [native-gate §2](native-gate.md#2-지원과-거부)가 정한다. Host 쪽 규칙은 다음과 같다.

| 항목 | 규칙 |
|---|---|
| 행의 Host 모드 | 두 Host(Claude Code·Codex)마다 Host 내장 Code Mode ON/OFF와 G/H 모드를 구분해 적는다 |
| 확인할 것 | 그 모드에서 중첩·stdio·MCP 협상이 되는지를 정확한 Host 버전/모드/지원 행별 증거로 보인다 |
| 행 추가 | 실제로 통과한 조합만 적는다. Host Code Mode를 쓸 수 없는 표면도 통과한 조합만 적는다. 미검증 OS/CPU/Host 조합은 지원으로 선언하지 않고, 한 PC·한 Host의 성공을 다른 조합으로 넓히지 않는다 |
| 실패 | 한 행의 실패로 모든 Host의 정책을 완화하지 않는다 |
| Host 토큰 | 토큰 종류별 지원표는 두지 않는다([native-gate §3](native-gate.md#3-host-토큰)) |
| 배포판 | 서명된 관문 인정표는 M5 몫이다([native-gate §4](native-gate.md#4-기능-인정)) |

## 9. M2 합성 Host smoke 관측

- Host 앱이 실제로 협상하는 MCP 세대와 Codex 플래그 동작은 미확인 항목이며, M2의 합성 Host smoke에서 관측한다. smoke는 합성 도구만 쓰고 실제 서버·인증은 없다([product §3](product.md#3-단계)).
- 세대는 관측으로만 판정해 doctor가 보고한다. 이전 세대가 관측되면 Host 앱 문서 기준의 수동 설정 안내만 보여 주고(개발 중 기능이면 그렇게 표시), 제품은 Host 앱 설정을 바꾸지 않는다([product §4](product.md#4-mcp-버전-원칙), [D-10](decisions.md#d-10)).
- 관측 전에는 문서·소스 분석만으로 세대나 플래그 동작을 확정하지 않는다. 관측 결과는 M2 증거 기록에 두며, §1 힌트 대조·§5 호환 시험·§7 입력과 어긋나면 M2 change spec에서 다시 정한다.
