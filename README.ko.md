# local-codemode

[English](README.md) | [한국어](README.ko.md)

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고, 모델이 쓴 제한된 JS 코드로 조합해 필요한 결과만 돌려주도록 한다. 생성 코드는 격리된 Worker 프로세스 안에서 매번 새로 만드는 JavaScript runtime에서만 돈다. Windows에서는 Worker를 MXC Native PSEC로 격리하며, 필요한 capability나 필수 관측을 검증할 수 없으면 실행을 거부한다.

v0.7.0부터는 옵션 없이 실행한 `codex`나 `claude`의 스크립트를 앱의 내장 코드 모드 대신 여기서 실행할 수 있다([앱 자체의 스크립트](#앱-자체의-스크립트)). PC 한 대에서, 로그인한 원본 앱과 실제 모델로 시험했다.

## 현재 상태

- 마감한 change: native-gate(Windows Native 관문), run-code-slice(P0 `run-code`), run-code-fixes(결함 수정과 관문 행 재수집), maint-2026-12(의존성 갱신·재관문 자동화), m2-synthetic-gateway(M2 첫 change: 별도 Cargo workspace의 stdio MCP Gateway `codemode-gateway.exe`, 고정 합성 MCP 서버, G 모드 탐색 도구, H 모드 Broker 직접 도구), m2-run-code(M2 두 번째 change: G 모드의 `run_code`는 검토된 고정 fixture만 `codemode.exe relay`를 거쳐 관문 검증된 새 Worker에서 실행하고, Worker는 Gateway의 Broker 판정을 거쳐 허용된 합성 도구에만 닿는다. 내부 IPC 버전 2, 코드 안 탐색(`tools.search`, `tools.describe`), `get_tool_definition` 결과의 TS 선언, 명시적 콘텐츠 블록(`tools.result`)), m2-followups(M2 후속: 실행 ID 확인, 중계 결과 검증, Worker 이전 run 잠금 해제, 자식 프로세스 핸들 목록 명시, 재관문과 fixture 명령 감독), m2-resource-checks(자원 사용과 증거 품질), m3-authorization(M3 서버 등록·인가 change: 명시적 설정 버전 2(정확한 합성 권한), 두 버전 모두에 대한 설정 출처 증명(이후 설치 시작 재설계에서 제거됨), 고정 `run_code` 진입점의 별도 로컬 권한, N-10의 합성 증거 행. 실제 대상에 대해 아무것도 허용하지 않는다)와 그 시험 전용 증거 보정 여섯 건(m3-pressure-observation, m3-pipe-closure, m3-b4-order, m3-closed-order, m3-p6-teardown, m3-peer-death), gateway-run-loop(Gateway 실행 루프 유지보수: 준비 기한 live-lock 수정, stop과 panic 집계, B-4 보류 시험의 ignore 표시), m4-learn-readonly(첫 M4 change: 고정된 읽기 전용 Microsoft Learn 연결, in-memory fake로만 입증), m4-learn-hardening(Learn 응답 파싱 강화, TLS 설정 시험 보강, held-flush 시험 수정), m4-learn-first-contact(Learn 실제 연결 driver와 tools/list vector 보정. 승인된 1회 실행은 요청 전에 시작 단계에서 거부됨), m4-learn-live-root(live driver의 root를 비공개 fixture 폴더로 옮기고 무네트워크 시작 점검 추가. 승인된 메타데이터 전용 접촉 1회 통과), p1-installed-start(D-17 P1: 설치 폴더에서 Gateway 시작, 설정 버전 3, 계정 증명 제거), p2-core-install(D-17 P2: 코어와 샌드박스를 설치 구조로 전환, gate 표 제거, 실행마다 deny 목록 계산, 생존 기준 실행 잠금, MXC 문서 근거의 conformance 판정), p3-generated-code(D-17 P3: `run_code`가 모델 생성 코드를 Worker에서 실행, fixture 목록과 `run-fixed` grant 제거, 실패 원인을 모델에 표시), p4-server-registry(D-17 P4: 사용자 설정에 전역 또는 저장소 경로별로 stdio·http 서버 등록, 등록이 곧 권한, 실패한 서버는 제외, 설정 버전 1·2와 `--profile`, 컴파일된 Learn 목록 제거), p4b-session-http(D-17 P4b: Streamable HTTP 세션이 필요한 HTTP 서버 지원과 진행 중 스트림 이어받기, 요청 기한 40초, `run_code` 실행 20초), p5-distribution(D-17 P5: `codemode-gateway setup`·`doctor`·`version`, `scripts/install.ps1`, Host 플러그인과 마켓플레이스 파일, 첫 클라이언트 신원에서 정하는 Host, OS 사전 점검과 실행 시점 probe의 결정, 정적 CRT, 그리고 빌드·릴리스 증명을 갖춘 변경 불가 GitHub 릴리스 v0.1.1과 그 바이트에 대한 릴리스 conformance, Claude Code와 Codex의 Host 스모크), server-scale(등록 서버 수 상한 제거: 실행 중 연결은 최대 8개이고 유휴 연결은 정리하며, 검색과 H 목록은 메모리 안의 도구 목록을 읽는다), h-first-list(세션의 첫 H 도구 목록이 서버마다 별도 예산으로 모든 서버를 수집한다), conformance-mdns-interfaces(릴리스 검사의 mDNS 수신기가 IPv4와 IPv6로 모든 인터페이스에 가입하고, 가입하지 못한 인터페이스는 BLOCKED), release-0.2.0(변경 불가 GitHub 릴리스 v0.2.0과 그 바이트에 대한 릴리스 conformance, Claude Code와 Codex의 축소한 Host 스모크), install-layout(`codemode install`·`update`·`uninstall`, 버전별 폴더와 현재 버전 포인터, `~\.local-codemode`의 상태 폴더, 그리고 변경 불가 GitHub 릴리스 v0.3.0과 그 바이트에 대한 릴리스 conformance, Claude Code의 Host 스모크, Codex의 연결과 도구 목록 확인), release-pipeline(릴리스는 후보 실행 한 번이며, 시험한 파일을 소유자 승인 뒤 그대로 게시한다), reliability-0.3.1(응답 없는 서버 주소는 빨리 건너뜀, 실행 전 검사 단축, 원격 로그인 그룹 허용, 오류 코드 없는 로컬 TCP 시간 초과를 harness가 판정, 플러그인 entry가 첫 설치를 기다림, 그리고 변경 불가 GitHub 릴리스 v0.3.1과 그 바이트에 대한 릴리스 conformance, Claude Code의 Host 스모크, Codex의 연결과 도구 목록 확인), long-parallel-runs(`await`와 `tools.wait`, 최대 3600초 실행, 공유 Worker에서 동시에 64개까지의 스크립트, 병렬 호출, 끝난 실행의 프로세스가 사라지면 다음 시작이 지우는 실행 잠금, 격리 수정 세 건, 그리고 변경 불가 GitHub 릴리스 v0.4.0과 그 바이트에 대한 릴리스 conformance, Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), server-instructions와 codex-nesting-notice(모드 G의 Gateway가 등록한 서버의 이름을 담고 서버가 보낸 글은 담지 않는 MCP 서버 instructions를 보냄, Codex가 `run_code`를 `exec` 안에서 부르는 것을 README와 `doctor`가 알림, 그리고 변경 불가 GitHub 릴리스 v0.4.1과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계는 v0.4.0의 증거를 다시 씀), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), removable-drives와 fewer-requests(이동식 드라이브를 고정 드라이브와 똑같이 취급, 모드 G의 instructions와 도구 설명이 `run_code`만으로 충분하다고 알림, 도구 검색이 서버 ID도 보고 여러 단어 질의는 단어마다 따로 찾음, Claude Code의 플러그인 entry가 System32의 `cmd.exe`를 지정, 그리고 변경 불가 GitHub 릴리스 v0.5.0과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계도 이 바이트로 실행), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), short-tool-text와 lighter-start(G 모드의 목록에는 `run_code` 하나만 있고 두 Host의 첫 요청에 실림, 문제 없는 실행은 모델에게 값만 보여 주고 자세한 내용은 필요한 결과에만 담음, 긴 숫자를 정확히 읽음, core가 Worker를 시작하기 전에 System32 아래를 덜 검사함, 그리고 변경 불가 GitHub 릴리스 v0.6.0과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계도 이 바이트로 실행), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), fewer-retries(`run_code` 설명이 최상위 `return`이 없다는 것과 `tools.search`의 응답 형태를 알림, 빈 질의는 모든 도구를 나열하고, 거절한 검색은 부르는 법을, 아무것도 찾지 못한 검색은 해 볼 것을 알림, USB stick 시험은 drive 입력이 바뀔 때만 실행, 그리고 변경 불가 GitHub 릴리스 v0.6.1과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계는 v0.6.0의 증거를 다시 씀), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), run-code-v3와 script-console, search-partial-match(`run_code` 설명이 실행을 되도록 적게 하고, 작업이 서버와 도구를 지목하면 검색 없이 호출하며, 순서가 있는 호출은 script 하나에 담도록 요청함, script에서 `console.log`가 동작하고 그 글은 완료된 실행의 결과보다 앞에 옴, 모든 단어가 맞는 도구가 없는 검색은 가장 가까운 도구를 표시와 함께 돌려줌, 그리고 게시하지 않은 v0.6.2와 v0.6.3의 변경까지 담은 변경 불가 GitHub 릴리스 v0.6.4와 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계는 v0.6.0의 증거를 다시 씀), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), marketplace-listing(릴리스 태그가 가리키는 커밋이 그 릴리스의 `release.json`을 담도록 릴리스 workflow를 두 번 실행하고, 플러그인을 v0.6.4부터 wotjr1649/marketplace에 `local-codemode@wotjr1649`로 등록하며, 이 저장소 자체의 마켓플레이스 파일은 없앰), plain-start(옵션 없이 실행한 `codex`나 `claude`의 스크립트를 Worker에서 실행함, 그리고 변경 불가 GitHub 릴리스 v0.7.0과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계는 v0.6.0의 증거를 다시 씀), Claude Code의 `run_code` Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크).
- 있는 것: Rust 1.100.1의 4-crate 코어(protocol·sandbox·worker·cli), rquickjs 기반 Worker JS 런타임, `codemode run-code`용 Mock Broker 인가, 실행 시점 capability 인정, doctor·conformance, Gateway workspace.
- 없는 것: 사용자가 등록한 헤더·환경 값을 넘어서는 인증, 그리고 실제 세션 서버에 대한 증명(D-17 단계 P4b의 세션 Streamable HTTP는 메모리 안의 가짜 서버로만 증명했다). 단계 P4부터 Gateway는 사용자가 설정 파일에 등록한 MCP 서버(stdio와 HTTP)를 G·H 두 모드에서 쓴다. 자동 시험은 합성 서버와 메모리 안의 HTTP 가짜 서버만 쓰며, 소유자가 승인한 Microsoft Learn 실제 접촉 한 번(`server/discover` 1회와 같은 요청의 `tools/list`)은 P4 이전에 통과했다. 릴리스 conformance는 개발 PC 한 대에서 실행했고 WinHTTP PAC 경로는 실행하지 않았다([네트워크 격리 검사](#네트워크-격리-검사) 참조).
- 실행마다 관측할 수 없는 capability는 PC별로 저장한 기록이 아니라 릴리스 바이트에 대한 전체 conformance 실행에서 인정하고, 실행별 관측이 하나라도 실패하면 실행을 거부한다(fail-closed). 검사와 한계는 각 change의 로컬 증거 기록(git 제외 `artifacts/<id>/verification.md`)을 따른다.

## 설치·갱신·제거

아래 설치 명령은 이 저장소의 게시된 릴리스에서 설치하며, 릴리스는 페이로드에 빌드 증명이 붙은 변경 불가 GitHub 릴리스다. 이 명령은 v0.3.0 이후의 것이고, v0.1.1과 v0.2.0은 `install.ps1` 스크립트를 함께 배포했다(해당 릴리스 페이지 참고).

- 요건: x64의 Windows 11 24H2 이상(빌드 26100 이상). 이는 사전 점검일 뿐이고 결정은 실행 시점 probe가 한다(MXC PSEC·deny-path 지원, 실행별 관측, 시험된 드라이브 종류). 거부하면 고정된 사유를 출력하며, 누적 업데이트 누락만이 원인일 수 있는 경우에는 "install the latest Windows cumulative update, then run setup again"을 덧붙인다. Native 증거는 개발 PC의 빌드에 대해서만 있다. v0.5.0부터 고정 드라이브와 이동식 드라이브는 똑같이 취급하며, 그 밖의 종류(네트워크·광학·RAM 디스크·알 수 없음)의 문자 드라이브가 있으면 실행을 거부한다. 이동식 드라이브의 한계: exFAT·FAT32 볼륨은 허용한다. 두 형식은 가상 디스크의 고정 볼륨으로만 시험했고, USB 메모리로는 시험하지 않았다. Worker가 살아 있는 동안 같은 문자 아래에서 매체를 바꾸면(예: 카드 리더) 알아채지 못한다. 빈 카드 리더는 이동식 드라이브로 보고될 수 있고, 이때 시작은 성공할 수도 거부(fail closed)될 수도 있다(시험하지 않았다). 읽을 수 없거나 잠긴 드라이브가 있으면 시작이 거부될 수 있으며, 복구하거나 잠금을 풀거나 분리하면 된다. BitLocker로 암호화한 고정 드라이브는 잠금이 풀려 있으면 동작하고, 잠긴 드라이브는 지원하지 않는다. RDP나 SSH로 로그인한 Windows 세션이나 Remote Desktop Users 그룹에 속한 계정은 실행을 거부하는 이유가 되지 않는다. RDP와 SSH 로그인은 구현했으나 새로 로그인해 시험하지는 않았다. 다른 로컬 계정은 위협 모델 밖이며, 다른 계정의 권한에 기대는 검사는 없다.
- 구조: 설치 루트는 Windows Known Folder LocalAppData 아래 `local-codemode`이며 보통 `%LOCALAPPDATA%\local-codemode`다(옵션으로 바꿀 수 없고, `LOCALAPPDATA`가 Known Folder와 다르면 설치가 거부한다). `bin\<버전>\`에 한 릴리스의 `codemode-gateway.exe`, `codemode.exe`, `codemode-worker.exe`가 있고, `bin\current`가 새 세션이 시작할 버전을 가리키므로, 실행 중인 세션은 더 새로운 버전이 옆에 설치되어도 자기 실행 파일을 그대로 쓴다. 루트에는 `install.lock`도 있다(설치 중에는 `staging\`도). 상태(`settings.json`, `records`, `runs`)는 설치 루트 밖의 `~\.local-codemode`(Known Folder Profile이며 환경 변수에서 읽지 않는다)에 있다. 릴리스의 자산은 정확히 네 개다: 실행 파일 셋과 `SHA256SUMS`. `PATH`는 수정하지 않는다.

- 첫 설치: 릴리스 페이지(https://github.com/wotjr1649/local-codemode/releases)에서 `codemode.exe`를 내려받아 `gh attestation verify`로 확인한 뒤 그 폴더에서 실행한다(pwsh 또는 Windows PowerShell 5.1). `--version vX.Y.Z`는 최신 대신 그 릴리스를 고르고, `--no-provenance`는 내려받은 실행 파일의 `gh` 검사를 건너뛴다. 플러그인 hook(아래)은 수동 단계 없이 같은 일을 한다.

```powershell
gh attestation verify .\codemode.exe --repo wotjr1649/local-codemode --signer-workflow wotjr1649/local-codemode/.github/workflows/release.yml
.\codemode.exe install
```

- 갱신은 최신 릴리스를 받는다(`install --version vX.Y.Z`는 특정 릴리스를 고른다). 플러그인을 설치했다면 플러그인으로 갱신한다: 플러그인의 hook이 자신의 `release.json` 버전을 현재 버전으로 만들므로, `update`로 설치한 더 새 릴리스는 플러그인이 그 릴리스로 옮겨 가기 전까지 다음 세션 시작 때 되돌려진다. Host 세션을 닫을 필요가 없다: 새 버전은 실행 중인 버전 옆에 설치되고, 그 뒤에 시작하는 세션이 새 버전을 쓴다. 현재 버전에 설치된 `codemode.exe`로 실행한다:

```powershell
$bin = "$env:LOCALAPPDATA\local-codemode\bin"
& "$bin\$((Get-Content -Raw "$bin\current").Trim())\codemode.exe" update
```

- 제거는 포인터와 모든 버전 디렉터리를 지우고 `~\.local-codemode`의 설정·기록·run 디렉터리는 남긴다. `--purge`는 그 폴더와 설치 루트도 지운다: 두 경로를 출력하고, `--yes`가 없으면 확인을 묻는다. 어느 버전이든 Host 세션이 아직 실행 중이면 종료 코드 4로 끝나고 아무것도 지우지 않는다: 먼저 Host 세션을 닫는다. Host 플러그인을 먼저 제거하지 않으면 다음 세션 시작 때 그 hook이 바이너리를 다시 설치한다. 제거 프로그램은 자기 파일을 설치 루트의 `codemode-uninstall-<숫자>.exe`로 바꾸므로, 프로세스가 끝난 뒤 그 파일을 직접 지운다(다음 설치도 지운다).

```powershell
$bin = "$env:LOCALAPPDATA\local-codemode\bin"
& "$bin\$((Get-Content -Raw "$bin\current").Trim())\codemode.exe" uninstall
```

상태와 설치 루트까지 지우려면 `--purge`(와 `--yes`)를 덧붙인다.

- v0.7.0으로 올릴 때: 앱 자체의 스크립트를 Worker에서 실행할 수 있다([앱 자체의 스크립트](#앱-자체의-스크립트)). Claude Code는 자체 Code Mode가 꺼져 있으면 `run_script` 도구를 받는다. Codex CLI에서는 `codex setup`을 실행한다. Codex 플러그인은 `run_code`를 Codex 자체의 `exec` 안에 두지 않으므로 모델이 직접 부른다. `server/discover`에 이전 프로토콜 버전만 답하는 stdio 서버도 이제 동작한다. 전에는 거절했다. 모든 Host에서 플러그인을 업데이트하고 Host 세션을 다시 시작한다.
- v0.6.4로 올릴 때(v0.6.2와 v0.6.3은 게시하지 않았고 그 변경이 여기에 들어 있다): 이제 `run_code` 설명은 run을 되도록 적게 쓰고, 작업이 서버와 도구를 지정하면 검색 없이 호출하며, 순서가 있는 호출은 한 script에 넣고 `isError`나 거절(rejection)에서 멈추라고 알린다. 이제 모든 단어를 가진 도구가 없는 `tools.search`는, 최소 한 단어가 일치하고, 빠진 서버가 없고 동률인 도구가 20개 이하이면, 단어를 가장 많이 가진 도구를 그렇다는 표시와 함께 돌려준다. 이제 `run_code` 스크립트에서 `console.log`(`info`, `warn`, `error`, `debug`도)가 동작하고, 그 글은 끝까지 실행된 run의 결과 앞에 온다. H 모드는 그대로다. 모든 Host에서 플러그인을 업데이트하고 Host 세션을 다시 시작한다.
- v0.6.1로 올릴 때: `run_code` 설명이 이제 최상위 `return`이 없다는 것과 `tools.search`를 부르는 법을 알린다. `tools.search('')`는 거절하지 않고 모든 도구를 나열하고, 거절한 검색은 부르는 법을 알리며, 단어를 넣었는데 아무것도 찾지 못한 검색은 빠진 서버가 없을 때 다음에 해 볼 것을 알린다. H 모드는 그대로다. 모든 Host에서 플러그인을 업데이트하고 Host 세션을 다시 시작한다.
- v0.6.0으로 올릴 때: G 모드에서 Gateway는 `run_code` 하나만 목록에 올린다. `search_tools`와 `get_tool_definition`은 G 모드에서 더 이상 MCP 도구가 아니며(호출하면 unknown-tool 오류), 스크립트가 `run_code` 안에서 `tools.search`와 `tools.describe`를 쓴다. H 모드는 그대로다. 16·17자리 숫자 상당수가 마지막 자리에서 1 어긋나게 읽혔는데(v0.5.0도 같다), 이제 정확히 읽는다. core가 Worker를 시작하기 전에 System32 아래를 덜 검사하므로 첫 실행이 가벼워졌다: PC 1대에서 모델 없이 30회씩 짝지어 비교했을 때 첫 실행의 CPU 시간 중앙값은 1203 ms에서 219 ms로, 걸린 시간은 715 ms에서 205 ms로 줄었다(이 차이에는 codegen unit 하나로 빌드한 효과가 섞여 있다). 모든 Host에서 플러그인을 업데이트하고 Host 세션을 다시 시작한다.
- v0.4.0으로 올릴 때: `tools.call`, `tools.search`, `tools.describe`가 이제 Promise를 돌려준다. `await` 없이 결과를 쓰는 스크립트는 실패한다. 모든 Host에서 플러그인을 갱신하고 Host 세션을 다시 시작한다. 실행 중인 세션은 이전 Gateway와 이전 시간 제한을 그대로 쓴다. 서버 항목의 `"parallel"`은 모든 Host가 v0.4.0을 쓰게 된 뒤에 추가한다. 이전 Gateway는 모르는 항목이 있으면 거부한다.
- v0.2.0에서 옮기기(한 번): v0.3.0은 v0.2.0 설치를 옮기지 않는다. `%LOCALAPPDATA%\local-codemode`에 v0.2.0 항목(`install.ps1`, `install.ps1.old`, `install.ps1.new`, `expected-version`, `bin.old`, `records`, `runs`, `settings.json`, 또는 `bin` 바로 아래의 실행 파일)이 하나라도 있으면 `install`과 `update`는 종료 코드 3으로 끝나고 아무것도 바꾸지 않는다. 먼저 모든 Host 세션을 닫고, `%LOCALAPPDATA%\local-codemode\settings.json`을 `~\.local-codemode\settings.json`으로 복사하고(폴더를 만든다), v0.2.0 스크립트 `pwsh -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\local-codemode\install.ps1" -Action Uninstall -Purge`를 실행해 옛 루트 전체를 지운 뒤, 위와 같이 설치한다. 모든 Host에서 플러그인을 갱신한다: v0.2.0 플러그인을 아직 가진 Host는 옛 hook을 실행하며, 더 새로운 프로세스가 없으면 그 hook이 버전별 구조를 평면 v0.2.0 파일로 바꿔 놓을 수 있다.

- 설치 프로그램이 하는 일: `install.lock` 아래에서 `LOCALAPPDATA`가 Known Folder와 같은지, 루트에 v0.2.0 항목이 없는지 확인하고, 선택한 릴리스의 `SHA256SUMS`(`--release-json`이면 플러그인의 `release.json`)에서 해시 셋을 얻어 실행 파일 셋을 `<루트>\staging\<버전>\bin`에 내려받아 모든 파일을 해시와 대조한다. `gh`가 경로에 있으면 실행 파일마다 `gh attestation verify`도 실행한다(`gh`가 너무 오래됐거나 로그인하지 않은 경우를 포함해 실패하면 종료 코드 5로 끝난다: `gh auth login`을 하거나 `--no-provenance`를 준다. `--release-json`이면 고정된 해시가 기준이므로 `gh`를 실행하지 않는다). `gh`가 없으면 출처를 검증하지 않았다고 알리고 해시만으로 진행한다. 아무것도 놓기 전에 staging의 코어 `doctor --json`을 실행하고, staging 디렉터리를 `bin\<버전>`으로 옮기고, `codemode-gateway setup`을 실행하고(그 버전이 이미 놓여 있어도 실행하며 설정을 덮어쓰지 않는다), 그 뒤 `bin\current`를 쓴다. 그 시점 전에 실패하면 이번 실행이 만든 것을 지우고 이전 버전이 계속 현재로 남는다. 그다음 어떤 프로세스도 쓰지 않는 것을 지운다: 현재가 아닌 버전 디렉터리, 한 시간보다 오래된 `staging` 항목, 옛 제거 프로그램 사본. 실행 중인 Gateway·relay·`run-code`가 잡고 있는 버전 디렉터리는 남고, 지우지 못한 것은 목록으로 알리며 종료 코드를 바꾸지 않는다. 네트워크 프로그램은 Windows 자신의 `%SystemRoot%\System32\curl.exe`뿐이고(설정 파일 없음, https만, 자동 리디렉션 없음, 64 MiB 상한), 보내는 요청은 최신 릴리스 API URL과 그 릴리스의 github.com 자산 URL뿐이며 클라이언트 이름은 `local-codemode-installer`이고, 리디렉션은 스스로 최대 5번만 따라가며 각각 목록에 있는 GitHub 자산 호스트의 https URL로만 간다(호스트 목록은 프로그램에 기록돼 있고, v0.1.1과 v0.2.0에서는 자산 URL이 목록에 있는 호스트 중 하나인 `release-assets.githubusercontent.com`으로 리디렉션됐다). `gh`는 자기 요청을 따로 한다. 링크나 루트의 모르는 항목은 따라가거나 지우지 않으며, 설치·갱신은 설정 파일을 지우거나 덮어쓰지 않는다. 종료 코드: 0 성공, 1 오류, 2 사용법, 3 OS·코어·환경 거부, 4 사용 중(다른 설치나 제거가 실행 중이거나, 제거가 사용 중인 버전을 발견함: Host 세션을 닫는다), 5 검증 실패. 설치 프로그램이 시작한 자식 프로세스가 끝났는지 확인할 수 없으면 더 이상 아무것도 바꾸지 않고 멈추며(`child_not_reaped`, 종료 코드 3) 루트에 `child-not-reaped` 파일을 남긴다(설치 프로그램은 그런 자식을 시작하기 전에 이 파일을 만들고 자식이 끝난 것을 확인한 뒤에만 지우므로, 그 사이에 실행이 강제 종료돼도 파일이 남는다). 이후의 모든 실행은 Host 세션을 닫거나 Windows를 다시 시작한 뒤 그 파일을 직접 지울 때까지 이 파일 때문에 멈춘다(설치 프로그램은 그 외에는 이 파일을 지우지 않으며 `--purge`도 거부하고, 플러그인 hook은 이 파일을 쓰지 않는다).
- 신뢰: 내려받은 `codemode.exe`를 실행하는 것은 릴리스 호스트를 신뢰하는 것이다. 먼저 `gh attestation verify .\codemode.exe --repo wotjr1649/local-codemode --signer-workflow wotjr1649/local-codemode/.github/workflows/release.yml`로 확인한다. 이어서 설치 프로그램이 내려받는 실행 파일 셋을 해시로, `gh`가 있으면 증명으로도 검증한다.
- Gateway 실행 파일의 명령: `serve [--host claude-code|codex]`(Host가 시작하는 것), `doctor [--host claude-code|codex]`, `setup`, `version`. `version`은 `X.Y.Z`를 출력한다. `setup`은 `codemode.exe`와 `codemode-worker.exe`가 옆에 일반 파일로 있는지 확인하고(없으면 종료 코드 1), 코어에 OS 점검을 맡기며(닫힌 사유 `os_too_old`, `arch_not_x64`, `os_unreadable`, `missing_capability`, `core_not_runnable` 중 하나와 함께 종료 코드 3), 기존 설정 파일은 바꾸지 않고 읽기만 하고(올바르지 않으면 종료 코드 2), 파일이 없으면 `{"version":3,"mode":"G","record":true}`를 만들며, `{"setup":"ok","settings":"written"|"kept","version":"X.Y.Z"}`를 출력한다. 되풀이해도 되고, 네트워크에 연결하지 않으며, Host 설정을 고치지 않는다.
- `doctor`는 gateway 명세에 나열한 멤버를 담은 JSON 객체 하나를 출력한다. 그중 `version`, `expected_version`(`bin\current`가 가리키는 버전 또는 `null`), `core`, `worker`(`codemode.exe`와 `codemode-worker.exe`의 말단 검사), `os`(`{"precheck":...,"probe":...,"hint":...}`이며 코어를 실행할 수 없으면 `probe`가 `"unavailable"`)가 새 멤버다. 네트워크에 연결하지 않고 등록된 서버도 시작하지 않으며, 제한된 자식 프로세스 하나(코어 자신의 `doctor --json`, 30초, 출력 상한 64 KiB)만 시작한다.

## Host 플러그인

플러그인 폴더 `plugins/local-codemode` 하나가 두 Host를 모두 맡는다. 이 플러그인은 소유자의 마켓플레이스 [wotjr1649/marketplace](https://github.com/wotjr1649/marketplace)에 `local-codemode@wotjr1649`로 등록돼 있고 릴리스 태그에 고정된다. 카탈로그는 새 릴리스를 확인한 뒤에야 새 태그로 옮기므로 플러그인이 최신 릴리스보다 뒤처질 수 있다. MCP 진입점은 Claude Code가 `.mcp.json`에서, Codex가 `.codex-plugin/plugin.json`에서 읽는다. 두 진입점은 `cmd.exe`를 지정하는 방식과 Codex의 `omit_tools_from`이 다르며, hook은 두 Host가 같은 것을 쓴다. 플러그인은 고정된 `cmd.exe` 진입점으로 설치된 Gateway를 시작한다. 이 진입점은 `%LOCALAPPDATA%\local-codemode\bin\current`를 읽어 그것이 가리키는 버전 디렉터리의 `codemode-gateway.exe`만 실행하고 그 파일이 없으면 9009로 끝나며(다른 `PATH` 항목으로 대체하지 않는다), Host의 작업 디렉터리를 유지하고, `--host`, `cwd`, 환경 키는 넘기지 않는다. 긴 스크립트를 Host가 중간에 끊지 않도록 도구 시간 제한 키 두 개, `timeout` 3720000(밀리초, Claude Code)과 `tool_timeout_sec` 3720(Codex)을 설정한다. Codex에는 `omit_tools_from` `["deferred", "code_mode"]`도 설정해 `run_code`가 첫 요청에 들어가고 Codex 자체 스크립트 도구 안에는 나오지 않게 한다. Claude Code는 `%SystemRoot%\System32\cmd.exe`를 바로 지정해 실행하고, 프로젝트 설정에 적힌 `LOCALAPPDATA`와 `SystemRoot`는 무시한다. 그래서 프로젝트의 `PATH` 설정으로는 이 `cmd.exe`를 바꿔치기할 수 없다. Codex는 자신의 `PATH`에서 `cmd.exe`를 찾으므로, 어느 `cmd.exe`를 쓸지는 사용자의 `PATH`가 정한다. 저장소가 이 `PATH`를 바꿀 방법은 찾지 못했다(Codex 0.180.0의 소스와 시험 기준). Host가 이름만으로 실행하는 다른 프로그램은 여전히 Host의 `PATH`를 따른다([workspace §1](docs/specs/workspace.md#1-actual-root-layout)).

- Claude Code: `claude plugin marketplace add wotjr1649/marketplace` 다음에 `claude plugin install local-codemode@wotjr1649`. 갱신: `claude plugin marketplace update wotjr1649` 다음에 `claude plugin update local-codemode@wotjr1649`. 새 버전은 다음 세션에서 불러온다. 제거: `claude plugin uninstall local-codemode@wotjr1649`. 기본 설치 범위는 `user`이며, 이 PC의 모든 Claude Code 세션에 codemode를 불러온다. `--scope local`(또는 `project`)로 한 디렉터리에 한정할 수 있다. 실행 중인 세션은 그 세션에서 codemode를 끄거나(`/mcp`) 세션이 끝날 때까지 Gateway를 유지한다.
- Codex: `codex plugin marketplace add wotjr1649/marketplace` 다음에 `codex plugin add local-codemode@wotjr1649`(`codex plugin list`에 설치됨·사용 설정됨으로 표시된다). hook은 `/hooks`에서 검토하고 신뢰한다. 갱신: `codex plugin marketplace upgrade wotjr1649` 다음에 `codex plugin add local-codemode@wotjr1649`를 실행하고, 바뀐 hook은 다시 신뢰한다. 제거: `codex plugin remove local-codemode@wotjr1649`, 그리고 그 마켓플레이스의 다른 플러그인을 쓰지 않으면 `codex plugin marketplace remove wotjr1649`.
- 플러그인을 설치하면 Gateway를 한 번도 호출하지 않는 세션에서도 모든 Claude Code 요청이 run_code 정의(약 310 토큰, 추정치)를, 모든 Codex 요청이 같은 정의(1,314바이트, 약 1.3 KB, 대략 310 토큰, 추정치)를 싣는다. 대부분은 Host의 프롬프트 캐시에서 읽힌다. codemode가 필요 없는 곳에서는 Claude Code에서 그 세션만 끄거나(`/mcp`) 플러그인을 `--scope local`로 설치한다. Codex에는 이 도구를 다시 지연(deferred)시키는 설정이 없으므로, 거기서는 플러그인을 제거한다.
- 순서와 복구: 마켓플레이스를 추가하고, 플러그인을 설치하고, 세션을 시작한다. 플러그인의 `SessionStart` hook(`async`이므로 첫 프롬프트를 지연하지 않는다)은 `bin\current`가 플러그인 `release.json`의 버전을 가리키고 그 버전 디렉터리에 실행 파일 셋이 있는지 확인하고, 그렇지 않으면 그 릴리스의 `codemode.exe`만(`release.json`의 SHA-256과 대조) `<루트>\staging\hook-<무작위>`에 내려받아 `codemode.exe install --release-json <플러그인의 release.json>`을 실행하며, 나머지는 위와 같이 내려받아 설치한다. 아무것도 닫을 필요가 없다: 새 버전은 실행 중인 세션이 쓰는 버전 옆에 설치되므로, 이미 실행 중인 세션은 자기 버전을 유지하고 그 뒤에 시작하거나 다시 연결한 세션은 `bin\current`가 가리키는 버전을 쓴다. 자신의 버전이 포인터와 다른 Gateway는 Host 세션을 다시 시작하라는 stderr 한 줄을 쓰고 계속 서비스한다. hook은 다른 설치가 실행 중일 때(종료 코드 4)는 조용히 있고, 그 밖의 실패는 고정된 한 줄 `local-codemode hook: the install or update did not complete (see the README)`을 쓰며, 직접 실행한 설치(위)가 사유를 보여 준다. 오래된 버전 stderr 줄은 Host에 보이지 않을 수 있으므로, 세션이 옛 버전인지는 `codemode-gateway.exe doctor`(`version`과 `expected_version` 비교)로 확인한다. 새로 설치할 때 `bin\current`가 없는 동안 플러그인의 서버 항목은 설치를 약 26초까지 기다린다. 따라서 Claude Code에서는 설치가 약 26초 안에, 그리고 Host의 시작 제한 안에 끝나면 첫 세션이 Reconnect 없이 연결된다. 설치가 그보다 오래 걸리면 Reconnect가 한 번 필요하고, 설치가 거부되거나 hook이 실행되지 않으면 서버는 즉시가 아니라 약 26초 뒤에 실패한다. Codex는 플러그인의 `SessionStart` hook을 찾아내고 실행 전에 검토를 요청한다("Hooks need review"). 사용자가 신뢰한 뒤 Codex는 세션이 열릴 때가 아니라 세션의 첫 턴에 hook을 비동기로 실행하므로, 따라서 새로 설치한 경우 hook이 실행되기 전에는 Gateway가 시작에 실패할 수 있으며, 비동기 설치가 끝난 뒤 서버를 다시 연결하거나 새 세션을 시작한다. Codex 사용자는 `codemode-gateway.exe doctor --host codex`의 `version`과 `expected_version`을 비교해 더 새로운 버전이 기다리는지 본다.
- Host와 모드: `--host`가 없으면 Gateway는 첫 클라이언트 신원(`initialize`의 `clientInfo.name`, 또는 첫 2026-07-28 요청의 신원)에서 Host를 한 번 정한다. 대소문자를 구분하는 정확한 대응이며, `claude-code`는 `claude-code`, `codex-mcp-client`는 `codex`, 그 밖이거나 없으면 `default`다. 모드는 그 Host의 `hosts` 항목, 없으면 최상위 `mode`, 없으면 G이며 그 시점에 고정된다. Claude Code는 `claude-code`를 보내는 것이 관측되었으므로 `hosts.claude-code`가 적용된다. 이름은 사용자가 쓴 항목 중에서만 고르고 아무것도 인증하지 않는다.
- 서버 등록과 비밀 값: 서버는 사용자 설정 파일(상태 루트 `~\.local-codemode`의 `settings.json`)에서만 등록하며 저장소 파일은 서버를 등록하지 못한다. 일부 Host 모드(`claude -p`, SDK, 권한 우회 세션)는 프로젝트 서버를 확인 없이 불러오고 Gateway는 Host 승인에 기대지 않기 때문이다. Claude Code에서는 `{"env":"NAME"}` 참조가 사용자 변수가 담긴 Gateway 환경에서 읽힌다. Codex에서는 플러그인 서버가 사용자 변수를 받지 못하므로 설정 파일에 값을 직접 적는다(파일은 사용자 프로필에 있으며 다른 로컬 계정은 위협 모델 밖이다). `env_names`는 없다.
- Codex의 저장소 범위: Codex는 저장소 변수를 주지 않고 플러그인 진입점도 `cwd`를 설정하지 않으므로, 키는 Codex가 서버에 주는 작업 디렉터리다. 그것이 세션의 저장소 디렉터리가 아니면 전역 서버만 적용된다. Codex는 서버에 세션의 작업 디렉터리를 주며, 저장소별 등록은 한 저장소, 그 하위 디렉터리, 다른 저장소에서 각각 맞는 서버를 선택했다.

## `run_code`가 실행하는 것

`run_code`는 JavaScript 스크립트(`code`)와 선택 값 `timeout_seconds`를 받는다. 스크립트는 파일·네트워크·프로세스에 접근할 수 없는 제한된 Worker에서 돈다. 바깥과 통하는 길은 등록해 둔 도구뿐이다.

`tools.call(server_id, tool_id, args)`, `tools.search(query)`, `tools.describe(server_id, tool_id)`는 Promise를 돌려주므로 `await`를 붙인다. 최상위 `await`를 쓸 수 있다. 최상위 `return`은 없고, 마지막 식의 값이 결과가 된다. 끝까지 실행된 run은 `console.log` 글이 결과 앞에 오고, 실패한 run은 오류만 보여 준다.

```js
const [a, b] = await Promise.all([
  tools.call("files", "read", { path: "a.txt" }),
  tools.call("files", "read", { path: "b.txt" }),
]);
[a.content, b.content]
```

(서버와 도구 이름은 예시다. 실제로는 등록한 이름을 쓴다.)

오래 걸리는 작업은 `tools.wait(ms)`로 기다리며 상태를 확인하고, 전체 대기가 들어가도록 `timeout_seconds`를 준다(기본 120). `tools.wait`는 아무것도 보내지 않으며, 쓸 수 있는 유일한 타이머다.

```js
let status = await tools.call("ci", "status", { id: 1 });
while (status.structuredContent.state === "running") {
  await tools.wait(30000);
  status = await tools.call("ci", "status", { id: 1 });
}
status.structuredContent
```

- 시작한 호출과 대기가 모두 끝나야 실행이 끝난다. 거부(reject)된 Promise를 아무도 처리하지 않으면 실행은 실패한다.
- 동시에 보낸 호출은 끝나는 순서가 정해져 있지 않다. 쓰기 순서가 중요하면 하나씩 `await`한다. `Promise.all`이 실패해도 나머지 호출은 멈추지 않고, 이미 한 일도 되돌리지 않는다. 어떤 호출도 자동으로 다시 시도하지 않는다.
- **시간:** `timeout_seconds`는 1~3600이고 기본값은 120이다. 도구가 걸리는 시간도 여기에 포함된다. 스크립트 자체의 계산은 CPU 시간 4초까지이며, 기다린 시간은 세지 않는다.
- **실행 하나의 한도:** 코드 64 KiB, 도구 호출 128회(동시에는 8개까지이고 아홉 번째는 기다린다), 도구 결과 합계 1 MiB, 최종 결과 1 MiB, JavaScript 메모리 약 64 MiB. 1 MiB를 넘는 서버 응답은 그 호출 하나만 실패시키고 서버는 계속 쓸 수 있다. 그 호출은 실행됐을 수 있으므로 더 적게 요청한다(필터, 페이지, 개수 제한).
- 필요한 Windows capability가 없으면 `MissingCapability`로 거부하며 Worker를 만들지 않는다.
- 모델 없이 지연·CPU 시간·메모리를 한 번 쟀다([모델 없이 잰 비용](#모델-없이-잰-비용)). 모델을 쓴 측정은 여기에 게시하지 않았으므로, 토큰·왕복·지연·작업 성공이 나아진다고 주장하지 않는다.

## 앱 자체의 스크립트

v0.7.0에 새로 들어갔다. PC 한 대에서 합성 파일과 합성 MCP 서버로 시험했다. 로그인한 앱과 실제 모델로, `codex` 0.180.0과 `claude` 2.1.358, Claude Desktop의 Code 탭은 각각 스크립트 하나로 섞인 작업을 마쳤고 Codex 데스크톱은 `run_code`를 불렀다. 설정과 제거는 실제 계정에서 한 번 실행했다. 거절과 중지는 Code 탭에서는 실제 모델로, 터미널 앱 둘에서는 정해진 답만 하는 대역 모델로 시험했다.

`run_code`는 여기에 등록한 MCP 서버만 쓴다. 아래 경로는 더 넓다. 스크립트가 파일 수정이나 명령 실행처럼 앱 세션이 가진 도구를 쓴다. 스크립트는 같은 격리된 Worker에서 돈다. 각 호출은 앱으로 돌아가고, 앱이 자기 규칙을 적용하고 평소처럼 사용자에게 묻는다. 이 세션에서는 앱의 도구 목록이 스크립트가 쓸 수 있는 범위를 정하므로, 앱에서 신뢰한 프로젝트의 서버도 포함된다.

| 앱 | 쓸 수 있는 것 |
|---|---|
| Codex CLI | 아래 설정을 마치면, Codex가 스크립트에 제공하는 도구를 쓰는 스크립트 |
| Claude Code 터미널 | 플러그인의 `run_script` 도구로 세션의 도구를 쓰는 스크립트. `Workflow`와 local-codemode 자신의 도구는 빠진다 |
| Claude Desktop의 Code 탭(로컬 세션) | 같은 플러그인과 `run_script` |
| Codex 데스크톱 | 등록한 MCP 서버를 쓰는 `run_code`. 파일 수정과 명령은 따로 호출한다. 앱 자체의 JavaScript 도구 `node_repl`과 `cua_repl`은 켜진 채 남고, 거기에 준 스크립트는 여기서 실행되지 않는다 |

Claude Desktop의 Chat과 Cowork, Claude의 dynamic workflow, 클라우드·WSL·SSH 세션, 관리자 권한 터미널은 다루지 않는다.

### Codex CLI

옵션 없이 실행한 `codex`는 이미 떠 있는 Codex 백그라운드 서버에 연결한다. 설정은 로그인할 때 시작되고 스크립트를 여기로 보내는 서버를 추가한다. 관리자 권한이 아닌 일반 터미널에서 실행한다.

```powershell
$bin = "$env:LOCALAPPDATA\local-codemode\bin"
$gw = "$bin\$((Get-Content -Raw "$bin\current").Trim())\codemode-gateway.exe"
& $gw codex setup        # 추가할 것을 모두 보여 주고 아무것도 바꾸지 않는다
& $gw codex setup --add  # 다시 보여 준 뒤 파일을 추가하고 서버를 시작한다
```

Codex 설정은 직접 바꾸지 않는다. `config.toml`에 넣을 두 줄과 그 줄이 대신하는 기존 줄을 출력한다. 하나는 내장 코드 모드를 끈 모델 목록을 가리키고, 다른 하나는 Codex가 자기 백그라운드 서버를 띄우지 않게 한다. 넣은 뒤에는 열려 있는 `codex`를 모두 닫고 다시 연다.

- `codex.exe` 0.180.0 이상에서 동작한다. 서버는 다른 버전으로 처음 시작할 때 모델과 로그인 없이 시험 스크립트 하나를 그 Codex로 실행하고 모델 목록을 새로 만든다. PC 전체에 적용되는 Codex 설정에 MCP 서버가 있으면 이때 한 번 켜질 수 있다. 스크립트가 여기서 실행되지 않으면 서버는 시작하지 않고, `& $gw codex start`가 이유를 알려 준다. 그러면 `codex`는 local-codemode를 업데이트할 때까지 스크립트 없이 동작한다. Codex를 업데이트한 뒤에는 Windows에 다시 로그인하거나 `& $gw codex setup --add`를 실행한다. 이미 실행 중인 서버는 이전 버전으로 계속 동작한다.
- 서버가 없으면 `codex`는 스크립트 도구 없이 `run_code`를 갖고 열린다. Codex를 업데이트한 뒤에는 그대로인지 확인한다.
- `codex`가 열려 있을 때 서버가 끝나면 스크립트는 실패하고, `codex`는 2분쯤 다시 연결을 시도한다. `& $gw codex start`로 서버를 다시 시작한다.
- `codex`를 닫아도 작업은 멈추지 않는다. Codex가 작업과 스크립트를 서버에서 계속하므로, 멈추려면 먼저 Esc를 누른다.
- 서버가 있으면 `codex`에 `exec`와 `run_code`가 함께 나온다. `exec`는 파일, 명령, `config.toml`의 서버를 쓰고, `run_code`는 여기에 등록한 서버만 쓴다. AGENTS.md에 `run_code`를 쓰라고 적혀 있으면 모델이 파일이 필요한 작업에 실패할 수 있다.
- Codex는 한 MCP 서버로 가는 호출을 하나씩 차례로 한다. 동시에 하려면 `config.toml`의 그 서버 항목에 `supports_parallel_tool_calls = true`를 넣는다.
- `codex setup --add`는 실행 중인 서버를 끝내므로 열려 있는 `codex`를 먼저 모두 닫는다.
- 스크립트가 실행한 명령은 터미널에서 지정한 변수가 아니라 로그인할 때의 변수를 본다.
- 제거하려면 두 줄을 빼거나 예전 줄로 되돌린 뒤 `& $gw codex remove`를 실행한다. local-codemode를 제거하기 전에 해야 한다.

### Claude Code

세션이 시작되면 플러그인이 `run_script`를 추가한다. Claude Code의 자체 Code Mode는 꺼져 있어야 한다. 켜져 있으면 `run_script`를 추가하지 않고 상태 줄로 알린다. [문제 해결](#문제-해결)의 방법으로 끄고 새 세션을 시작한다. Claude Desktop의 Code 탭에서 쓰려면 먼저 터미널에서 플러그인을 설치하고 세션을 한 번 시작한다. 데스크톱 앱이 설치하는 파일은 Windows가 다른 위치로 돌릴 수 있기 때문이다. 같은 차례에서 이미 허용한 호출도 다시 물을 수 있다. 거절한 호출은 스크립트 안에서 실패한다. 스크립트가 그 실패를 처리하면 계속 진행하므로, 멈추려면 Esc를 한 번 더 누른다.

터미널 세션의 주 대화에서 10초쯤 넘게 걸리는 스크립트는 번호를 먼저 답하고 혼자 계속 실행된다. 그래서 함께 시작해 먼저 끝난 스크립트의 결과가 늦어지지 않는다. Claude는 나중에 `wait`로 결과를 받거나 `stop`으로 끝낸다. 둘 다 `run_script`의 입력이다.

- 상태 줄에 혼자 실행 중인 스크립트 수가 나온다. Claude가 쉬고 있을 때 하나가 끝나면 플러그인이 그 번호를 담은 한 줄로 새 차례를 요청한다.
- 이런 스크립트의 호출은 주 대화의 차례가 진행 중일 때만 나간다. 차례와 차례 사이에는 보류된다.
- 차례가 진행 중일 때 Esc를 누르면 이전 차례에서 시작한 것까지 주 대화의 모든 스크립트가 멈춘다. 차례 사이에는 Claude에게 멈추라고 하거나 세션을 닫는다.
- `run_script`에 건 규칙과 hook은 `wait`와 `stop`에도 적용된다. 이때 호출에는 해당 스크립트의 원문이 들어간다. `run_script`마다 묻는 규칙이면 `wait`와 `stop`에서도 매번 묻는다. 관리자가 건 호출 전 hook에는 번호만 보일 수 있다.
- 하위 에이전트, `claude -p`, Claude Desktop의 Code 탭에서는 스크립트가 끝나야 답이 나온다.
- 플러그인을 다시 불러오면 실행 중이던 스크립트는 사라지고, 그 번호로 물으면 사라졌다고 답한다.

터미널 세션의 주 대화에서 Claude에게는 스크립트가 부를 수 있는 도구 대신 `run_script`가 보인다. 가려지는 도구는 `Bash`, `PowerShell`, `Read`, `Write`, `Edit`, `Glob`, `Grep`와 연결된 MCP 서버의 도구다. 그래서 따로 말하지 않아도 스크립트로 일한다. 가려진 도구는 세션에 그대로 있고, 스크립트는 전과 같은 규칙, hook, 승인을 거쳐 부른다.

- 가려진 MCP 도구의 이름은 다음 프롬프트와 함께 Claude에게 전달된다. 대화마다 한 번이고, 대화가 압축되면 다시 전달된다.
- 계획 모드에서는 이 도구들이 보인다. 그때는 Claude Code가 `run_script`마다 승인을 묻기 때문이다. 계획 모드에서 나오면 다시 가려진다.
- 첫 답 전에 플러그인이 작은 스크립트를 하나 실행한다. 제대로 끝나지 않으면 아무것도 가리지 않는다. 나중에 스크립트가 실행되지 않거나 시작도 전에 연달아 두 번 거절되면, 그 대화가 끝날 때까지 도구가 다시 보이고 답과 상태 줄로 알린다. 요청 하나만큼 늦게 보일 수 있고, 다른 플러그인의 hook이 끼어들면 다음 대화 압축 뒤에야 보일 수 있다.
- 진행 중인 대화에서 이렇게 바뀔 때마다 대화 전체가 프롬프트 캐시 없이 한 번 더 전송된다.
- 그 밖의 도구는 계속 보인다. 질문, 스킬, 에이전트, `WebSearch`, `Workflow`, 브라우저와 데스크톱용 도구가 여기에 든다([두 앱의 도구 목록](docs/specs/host-tools.md)). 하위 에이전트, `claude -p`, Claude Desktop의 Code 탭에서는 모든 도구가 그대로 보인다.
- 직접 도구를 계속 쓰려면 Claude Code 설정에서 스크립트 도구를 거부한다: `"permissions": { "deny": ["mcp__local-codemode__run_script"] }`.

### 한계

스크립트 하나는 소스 64 KiB, 호출 128회(동시에 6개), 한 시간, 출력 1 MiB까지다. 같은 호출을 다시 보내는 일은 없다. 중지했거나 프로세스를 잃었으면, 열려 있던 호출의 결과를 확인한 뒤에 다시 실행한다.

## 병렬 실행과 공유 Worker

세션 하나에서 스크립트를 동시에 64개까지 실행한다. Worker 프로세스 하나에 최대 8개, Worker는 최대 8개다. 스크립트마다 JavaScript runtime은 따로 만든다. 빈자리가 없으면 최대 60초 기다린 뒤 `Busy`를 받는다. 이때는 아무것도 시작하지 않았으므로 다시 시도해도 안전하다. 남은 스크립트만 끝내는 중인 Worker도 8개에 포함되므로, 드물게는 긴 실행 때문에 새 실행이 최대 한 시간 동안 `Busy`를 받을 수 있다. Host는 기본적으로 한 턴의 `run_code` 호출을 차례로 실행하므로, 병렬 실행은 백그라운드 호출과 하위 에이전트에서 나온다.

Worker를 함께 쓰는 만큼 감수해야 하는 점이 있다.

- **스크립트 하나가 같은 Worker의 다른 스크립트를 최대 7개까지 함께 끝낼 수 있다.** 비정상 종료가 나거나 Worker 전체의 메모리·CPU 한도를 넘기게 만드는 경우다. 함께 끝난 스크립트가 이미 보낸 호출은 `outcome_unknown`으로 끝난다. 쓰기 작업을 다시 하기 전에는 실제 상태를 먼저 확인한다. 자기 메모리 한도만 넘긴 스크립트는 혼자 끝난다.
- **같은 Worker의 스크립트는 Windows가 서로 격리해 주지 않는다.** JavaScript 엔진을 뚫고 나온 스크립트는 그 Worker가 끝날 때까지(최대 약 2시간) 다른 스크립트의 코드·도구 결과·출력을 읽고, 결과를 위조하고, 그 이름으로 도구를 호출할 수 있으며, Host는 알아채지 못할 수 있다. 섞이면 안 되는 작업은 세션을 나눈다.
- **호출 하나가 다른 호출까지 끝낼 수 있다.** 어떤 호출 때문에 서버 연결이 끊기면(서버 종료, 프로토콜 위반) 그 연결에서 진행 중이던 모든 호출이 `outcome_unknown`으로 끝난다. 다른 스크립트의 호출도 포함된다.
- 결과는 Worker가 끝나기 전에 먼저 돌아올 수 있다(`cleanup: deferred`). 나중에 정리에 문제가 생겨도 이미 받은 결과는 바뀌지 않는다.
- 스크립트 하나의 메모리·시간·출력 한도는 Windows가 아니라 제품이 지킨다(Windows는 Worker 전체만 제한한다).
- 접근 검사와 Worker 시작 검사는 Worker마다 한 번이라 최대 약 2시간 전 결과일 수 있다.

**상태를 공유하는 서버.** 같은 서버로 가는 호출은 병렬로 실행한다. 브라우저 페이지 하나, REPL 하나, 열린 트랜잭션 하나를 공유하는 서버라면 서버 항목에 `"parallel": false`를 둔다. 그러면 모든 스크립트를 통틀어 한 번에 한 호출만 보낸다. 차례를 기다린 시간도 각 스크립트의 실행 시간에 포함된다.

**메모리.** 세션 하나의 Worker는 합쳐서 약 8 GiB(하나당 1 GiB)를 넘지 못한다. 이는 상한이며 평소 사용량이 아니다. Gateway 메모리는 이와 별도이며, 계산상 최악의 경우 약 620 MiB다. Windows 11 PC 한 대에서 다른 작업이 도는 중에 한 번 잰 값: 가벼운 스크립트 64개를 Worker 8개에서 동시에 실행했을 때 Gateway와 그 프로세스 전체의 전용 메모리는 합쳐서 약 90 MiB였고, 시작 시간을 포함해 첫 요청 뒤 약 6초에 64개가 모두 답했다. 데이터를 많이 쥐는 스크립트는 더 쓴다.

### 모델 없이 잰 비용

2026-12-23에 Windows 11 PC 한 대에서 Host와 모델 없이 한 번 쟀다. 고정된 스크립트가 각 릴리스의 Gateway(모드 G, 일회용 설치)를 stdio MCP로 불렀다. 두 릴리스는 한 번의 측정 안에서 무작위 순서로 번갈아 쟀다. 서버는 이 프로젝트의 합성 MCP 서버(로컬, 작은 고정 데이터, 인증 없음)이고, 바로 답하게 한 것과 500 ms 뒤에 답하게 한 것을 썼다. 항목마다 재지 않는 예열을 한 번 한 뒤 30번 쟀고, 표의 값은 중앙값(nearest rank)이다. v0.4.0에는 v0.3.1의 실행 한도와 같은 `timeout_seconds` 20을 줬다. "추가"는 `run_code` 호출에 걸린 시간에서, 같은 반복에서 같은 호출을 서버에 직접 보낸 시간을 뺀 값이다. CPU 시간은 서버와 제품 프로세스에 대한 Windows Job 집계다. 약 15.6 ms 단위(clock tick)로 세므로 작은 값은 대략적이다. 메모리는 `codemode-gateway.exe`, `codemode.exe`, `codemode-worker.exe`의 전용 메모리를 같은 순간끼리 더한 값이다. 200 ms마다 표본을 떴으므로 실제보다 작을 수 있다(1 MB = 10^6바이트). 실패한 실행도, 남은 실행 잠금도 없었다.

| 30회 중앙값 | v0.3.1 | v0.4.0 |
|---|---|---|
| 실행당 추가 시간: 지연 없는 호출 1 / 4 / 16개 | 768 / 782 / 798 ms | 1.8 / 3.1 / 6.6 ms |
| 실행당 추가 시간: 500 ms 호출 16개를 하나씩 | 798 ms | 33 ms |
| 한 스크립트의 500 ms 호출 16개: 하나씩 / 한꺼번에 | 8.99초 / 병렬 호출 없음 | 8.21초 / 1.03초 |
| 새 세션의 첫 실행 (95번째 백분위수) | 800 ms (1027 ms) | 730 ms (995 ms) |
| 실행당 추가 CPU 시간 (평균) | 약 1.3초 | 약 2~21 ms |
| 새 세션 첫 실행의 CPU 시간 (평균) | 약 1.3초 | 약 1.3초 |
| 메모리, 한 순간의 최댓값: 첫 실행 / 이후 실행 | 17.6 / 25.4 MB | 15.3 / 12.7 MB |
| 메모리, 시간 평균: 이후 실행 / 그 뒤 유휴 10초 | 12.6 / 2.7 MB | 12.5 / 12.4 MB |

v0.4.0에서는 세션의 두 번째 실행부터 그 세션의 Worker를 다시 쓴다. JavaScript runtime은 여전히 스크립트마다 새로 만든다. 첫 실행 비용은 Worker가 새로 뜰 때마다 다시 든다. Worker가 새로 뜨는 때는 다음과 같다.
- 새 세션을 시작할 때
- 실행 없이 10분이 지났을 때
- Worker가 시작한 지 60분이 지났을 때
- Worker가 CPU 시간 240초의 절반을 썼을 때
- Worker가 시작 7,260초 뒤 스스로 끝날 때
- 비정상 종료나 스크립트의 메모리 한도 때문에 Worker가 닫힐 때
- 스크립트가 동시에 8개를 넘을 때

Worker가 살아 있는 동안에는 유휴 상태에서도 약 12 MB를 차지한다. v0.3.1은 약 3 MB다. 다음은 이 수치에 들어 있지 않다.
- 측정 구간이 끝난 뒤에 일어나는 v0.4.0 Worker의 종료와 정리 확인(`cleanup: deferred`)
- Host와 모델이 쓰는 시간
- 실제 서버
- Windows 서비스가 Worker를 위해 하는 일

이 조건에서 잰 값일 뿐이며, 어느 쪽이 낫다는 판정이나 약속이 아니다.

## 운영자 요건과 현재 한계

- Gateway는 Host 앱이 설치 디렉터리에서 시작하는 stdio 서버다. 상태 루트의 설정 파일 `settings.json` 하나만 읽으며 다른 파일을 가리키게 할 수 없다. `codemode-gateway setup`은 파일이 없을 때 기본 파일을 쓰고 기존 파일은 바꾸지 않는다. 상태 루트는 실행 중인 실행 파일의 경로와 Windows Known Folder만으로 계산한다: 설치 구조의 `bin\<버전>`에서 실행하는 실행 파일은 `~\.local-codemode`(Known Folder Profile이며 환경 변수가 아니고, 조회에 실패하면 거부한다)이고, 그 밖에는 설치 디렉터리 이름이 `bin`(대소문자 무관)이면 그 부모, 아니면 설치 디렉터리 자신이다. 파일이 없으면 내장 기본값(설정 버전 3: 모드 G, 기록 켜짐이며 `setup`이 쓰는 내용과 같다)을 쓰고, 읽을 수 없거나 너무 크거나 올바르지 않은 파일은 `codemode-gateway: settings invalid: <사유>` 한 줄을 stderr에 쓰고 시작을 거부하며 그 줄에는 파일의 값이 나오지 않는다. 파일과 위쪽 디렉터리의 소유자·권한·링크는 검사하지 않으며(다른 로컬 계정은 위협 모델 밖) 재시도나 대체 경로도 없다. Gateway는 저장소 없이 설치 디렉터리에서 시작한다. 코어와 Worker도 같은 디렉터리에서 실행된다: `codemode-gateway.exe`, `codemode.exe`, `codemode-worker.exe`가 한 디렉터리에 나란히 있으면 코어도 같은 상태 루트에 닿으며, 그 루트에는 코어의 run 디렉터리와 잠금(`runs`), conformance 디렉터리(`bits`, `proofs`), 개발자 등록 파일(`mock-broker.json`)이 놓인다. 그 루트가 Worker가 읽을 수 있는 경로와 같거나 그 안에 있으면(`bin` 디렉터리 밖의 설치) 아무것도 만들기 전에 실행을 거부한다.
- 운영자가 사용자 제어 Host 설정에서 Gateway 실행 파일, 많아야 하나인 `--host claude-code|codex` 값, 두 stdio 끝점을 고정한다. 플러그인 진입점은 `--host`를 넘기지 않으며, `--host` 값은 클라이언트 신원보다 우선한다. `--host` 값과 클라이언트 이름은 호출자를 인증하지 않으며, 같은 사용자로 실행을 제어하는 쪽은 아무 Host 항목이나 고를 수 있고, 환경이나 작업 디렉터리를 통해 등록된 아무 저장소 범위나 고를 수 있다. 프로젝트가 제어하는 실행은 지원하는 배포 형태가 아니다. `--profile`은 더 이상 받지 않으며, 사용법 줄과 함께 종료 코드 2로 끝난다.
- 설정 형식은 버전 3 하나뿐이다: `mode`, Host별 `hosts.<host>.mode`, `record`, 그리고 서버 레지스트리 `servers`(전역)와 `repositories`(저장소 경로를 키로 하고 각각 자기 `servers`를 가짐)이며 모두 선택이다. 버전 1·2와 그 프로필은 D-17 단계 P4에서 제거되어 거부된다. 서버 항목은 `transport`가 `"stdio"`(`command`: 절대 경로 또는 Gateway의 `PATH`에서 찾는 이름, `args`, `env`)이거나 `"http"`(`url`: `https`, 또는 loopback 호스트에 한한 `http`, `headers` 최대 4개)이고, 선택 항목으로 `parallel`(기본 `true`, 위 설명 참고)과 도구 이름 목록 `allow`를 가진다. 동시에 유효한 서버는 최대 64개(전역 범위와 일치하는 저장소 범위를 합쳐서)이고, `allow` 목록은 서버마다 이름을 최대 64개까지 담으며, `keepAlive: true`로 설정할 수 있는 서버는 최대 8개다(그 링크는 유휴, 축출, 정리 때문에 멈추지 않는다). 등록한 stdio 서버는 신뢰하는 사용자 코드이며 sandbox 밖에서 사용자 권한으로 실행된다. Microsoft Learn도 보통 항목 하나다. 예: `{"transport":"http","url":"https://learn.microsoft.com/api/mcp","allow":["microsoft_docs_search","microsoft_docs_fetch"]}`. 설정은 시작할 때 한 번 읽으며, 바꾸려면 새 프로세스가 필요하다.
- 등록이 곧 권한이다. `allow`를 생략하면 `run_code` 스크립트(와 H 모드)가 그 서버가 나열하는 모든 도구를 호출할 수 있으며, 파일을 쓰거나 명령을 실행하는 도구도 포함된다. 그런 서버에는 명시적인 `allow` 목록을 준다. `"allow": []`는 등록만 하고 시작하지 않는 서버다. 인자는 결정에 쓰이지 않는다. 권한을 정하는 것은 등록과 `allow`뿐인데, 스크립트는 그 권한을 많이 쓸 수 있다(스크립트마다 호출 128회, 동시에 스크립트 64개). 그만큼 호출되어도 괜찮은 도구만 `allow`에 적는다.
- `env`나 헤더 값은 문자열 또는 `{"env":"NAME"}`이며, 시작할 때 Gateway 자신의 환경에서 읽는다. 해석되지 않는 참조는 그 서버만 쓸 수 없게 만들고, 값은 어디에도 출력하지 않는다. Codex에서는 Gateway가 Codex가 넘기는 변수만 보고 플러그인 서버는 사용자 변수를 하나도 받지 못하므로, 거기서는 설정 파일에 값을 직접 적는다(직접 쓴 Codex 항목은 `NAME`을 `env_vars`에 적을 수 있다).
- 저장소 범위: 저장소 키는 모든 Host에 같다. 유효한 `CLAUDE_PROJECT_DIR`, 없으면 Gateway의 유효한 작업 디렉터리, 둘 다 아니면 키가 없다. Codex는 저장소 변수를 주지 않고 항목에 `cwd`가 없으면 세션 디렉터리를 작업 디렉터리로 주므로, `cwd`를 설정하면 키가 바뀐다. 키와 같거나 키를 포함하는 등록 저장소 경로 중 가장 긴 것이 전역 서버에 자기 서버를 더한다. 키가 없으면 전역 서버만 쓴다. 레지스트리는 Host에 의존하지 않는다. 저장소 파일은 서버를 등록하지 못한다.
- Gateway는 `run_code` 스크립트 64개, 직접 요청(H 모드 호출과 첫 도구 목록) 4개, 이후 도구 목록 1개를 동시에 처리하고, 대기열 하나에 32개까지 세운다. 직접 요청과 도구 목록은 5초 안에 시작하지 못하면 `Busy`를 받는다. 직접 요청의 기한은 40초이고 다운스트림 메시지는 32개까지다. 스크립트는 자기 `timeout_seconds`를 따르며 메시지는 160개까지다. 더 긴 호출은 명시적인 오류로 끝난다. 요청 줄은 첫 바이트가 도착한 뒤 2초 안에 모두 도착해야 한다.
- 동시에 살아 있는 서버 링크는 stdio와 HTTP를 합쳐 최대 8개다. 링크는 호출, 정의 조회 또는 백그라운드 카탈로그 수집이 필요로 할 때 시작한다. 수집만을 위해 시작한 링크는 수집 직후 멈추고, 30분 동안 쓰이지 않은 링크도 멈춘다. 8자리가 모두 찼을 때는 유휴 링크 중 가장 오래전에 쓰인 것(다른 진행 중인 요청이 쓰지 않은 링크 가운데, 같은 요청이 쓴 링크 또는 60초 이상 쓰이지 않은 링크)을 멈추며, 호출이 진행 중인 링크나 `keepAlive` 링크는 멈추지 않는다. 멈출 링크가 없으면 호출은 최대 10초 기다린 뒤 `Busy`(`not_dispatched`)를 돌려받고, `run_code`에서 중계된 호출은 `ServerUnavailable`을 받는다. 호출 뒤에 서버의 연결이 교체되면 다음 도구 결과에 `_meta` 키 `io.github.wotjr1649.local-codemode/restarted: true`가 한 번 붙으므로, 모델은 서버의 상태가 사라졌을 수 있음을 알 수 있다.
- `run_code` 안의 `tools.search`와 첫 번째 이후의 Host 도구 목록은 서버가 나열한 도구 메타데이터의 메모리 내 카탈로그를 읽으며 아무것도 보내지 않는다. 카탈로그는 프로세스마다 유지하고 디스크에 쓰지 않으며, 최대 16 MiB와 도구 8,192개를 담고, 10분 뒤 새로 고치며, 서버가 목록 변경을 알리면 즉시 버린다. 카탈로그는 백그라운드에서 서버를 하나씩 채운다. 준비된 항목이 없는 서버가 있으면 검색 결과에 그 서버를 이름으로 담은 `incomplete` 객체가 붙는다(`{"<id>": "pending"}` 또는 `{"<id>": "unavailable: <Code>"}`). H 모드에서는 첫 도구 목록이 최대 30초 동안 카탈로그를 스스로 채우고, 이후 도구 집합이 바뀌면 2025-11-25 Host에는 `notifications/tools/list_changed`를 보낸다. 2026-07-28 Host는 다음 목록에서 변경을 보는데, 그 개정이 목록 변경을 Gateway가 제공하지 않는 구독에 묶기 때문이다. 카탈로그 항목은 아무것도 허용하지 않으며, 모든 호출은 등록만으로 결정된다.
- HTTP 서버가 구형 세션이 필요하다는 신호를 보내면(2025-03-26, 2025-06-18, 2025-11-25) Gateway가 세션으로 접속한다. 중단된 스트림마다 같은 메시지 한도 안에서 GET으로 한 번 이어받을 수 있다. 서버가 종료되면 이후 요청에서 다시 시작하며, 링크가 마지막으로 정상 정지된 뒤 시작 실패나 요청하지 않은 종료가 3번 쌓이면 그 서버는 프로세스가 끝날 때까지 닫힌다.
- 미입증 N-10 항목과 Native 장기 사용 보류는 그대로 유지된다. 거부할 때는 PC 고유 경로나 설정 내용 없이 고정된 한 줄만 출력한다.

## 네트워크 격리 검사

Windows는 AppContainer의 루프백·LAN 트래픽을 오류 없이 버리므로, 차단된 로컬 연결은 시간 초과로 끝난다. v0.3.1부터 검사는 아래 조건에서 이 시간 초과를 인정하며, v0.3.1 릴리스 시험에서 `network-loopback`은 VPN 어댑터가 켜진 상태로 `matched`였다.

IPv4 루프백, IPv6 루프백, 이 PC의 자체 IPv4 주소, `1.1.1.1:443`을 각각 판정한다. 자체 주소 검사는 이 PC에만 해당하며 별도 LAN 장비와의 통신까지 보증하지 않는다. 외부 연결 시험에서는 애플리케이션 데이터를 보내지 않는다.

검사는 이 PC 자체의 네트워크 구성을 관측한다. mDNS 수신기는 동작 중인 모든 인터페이스에 IPv4와 IPv6로 가입하므로 VPN이나 가상 어댑터가 대조를 가리지 않으며, 가입하지 못한 인터페이스가 있으면 검사는 `blocked`로 남는다. 넓은 Windows Filtering Platform 허용 필터를 추가하는 소프트웨어(일부 VPN·보안 제품)는 AppContainer 네트워크 차단을 약하게 만들 수 있으며, 릴리스 검사는 검사를 실행한 구성에서만 차단을 입증한다.

연결에 성공하면 이후 쓰기가 실패해도 시험은 실패한다. 시험 수신기가 대조 연결 외에 추가 연결을 수락하면 연결 주체가 불분명해도 실패로 본다. 대조군과 격리 조건이 유효하고 연결 단계의 권한 거부(10013) 기록이 일치하면 차단 근거로 인정한다. 오류 번호만으로는 차단한 필터를 특정할 수 없다.

IPv4 루프백, IPv6 루프백, 자체 주소에서 OS 오류 코드 없는 연결 시간 초과는, 실행이 검증된 정리까지 완료되고, 같은 경로의 Host 대조가 성공하고, 시험 수신기가 끝까지 살아 있으며 결함 보고가 없고 대조 이후 추가 수락이 없을 때 차단으로 인정한다. 보고서는 이 경로를 `accepted_timeouts`에 적는다. Worker 이미지에만 적용되는 필터가 있어도 똑같이 보이지만, 두 경우 모두 Worker는 연결할 수 없다. 그 밖의 시간 초과는 자동 결과에서 `blocked`로 남는다. `1.1.1.1:443`에 한해서는 새 릴리스 시험의 [릴리스 원장](docs/specs/conformance.md#10-release-run-on-the-release-bytes)이 시간 초과를 연결 거부로 인정할 수 있다. 단 시도가 완료되고, Host 대조가 성공하고, 격리·감독·정리와 독립 관측이 깨끗해야 한다. 별도 필터가 패킷을 버렸다는 증거가 있으면, 인정된 로컬 시간 초과를 포함해 원장에서 인정하지 않는다. 게시하려면 네 TCP 경로와 BITS를 포함한 나머지 필수 항목을 모두 입증해야 한다. Windows 서비스가 Worker를 대신해 보낸 PAC·WebDAV 요청이 관측됐으며 두 경로는 잔여 위험으로 남아 있다. 표준 네트워크 시험은 더 이상 WinHTTP PAC 경로를 관측하지 않으며(`WinHTTP PAC NOT_RUN`으로 보고하고 이는 거부의 증거가 아니다), 별도로 승인된 보충 관측만 이를 기록할 수 있고 릴리스 증거로 인정되지 않는다. BITS 거부와 정리는 계속 필수다.

## 실행 잠금과 소유자 복구

중계 코어는 Worker마다 잠금 `<상태 루트>\runs\cleanup-uncertain.relay-<id>`와 프로세스 기록 `processes.<id>`를 남긴다. 끝난 코어의 launcher나 Worker가 아직 돌고 있을 수 있으면 새 실행을 시작하지 않는다. 그 프로세스들이 모두 끝났으면 다음 시작 때 잠금이 저절로 지워지므로, 실행 중에 세션을 닫아도 보통은 따로 할 일이 없다. v0.4.0 Host 스모크에서 app-server로 실행한 Codex는 정상 종료 때도 Gateway 프로세스를 즉시 끝냈다. 그래서 Worker가 살아 있는 채 끝난 Codex 세션은 그 Worker의 실행 디렉터리, 잠금, 프로세스 기록을 남겼고, 다음 시작 때 지워졌다(Codex TUI와 daemon의 종료는 시험하지 않았다).

기록된 프로세스가 아직 실행 중이거나 확인할 수 없을 때, 또는 파일이 손상됐을 때는 잠금이 남아 `CleanupFailed`로 계속 거부한다. 주 잠금 `cleanup-uncertain`(`codemode run-code`와 conformance가 쓴다)과 close 잠금 `cleanup-uncertain.close-<id>`도 지우기 전까지 막는다. 이런 잠금은 소유자만 다음 순서로 지운다.

1. 이 도구를 쓰는 Host 세션을 모두 끝내고 `codemode` 명령을 실행하지 않는다. `Get-Process codemode, codemode-gateway, codemode-worker -ErrorAction SilentlyContinue`가 아무것도 출력하지 않아야 한다. 계속 남아 있으면 Windows를 다시 시작한다. (Codex는 세션이 끝난 뒤에도 잠시 Gateway를 계속 실행할 수 있다.)
2. pwsh에서 아래 명령을 실행한다. 아무것도 출력되지 않아야 한다(`S-1-15-2-1`과 `S-1-15-2-2`는 일반 그룹이라 걸리지 않는다).

   ```powershell
   $bin = "$env:LOCALAPPDATA\local-codemode\bin"; $d = "$bin\$((Get-Content -Raw "$bin\current").Trim())"; (Get-Acl $d).Sddl, (Get-Acl "$d\codemode-worker.exe").Sddl | Select-String 'S-1-15-2(-\d+){7}'
   ```

   오류를 포함해 무엇이든 출력되면 잠금을 그대로 두고, 어느 검사가 실패했는지만 이슈로 알린다. 출력에는 계정 SID가 들어 있으므로 붙여 넣지 않는다.
3. 같은 창에서 `& "$d\codemode.exe" doctor --json`을 실행하고 `~\.local-codemode\runs`에서 `cleanupLatch`에 나온 파일만 지운다. `cleanup-uncertain.relay-<id>`이면 그 뒤에 `processes.<id>`도 지운다. 다음 `run_code`는 새 Worker를 시작한다.

잠금이 오래됐다거나, 요청이 실패했다거나, Worker가 없다는 것은 지울 이유가 되지 않는다. 자세한 내용은 [native-gate §6](docs/specs/native-gate.md#6-creation-and-supervision), [native-gate §9](docs/specs/native-gate.md#9-implementation-and-preservation), [gateway §11.10](docs/specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock)을 본다.

## 방향

목표·비목표·단계·보류 조건·개발 운영은 [product](docs/specs/product.md)가 소유한다. 현재 단계는 사용자가 등록한 서버를 쓰는 MCP Gateway다(M4, D-17 단계 P4). M2는 두 change로 나눠 냈다(첫 번째(마감)는 Gateway와 합성 서버, 두 번째(마감)는 `run_code` 중계). M3(서버 등록·인가, 여전히 합성)는 change 하나와 시험 전용 보정 여섯 건으로 냈다(마감). M4 첫 change(고정된 읽기 전용 Microsoft Learn 연결, 메모리 안의 가짜 서버로만 증명)는 change 하나로 냈다(마감). D-17 단계 P4가 합성·Learn 전용 다운스트림 범위를 사용자가 등록한 서버로 바꿨다. D-17 단계 P5(p5-distribution, 마감)가 위에서 설명한 설치·갱신 경로와 Host 플러그인을 더한다.

## 문제 해결

- Claude Code의 G 모드: Claude Code가 Gateway에 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`을 넘기면 Gateway는 stderr에 경고 한 줄을 쓰고 진행한다(그 밖에도 진행하며, `0`일 때만 일치로 보고한다). 설정 `env` 값이 셸 값을 대체하고, 프로젝트 `.claude/settings.local.json` 값은 이 변수에 대해 Gateway에 전달되지 않는다. `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`을 담은 파일로 `--settings <file>`을 주어 세션을 시작한다. 자세한 내용은 [gateway §1](docs/specs/gateway.md#1-execution-modes)을 본다.
- Codex의 code mode(local-codemode v0.6.4까지, codex-cli 0.180.0에서 확인): Codex는 기본으로 자신의 code mode를 켠다. 그러면 모델은 `run_code`를 직접 부르지 않고 Codex의 `exec` 안에서 부른다. 이렇게도 동작하고 `run_code`에 넘긴 코드는 여전히 이 도구의 Worker에서만 돌지만, 그 바깥 코드는 이 도구의 격리 밖에 있는 Codex의 프로세스에서 돈다. 공개한 측정 결과는 이 형태를 다루지 않는다. `doctor --host codex`는 Codex 설정을 읽지 않으므로 `nested_code_mode`를 `UNVERIFIED`로 보고한다. v0.7.0부터는 플러그인이 `run_code`를 `exec` 안에 두지 않고, 모델이 직접 부른다.

  `run_code`를 직접 부르게 하려면 Codex에 로그인한 상태에서:

  1. PowerShell 7에서 아래 줄을 실행한다. 오류가 나오면 멈춘다.

     ```powershell
     $file = Join-Path ($env:CODEX_HOME ?? "$HOME\.codex") 'catalog-direct.json'
     [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
     $list = [Text.Json.Nodes.JsonNode]::Parse((codex debug models) -join "`n")
     foreach ($model in $list['models']) { $model['tool_mode'] = 'direct' }
     [IO.File]::WriteAllText($file, $list.ToJsonString())
     "model_catalog_json = '$file'"
     ```

  2. 마지막에 출력된 줄을 Codex `config.toml`의 맨 위에 넣고 Codex를 다시 시작한다. 이미 `model_catalog_json` 줄이 있으면 그 줄을 이 줄로 바꾼다.

  이 파일은 고정된 사본이라 새 모델이 자동으로 나타나지 않는다. 새로 받으려면 `config.toml`에서 그 줄을 지우고 1번부터 다시 한다. `tool_mode`는 Codex 문서에 없는 설정이므로 이후 버전에서 달라질 수 있다.

## 개발 문서

| 문서 | 역할 |
|---|---|
| [product](docs/specs/product.md) | 목표·비목표·단계·MCP 버전 원칙·보류 조건·가치 측정·개발 운영 |
| [workspace](docs/specs/workspace.md) | Rust 패키지·빌드·Git·Host 지침 연결 |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v3·실행 상태·P0 상한·오류 계약 |
| [native-gate](docs/specs/native-gate.md) | Windows Native 관문: 지원 조건·실행 시점 capability 인정·Host 강등·Worker 격리·상태 루트와 잠금·남은 위험 |
| [conformance](docs/specs/conformance.md) | Native conformance case·명령(C-nn)·판정·N-08 관측기·회귀 규칙·합성 N-10 증거 행·Learn 행렬(§9) |
| [run-code](docs/specs/run-code.md) | `run-code`·`relay` 실행 경로·Worker JS 표면·Mock Broker 인가·Host 중계·고정 fixture와 중계 fixture 기대·알려진 한계 |
| [gateway](docs/specs/gateway.md) | Gateway·Broker 설계 입력(실행 권한 없음, §10과 §11은 두 M2 change의 구속 계약이며 §11은 `run_code` 중계, §12는 P4가 고친 M3 인가 계약(등록이 곧 권한), §13은 등록한 HTTP 서버의 피어로 처음엔 Microsoft Learn용으로 만든 것): 실행 모드 G/H/X·인가·예산·단계별 MCP 기능·관문 N-10–N-12·Host 지원표 |
| [decisions](docs/specs/decisions.md) | 사용자 설계 결정 D-1–D-45 |

현재 change는 요청이나 브랜치가 가리키는 `docs/changes/<id>/` 폴더다. 끝난 change는 `docs/changes/archive/<id>/`로 옮겨 intent·spec·plan만 이력으로 남고, 종료 요약은 Git 이력에 있다.

공통 작업 지침은 [AGENTS.md](AGENTS.md)를 따른다. VM 없이 현재 PC의 검토된 고정 합성 검사부터 시작하며 필수 Native 관문이 미증명이면 후속 단계로 전이하지 않는다. 문서 정리가 제품 코드·실행·OS 변경·실제 MCP·배포·커밋/푸시를 자동 허용하지 않는다.

## 커밋 전 검사

저장소는 공개다. clone마다 한 번 `.git/hooks/pre-commit`을 다음 내용으로 만들어 커밋 전에 개인 정보 검사를 돌린다.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```
