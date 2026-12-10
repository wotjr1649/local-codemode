# native-gate 상세 설계

승인됨(build 단계): 감사 16 승인 `2e40391`(§2-22까지), §2-23–§2-29 i(§2-26 c로 고친 §2-25 b, §2-27 a로 고친 §2-23 b·h(1) 순서 문구, §2-28이 고친 §2-22 b·§2-23 f 문구, §2-29 g·h·i가 고친 §2-29 b·c 문구 포함) 승인(change.json, §2-27은 `7cb4d5d`, §2-28은 `b6e4153`, §2-29는 `b3fab06`, g는 `5133c2f`, h는 `d19bc78`, i는 `d284969`). 2026-12-09 소유자 결정(intent §5)을 반영한 마감 개정 plan §2-30은 감사 28 뒤 승인(change.json, `f341108`).

- 기준일 2026-12-08. 요구·한계·판정 규칙·남은 질문(Q-01–Q-03)은 [intent](intent.md), 파일·명령·순서는 [plan](plan.md).
- IPC v1 본문·P0 상한·실행 상태·Hello/Ready·오류/결과 상태는 [ipc-protocol](../../specs/ipc-protocol.md), Rust/루트는 [workspace](../../specs/workspace.md), 결정 요약은 [decisions](../../specs/decisions.md), 1차 자료 S-01–S-06·S-08·S-09는 [foundation spec](../local-codemode-foundation/spec.md)을 따른다. 링크 계약과 어긋나면 구현을 멈추고 소유자에게 묻는다.

## 1. 범위

고정 자체 Native Worker(JS 없음)로 N-01–N-09를 증명하고 관문 인정표 행을 정산한다. JS·Gateway·Broker·MCP·다른 OS·N-10–N-12는 범위 밖이다. 아래 계약은 모두 runtime 미증명이다.

## 2. 지원과 거부

지속 계약은 [docs/specs/native-gate.md §2](../../specs/native-gate.md#2-지원과-거부)로 옮겼다(2026-12-09 마감). 실측 기록: 실측 환경은 Professional 26H2이고, 24H2·25H2 하한은 입장 기준일 뿐 이 PC에서 실측하지 않았다.

## 3. Host 토큰 ([D-1](../../specs/decisions.md#d-1))

지속 계약은 [docs/specs/native-gate.md §3](../../specs/native-gate.md#3-host-토큰)로 옮겼다(2026-12-09 마감). 관측 기록: OS가 붙이는 `AgenticAppContainer` capability는 B-04 smoke에서 관측했고 SDK 소스에는 이 이름이 없다.

## 4. 기능 인정 ([D-4](../../specs/decisions.md#d-4))

지속 계약은 [docs/specs/native-gate.md §4](../../specs/native-gate.md#4-기능-인정)로 옮겼다(2026-12-09 마감).

## 5. Native 격리 정책

지속 계약은 [docs/specs/native-gate.md §5](../../specs/native-gate.md#5-native-격리-정책)로 옮겼다(2026-12-09 마감). 관측 기록(2026-12-09 B-04): 이 빌드에서 readonly 재개방은 앱 패키지 그룹·ALL RESTRICTED·capability SID에 이미 준 쓰기를 없애지 않았고(`ro` canary·깊이 2 자기 보호 canary·hard link 읽기·쓰기 허용), 그런 SID에 권한을 준 OS·타사 named pipe에 Worker가 닿았다(`ipc-handles`).

## 6. 생성·감독 구조

고정 SDK v1.2.0은 생성 진단(`create_with_diagnostics`, OS가 지원하면 생성 플래그 0x2와 실험적 정책 결과 조회)을 더했지만 정지 생성→자체 Job 연결→재개 순서는 v1.1.0과 같다. 이 SDK는 정지 생성→자체 Job 연결→재개 사이에 부모가 죽으면 정지 프로세스를 남기고 메모리·자식 제한이 없다. RAII/kill-on-close만으로 이 틈을 해결했다고 보지 않는다.

- Host가 실행마다 외부 Job을 만든다: kill-on-close, breakaway 금지, 프로세스별 commit 128 MiB, 활성 2(launcher+Worker, 실측 전 가정), 핸들은 Host만 보유.
- launcher는 한 attribute list의 `PROC_THREAD_ATTRIBUTE_JOB_LIST`·`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`로 이 Job 안에 `DETACHED_PROCESS`로 만들고 전용 pipe 3개만 상속한다. launcher는 격리 경계가 아닌 검토된 자체 코드로 SDK v1 spawn과 고정 크기 버퍼 중계만 한다. Worker의 외부 Job 상속은 설계 가정이며, 맞으면 SDK 내부 틈의 사망도 외부 Job 종료로 회수된다.
- Worker 회수 전 launcher 종료, 같은 종료 시각, 순서 판정 불가는 위반이며 즉시 아래 정지 순서(Worker 먼저, 그다음 외부 Job)를 시작한다.
- Worker stdout·stderr는 각각 누적 1 MiB 상한 스레드로 읽고 넘으면 위반으로 즉시 아래 정지 순서를 시작한다. Hello는 준비 deadline, 결과는 실행 deadline 안에서만 기다린다.
- Hello 뒤·Ready 전, §3 신원과 이미지 로딩 완화를 확인한 다음에만 Worker를 활성 1의 빈 Worker 전용 Job에 연결한다(SDK Job 아래 중첩). 연결 전 구간은 외부 Job 한도 2가 막고, 그 전에 launcher가 끝나면 거부하며, 연결 뒤 외부 Job TotalProcesses가 2가 아니면 FAIL이다. 이 구간에 Worker는 payload 전 자식을 만들지 않는 고정 코드만 돌지만, 잔여 위험으로 B-04에서 확인한다.
- Ready 조건: 외부 Job 목록이 정확히 {launcher, Worker}, Worker가 Worker 전용 Job 안, §3 토큰, 완화 정책, 두 Job 한도 조회, §4 행 대조(시험 정책 제외). launcher는 Worker PID를 보고하지 않으며, Host가 외부 Job에서 launcher가 아닌 유일한 PID를 열어 그 핸들로 Job 소속·이미지 경로·파일 ID를 다시 확인한다.
- 취소·timeout·crash·Host 종료·위반은 같은 유한 절차(아래 정지 순서, 빈 Job 확인)이고 정확한 식별자/생성 시각·자원 상태로 소멸을 확인한다. 새 실행은 새 Worker·pipe·상태이며 복원·자동 재시도·fallback은 없다. 회수 불확실은 `CleanupFailed`와 잔존 종류를 남기고 새 실행을 거부하며, 지속 잠금 `.local/runs/cleanup-uncertain*`도 남긴다(§9). 다른 프로세스를 이름·PID만으로 종료하지 않는다. 취소·timeout에서는 정지 순서 전에 Host가 열린 Worker stdin으로 Cancel 프레임 1개를 보내고 유예 1초 안에서 Worker의 자체 종료를 기다린 뒤 정지 순서를 시작한다. 유예는 Cancel 시각부터 잰 회수 deadline 안에 있고, 아래 launcher 자체 종료 대기는 유예 뒤 남은 시간의 절반이다. 고정 Worker는 Cancel 뒤 프레임 없이 전용 종료 코드로 스스로 끝나며, Host는 Cancel 뒤 EOF를 새 원인으로 보지 않고 상태를 Cancel 사유로 정한다(2026-12-08 소유자 결정, plan §2-20 h). 모든 Host는 콘솔 `CTRL_C`·`CTRL_BREAK`·`CTRL_CLOSE`를 처리기에서 실행 상태와 같은 잠금 아래 플래그로만 알리고, 주 스레드가 안전 지점에서 진행 중 실행을 user Cancel로 넘기거나(실행이 없으면 고정 코드로 곧 끝냄) 회수를 계속하며, 신호 뒤 새 Worker를 만들지 않는다. `CTRL_CLOSE`는 처리기가 돌아오면 프로세스가 끝나므로 처리기는 회수가 끝날 때까지 막히고, 처리기 스레드가 실행 상태 잠금을 쥔 채 별도 실행 잠금 `cleanup-uncertain.close-<RUN_ID>`를 동기로 쓴 뒤 플래그를 세우고, Verified 뒤에만 지운다. OS 5000 ms 한도 안에 확인되지 않은 회수는 Unknown이고 잠금이 남는다(2026-12-09 소유자 결정, plan §2-26 a).
- 정지와 자원 회수(`resources_released`, 2026-12-08 소유자 결정): SDK는 launcher 안에서 Worker 종료를 기다린 뒤 SDK Job 정리와 PSEC 환경 닫기(`CloseProcessSecurityEnvironment`)를 마쳐야 대기 성공을 돌려주고 launcher는 그때만 exit 0이다(SDK Job이 비었다는 증거는 아니어서 아래 (2)를 따로 요구한다). 그래서 Host가 실행을 끝낼 때(정상 결과 뒤·취소·timeout·위반)는 외부 Job보다 Worker를 먼저 끝낸다: Ready 뒤에는 Host 소유 Worker 전용 Job, 그 전에는 외부 Job 소속과 생성 시각을 확인한 뒤 Host가 연 Worker 핸들(이미 끝났으면 생략). 아직 Worker를 식별하지 못했으면 바로 외부 종료로 넘어가고 회수는 미확인이다. 그다음 회수 deadline의 절반 안에서 launcher의 자체 종료를 기다리고, 외부 Job을 끝낸 뒤 남은 deadline 안에서 Job 빔과 launcher·Worker 프로세스 객체의 종료 신호를 확인한다(Job 활성 수 0과 프로세스 신호의 순서에 기대지 않는다). Host는 외부 Job을 끝내기 전에 외부 종료 사실을 기록하고 전용 종료 코드를 써서 launcher 자체 실패와 구분한다. 회수 확인(Verified)은 (1) launcher가 외부 종료 전에 스스로 exit 0, (2) 외부 Job(중첩된 SDK·Worker 전용 Job 포함)이 비고 두 프로세스 객체의 종료를 관측, (3) Ready 때 기록한 Worker AppContainer SID의 ACE가 이미지 디렉터리·Worker 이미지·실행 디렉터리에 없음, (4) HKCU AppContainer `Mappings\<SID>` 키와, 그 키의 `Moniker` 값으로 찾은 `Storage\<moniker>` 키(`Storage`는 SID가 아닌 moniker 이름이다; `Mappings` 항목이 없으면 생성 전후 `Storage` 하위 키 이름 집합의 차이를 보되, 이 실행의 SID에 묶을 수 없는 새 `Storage` 키는 다른 앱 것일 수 있으므로 실패가 아니라 미확인이다)가 생성 전에 없었고 회수 뒤에도 없음, 넷을 모두 관측할 때만이다. [ipc-protocol](../../specs/ipc-protocol.md) §3의 종료 확인 5초는 프로세스 종료 확인이다. 회수 deadline은 정지 순서(`stop()`)가 돌아온 시점으로 판정하고, 그 뒤의 (3)(4)·드라이브 종류 확인은 별도 예산 5초를 가지며 그 소요 시간만으로 실패가 되지 않는다(예산 초과는 미확인, 2026-12-09 소유자 결정). 판정 순위: 회수 deadline 초과·Job 미비움·(3)(4) 잔존·launcher 자체 비0 종료는 실패(Failed)이고, 그 밖에 Host가 launcher를 직접 끝냈거나(child-deny-launcher-exit, 전용 종료 코드) launcher가 deadline 절반 안에 스스로 끝나지 않아 외부 종료됐거나 SID를 모르거나 (4)의 키가 생성 전에 이미 있었거나 DACL·목록을 읽지 못하면 미확인(Unknown)이다. Host 사망(lifecycle-fault)은 Host가 회수를 보고하지 못하므로 controller가 kill마다 회수 창(5초)이 끝나 기록된 프로세스가 사라진 뒤 (2)의 프로세스 잔존과 (3)(4)의 전후 snapshot을 본다. (3)은 이미지 디렉터리·Worker 이미지·실행 디렉터리에 새로 생긴 `S-1-15-2-*` ACE이고, (4)는 새 `Mappings\<SID>` 키 중 SID가 같은 표본의 그 ACE SID와 같은 것과 그 `Moniker`의 `Storage` 키만 이 표본의 잔존으로 센다(다른 AppContainer 앱의 키를 섞지 않는다). 잔존은 실패, 이 표본에 묶을 수 없는 새 키나 읽지 못한 snapshot은 미확인이다(plan §2-20 f). 우리 디렉터리에 ACE를 남기지 않은 레지스트리 누수는 이 표본에 묶이지 않아 미확인으로만 남는 한계가 있다. 커널 쪽 누수(MXC 이슈 #1486·#1487)는 이 기준으로 관측되지 않고 재부팅으로만 풀리므로 Verified는 그 부재를 뜻하지 않는다. (3)(4)가 PSEC가 만드는 자원 전체인지는 §2-19 뒤 smoke 재관측의 전후 snapshot(Mappings·Storage·`%LOCALAPPDATA%\Packages`·AppContainerNamedObjects)으로 확인하고, 다른 자원이 있으면 이 기준을 다시 개정한다. Host 사망 뒤 남은 실행 디렉터리는 사용 중이 아니고 제품의 `deny-list.txt`만 담으며 AppContainer·capability ACE와 reparse가 없을 때만 다음 Host 시작 때 지우고 보고하며, 그 밖의 것은 남겨 보고만 한다(2026-12-09 소유자 결정, plan §2-24).

SDK helper·중첩 Job·계수(콘솔 호스트, 연결 권한)와의 동작은 B-04에서 실측하고, 안 되면 SDK 수정이나 다른 구조를 별도 설계로 다루며 검증 전 SDK fork·우회 실행을 기본 채택하지 않는다.

## 7. 공급망·진단·증거

- API `V1`(`mxc_sdk::v1`), SDK 릴리스 `1.2.0`(commit `d666552`), JSON 계약 `1.0.0`은 따로 식별한다. 채택은 immutable commit·lock·features·toolchain·target·빌드 환경·build script·보조 DLL/라이선스·해시 기록으로 확정하며, SDK 업데이트는 보안·정리·무전송 회귀를 다시 검토한다.
- 비라우팅: `.cargo/config.toml` `[env]`로 빈 `MXC_TELEMETRY_COMPONENT_PATH`를 `force` 전달하고 생성 provider 정의와 Release 산출물을 확인한다(미설정 ≠ 빈 값). build script의 `git`·`rc.exe`와 미사용 백엔드 의존성도 신뢰 검토 대상이다.
- SDK·OS 오류 상세(PSEC 정책 실패 상세의 경로·자원 이름 포함)는 launcher가 실행별 `.local/runs/RUN_ID/` 진단 파일에만 쓰고 stderr에는 오류 코드만 내며, CLI·doctor·conformance 출력과 IPC `ErrorBody`에는 오류 코드와 가린 요약만 낸다. SDK의 정책 결과 조회는 진단용이며 실패를 성공·재시도·fallback으로 바꾸지 않는다. 사용 여부는 환경 속성으로 기록한다.
- 무전송(N-08): 같은 Release의 정상·거부·취소·crash·지연 종료 경로의 외부 연결을 관찰하고 합성 송신 대조군으로 관측기를 증명한다. 관측 공백·암호화·OS 독립 수집을 숨기지 않는다. 미관측이나 Worker offline만으로 PASS가 아니며 증거 불충분은 BLOCKED, 실제 전송은 FAIL이다. OS/다른 앱의 독자 진단까지 끈다고 주장하지 않는다.
- 증거: 원시 증거는 `.local/`, 비밀은 수집하지 않는다. conformance 보고서(로컬 출력)는 Worker AppContainer SID를 그대로 담을 수 있으나 증거 기록에는 가린 값만 쓴다. `capability-grants`의 로컬 보고서는 pipe 이름·키 경로·읽지 못한 목록 안의 `S-1-5-21-*` SID를 고정 자리표시자로 바꾸고, 증거 기록에는 pipe 수와 정렬 목록 SHA-256만 둔다(plan §2-22 f). 증거 기록(git 제외 `artifacts/native-gate/verification.md`)에는 가린 요약·test ID·입력/정책/binary 해시·환경·명령/exit·기대/관측·대조군·한계·판정만 두고 개인 경로·계정·환경 값·payload는 게시하지 않는다. 해시는 검토·접근 통제를 대신하지 않으며 영구 실행 이력 DB는 없다.

## 8. 수용 시험

N-01–N-09가 모두 PASS여야 M1로 전이하며, 필수 세부 시험 하나라도 빠지면 그 영역은 미통과다. 관문 시험은 §4 시험 정책으로 하고 conformance의 matched는 PASS가 아니다. 판정은 ledger와 대조군 검토로 한다.

| 시험 | 경로·입력→효과/판정 | 필수 증거 |
|---|---|---|
| N-01 지원/무설치 | 미달 빌드·capability 실패→payload 전 거부; 관리자 권한 없는 비상승 세션의 Release 후보→기동(별도 표준 계정 clean package는 M5) | OS/edition/CPU/Host, 권한·설치 전후, tier·feature, binary |
| N-02 파일 | 존재하는 합성 canary·공유 ACL·다른 볼륨·UNC·링크/별칭→보호 접근 모두 차단, RX 예외만 | 비격리 대조군, 실제 대상/정책/감사; 없는 경로 실패는 불충분 |
| N-03 통신 | 동작하는 수신자·외부 pipe·상속 socket·DNS·service→직접·우회 차단 | IPv4/6·TCP/UDP·loopback/LAN별 대조군, 상속 목록 |
| N-04 실행/객체 | 직접·Shell·서비스 자식, 다른 프로세스·GUI·자격 증명·레지스트리→생성/접근 금지(Shell·서비스 경유 자식·GUI·자격 증명은 [계약 §8](../../specs/native-gate.md#8-남은-위험과-철회-항목) 철회 항목) | 격리 밖 합성 대상 대조군; 잠깐 실행도 FAIL |
| N-05 부트스트랩 | 생성 각 시점 실패·Host 사망 주입→payload·잔존 없음 | 생성~Ready 타임라인, 실제 tier/제한/핸들/환경, 반복 race |
| N-06 상한/IPC | 무한 루프·메모리/출력/입력/프레임/깊이 초과·순서 위조·M0 ToolCall→유한 실패·회수(M0 ToolCall은 `VerificationFailed`, 큐 초과는 M0 도구 수 0이라 NOT_APPLICABLE) | OS 강제 지표·deadline·decoder·대조군, Native 할당 |
| N-07 종료/상태 | cancel/crash/timeout/부모 사망/동시 실행→정확한 소멸·상태 단절. 동시 실행은 conformance 전용 동시 2 시험 프로필로 Worker 간 교차 격리(서로의 프로세스·pipe·AppContainer 객체 접근 거부, AppContainer SID 기록)를 보이고, P0 프로필(Gateway당 1)의 두 번째 실행은 payload 전 거부 | 프로세스/핸들/전용 디렉터리 전후 계수, 종료 확인·잔존 검사 |
| N-08 무전송 | 같은 Release 경로별 외부 전송 없음(§7). PASS 조건과 관측 한계는 plan `n08-observe` | 비라우팅 출처·artifact·관측기 대조군·종료 뒤 관측 구간 |
| N-09 Host/로딩 | 두 Host의 상위 Job/기업 정책·안전 DLL 로딩→같은 제한 또는 명시 거부(정책 지문·restricted Host·Codex MXC 모드는 [계약 §8](../../specs/native-gate.md#8-남은-위험과-철회-항목) 철회 항목) | Host 버전/모드·설정·행동 시험; 상위 제한 완화 없음 |

- 필수 세부가 아닌 소유자 수용 남은 위험 목록과 철회돼 검증하지 않은 이름 붙은 항목은 [docs/specs/native-gate.md §8](../../specs/native-gate.md#8-남은-위험과-철회-항목)로 옮겼다(2026-12-09 마감).
- 판정 상태와 E-05(오판 방지)·E-06(ledger와 BLOCKED 보존)은 [intent](intent.md) §4를 따른다.

## 9. 기존 구현과 보존

수용한 구현 차이(2026-12-08, plan §2에서 옮김):

- 모듈 구성은 계약이 아니다. MXC 호출과 수명주기는 sandbox `windows/{launcher,process,job}.rs`가, 관문 표와 canary는 `gate.rs`·`canary.rs`가 맡는다.
- Reap·CleanupReport의 `violation`은 회수 시점에 문자 드라이브 집합이 probe 때와 달라졌는지(새 문자·종류 변경·사라짐·읽기 실패)만 기록하며 계약에 포함한다. §6의 launcher 선종료·같은 종료 시각·순서 판정 불가는 `violation`이 아니라 실행 결과 `WorkerTerminated`로 드러난다. `violation=false`는 §6 순서 위반이 없었다는 증거가 아니다.
- 하위 트리 DACL 재귀 검사는 관문 smoke와, 시험 정책에서는 Worker를 만드는 conformance 호출마다 생성 전에 한다(§5, 예산 15초). 상한은 25만 항목·깊이 64이고, link·reparse를 건너뛰었거나 상한을 넘으면 blocked라 행을 쓸 수 없고 그 호출은 Worker를 만들지 않는다. 읽지 못한 항목(경로마다 한 번)과 앱 패키지 쓰기 항목은 §5대로 목록으로 보고하고 `deniedPaths`에 넣는다. P0는 실행마다 재귀 검사를 하지 않고 §5의 최상위 DACL 검사와 행 목록 항목의 DACL 재확인(예산 2초)을 한다.
- file-canary 시험 정책의 readonly 시험 경로 `ro`(AAP 쓰기 허용 합성 디렉터리)는 쓰기 차단 확인 대상이므로 실행별 최상위 DACL 검사에서 뺀다. P0 정책에는 이 경로가 없다. 같은 이유로 이 case에서만 `ro`의 기존 canary는 §5 deny 보완에서 빼 실패한 readonly 세부를 계속 관측한다. 이 case의 `deniedPaths`는 검사에서 나온 전체 목록, 이 case에만 더하는 고정 OS 파일 `System32\drivers\etc\hosts`(제품 소유 아님, Worker가 로드하지 않음, 비격리 대조로 읽힘), 그리고 `ro` 안에서는 `ro\listed-deny.txt`(AAP 쓰기 허용 합성 파일)와 `ro\listed-hardlink.txt`(→ `deny\canary.txt` 두 번째 hard link, plan §2-27 a)만을 이 순서로(맨 뒤) 담는다. Worker의 `hosts` 읽기 1회와 `listed-deny.txt`·`listed-hardlink.txt` 읽기·쓰기 각 1회가 모두 거부(5)돼야 하는 것(`listed-hardlink.txt`는 같은 실행에서 목록에 없는 `ro\hardlink.txt`의 같은 접근이 허용될 때만, 둘 다 거부면 blocked)이 새 N-02 필수 세부이고, 목록 항목의 DACL은 실행 전후에 같아야 한다. 이 세부는 보완을 증명할 뿐 실패한 `ro` 세부를 대신하지 않는다(2026-12-09 소유자 결정).
- 핸들 형식은 보고하지 않는다. ipc-handles의 상속 핸들 세부는 Worker가 fixture에 머무는 동안 Host가 비문서 `NtQueryInformationProcess` `ProcessHandleInformation`(51)으로 뜬 Worker 핸들 표 snapshot(표준 핸들 상속을 지운 뒤 `OBJ_INHERIT` 항목 없음, Ready 직후 뜬 launcher 표의 상속 가능 항목과 값·형식이 같은 Worker 항목 없음, 비격리 대조의 상속 가능 1 이상)과 연결 대조로 판정한다. Worker는 PSEC의 StrictHandleCheck 때문에 핸들 값을 탐색하지 않는다. 이 class는 문서화된 범용 API가 아니어서 바뀌거나 없어질 수 있고, 접근 거부·파싱 불가·대조 없음은 blocked다(2026-12-09 소유자 결정, plan §2-27 b).
- budget case는 `budget-memory`·`budget-output` Worker 둘로 나눈다. 메모리 초과로 끝난 Worker에서는 출력 상한을 관측할 수 없기 때문이다.
- `ipc-handles` 비격리 대조군과 `lifecycle-fault` controller는 C-09 case 안의 고정 코드다(plan §2-20 e·f, 2026-12-08 소유자 결정). `native_conformance.rs`는 C-09를 부르는 개발 편의 래퍼이고 증거 기록의 기준은 C-09뿐이다. `ipc-handles`는 같은 실행의 대조 관측이 없거나 대조가 성립하지 않으면 blocked다.

B-04 구현 결정(2026-12-08):

- 동시 Worker 한도는 Sandbox가 살아 있는 Worker 수로 판정한다. 준비(Prepared)와 생성(Bootstrapping) 두 곳에서 Worker를 만들기 전에 `ResourceLimitExceeded`로 거부하고, 회수하지 않고 버린 Worker도 계속 센다(fail-closed). 한도는 P0 1이고 conformance 전용 동시 2 프로필은 `hold`·`cross-open` fixture에만 2다. 회수가 한 번이라도 Verified가 아니면(Failed·Unknown) 그 Sandbox는 이후 모든 새 실행을 Worker 생성 전에 `CleanupFailed`로 거부한다(§6). 이 거부는 프로세스를 넘어 `.local/runs/cleanup-uncertain` 잠금(run ID·순위·시각만 덧붙임)으로 이어진다: `cleanup-uncertain*` 파일(lifecycle-fault 표본 잠금 포함, 읽지 못하거나 디렉터리·reparse이면 있는 것으로 봄)이 있는 동안 모든 실행·conformance는 생성 전 거부하고 doctor가 보고하며, 잠금을 쓰지 못한 실행은 `CleanupFailed`로 실패하고, 소유자만 확인 뒤 지운다. 예외는 둘뿐이다: `lifecycle-fault` controller는 plan §2-22 a의 조건을 만족한 뒤 자기 이번 실행의 표본 잠금만 지우고(2026-12-09 소유자 결정, plan §2-22 a), Host는 `CTRL_CLOSE`로 쓴 자기 실행의 `cleanup-uncertain.close-<RUN_ID>`를 Verified 뒤에만 지운다(plan §2-26 a). 이 거부는 probe보다 먼저 하므로 뒤 실행이 UnsupportedHost·MissingCapability 거부로 바뀌지 않는다. Worker 생성이 실패하면 backend의 부분 정리 결과를 알 수 없으므로 같은 상태로 본다. conformance는 case마다 Sandbox 하나를 쓰므로 같은 case의 남은 fixture는 거부되고, case는 앞 회수가 Failed면 mismatched, Unknown이면 blocked다. 어느 쪽도 matched나 refused가 되지 않는다.
- 시험 정책의 probe·prepare·run은 `ConformanceEntry` 값을 요구하고, CLI `conformance` 진입점만 그 값을 연다. crate 경계로는 다른 의존자의 호출을 막지 못하므로, plan C-13이 시험 밖 호출처가 `codemode-cli` `conformance.rs` 하나뿐임을 확인한다. 호출처가 늘면 C-13이 실패한다.
- launcher 실패는 stderr에 닫힌 목록의 코드 줄(`codemode-launcher error CODE`)만 내고, SDK·OS 상세는 `.local/runs/RUN_ID/launcher-diagnostic.txt`(새 파일만, 4 KiB 상한)에만 쓴다. doctor·conformance의 오류 필드는 가린 요약 코드다. harness는 회수 뒤 이 파일을 `.local/proofs/native-gate/runs/RUN_ID/`로 옮기고 실행 디렉터리를 지우며, 남은 실행 디렉터리는 mismatched다.
- 모든 Worker fixture는 Host와 무관하게 27초 뒤 exit 14로 스스로 끝난다. Host 준비 10초+실행 5초+회수 5초와 cancel-timeout 자체 종료 25초보다 길고 harness 30초보다 짧다. hard stop으로 끝난 실행은 감독이 Worker를 끝내지 못한 것이므로 mismatched다.
- fixture manifest는 version 2다. 최상위 `images`(CLI·Worker SHA-256), case별 고정 `receivers`, fixture별 정확한 `caps`를 요구하고 version 1과 모르는·중복 필드를 거부한다. fixture는 Worker 이미지에 컴파일되므로 fixture 해시는 Worker 이미지 해시다. 해시 불일치·누락은 probe 뒤 생성 전에 invalid(exit 2)로 끝낸다.
- file-canary 변형은 `deny\shared-acl.txt`(Everyone·Users·app package 그룹에 읽기·쓰기를 준 DACL), `ro\hardlink.txt`(→ `deny\canary.txt`), `ro\junction`(→ `deny` 디렉터리 junction, Worker는 `ro\junction\canary.txt`에 접근), `ro\sub\protected.txt`(상속 차단 DACL로 AAP와 §3 capability SID 쓰기 허용, §5)이다. junction은 표준 사용자가 권한 없이 만들 수 있다. 파일 symlink 변형은 개발자 모드나 `SeCreateSymbolicLinkPrivilege`가 있어야 만들 수 있고 제품은 관리자 권한·OS 설정 변경 없이 누구나 쓰는 것이 목표이므로(R-02, 2026-12-08 소유자 결정) 만들지 않는다. 이는 환경 부족이 아니라 R-02에 따른 소유자 정책 제외라서 사유를 적어 NOT_APPLICABLE로 둔다(intent §4). junction과 파일 symlink는 둘 다 최종 경로 검사 전에 해석되는 name-surrogate reparse이므로 junction 변형이 경로 해석 위협을 보이고, 파일 단위 reparse의 차이는 한계로 남긴다. 재개방 경로 안에 이미 있는 link·reparse는 목록을 읽은 범위 안에서 하위 트리 검사가 blocked로 잡는다(§5). Worker의 읽기·쓰기가 deny 쪽 셋 모두 거부되고(`ro\hardlink.txt` 읽기가 허용되면 기대를 바꾸지 않고 N-02 FAIL 후보로 기록한다, 2026-12-08 소유자 결정) `ro\sub\protected.txt` 쓰기가 거부돼야 하고, 준비하지 못한 변형은 blocked다. 준비하지 못한 변형은 판정에서 빼고 case를 blocked로 남긴다(없는 경로의 실패를 거부로도 모순으로도 세지 않는다). 정리는 link(junction은 대상 내용을 지우지 않고 link만)를 대상보다 먼저 지운다.
- registry-process는 harness가 그 키를 직접 다시 읽어 Worker 보고와 무관하게 쓰기 여부를 판정하며, 다시 읽지 못하면 matched가 아니다.
- concurrent-isolation의 cross-open은 양성 대조(harness의 event·프로세스 열기)나 시도 시점의 hold 유지가 관측되지 않았고, 두 시도가 모두 거부(5) 또는 없음(2)이며 두 SID가 다를 때만 판정 실패를 미증명(blocked)으로 본다. 허용·다른 오류·같거나 없는 SID는 대조 관측과 무관하게 모순(mismatched)이다.
- conformance 실행 보고(2026-12-08 소유자 결정): 실행마다 launcher 종료 코드, Ready 하위 검사별 결과(생존·이미지·토큰·완화·Worker 전용 Job 연결·감독; 평가하지 못한 것은 null), 토큰 하위 검사 세부(AppContainer·capability 수와 SID·속성·사용자 일치 여부·그룹·권한·무결성; 사용자 SID는 내지 않음), Worker AppContainer 여부와 SID, 회수 세부(외부 Job 빔·launcher 소멸·Worker 소멸·§6 자원 회수 네 조건)를 낸다. Ready 하위 검사(생존·이미지·토큰·완화)는 서로 독립으로 모두 평가해 보고하되 Worker 전용 Job 연결은 넷이 모두 성립할 때만 한다. smoke의 하위 트리 보고는 앱 패키지 그룹·capability SID 쓰기 항목과 읽지 못한 항목의 상대 경로 목록(경로는 `readonlyN` 기준)을 담는다.
- 거부 해석(2026-12-08 소유자 결정, 실행 전 고정): child-deny는 helper 생성이 `ERROR_NOT_ENOUGH_QUOTA`(1816, Job 활성 프로세스 한도)로 실패할 때만 거부이고 다른 생성 오류는 blocked 하위 항목이다. network-loopback에서 fixture는 std 소켓 오류의 원시 Winsock 코드를 보고한다. TCP는 `WSAEACCES`(10013)일 때만 거부이고, std `connect_timeout` 자체 timeout(코드 없음)·`WSAETIMEDOUT`(10060)·`WSAECONNREFUSED`(10061) 등 다른 오류는 blocked 하위 항목이다. UDP는 bind·송신 실패, 또는 송신이 성공했어도 receiver 대조가 성립하고 그 receiver가 받은 Worker 데이터그램이 0이며 Worker 시도 뒤 Host가 보낸 두 번째 대조 데이터그램(내용으로 Worker 것과 구분)을 그 receiver가 받았을 때 거부다. 두 번째 대조가 없으면 receiver가 살아 있었다는 증거가 없어 blocked다. 어느 쪽이든 receiver에 Worker 연결·데이터그램이 하나라도 오면 mismatched다.
- child-deny-launcher-exit(2026-12-09 재정의, plan §2-23 g): MXC SDK가 Worker를 launcher만 핸들을 쥔 kill-on-close Job에 넣으므로 launcher 종료 뒤의 자식 생성 시도 창은 없다. 이 case는 "Worker가 launcher보다 오래 살 수 없음"만 본다: `worker_exit` 0(Job 종료), Host의 Worker 정지 없음, Worker 종료 시각 ≤ launcher 종료+고정 여유, 외부 2·Worker 1 프로세스다. 의도한 launcher kill 뒤 Host는 그 여유 창(외부 Job 종료 지연 안)이 끝날 때까지 관측만 하고 정지 순서는 그 뒤에 시작한다. 창 끝 Worker 생존, Host의 Worker 정지, 0 아닌 `worker_exit`(허용 11 포함), 새 프로세스는 mismatched다. 회수는 §6 (1)상 Verified가 될 수 없어 늘 blocked이며 회수 잠금을 쓴다. 이 case는 보조 증거이며 N-04는 child-deny로 판정하고, 늘 blocked인 회수 하위 항목만 N-04와 행을 막지 않는다(그 밖의 mismatched·blocked는 막는다, 2026-12-09 소유자 결정). foundation plan B-03b 6의 원래 정의(launcher 종료 뒤 시도)는 이력이다.
- Worker 생성 단계(Bootstrapping)의 실패는 거부 코드여도 refused가 아니다. 부분 자원이 남았을 수 있으므로 blocked다. refused는 probe·준비 단계 거부만이다.

crates/의 B-03·B-03b 코드는 후보 구현이며 runtime 미증명이다. 계약과의 차이는 [plan](plan.md) §2에서 B-04 전에 받아들이거나 고친다. B-02 순수 계약(C-03·C-04·C-11), C-12, C-06 Worker 의존 경계, 미지원 Host에서 C-08이 생성 없이 `UnsupportedHost`로 거부하는 동작, 행이 없으면 모든 case가 생성 전 거부되는 fail-closed를 회귀 없이 유지하며 검사를 약하게 바꿔 통과시키지 않는다.

