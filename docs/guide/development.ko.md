# 개발 현황과 문서

[README](../../README.ko.md) | [English](development.md) | [한국어](development.ko.md)

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고, 모델이 쓴 제한된 JS 코드로 조합해 필요한 결과만 돌려주도록 한다. 생성 코드는 격리된 Worker 프로세스 안에서 매번 새로 만드는 JavaScript runtime에서만 돈다. Windows에서는 Worker를 MXC Native PSEC로 격리하며, 필요한 capability나 필수 관측을 검증할 수 없으면 실행을 거부한다.

## 현재 상태

- 마감한 change: native-gate(Windows Native 관문), run-code-slice(P0 `run-code`), run-code-fixes(결함 수정과 관문 행 재수집), maint-2026-12(의존성 갱신·재관문 자동화), m2-synthetic-gateway(M2 첫 change: 별도 Cargo workspace의 stdio MCP Gateway `codemode-gateway.exe`, 고정 합성 MCP 서버, G 모드 탐색 도구, H 모드 Broker 직접 도구), m2-run-code(M2 두 번째 change: G 모드의 `run_code`는 검토된 고정 fixture만 `codemode.exe relay`를 거쳐 관문 검증된 새 Worker에서 실행하고, Worker는 Gateway의 Broker 판정을 거쳐 허용된 합성 도구에만 닿는다. 내부 IPC 버전 2, 코드 안 탐색(`tools.search`, `tools.describe`), `get_tool_definition` 결과의 TS 선언, 명시적 콘텐츠 블록(`tools.result`)), m2-followups(M2 후속: 실행 ID 확인, 중계 결과 검증, Worker 이전 run 잠금 해제, 자식 프로세스 핸들 목록 명시, 재관문과 fixture 명령 감독), m2-resource-checks(자원 사용과 증거 품질), m3-authorization(M3 서버 등록·인가 change: 명시적 설정 버전 2(정확한 합성 권한), 두 버전 모두에 대한 설정 출처 증명(이후 설치 시작 재설계에서 제거됨), 고정 `run_code` 진입점의 별도 로컬 권한, N-10의 합성 증거 행. 실제 대상에 대해 아무것도 허용하지 않는다)와 그 시험 전용 증거 보정 여섯 건(m3-pressure-observation, m3-pipe-closure, m3-b4-order, m3-closed-order, m3-p6-teardown, m3-peer-death), gateway-run-loop(Gateway 실행 루프 유지보수: 준비 기한 live-lock 수정, stop과 panic 집계, B-4 보류 시험의 ignore 표시), m4-learn-readonly(첫 M4 change: 고정된 읽기 전용 Microsoft Learn 연결, in-memory fake로만 입증), m4-learn-hardening(Learn 응답 파싱 강화, TLS 설정 시험 보강, held-flush 시험 수정), m4-learn-first-contact(Learn 실제 연결 driver와 tools/list vector 보정. 승인된 1회 실행은 요청 전에 시작 단계에서 거부됨), m4-learn-live-root(live driver의 root를 비공개 fixture 폴더로 옮기고 무네트워크 시작 점검 추가. 승인된 메타데이터 전용 접촉 1회 통과), p1-installed-start(D-17 P1: 설치 폴더에서 Gateway 시작, 설정 버전 3, 계정 증명 제거), p2-core-install(D-17 P2: 코어와 샌드박스를 설치 구조로 전환, gate 표 제거, 실행마다 deny 목록 계산, 생존 기준 실행 잠금, MXC 문서 근거의 conformance 판정), p3-generated-code(D-17 P3: `run_code`가 모델 생성 코드를 Worker에서 실행, fixture 목록과 `run-fixed` grant 제거, 실패 원인을 모델에 표시), p4-server-registry(D-17 P4: 사용자 설정에 전역 또는 저장소 경로별로 stdio·http 서버 등록, 등록이 곧 권한, 실패한 서버는 제외, 설정 버전 1·2와 `--profile`, 컴파일된 Learn 목록 제거), p4b-session-http(D-17 P4b: Streamable HTTP 세션이 필요한 HTTP 서버 지원과 진행 중 스트림 이어받기, 요청 기한 40초, `run_code` 실행 20초), p5-distribution(D-17 P5: `codemode-gateway setup`·`doctor`·`version`, `scripts/install.ps1`, Host 플러그인과 마켓플레이스 파일, 첫 클라이언트 신원에서 정하는 Host, OS 사전 점검과 실행 시점 probe의 결정, 정적 CRT, 그리고 빌드·릴리스 증명을 갖춘 변경 불가 GitHub 릴리스 v0.1.1과 그 바이트에 대한 릴리스 conformance, Claude Code와 Codex의 Host 스모크), server-scale(등록 서버 수 상한 제거: 실행 중 연결은 최대 8개이고 유휴 연결은 정리하며, 검색과 H 목록은 메모리 안의 도구 목록을 읽는다), h-first-list(세션의 첫 H 도구 목록이 서버마다 별도 예산으로 모든 서버를 수집한다), conformance-mdns-interfaces(릴리스 검사의 mDNS 수신기가 IPv4와 IPv6로 모든 인터페이스에 가입하고, 가입하지 못한 인터페이스는 BLOCKED), release-0.2.0(변경 불가 GitHub 릴리스 v0.2.0과 그 바이트에 대한 릴리스 conformance, Claude Code와 Codex의 축소한 Host 스모크), install-layout(`codemode install`·`update`·`uninstall`, 버전별 폴더와 현재 버전 포인터, `~\.local-codemode`의 상태 폴더, 그리고 변경 불가 GitHub 릴리스 v0.3.0과 그 바이트에 대한 릴리스 conformance, Claude Code의 Host 스모크, Codex의 연결과 도구 목록 확인), release-pipeline(릴리스는 후보 실행 한 번이며, 시험한 파일을 소유자 승인 뒤 그대로 게시한다), reliability-0.3.1(응답 없는 서버 주소는 빨리 건너뜀, 실행 전 검사 단축, 원격 로그인 그룹 허용, 오류 코드 없는 로컬 TCP 시간 초과를 harness가 판정, 플러그인 entry가 첫 설치를 기다림, 그리고 변경 불가 GitHub 릴리스 v0.3.1과 그 바이트에 대한 릴리스 conformance, Claude Code의 Host 스모크, Codex의 연결과 도구 목록 확인), long-parallel-runs(`await`와 `tools.wait`, 최대 3600초 실행, 공유 Worker에서 동시에 64개까지의 스크립트, 병렬 호출, 끝난 실행의 프로세스가 사라지면 다음 시작이 지우는 실행 잠금, 격리 수정 세 건, 그리고 변경 불가 GitHub 릴리스 v0.4.0과 그 바이트에 대한 릴리스 conformance, Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), server-instructions와 codex-nesting-notice(모드 G의 Gateway가 등록한 서버의 이름을 담고 서버가 보낸 글은 담지 않는 MCP 서버 instructions를 보냄, Codex가 `run_code`를 `exec` 안에서 부르는 것을 README와 `doctor`가 알림, 그리고 변경 불가 GitHub 릴리스 v0.4.1과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계는 v0.4.0의 증거를 다시 씀), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), removable-drives와 fewer-requests(이동식 드라이브를 고정 드라이브와 똑같이 취급, 모드 G의 instructions와 도구 설명이 `run_code`만으로 충분하다고 알림, 도구 검색이 서버 ID도 보고 여러 단어 질의는 단어마다 따로 찾음, Claude Code의 플러그인 entry가 System32의 `cmd.exe`를 지정, 그리고 변경 불가 GitHub 릴리스 v0.5.0과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계도 이 바이트로 실행), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), short-tool-text와 lighter-start(G 모드의 목록에는 `run_code` 하나만 있고 두 Host의 첫 요청에 실림, 문제 없는 실행은 모델에게 값만 보여 주고 자세한 내용은 필요한 결과에만 담음, 긴 숫자를 정확히 읽음, core가 Worker를 시작하기 전에 System32 아래를 덜 검사함, 그리고 변경 불가 GitHub 릴리스 v0.6.0과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계도 이 바이트로 실행), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크), fewer-retries(`run_code` 설명이 최상위 `return`이 없다는 것과 `tools.search`의 응답 형태를 알림, 빈 질의는 모든 도구를 나열하고, 거절한 검색은 부르는 법을, 아무것도 찾지 못한 검색은 해 볼 것을 알림, USB stick 시험은 drive 입력이 바뀔 때만 실행, 그리고 변경 불가 GitHub 릴리스 v0.6.1과 그 바이트에 대한 릴리스 conformance(소유자가 실행하는 단계는 v0.6.0의 증거를 다시 씀), Claude Code의 Host 스모크와 모델 turn 없이 app-server로 실행한 Codex의 Host 스모크).
- 있는 것: Rust 1.100.1의 4-crate 코어(protocol·sandbox·worker·cli), rquickjs 기반 Worker JS 런타임, `codemode run-code`용 Mock Broker 인가, 실행 시점 capability 인정, doctor·conformance, Gateway workspace.
- 없는 것: 이 저장소 자체의 마켓플레이스 파일 말고 다른 마켓플레이스의 등록, 그리고 사용자가 등록한 헤더·환경 값을 넘어서는 인증, 그리고 실제 세션 서버에 대한 증명(D-17 단계 P4b의 세션 Streamable HTTP는 메모리 안의 가짜 서버로만 증명했다). 단계 P4부터 Gateway는 사용자가 설정 파일에 등록한 MCP 서버(stdio와 HTTP)를 G·H 두 모드에서 쓴다. 자동 시험은 합성 서버와 메모리 안의 HTTP 가짜 서버만 쓰며, 소유자가 승인한 Microsoft Learn 실제 접촉 한 번(`server/discover` 1회와 같은 요청의 `tools/list`)은 P4 이전에 통과했다. 릴리스 conformance는 개발 PC 한 대에서 실행했고 WinHTTP PAC 경로는 실행하지 않았다([네트워크 격리 검사](operations.ko.md#네트워크-격리-검사) 참조).
- 실행마다 관측할 수 없는 capability는 PC별로 저장한 기록이 아니라 릴리스 바이트에 대한 전체 conformance 실행에서 인정하고, 실행별 관측이 하나라도 실패하면 실행을 거부한다(fail-closed). 검사와 한계는 각 change의 로컬 증거 기록(git 제외 `artifacts/<id>/verification.md`)을 따른다.

## 방향

목표·비목표·단계·보류 조건·개발 운영은 [product](../specs/product.md)가 소유한다. 현재 단계는 사용자가 등록한 서버를 쓰는 MCP Gateway다(M4, D-17 단계 P4). M2는 두 change로 나눠 냈다(첫 번째(마감)는 Gateway와 합성 서버, 두 번째(마감)는 `run_code` 중계). M3(서버 등록·인가, 여전히 합성)는 change 하나와 시험 전용 보정 여섯 건으로 냈다(마감). M4 첫 change(고정된 읽기 전용 Microsoft Learn 연결, 메모리 안의 가짜 서버로만 증명)는 change 하나로 냈다(마감). D-17 단계 P4가 합성·Learn 전용 다운스트림 범위를 사용자가 등록한 서버로 바꿨다. D-17 단계 P5(p5-distribution, 마감)가 위에서 설명한 설치·갱신 경로와 Host 플러그인을 더한다.

## 개발 문서

| 문서 | 역할 |
|---|---|
| [product](../specs/product.md) | 목표·비목표·단계·MCP 버전 원칙·보류 조건·가치 측정·개발 운영 |
| [workspace](../specs/workspace.md) | Rust 패키지·빌드·Git·Host 지침 연결 |
| [ipc-protocol](../specs/ipc-protocol.md) | IPC v3·실행 상태·P0 상한·오류 계약 |
| [native-gate](../specs/native-gate.md) | Windows Native 관문: 지원 조건·실행 시점 capability 인정·Host 강등·Worker 격리·상태 루트와 잠금·남은 위험 |
| [conformance](../specs/conformance.md) | Native conformance case·명령(C-nn)·판정·N-08 관측기·회귀 규칙·합성 N-10 증거 행·Learn 행렬(§9) |
| [run-code](../specs/run-code.md) | `run-code`·`relay` 실행 경로·Worker JS 표면·Mock Broker 인가·Host 중계·고정 fixture와 중계 fixture 기대·알려진 한계 |
| [gateway](../specs/gateway.md) | Gateway·Broker 설계 입력(실행 권한 없음, §10과 §11은 두 M2 change의 구속 계약이며 §11은 `run_code` 중계, §12는 P4가 고친 M3 인가 계약(등록이 곧 권한), §13은 등록한 HTTP 서버의 피어로 처음엔 Microsoft Learn용으로 만든 것): 실행 모드 G/H/X·인가·예산·단계별 MCP 기능·관문 N-10–N-12·Host 지원표 |
| [decisions](../specs/decisions.md) | 사용자 설계 결정 D-1–D-34 |

현재 change는 요청이나 브랜치가 가리키는 `docs/changes/<id>/` 폴더다. 끝난 change는 `docs/changes/archive/<id>/`로 옮겨 intent·spec·plan만 이력으로 남고, 종료 요약은 Git 이력에 있다.

공통 작업 지침은 [AGENTS.md](../../AGENTS.md)를 따른다. VM 없이 현재 PC의 검토된 고정 합성 검사부터 시작하며 필수 Native 관문이 미증명이면 후속 단계로 전이하지 않는다. 문서 정리가 제품 코드·실행·OS 변경·실제 MCP·배포·커밋/푸시를 자동 허용하지 않는다.

## 커밋 전 검사

저장소는 공개다. clone마다 한 번 `.git/hooks/pre-commit`을 다음 내용으로 만들어 커밋 전에 개인 정보 검사를 돌린다.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```
