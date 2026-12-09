# native-gate 요구사항과 범위

승인됨(build 단계): 감사 16 승인 `2e40391`(§2-22까지), §2-23–§2-29 i(§2-26 c로 고친 §2-25 b, §2-27 a로 고친 §2-23 b·h(1) 순서 문구, §2-28이 고친 §2-22 b·§2-23 f 문구, §2-29 g·h·i가 고친 §2-29 b·c 문구 포함) 승인(change.json, §2-27은 `7cb4d5d`, §2-28은 `b6e4153`, §2-29는 `b3fab06`, g는 `5133c2f`, h는 `d19bc78`, i는 `d284969`). 2026-12-09 소유자 결정(intent §5)을 반영한 마감 개정 plan §2-30은 감사 28 뒤 승인(change.json, `f341108`).

- 기준일 2026-12-08. 상세 계약은 [spec](spec.md), 파일·명령·순서는 [plan](plan.md), 진행 상태는 git 제외 `.work/devflow/native-gate.md`, 검토된 가린 검증 요약은 git 제외 증거 기록 `artifacts/native-gate/verification.md`이 소유한다.
- 선행 ID [local-codemode-foundation](../local-codemode-foundation/intent.md)은 B-03b까지로 닫는다. 그 요구 R-01–R-16과 이후 단계 M1–M5는 그 문서에 남고, 이 ID는 Native 관문 부분만 넘겨받는다. 결정 요약은 [decisions](../../specs/decisions.md), IPC 계약은 [ipc-protocol](../../specs/ipc-protocol.md), Rust 규칙은 [workspace](../../specs/workspace.md)다.

## 1. 목표

foundation의 B-04·B-05·B-06, 곧 Windows MXC Native PSEC 관문을 이 ID에서 끝낸다.

- B-04: 업데이트한 현재 PC에서 검토된 고정 자체 Worker의 유한 합성 검사로 N-01–N-07을 시험한다. C-05 Release, C-08 doctor, C-09 conformance case를 실제로 실행한다.
- B-05: 같은 Release로 N-08(진단 무전송)과 N-09(Host 중첩·안전 DLL 로딩)를 시험한다.
- B-06: N-01–N-09 결과를 정산하고, 같은 키로 모두 PASS이고 독립 검토를 마쳤을 때만 사용자 승인을 받아 관문 인정표 행을 쓴다. 남은 BLOCKED가 있으면 Native PoC 부분 결과로 멈추고 전이를 정한다.

B-04 전 조건은 사용자 조작이다: 하한 이상 Windows Update와 관리자 권한 없는 비상승 세션(§5 결정). 작업자가 조건을 읽기 전용으로 재확인해 증거 기록에 남긴 뒤 B-04를 시작한다. foundation의 R-01·R-03·R-06·R-08–R-11·R-16은 이 ID 범위 밖이다.

출발점은 crates/에 있는 B-03·B-03b 구현이다: probe·doctor, 외부 Job·launcher·Worker 전용 Job, Worker 이미지 로딩 완화, Worker 프로토콜 루프·fixture, conformance와 시험 정책, 관문 인정표 loader, 이미지 잠금·대조, ipc-handles·lifecycle-fault·child-deny-launcher-exit·readonly 시험 경로. 착수 때는 모두 컴파일과 순수 검사만 거쳤다(2026-12-08 B-04 smoke가 첫 Native 실행이다).

## 2. 영향

- 바뀌는 것: sandbox Windows 모듈, Worker fixture, CLI doctor/conformance와 그 테스트, git 제외 `.local/`의 manifest·증거·관문 인정표, 이 ID의 증거 기록. 계약 차이 정리와 B-04 실측 결과에 따른 수정이 있을 수 있다.
- 바뀌지 않는 것: protocol의 IPC v1 계약(B-02 PASS)과 Worker의 의존 경계. 공개 Gateway·run_code·MCP 경로는 만들지 않는다.
- 사용자에게: 행이 생기기 전까지 P0 Ready는 언제나 거부된다(의도한 fail-closed). 관문이 모두 통과해도 생성 코드 실행이나 M1 착수를 자동 허가하지 않는다.
- PC 상태: OS 업데이트·관리자 터미널은 사용자만 한다. 작업자와 제품은 ACL·방화벽·레지스트리·보안 정책·전역 설정을 바꾸지 않고 실행별 제품 소유 자원만 만들고 회수한다.

## 3. 넘겨받는 요구와 관문

| 요구 | Native 부분(foundation 요구를 줄이지 않는다) | 관문 |
|---|---|---|
| R-02 | 별도 Sandbox·VM·상주 서비스·관리자 권한 없이 동작하고 기존 Host 보안 설정을 바꾸지 않음, 비상승 세션의 동일 후보로 검증. 깨끗한 표준 사용자 환경 검증은 foundation R-02대로 유지하되 M5 배포 후보 검증에서 한다(§5) | N-01, N-07 |
| R-04 | 하한 24H2 `26100.9278`, 25H2 `26200.9278`, 26H2 `26300.9550`; 릴리스·빌드 규칙으로 판정하고 에디션은 실측 속성으로 기록(현재 실측: Professional 26H2); 한 PC 성공을 다른 릴리스·빌드로 전이하지 않음 | N-01, N-09 |
| R-05 | MXC Native PSEC 단독, 사용한 SDK와 실제 계층 확인, LPAC·AppContainer·비격리·관리자 전환 fallback 없음, 필수 기능·정책·제한을 적용·확인할 수 없으면 payload 전 거부 | N-01, N-02, N-05 |
| R-07 | One-shot, Shell·직접·서비스 경유 자식 금지(Shell·서비스 경유 자식·UI·자격 증명은 철회돼 검증하지 않은 이름 붙은 항목, [계약 §8](../../specs/native-gate.md#8-남은-위험과-철회-항목)), 직접 네트워크 전면 차단(AppContainer가 닿는 OS 서비스를 거친 요청은 이름 붙은 남은 위험, [계약 §8](../../specs/native-gate.md#8-남은-위험과-철회-항목)), 전용 IPC만, 파일·볼륨·UNC·링크·암묵 ACL·상속 socket·외부 IPC·다른 프로세스·UI·자격 증명 차단, 이미지·OS Runtime 최소 RX만 예외, 빈 허용 목록·알려진 비밀 파일 몇 개 차단만으로 통과 불가, 강제·판정 불가면 거부 | N-02–N-07 |
| R-12 | 입력·출력·시간·OS 프로세스 메모리 상한을 실제 강제, payload 전 미전달, 지정 IPC 외 상속 차단, 취소·timeout·crash·생성 중 부모 사망 뒤 회수 | N-05–N-07 |
| R-13 | 제품·SDK·도우미의 진단 무전송을 동일 Release와 작동하는 관측 대조군으로 확인, 증명 불가면 PASS 아님 | N-08 |
| R-14 | SDK API·JSON 계약·커밋·feature·빌드 환경·toolchain·의존성·배포물 해시 고정, 같은 산출물로 검증 | N-01, N-08 |
| R-15 | 현재 PC의 검토된 고정 합성 검사, VM 없음, §4 한계 | 전 관문 |

## 4. 한계

- VM·Windows Sandbox·WSL2·MicroVM·LPAC 우회를 쓰지 않는다. 임의 생성 코드·비신뢰 타사 코드·실제 exploit·탈출 공격·무제한 고갈은 실행하지 않으며, 이 미실행은 한계로 남고 임의 탈출 안전성을 주장하지 않는다.
- E-01: 직접/전이 의존성과 build.rs·proc-macro·native helper는 정적 검토로 명시 신뢰한 것만 실행한다. 공식 출처·lock·`--offline`은 보장이 아니며, 불충분하면 빌드 BLOCKED, 업데이트·feature·빌드 환경 변경은 판단을 무효화한다.
- E-02: 첫 실측은 업데이트한 현재 x64 PC의 정확한 조합이다. 릴리스·edition·빌드·CPU·Host를 재확인하기 전 정상 Native 기동은 BLOCKED다. 현재 조합과 하한 충족 여부는 증거 기록이 소유한다. 순수 검사는 하한 아래에서도 할 수 있다.
- E-03: 임의 명령·이미지·경로·URL을 받는 범용 Native 실행기를 만들지 않는다. 실제 계정·비밀·무관한 프로세스·서비스·UI는 시험 대상이 아니다.
- E-04: 자기 canary·receiver·helper만 쓰고 자체 상한은 OS 제한보다 높되 PC에 무리 없는 유한값이다. 안전 상한·독립 관측/중단을 갖출 수 없는 시험은 BLOCKED다. 검증 중인 MXC/Job의 동작을 안전 전제로 삼지 않으며, fixture 자체 상한은 OS 강제 증거가 아니다.
- 판정 상태는 `PASS / FAIL / BLOCKED / NOT_RUN / NOT_APPLICABLE`이다. 정책상 제외만 NOT_APPLICABLE, 환경 부족은 BLOCKED(좁은 예외: 대상 파일 시스템에 있을 수 없는 (대상, 별칭 형식) 쌍만 Host가 잰 사실로 NOT_APPLICABLE이며, 어느 대상에서도 시험하지 못한 형식은 BLOCKED, plan §2-29 g), 실행 없는 source review는 `document_checked`이고, 같은 binary/환경/입력/조건의 증거만 재사용한다.
- E-05 오판 방지: OS 차단과 자체 상한 정지를 타임라인·OS 관측으로 구분한다. 자체 상한 정지, 제한 미초과 입력, 이미지·정책 읽기, 미시도 payload, 없는 대상·닫힌 receiver·관측 실패는 PASS가 아니며, 대조군 동작과 실제 시도가 관측되어야 한다.
- E-06 결과: 세부 범위를 ledger로 남기고 실행한 부분만 PASS/FAIL로 판정한다. 필수 세부가 아닌 소유자 수용 남은 위험(2026-12-09 소유자 결정, [계약 §4](../../specs/native-gate.md#4-기능-인정) 키 밖 한계, 이 목록뿐): (1) 미달 빌드의 Native 관측(N-01 "미달 빌드면 payload 전 거부" 세부는 C-04 경계 표와 Worker 전 `UnsupportedHost`를 내는 C-08로 판정), (2) 실제 SMB 파일 공유 UNC, (3) 실제 LAN 상대, (4) Spooler 경유 우회, (5) 관리자 권한이 필요한 sc 서비스 생성, (6) WDAC/AppLocker 정책이 켜진 상태의 동작. 에디션은 키가 아닌 기록 속성이다(2026-12-08 소유자 결정). 그 밖의 세부는 실행하지 않았으면 BLOCKED다([계약 §8](../../specs/native-gate.md#8-남은-위험과-철회-항목), plan §2-29). 철회돼 검증하지 않은 항목(N-04 in-process `ShellExecuteEx`, explorer Shell 경로, Task Scheduler, WMI `Win32_Process.Create`, GUI 창·메시지·`SendInput`, 클립보드, 자격 증명 관리자, DPAPI와 N-09 정책 지문, restricted·AppContainer Host 토큰 거부, Codex MXC 모드 `host-nested`)은 BLOCKED가 아니라 [계약 §8](../../specs/native-gate.md#8-남은-위험과-철회-항목)에 이름 붙은 미검증 항목이며 행에 넣지 않는다(plan §2-30 c). 실행 불가·관측 부족(안전한 IPv6/LAN/UNC 대조군, 관리자 권한 없는 외부 통신 관측, 생성 경쟁 독립 감독의 부재 포함)은 생략하지 않고 BLOCKED이며, 필수 세부 하나라도 미충족이면 Native 전체 미통과다. 임의 탈출 안전성은 주장하지 않는다.
- E-07: 관문을 모두 통과해도 현재 PC의 임의 생성 코드 실행, 실제 모델 생성 코드, 제3자 실행, 공개 배포는 범위 밖이다. 행이 있는 P0 Ready도 생성 코드 실행을 허가하지 않는다.
- 관리자 Host에서는 격리 밖 CLI·launcher가 관리자 권한으로 도는 위험이 남으며 제품은 이를 줄이지 않는다.
- 다른 OS, JS, Gateway/Broker, 실제 MCP, N-10–N-12, 장비 구매·새 계정·추가 Sandbox는 이 ID 밖이다.

## 5. 결정

- 2026-12-05 소유자 결정: foundation을 B-03b 뒤 닫고 B-04–B-06을 이 ID로 넘긴다. 범위·순서·관문은 바꾸지 않는다.
- 2026-12-08 소유자 결정: 26H2를 지원 릴리스에 추가한다. 하한 `26300.9550`은 이 제품이 쓰는 processcontainer(PSEC) 백엔드에 대해 고정 MXC SDK v1.2.0(`d666552`) `docs/backends/process-container/os-version-support.md`(v1.1.0과 같은 표)의 Process Isolation 값이며 26H2 GA 빌드 `26300.9457`보다 높다. Home/Pro 보안 지원은 2028-10-10까지다(Microsoft Lifecycle).
- 2026-12-08 소유자 결정: toolchain을 Rust 1.100.1로, MXC SDK를 v1.2.0(`d666552`)으로 올린다. SDK는 B-00b 기준 차이 신뢰 검토 뒤 적용하고 그 결과는 증거 기록에 둔다. v1.1.0 산출물의 Native 증거는 승계하지 않는다.
- [D-1](../../specs/decisions.md#d-1) Host 토큰: 구분 없이 허용하고 Worker 토큰을 실행마다 검사한다(spec §3).
- [D-2](../../specs/decisions.md#d-2) 파일 암묵 읽기: 문자 드라이브 루트 전체 deny와 최소 readonly 재개방, 재개방 경로 DACL 검사(spec §5).
- [D-3](../../specs/decisions.md#d-3) 이미지 로딩: Worker 자체 완화와 Host 확인(spec §5).
- [D-4](../../specs/decisions.md#d-4) 기능 인정: 조합 관문 행과 실행 시 대조, 행 키에 Host 실행 맥락 제외(spec §4).
- [D-5](../../specs/decisions.md#d-5)에서 이어지는 규칙: B-06에서 N-01–N-09 중 BLOCKED가 남으면 Broker 트랙 선행 여부를 UI 선택으로 다시 묻는다.
- 2026-12-08 소유자 결정(검증 환경): N-01·R-02의 "관리자 권한 없이 동작" 검증은 현재 계정의 비상승 세션(UAC 필터 토큰, 무결성 Medium)에서 하고 관문 행의 토큰 집합도 이 세션 값이다. 별도 표준 계정의 깨끗한 환경 검증은 foundation R-02의 배포 후보 검증(M5)으로 옮긴다.
- 2026-12-08 소유자 결정(에디션): MXC는 에디션을 보지 않으므로 지원 판정과 행 키에서 에디션을 빼고 실측 속성으로만 기록한다.
- 2026-12-08 소유자 결정(병렬): 세션 간 실행은 이미 병렬이다. 세션 안 동시 실행을 올리기 전에 N-07에서 동시 2 Worker의 교차 격리를 실측하고, 통과하면 후속 change에서 세션당 동시 상한 4의 프로필을 정의한다. 4/8/16 부하 측정은 기존대로 후속 단계다.
- 2026-12-08 소유자 결정(범용성): 제품은 관리자 권한이나 개발자 모드 같은 OS 설정 변경 없이 누구나 쓰는 것을 목표로 한다(R-02). 관문 행은 PC마다 쓰므로 conformance도 그런 설정을 전제로 삼지 않는다: N-02 파일 symlink 변형은 디렉터리 junction으로 바꾸고 symlink는 NOT_APPLICABLE이다. N-08 관측기는 관리자 도구 없이 Win32 API 100 ms 주기와 Job 새 프로세스 알림으로 관측한다.
- 2026-12-08 소유자 결정(첫 smoke 관측 뒤): Worker 토큰 허용 그룹에 Host 사용자 계정 도메인 `-513`(자동 primary group)만 더한다. System32 하위 트리의 앱 패키지 쓰기 항목과 비상승 세션이 읽지 못한 항목은 판정에 쓰지 않고 목록·해시로 행에 남기며, 쓰기 차단은 N-02 `ro` 확인 PASS를 전제로 한다. Host가 실행을 끝낼 때는 Worker를 먼저 끝내 launcher 안의 SDK 정리가 돌게 하고(외부 Job 종료는 대비책), 프로세스 종료 신호를 deadline 안에서 기다리며, `resources_released`는 spec §6 네 조건으로 판정한다.
- 2026-12-08 소유자 결정(capability): PSEC가 모든 Worker 토큰에 붙이는 `AgenticAppContainer` capability는 끌 수 없으므로, 이름에서 계산한 그 SID 1개(활성)만 허용하고 DACL 검사가 이 SID의 쓰기 권한을 앱 패키지 그룹과 같이 잡는다. 다른 capability는 계속 거부한다.
- 2026-12-08 소유자 결정(B-04 증거 전 정비): child-deny 거부는 helper 생성의 `ERROR_NOT_ENOUGH_QUOTA`(1816)만이고 다른 생성 오류는 blocked, 하위 트리 검사의 읽지 못한 항목 중복 제거(판정 해시가 바뀌므로 B-04 smoke 해시를 다시 잡는다), `Backend::send`·`deliver` 문서 주석, README와 문서 머리의 상태 갱신(plan §2-20).
- 2026-12-08 소유자 결정(대조군·controller): ipc-handles 비격리 대조군과 lifecycle-fault controller를 C-09 고정 case 안의 검토된 코드로 옮긴다. 대조 관측이 없는 ipc-handles는 blocked이고, controller는 Host kill마다 spec §6 (3)(4) snapshot을 구조화 결과로 낸다(plan §2-20, §3). 이 결정으로 열린 결정 "Host 사망 경로의 회수 판정 수단"을 닫는다: controller snapshot이 수단이고, 이 표본에 묶인 잔존은 spec §6 판정 순위와 R-12에 따라 Failed다.
- 2026-12-08 소유자 결정(실행 전 판정 해석): `ro\hardlink.txt` 읽기 허용은 N-02 FAIL 후보, UDP는 송신 실패 또는 Worker 시도 뒤 두 번째 대조 수신이 있고 Worker 수신 0이면 거부, TCP는 `WSAEACCES`(10013)만 거부이고 timeout·다른 오류는 blocked다(spec §9).
- 2026-12-08 소유자 결정(capability 권한 열거): B-05 전 관문 때 서비스·HKLM/HKCU 키 DACL(named pipe는 이름만)에서 `AgenticAppContainer` capability SID의 허용 ACE를 비상승·읽기 전용·유한 상한으로 열거해 목록·SHA-256을 보고한다. 일치는 자동 FAIL이 아니라 B-06에서 소유자가 판정하며 N-02/N-03을 대신하지 않는다(spec §3, plan §2-21).
- 2026-12-08 소유자 결정(Cancel 전달): Start 뒤 Worker stdin을 열어 두고 Host 취소·deadline에서 Cancel 프레임 1개를 보내는 전달을 §2-20·§2-21과 같은 코드 묶음으로 이 ID 안에서 구현한다. N-07 cancel은 Cancel 뒤 유예 안에 Worker가 전용 종료 코드로 스스로 끝난 것을 관측했을 때만 인정한다(spec §6, plan §2-20 h).
- 2026-12-08 소유자 결정(Host 사망 잔존): 정리·설계 방법은 잔존을 실제로 관측한 뒤 정하고, 그 전까지 잔존은 FAIL로 기록한다.
- 2026-12-09 소유자 결정(B-04 실행 안전): Verified가 아닌 회수는 소유자만 지우는 지속 잠금을 남기고 고아 자원은 보고만 한다. controller 사전 검사, `capability-grants` 루트별 예산·보고 가림, 일반 생성 프로세스의 Job 배정, `stop()` 기준 회수 deadline을 더한다. B-04 case는 정한 순서로 하나씩 하고 첫 잔존·비Verified 회수에서 멈추며, 공개 MXC 이슈의 예상 한계를 기록한다(plan §2-22, §4, §5).
- 2026-12-09 소유자 결정(B-04 관측 뒤): 이 빌드의 PSEC 격리는 DACL 기반이라 readonly 재개방이 앱 패키지 그룹·ALL RESTRICTED·capability SID에 이미 준 쓰기를 없애지 않고, 그 SID에 권한을 준 파일·named pipe에 Worker가 닿는다. N-02 `ro` 쓰기 차단 세부와 N-03/N-05 named pipe 세부는 어떤 시험도 약하게 하지 않고 FAIL 후보로 기록한다. 대응 개정(plan §2-23)을 둔다: 다시 연 경로 아래 쓰기 가능 항목은 모두 `deniedPaths`로 막고 못 막으면 거부한다(2026-12-08 결정의 "`ro` 확인 PASS 전제"를 대체), 제품 객체는 그 SID에 권한을 주지 않는다. `capability-grants` 루트별 키 상한은 200만 개로 올린다(시간 상한 불변).
- 2026-12-09 소유자 결정(Host 사망 잔존 정리): 첫 Host 사망 관측(`lifecycle-fault` 자식 Host 8개 kill)에서 AppContainer 프로필·ACE·NamedObjects 잔존은 없었고 실행 디렉터리마다 소유자 전용 `deny-list.txt`만 남았다. Host 시작 때 사용 중이 아니고 그 파일만 담으며 AppContainer·capability ACE와 reparse가 없는 실행 디렉터리만 지우고 보고하며, 그 밖의 것은 남겨 blocked로 보고한다(plan §2-24). 이 결정은 열린 결정 "Host 사망 잔존 정리"를 이 관측 잔존에 한해 닫는다. AppContainer 잔존이 나오면 그 정리는 여전히 소유자 결정이다.
- 2026-12-09 소유자 결정(B-06 판정): N-02 `ro` FAIL 세부는 같은 키의 deny 보완 하위 항목 PASS와 P0의 고정 재개방 집합 밖 `readonlyPaths` 미사용을 조건으로 행과 공존하고, N-03/N-05 OS·타사 named pipe FAIL 세부는 명시 문서화한 남은 위험으로 받아들이되 제품 객체 세부는 필수로 남는다. 두 세부 모두 ledger에는 FAIL이 남는다(spec §4 좁은 예외). `child-deny-launcher-exit`는 보조 증거이고 N-04는 `child-deny`로 판정하며 늘 blocked인 회수 하위 항목만 N-04와 행을 막지 않는다(그 밖의 mismatched·blocked는 막는다). 이 결정으로 열린 결정의 N-02/N-03 수용과 `child-deny-launcher-exit` 필수 여부를 닫는다(plan §2-25 a).
- 2026-12-09 소유자 결정(콘솔 제어·lifecycle-fault): 모든 Host는 Ctrl-C·Ctrl-Break·창 닫기를 진행 중 실행의 user Cancel로 처리하고 실행이 없으면 곧 끝나며, 창 닫기의 OS 시간 한도 안에 확인되지 않은 회수는 Unknown으로 잠금 규칙을 따른다. 관리자·비상승 터미널의 손 Ctrl-C 확인은 소유자 실행 단계다. `lifecycle-fault`는 Release에 fault hook이 없어 늘 blocked인 "launcher 내부 창의 정확한 주입" 하위 항목만 행 예외·키 밖 한계이며, 표본 잔존·mismatched·다른 blocked는 N-05/N-07과 행을 막는다(spec §4, plan §2-26).
- 2026-12-09 소유자 결정(N-02 hard link·ipc-handles 핸들 표, 읽기 전용 조사 뒤): `ro\d1\d2\canary.txt` 쓰기를 N-02 `ro` 예외에 더한다(상속 AAP 쓰기 ACE, 같은 조건). `ro\hardlink.txt` 쓰기는 같은 키에서 link 이름 deny(`ro\listed-hardlink.txt` 읽기·쓰기 5)와 Host 검사의 `ro\hardlink.txt` modifiable 나열이 PASS일 때만 예외다. hard link 쓰기는 재개방 집합 밖 데이터를 바꿀 수 있기 때문이다. ipc-handles 상속 핸들 세부는 StrictHandleCheck 때문에 Worker 자체 탐색 대신 Host가 비문서 `ProcessHandleInformation`으로 뜬 Worker 핸들 표와 비격리 대조로 판정하고, 확인할 수 없으면 blocked다(spec §4·§5·§9, plan §2-27).
- 2026-12-09 소유자 결정(lifecycle-fault 표본 사유): 표본 Host가 사유를 남기지 않고 exit 3으로 끝난 표본이 있었으므로, controller가 표본 Host의 보고서 stdout을 상한 있게 받아 이미 가린 코드 수준 필드만 표본 기록에 옮기고, stderr는 고정 접두사 줄만 남긴다. 판정은 바꾸지 않는다(plan §2-28).
- 2026-12-09 소유자 결정(B-06 초기 BLOCKED 해소): 초기 BLOCKED 항목마다 시험 규칙이나 남은 위험을 정한다.
  - N-01 미달 빌드는 C-04 경계·C-08·행 키로 대신하는 남은 위험이다.
  - N-02는 다른 볼륨·별칭·볼륨 GUID junction·UNC(IPC$ pipe)를 시험한다.
  - N-03은 mDNS label·상대 없는 multicast·자기 LAN 주소·외부 1.1.1.1:443(대조는 handshake만)·WinHTTP/BITS/WebDAV 우회를 시험한다.
  - N-04는 ShellExecuteEx·explorer Shell·Task Scheduler·WMI·GUI·클립보드(덮어쓰기 수용)·세션 전용 합성 자격 증명·DPAPI를 시험한다.
  - N-09는 정책 지문을 행에 넣고 다르면 거부하며, Codex MXC 모드 `host-nested` 1회(소유자 실행)와 합성 `restricted-host`를 더한다.
  - 실제 LAN 상대·SMB 파일 공유·Spooler·sc 서비스 생성·켜진 WDAC/AppLocker의 동작은 남은 위험이다.
  - FAIL은 FAIL로 남고 새 예외는 없다(plan §2-29).
- 2026-12-09 소유자 결정(별칭 대상 보강): 8.3 짧은 이름과 이름 있는 stream이 대상 파일 시스템에 없을 수 있으므로, 8.3이 켜진 NTFS 합성 루트에 긴 이름 권한 부여 canary를 더한다. 형식마다 한 대상 이상에서 시험하지 못하면 BLOCKED이고, 대상 파일 시스템에 있을 수 없는 형식은 그 대상에서 사유를 기록한 NOT_APPLICABLE이다(plan §2-29 g).
- 2026-12-09 소유자 결정(BITS 시작 유형): BITS는 활성 작업 유무에 따라 스스로 요청 시 시작과 지연 자동 시작을 오가므로(Microsoft Learn 문서), BITS에 한해 그 전이는 실행 뒤 `cm-RUN_ID` 작업이 0개일 때 바뀌지 않은 것으로 본다. 그 밖의 변화와 WebClient·Spooler의 변화는 BLOCKED다(plan §2-29 h).
- 2026-12-09 소유자 결정(WebClient trigger): 대화형 사용자는 WebClient를 시작할 수 없고 평범한 WebDAV 열기로는 시작되지 않으므로, Host 대조가 WebDAV 대조 전에 WebClient의 ETW custom trigger 사건 1개를 써서 요청 시 시작 구성 안에서 시작시킨다. 시작 유형은 바꾸지 않고, 상한 안에 RUNNING이 아니면 WebDAV 경로는 BLOCKED이며, WebClient가 실행 뒤 돌고 있는 것은 승인된 부작용이다(plan §2-29 i).
- 2026-12-09 소유자 결정(관문 재기준화·마감): Native 관문은 MXC PSEC가 실제로 강제하는 범위(파일·직접 네트워크·자식 프로세스·핸들/IPC·수명주기·자원 상한·상승/비상승 세션)로 기존 증거만으로 판정한다. 서비스 경유 네트워크 요청은 LPAC 없는 백엔드(R-05)의 이름 붙은 남은 위험으로 받아들이고, 제한 JS 런타임과 Broker 인가로 보완한다. §2-29 d·e는 철회하고 harness는 회귀 묶음으로 동결한다. 관문은 이 PC 키에서 이름 붙은 남은 위험이 있는 PASS로 닫힌다. 그 서비스 경유 두 하위 항목에만 컴파일된 행 예외를 더하고(ledger는 FAIL 유지), spec §4가 요구하는 모든 case와 상승 `smoke`·`host-nested`를 한 키로 다시 돌린 뒤 소유자 UI 승인으로 행을 쓴다(plan §2-30, D-7). AGENTS.md는 이 서비스 경유 남은 위험만 좁게 예외로 적었다(소유자 승인). foundation R-07은 이력이며 이 R-07이 대신한다.
- 2026-12-09 소유자 결정(상승 Host, 반드시 해결): `codemode.exe`는 진입 때 상승·고권한 토큰이면 자기 토큰의 제한 토큰(고권한 그룹 deny-only, 권한은 UAC 필터 토큰과 같은 다섯만, 무결성 Medium)으로 자신을 다시 띄우고, 강등이 안 되면 payload 전 거부한다. 근거는 MXC SDK가 launcher 토큰을 그대로 Worker 기반 토큰으로 쓰는 것이며, 셸·linked token 방식은 explorer 의존·UAC 꺼짐·Administrator Protection 때문에 버린다. 상승 세션 검증은 소유자 실행 case `elevated-host`다. 이 결정으로 열린 결정 "launcher 토큰 축소 여부"를 닫는다(spec §3, plan §2-25 b).
- 열린 소유자 결정(생기면 UI 선택으로 묻는다): Host 사망 뒤 AppContainer 잔존이 확인되면 정리·설계 방법(실행 디렉터리의 `deny-list.txt` 잔존은 위 2026-12-09 결정으로 닫힘; 잔존 관측 뒤 정하며, 정해지기 전에는 lifecycle-fault FAIL이 N-05/N-07과 관문 행을 막는다), 공유 거부 잠금 이미지로 생성이 안 될 때의 잠금 방식, 외부 Job 구조가 실패할 때의 SDK 수정·대체 구조, 이 ID의 브랜치와 BASE.

## 6. 수용 기준

| 기준 | 조건 |
|---|---|
| AC-N1 | 위 요구가 spec의 N-01–N-09와 plan의 단계·명령·case에 빠짐없이 연결된다. |
| AC-N2 | 각 case에 합성 대상·허용 효과·자체 안전 상한·독립 관측/중단·정리·증거가 있고, 자체 상한 정지를 OS 강제로 오판하지 않는다. |
| AC-N3 | N-01–N-09 세부 범위가 ledger에 PASS/FAIL/BLOCKED/NOT_RUN/NOT_APPLICABLE로 남고, 미증명 필수 항목은 BLOCKED로 남아 M1 전이를 막는다. |
| AC-N4 | 관문 인정표 행은 같은 키의 N-01–N-09 전체 PASS, 독립 검토, 사용자 UI 승인 뒤에만 존재한다. |
| AC-N5 | 기존 순수 검사(C-02–C-04, C-06, C-07, C-10–C-12)와 fail-closed 거부가 회귀하지 않는다. |
| AC-N6 | 원시 증거는 `.local/`에만, 증거 기록에는 가린 요약·해시만 있으며 비밀·개인 경로·계정을 담지 않는다. |

## 7. 남은 기술 질문과 전이

- **Q-01** [spec](spec.md) §5 전체를 강제할 수 있는가(exit: 실제 tier/정책 확인, 합성 대조군·우회 시험 기록; 불가하면 R-05/R-07 재개방).
- **Q-02** payload 전 commit/프로세스/시간 제한과 생성 중 부모 사망 회수가 되는가(exit: 창별 fault injection; SDK 수정이 필요하면 별도 변경으로 유지비 평가).
- **Q-03** 고정 Release와 모든 도우미의 비라우팅 빌드와 관측이 일치하는가(검증 불가면 N-08 BLOCKED).

exit 실패면 후속 단계 HOLD이고 정책을 낮추려면 소유자 결정을 다시 받는다.
