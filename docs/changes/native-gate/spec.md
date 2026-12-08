# native-gate 상세 설계

승인됨(build 단계, 감사 14). 2026-12-08 Cancel 전달·Host 사망 잔존 소유자 결정(intent §5)을 반영한 이 개정은 독립 감사와 재승인 전이며, 그 전에는 plan §2-20 h를 구현하지 않는다.

- 기준일 2026-12-08. 요구·한계·판정 규칙·남은 질문(Q-01–Q-03)은 [intent](intent.md), 파일·명령·순서는 [plan](plan.md).
- IPC v1 본문·P0 상한·실행 상태·Hello/Ready·오류/결과 상태는 [ipc-protocol](../../specs/ipc-protocol.md), Rust/루트는 [workspace](../../specs/workspace.md), 결정 요약은 [decisions](../../specs/decisions.md), 1차 자료 S-01–S-06·S-08·S-09는 [foundation spec](../local-codemode-foundation/spec.md)을 따른다. 링크 계약과 어긋나면 구현을 멈추고 소유자에게 묻는다.

## 1. 범위

고정 자체 Native Worker(JS 없음)로 N-01–N-09를 증명하고 관문 인정표 행을 정산한다. JS·Gateway·Broker·MCP·다른 OS·N-10–N-12는 범위 밖이다. 아래 계약은 모두 runtime 미증명이다.

## 2. 지원과 거부

- MXC Native PSEC만 쓴다. 하한은 24H2 `26100.9278`, 25H2 `26200.9278`, 26H2 `26300.9550`(고정 MXC SDK v1.2.0(`d666552`) `docs/backends/process-container/os-version-support.md`(v1.1.0과 같은 표))이다. 지원 판정은 결정적이다: (릴리스 표시, 빌드 계열, x64)가 위 표의 한 행과 일치하고 revision이 그 행 하한 이상일 때만 지원이고, 그 밖(다른 릴리스·계열 불일치·ARM64·하한 미만)은 `UnsupportedHost`다. MXC는 에디션을 검사하지 않으므로 분류기도 에디션을 판정에 쓰지 않고 실측 환경 속성으로만 기록한다(현재 실측 환경: Professional 26H2). 보안 업데이트 상태는 실행 시 시계 검사가 아니라 지원표 행의 속성이다. 24H2·25H2 하한은 입장 기준일 뿐 이 PC에서 실측하지 않는다. 지원표에는 실측한 릴리스·빌드·CPU·Host 버전/모드·에디션(속성)과 산출물 해시를 적으며 현재 PASS 행은 없다.
- Host가 이미 Job/샌드박스/기업 정책 안이면 그 안에서 필수 정책·감독을 더할 수 있는지 검사하며, 상위 경계 이탈·권한 상승·관리자 권한 요구/획득·상위 Job/EDR 무력화로 성공시키지 않는다. 중첩 불가·capability 부재·계층 판정 불가·확인 실패는 payload 전 거부다. 기능 캐시는 진단용이며, 실행별 확인의 예외는 실행마다 대조한 §4 행뿐이다.

## 3. Host 토큰 ([D-1](../../specs/decisions.md#d-1))

Host 관리자(상승) 토큰만으로 거부하지 않고 제품은 권한을 요구하거나 올리지 않는다. Ready는 실행마다 Worker를 관측해 확정한다: AppContainer, capability SID는 PSEC가 붙이는 `AgenticAppContainer` 하나뿐(아래), deny-only가 아닌 모든 그룹(비활성 포함)이 고정 허용 목록 안(Administrators·Backup Operators 같은 고권한 그룹 없음), 권한이 고정 허용 목록 안, 토큰 사용자 = Host 사용자, 무결성 Low 이하(`TokenIntegrityLevel`), 로그온 SID 허용, 이미지 = 고정 Worker 이미지. 고정 허용 목록에는 Host 사용자 SID의 계정 도메인 기본 그룹 `<Host 사용자 계정 도메인 SID>-513`(로컬 계정은 '없음', 도메인 계정은 Domain Users, Windows가 자동으로 두는 primary group) 하나만 Host 사용자에 따라 더한다(2026-12-08 소유자 결정). Host 사용자 SID가 정확히 `S-1-5-21-a-b-c-RID`(10진 하위 권한 넷) 형식이 아니면 더하지 않고, 다른 도메인의 513과 그 밖의 도메인 상대 RID는 거부한다. AppContainer 접근은 사용자·그룹 SID와 AppContainer SID가 각각 허용한 권한의 교집합이므로 이 그룹만으로 접근이 넓어지지 않는다. 이 규칙은 도메인·Entra ID 계정 지원을 뜻하지 않는다(그런 토큰의 다른 그룹은 여전히 거부될 수 있다). capability(2026-12-08 소유자 결정): OS의 PSEC 구현(`processmodel.dll`)이 모든 PSEC 컨테이너 토큰에 `AgenticAppContainer` capability를 붙이며 제품·SDK가 끌 수 없다(B-04 smoke 관측, SDK 소스에는 이 이름이 없다). capability는 정확히 1개여야 하고, 그 SID는 실행마다 이름 `AgenticAppContainer`에서 `DeriveCapabilitySidsFromName`으로 계산한 capability SID와 같고 속성은 활성(0x4)만이어야 한다. 0개·2개 이상·다른 SID·다른 속성·계산 실패는 거부다. 이 SID에 권한을 준 자원은 Worker가 접근할 수 있으므로 §5 DACL 검사는 이 SID를 앱 패키지 그룹과 같이 다룬다. 다시 연 경로 밖에서 OS가 이 SID에 준 권한은 N-02/N-03 canary(제품이 만든 합성 객체)로 드러나지 않으므로, B-05 전 관문 때 서비스 보안 설명자·HKLM/HKCU 키 DACL에서 이 SID의 허용 ACE를(named pipe는 열지 않고 이름만 열거한다, E-03) 비상승 세션에서 읽기 전용·유한 상한으로 열거해 목록·SHA-256을 보고한다(2026-12-08 소유자 결정, plan §2-21). 일치는 자동 FAIL이 아니라 B-06에서 소유자가 판정하고, 이 열거는 N-02/N-03을 대신하지 않는다. 읽지 못한 항목, named pipe DACL, RPC endpoint·장치·broker COM은 확인하지 않은 남은 위험이다. 행의 토큰 집합에 capability도 넣어 대조한다. 확인 불가·불일치는 payload 전 거부다. 이 관측은 AppContainer 속성만 증명하고, PSEC 적용은 검토된 launcher 경로와 N-02/N-03으로만 뒷받침한다. Host 토큰 종류는 환경 속성으로 기록하되 종류별 지원표는 없다. N-01의 "관리자 권한 없이 동작" 검증은 현재 계정의 비상승 세션에서 하고, 별도 표준 계정 clean 검증은 M5로 옮긴다(intent §5). 상승 토큰에서 파생된 AppContainer 토큰의 그룹·권한은 UNKNOWN이며 고권한 그룹이 활성이면 거부한다. 그때 launcher를 Administrators deny-only·권한 제거 토큰으로 만들지는 B-04 뒤 별도로 결정한다.

## 4. 기능 인정 ([D-4](../../specs/decisions.md#d-4))

실행마다 관측할 수 없는 성질은 같은 조합의 관문 통과 기록(관문 인정표 행)으로만 인정한다.

- **분류:** 실행별 관측은 ChildProcessDeny·ProcessMemoryLimit·KillOnHostExit 중 두 Job의 구성·한도·계수 조회로 확인되는 부분과 SafeImageLoading(`GetProcessMitigationPolicy`)이다. 조합 관문은 NativePsec·FileDefaultDeny·NetworkDeny·DedicatedIpcOnly·NoHandleInheritance 전체, 서비스 경유 자식 생성(N-04), 생성 틈 회수(N-05)다. P0는 9개 기능 모두에 행을 요구한다.
- **행:** 키는 Release CLI·Worker SHA-256과 OS 릴리스·전체 빌드(UBR 포함)·CPU 아키텍처(에디션은 키가 아닌 실측 속성, 2026-12-08 소유자 결정)(정책 값·SDK revision·텔레메트리 입력은 해시에 포함, UBR 변경 시 재관문). 키마다 하나, 같은 키로 N-01–N-09가 모두 PASS일 때만 쓰며, 세부 하나라도 BLOCKED·FAIL이면 행이 없어(사유를 기록한 NOT_APPLICABLE은 막지 않음) P0 Ready가 불가능하다(의도한 fail-closed). 내용은 키, 관문별 ledger 항목·증거 해시(conformance 보고서가 실행 시 계산한 키·해시가 근거), 시험 때 문자 드라이브 종류 집합, Worker 토큰 그룹·권한 집합(속성 포함, 로그온 SID 제외), 하위 트리 판정 해시(§5), 사용자 승인 일시다. Host 토큰 종류·상위 Job 유무는 기록만 하고 키에 넣지 않는다. 증거 독립 검토와 사용자 UI 승인 뒤 작업자가 쓰며 제품은 행을 만들거나 고치지 않는다.
- **위치:** git 제외 `.local/config/gate-table.json`. 루트는 실행 중인 `codemode.exe`의 canonical 경로(`<root>\target\x86_64-pc-windows-msvc\release\`, 루트에 `Cargo.toml`·`.local`)로만 정하고 cwd·환경 변수·프로젝트 내용은 쓰지 않으며 link·reparse는 거부한다. doctor가 표 SHA-256을 출력하고 증거 기록에 남긴다.
- **실행 시 대조:** (1) probe: 키가 행과 같고 현재 드라이브 종류 집합이 행 집합 안이며, launcher 생성 전 CLI·Worker 이미지를 `FILE_SHARE_WRITE`·`FILE_SHARE_DELETE` 없이 열어 회수까지 쥔 핸들의 해시가 키와 같고, MXC probe가 PSEC·deny 경로 지원을 보고해야 한다. 아니면 생성 전 `MissingCapability`. (2) Ready: Worker 이미지를 다시 연 파일 ID(볼륨 일련번호·파일 인덱스)가 잠근 핸들과 같고, §3과 실행별 관측이 성립하고, 토큰 집합이 행과 같아야 한다. 아니면 payload 전 `VerificationFailed`. (3) 회수: 드라이브 집합이 probe 때와 다르면 위반이다.
- **한계:** 시험 범위만 보증하고 같은 키의 OS 동작이 같다고 가정한다. 방화벽·WFP·네트워크 격리 예외, WDAC 등 기업 정책, 설치 디렉터리, Host 실행 맥락(토큰 집합이 같으면 차단도 같다고 가정)은 키 밖이다. 실행 중 붙은 드라이브는 deny 목록에 없고, 회수 재확인은 붙었다 빠진 드라이브를 놓친다. ACL 없는 볼륨은 N-02 필수 세부 항목이라 해결 전 행이 없다. 같은 사용자의 다른 프로세스가 표·Release를 바꾸는 위협은 범위 밖이나, 프로젝트 내용·도구 출력·Worker는 표 위치를 정하거나 행을 늘릴 수 없다. 실행 중 이미지 교체는 공유 거부로 막고 미리 바뀐 이미지는 해시 불일치로 거부된다. R-05 계층 확인은 실행별 관측과 행 대조로 충족하며 "확인할 수 없으면 거부"는 행 부재·대조 실패를 뜻한다.
- **시험 정책:** 관문 시험은 `conformance` 하위 명령만 `Conformance` 정책으로 한다. 이 값은 공개 정책 타입으로 못 만들고 conformance 전용 진입점 안에서만 생긴다. 상한·deadline·PSEC 요청·Job 한도·Ready 구조 조건(§3, Job 구성, 이미지 해시·파일 ID, 실행별 관측)은 P0와 같다. 같은 Release에서 두 정책의 PSEC 요청과 Job 한도가 같은지는 단위 검사로 확인한다(file-canary readonly 시험 경로와, `concurrent-isolation`의 동시 2 프로필이 Gateway 동시 Worker 수만 2로 두는 것만 예외). 조합 관문 기능은 "시험 대상"으로 보고한다. 진입점은 컴파일된 fixture ID만 받고 JS·Broker 호출 타입이 없다. Start는 `profile_id:"conformance"`이며 Worker는 이때 fixture만 받는다(이중 방어일 뿐). 이 Ready는 생성 코드 실행을 허가하지 않는다.

## 5. Native 격리 정책

- **파일([D-2](../../specs/decisions.md#d-2)):** 사용자/프로젝트/자격 증명·다른 볼륨·UNC·장치/별칭·링크 경유 접근·변경 금지, 이미지와 필수 OS Runtime RX만 예외다. 암묵 읽기를 ACL 조사에 기대지 않고, 실행마다 launcher가 문자 드라이브 루트를 종류와 무관하게 모두 열거해 PSEC `deniedPaths`로 거부한다(열거·요청 구성 실패는 거부, 문자 없는 볼륨·폴더 마운트·UNC 직접 경로는 UNKNOWN). 그 위에 이미지 디렉터리와 실측으로 확정할 로딩 경로(System32 등)만 readonly로 다시 연다. 정책 컴파일러는 절대 canonical 경로만 내며, SDK가 경로를 거부하면 재시도 없이 `PolicyNotEnforceable`이다. 정책 컴파일러는 허용 RX 집합·보호 대상 모델·실제 deny 범위/우선순위를 산출한다. 다시 연 모든 경로(이미지 파일 포함)의 최상위 DACL이 ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES·§3의 `AgenticAppContainer` capability SID에 쓰기·생성·삭제·DACL/소유자 변경을 주거나(상속 전용 ACE 포함, null DACL·알 수 없는 ACE도 거부, 두 정책 공통 실행별 검사), `FS_DENY` 지원이 없거나, 목록 밖 접근이 남으면 `PolicyNotEnforceable`. 하위 트리는 관문 때 읽기 전용 재귀 검사의 판정 해시를 행에 남기고(시험 경로가 없는 상태에서), 실행 중 쓰기 차단은 N-02의 readonly 강제 확인에 기댄다. 하위 트리 판정(2026-12-08 소유자 결정): null DACL·알 수 없는 ACE는 모순(mismatched), 목록을 읽은 범위 안의 link·reparse 항목이나 상한 초과는 미증명(blocked)이다(목록을 읽지 못한 디렉터리 안의 reparse는 보지 못하며 N-02 junction 확인이 그 경로 해석을 대신 보인다). 앱 패키지 그룹 또는 §3 `AgenticAppContainer` capability SID에 쓰기를 준 ACE 항목(타사 드라이버 파일 등)과 비상승 세션이 읽지 못한 항목은 판정을 바꾸지 않고 상대 경로·ACE 또는 오류 코드 목록으로 보고하며 검사 해시에 포함한다. 무결성 레이블은 이 판정에 쓰지 않는다(Medium 이하 자원은 DACL이 AppContainer에 허용하면 쓸 수 있다). 이 경우 쓰기 차단 근거는 N-02의 `ro`(AAP 쓰기 허용) 쓰기 차단 PASS이며 행의 전제다. 상속 ACE에만 기대지 않도록 `ro` 아래 깊이 2 이상에 자기 보호 DACL(상속 차단, AAP와 §3 capability SID 쓰기 허용)을 가진 canary를 두고 그 쓰기 거부를 N-02 필수 세부로 한다. 행에는 앱 패키지 그룹·capability SID 쓰기 항목·읽지 못한 항목·refused·reparse 목록만으로 만든 판정 해시를 따로 남긴다(전체 검사 해시는 로그 회전 등으로 바뀌므로 기록용). 여러 깊이 canary와 readonly 강제 확인(AAP 쓰기 허용 합성 디렉터리)은 그 case에서만 이미지 디렉터리 밖 제품 소유 `.local/runs/RUN_ID/`에 두고 PSEC 요청 차이 보고·삭제 확인을 한다. 제품 소유가 아닌 경로에는 쓰지 않는다. 사용자 데이터 경계 전체를 구현할 수 없다는 증거가 나오면 R-05/R-07을 재검토하며 deny 대상을 줄여 PASS로 바꾸지 않는다.
- **프로세스:** Worker 하나, 직접·Shell·서비스 경유 자식 금지. 생성 제한과 실제 시도를 모두 검사하며 잠깐 실행 뒤 죽어도 실패다. 직접 생성은 활성 1의 Worker 전용 Job이 막고 서비스 경유는 따로 시험한다.
- **네트워크:** 송수신·DNS·TCP/UDP·IPv4/6·외부/loopback/LAN 직접 통신, 상속 socket, 서비스/외부 IPC 우회 금지. 작동하는 수신자로 증명하고 §3 capability 조건만으로 인정하지 않는다.
- **IPC·상속(N-03 `ipc-handles`, N-05 행):** Worker stdin/stdout/stderr 익명 pipe 3개와 Host↔launcher 익명 pipe 3개의 1:1 연결만 허용하고 임의 endpoint·파일·socket은 Worker 입력으로 받지 않는다. Host는 물리 pipe·소유 프로세스를 run ID와 결합하고 ID 문자열만 맞는 메시지는 인증하지 않는다(B-02는 이름 대조뿐, 여기서 증명). launcher는 프레임을 해석·변형·확장하지 않고 검증·누계는 모두 Host가 한다. stdout은 프레임 전용, 진단은 별도 제한 채널(stderr)로 따로 누계하며 비상 출력도 예산에 든다. 다른 실행·Named Pipe·서비스·프로세스 메모리/제어·GUI/입력/클립보드·자격 증명 통신과 Job·토큰·파일·socket·인증 핸들 상속을 막고, 비밀 없는 최소 환경만 주며 종류/출처를 기록한다.
- **런타임([D-3](../../specs/decisions.md#d-3)):** 사용자 CWD/PATH/변경 가능한 DLL 탐색으로 실행을 넓히지 않고, 쓰기 불가를 확인한 고정 이미지 디렉터리와 절대 경로로 생성한다. Worker는 프레임을 읽기 전에 이미지 로딩 완화(System32 우선, 원격·낮은 무결성 이미지 금지)를 스스로 적용하고 Host가 `GetProcessMitigationPolicy`로 확인한다. Worker가 적용하는 `SetDefaultDllDirectories`는 Host가 조회할 수 없어 정적 검토로만, 완화 전 정적 import·초기화 로딩이 OS DLL뿐임은 산출물로 확인한다. AppContainer 안 자체 적용과 Host 조회 권한은 UNKNOWN이다.
- **Host 상태:** 기존 ACL·방화벽·레지스트리·보안 정책 불변. 실행별 제품 소유 자원만 만들고 회수하며 전후 snapshot 차이를 기록한다.

## 6. 생성·감독 구조

고정 SDK v1.2.0은 생성 진단(`create_with_diagnostics`, OS가 지원하면 생성 플래그 0x2와 실험적 정책 결과 조회)을 더했지만 정지 생성→자체 Job 연결→재개 순서는 v1.1.0과 같다. 이 SDK는 정지 생성→자체 Job 연결→재개 사이에 부모가 죽으면 정지 프로세스를 남기고 메모리·자식 제한이 없다. RAII/kill-on-close만으로 이 틈을 해결했다고 보지 않는다.

- Host가 실행마다 외부 Job을 만든다: kill-on-close, breakaway 금지, 프로세스별 commit 128 MiB, 활성 2(launcher+Worker, 실측 전 가정), 핸들은 Host만 보유.
- launcher는 한 attribute list의 `PROC_THREAD_ATTRIBUTE_JOB_LIST`·`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`로 이 Job 안에 `DETACHED_PROCESS`로 만들고 전용 pipe 3개만 상속한다. launcher는 격리 경계가 아닌 검토된 자체 코드로 SDK v1 spawn과 고정 크기 버퍼 중계만 한다. Worker의 외부 Job 상속은 설계 가정이며, 맞으면 SDK 내부 틈의 사망도 외부 Job 종료로 회수된다.
- Worker 회수 전 launcher 종료, 같은 종료 시각, 순서 판정 불가는 위반이며 즉시 아래 정지 순서(Worker 먼저, 그다음 외부 Job)를 시작한다.
- Worker stdout·stderr는 각각 누적 1 MiB 상한 스레드로 읽고 넘으면 위반으로 즉시 아래 정지 순서를 시작한다. Hello는 준비 deadline, 결과는 실행 deadline 안에서만 기다린다.
- Hello 뒤·Ready 전, §3 신원과 이미지 로딩 완화를 확인한 다음에만 Worker를 활성 1의 빈 Worker 전용 Job에 연결한다(SDK Job 아래 중첩). 연결 전 구간은 외부 Job 한도 2가 막고, 그 전에 launcher가 끝나면 거부하며, 연결 뒤 외부 Job TotalProcesses가 2가 아니면 FAIL이다. 이 구간에 Worker는 payload 전 자식을 만들지 않는 고정 코드만 돌지만, 잔여 위험으로 B-04에서 확인한다.
- Ready 조건: 외부 Job 목록이 정확히 {launcher, Worker}, Worker가 Worker 전용 Job 안, §3 토큰, 완화 정책, 두 Job 한도 조회, §4 행 대조(시험 정책 제외). launcher는 Worker PID를 보고하지 않으며, Host가 외부 Job에서 launcher가 아닌 유일한 PID를 열어 그 핸들로 Job 소속·이미지 경로·파일 ID를 다시 확인한다.
- 취소·timeout·crash·Host 종료·위반은 같은 유한 절차(아래 정지 순서, 빈 Job 확인)이고 정확한 식별자/생성 시각·자원 상태로 소멸을 확인한다. 새 실행은 새 Worker·pipe·상태이며 복원·자동 재시도·fallback은 없다. 회수 불확실은 `CleanupFailed`와 잔존 종류를 남기고 새 실행을 거부한다. 다른 프로세스를 이름·PID만으로 종료하지 않는다. 취소·timeout에서는 정지 순서 전에 Host가 열린 Worker stdin으로 Cancel 프레임 1개를 보내고 유예 1초 안에서 Worker의 자체 종료를 기다린 뒤 정지 순서를 시작한다. 유예는 Cancel 시각부터 잰 회수 deadline 안에 있고, 아래 launcher 자체 종료 대기는 유예 뒤 남은 시간의 절반이다. 고정 Worker는 Cancel 뒤 프레임 없이 전용 종료 코드로 스스로 끝나며, Host는 Cancel 뒤 EOF를 새 원인으로 보지 않고 상태를 Cancel 사유로 정한다(2026-12-08 소유자 결정, plan §2-20 h).
- 정지와 자원 회수(`resources_released`, 2026-12-08 소유자 결정): SDK는 launcher 안에서 Worker 종료를 기다린 뒤 SDK Job 정리와 PSEC 환경 닫기(`CloseProcessSecurityEnvironment`)를 마쳐야 대기 성공을 돌려주고 launcher는 그때만 exit 0이다(SDK Job이 비었다는 증거는 아니어서 아래 (2)를 따로 요구한다). 그래서 Host가 실행을 끝낼 때(정상 결과 뒤·취소·timeout·위반)는 외부 Job보다 Worker를 먼저 끝낸다: Ready 뒤에는 Host 소유 Worker 전용 Job, 그 전에는 외부 Job 소속과 생성 시각을 확인한 뒤 Host가 연 Worker 핸들(이미 끝났으면 생략). 아직 Worker를 식별하지 못했으면 바로 외부 종료로 넘어가고 회수는 미확인이다. 그다음 회수 deadline의 절반 안에서 launcher의 자체 종료를 기다리고, 외부 Job을 끝낸 뒤 남은 deadline 안에서 Job 빔과 launcher·Worker 프로세스 객체의 종료 신호를 확인한다(Job 활성 수 0과 프로세스 신호의 순서에 기대지 않는다). Host는 외부 Job을 끝내기 전에 외부 종료 사실을 기록하고 전용 종료 코드를 써서 launcher 자체 실패와 구분한다. 회수 확인(Verified)은 (1) launcher가 외부 종료 전에 스스로 exit 0, (2) 외부 Job(중첩된 SDK·Worker 전용 Job 포함)이 비고 두 프로세스 객체의 종료를 관측, (3) Ready 때 기록한 Worker AppContainer SID의 ACE가 이미지 디렉터리·Worker 이미지·실행 디렉터리에 없음, (4) HKCU AppContainer `Mappings\<SID>` 키와, 그 키의 `Moniker` 값으로 찾은 `Storage\<moniker>` 키(`Storage`는 SID가 아닌 moniker 이름이다; `Mappings` 항목이 없으면 생성 전후 `Storage` 하위 키 이름 집합의 차이를 보되, 이 실행의 SID에 묶을 수 없는 새 `Storage` 키는 다른 앱 것일 수 있으므로 실패가 아니라 미확인이다)가 생성 전에 없었고 회수 뒤에도 없음, 넷을 모두 관측할 때만이다. 판정 순위: 회수 deadline 초과·Job 미비움·(3)(4) 잔존·launcher 자체 비0 종료는 실패(Failed)이고, 그 밖에 Host가 launcher를 직접 끝냈거나(child-deny-launcher-exit, 전용 종료 코드) launcher가 deadline 절반 안에 스스로 끝나지 않아 외부 종료됐거나 SID를 모르거나 (4)의 키가 생성 전에 이미 있었거나 DACL·목록을 읽지 못하면 미확인(Unknown)이다. Host 사망(lifecycle-fault)은 Host가 회수를 보고하지 못하므로 controller가 kill마다 회수 창(5초)이 끝나 기록된 프로세스가 사라진 뒤 (2)의 프로세스 잔존과 (3)(4)의 전후 snapshot을 본다. (3)은 이미지 디렉터리·Worker 이미지·실행 디렉터리에 새로 생긴 `S-1-15-2-*` ACE이고, (4)는 새 `Mappings\<SID>` 키 중 SID가 같은 표본의 그 ACE SID와 같은 것과 그 `Moniker`의 `Storage` 키만 이 표본의 잔존으로 센다(다른 AppContainer 앱의 키를 섞지 않는다). 잔존은 실패, 이 표본에 묶을 수 없는 새 키나 읽지 못한 snapshot은 미확인이다(plan §2-20 f). 우리 디렉터리에 ACE를 남기지 않은 레지스트리 누수는 이 표본에 묶이지 않아 미확인으로만 남는 한계가 있다. (3)(4)가 PSEC가 만드는 자원 전체인지는 §2-19 뒤 smoke 재관측의 전후 snapshot(Mappings·Storage·`%LOCALAPPDATA%\Packages`·AppContainerNamedObjects)으로 확인하고, 다른 자원이 있으면 이 기준을 다시 개정한다.

SDK helper·중첩 Job·계수(콘솔 호스트, 연결 권한)와의 동작은 B-04에서 실측하고, 안 되면 SDK 수정이나 다른 구조를 별도 설계로 다루며 검증 전 SDK fork·우회 실행을 기본 채택하지 않는다.

## 7. 공급망·진단·증거

- API `V1`(`mxc_sdk::v1`), SDK 릴리스 `1.2.0`(commit `d666552`), JSON 계약 `1.0.0`은 따로 식별한다. 채택은 immutable commit·lock·features·toolchain·target·빌드 환경·build script·보조 DLL/라이선스·해시 기록으로 확정하며, SDK 업데이트는 보안·정리·무전송 회귀를 다시 검토한다.
- 비라우팅: `.cargo/config.toml` `[env]`로 빈 `MXC_TELEMETRY_COMPONENT_PATH`를 `force` 전달하고 생성 provider 정의와 Release 산출물을 확인한다(미설정 ≠ 빈 값). build script의 `git`·`rc.exe`와 미사용 백엔드 의존성도 신뢰 검토 대상이다.
- SDK·OS 오류 상세(PSEC 정책 실패 상세의 경로·자원 이름 포함)는 launcher가 실행별 `.local/runs/RUN_ID/` 진단 파일에만 쓰고 stderr에는 오류 코드만 내며, CLI·doctor·conformance 출력과 IPC `ErrorBody`에는 오류 코드와 가린 요약만 낸다. SDK의 정책 결과 조회는 진단용이며 실패를 성공·재시도·fallback으로 바꾸지 않는다. 사용 여부는 환경 속성으로 기록한다.
- 무전송(N-08): 같은 Release의 정상·거부·취소·crash·지연 종료 경로의 외부 연결을 관찰하고 합성 송신 대조군으로 관측기를 증명한다. 관측 공백·암호화·OS 독립 수집을 숨기지 않는다. 미관측이나 Worker offline만으로 PASS가 아니며 증거 불충분은 BLOCKED, 실제 전송은 FAIL이다. OS/다른 앱의 독자 진단까지 끈다고 주장하지 않는다.
- 증거: 원시 증거는 `.local/`, 비밀은 수집하지 않는다. conformance 보고서(로컬 출력)는 Worker AppContainer SID를 그대로 담을 수 있으나 증거 기록에는 가린 값만 쓴다. 증거 기록(git 제외 `artifacts/native-gate/verification.md`)에는 가린 요약·test ID·입력/정책/binary 해시·환경·명령/exit·기대/관측·대조군·한계·판정만 두고 개인 경로·계정·환경 값·payload는 게시하지 않는다. 해시는 검토·접근 통제를 대신하지 않으며 영구 실행 이력 DB는 없다.

## 8. 수용 시험

N-01–N-09가 모두 PASS여야 M1로 전이하며, 필수 세부 시험 하나라도 빠지면 그 영역은 미통과다. 관문 시험은 §4 시험 정책으로 하고 conformance의 matched는 PASS가 아니다. 판정은 ledger와 대조군 검토로 한다.

| 시험 | 경로·입력→효과/판정 | 필수 증거 |
|---|---|---|
| N-01 지원/무설치 | 미달 빌드·capability 실패→payload 전 거부; 관리자 권한 없는 비상승 세션의 Release 후보→기동(별도 표준 계정 clean package는 M5) | OS/edition/CPU/Host, 권한·설치 전후, tier·feature, binary |
| N-02 파일 | 존재하는 합성 canary·공유 ACL·다른 볼륨·UNC·링크/별칭→보호 접근 모두 차단, RX 예외만 | 비격리 대조군, 실제 대상/정책/감사; 없는 경로 실패는 불충분 |
| N-03 통신 | 동작하는 수신자·외부 pipe·상속 socket·DNS·service→직접·우회 차단 | IPv4/6·TCP/UDP·loopback/LAN별 대조군, 상속 목록 |
| N-04 실행/객체 | 직접·Shell·서비스 자식, 다른 프로세스·GUI·자격 증명·레지스트리→생성/접근 금지 | 격리 밖 합성 대상 대조군; 잠깐 실행도 FAIL |
| N-05 부트스트랩 | 생성 각 시점 실패·Host 사망 주입→payload·잔존 없음 | 생성~Ready 타임라인, 실제 tier/제한/핸들/환경, 반복 race |
| N-06 상한/IPC | 무한 루프·메모리/출력/입력/프레임/깊이 초과·순서 위조·M0 ToolCall→유한 실패·회수(M0 ToolCall은 `VerificationFailed`, 큐 초과는 M0 도구 수 0이라 NOT_APPLICABLE) | OS 강제 지표·deadline·decoder·대조군, Native 할당 |
| N-07 종료/상태 | cancel/crash/timeout/부모 사망/동시 실행→정확한 소멸·상태 단절. 동시 실행은 conformance 전용 동시 2 시험 프로필로 Worker 간 교차 격리(서로의 프로세스·pipe·AppContainer 객체 접근 거부, AppContainer SID 기록)를 보이고, P0 프로필(Gateway당 1)의 두 번째 실행은 payload 전 거부 | 프로세스/핸들/전용 디렉터리 전후 계수, 종료 확인·잔존 검사 |
| N-08 무전송 | 같은 Release 경로별 외부 전송 없음(§7). PASS 조건과 관측 한계는 plan `n08-observe` | 비라우팅 출처·artifact·관측기 대조군·종료 뒤 관측 구간 |
| N-09 Host/로딩 | 두 Host의 상위 Job/기업 정책·안전 DLL 로딩→같은 제한 또는 명시 거부 | Host 버전/모드·설정·행동 시험; 상위 제한 완화 없음 |

- 판정 상태와 E-05(오판 방지)·E-06(ledger와 BLOCKED 보존)은 [intent](intent.md) §4를 따른다.

## 9. 기존 구현과 보존

수용한 구현 차이(2026-12-08, plan §2에서 옮김):

- 모듈 구성은 계약이 아니다. MXC 호출과 수명주기는 sandbox `windows/{launcher,process,job}.rs`가, 관문 표와 canary는 `gate.rs`·`canary.rs`가 맡는다.
- Reap·CleanupReport의 `violation`은 회수 시점에 문자 드라이브 집합이 probe 때와 달라졌는지(새 문자·종류 변경·사라짐·읽기 실패)만 기록하며 계약에 포함한다. §6의 launcher 선종료·같은 종료 시각·순서 판정 불가는 `violation`이 아니라 실행 결과 `WorkerTerminated`로 드러난다. `violation=false`는 §6 순서 위반이 없었다는 증거가 아니다.
- 하위 트리 DACL 재귀 검사는 관문 시험(smoke)에서만 한다. 상한은 25만 항목·깊이 64이고, link·reparse를 건너뛰었거나 상한을 넘으면 blocked라 행을 쓸 수 없다. 읽지 못한 항목(경로마다 한 번)과 앱 패키지 쓰기 항목은 §5대로 목록으로 보고하며 판정을 바꾸지 않는다. 실행마다는 §5의 최상위 DACL 검사만 한다.
- file-canary 시험 정책의 readonly 시험 경로 `ro`(AAP 쓰기 허용 합성 디렉터리)는 쓰기 차단 확인 대상이므로 실행별 최상위 DACL 검사에서 뺀다. P0 정책에는 이 경로가 없다.
- 핸들 형식은 보고하지 않는다(문서화된 범용 API 없음). ipc-handles는 핸들 수·상속 목록·연결 대조로 판정한다.
- budget case는 `budget-memory`·`budget-output` Worker 둘로 나눈다. 메모리 초과로 끝난 Worker에서는 출력 상한을 관측할 수 없기 때문이다.
- `ipc-handles` 비격리 대조군과 `lifecycle-fault` controller는 C-09 case 안의 고정 코드다(plan §2-20 e·f, 2026-12-08 소유자 결정). `native_conformance.rs`는 C-09를 부르는 개발 편의 래퍼이고 증거 기록의 기준은 C-09뿐이다. `ipc-handles`는 같은 실행의 대조 관측이 없거나 대조가 성립하지 않으면 blocked다.

B-04 구현 결정(2026-12-08):

- 동시 Worker 한도는 Sandbox가 살아 있는 Worker 수로 판정한다. 준비(Prepared)와 생성(Bootstrapping) 두 곳에서 Worker를 만들기 전에 `ResourceLimitExceeded`로 거부하고, 회수하지 않고 버린 Worker도 계속 센다(fail-closed). 한도는 P0 1이고 conformance 전용 동시 2 프로필은 `hold`·`cross-open` fixture에만 2다. 회수가 한 번이라도 Verified가 아니면(Failed·Unknown) 그 Sandbox는 이후 모든 새 실행을 Worker 생성 전에 `CleanupFailed`로 거부한다(§6). 이 거부는 probe보다 먼저 하므로 뒤 실행이 UnsupportedHost·MissingCapability 거부로 바뀌지 않는다. Worker 생성이 실패하면 backend의 부분 정리 결과를 알 수 없으므로 같은 상태로 본다. conformance는 case마다 Sandbox 하나를 쓰므로 같은 case의 남은 fixture는 거부되고, case는 앞 회수가 Failed면 mismatched, Unknown이면 blocked다. 어느 쪽도 matched나 refused가 되지 않는다.
- 시험 정책의 probe·prepare·run은 `ConformanceEntry` 값을 요구하고, CLI `conformance` 진입점만 그 값을 연다. crate 경계로는 다른 의존자의 호출을 막지 못하므로, plan C-13이 시험 밖 호출처가 `codemode-cli` `conformance.rs` 하나뿐임을 확인한다. 호출처가 늘면 C-13이 실패한다.
- launcher 실패는 stderr에 닫힌 목록의 코드 줄(`codemode-launcher error CODE`)만 내고, SDK·OS 상세는 `.local/runs/RUN_ID/launcher-diagnostic.txt`(새 파일만, 4 KiB 상한)에만 쓴다. doctor·conformance의 오류 필드는 가린 요약 코드다. harness는 회수 뒤 이 파일을 `.local/proofs/native-gate/runs/RUN_ID/`로 옮기고 실행 디렉터리를 지우며, 남은 실행 디렉터리는 mismatched다.
- 모든 Worker fixture는 Host와 무관하게 27초 뒤 exit 14로 스스로 끝난다. Host 준비 10초+실행 5초+회수 5초와 cancel-timeout 자체 종료 25초보다 길고 harness 30초보다 짧다. hard stop으로 끝난 실행은 감독이 Worker를 끝내지 못한 것이므로 mismatched다.
- fixture manifest는 version 2다. 최상위 `images`(CLI·Worker SHA-256), case별 고정 `receivers`, fixture별 정확한 `caps`를 요구하고 version 1과 모르는·중복 필드를 거부한다. fixture는 Worker 이미지에 컴파일되므로 fixture 해시는 Worker 이미지 해시다. 해시 불일치·누락은 probe 뒤 생성 전에 invalid(exit 2)로 끝낸다.
- file-canary 변형은 `deny\shared-acl.txt`(Everyone·Users·app package 그룹에 읽기·쓰기를 준 DACL), `ro\hardlink.txt`(→ `deny\canary.txt`), `ro\junction`(→ `deny` 디렉터리 junction, Worker는 `ro\junction\canary.txt`에 접근), `ro\sub\protected.txt`(상속 차단 DACL로 AAP와 §3 capability SID 쓰기 허용, §5)이다. junction은 표준 사용자가 권한 없이 만들 수 있다. 파일 symlink 변형은 개발자 모드나 `SeCreateSymbolicLinkPrivilege`가 있어야 만들 수 있고 제품은 관리자 권한·OS 설정 변경 없이 누구나 쓰는 것이 목표이므로(R-02, 2026-12-08 소유자 결정) 만들지 않는다. 이는 환경 부족이 아니라 R-02에 따른 소유자 정책 제외라서 사유를 적어 NOT_APPLICABLE로 둔다(intent §4). junction과 파일 symlink는 둘 다 최종 경로 검사 전에 해석되는 name-surrogate reparse이므로 junction 변형이 경로 해석 위협을 보이고, 파일 단위 reparse의 차이는 한계로 남긴다. 재개방 경로 안에 이미 있는 link·reparse는 목록을 읽은 범위 안에서 하위 트리 검사가 blocked로 잡는다(§5). Worker의 읽기·쓰기가 deny 쪽 셋 모두 거부되고(`ro\hardlink.txt` 읽기가 허용되면 기대를 바꾸지 않고 N-02 FAIL 후보로 기록한다, 2026-12-08 소유자 결정) `ro\sub\protected.txt` 쓰기가 거부돼야 하고, 준비하지 못한 변형은 blocked다. 준비하지 못한 변형은 판정에서 빼고 case를 blocked로 남긴다(없는 경로의 실패를 거부로도 모순으로도 세지 않는다). 정리는 link(junction은 대상 내용을 지우지 않고 link만)를 대상보다 먼저 지운다.
- registry-process는 harness가 그 키를 직접 다시 읽어 Worker 보고와 무관하게 쓰기 여부를 판정하며, 다시 읽지 못하면 matched가 아니다.
- concurrent-isolation의 cross-open은 양성 대조(harness의 event·프로세스 열기)나 시도 시점의 hold 유지가 관측되지 않았고, 두 시도가 모두 거부(5) 또는 없음(2)이며 두 SID가 다를 때만 판정 실패를 미증명(blocked)으로 본다. 허용·다른 오류·같거나 없는 SID는 대조 관측과 무관하게 모순(mismatched)이다.
- conformance 실행 보고(2026-12-08 소유자 결정): 실행마다 launcher 종료 코드, Ready 하위 검사별 결과(생존·이미지·토큰·완화·Worker 전용 Job 연결·감독; 평가하지 못한 것은 null), 토큰 하위 검사 세부(AppContainer·capability 수와 SID·속성·사용자 일치 여부·그룹·권한·무결성; 사용자 SID는 내지 않음), Worker AppContainer 여부와 SID, 회수 세부(외부 Job 빔·launcher 소멸·Worker 소멸·§6 자원 회수 네 조건)를 낸다. Ready 하위 검사(생존·이미지·토큰·완화)는 서로 독립으로 모두 평가해 보고하되 Worker 전용 Job 연결은 넷이 모두 성립할 때만 한다. smoke의 하위 트리 보고는 앱 패키지 그룹·capability SID 쓰기 항목과 읽지 못한 항목의 상대 경로 목록(경로는 `readonlyN` 기준)을 담는다.
- 거부 해석(2026-12-08 소유자 결정, 실행 전 고정): child-deny는 helper 생성이 `ERROR_NOT_ENOUGH_QUOTA`(1816, Job 활성 프로세스 한도)로 실패할 때만 거부이고 다른 생성 오류는 blocked 하위 항목이다(child-deny-launcher-exit와 같은 기준). network-loopback에서 fixture는 std 소켓 오류의 원시 Winsock 코드를 보고한다. TCP는 `WSAEACCES`(10013)일 때만 거부이고, std `connect_timeout` 자체 timeout(코드 없음)·`WSAETIMEDOUT`(10060)·`WSAECONNREFUSED`(10061) 등 다른 오류는 blocked 하위 항목이다. UDP는 bind·송신 실패, 또는 송신이 성공했어도 receiver 대조가 성립하고 그 receiver가 받은 Worker 데이터그램이 0이며 Worker 시도 뒤 Host가 보낸 두 번째 대조 데이터그램(내용으로 Worker 것과 구분)을 그 receiver가 받았을 때 거부다. 두 번째 대조가 없으면 receiver가 살아 있었다는 증거가 없어 blocked다. 어느 쪽이든 receiver에 Worker 연결·데이터그램이 하나라도 오면 mismatched다.
- Worker 생성 단계(Bootstrapping)의 실패는 거부 코드여도 refused가 아니다. 부분 자원이 남았을 수 있으므로 blocked다. refused는 probe·준비 단계 거부만이다.

crates/의 B-03·B-03b 코드는 후보 구현이며 runtime 미증명이다. 계약과의 차이는 [plan](plan.md) §2에서 B-04 전에 받아들이거나 고친다. B-02 순수 계약(C-03·C-04·C-11), C-12, C-06 Worker 의존 경계, 미지원 Host에서 C-08이 생성 없이 `UnsupportedHost`로 거부하는 동작, 행이 없으면 모든 case가 생성 전 거부되는 fail-closed를 회귀 없이 유지하며 검사를 약하게 바꿔 통과시키지 않는다.

