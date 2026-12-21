# local-codemode

[English](README.md) | [한국어](README.ko.md)

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고, 모델이 쓴 제한된 JS 코드로 조합해 필요한 결과만 돌려주도록 한다. 생성 코드는 실행마다 새 Worker에서만 돌며, Windows에서는 MXC Native PSEC로 격리하며, 필요한 capability나 실행별 관측을 검증할 수 없으면 실행을 거부한다.

## 현재 상태

- 마감한 change: native-gate(Windows Native 관문), run-code-slice(P0 `run-code`), run-code-fixes(결함 수정과 관문 행 재수집), maint-2026-12(의존성 갱신·재관문 자동화), m2-synthetic-gateway(M2 첫 change: 별도 Cargo workspace의 stdio MCP Gateway `codemode-gateway.exe`, 고정 합성 MCP 서버, G 모드 탐색 도구, H 모드 Broker 직접 도구), m2-run-code(M2 두 번째 change: G 모드의 `run_code`는 검토된 고정 fixture만 `codemode.exe relay`를 거쳐 관문 검증된 새 Worker에서 실행하고, Worker는 Gateway의 Broker 판정을 거쳐 허용된 합성 도구에만 닿는다. 내부 IPC 버전 2, 코드 안 탐색(`tools.search`, `tools.describe`), `get_tool_definition` 결과의 TS 선언, 명시적 콘텐츠 블록(`tools.result`)), m2-followups(M2 후속: 실행 ID 확인, 중계 결과 검증, Worker 이전 run 잠금 해제, 자식 프로세스 핸들 목록 명시, 재관문과 fixture 명령 감독), m2-resource-checks(자원 사용과 증거 품질), m3-authorization(M3 서버 등록·인가 change: 명시적 설정 버전 2(정확한 합성 권한), 두 버전 모두에 대한 설정 출처 증명(이후 설치 시작 재설계에서 제거됨), 고정 `run_code` 진입점의 별도 로컬 권한, N-10의 합성 증거 행. 실제 대상에 대해 아무것도 허용하지 않는다)와 그 시험 전용 증거 보정 여섯 건(m3-pressure-observation, m3-pipe-closure, m3-b4-order, m3-closed-order, m3-p6-teardown, m3-peer-death), gateway-run-loop(Gateway 실행 루프 유지보수: 준비 기한 live-lock 수정, stop과 panic 집계, B-4 보류 시험의 ignore 표시), m4-learn-readonly(첫 M4 change: 고정된 읽기 전용 Microsoft Learn 연결, in-memory fake로만 입증), m4-learn-hardening(Learn 응답 파싱 강화, TLS 설정 시험 보강, held-flush 시험 수정), m4-learn-first-contact(Learn 실제 연결 driver와 tools/list vector 보정. 승인된 1회 실행은 요청 전에 시작 단계에서 거부됨), m4-learn-live-root(live driver의 root를 비공개 fixture 폴더로 옮기고 무네트워크 시작 점검 추가. 승인된 메타데이터 전용 접촉 1회 통과), p1-installed-start(D-17 P1: 설치 폴더에서 Gateway 시작, 설정 버전 3, 계정 증명 제거), p2-core-install(D-17 P2: 코어와 샌드박스를 설치 구조로 전환, gate 표 제거, 실행마다 deny 목록 계산, 생존 기준 실행 잠금, MXC 문서 근거의 conformance 판정), p3-generated-code(D-17 P3: `run_code`가 모델 생성 코드를 Worker에서 실행, fixture 목록과 `run-fixed` grant 제거, 실패 원인을 모델에 표시), p4-server-registry(D-17 P4: 사용자 설정에 전역 또는 저장소 경로별로 stdio·http 서버 등록, 등록이 곧 권한, 실패한 서버는 제외, 설정 버전 1·2와 `--profile`, 컴파일된 Learn 목록 제거), p4b-session-http(D-17 P4b: Streamable HTTP 세션이 필요한 HTTP 서버 지원과 진행 중 스트림 이어받기, 요청 기한 40초, `run_code` 실행 20초), p5-distribution(D-17 P5: `codemode-gateway setup`·`doctor`·`version`, `scripts/install.ps1`, Host 플러그인과 마켓플레이스 파일, 첫 클라이언트 신원에서 정하는 Host, OS 사전 점검과 실행 시점 probe의 결정, 정적 CRT, 그리고 빌드·릴리스 증명을 갖춘 변경 불가 GitHub 릴리스 v0.1.1과 그 바이트에 대한 릴리스 conformance, Claude Code와 Codex의 Host 스모크), server-scale(등록 서버 수 상한 제거: 실행 중 연결은 최대 8개이고 유휴 연결은 정리하며, 검색과 H 목록은 메모리 안의 도구 목록을 읽는다), h-first-list(세션의 첫 H 도구 목록이 서버마다 별도 예산으로 모든 서버를 수집한다), conformance-mdns-interfaces(릴리스 검사의 mDNS 수신기가 IPv4와 IPv6로 모든 인터페이스에 가입하고, 가입하지 못한 인터페이스는 BLOCKED), release-0.2.0(변경 불가 GitHub 릴리스 v0.2.0과 그 바이트에 대한 릴리스 conformance, Claude Code와 Codex의 축소한 Host 스모크).
- 있는 것: Rust 1.100.1의 4-crate 코어(protocol·sandbox·worker·cli), rquickjs 기반 Worker JS 런타임, `codemode run-code`용 Mock Broker 인가, 실행 시점 capability 인정, doctor·conformance, Gateway workspace.
- 없는 것: 이 저장소 자체의 마켓플레이스 파일 말고 다른 마켓플레이스의 등록, 그리고 사용자가 등록한 헤더·환경 값을 넘어서는 인증, 그리고 실제 세션 서버에 대한 증명(D-17 단계 P4b의 세션 Streamable HTTP는 메모리 안의 가짜 서버로만 증명했다). 단계 P4부터 Gateway는 사용자가 설정 파일에 등록한 MCP 서버(stdio와 HTTP)를 G·H 두 모드에서 쓴다. 자동 시험은 합성 서버와 메모리 안의 HTTP 가짜 서버만 쓰며, 소유자가 승인한 Microsoft Learn 실제 접촉 한 번(`server/discover` 1회와 같은 요청의 `tools/list`)은 P4 이전에 통과했다. 릴리스 conformance는 개발 PC 한 대에서 실행했고 WinHTTP PAC 경로는 실행하지 않았다([네트워크 격리 검사](#네트워크-격리-검사) 참조).
- 실행마다 관측할 수 없는 capability는 PC별로 저장한 기록이 아니라 릴리스 바이트에 대한 전체 conformance 실행에서 인정하고, 실행별 관측이 하나라도 실패하면 실행을 거부한다(fail-closed). 검사와 한계는 각 change의 로컬 증거 기록(git 제외 `artifacts/<id>/verification.md`)을 따른다.

## 설치·갱신·제거

아래 설치 명령은 이 저장소의 게시된 릴리스에서 설치한다. 첫 릴리스는 v0.1.1이며, 페이로드에 빌드 증명이 붙은 변경 불가 GitHub 릴리스다.

- 요건: x64의 Windows 11 24H2 이상(빌드 26100 이상). 이는 사전 점검일 뿐이고 결정은 실행 시점 probe가 한다(MXC PSEC·deny-path 지원, 실행별 관측, 시험된 드라이브 종류). 거부하면 고정된 사유를 출력하며, 누적 업데이트 누락만이 원인일 수 있는 경우에는 "install the latest Windows cumulative update, then run setup again"을 덧붙인다. Native 증거는 개발 PC의 빌드에 대해서만 있다. 고정 드라이브가 아닌 문자 드라이브(이동식·네트워크)는 그 종류에 대해 소유자가 승인한 증거가 생길 때까지실행을 거부한다. 다른 로컬 계정은 위협 모델 밖이며, 다른 계정의 권한에 기대는 검사는 없다.
- 구조: 루트는 항상 `%LOCALAPPDATA%\local-codemode`이고 옵션으로 바꿀 수 없다. `bin\`에 `codemode-gateway.exe`, `codemode.exe`, `codemode-worker.exe`가 있고, 루트에는 `install.ps1`(릴리스 스크립트 사본), `expected-version`, `install.lock`, 상태(`settings.json`, `records`, `runs`)가 있다. 릴리스의 자산은 정확히 다섯 개다: 실행 파일 셋, `install.ps1`, `SHA256SUMS`. `PATH`는 수정하지 않는다.
- 수동 설치: 릴리스 페이지(https://github.com/wotjr1649/local-codemode/releases)에서 `install.ps1`을 내려받아 그 폴더에서 아래 중 하나로 실행한다. `-ExecutionPolicy Bypass`는 새 PC의 Windows PowerShell 5.1 기본 정책이 서명 없는 스크립트를 거부하기 때문에 붙인다.

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Action Install
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Action Install
```

- 갱신(설치된 스크립트 사본을 쓴다. `-Version`이 없으면 최신 릴리스이고 `-Version vX.Y.Z`로 하나를 고른다. 먼저 Host 세션을 닫지 않으면 종료 코드 4로 끝난다):

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\local-codemode\install.ps1" -Action Update
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\local-codemode\install.ps1" -Action Update
```

- 제거는 `bin\`과 스크립트 파일을 지우고 설정·기록·run 디렉터리는 남긴다. `-Purge`는 설정을 포함한 루트 전체를 지운다: 정확한 경로를 출력하고, `-Yes`가 없으면 확인을 묻는다. Host 플러그인을 먼저 제거하지 않으면 다음 세션 시작 때 그 hook이 바이너리를 다시 설치한다.

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\local-codemode\install.ps1" -Action Uninstall
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\local-codemode\install.ps1" -Action Uninstall
```

루트를 지우려면 어느 명령에든 `-Purge`(와 `-Yes`)를 덧붙인다.

- 설치 프로그램이 하는 일: 선택한 릴리스의 실행 파일 셋, `install.ps1`, `SHA256SUMS`를 `<루트>\staging`에 내려받아 모든 파일을 `SHA256SUMS`와 대조한다. `gh`가 경로에 있으면 `gh attestation verify`도 실행한다(`gh`가 너무 오래됐거나 로그인하지 않은 경우를 포함해 실패하면 종료 코드 5로 끝난다: `gh auth login`을 하거나 `-NoProvenance`를 준다). `gh`가 없으면 출처를 검증하지 않았다고 알리고 해시만으로 진행한다. 아무것도 바꾸기 전에 staging의 코어 `doctor --json`을 실행하고, `bin`을 교체하며(옛 `bin`은 `setup`이 성공하고 새 스크립트가 자리 잡을 때까지 `bin.old`로 남는다), `codemode-gateway setup`을 실행하고, 그 시점 전에 어떤 단계가 실패해도 되돌린다. 보내는 요청은 최신 릴리스 API URL과 그 릴리스의 github.com 자산 URL뿐이며 클라이언트 이름은 `local-codemode-installer`이고, 리디렉션은 스스로 최대 5번만 따라가며 각각 목록에 있는 GitHub 자산 호스트의 https URL로만 간다(호스트 목록은 스크립트에 기록돼 있고, v0.1.1에서는 자산 URL이 목록에 있는 호스트 중 하나인 `release-assets.githubusercontent.com`으로 리디렉션됐다). `gh`는 자기 요청을 따로 한다. 링크나 루트의 모르는 항목은 따라가거나 지우지 않으며(루트 전체를 지우는 것은 `-Purge`뿐), 설치·갱신은 설정 파일을 지우지 않는다. 종료 코드: 0 성공, 1 오류, 2 사용법, 3 OS 또는 코어 거부, 4 사용 중(다른 실행이 있거나 `bin`에서 프로세스가 실행 중: Host 세션을 닫는다), 5 검증 실패. 설치 프로그램이 시작한 자식 프로세스가 끝났는지 확인할 수 없으면 아무것도 바꾸지 않고 멈추며(`child_not_reaped`, 종료 코드 3) 루트에 `child-not-reaped` 파일을 남긴다(설치 프로그램은 그런 자식을 시작하기 전에 이 파일을 만들고 자식이 끝난 것을 확인한 뒤에만 지우므로, 그 사이에 실행이 강제 종료돼도 파일이 남는다). 이후의 모든 실행은 Host 세션을 닫거나 Windows를 다시 시작한 뒤 그 파일을 직접 지울 때까지 이 파일 때문에 멈춘다(설치 프로그램은 그 외에는 이 파일을 지우지 않으며 `-Purge`도 거부하고, 플러그인 hook은 이 파일을 쓰지 않는다). 실행이 중간에 끊기면 다음 실행은 `bin`이 없을 때 `bin.old`에서 `bin`을 복원한다. 둘 다 있으면 `recovery_ambiguous`로 멈추고 아무것도 지우지 않으므로, 둘을 살펴 오래된 쪽을 직접 지운다.
- 신뢰: 릴리스 페이지의 `install.ps1`을 실행하는 것은 릴리스 호스트를 신뢰하는 것이다. `gh attestation verify install.ps1 --repo wotjr1649/local-codemode --signer-workflow wotjr1649/local-codemode/.github/workflows/release.yml`로 확인할 수 있다.
- Gateway 실행 파일의 명령: `serve [--host claude-code|codex]`(Host가 시작하는 것), `doctor [--host claude-code|codex]`, `setup`, `version`. `version`은 `X.Y.Z`를 출력한다. `setup`은 `codemode.exe`와 `codemode-worker.exe`가 옆에 일반 파일로 있는지 확인하고(없으면 종료 코드 1), 코어에 OS 점검을 맡기며(닫힌 사유 `os_too_old`, `arch_not_x64`, `os_unreadable`, `missing_capability`, `core_not_runnable` 중 하나와 함께 종료 코드 3), 기존 설정 파일은 바꾸지 않고 읽기만 하고(올바르지 않으면 종료 코드 2), 파일이 없으면 `{"version":3,"mode":"G","record":true}`를 만들며, `{"setup":"ok","settings":"written"|"kept","version":"X.Y.Z"}`를 출력한다. 되풀이해도 되고, 네트워크에 연결하지 않으며, Host 설정을 고치지 않는다.
- `doctor`는 gateway 명세에 나열한 멤버를 담은 JSON 객체 하나를 출력한다. 그중 `version`, `expected_version`(플러그인이 기대하는 버전 또는 `null`), `core`, `worker`(`codemode.exe`와 `codemode-worker.exe`의 말단 검사), `os`(`{"precheck":...,"probe":...,"hint":...}`이며 코어를 실행할 수 없으면 `probe`가 `"unavailable"`)가 새 멤버다. 네트워크에 연결하지 않고 등록된 서버도 시작하지 않으며, 제한된 자식 프로세스 하나(코어 자신의 `doctor --json`, 30초, 출력 상한 64 KiB)만 시작한다.

## Host 플러그인

플러그인 폴더 `plugins/local-codemode` 하나와 마켓플레이스 파일 `.claude-plugin/marketplace.json` 하나(마켓플레이스와 플러그인 이름은 모두 `local-codemode`)가 두 Host를 모두 맡으며, Codex는 같은 파일을 Claude 호환 매니페스트 경로로 읽는다. 플러그인은 고정된 `cmd.exe` 진입점으로 설치된 Gateway를 시작한다. 이 진입점은 `%LOCALAPPDATA%\local-codemode\bin\codemode-gateway.exe`만 실행하고 그 파일이 없으면 9009로 끝나며(다른 `PATH` 항목으로 대체하지 않는다), Host의 작업 디렉터리를 유지하고, `--host`, `cwd`, 환경, 시간 제한 키를 전혀 넘기지 않는다. `cmd.exe` 자체는 Host가 자신의 `PATH`로 찾는다. Host 문서를 해석한 결과(명시된 `PATH` 규칙은 아니다), 저장소가 그 `PATH`를 바꿀 수 있는 경우는 Host가 이미 저장소의 파일에 명령 실행을 허용한 경우뿐이고, Claude Code는 프로젝트 설정의 `LOCALAPPDATA`를 무시하므로 이는 받아들인 잔여 위험이다([workspace §1](docs/specs/workspace.md#1-actual-root-layout)).

- Claude Code: `claude plugin marketplace add wotjr1649/local-codemode` 다음에 `claude plugin install local-codemode@local-codemode`. 플러그인 갱신과 제거는 `claude plugin --help`와 Claude Code 플러그인 문서를 본다. 기본 설치 범위는 `user`이며, 이 PC의 모든 Claude Code 세션에 codemode를 불러온다. `--scope local`(또는 `project`)로 한 디렉터리에 한정할 수 있다. 실행 중인 세션은 그 세션에서 codemode를 끄거나(`/mcp`) 세션이 끝날 때까지 Gateway를 유지한다.
- Codex: `codex plugin marketplace add wotjr1649/local-codemode` 다음에 `codex plugin add local-codemode@local-codemode`(`codex plugin list`에 설치됨·사용 설정됨으로 표시된다). 제거는 `codex plugin remove local-codemode@local-codemode` 다음에 `codex plugin marketplace remove local-codemode`.
- 순서와 복구: 마켓플레이스를 추가하고, 플러그인을 설치하고, 세션을 시작한다. 플러그인의 `SessionStart` hook(`async`이므로 첫 프롬프트를 지연하지 않는다)은 바이너리가 없거나 버전이 플러그인의 `release.json`과 다르면 백그라운드에서 설치하고, Gateway가 실행 중이면 "update deferred: close Host sessions and run install.ps1 -Action Update" 줄을 남기고 미룬다. 그 뒤 Host를 다시 연결하거나 재시작한다. Claude Code에서는 hook이 기존 설치를 갱신할 수 없다: 세션 자신의 Gateway가 hook 직후에 시작하므로 hook은 항상 `bin`이 사용 중임을 보고 미룬다(v0.2.0 Host 스모크에서 관측). Claude Code에서 갱신하려면 모든 Host 세션을 닫고 `install.ps1 -Action Update`(위)를 실행한다. Codex에서는 세션이 끝난 뒤에도 Gateway가 한동안 실행될 수 있어, 그 Gateway가 끝날 때까지 hook이 계속 미룬다. 이 보류 줄은 Host에 보이지 않을 수 있으므로, 갱신이 남았는지는 `codemode-gateway.exe doctor`(`version`과 `expected_version` 비교)로 확인한다. `install.ps1`을 직접 실행해도(위) 같은 일이 되며, 바이너리와 `expected-version`이 모두 없고 hook도 돌지 않았을 때의 복구 방법이다. `expected-version`이 자신의 버전과 다른 Gateway는 `install.ps1 -Action Update`를 실행하라는 stderr 한 줄을 쓰고 계속 서비스한다. Codex는 플러그인의 `SessionStart` hook을 찾아내고 실행 전에 검토를 요청한다("Hooks need review"). 사용자가 신뢰한 뒤 Codex는 세션이 열릴 때가 아니라 세션의 첫 턴에 hook을 비동기로 실행하므로, 따라서 새로 설치한 경우 hook이 실행되기 전에는 Gateway가 시작에 실패할 수 있으며, 비동기 설치가 끝난 뒤 서버를 다시 연결하거나 새 세션을 시작한다. Gateway의 오래된 버전 stderr 줄은 Codex UI 어디에도 표시되지 않는다. Codex 사용자는 `codemode-gateway.exe doctor --host codex`의 `version`과 `expected_version`을 비교하거나, 플러그인을 갱신한 뒤 `install.ps1 -Action Update`를 실행한다.
- Host와 모드: `--host`가 없으면 Gateway는 첫 클라이언트 신원(`initialize`의 `clientInfo.name`, 또는 첫 2026-07-28 요청의 신원)에서 Host를 한 번 정한다. 대소문자를 구분하는 정확한 대응이며, `claude-code`는 `claude-code`, `codex-mcp-client`는 `codex`, 그 밖이거나 없으면 `default`다. 모드는 그 Host의 `hosts` 항목, 없으면 최상위 `mode`, 없으면 G이며 그 시점에 고정된다. Claude Code는 `claude-code`를 보내는 것이 관측되었으므로 `hosts.claude-code`가 적용된다. 이름은 사용자가 쓴 항목 중에서만 고르고 아무것도 인증하지 않는다.
- 서버 등록과 비밀 값: 서버는 사용자 설정 파일(루트의 `settings.json`)에서만 등록하며 저장소 파일은 서버를 등록하지 못한다. 일부 Host 모드(`claude -p`, SDK, 권한 우회 세션)는 프로젝트 서버를 확인 없이 불러오고 Gateway는 Host 승인에 기대지 않기 때문이다. Claude Code에서는 `{"env":"NAME"}` 참조가 사용자 변수가 담긴 Gateway 환경에서 읽힌다. Codex에서는 플러그인 서버가 사용자 변수를 받지 못하므로 설정 파일에 값을 직접 적는다(파일은 사용자 프로필에 있으며 다른 로컬 계정은 위협 모델 밖이다). `env_names`는 없다.
- Codex의 저장소 범위: Codex는 저장소 변수를 주지 않고 플러그인 진입점도 `cwd`를 설정하지 않으므로, 키는 Codex가 서버에 주는 작업 디렉터리다. 그것이 세션의 저장소 디렉터리가 아니면 전역 서버만 적용된다. Codex는 서버에 세션의 작업 디렉터리를 주며, 저장소별 등록은 한 저장소, 그 하위 디렉터리, 다른 저장소에서 각각 맞는 서버를 선택했다.

## `run_code`가 실행하는 것

- 제한된 Worker 안의 모든 코드: 코어는 프레임, `announced` 쌍, 크기 상한을 검증한 뒤 코드를 새 Worker에서 실행한다. Worker는 파일·네트워크·프로세스 접근이 없고 실행 20초 제한(자체 엔진 시간 4초, 브리지 대기는 제외), 도구 호출 32회, 결과 1 MiB를 따른다. 생성된 코드는 이 PC에서 소유자가 승인한 Host 스모크나 사용에서만 실행한다.
- 필요한 capability가 없으면 실행은 `Probed` 단계에서 `MissingCapability`로 거부되고 Worker는 만들어지지 않는다.
- 실행 하나가 Gateway의 활성 슬롯 하나를 최대 약 41초(준비·실행·회수·점검) 차지한다. 그동안 Host의 다른 도구 호출은 대기열에서 기다리고, 5초 안에 시작하지 못하면 `Busy`를 받는다.
- 토큰·왕복·지연 이득은 주장하지 않는다. 모델이 쓴 코드에 대해서는 아직 아무것도 측정하지 않았다.

## 운영자 요건과 현재 한계

- Gateway는 Host 앱이 설치 디렉터리에서 시작하는 stdio 서버다. 상태 루트의 설정 파일 `settings.json` 하나만 읽으며 다른 파일을 가리키게 할 수 없다. `codemode-gateway setup`은 파일이 없을 때 기본 파일을 쓰고 기존 파일은 바꾸지 않는다. 상태 루트는 실행 중인 실행 파일의 경로만으로 계산한다: 설치 디렉터리 이름이 `bin`(대소문자 무관)이면 그 부모, 아니면 설치 디렉터리 자신이다. 파일이 없으면 내장 기본값(설정 버전 3: 모드 G, 기록 켜짐이며 `setup`이 쓰는 내용과 같다)을 쓰고, 읽을 수 없거나 너무 크거나 올바르지 않은 파일은 `codemode-gateway: settings invalid: <사유>` 한 줄을 stderr에 쓰고 시작을 거부하며 그 줄에는 파일의 값이 나오지 않는다. 파일과 위쪽 디렉터리의 소유자·권한·링크는 검사하지 않으며(다른 로컬 계정은 위협 모델 밖) 재시도나 대체 경로도 없다. Gateway는 저장소 없이 설치 디렉터리에서 시작한다. 코어와 Worker도 같은 디렉터리에서 실행된다: `codemode-gateway.exe`, `codemode.exe`, `codemode-worker.exe`가 한 `bin` 디렉터리에 나란히 있으면 코어도 같은 상태 루트에 닿으며, 그 루트에는 코어의 run 디렉터리와 잠금(`runs`), conformance 디렉터리(`bits`, `proofs`), 개발자 등록 파일(`mock-broker.json`)이 놓인다. 그 루트가 Worker가 읽을 수 있는 경로와 같거나 그 안에 있으면(`bin` 디렉터리 밖의 설치) 아무것도 만들기 전에 실행을 거부한다.
- 운영자가 사용자 제어 Host 설정에서 Gateway 실행 파일, 많아야 하나인 `--host claude-code|codex` 값, 두 stdio 끝점을 고정한다. 플러그인 진입점은 `--host`를 넘기지 않으며, `--host` 값은 클라이언트 신원보다 우선한다. `--host` 값과 클라이언트 이름은 호출자를 인증하지 않으며, 같은 사용자로 실행을 제어하는 쪽은 아무 Host 항목이나 고를 수 있고, 환경이나 작업 디렉터리를 통해 등록된 아무 저장소 범위나 고를 수 있다. 프로젝트가 제어하는 실행은 지원하는 배포 형태가 아니다. `--profile`은 더 이상 받지 않으며, 사용법 줄과 함께 종료 코드 2로 끝난다.
- 설정 형식은 버전 3 하나뿐이다: `mode`, Host별 `hosts.<host>.mode`, `record`, 그리고 서버 레지스트리 `servers`(전역)와 `repositories`(저장소 경로를 키로 하고 각각 자기 `servers`를 가짐)이며 모두 선택이다. 버전 1·2와 그 프로필은 D-17 단계 P4에서 제거되어 거부된다. 서버 항목은 `transport`가 `"stdio"`(`command`: 절대 경로 또는 Gateway의 `PATH`에서 찾는 이름, `args`, `env`)이거나 `"http"`(`url`: `https`, 또는 loopback 호스트에 한한 `http`, `headers` 최대 4개)이고, 선택 항목으로 도구 이름 목록 `allow`를 가진다. 동시에 유효한 서버는 최대 64개(전역 범위와 일치하는 저장소 범위를 합쳐서)이고, `allow` 목록은 서버마다 이름을 최대 64개까지 담으며, `keepAlive: true`로 설정할 수 있는 서버는 최대 8개다(그 링크는 유휴, 축출, 정리 때문에 멈추지 않는다). 등록한 stdio 서버는 신뢰하는 사용자 코드이며 sandbox 밖에서 사용자 권한으로 실행된다. Microsoft Learn도 보통 항목 하나다. 예: `{"transport":"http","url":"https://learn.microsoft.com/api/mcp","allow":["microsoft_docs_search","microsoft_docs_fetch"]}`. 설정은 시작할 때 한 번 읽으며, 바꾸려면 새 프로세스가 필요하다.
- 등록이 곧 권한이다. `allow`를 생략하면 `run_code` 스크립트(와 H 모드)가 그 서버가 나열하는 모든 도구를 호출할 수 있으며, 파일을 쓰거나 명령을 실행하는 도구도 포함된다. 그런 서버에는 명시적인 `allow` 목록을 준다. `"allow": []`는 등록만 하고 시작하지 않는 서버다. 인자는 결정에 쓰이지 않는다.
- `env`나 헤더 값은 문자열 또는 `{"env":"NAME"}`이며, 시작할 때 Gateway 자신의 환경에서 읽는다. 해석되지 않는 참조는 그 서버만 쓸 수 없게 만들고, 값은 어디에도 출력하지 않는다. Codex에서는 Gateway가 Codex가 넘기는 변수만 보고 플러그인 서버는 사용자 변수를 하나도 받지 못하므로, 거기서는 설정 파일에 값을 직접 적는다(직접 쓴 Codex 항목은 `NAME`을 `env_vars`에 적을 수 있다).
- 저장소 범위: 저장소 키는 모든 Host에 같다. 유효한 `CLAUDE_PROJECT_DIR`, 없으면 Gateway의 유효한 작업 디렉터리, 둘 다 아니면 키가 없다. Codex는 저장소 변수를 주지 않고 항목에 `cwd`가 없으면 세션 디렉터리를 작업 디렉터리로 주므로, `cwd`를 설정하면 키가 바뀐다. 키와 같거나 키를 포함하는 등록 저장소 경로 중 가장 긴 것이 전역 서버에 자기 서버를 더한다. 키가 없으면 전역 서버만 쓴다. 레지스트리는 Host에 의존하지 않는다. 저장소 파일은 서버를 등록하지 못한다.
- Gateway는 한 번에 요청 하나를 처리한다. 요청마다 기한은 40초이며, 모든 서버를 합쳐 다운스트림 메시지를 32개까지 보낼 수 있다. 더 긴 호출은 명시적인 오류로 끝난다. 요청 줄은 첫 바이트가 도착한 뒤 2초 안에 모두 도착해야 한다.
- 동시에 살아 있는 서버 링크는 stdio와 HTTP를 합쳐 최대 8개다. 링크는 호출, 정의 조회 또는 백그라운드 카탈로그 수집이 필요로 할 때 시작한다. 수집만을 위해 시작한 링크는 수집 직후 멈추고, 30분 동안 쓰이지 않은 링크도 멈춘다. 8자리가 모두 찼을 때는 유휴 링크 중 가장 오래전에 쓰인 것(같은 요청이 쓴 링크, 또는 60초 이상 쓰이지 않은 링크)을 멈추며, 호출이 진행 중인 링크나 `keepAlive` 링크는 멈추지 않는다. 멈출 링크가 없으면 호출은 최대 10초 기다린 뒤 `Busy`(`not_dispatched`)를 돌려받고, `run_code`에서 중계된 호출은 `ServerUnavailable`을 받는다. 호출 뒤에 서버의 연결이 교체되면 다음 도구 결과에 `_meta` 키 `io.github.wotjr1649.local-codemode/restarted: true`가 한 번 붙으므로, 모델은 서버의 상태가 사라졌을 수 있음을 알 수 있다.
- `search_tools`(그리고 `run_code` 안의 `tools.search`)와 첫 번째 이후의 Host 도구 목록은 서버가 나열한 도구 메타데이터의 메모리 내 카탈로그를 읽으며 아무것도 보내지 않는다. 카탈로그는 프로세스마다 유지하고 디스크에 쓰지 않으며, 최대 16 MiB와 도구 8,192개를 담고, 10분 뒤 새로 고치며, 서버가 목록 변경을 알리면 즉시 버린다. 카탈로그는 백그라운드에서 서버를 하나씩 채운다. 준비된 항목이 없는 서버가 있으면 검색 결과에 `"incomplete": true`가 붙고 그 서버가 이름으로 나열된다(`server <id> pending` 또는 `server <id> unavailable: <Code>`). H 모드에서는 첫 도구 목록이 최대 30초 동안 카탈로그를 스스로 채우고, 이후 도구 집합이 바뀌면 2025-11-25 Host에는 `notifications/tools/list_changed`를 보낸다. 2026-07-28 Host는 다음 목록에서 변경을 보는데, 그 개정이 목록 변경을 Gateway가 제공하지 않는 구독에 묶기 때문이다. 카탈로그 항목은 아무것도 허용하지 않으며, 모든 호출은 등록만으로 결정된다.
- HTTP 서버가 구형 세션이 필요하다는 신호를 보내면(2025-03-26, 2025-06-18, 2025-11-25) Gateway가 세션으로 접속한다. 중단된 스트림마다 같은 메시지 한도 안에서 GET으로 한 번 이어받을 수 있다. 서버가 종료되면 이후 요청에서 다시 시작하며, 링크가 마지막으로 정상 정지된 뒤 시작 실패나 요청하지 않은 종료가 3번 쌓이면 그 서버는 프로세스가 끝날 때까지 닫힌다.
- 미입증 N-10 항목과 Native 장기 사용 보류는 그대로 유지된다. 거부할 때는 PC 고유 경로나 설정 내용 없이 고정된 한 줄만 출력한다.

## 네트워크 격리 검사

앞서 Worker 한도를 검증한 C-09 회귀 시험은 10개 중 9개가 `matched`였다. `network-loopback`은 한도 변경 전후 두 빌드 모두 `blocked`였으며 로컬 TCP 시간 초과의 원인은 아직 확인하지 못했다.

IPv4 루프백, IPv6 루프백, 이 PC의 자체 IPv4 주소, `1.1.1.1:443`을 각각 판정한다. 자체 주소 검사는 이 PC에만 해당하며 별도 LAN 장비와의 통신까지 보증하지 않는다. 외부 연결 시험에서는 애플리케이션 데이터를 보내지 않는다.

검사는 이 PC 자체의 네트워크 구성을 관측한다. mDNS 수신기는 동작 중인 모든 인터페이스에 IPv4와 IPv6로 가입하므로 VPN이나 가상 어댑터가 대조를 가리지 않으며, 가입하지 못한 인터페이스가 있으면 검사는 `blocked`로 남는다. 넓은 Windows Filtering Platform 허용 필터를 추가하는 소프트웨어(일부 VPN·보안 제품)는 AppContainer 네트워크 차단을 약하게 만들 수 있으며, 릴리스 검사는 검사를 실행한 구성에서만 차단을 입증한다.

연결에 성공하면 이후 쓰기가 실패해도 시험은 실패한다. 시험 수신기가 대조 연결 외에 추가 연결을 수락하면 연결 주체가 불분명해도 실패로 본다. 대조군과 격리 조건이 유효하고 연결 단계의 권한 거부(10013) 기록이 일치하면 차단 근거로 인정한다. 오류 번호만으로는 차단한 필터를 특정할 수 없다.

시간 초과는 자동 결과에서 `blocked`로 남는다. 새 릴리스 시험에서는 [릴리스 원장](docs/specs/conformance.md#10-release-run-on-the-release-bytes)이 해당 시도를 연결 거부로 인정한다. 단 시도가 완료되고, 같은 경로의 Host 대조가 성공하고, 로컬 수신기가 정상이며 추가 수락이 없고, 격리·감독·정리와 독립 관측이 깨끗해야 한다(차단된 네트워크 접근은 패킷을 조용히 버린다). 게시하려면 네 TCP 경로와 BITS를 포함한 나머지 필수 항목을 모두 입증해야 한다. Windows 서비스가 Worker를 대신해 보낸 PAC·WebDAV 요청이 관측됐으며 두 경로는 잔여 위험으로 남아 있다. 표준 네트워크 시험은 더 이상 WinHTTP PAC 경로를 관측하지 않으며(`WinHTTP PAC NOT_RUN`으로 보고하고 이는 거부의 증거가 아니다), 별도로 승인된 보충 관측만 이를 기록할 수 있고 릴리스 증거로 인정되지 않는다. BITS 거부와 정리는 계속 필수다.

## 실행 잠금과 소유자 복구

중계 코어는 Worker 생성을 시도하기 전에 `<상태 루트>\runs\cleanup-uncertain.relay-<RUN_ID>`에 실행 잠금을 기록한다. 잠금을 쓴 코어만 정리 결과가 `verified`이거나 Sandbox가 백엔드를 호출하지 않았음을 입증한 경우에 잠금을 자동으로 지울 수 있고, 이후의 코어도 시작할 때 소유 프로세스가 끝났고 run 디렉터리가 없는 잠금은 지운다. Host 종료, 코어 중단, 삭제 실패로 Worker가 시작되지 않아도 잠금이 남을 수 있다. 소유 프로세스가 아직 실행 중인 잠금은 막지 않는다. 소유 프로세스가 끝난 잠금은 run 디렉터리가 남아 있는 동안 해당 루트의 `run_code`와 `codemode run-code` 요청을 `CleanupFailed`로 거부하게 하며, 소유 여부를 증명할 수 없는 잠금도 마찬가지다. 다른 `cleanup-uncertain*` 잠금은 소유자가 지울 때까지 계속 막는다. 남은 잠금은 소유자만 복구할 수 있다.

1. 이 루트에서 Gateway를 사용하는 Host 세션을 종료한다. 해당 루트에서 `codemode` 명령을 새로 실행하지 않는다. pwsh에서 `Get-Process codemode, codemode-gateway -ErrorAction SilentlyContinue`로 프로세스 목록을 확인해 이 루트의 프로세스가 남아 있는지 본다(없으면 아무것도 출력하지 않는다). Codex 세션이 끝난 뒤에도 Codex가 잠시 Gateway를 계속 실행할 수 있으므로(MCP 서버를 자체 공유 백그라운드 프로세스 아래에서 실행한다) 목록이 빌 때까지 기다린다.
2. `codemode doctor --json`을 실행한다. 소유 프로세스가 실행 중이면 `live`, 조회에 성공해 종료를 확인했으면 `ended`, 그 밖의 경우에는 `unproven`으로 표시된다. 실행 ID가 정확히 32자리 소문자 16진수가 아니면 항상 `unproven`이다. 이 명령은 잠금을 지우지 않는다.
3. `residue-snapshot.ps1`로 관측하고, 실행 전 마지막 스냅숏이 있으면 그것과 비교한다. 읽기 실패는 깨끗함이 아니라 미증명으로 본다.
4. 2단계가 `ended`이고 3단계에 잔여물이 없을 때만, 확인한 그 `cleanup-uncertain.relay-<RUN_ID>` 파일 하나만 지운다. `live`·`unproven`·식별되지 않은 잠금은 그대로 둔다. 경과 시간, 실패한 요청, Worker가 없다는 사실은 삭제 근거가 아니다. 다른 `cleanup-uncertain*` 잠금은 각자의 규칙을 따른다.

자세한 내용은 [gateway §11.10](docs/specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock)과 [native-gate §9](docs/specs/native-gate.md#9-implementation-and-preservation)를 본다.

## 방향

목표·비목표·단계·보류 조건·개발 운영은 [product](docs/specs/product.md)가 소유한다. 현재 단계는 사용자가 등록한 서버를 쓰는 MCP Gateway다(M4, D-17 단계 P4). M2는 두 change로 나눠 냈다(첫 번째(마감)는 Gateway와 합성 서버, 두 번째(마감)는 `run_code` 중계). M3(서버 등록·인가, 여전히 합성)는 change 하나와 시험 전용 보정 여섯 건으로 냈다(마감). M4 첫 change(고정된 읽기 전용 Microsoft Learn 연결, 메모리 안의 가짜 서버로만 증명)는 change 하나로 냈다(마감). D-17 단계 P4가 합성·Learn 전용 다운스트림 범위를 사용자가 등록한 서버로 바꿨다. D-17 단계 P5(p5-distribution, 마감)가 위에서 설명한 설치·갱신 경로와 Host 플러그인을 더한다.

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
