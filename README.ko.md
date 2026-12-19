# local-codemode

[English](README.md) | [한국어](README.ko.md)

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고, 모델이 쓴 제한된 JS 코드로 조합해 필요한 결과만 돌려주도록 한다. 생성 코드는 실행마다 새 Worker에서만 돌며, Windows에서는 MXC Native PSEC로 격리하며, 필요한 capability나 실행별 관측을 검증할 수 없으면 실행을 거부한다.

## 현재 상태

- 마감한 change: native-gate(Windows Native 관문), run-code-slice(P0 `run-code`), run-code-fixes(결함 수정과 관문 행 재수집), maint-2026-12(의존성 갱신·재관문 자동화), m2-synthetic-gateway(M2 첫 change: 별도 Cargo workspace의 stdio MCP Gateway `codemode-gateway.exe`, 고정 합성 MCP 서버, G 모드 탐색 도구, H 모드 Broker 직접 도구), m2-run-code(M2 두 번째 change: G 모드의 `run_code`는 검토된 고정 fixture만 `codemode.exe relay`를 거쳐 관문 검증된 새 Worker에서 실행하고, Worker는 Gateway의 Broker 판정을 거쳐 허용된 합성 도구에만 닿는다. 내부 IPC 버전 2, 코드 안 탐색(`tools.search`, `tools.describe`), `get_tool_definition` 결과의 TS 선언, 명시적 콘텐츠 블록(`tools.result`)), m2-followups(M2 후속: 실행 ID 확인, 중계 결과 검증, Worker 이전 run 잠금 해제, 자식 프로세스 핸들 목록 명시, 재관문과 fixture 명령 감독), m2-resource-checks(자원 사용과 증거 품질), m3-authorization(M3 서버 등록·인가 change: 명시적 설정 버전 2(정확한 합성 권한), 두 버전 모두에 대한 설정 출처 증명(이후 설치 시작 재설계에서 제거됨), 고정 `run_code` 진입점의 별도 로컬 권한, N-10의 합성 증거 행. 실제 대상에 대해 아무것도 허용하지 않는다)와 그 시험 전용 증거 보정 여섯 건(m3-pressure-observation, m3-pipe-closure, m3-b4-order, m3-closed-order, m3-p6-teardown, m3-peer-death), gateway-run-loop(Gateway 실행 루프 유지보수: 준비 기한 live-lock 수정, stop과 panic 집계, B-4 보류 시험의 ignore 표시), m4-learn-readonly(첫 M4 change: 고정된 읽기 전용 Microsoft Learn 연결, in-memory fake로만 입증), m4-learn-hardening(Learn 응답 파싱 강화, TLS 설정 시험 보강, held-flush 시험 수정), m4-learn-first-contact(Learn 실제 연결 driver와 tools/list vector 보정. 승인된 1회 실행은 요청 전에 시작 단계에서 거부됨), m4-learn-live-root(live driver의 root를 비공개 fixture 폴더로 옮기고 무네트워크 시작 점검 추가. 승인된 메타데이터 전용 접촉 1회 통과), p1-installed-start(D-17 P1: 설치 폴더에서 Gateway 시작, 설정 버전 3, 계정 증명 제거), p2-core-install(D-17 P2: 코어와 샌드박스를 설치 구조로 전환, gate 표 제거, 실행마다 deny 목록 계산, 생존 기준 실행 잠금, MXC 문서 근거의 conformance 판정), p3-generated-code(D-17 P3: `run_code`가 모델 생성 코드를 Worker에서 실행, fixture 목록과 `run-fixed` grant 제거, 실패 원인을 모델에 표시), p4-server-registry(D-17 P4: 사용자 설정에 전역 또는 저장소 경로별로 stdio·http 서버 등록, 등록이 곧 권한, 실패한 서버는 제외, 설정 버전 1·2와 `--profile`, 컴파일된 Learn 목록 제거), p4b-session-http(D-17 P4b: Streamable HTTP 세션이 필요한 HTTP 서버 지원과 진행 중 스트림 이어받기, 요청 기한 40초, `run_code` 실행 20초).
- 있는 것: Rust 1.100.1의 4-crate 코어(protocol·sandbox·worker·cli), rquickjs 기반 Worker JS 런타임, `codemode run-code`용 Mock Broker 인가, 실행 시점 capability 인정, doctor·conformance, Gateway workspace.
- 없는 것: 사용자가 등록한 헤더·환경 값을 넘어서는 인증, 그리고 실제 세션 서버에 대한 증명(D-17 단계 P4b의 세션 Streamable HTTP는 메모리 안의 가짜 서버로만 증명했다). 단계 P4부터 Gateway는 사용자가 설정 파일에 등록한 MCP 서버(stdio와 HTTP)를 G·H 두 모드에서 쓴다. 자동 시험은 합성 서버와 메모리 안의 HTTP 가짜 서버만 쓰며, 소유자가 승인한 Microsoft Learn 실제 접촉 한 번(`server/discover` 1회와 같은 요청의 `tools/list`)은 P4 이전에 통과했다.
- 실행마다 관측할 수 없는 capability는 PC별로 저장한 기록이 아니라 릴리스 바이트에 대한 전체 conformance 실행에서 인정하고, 실행별 관측이 하나라도 실패하면 실행을 거부한다(fail-closed). 검사와 한계는 각 change의 로컬 증거 기록(git 제외 `artifacts/<id>/verification.md`)을 따른다.

## `run_code`가 실행하는 것

- 제한된 Worker 안의 모든 코드: 코어는 프레임, `announced` 쌍, 크기 상한을 검증한 뒤 코드를 새 Worker에서 실행한다. Worker는 파일·네트워크·프로세스 접근이 없고 실행 20초 제한(자체 엔진 시간 4초, 브리지 대기는 제외), 도구 호출 32회, 결과 1 MiB를 따른다. 생성된 코드는 이 PC에서 소유자가 승인한 Host 스모크나 사용에서만 실행한다.
- 필요한 capability가 없으면 실행은 `Probed` 단계에서 `MissingCapability`로 거부되고 Worker는 만들어지지 않는다.
- 실행 하나가 Gateway의 활성 슬롯 하나를 최대 약 41초(준비·실행·회수·점검) 차지한다. 그동안 Host의 다른 도구 호출은 대기열에서 기다리고, 5초 안에 시작하지 못하면 `Busy`를 받는다.
- 토큰·왕복·지연 이득은 주장하지 않는다. 모델이 쓴 코드에 대해서는 아직 아무것도 측정하지 않았다.

## 운영자 요건과 현재 한계

- Gateway는 Host 앱이 설치 디렉터리에서 시작하는 stdio 서버다. 상태 루트의 설정 파일 `settings.json` 하나만 읽으며 다른 파일을 가리키게 할 수 없다. 상태 루트는 실행 중인 실행 파일의 경로만으로 계산한다: 설치 디렉터리 이름이 `bin`(대소문자 무관)이면 그 부모, 아니면 설치 디렉터리 자신이다. 파일이 없으면 내장 기본값(설정 버전 3: 모드 G, 기록 켜짐)을 쓰고, 읽을 수 없거나 너무 크거나 올바르지 않은 파일은 `codemode-gateway: settings invalid: <사유>` 한 줄을 stderr에 쓰고 시작을 거부하며 그 줄에는 파일의 값이 나오지 않는다. 파일과 위쪽 디렉터리의 소유자·권한·링크는 검사하지 않으며(다른 로컬 계정은 위협 모델 밖) 재시도나 대체 경로도 없다. Gateway는 저장소 없이 설치 디렉터리에서 시작한다. 코어와 Worker도 같은 디렉터리에서 실행된다: `codemode-gateway.exe`, `codemode.exe`, `codemode-worker.exe`가 한 `bin` 디렉터리에 나란히 있으면 코어도 같은 상태 루트에 닿으며, 그 루트에는 코어의 run 디렉터리와 잠금(`runs`), conformance 디렉터리(`bits`, `proofs`), 개발자 등록 파일(`mock-broker.json`)이 놓인다. 그 루트가 Worker가 읽을 수 있는 경로와 같거나 그 안에 있으면(`bin` 디렉터리 밖의 설치) 아무것도 만들기 전에 실행을 거부한다.
- 운영자가 사용자 제어 Host 설정에서 Gateway 실행 파일, 많아야 하나인 `--host claude-code|codex` 값, 두 stdio 끝점을 고정한다. `--host` 값과 클라이언트 이름은 호출자를 인증하지 않으며, 같은 사용자로 실행을 제어하는 쪽은 아무 Host 항목이나 고를 수 있고, 환경이나 작업 디렉터리를 통해 등록된 아무 저장소 범위나 고를 수 있다. 프로젝트가 제어하는 실행은 지원하는 배포 형태가 아니다. `--profile`은 더 이상 받지 않으며, 사용법 줄과 함께 종료 코드 2로 끝난다.
- 설정 형식은 버전 3 하나뿐이다: `mode`, Host별 `hosts.<host>.mode`, `record`, 그리고 서버 레지스트리 `servers`(전역)와 `repositories`(저장소 경로를 키로 하고 각각 자기 `servers`를 가짐)이며 모두 선택이다. 버전 1·2와 그 프로필은 D-17 단계 P4에서 제거되어 거부된다. 서버 항목은 `transport`가 `"stdio"`(`command`: 절대 경로 또는 Gateway의 `PATH`에서 찾는 이름, `args`, `env`)이거나 `"http"`(`url`: `https`, 또는 loopback 호스트에 한한 `http`, `headers` 최대 4개)이고, 선택 항목으로 도구 이름 목록 `allow`를 가진다. 동시에 유효한 서버는 최대 8개다. 등록한 stdio 서버는 신뢰하는 사용자 코드이며 sandbox 밖에서 사용자 권한으로 실행된다. Microsoft Learn도 보통 항목 하나다. 예: `{"transport":"http","url":"https://learn.microsoft.com/api/mcp","allow":["microsoft_docs_search","microsoft_docs_fetch"]}`. 설정은 시작할 때 한 번 읽으며, 바꾸려면 새 프로세스가 필요하다.
- 등록이 곧 권한이다. `allow`를 생략하면 `run_code` 스크립트(와 H 모드)가 그 서버가 나열하는 모든 도구를 호출할 수 있으며, 파일을 쓰거나 명령을 실행하는 도구도 포함된다. 그런 서버에는 명시적인 `allow` 목록을 준다. `"allow": []`는 등록만 하고 시작하지 않는 서버다. 인자는 결정에 쓰이지 않는다.
- `env`나 헤더 값은 문자열 또는 `{"env":"NAME"}`이며, 시작할 때 Gateway 자신의 환경에서 읽는다. 해석되지 않는 참조는 그 서버만 쓸 수 없게 만들고, 값은 어디에도 출력하지 않는다. Codex에서는 Gateway가 Codex가 넘기는 변수만 보므로 `NAME`을 Codex 항목의 `env_vars`에도 적어야 한다.
- 저장소 범위: `--host claude-code`에서는 저장소 키가 `CLAUDE_PROJECT_DIR`이고, `--host codex`에서는 Gateway의 작업 디렉터리다. Codex는 항목에 `cwd`가 없으면 세션 디렉터리를 작업 디렉터리로 주므로, `cwd`를 설정하면 키가 바뀐다. 키와 같거나 키를 포함하는 등록 저장소 경로 중 가장 긴 것이 전역 서버에 자기 서버를 더한다. `--host`가 없으면 전역 서버만 쓴다. 저장소 파일은 서버를 등록하지 못한다.
- 한계: 한 번에 활성 요청 하나. 각 요청은 40초 기한과, 닿는 모든 서버를 합쳐 다운스트림 메시지 32개를 가진다. 그래서 더 오래 걸리는 호출은 명시적인 오류로 끝나고, 세션이 필요한 HTTP 서버(2025-03-26, 2025-06-18, 2025-11-25)는 구형 신호 뒤에 세션으로 접속하며, 끊긴 스트림은 그 32개 안에서 GET으로 이어받는다. 소유자가 승인한 새 Worker 한도의 C-09 회귀는 10개 중 9개가 matched였다. `network-loopback`은 이번 변경과 이전 바이트에서 똑같이 blocked여서, P5 release conformance 전에 조사할 환경 항목으로 남아 있다. 종료된 서버는 다음 요청이 다시 시작하며, 서버마다 시작은 최대 3번이다. 증명되지 않은 N-10 행, Native 장기 사용 보류는 그대로 유지된다. 거부할 때는 PC 고유 경로나 설정 내용 없이 고정된 한 줄만 출력한다.

## 실행 잠금과 소유자 복구

중계 코어는 Worker 생성을 시도하기 전에 `<상태 루트>\runs\cleanup-uncertain.relay-<RUN_ID>`에 실행 잠금을 기록한다. 잠금을 쓴 코어만 정리 결과가 `verified`이거나 Sandbox가 백엔드를 호출하지 않았음을 입증한 경우에 잠금을 자동으로 지울 수 있고, 이후의 코어도 시작할 때 소유 프로세스가 끝났고 run 디렉터리가 없는 잠금은 지운다. Host 종료, 코어 중단, 삭제 실패로 Worker가 시작되지 않아도 잠금이 남을 수 있다. 소유 프로세스가 아직 실행 중인 잠금은 막지 않는다. 소유 프로세스가 끝난 잠금은 run 디렉터리가 남아 있는 동안 해당 루트의 `run_code`와 `codemode run-code` 요청을 `CleanupFailed`로 거부하게 하며, 소유 여부를 증명할 수 없는 잠금도 마찬가지다. 다른 `cleanup-uncertain*` 잠금은 소유자가 지울 때까지 계속 막는다. 남은 잠금은 소유자만 복구할 수 있다.

1. 이 루트에서 Gateway를 사용하는 Host 세션을 종료한다. 해당 루트에서 `codemode` 명령을 새로 실행하지 않는다. 루트에서 `tether --list .`를 실행하고 프로세스 목록도 살펴 이 루트의 `codemode` 및 `codemode-gateway` 프로세스가 남아 있는지 확인한다.
2. `codemode doctor --json`을 실행한다. 소유 프로세스가 실행 중이면 `live`, 조회에 성공해 종료를 확인했으면 `ended`, 그 밖의 경우에는 `unproven`으로 표시된다. 실행 ID가 정확히 32자리 소문자 16진수가 아니면 항상 `unproven`이다. 이 명령은 잠금을 지우지 않는다.
3. `residue-snapshot.ps1`로 관측하고, 실행 전 마지막 스냅숏이 있으면 그것과 비교한다. 읽기 실패는 깨끗함이 아니라 미증명으로 본다.
4. 2단계가 `ended`이고 3단계에 잔여물이 없을 때만, 확인한 그 `cleanup-uncertain.relay-<RUN_ID>` 파일 하나만 지운다. `live`·`unproven`·식별되지 않은 잠금은 그대로 둔다. 경과 시간, 실패한 요청, Worker가 없다는 사실은 삭제 근거가 아니다. 다른 `cleanup-uncertain*` 잠금은 각자의 규칙을 따른다.

자세한 내용은 [gateway §11.10](docs/specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock)과 [native-gate §9](docs/specs/native-gate.md#9-implementation-and-preservation)를 본다.

## 방향

목표·비목표·단계·보류 조건·개발 운영은 [product](docs/specs/product.md)가 소유한다. 현재 단계는 사용자가 등록한 서버를 쓰는 MCP Gateway다(M4, D-17 단계 P4). M2는 두 change로 나눠 냈다(첫 번째(마감)는 Gateway와 합성 서버, 두 번째(마감)는 `run_code` 중계). M3(서버 등록·인가, 여전히 합성)는 change 하나와 시험 전용 보정 여섯 건으로 냈다(마감). M4 첫 change(고정된 읽기 전용 Microsoft Learn 연결, 메모리 안의 가짜 서버로만 증명)는 change 하나로 냈다(마감). D-17 단계 P4가 합성·Learn 전용 다운스트림 범위를 사용자가 등록한 서버로 바꿨다.

## 문제 해결

- Claude Code의 G 모드: Claude Code가 Gateway에 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`을 넘기면 Gateway는 stderr에 경고 한 줄을 쓰고 진행한다(그 밖에도 진행하며, `0`일 때만 일치로 보고한다). 설정 `env` 값이 셸 값을 대체하고, 프로젝트 `.claude/settings.local.json` 값은 이 변수에 대해 Gateway에 전달되지 않는다. `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`을 담은 파일로 `--settings <file>`을 주어 세션을 시작한다. 자세한 내용은 [gateway §1](docs/specs/gateway.md#1-execution-modes)을 본다.

## 개발 문서

| 문서 | 역할 |
|---|---|
| [product](docs/specs/product.md) | 목표·비목표·단계·MCP 버전 원칙·보류 조건·가치 측정·개발 운영 |
| [workspace](docs/specs/workspace.md) | Rust 패키지·빌드·Git·Host 지침 연결 |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v2·실행 상태·P0 상한·오류 계약 |
| [native-gate](docs/specs/native-gate.md) | Windows Native 관문: 지원 조건·실행 시점 capability 인정·Host 강등·Worker 격리·상태 루트와 잠금·남은 위험 |
| [conformance](docs/specs/conformance.md) | Native conformance case·명령(C-nn)·판정·N-08 관측기·회귀 규칙·합성 N-10 증거 행·Learn 행렬(§9) |
| [run-code](docs/specs/run-code.md) | `run-code`·`relay` 실행 경로·Worker JS 표면·Mock Broker 인가·Host 중계·고정 fixture와 중계 fixture 기대·알려진 한계 |
| [gateway](docs/specs/gateway.md) | Gateway·Broker 설계 입력(실행 권한 없음, §10과 §11은 두 M2 change의 구속 계약이며 §11은 `run_code` 중계, §12는 P4가 고친 M3 인가 계약(등록이 곧 권한), §13은 등록한 HTTP 서버의 피어로 처음엔 Microsoft Learn용으로 만든 것): 실행 모드 G/H/X·인가·예산·단계별 MCP 기능·관문 N-10–N-12·Host 지원표 |
| [decisions](docs/specs/decisions.md) | 사용자 설계 결정 D-1–D-17 |

현재 change는 요청이나 브랜치가 가리키는 `docs/changes/<id>/` 폴더다. 끝난 change는 `docs/changes/archive/<id>/`로 옮겨 intent·spec·plan만 이력으로 남고, 종료 요약은 Git 이력에 있다.

공통 작업 지침은 [AGENTS.md](AGENTS.md)를 따른다. VM 없이 현재 PC의 검토된 고정 합성 검사부터 시작하며 필수 Native 관문이 미증명이면 후속 단계로 전이하지 않는다. 문서 정리가 제품 코드·실행·OS 변경·실제 MCP·배포·커밋/푸시를 자동 허용하지 않는다.

## 커밋 전 검사

저장소는 공개다. clone마다 한 번 `.git/hooks/pre-commit`을 다음 내용으로 만들어 커밋 전에 개인 정보 검사를 돌린다.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```
