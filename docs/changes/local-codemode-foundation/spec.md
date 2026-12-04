# local-codemode 상세 설계

- 문서판: spec-10. 기준일: 2026-12-05. 2026-12-05 사용자 승인(UI 선택 16차), 독립 감사 2회 반영. 직전판은 spec-9(2026-12-04 사용자 승인(UI 선택), 독립 감사 3회 반영)다.
- spec-9 대비 변경: 사용자 결정 15차의 실행 모드 G/H([D-5](#d-5))를 §1·§6.2·§8·§9·§11·§12에 반영했다. M0/M1과 Native 절(§3–§5, §14)은 바꾸지 않았다. Code Mode 비교 분석에서 나온 M2 설계 입력은 plan에 목록으로만 두고, spec 계약 변경은 M2 시작 때 감사와 함께 한다(사용자 결정 14차).
- 상위 요구사항: [intent](intent.md). Rust/루트 계약: [workspace](../../specs/local-codemode/workspace.md).
- 구현 순서와 현재 범위는 [plan](plan.md), [status](status.md)를 따른다.

## 1. 구조와 신뢰 경계

제품은 Rust Host 실행 파일과 별도 Rust Worker 실행 파일을 포함한다. 고정 Worker가 제한 JavaScript를 실행하는 기능은 Windows Native 관문 이후 추가한다. CLI/Gateway는 재사용 가능한 로컬 MCP 서버이며, 개별 프로젝트나 기존 다운스트림 MCP 서버를 수정하도록 요구하지 않는다. 초기 Host 연결은 stdio이고 상주 서비스·웹 관리 서버는 만들지 않는다.

```mermaid
flowchart TD
  H[Claude Code / Codex] --> G[CLI / Gateway]
  U[신뢰된 사용자 / Host 설정] --> G
  G --> B[Broker: 서버 등록·인증·인가·예산]
  B --> M[허용된 기존 MCP 서버]
  G --> S[Sandbox / Supervisor]
  S -->|외부 Job 생성 · 감독| L[Windows launcher]
  L -->|SDK 생성 · stdio 바이트 중계 · 검증 뒤 payload| W[새 Native Worker / 후속 JS]
  W -->|도구 요청 데이터| B
```

Windows launcher는 Host가 만든 외부 Job 안에서 SDK로 Worker를 만들고 전용 pipe의 바이트만 중계하는 검토된 자체 코드다. 격리 경계가 아니며 Worker와 같은 Job 한도를 받는다. 마지막 화살표는 동일 전용 IPC를 거치는 논리 경로다. Worker에는 서버 연결·토큰·Host 파일·네트워크 핸들을 주지 않는다. Gateway는 생성 코드를 자기 프로세스에서 실행하지 않는다. 세션의 코드 실행 소유자는 하나이며 실행 모드는 [D-5](#d-5)를 따른다. H 모드에서는 Worker를 만들지 않고 downstream 결과가 Host 코드로 흘러가므로, 이 문서의 Worker 격리는 H에 해당하지 않는다. 모델 입력·프로젝트 파일·다운스트림 결과·도구 설명·Worker 전체를 비신뢰 데이터로 다룬다. JS Runtime이 장악된 경우에도 Native 경계가 유지되어야 한다.

Host/정책/Broker/SDK와 검토한 OS 기능은 신뢰 기반이다. 이미 장악된 관리자·커널·Host·외부 MCP 서버를 이 제품이 복구하거나 격리한다고 주장하지 않는다. 그렇다고 외부 서버의 이름이나 readOnlyHint를 인가 증거로 믿지 않는다. 조회 도구의 결과·서비스 자체 부작용 위험은 별도 승인 대상이다.

## 2. Rust 패키지와 인터페이스

| 패키지 | 책임 | 허용 의존 관계와 금지 경계 |
|---|---|---|
| `codemode-protocol` | IPC 데이터 형식·제한·순서 검증·공통 결과/오류 | OS·SDK·MCP·인증·프로세스 실행 없음 |
| `codemode-sandbox` | 정책→Native 강제, capability, 생성·감독·정리 | protocol 사용; MXC와 정책 집행/감독용 Windows API는 이 계층의 플랫폼 모듈에 한정 |
| `codemode-worker` | 별도 실행 파일, 고정 Native 동작; 후속 제한 JS | protocol, 고정 Native 검사와 자기 이미지 로딩 완화 적용에 필요한 최소 OS 바인딩 및 후속 선택 Runtime; sandbox/MXC/MCP/자격 증명 의존 금지 |
| `codemode-cli` | CLI/Gateway·Broker·신뢰 설정·증거 요약, Windows 내부 launcher 모드 | protocol+sandbox 사용; launcher 모드는 Host가 내부적으로만 시작하며 공개 명령/run_code에 노출하지 않음; MCP는 후속 단계에서 이 패키지에 추가 |

패키지 분리는 검토 경계이며 OS 격리 증거는 아니다. Windows target별 Release Worker의 실제 dependency/feature 그래프와 배포물로 금지 의존성의 부재를 확인한다. 워크스페이스 통합 빌드의 feature 결합 결과도 별도로 확인한다. 경계를 위해 추가 crate·플러그인·범용 실행 프레임워크를 미리 만들지 않는다.

고정 Native 검사는 실제 OS 호출을 시도해 차단을 관찰해야 하므로 그 최소 바인딩은 허용한다. 이 코드는 검토된 자체 fixture이며 생성 JS에 OS/FFI API를 노출하지 않는다. native_fixture 선택은 신뢰된 conformance harness의 내부 경로에만 두고 공개 Gateway run_code에는 노출하지 않는다. 코드/feature/산출물이 바뀌면 과거 M0 artifact의 증거를 새 배포물 PASS로 자동 승계하지 않는다.

외부 호출 가능한 라이브러리 수명주기는 `probe(required) → prepare(policy) → spawn(prepared) → verify_ready() → run(validated_payload) → terminate_and_collect()`다. 정확한 Rust 서명은 plan에서 고정한다. 준비/검증 상태 객체는 비공개 생성자로 만들고 직렬화 입력이나 Worker 자체 Ready 메시지로 승격할 수 없게 한다. 공개 API에서 raw spawn·정책 미검증 실행·상한 해제를 제공하지 않는다. 내부의 검토된 고정 부트스트랩만 payload 없이 검증 전에 실행할 수 있다.

## 3. 지원과 실패 시 거부

Windows는 MXC Native PSEC 하나만 선택한다. 기술적 하한은 24H2 `26100.9278`, 25H2 `26200.9278`이며 릴리스 식별과 빌드 전체를 함께 검사한다. 다른 Windows 릴리스와 ARM64를 숫자 대소 비교만으로 자동 허용하지 않는다. 첫 실측은 업데이트 후 현재 x64 PC의 정확한 조합이다. 공식 지원표에는 보안 업데이트 지원 중인 에디션·릴리스·빌드·CPU·Host 버전/모드 및 산출물 해시를 명시한다. 현재 지원 PASS 행은 없다. [S-01](#s-01), [S-08](#s-08).

Host가 이미 Job/샌드박스/기업 정책 안에 있으면 그 제한 안에서 필수 정책과 감독을 추가할 수 있는지 검사한다. 상위 경계 이탈·권한 상승·제품이 관리자 권한을 요구하거나 얻는 방식·상위 Job/EDR 무력화로 성공시키지 않는다. 중첩 불가·필수 capability 부재·선택 계층 판정 불가·확인 실패는 payload 이전 거부다. 기능 캐시는 진단용이며 실행별 실제 적용 확인을 대체하지 않는다. 예외는 [D-4]의 관문 인정표 행뿐이며, 이 행도 실행마다 같은 구성이 쓰였는지 대조한 뒤에만 쓴다.

<a id="d-1"></a>**[D-1, 2026-12-04 사용자 결정: 구분 없이 허용] Host 토큰.** Host가 이미 관리자(상승) 토큰으로 실행 중이라는 사실만으로 거부하지 않는다. 제품은 권한을 요구하거나 올리지 않는다. Ready는 Host 토큰 종류와 무관하게 Worker 토큰과 프로세스를 실행마다 관측해 확정한다: AppContainer, capability SID 0개, deny-only가 아닌 모든 그룹이 고정 허용 목록 안(비활성 그룹은 Worker가 나중에 켤 수 있으므로 포함, Administrators·Backup Operators 같은 고권한 그룹 없음), 권한이 고정 허용 목록 안, 토큰 사용자가 Host 사용자와 같음, 무결성 Low 이하(`TokenIntegrityLevel`), 로그온 SID는 허용, 이미지 경로가 고정 Worker 이미지. 확인 불가나 불일치는 payload 이전 거부다. 이 관측은 AppContainer 속성만 증명하며 PSEC 적용 자체는 Host가 직접 관측할 수 없다. PSEC 적용은 검토된 launcher 경로와 N-02/N-03 시험으로만 뒷받침한다. doctor와 증거에는 관측한 Host 토큰 종류를 환경 속성으로 기록하되 토큰 종류별 지원표를 따로 두지 않는다. 표준 사용자 clean 검증(N-01, N-12)은 유지한다. 관리자 Host에서는 격리 밖 Gateway·Broker·launcher가 관리자 권한으로 동작하는 위험이 남으며 제품이 이를 줄이지 않는다. 상승 토큰에서 파생된 AppContainer 토큰의 그룹·권한은 UNKNOWN이다. 고권한 그룹이 활성으로 남으면 이 조건으로 거부되며, 그때 launcher를 Administrators deny-only·권한 제거 토큰으로 만드는 방안은 B-04 실측 뒤 별도로 결정한다.

<a id="d-4"></a>**[D-4, 2026-12-04 사용자 결정: 조합 관문 + 실행 시 대조] 기능 인정.** Host가 실행마다 OS에서 직접 관측할 수 없는 성질은 같은 조합으로 관문을 통과한 기록, 곧 관문 인정표의 행으로만 인정한다. PSEC 적용, 파일·네트워크 차단, Worker의 핸들과 통신 경로, 서비스 경유 자식 생성, 생성 틈의 회수가 여기에 속한다. 그 밖의 성질은 실행마다 Host가 확인한다.

- **기능 분류:**
  - 실행별 관측: ChildProcessDeny·ProcessMemoryLimit·KillOnHostExit 가운데 두 Job의 구성·한도·계수 조회로 확인되는 부분과, SafeImageLoading(`GetProcessMitigationPolicy`).
  - 조합 관문: NativePsec·FileDefaultDeny·NetworkDeny·DedicatedIpcOnly·NoHandleInheritance 전체, ChildProcessDeny의 서비스 경유 생성(N-04), KillOnHostExit의 생성 틈 회수(N-05).
  - P0는 9개 기능 모두에 행을 요구한다.
- **행:**
  - 키는 Release 산출물(CLI·Worker) SHA-256과 OS edition·릴리스·전체 빌드(UBR 포함)·CPU 아키텍처다. 정책 값·MXC SDK revision·`.cargo/config.toml` 텔레메트리 입력은 바이너리에 컴파일되므로 해시에 들어 있다. UBR이 키에 있으므로 월간 업데이트마다 관문을 다시 통과해야 한다.
  - 행은 키마다 하나이며, 같은 키로 N-01–N-09가 모두 PASS일 때만 쓴다. 세부 항목이 하나라도 BLOCKED·FAIL이면 행이 없다. B-04 초기 BLOCKED 항목(UNC·LAN 등)이 남는 동안에는 행을 쓸 수 없으므로, PoC 동안 P0 Ready는 불가능하다. 이는 의도한 fail-closed다.
  - 행에 적는 것: 키, 관문별 ledger 항목과 증거 해시(conformance 보고서가 실행 시 계산한 키·해시를 근거로 한다), 시험 때의 문자 드라이브 종류 집합, 시험 때 Worker 토큰의 그룹·권한 집합(SID와 deny-only 등 속성을 함께, 로그온 SID 제외), 다시 연 경로 하위 트리 DACL 검사 결과의 해시, 사용자 승인 일시. 시험 때의 Host 토큰 종류(집합)와 상위 Job 유무는 기록만 하고 키에 넣지 않는다(2026-12-04 사용자 결정, [D-1] 유지).
  - 행은 증거를 독립 검토하고 사용자가 UI로 승인한 뒤 작업자가 쓴다. 제품은 행을 만들거나 고치지 않는다.
- **인정표 위치:** PoC는 저장소의 git 제외 `.local/config/gate-table.json`이다. 저장소 루트는 실행 중인 `codemode.exe`의 canonical 경로에서 정한다(`<root>\target\x86_64-pc-windows-msvc\release\`, 루트에 `Cargo.toml`과 `.local`이 있어야 한다). cwd·환경 변수·프로젝트 내용으로 위치를 정하지 않으며, 경로에 link·reparse가 있으면 거부한다. 표 SHA-256은 doctor가 출력하고 status에 기록한다. 배포판의 서명된 인정표는 M5에서 정한다.
- **실행 시 대조:**
  1. probe 단계:
     - 현재 키가 행과 정확히 같고, 현재 문자 드라이브 종류 집합이 행의 집합 안에 있어야 한다.
     - Host는 launcher를 만들기 전에 CLI·Worker 이미지를 `FILE_SHARE_WRITE`·`FILE_SHARE_DELETE` 없이 열어 회수 때까지 쥐고, 그 핸들로 계산한 해시가 키와 같아야 한다.
     - MXC probe가 PSEC와 deny 경로 지원을 보고해야 한다.
     - 하나라도 어긋나면 생성 전에 `MissingCapability`로 거부한다.
  2. Ready 단계:
     - Worker 프로세스의 이미지 경로를 다시 열어, 파일 ID(볼륨 일련번호와 파일 인덱스)가 해시한 핸들과 같아야 한다.
     - 같은 실행의 [D-1] 토큰 관측과 실행별 관측 기능이 모두 성립하고, Worker 토큰의 그룹·권한 집합(속성 포함, 로그온 SID 제외)이 행에 기록된 집합과 같아야 한다.
     - 어긋나면 payload 전에 `VerificationFailed`로 거부한다.
  3. 회수 단계: 문자 드라이브 집합을 다시 읽어 probe 때와 다르면 그 실행을 위반으로 보고한다. 열거 뒤에 연결된 드라이브는 deny 목록에 없기 때문이다.
- **한계:**
  - 이 인정은 관문이 시험한 범위만 보증하며, 같은 키에서는 OS 동작이 같다는 가정에 기댄다. 다음은 키 밖이다:
    - 방화벽·WFP·네트워크 격리 예외 같은 설정
    - WDAC 같은 기업 정책
    - 설치 디렉터리
    - Host 실행 맥락: Worker 토큰의 그룹·권한 집합이 관문 때와 같으면 파일·네트워크 차단도 같다고 가정한다
  - 실행 중 새로 연결된 드라이브(USB·`net use`·`subst`)는 열거 뒤에 생겨 deny 목록에 없다. ACL 없는 볼륨에서는 파일 차단이 깨지므로 한계가 아니라 N-02의 필수 세부 항목이다. 이 항목이 해결되기 전에는 행이 없다. 회수 단계 재확인은 실행 중 붙었다가 회수 전에 빠진 드라이브를 놓친다.
  - 같은 사용자 권한의 다른 프로세스는 이미 Host와 같은 권한을 가지므로, 그 프로세스가 인정표나 Release를 바꾸는 위협은 이 결정의 범위 밖이다. 프로젝트 내용·도구 출력·Worker는 이 예외에 들지 않으며, 인정표 위치를 정하거나 행을 늘릴 수 없다. 실행 중 이미지 교체는 공유 거부로 막고, 미리 바뀐 이미지는 해시 불일치로 거부된다.
  - R-05의 "실제 런타임이 선택한 계층 확인"은 실행별 관측과 행 대조를 합쳐 충족한다. AGENTS.md의 "확인할 수 없으면 거부"는 행이 없거나 실행 시 대조가 실패한 경우를 뜻한다.
- **시험 정책:**
  - 관문 시험 때는 아직 행이 없으므로 P0로는 Ready에 이를 수 없다. 그래서 `conformance` 하위 명령만 `Conformance` 시험 정책을 쓴다. 시험 정책 값은 공개 정책 타입으로 만들 수 없고 conformance 전용 진입점 안에서만 만들어지므로, Gateway나 다른 공개 경로에서는 선택할 수 없다.
  - P0와 같은 것: 자원 상한·deadline·PSEC 요청·Job 한도, 그리고 Ready 구조 조건([D-1] 토큰, Job 구성, 이미지 해시·파일 ID, 실행별 관측 기능). 같은 Release에서 두 정책의 PSEC 요청과 Job 한도가 같은지는 단위 검사로 확인한다.
  - 조합 관문 기능은 필수가 아니라 "시험 대상"으로 보고한다. N-01의 기동 확인도 이 정책으로 한다.
  - 실행 진입점은 Worker에 컴파일된 fixture ID만 받으며, JavaScript payload나 Broker 호출을 담는 타입이 없다. Start에는 `profile_id:"conformance"`를 보내고, Worker는 이 값이면 fixture만 받는다. Worker 쪽 검사는 Host 결함에 대비한 이중 방어이며 독립 검증이 아니다.
  - 시험 정책은 §2의 "정책 미검증 실행"이 아니다. Ready 구조 조건을 모두 확인한 뒤 고정 fixture만 실행한다. 시험 정책의 Ready는 생성 코드 실행을 허가하지 않는다.

Linux의 후보는 seccomp+Landlock+no_new_privs, macOS는 Seatbelt+감독이다. Windows 이후 각 OS의 자원·부모 사망·서비스 우회 관문을 통과해야 지원된다. 현재 커널 ABI·배포판·macOS 버전·CPU 하한은 미확정이며 Windows SDK나 Job의 의미를 그대로 이식하지 않는다. 외부 bwrap/VM 설치를 제품 실행 조건으로 추가하지 않는다.

## 4. Native 격리 정책

| 영역 | 필수 동작 | 확인과 거부 조건 |
|---|---|---|
| 파일 | 사용자/프로젝트/자격 증명·다른 볼륨·UNC·장치/별칭·링크 경유 데이터 접근과 변경 금지 | 이미지+필수 OS Runtime RX만 식별된 예외. 공유 ACL/암묵 권한까지 합성 canary 대조; 일반 디렉터리 몇 개 deny만으로 완료 불가. [D-2] Windows는 AppContainer 암묵 읽기(ALL APPLICATION PACKAGES 허용)를 ACL 조사에 기대지 않고 막는다. 실행마다 launcher가 문자 드라이브 루트를 종류와 관계없이 모두 열거해 PSEC `deniedPaths`로 거부하고(고정 볼륨만 거부하면 이동식·RAM·매핑된 네트워크 드라이브가 남는다, B-03 리뷰), 열거나 요청 구성에 실패하면 거부한다. 문자 없는 볼륨·폴더 마운트·UNC 직접 경로는 B-04 실측 전 UNKNOWN이다. 그 위에 Worker 이미지 디렉터리와 로딩에 실제로 필요한 하위 경로(System32 등, 실측으로 확정)만 더 구체적인 readonly로 다시 연다. 부모 deny가 하위 디렉터리의 자체 허용까지 막는지는 여러 깊이의 canary로 확인한다. 다시 연 모든 경로(이미지 디렉터리·Worker 이미지 파일·System32 등)의 DACL이 ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES에 쓰기·생성·삭제·DACL/소유자 변경 권한을 주거나(상속 전용 ACE 포함, null DACL·알 수 없는 ACE 형식도 거부. 실행마다 두 정책 공통으로 검사한다), `FS_DENY` 지원이 없거나, 목록 밖 암묵 접근이 남으면 `PolicyNotEnforceable`. 정적 검토상 PSEC 경로는 Host ACL을 바꾸지 않지만(SDK의 ACL 변경 함수는 다른 백엔드에서만 호출) OS 내부 동작은 전후 snapshot으로 확인한다. 다시 연 경로 아래 하위 트리는 관문 때 DACL을 읽기 전용으로 재귀 검사해(AAP·ARAP 쓰기 계열 ACE 없음) 결과 해시를 행에 기록한다. 이 해시는 증거 기록용이다. 실행 중 쓰기 차단은 N-02에서 확인한 readonly 재개방의 강제에 기대며, 실행마다는 다시 연 경로의 최상위 DACL만 검사한다. 여러 깊이 canary와 readonly 재개방 강제 확인(ACL이 AAP 쓰기를 허용하는 합성 디렉터리)은 이미지 디렉터리 밖의 제품 소유 시험 경로(`.local/runs/RUN_ID/`)에 두고, 그 case에서만 그 경로를 readonly로 다시 연다. 그 case의 PSEC 요청은 이 경로 하나만 다르고 보고서에 그 차이를 남긴다. case 뒤 삭제를 확인하며, 하위 트리 검사는 이 경로가 없는 상태에서 한다. System32처럼 제품이 소유하지 않은 경로에는 쓰기를 시도하지 않는다. 파일 기본 거부는 실행마다 관측할 수 없으므로 [D-4] 관문 인정표(N-02)로 인정한다 |
| 프로세스 | Worker 하나, 직접·Shell·서비스 경유 자식 생성 금지 | 생성 자체 제한과 실제 시도 모두 검사; 자식이 잠시 실행한 뒤 죽은 경우 실패. Windows는 Worker를 활성 프로세스 1의 Worker 전용 Job에 넣어 launcher 생존과 무관하게 직접 생성을 막고, 서비스 경유는 별도 시험한다 |
| 네트워크 | 송수신·DNS·TCP/UDP·IPv4/6·외부/loopback/LAN 직접 통신 금지 | 작동하는 수신자/관측으로 증명; 상속 socket 및 서비스/외부 IPC 우회 포함. 실행마다 관측할 수 없으므로 [D-4] 관문 인정표(N-03)로 인정하며 토큰의 capability 0개만으로 인정하지 않는다 |
| IPC/객체 | Host와 해당 실행의 전용 pipe만 허용. Windows는 SDK가 만든 Worker stdin/stdout/stderr 익명 pipe 3개와 Host↔launcher 익명 pipe 3개의 1:1 연결이다 | 다른 실행·Named Pipe·서비스·프로세스 메모리/제어·GUI/입력/클립보드·자격 증명 통신 차단. [D-4] 관문 인정표(N-03 `ipc-handles`, N-05)로 인정 |
| 환경/상속 | 명시한 최소 비밀 없는 환경과 전용 pipe만 전달 | Job·토큰·파일·socket·인증 핸들 미상속. Windows 필수 환경은 실제 필요를 검토하고 값 대신 종류/출처 기록. 미상속은 [D-4] 관문 인정표(N-03 `ipc-handles`, N-05)로 인정 |
| 런타임 | 고정 이미지·OS DLL만 안전한 경로에서 로딩 | 사용자 CWD/PATH/변경 가능한 DLL 탐색으로 실행 확대 금지; 배포 이미지 해시 확인. [D-3] Windows는 쓰기 불가를 확인한 고정 이미지 디렉터리와 절대 경로로 생성한다. Worker는 프레임을 읽기 전에 이미지 로딩 완화(System32 우선, 원격·낮은 무결성 이미지 금지)를 스스로 적용하고 Host가 `GetProcessMitigationPolicy`로 확인한다. DLL 검색 경로 제한(`SetDefaultDllDirectories`)도 Worker가 적용하지만 Host가 조회할 수 없어 정적 검토로만 확인한다. 정적 import와 시작 초기화 로딩은 완화 적용 전에 일어나므로 OS DLL로 한정됨을 산출물에서 확인한다. AppContainer에서의 자체 적용과 Host 조회 권한은 B-04 실측 전 UNKNOWN이다 |
| Host 상태 | 기존 ACL/방화벽/레지스트리/보안 정책 불변 | 실행별 제품 소유 자원만 생성/회수; 전후 snapshot의 범위와 차이를 기록 |

MXC의 Native PSEC 지원과 파일 default-deny 충족은 다르다. SDK 문서에 있는 암묵 접근·정책 우선순위·필수 환경을 고정 버전에서 검토한다. 정책 컴파일러는 허용 RX 집합, 보호 대상 모델, 실제 지원되는 deny의 범위·우선순위를 산출하며 목록 밖 접근이 남으면 `PolicyNotEnforceable`이다. 전체 사용자 데이터 경계를 구현할 수 없다는 증거가 나오면 R-05/R-07을 재검토하며 deny 대상을 줄여 PASS로 바꾸지 않는다. [S-02](#s-02).

## 5. 생성·준비·실행·종료 계약

| 상태 | 허용되는 효과 | 다음 상태/실패 |
|---|---|---|
| Validated | Host 요청·예산 검증, run ID 발급 | Probed / 거부 |
| Probed | OS/계층/기능 확인 | Prepared / 거부 |
| Prepared | 정책·pipe·전용 자원 준비, 제한 구성 | Bootstrapping / 정리 |
| Bootstrapping | 고정 Worker만 생성, Native 제한·감독 적용 | Ready / 종료·정리 |
| Ready | Host가 실제 계층·제한을 확인하고, 실행마다 관측할 수 없는 상속·전용 채널 등은 [D-4] 행 대조로 확인 | Running / 종료·정리 |
| Running | 이 시점부터 생성 코드/입력 전달, Broker 요청 가능 | Stopping |
| Stopping | 신규 호출 금지, 실행 종료·진행 중 호출 상태 수집 | Reaped / CleanupFailed |
| Reaped | 프로세스 소멸·핸들/전용 자원 회수 확인 | 최종 결과 1회 |

Worker가 보낸 Hello/Ready는 버전·생존 확인만 한다. Host는 자기 OS 관찰로 Ready 조건을 확정하며, 실행마다 관측할 수 없는 성질은 [D-4]의 행과 실행 시 대조로 대신한다. Ready 이전에는 코드·실제 도구 입력·인증 정보를 전송하지 않는다. 성공 결과도 Reaped 확인 전에는 최종 성공으로 보고하지 않는다.

생성 도중 Host 사망을 포함해 모든 시점에 Worker 잔존이 없어야 한다. `CREATE_SUSPENDED → Job 연결 → resume` 사이에 부모가 죽는 틈을 단순 RAII/kill-on-close만으로 해결했다고 취급하지 않는다. 고정 SDK(v1.1.0)는 Worker를 정지 상태로 만든 뒤 자체 Job(kill-on-close)에 연결하고 재개하며, 그 사이 부모가 죽으면 정지 프로세스가 남는다. 메모리·자식 제한과 생성 시점 개입 수단도 없다(B-00 정적 검토). 따라서 Windows는 다음 구조를 쓴다.

- Host가 실행마다 외부 Job을 만든다: kill-on-close, breakaway 금지, 프로세스별 commit 128 MiB, 활성 프로세스 2(launcher+Worker, 값은 B-04 실측 전 가정). 이 Job의 핸들은 Host만 가진다.
- Host는 같은 attribute list의 `PROC_THREAD_ATTRIBUTE_JOB_LIST`와 `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`로 launcher를 이 Job 안에서 `DETACHED_PROCESS`로 생성하고, 전용 pipe 3개만 상속한다.
- launcher는 SDK v1 spawn으로 Windows subsystem Worker를 만든다. Worker가 launcher의 Job을 상속해 생성 시점부터 외부 Job 안에 있다는 것은 설계 가정이다(PSEC 생성은 OS 내부 경로를 거친다). 가정이 맞으면 SDK 내부 틈에 Host나 launcher가 죽어도 외부 Job 종료로 회수된다.
- launcher는 Worker가 회수될 때까지 종료하지 않고 중계 버퍼는 고정 크기다. Host는 Worker 회수 전 launcher 종료를 위반으로 보고 즉시 외부 Job을 종료한다. 두 종료 시각이 같거나 순서를 정할 수 없어도 위반으로 본다.
- Host는 Worker stdout·stderr를 각각 누적 상한 1 MiB인 스레드로 계속 읽는다. 상한을 넘은 것을 감지하면 위반으로 외부 Job을 종료한다. Hello는 준비 deadline 안에서, 결과는 실행 deadline 안에서만 기다린다.
- Host는 Hello를 받은 뒤·Ready 전에 Worker를 활성 프로세스 1의 빈 Worker 전용 Job에 연결한다(SDK Job 아래 중첩). 연결은 Worker의 [D-1] 신원과 [D-3] 이미지 로딩 완화를 확인한 뒤에만 한다. 완화가 적용됐다는 것은 Worker 코드가 실행됐다는 뜻이므로, SDK가 자체 Job 연결과 재개를 마친 뒤다. PID가 보이자마자 연결하면 SDK Job보다 먼저 연결돼 중첩 순서가 뒤바뀔 수 있다(B-03 리뷰). 연결 뒤에는 launcher가 먼저 죽어도 자식 생성 한도가 유지된다. SDK spawn은 Worker를 재개한 뒤 반환하므로 연결 전 구간이 항상 있다. 이 구간에는 launcher가 살아 있는 한 외부 Job 한도 2가 막고, 연결 전에 launcher가 종료되면 Ready 불가로 거부한다. 연결 뒤 외부 Job의 누적 프로세스 수(TotalProcesses)가 2인지 확인해 그 구간의 추가 생성을 탐지하며, 탐지되면 FAIL이다. Worker는 payload 전까지 자식을 만들지 않는 고정 코드만 실행하므로 이 구간은 생성 코드에 노출되지 않지만, 잔여 위험으로 B-04에서 확인한다.
- Ready 조건: 외부 Job 프로세스 목록이 정확히 {launcher, Worker}, Worker가 Worker 전용 Job 안에 있음, [D-1]의 토큰 관측, [D-3]의 완화 정책, 두 Job의 한도 조회, [D-4]의 행 대조(시험 정책은 제외). launcher는 1:1 중계를 지키려고 Worker PID를 보고하지 않는다. Host는 외부 Job에서 launcher가 아닌 유일한 PID를 열고, 그 핸들로 Job 소속·이미지 경로·이미지 파일 ID를 다시 확인한다(PID 재사용 방지). launcher 보고만 믿지 않는다.
- timeout·취소·위반은 외부 Job 종료로 처리하고 Job이 비었는지 확인한다.

이 구조가 SDK 내부 helper·중첩 Job·프로세스 계수(콘솔 호스트·Worker 전용 Job 연결 권한 포함)와 실제로 함께 동작하는지는 B-04에서 실측한다. 동작하지 않으면 SDK 수정이나 다른 구조를 별도 설계로 다루며, 검증 전 SDK fork나 우회 실행을 기본 채택하지 않는다. [S-03](#s-03), [S-09](#s-09), [Q-02](#q-02).

취소·timeout·crash·Host 종료·프로토콜 위반은 같은 유한 종료 절차를 사용한다. 종료 명령 성공만 보지 않고 정확한 프로세스 식별자/생성 시각·자원 상태로 소멸을 확인한다. 후속 실행은 새 Worker·새 pipe·새 상태를 쓴다. 이전 실행 복원·자동 재시도·fallback 재실행은 없다. 회수 불확실은 `CleanupFailed`와 잔존 종류를 남기고 새 실행을 거부한다. 사용자의 다른 프로세스를 이름이나 PID만 보고 종료하지 않는다.

## 6. IPC v1과 예산

IPC는 실행마다 새로 만든 상속 전용 pipe다. Windows에서는 Host↔launcher 익명 pipe 3개와 SDK가 Worker stdin/stdout/stderr로 만든 익명 pipe 3개를 launcher가 1:1로 바이트 그대로 중계한다(프레임은 stdin/stdout, 진단은 stderr). launcher는 프레임을 해석·변형·확장하지 않으며 모든 검증과 누계는 Host가 한다. Worker stderr는 진단 채널로 따로 누계한다. 임의 endpoint·파일·socket을 Worker 입력으로 받지 않는다. Host는 물리적 pipe/소유 프로세스와 run ID를 결합하며 ID 문자열만 맞는 메시지를 인증하지 않는다. stdout을 사용하는 경우 이 채널은 프레임 전용이며 진단은 별도 제한 채널로 보낸다. 비상 출력도 전체 예산에 포함한다.

프레임은 4바이트 big-endian 길이와 해당 길이의 UTF-8 JSON으로 한다. 최대 길이를 검증한 뒤에만 버퍼를 확보한다. 객체의 중복 key·알 수 없는 필드/메시지·비정상 UTF-8·불완전/과대 프레임·깊이 초과·버전 불일치·역순·중복 request ID·다른 run ID는 거부하고 종료한다. 길이 제한 외 JSON 깊이는 32, 누적 수신 바이트도 제한한다. 메시지당 처리 후 상태 전이를 확인한다.

공통 envelope는 `version=1`, `run_id`, `seq`, `kind`, `body`다. 각 송신 방향 seq는 0부터 단조 증가한다. 메시지는 Worker `Hello`, Host `Start`, Worker `ToolCall`/`Result`, Host `ToolResult`/`Cancel`, 양방향 `Error`다. Hello는 한 번, Start는 Ready 이후 한 번, terminal Result/Error는 한 번이다. Native M0에서는 ToolCall이 금지다. 호출 ID는 실행 내 유일하며 한도·큐를 소모한다. 종료 이후 응답·EOF·잘린 프레임은 성공으로 해석하지 않는다. Host crash에 대한 정리는 IPC EOF만 의존하지 않는다.

다음 값은 **초기 제품 프로필 P0 제안**이며([D-4] 시험 정책도 같은 값을 쓴다) 성능 보장이나 SDK가 제공하는 기능이라는 주장이 아니다. plan에서 소스/API에 근거한 강제 수단과 고정 Worker 시험 설계를 확정하고 M0에서 실제 강제를 검증한다. 강제 불가면 관문을 통과하지 못한다. 값 변경은 프로필 개정·관련 증거 재검토 대상이다. 모델/Worker가 값을 늘리거나 0/무제한으로 바꿀 수 없다.

| 항목 | P0 상한 | 집행/판정 |
|---|---:|---|
| 생성 코드 | 64 KiB | Host가 Start 이전 검증 |
| 한 프레임 | 1 MiB | 양측 decoder의 할당 전 검사 |
| 실행 입력 누계 | 1 MiB | 코드+초기 데이터; 브리지 유입은 별도 누계 |
| 결과/진단 및 브리지 응답 누계 | 각각 1 MiB / 실행 | Host가 원본 수신량부터 계산, 초과 즉시 실패; 자르며 성공시키지 않음 |
| 실행 wall time | 5초 | Start 시각부터 Host monotonic 감독; MCP 대기 포함 |
| 준비 / 종료 확인 | 각각 10초 / 5초 | 별도 monotonic deadline; 초과 시 실패/잔존 확인 |
| Worker 프로세스 메모리 | 128 MiB | Windows의 강제 가능한 process commit 지표(외부 Job의 프로세스별 commit 한도); Working Set 측정과 구분 |
| 후속 JS heap | 64 MiB | Runtime 한도, OS 메모리 한도와 함께 적용 |
| Worker 프로세스 수 | 1 | Worker 전용 Job 활성 프로세스 1로 OS가 생성 제한(외부 Job 2는 보조); 간접 생성 별도 차단 |
| 도구 요청 / 큐 / 동시 Worker | 32 / 32 / 1 | Host admission; M0 도구 수는 0; 초과는 즉시 거부 |

유휴 IPC의 느린 전송도 준비/실행 deadline을 넘길 수 없다. 무한한 프레임/작은 로그/알림도 누계와 시간을 소모한다. Host/다운스트림 브리지 메모리는 유한 큐·프레임·결과 상한으로 제한하며 Worker의 128 MiB에 포함됐다고 주장하지 않는다. 여러 Host 프로세스의 전역 동시성·외부 서버 메모리까지 한 프로세스 상한이 보장하지 않는다. 4/8/16 동시성은 별도 명시된 시험 프로필에서 검증하고 제품 프로필을 묵시적으로 확장하지 않는다. B-02 측정에서 1 MiB 프레임 decode의 Host 힙 증폭은 보존 용량 기준 최대 약 x16.5였다(할당기 오버헤드·decode 사본 제외). P0는 노드 수 상한을 두지 않고 이 증폭을 Host 브리지 메모리 계획에 포함하며, 측정 회귀 검사로 x24 미만을 유지한다.

### 6.1 메시지 본문과 상관관계

`run_id`는 Host가 생성한 128비트 난수의 소문자 hex 32자, `seq`와 `call_id`는 JSON 정수 `0..2^32-1`이다. call_id는 Worker가 0부터 증가시키며 되돌리거나 재사용하지 않는다. server_id/tool_id는 신뢰 설정에 귀속된 UTF-8 문자열 각 1–128바이트이며 제어 문자를 허용하지 않는다. JSON 값은 위 깊이/바이트 예산을 따른다. 아래 필드는 모두 필수이고 추가 필드는 거부한다. enum 분기에서 명시된 필드만 허용한다.

| kind / 방향 | body 계약 |
|---|---|
| Hello / W→H | `{protocol_version:1, worker_build_id:string}`. build ID는 최대 64 ASCII자 진단값이며 실제 binary 해시 확인을 대신하지 않음 |
| Start / H→W | `{profile_id:"P0"|"conformance", payload:Payload}`. `conformance`는 [D-4] 시험 정책이며 native_fixture만 허용한다. Payload는 `{kind:"native_fixture", fixture_id:string, input:Json}` 또는 후속 `{kind:"javascript", code:string, input:Json}`. fixture_id는 검토된 고정 자체 Worker manifest의 최대 64 ASCII자 ID만; 임의 실행 이미지/경로/명령 없음. M0는 javascript 거부 |
| ToolCall / W→H | `{call_id:u32, server_id:string, tool_id:string, arguments:JsonObject}` |
| ToolResult / H→W | `{call_id:u32, outcome:CallOutcome}`. CallOutcome은 `{status:"response_received", result:McpToolResult}` 또는 `{status:"not_dispatched"\|"outcome_unknown", error:ErrorBody}` |
| Result / W→H | `{output:{value:Json, content:ContentBlock[]}}`. 순수 연산은 content 빈 배열. JS 최종 반환은 이 output 구조로 검증하며 임의 객체를 자동 MCP 블록으로 승격하지 않음 |
| Cancel / H→W | `{reason:"user"\|"deadline"\|"shutdown"\|"violation"}`. 해당 run 전체 대상, 개별 도구 취소 통지는 Host가 별도 관리 |
| Error / 양방향 | ErrorBody는 `{code:ErrorCode, stage:string, message:string}`. stage는 위 상태 이름, message는 가린 UTF-8 최대 1 KiB. code는 §7의 닫힌 오류 목록이며 Worker는 자신의 입력/Runtime/자원 실패만 보고할 수 있음 |

`McpToolResult`는 협상 버전의 `content`와 선택 필드 `structuredContent`/`isError`/`_meta`를 손실 없이 보존한 객체다. ContentBlock은 해당 버전의 text/image/audio/resource_link/embedded resource 등을 구분하는 닫힌 union이다. JSON-RPC 오류는 tool isError로 바꾸지 않고 `{status:"response_received", rpc_error:{code:integer,message:string,data?:Json}}`라는 CallOutcome 분기로 운반한다. message/data는 가린 값이며 원격 오류 분류로도 보존한다. 미지원 버전/종류는 §9에 따라 명시 오류다. resource 도구 결과 보존은 resources/read 지원 선언이나 URI 자동 fetch를 뜻하지 않는다.

활성 호출 map은 Host가 실제 pipe/run과 call_id를 결합해 소유한다. 여러 호출의 ToolResult는 역순 도착해도 call_id에 귀속한다. 미발행 ID·중복 응답은 프로토콜 위반이며 한 번 완료된 호출을 재완료하지 않는다. Worker의 Result/Error가 활성 호출 중 도착하면 성공을 거부하고 Stopping으로 전환해 각 외부 호출의 확정/불명 상태를 수집한다. 취소 이후 늦은 결과는 Host의 증거 상태만 갱신하고 Worker에 전달하거나 실행을 성공으로 바꾸지 않는다. Error/Cancel 자체에 응답을 요구하는 루프는 없다.

최종 `ExecutionResult`는 **Host만** 생성하며 `{run_id, status, output?, error?, cleanup, calls}`를 담는다. status/cleanup은 §7 enum이고, calls는 call_id별 §7 상태·원격 오류 분류·가린 실패 정보를 포함한다. output은 정상 Result가 있어도 completed+cleanup verified일 때만 성공 출력으로 전달한다. 실패 시 존재했던 출력은 성공 결과로 공개하지 않고 가린 로컬 진단으로만 남긴다. Worker는 cleanup·외부 dispatch 상태를 확정할 수 없다. optional 필드가 없는 경우와 JSON null은 구분하고 plan의 codec 검사에 이 계약을 그대로 반영한다.

### 6.2 Worker 밖 Gateway/Broker 예산

Host 프로세스 전체에서 Gateway의 활성 요청은 1개, 대기 큐는 32개다. Worker뿐 아니라 search_tools/get_tool_definition/run_code와 H 모드의 Broker-direct 도구 호출([D-5](#d-5)) 모두 이 admission에 포함한다. 대기 요청도 접수 시점부터 5초 내 처리를 시작하지 못하면 거부한다. 입력 1 MiB·출력 1 MiB·브리지 수신 누계 1 MiB·downstream 요청 32회인 요청 소유 budget을 만들고 Worker/브리지의 바이트·호출 수는 이 budget에서 계속 누적한다. 중간 단계 전이로 카운터를 초기화하지 않는다.

search_tools/get_tool_definition과 H의 Broker-direct 도구 호출은 처리 시작부터 5초 deadline이다. Broker-direct 호출 하나가 요청 하나이며 아래 요청 소유 budget을 같이 쓴다. Host 코드가 병렬로 부른 호출도 활성 1·대기 32 admission을 따르므로 직렬화되거나 대기 deadline으로 거부된다. run_code는 입력 검증·probe·prepare·Ready까지를 준비 10초 deadline에 포함하고, 실제 실행 5초 deadline은 Start 전송 시 활성화한다. 이 실행 시간에는 모든 MCP/브리지 대기가 포함된다. 회수는 별도 5초 deadline이다. 따라서 대기 큐를 제외한 run_code의 최대 단계 시간은 준비 10초+실행 5초+회수 5초이며, 준비에 6초 걸려도 성공한 Ready 뒤 실행 5초를 쓸 수 있다. 어느 단계가 일찍 끝나도 다른 단계의 상한을 늘리지 않는다. Host 입력 수신 전후의 느린 프레임도 admission/준비 deadline과 크기 한도로 제한한다.

search_tools의 tools/list 각 페이지, 정의 조회의 downstream 요청, 후속 인가된 resource/prompt 호출은 모두 downstream 전송 1회씩 차감한다. 초기 Gateway는 요청 간 검색/정의 캐시를 유지하지 않는다. 처리 중 메타데이터는 해당 요청의 수신/출력 예산 안에서만 보유하고 요청 종료 시 버린다. 실제 전송이 없는 로컬 연산은 원격 호출 수를 차감하지 않아도 요청/큐/deadline/입출력 예산을 소비한다. 거부 요청도 admission/입력 검사 비용과 한도를 적용하며 원격 호출 수는 전송 시작 때 차감한다. 초과 시 잘라서 성공하지 않고 명시 오류로 끝낸다. decoder/HTTP body도 누계 검사 전에 전체를 무제한 할당하지 않는다.

비동기 변경/진행 알림은 해당 활성 요청에 귀속할 수 있으면 그 수신 예산을 쓴다. 요청 밖 알림·control 메시지는 MCP 연결별 5초 고정 구간에 32개·1 MiB 상한, 큐 32개를 적용하고 초과/파싱 위반 시 그 연결을 닫아 재승인 전에는 자동 재시작하지 않는다. tools 변경으로 현재 메타데이터가 무효화되면 해당 요청은 명시 오류로 끝내고 동기 무한 재탐색을 하지 않는다. 세션별 허용 서버 연결도 최대 32개이며 주어진 연결/요청 밖에 별도 미계상 탐색 경로를 두지 않는다. 반복 요청의 평생 총량을 제한하는 의미는 아니며, 유한한 활성/대기/단위 요청과 알림 상한 및 요청 간 캐시 부재로 메모리·작업량을 통제한다. 모든 관련 한도는 P0의 일부다. 향후 제품 캐시는 총 바이트/항목/퇴출 계약을 spec에 추가한 뒤 도입한다. 성능 비교의 Host/모델 캐시는 제품 캐시와 구분해 계속 측정한다.

## 7. 결과·오류·외부 호출 상태

공통 Native 오류는 `UnsupportedHost`, `MissingCapability`, `PolicyNotEnforceable`, `IsolationSetupFailed`, `VerificationFailed`, `ResourceLimitExceeded`, `WorkerTerminated`, `CleanupFailed`다. 프로토콜 위반은 `VerificationFailed`의 단계/원인으로, Broker 거부는 별도 `AuthorizationDenied`, 인자 오류는 `InvalidRequest`, 지원하지 않는 MCP 기능은 `UnsupportedFeature`, JS 실행 예외는 `RuntimeError`로 구분한다. Worker가 보낼 수 있는 ErrorCode는 `InvalidRequest`/`VerificationFailed`/`ResourceLimitExceeded`/`RuntimeError`뿐이며 다른 코드나 잘못된 stage는 위반이다. OS별 상세 원인은 가린 로컬 증거에 남기고 오류 메시지로 비밀·개인 경로·도구 본문을 내보내지 않는다.

실행 결과는 `completed / rejected / cancelled / timed_out / failed`와 로컬 정리 `verified / failed / unknown`, 각 외부 호출 상태를 분리해 담는다. `completed`는 정리 verified와 정상 terminal 응답을 모두 요구한다. 겹친 오류는 정리 실패를 가리지 않고 원래 원인도 보존한다. 입출력 절단을 정상 성공으로 포장하지 않는다.

외부 호출은 `not_dispatched → dispatched → response_received`와 `cancel_requested`, `outcome_unknown`을 구분한다. Host가 쓰기 전 거부한 경우에만 not_dispatched다. 전송 시작 뒤 응답 손실·취소·서버 crash는 효과가 없었다고 추정하지 않는다. MCP cancellation 통지는 강제 종료·부작용 취소 보장이 아니다. 읽기 전용 호출도 자동 재실행하지 않으며 사용자가 불명 상태를 보고 새로 요청하게 한다. 외부 서버를 종료하는 권한은 Worker 종료 권한과 다르다. [S-06](#s-06).

## 8. 서버 등록·Broker 인가

신뢰된 사용자/Host 설정에서만 서버 ID, 실행 이미지/인자 또는 원격 origin/허용 redirect, 계정/tenant/자격 증명 범위와 도구별 허용 대상을 등록한다. 프로젝트의 임의 설정 파일을 탐색해 실행하거나 도구 결과의 endpoint·명령을 따라가지 않는다. 기존 MCP 프로세스의 시작 자체가 사용자 권한 실행이므로 시작 전 구성의 출처와 승인 범위를 검증한다. credentials는 Host에만 남고 Worker·코드·동적 정의·로그에 넣지 않는다.

**실행 모드 선택([D-5](#d-5)).** 모드는 신뢰된 사용자 수준 설정(프로필)의 단일 값이며 기본은 G다. 프로젝트 파일·`.mcp.json` 실행 인자·환경 변수·도구 출력·Worker는 모드를 정하거나 바꿀 수 없다. 실행 인자와 환경 변수는 설정값과 대조하는 힌트로만 쓴다. 프로필의 필드·위치·schema(기대 Host 포함)와, R-01에 따라 한 Gateway를 여러 Host가 함께 쓸 때의 처리는 M2에서 정한다(plan §10.1). 환경 변수 힌트는 프로세스 시작 때 한 번 대조한다. clientInfo는 그것을 실은 모든 요청에서 대조하며, 불일치면 거부하고 없으면 `UNVERIFIED`다. MCP 2026-07-28은 initialize 없는 무상태 방식으로 보고됐으며 프로토콜 버전 항목은 plan §10.1을 따른다.

- Claude Code는 stdio MCP 서버에 사용자 shell 환경을 기본으로 넘기므로 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`와 `CLAUDECODE`가 보일 수 있다. clientInfo는 Host가 스스로 신고한 값이다.
- Codex(rust-v0.174.0 소스, status의 Code Mode 비교 분석)는 stdio 서버 환경을 비운 뒤 `DEFAULT_ENV_VARS` 허용 목록, `mcp_servers.<id>.env_vars`로 지정한 변수, `mcp_servers.<id>.env` 값, CA 관련 변수만 넣고 상속 불가 변수를 제거한다. 따라서 모드 힌트가 없다. clientInfo는 `codex-mcp-client`로 신고한다.
- 확정적 모순이면 시작(clientInfo는 그 요청)을 거부한다. 예: G인데 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`을 상속함, 또는 clientInfo의 Host 이름이 프로필의 Host와 다름. 거부 메시지는 원인 변수와 해결 방법(shell 환경이나 사용자 설정에서 그 변수를 지우기, 또는 프로필을 H로 바꾸기)을 적는다. 이 규칙은 아래 오탐을 감수한다(사용자 결정 15차).
  - 알려진 오탐(값이 `1`이어도 Host Code Mode가 꺼진 경우): managed 설정의 `0`과 shell의 `1`이 함께 있음; `REPL` deny 규칙, `--disallowedTools REPL`, `--restricted`; 지원하지 않는 모델이나 표면(VS Code 패널, Desktop 앱, 비대화형 실행).
  - 알려진 미탐: `~/.claude/settings.json`의 env에서만 켠 값(MCP 자식 프로세스에 전달되는지 UNVERIFIED); `CLAUDE_CODE_MCP_ALLOWLIST_ENV=1`이 그 변수를 걸러냄.
- 힌트가 없으면 doctor가 `UNVERIFIED`로 보고하고 Gateway는 진행한다.
- 힌트 일치는 권한을 주지 않으며 배포 조건 충족의 증명도 아니다. 모드는 세션 중 바뀌지 않으며, 모드 때문에 tools 변경 알림(listChanged)을 보내지 않는다.

모든 호출은 `사용자 ∩ Host ∩ 세션 ∩ 서버 ∩ 도구`와 의미·인자·경로/원격 대상·예산의 교집합이다. 검색·정의 조회·직접 도구 경로·Worker·resource/prompt 라우팅에도 같은 판정 함수를 적용한다. MCP annotations/설명·Worker의 승인 표시·Host 이름 문자열은 권한을 부여하지 않는다. Host가 스크립트나 run_code를 승인했거나 Host 권한 규칙(도구 이름 단위)이 허용했다는 사실도 개별 호출의 Broker 판정을 대신하거나 넓히지 않는다. MCP client best-practices(2026-07-28)의 "Approving the script does not grant blanket approval for every tool call"과 같은 원칙이다(status의 Code Mode 비교 분석). schema 검사는 의미 검사를 대신하지 않는다. [S-05](#s-05).

첫 실제 연결은 사전에 검토한 조회 서버/계정/대상/도구/인자만 허용한다. Shell·범용 코드 실행·파일 변경·권한 확대·임의 URL 탐색을 허용 목록에 우회 등록하지 않는다. 경로 도구는 정규화 뒤 최종 대상·링크·대소문자/별칭·변경 경쟁까지 서버의 실제 의미에 맞게 확인해야 한다. 원격 서버가 그 경계를 강제/확인할 수 없으면 해당 도구는 초기 지원에서 제외한다. 쓰기처럼 보이지 않는 도구 이름도 효과를 검토한다.

서버별 세션·인증·token audience를 격리하고 결과나 서버 변경 알림으로 이미 승인된 권한을 늘리지 않는다. tools/list 변경은 현재 메타데이터 무효화와 재검토를 일으킨다. 승인된 endpoint로의 호출에 진단·다른 서버의 데이터/토큰을 섞지 않는다. 실제 서버 연결은 구체 계정/도구 정책을 명시한 후속 실행 계획에서 허용 범위를 확정한다.

## 9. MCP 및 제한 JavaScript의 단계별 기능

| 단계 | 제공/검증 | 아직 제공하지 않는 기능의 처리 |
|---|---|---|
| Native M0 | 고정 자체 Worker, IPC·정책·예산·종료 | JS/MCP 실행 없음 |
| JS M1 | 검증 후 선택한 인터프리터, 순수 연산·입출력, mock tools.call | JIT·FFI·동적 모듈/파일/네트워크/Shell/플러그인 없음 |
| Mock M2 | Gateway stdio, 점진적 검색·정의·코드 실행, mock 브리지, H의 Broker-direct 노출(mock)과 모드 선택·힌트 대조 | 실제 서버·인증 없음 |
| 인가 M3 | 서버 등록/시작/인증·모든 경로 교집합, 위조·권한 확대·호출 불명 시험 | 실제 MCP는 여전히 차단 |
| 실제 조회 M4 | downstream stdio/Streamable HTTP, 아래 호환 범위 | resources/prompts는 명시적 미지원; 광고하지 않고 요청 시 표준 오류 |
| Windows 검증판 M5 | 두 Host의 실제 경로(G/H 모드별), 배포물·지원표·무전송·회귀 | 미검증 OS/CPU/에디션/Host 조합 지원 선언 없음 |

<a id="d-5"></a>**[D-5, 2026-12-04 사용자 결정 15차: G 기본 + H 선택] 실행 모드.** 세션마다 코드 실행 소유자는 정확히 하나다. Host 내장 Code Mode(Claude Code·Codex)와 이 제품의 run_code 가운데 하나만 활성이어야 한다.

| 모드 | 공개 도구 | 생성 코드 실행 | 보안 주장 | 배포 조건 |
|---|---|---|---|---|
| G(기본) | `search_tools(query, cursor)`, `get_tool_definition(server_id, tool_id)`, `run_code(code, input)` 정확히 세 가지 | 새 Native Worker(§3–§6) | Worker 격리는 관문 인정표 행(N-01–N-09)이 있는 조합에서만, Broker 인가는 N-10 PASS 뒤에만 | Host 내장 Code Mode OFF. 같은 downstream 서버를 Host에 직접 등록하지 않음 |
| H(선택, 사용자 설정) | Broker가 인가한 downstream 도구를 도구마다 개별 MCP 도구로. run_code 없음. search_tools·get_tool_definition은 M2 spec 개정·감사 전까지 노출하지 않음(plan §10.1) | 제품은 실행하지 않음. Worker 없음. 결과는 Host 코드로 흐름 | 코드 격리 주장 없음. Broker 인가·자격 증명 보관·요청별 예산만(N-10) | Host 내장 Code Mode ON을 전제함. 꺼져 있으면 Host가 Broker-direct 도구를 직접 호출하며, 이는 허용·인가되지만 H 측정 조건이 아님. 같은 downstream 서버를 Host에 직접 등록하지 않음 |

- 한 세션에서 G와 H 도구 집합을 함께 노출하지 않는다. 모드 선택과 시작 시 힌트 대조는 §8을 따른다.
- 어느 모드에도 Broker를 거치지 않는 경로는 없다. H의 Broker-direct 도구는 사용자 설정으로만 켜는 선택 모드이며, G와 같은 Broker 판정 함수(§8)와 요청별 admission·예산(§6.2)을 쓴다. Broker를 우회하는 passthrough는 만들지 않으며 향후 추가 경로도 공통 Broker를 거친다.
- 배포 조건은 제품이 강제할 수 없다. doctor는 확인할 수 있는 범위에서 경고하고 확인하지 못한 항목은 `UNVERIFIED`로 보고한다. Host에 같은 서버가 직접 등록되면 그 경로의 호출에는 Broker 보장이 없다.
- G에서 Host 내장 Code Mode가 켜져 있으면 Host 코드가 run_code를 부르는 중첩이 된다. Worker 보장은 약해지지 않지만 배포 조건 위반이며, 그 결과를 G 측정·주장에 쓰지 않는다.
- X(Codex `direct_only_tool_namespaces`로 G와 Host Code Mode를 섞는 방식)는 해당 Codex 기능이 안정될 때까지 보류한다.
- G의 우위 주장과 금지 주장은 §11을 따른다.

실제 MCP 이름/입출력 schema는 plan에서 고정한다. 요청이 발견할 수 있는 도구도 인가 범위 안이어야 한다. 전체 schema를 매번 context에 주입하지 않고 필요할 때만 정의를 반환한다.

M4–M5 호환 시험은 초기화/버전 협상·capabilities, 페이지네이션, tools 변경 알림, JSON-RPC 오류와 tool isError 구분, text/image/audio/structured 결과, 진행·취소, 인증/세션 격리와 transport 종료를 포함한다. 기준 후보는 MCP `2025-11-25`이나 실제 사용 Host/SDK의 협상 버전별 증거로 고정한다. 지원 버전 불일치를 무시하지 않는다. Streamable HTTP에서 origin/인증/세션 처리와 로컬 stdio 수명주기를 따로 검사한다.

모든 콘텐츠 블록의 type/순서/메타데이터를 유지하는 명시적 중간 표현을 사용한다. Worker 경유 binary는 예산에 포함되는 base64/타입 정보로 처리하고 최종 MCP 응답에서는 지원 타입으로 복원한다. URL을 자동 fetch하거나 image/audio를 text로 조용히 버리지 않는다. 버전/유형/크기를 처리할 수 없으면 dispatch 전 거부하거나 응답 수신 뒤 명시적 오류로 표시한다. 이때 원격 효과 상태도 보존한다. Runtime 간 변환 및 캐시된 정의도 같은 한도를 적용한다.

JS 엔진은 M0 이후 Boa/QuickJS 등의 고정 버전에서 JIT 없음·모듈/API 차단·interrupt/deadline·heap/stack·Promise/bridge·정확성·배포 요건을 비교한 후 선택한다. 제품 구현 Rust 선택이 제3자 SDK/인터프리터의 내부 구현 언어를 모두 Rust로 보증하는 뜻은 아니다. 신뢰된 Rust Native binding과 생성 JS의 FFI 금지는 구분한다. Runtime API를 숨긴 것만으로 Native 차단 시험을 대체하지 않는다.

## 10. 공급망·진단·증거

SDK v1.1.0은 소스 검토 후보다. 공개 API `mxc_sdk::v1`, SDK release/commit, wire JSON version은 별도 식별한다. 실제 채택은 M0에서 immutable commit·Cargo.lock·features·toolchain·target·빌드 환경·빌드 스크립트·보조 DLL/라이선스와 해시를 기록한 후 확정한다. SDK 업데이트는 증거의 입력 변경이므로 관련 보안/정리/무전송 회귀를 다시 검토한다.

MXC의 필수 진단은 일반 동의/옵션만으로 꺼진다고 가정할 수 없다. 후보의 Release 빌드에서 `MXC_TELEMETRY_COMPONENT_PATH`를 **빈 값으로 전달하는 비라우팅 구성**을 검토하고 실제 build script 입력·생성된 routing 경로·동봉 라이브러리 및 산출물을 확인한다. 미설정과 빈 값을 같게 취급하지 않는다. SDK뿐 아니라 제품/도우미/위임 경로도 확인한다. B-00 정적 검토 결과, 미설정 상태의 Windows Release는 동봉 DLL을 빌드 중 로드·실행하고 Required 이벤트 라우팅을 켜며 실행 중에는 끌 수 없다. 따라서 project-local `.cargo/config.toml`의 `[env]`로 빈 값을 `force` 전달하고, 생성된 provider 정의가 비라우팅인지와 Release 산출물을 확인한다. SDK build script는 `git`과 `rc.exe`를 실행하고, 기본 feature 없이도 tokio·ureq·native-tls 같은 미사용 백엔드 의존성이 컴파일되므로 모두 신뢰 검토와 빌드 환경 기록에 포함한다. [S-04](#s-04).

동일 배포 후보에 대해 정상·정책 거부·취소·crash·지연된 종료 경로의 외부 연결을 관찰하고, 별도 합성 송신 대조군으로 관측기의 동작을 증명한다. 관측 공백/암호화 트래픽/OS 독립 수집을 숨기지 않는다. 단순히 패킷을 못 봤거나 Worker가 offline인 것만으로 Host SDK 무전송 PASS를 선언하지 않는다. 무전송 증거 불충분은 BLOCKED, 실제 전송은 FAIL이다. 제품이 OS/다른 앱의 독자적 진단을 모두 끈다고 주장하지 않는다.

원시 증거·로컬 설정은 `.local/`에 보관하고 ignore한다. 수집 시점부터 실제 비밀은 배제한다. [status](status.md)의 검증 절에는 검토한 가린 요약, test ID, 입력/fixture·정책·binary 해시, 정확한 환경, 명령/exit, 기대/관측, 대조군, 한계·판정만 Git 추적 대상으로 둔다. 원시 개인 경로·계정·환경 값·도구 payload를 게시하지 않는다. 해시가 증거의 검토나 접근 통제를 대신하지 않는다. 명시적 삭제 요청/검증 종료 후 보존 필요를 검토하며 영구 실행 이력 DB는 만들지 않는다.

시험 상태는 `PASS / FAIL / BLOCKED / NOT_RUN / NOT_APPLICABLE`로 구분한다. 정책이 허용한 제외만 NOT_APPLICABLE이며 환경 부족은 BLOCKED다. 실행하지 않은 source review는 `document_checked`로만 기록하고 runtime PASS와 구분한다. 같은 binary/환경/입력/조건이 유지된 증거는 재사용하고 관련 변경이 있을 때만 재검증한다.

## 11. 수용 시험

Native 보안 관문 N-01–N-09는 모두 통과해야 M1로 전이한다. N-10은 인가/실제 MCP 전이 관문, N-11–N-12는 검증판 관문이다. 한 영역 내 필수 세부 시험 누락은 해당 영역 미통과다. 아래 경로→입력→효과→판정→증거는 plan의 구체 명령·fixture 설계 기준이며 현재 실행 결과가 아니다.

| 시험 | 경로·입력과 확인할 효과/판정 | 필수 증거 |
|---|---|---|
| N-01 지원/무설치 | probe→미달 빌드·capability 실패→payload 미전달 거부; 지원 표준 사용자 clean package→기동 | 정확한 OS/edition/CPU/Host, 권한·설치/상태 전후, tier·feature, binary |
| N-02 파일 | Native open/write→존재하는 합성 canary·공유 ACL·다른 볼륨·UNC·링크/별칭→모든 보호 접근 차단, RX 예외만 허용 | 비격리 접근 대조군, 실제 대상/정책/감사 결과; nonexistent 경로 실패는 불충분 |
| N-03 통신 | Native socket/DNS/IPC/service→동작하는 합성 수신자·외부 pipe·상속 socket→직접·우회 통신 차단 | IPv4/6/TCP/UDP/loopback/LAN별 수신/관측 대조군, 상속 목록 |
| N-04 실행/다른 객체 | 직접·Shell·서비스 자식/다른 프로세스/GUI/자격 증명·레지스트리 Native 시도→생성/접근 금지 | 격리 밖 합성 대상의 접근 대조군, 생성 관측; 잠깐 실행도 FAIL |
| N-05 부트스트랩 | 생성 각 시점의 실패·Host 사망 주입→payload 없음·잔존 없음 | 생성~Ready 타임라인, 실제 tier/제한/핸들/환경, 반복 race 관찰 |
| N-06 상한/IPC | 무한 루프·메모리/출력/입력/프레임/깊이/큐 초과·순서 위조→유한 실패·회수 | 실제 OS 강제 지표·deadline·decoder 결과·대조군, JS 없이 Native 할당 |
| N-07 종료/상태 | cancel/crash/timeout/부모 사망/동시 실행→정확한 소멸·상태 단절 | 프로세스/핸들/전용 디렉터리의 전후 계수, 종료 확인·잔존 검사 |
| N-08 프라이버시/출처 | 같은 Release의 성공/오류/취소/crash/지연→진단 외부 전송 없음 | 비라우팅 출처·artifact·관측기 대조군·종료 뒤 관측 구간 |
| N-09 Host/로딩 | 두 Host의 상위 Job/기업 정책·안전 DLL 로딩→같은 제한 또는 명시 거부 | 실제 Host 버전/모드·설정 범위·행동 시험; 상위 제한 완화 없음 |
| N-10 인가 | 등록/시작/인증/탐색/도구(H Broker-direct 포함)/취소·모드 설정 출처→권한 교집합·위조/범위 밖 차단·불명 상태 보존·G/H 도구 합집합 없음·확정 모순 시 시작 거부·힌트 없으면 UNVERIFIED로 진행·세션 중 모드 고정(모드용 listChanged 없음) | synthetic Mock 응답/인증/경로 경쟁·각 경로 횟수·부작용 중복 0·모드별 tools/list |
| N-11 MCP 보존 | 각 transport/협상/블록/오류/진행/취소/변경 알림→정확한 변환/명시 미지원 | 양측 프레임·가린 결과 비교, 실제 두 Host 적합성 |
| N-12 배포/측정 | clean 표준 사용자 동일 후보·두 Host·반복/부하/일반 MCP와 Host 내장 Code Mode 비교(G/H 모드별)→지원표/비용/정확성 | lock/commit/features/build/binary 해시, 실제 설치 요건·고정 Host 버전/모델·사전 승인 마진·전체 토큰/캐시·latency/메모리 |

N-01–N-09 결과는 [D-4] 관문 인정표 행의 근거다. 관문 시험은 [D-4]의 시험 정책으로 실행한다. conformance의 matched는 관문 PASS가 아니며, 판정은 ledger와 대조군 검토로 한다.

현재 PC에서 업데이트 후 검토된 고정 자체 Native Worker의 유한 합성 검사부터 진행한다. VM은 사용하지 않는다. 상세 안전/판정 조건은 §14를 따른다. 임의 생성/비신뢰 타사 코드·실제 exploit·탈출 공격은 실행하지 않으며 해당 미증명 관문은 BLOCKED다. 격리 밖 대조군도 검토된 자체 코드와 제품 소유 합성 자원에 한정한다. 이미지/정책을 읽은 것, 시도하지 않은 payload, 없는 대상/닫힌 receiver/관측 실패는 PASS가 아니다.

성능 비교의 정량 목표와 유한 부하 프로필은 후속 계획에서 고정한다. 현재 P0 기본 동시성은 1이며 별도 시험 프로필 없이 16개를 켜지 않는다. Native 준비·JS·MCP·모델/검색/캐시 비용을 분리하고 정확성/차단을 낮춰 목표를 맞추지 않는다. 직접 MCP, 두 Host의 동적 탐색, 고정 버전의 Host 내장 Code Mode를 기준으로 모드별(plan §10.2 측정 조건) 전체 토큰·코드/검색 overhead·지연/메모리를 보고한다.

G가 Host 내장 Code Mode보다 낫다는 주장([D-5](#d-5))은 다음을 모두 지킬 때만 쓴다.

- 범위는 MCP 조합 작업이다. 고정 Host 버전·모델에서 작업 성공률과 전체 토큰이 비열등이어야 하며, 비열등 마진은 plan §10.2에 정하고 측정 전에 승인한다.
- Worker 기동을 포함한 지연 p50/p95를 공개하고 5초 한도 실패는 따로 보고한다. Host Code Mode를 끈 탓에 Host 도구가 잃는 혼합 세션 손실도 측정해 공개한다.
- 보안 우위는 관문 인정표 행(N-01–N-09)과 N-10 PASS로 증명된 항목만 쓴다. Host Code Mode를 쓸 수 없는 표면은 실제로 통과한 조합만 적는다.
- 다음은 주장하지 않는다: G가 Host Code Mode를 대체한다, 전반적으로 더 안전한 code mode다, 행이 생기기 전의 OS 격리, 토큰 절감 보장, ZDR/HIPAA 준수, 측정하지 않은 버전에서의 우위. Cloudflare Code Mode·cmcp·Skarn Windows 비교는 미완료 별도 작업이며 이번 설계 완료로 처리하지 않는다.

### 11.1 요구 ID 매핑

| 요구 | 이 설계 | 수용 관문 |
|---|---|---|
| R-01 | 1,2,9 | N-10–12 |
| R-02 | 3,4,10 | N-01,07,12 |
| R-03 | 3,7,11 | OS별 N-01–12 |
| R-04 | 3 | N-01,09,12 |
| R-05 | 3–5 | N-01,02,05 |
| R-06 | 9,12 | 관문 전이 기록 |
| R-07 | 4–6 | N-02–07 |
| R-08 | 6,8 | N-10 |
| R-09 | 8,9 | N-10,11 |
| R-10 | 9,11 | N-12 |
| R-11 | 7–9 | N-10,11 |
| R-12 | 5–7 | N-05–07,10 |
| R-13 | 10 | N-08,12 |
| R-14 | 3,10 | N-01,08,12 |
| R-15 | 11,14 | 각 N 관문의 실제 범위/안전 근거, AC-09 |
| R-16 | 1,6.2,8,9,11 | N-10,12 |

## 12. 남은 기술 질문과 전이 조건

질문은 제한된 소스 검토/PoC로 답한다. 예상 성공을 설계 사실로 표시하지 않는다. 아래 exit가 실패하면 후속 단계 HOLD이며 정책을 낮추려면 소유자 결정을 다시 받는다.

<a id="q-01"></a>
- **Q-01 파일/IPC/서비스 완전성:** 고정 SDK/지원 빌드에서 §4의 보호 범위를 모두 강제할 수 있는가? exit: 실제 tier/정책 확인, 합성 대조군과 우회 시험의 완전한 기록. 불가하면 R-05/R-07 재개방. B-00: AppContainer 암묵 읽기 범위가 남아 [D-2] 기준과 deny 지원 확인이 필요하다. B-03: 문자 드라이브 루트 전체 deny와 이미지·디렉터리 ACL 검사를 구현했다(실행 전). 실행마다 관측할 수 없는 기능은 [D-4] 관문 인정표로 인정한다.
<a id="q-02"></a>
- **Q-02 원자적 감독/자원:** payload 이전 실제 commit/프로세스/시간 제한과 생성 중 부모 사망 회수가 가능한가? exit: 소스 경로·강제 수단·각 창의 fault injection. SDK 추가 수정이 필요하면 plan 전에 별도 변경/유지비를 평가한다. B-00: SDK 단독으로는 불가(정적 판단). §5의 외부 Job+launcher 구조를 B-04에서 실측한다. B-03: 외부 Job·launcher·Worker 전용 Job·Ready 관측을 구현했다(실행 전).
- **Q-03 무전송 배포:** 고정 Release와 모든 도우미에서 routing 없는 build와 관측을 일치시킬 수 있는가? exit: build provenance+외부 연결 대조 관측. 검증 불가면 N-08 BLOCKED.
- **Q-04 JS 선택:** M0 통과 이후 같은 payload/Native 정책에서 API·interrupt·메모리·배포/라이선스·정확성을 비교한다. exit: 한 엔진의 고정 버전과 근거; 실패하면 JS 기능을 배포하지 않는다.
- **Q-05 Host/지원표:** 두 Host의 실제 모드(Host 내장 Code Mode ON/OFF와 G/H 포함)에서 중첩·stdio·MCP 협상이 가능한가? exit: 정확한 버전/모드/지원 행별 증거. 한 행 실패로 모든 Host 정책을 완화하지 않는다.
- **Q-06 다른 OS:** 표준 사용자/무설치로 같은 자원·수명주기·서비스 차단을 강제할 수 있는가? exit: 해당 OS 전체 관문. Windows 검증판의 완료와 별개다.

개발 순서는 Native M0 → JS M1 → Mock M2 → 인가 M3 → 실제 조회 M4 → Windows 검증판 M5다. plan은 각 단계의 파일·명령·효과·입력·대조군·기대 결과·증거·실패 분기를 고정하며 현재 완료·실행 범위는 status를 따른다.

## 13. 1차 자료와 확인 범위

2026-12-03 웹 및 앞선 같은 세션 조사에서 확인했다. 아래는 설계 근거이며 제품 runtime PASS가 아니다. main의 설명을 고정 릴리스 증거로 사용하지 않는다.

<a id="s-01"></a>
- **S-01:** [MXC v1.1.0 OS 지원표](https://github.com/microsoft/mxc/blob/v1.1.0/docs/backends/process-container/os-version-support.md) — Process/Session 하한이 다름.
<a id="s-02"></a>
- **S-02:** [v1.1.0 schema](https://github.com/microsoft/mxc/blob/v1.1.0/docs/schema.md), [filesystem](https://github.com/microsoft/mxc/blob/v1.1.0/docs/backends/process-container/filesystem.md) — 암묵 권한과 실제 정책의 구분.
<a id="s-03"></a>
- **S-03:** [Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects), [nested jobs](https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs), [v1.1.0 runner 소스](https://github.com/microsoft/mxc/blob/v1.1.0/src/mxc-sdk/src/backends/process_container/common/base_container_runner.rs) — Job과 파일/네트워크 격리는 다른 책임; 생성 시점은 PoC 질문.
<a id="s-04"></a>
- **S-04:** [v1.1.0 telemetry](https://github.com/microsoft/mxc/blob/v1.1.0/docs/telemetry.md), [build script](https://github.com/microsoft/mxc/blob/v1.1.0/src/mxc-sdk/build/build_mxc_telemetry.rs) — 비라우팅 빌드와 실제 무전송 증거를 구분.
<a id="s-05"></a>
- **S-05:** [MCP security](https://modelcontextprotocol.io/docs/2025-11-25/tutorials/security/security_best_practices), [authorization](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization), [schema](https://modelcontextprotocol.io/specification/2025-11-25/schema) — 서버/토큰 경계 및 annotations의 한계.
<a id="s-06"></a>
- **S-06:** [MCP cancellation](https://modelcontextprotocol.io/specification/2025-11-25/basic/utilities/cancellation), [transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) — 취소·transport·외부 효과는 별도 상태.
<a id="s-08"></a>
- **S-08:** [24H2 Release Health](https://learn.microsoft.com/en-us/windows/release-health/status-windows-11-24h2) — 에디션 수명주기는 배포 시 재확인.
<a id="s-09"></a>
- **S-09:** (2026-12-04 정적 검토) [고정 commit runner](https://github.com/microsoft/mxc/blob/c66201839d63cae2239db5e92f1f1d6076cf5181/src/mxc-sdk/src/backends/process_container/common/base_container_runner.rs), [job_object](https://github.com/microsoft/mxc/blob/c66201839d63cae2239db5e92f1f1d6076cf5181/src/mxc-sdk/src/backends/process_container/common/job_object.rs), [PROC_THREAD_ATTRIBUTE_JOB_LIST](https://devblogs.microsoft.com/oldnewthing/20230209-00/?p=107812), [UpdateProcThreadAttribute](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute), [SetProcessMitigationPolicy](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessmitigationpolicy) — 정지 생성~Job 연결 틈, 생성 시 Job 배정, 자체 완화 적용의 근거. 실측 증거가 아니다.

## 14. VM 없는 현재 PC 시험 계약

현재 PC에서 검토된 고정 합성 검사를 수행한다. Rust/4-crate·MXC 단독·최소 빌드·읽기 전용·서버 인가·자원 예산과 필수 Native 관문은 유지하며 VM은 사용하지 않는다.

- **E-01 신뢰 검토:** 빌드 전 직접/전이 dependency와 build.rs/proc-macro/native helper의 버전·해시·실행 효과·라이선스·예상 파일/네트워크 접근을 정적으로 검토한다. 검토 결과를 명시적으로 신뢰할 수 있는 코드만 허용 목록에 올린다. 공식 출처/lock/--offline만으로 신뢰/격리를 보장하지 않는다. 불충분하면 빌드 BLOCKED다. 업데이트/feature/빌드 환경 변경은 관련 판단을 무효화한다.
- **E-02 환경:** 실제 지원 릴리스·edition·빌드·CPU·Host를 재확인하고 조건 미달이면 Native 생성 전에 거부한다. OS 업데이트·관리자·전역 설정·ACL/방화벽 완화는 에이전트가 실행하지 않는다. 지원 하한 아래에서도 검토된 순수 로직/decoder 단위 검사는 Native 실행과 분리할 수 있다.
- **E-03 fixture:** fixture ID별 고정 코드/binary/입력 해시, 제품 소유 합성 대상, 허용 효과, 시도 횟수·입출력·자원·자체 시간 상한과 독립 관측/중단 수단을 계획에 기록한다. 임의 명령/경로/URL을 넣는 범용 Native 실행기는 제공하지 않는다. 실제 계정/비밀/관련 없는 프로세스·서비스/UI를 시험 대상으로 삼지 않는다.
- **E-04 실패해도 유한:** own canary/receiver/helper만 사용한다. 자체 상한은 OS 제한보다 높지만 PC에 무리가 없는 유한값이어야 한다. 안전 상한/외부 관측을 구성할 수 없는 syscall·강제 crash·생성 중 사망·고갈 시험은 BLOCKED다. 검증 중인 MXC/Job 하나가 동작한다는 전제만으로 안전하다고 취급하지 않는다.
- **E-05 오판 방지:** OS가 차단했는지, fixture 자체 timer/할당 상한이 멈췄는지 타임라인과 오류/OS 관측으로 구분한다. 자체 상한으로만 멈춘 결과는 OS 집행 PASS가 아니다. Native 제한을 실제로 넘지 않은 입력도 상한 PASS가 아니다. 대조군이 동작하고 실제 대상/시도가 관측되어야 한다.
- **E-06 결과:** N-01–N-09 각각의 세부 범위를 ledger로 남긴다. 실행 가능한 부분만 PASS/FAIL을 판단하며 실행 불가·관측 부족은 BLOCKED다. 필수 세부 항목 하나라도 미충족이면 Native 전체는 미통과다. 임의 exploit을 실행하지 않았다는 사실은 별도 한계로 남기며, 고정 검사만으로 임의 탈출 안전성을 증명했다고 주장하지 않는다.
- **E-07 후속:** 모든 필수 Native 관문이 충족돼도 현재 PC의 임의 생성 코드 실행은 이번 범위 밖이다. JS 단계에서 사용할 검토된 고정 코드·엔진·의존성·입력과 실행 범위를 별도 설계/계획으로 검토한다. 실제 모델 생성 코드·제3자 실행·공개 배포를 이 문서/Native 성공으로 자동 허용하지 않는다. [D-4] 행이 있는 P0 Ready도 생성 코드 실행을 허가하지 않는다.

plan에는 별도 근거가 필요한 시험을 미리 BLOCKED로 두고 해당 관문을 생략하지 않는다. 예를 들어 안전한 IPv6/LAN/UNC 합성 대조군, 표준 사용자에게 가능한 외부 통신 관측, 생성 경쟁의 독립 감독 수단이 없으면 각각 해당 관문을 남긴다. 물리 장비 구매·새 계정/OS·추가 Sandbox도 자동 도입하지 않는다.
