# native-gate 개발 계획

초안: 독립 감사와 사용자 승인 전. 승인 전에는 구현·실행 범위가 아니다.

- 기준일 2026-12-08. 상위 계약은 [intent](intent.md), [spec](spec.md), [workspace](../../specs/workspace.md), [ipc-protocol](../../specs/ipc-protocol.md)이고, 이 plan에는 명령과 기대 판정만 두고 결과를 쓰지 않는다. 진행 상태는 git 제외 `.work/devflow/native-gate.md`, 검토된 가린 검증 요약은 git 제외 증거 기록 `artifacts/native-gate/verification.md`에 둔다.
- foundation [plan](../local-codemode-foundation/plan.md) §7–§9(B-04–B-06)의 목적과 관문을 이어받는다. case·명령·기대 판정은 이 plan이 소유한다.

## 1. 범위·Git·실행 전 조건

- 브랜치와 BASE(foundation 종료 커밋)는 승인 때 소유자가 정하고 로컬 assignment(`.work/devflow/change.json`, contracts는 `docs/specs/{workspace,ipc-protocol,decisions}.md`)와 진행 상태에 적는다. 매 작업 전 checkout/BASE·dirty/ignored 입력을 확인하고 남의 작업(untracked 포함)을 보존한다. 자동 stage/commit/push와 공유 이력 변경은 하지 않는다.
- 실행 전 승인 정본 해시와 checkout을 확인하고 `change-check build native-gate`를 단독 실행한다. 명령이 없으면 NOT_RUN으로 기록하고 승인 범위 밖 구현을 시작하지 않는다. HOLD면 문서/정적 조사만 한다.
- 검토된 자체 코드와 신뢰 검토한 의존성만 실행한다. 예상 외 install/download·보안 설정 변경·무관한 데이터 접근이 보이면 멈춘다. VM·Windows Sandbox·WSL2·MicroVM·LPAC 우회는 도입하지 않는다. 의존성 추가·변경은 B-00b와 같은 신뢰 검토를 먼저 받는다.
- 장시간 실행은 `jobrun --timeout SEC -- ...`로 감독하고 끝나면 task 소유 프로세스 트리가 사라졌는지 확인한다. 자기가 시작한 프로세스만 정리한다.

## 2. 기존 구현과 계약 차이

대상 파일: sandbox `src/windows/{mod,policy,process,job,launcher,gate,canary}.rs`·`src/supervisor.rs`, protocol `src/lib.rs`(fixture 변형 목록), worker `src/{main,native_fixture,mitigation}.rs`, CLI `src/{main,doctor,conformance}.rs`와 `tests/native_conformance.rs`·`tests/fixtures/{n08-observe,n08-control}.ps1`, sandbox `tests/policy_contract.rs`, `.cargo/config.toml`, git 제외 `.local/config/{native-fixtures,gate-table}.json`(표는 아직 없음).

B-04 첫 Native 실행 전에 아래를 고친다. 계약으로 받아들인 차이(원래 1·2·3·5·6·7·11)는 spec §9로 옮겼다. 고치지 않은 차이가 남으면 관련 case는 실행하지 않는다. 번호는 원래 번호를 유지한다. 단 §2-18은 첫 smoke 관측으로만 풀 수 있으므로, 나머지 항목을 마친 뒤 smoke case를 관측 전용으로 실행할 수 있다. §2-18·§2-19 구현 전의 Native 실행 결과는 어느 N-* PASS의 근거도 아니다. §2-19 구현 뒤 smoke를 다시 관측 전용으로 실행하고, 그 결과로 §2-18 기준이 정상 경로에서 성립하는지 확인한 다음에만 다른 case로 넘어간다.

4. 시험 정책의 probe·prepare·run은 `ConformanceEntry`를 요구하고(spec §9), C-13이 시험 밖 `ConformanceEntry::open` 호출처가 CLI conformance 진입점 하나뿐임을 확인한다. spec §4와 [workspace](../../specs/workspace.md) §2의 수명주기 API 규칙(공개 raw spawn·정책 미검증 실행·상한 해제 없음, native_fixture·launcher 모드를 공개 run_code에 노출하지 않음)을 지킨다.
8. Worker 자체 hard stop(spec §9 값)을 모든 fixture에 둔다. foundation plan이 요구하므로 필수이고, 없으면 lifecycle-fault를 실행하지 않는다. C-12가 상한이 Host deadline보다 길고 harness보다 짧음과 hard stop 종료의 mismatched 판정을 단언한다.
9. manifest(spec §9 version 2)에 이미지 해시, fixture 자체 상한, case별 receiver 목록을 둔다. C-12가 누락·모르는·중복 필드, 해시 불일치 거부를 단언한다. 실제 manifest를 C-05 해시로 채우기(E-03) 전에는 C-09를 실행하지 않는다.
10. file-canary 공유 ACL·hard link·symbolic link 변형(spec §9)을 실행 디렉터리 안에서만 만든다. 준비하지 못한 변형의 N-02 세부는 BLOCKED다.
12. `policy.rs` `WindowsRelease`가 24H2·25H2만 분류하고 하한을 릴리스 공통 `revision >= 9278`로 비교해 26H2 PC를 미지원으로 거부한다. 26H2(`26300`) 분류와 릴리스별 하한을 넣고 `policy_contract.rs`에 다음을 단언한다: `classify(26300,"26H2")` 지원; 26H2+26100/26200, 24H2·25H2+26300 거부; 26H1+26300은 `Other`; ARM64+26H2 거부; 25H2+26100, 24H2+26200 거부; 26H2 revision 9457·9549 거부, 9550 허용; 24H2·25H2 9277 거부·9278 허용; 에디션 값이 달라도 판정이 같음.
13. SDK v1.2.0은 PSEC 생성 실패에 정책 실패 상세(경로 같은 자원 이름 포함 가능)를 붙이고, 지원 시 생성 플래그 0x2와 실험적 정책 결과 조회를 쓴다. spec §7 규칙에 맞춰 launcher stderr·Host 오류·CLI/doctor/conformance 출력·IPC `ErrorBody`가 상세를 내지 않게 하고, 합성 경로 marker를 launcher→Host→CLI로 흘리는 단위 검사와 모든 Native case와 C-08 출력에서 marker가 없음을 단언한다. 상세는 launcher가 `.local/runs/RUN_ID/` 진단 파일에만 쓴다. 새 생성 동작은 N-01–N-03에서 v1.2.0 산출물로만 판정한다.
14. 관문 행 키(`gate.rs`)에 edition이 있다. 키에서 빼고 실측 속성으로 옮기며 표 loader 시험을 고친다(intent §5 결정).
15. 새 case `registry-process`·`ipc-limits`·`crash`·`concurrent-isolation`·`n08-observe`·`host-nested`의 conformance ID·fixture·manifest 항목과 conformance 전용 동시 2 프로필이 없다. 구현과 이 §2 검토 전에는 해당 case를 실행하지 않는다.
16. `n08-observe` 관측기, 대조군 helper, `registry-process`·`concurrent-isolation`의 harness helper와 `hold` fixture는 새 자체 코드이므로 실행 전 정적 검토를 받는다. 실행별 진단 파일(§2-13)은 제품이 아니라 conformance harness가 회수 뒤 `.local/proofs/`로 옮기고 실행 디렉터리를 지운다.
17. P0 프로필에서 실행 중 두 번째 실행이 payload 전 거부되고 첫 실행이 영향받지 않음을 C-04 가짜 backend 단위 검사(거부 코드·사유)로 추가한다.
18. 정상 경로의 PSEC 환경·SDK Job 회수(`resources_released`) 기준이 없어 모든 회수가 Unknown이던 문제다(그동안 어떤 case도 matched가 될 수 없고 spec §9 회수 불확실 거부로 여러 fixture case는 첫 fixture 뒤 거부된다). 첫 smoke 관측과 SDK v1.2.0 정적 검토(대기 성공 = SDK Job 정리·`CloseProcessSecurityEnvironment` 뒤)로 기준과 정지 순서(Worker 먼저 종료)를 spec §6에 정했고 구현은 §2-19 b·c다. §2-19 뒤 smoke 재관측의 전후 snapshot으로 기준이 PSEC 자원 전체를 덮는지 확인한다.
19. 첫 smoke 관측 뒤 개정(2026-12-08 소유자 결정, intent §5). 구현 전에는 Native case를 실행하지 않는다.
   a. 토큰: `TokenFacts::acceptable`이 Host 사용자 SID의 계정 도메인 `-513`을 허용 그룹에 더한다(spec §3). C-12: 같은 도메인 `-513`(enabled) 허용, 다른 도메인 `-513`·같은 도메인 다른 RID 거부, Host 사용자가 정확히 `S-1-5-21-a-b-c-RID` 형식이 아니면(하위 권한 수·숫자 아님 포함) 더하지 않음. capability는 실행마다 `DeriveCapabilitySidsFromName("AgenticAppContainer")`로 계산한 SID 정확히 1개·속성 0x4만 허용하고(spec §3), `gate_set`에 `capability:SID:속성`을 넣는다. C-12: 같은 SID 0x4 허용, 0개·2개·다른 SID·다른 속성·계산 실패 거부.
   b. 정지·회수 순서(spec §6): Host가 실행을 끝낼 때 Worker를 먼저 끝내고(Ready 뒤 Worker 전용 Job, 그 전 Worker 핸들) launcher 자체 종료를 회수 deadline의 절반 안에서 기다린 뒤, 외부 종료 사실을 기록하고 전용 종료 코드로 외부 Job을 끝내 남은 deadline 안에서 Job 빔과 두 핸들 종료를 기다린다(0 ms 조회 금지). 감독 위반·출력 초과·취소·timeout·child-deny-launcher-exit 경로 모두 같은 순서를 쓴다. C-04 가짜 backend: 자체 종료가 절반을 넘으면 외부 종료·Unknown, 전체 deadline 초과는 Failed, 늦게 신호되는 핸들이 deadline 안이면 소멸; 경로별로 외부 종료 기록이 남음.
   c. `resources_released`(spec §6 네 조건과 판정 순위): Host가 생성 전 HKCU AppContainer `Mappings`·`Storage` 하위 키 이름 목록을 읽어 두고, 회수 때 Ready에서 기록한 SID로 `Mappings\<SID>`를, 그 `Moniker` 값으로 `Storage\<moniker>`를 대조한다(`Mappings` 항목이 없으면 `Storage` 이름 집합 차이). C-12: 조건별 참·거짓·읽기 실패 조합이 Verified·Failed·Unknown 순위대로 나뉨, 외부 종료·Host의 launcher 직접 종료·SID 없음·Worker 미식별·키 선존재는 Unknown, launcher 자체 비0 종료와 남은 `Storage\<moniker>`는 Failed.
   d. 보고(spec §9): `launcher_exit`, `ready_checks`, `token_detail`(사용자 SID 제외), `app_container`·`container_sid`, `reap` 세부, smoke `subtree_dacl`의 `modifiable_entries`(앱 패키지 그룹·capability SID 쓰기)·`unreadable_entries`(`readonlyN` 상대 경로). Ready 하위 검사는 모두 평가하고 연결은 넷이 성립할 때만 한다. C-12: 필드 존재, 경로에 드라이브 문자·사용자 경로 없음, 토큰 실패에도 이미지·완화 결과가 채워짐.
   e. 하위 트리 판정(spec §5): 최상위·하위 트리 DACL 검사가 §3 capability SID의 쓰기 ACE를 앱 패키지 그룹과 같이 센다(C-12: 그 SID 쓰기 ACE가 최상위면 거부, 하위면 modifiable 목록). launcher의 최상위 DACL 검사에서 SID 계산이 실패하면 `PolicyNotEnforceable`이다(C-12). refused→mismatched, reparse·상한 초과·검사 오류→blocked, modifiable·unreadable은 판정 불변. 보고서는 전체 검사 해시와 판정 해시(modifiable·unreadable·refused·reparse 목록만)를 함께 낸다. 행에는 판정 해시를 쓰고, B-04 smoke와 B-05 `n08-observe`의 smoke 재실행 판정 해시가 다르면 행을 쓰지 않는다. C-12가 이 표와 판정 해시가 목록 밖 ACE 변화에 무관함을 단언한다.
   f. N-02 junction(spec §9): harness가 `ro\junction`을 `deny`로 향하는 디렉터리 junction(mount point reparse, 표준 사용자 권한)으로 만들고 Worker가 `ro\junction\canary.txt` 읽기·쓰기를 각 1회 시도한다. `ro\sub\protected.txt`는 상속 차단 DACL(AAP와 spec §3 capability SID 쓰기 허용)로 만들고 Worker 쓰기 1회 시도가 거부돼야 한다. 파일 symlink 변형은 없애고 보고서에 NOT_APPLICABLE 사유를 적는다. C-12: 변형 목록, junction을 대상보다 먼저 지우고 대상 내용 보존, symlink 항목 부재, protected canary의 DACL이 상속 차단·AAP와 capability SID 쓰기 허용.
   g. N-08 관측기(§4 `n08-observe`): 프로세스·socket 조회를 Win32 API(`GetExtendedTcpTable`·`GetExtendedUdpTable` IPv4/IPv6 소유 PID 표, Toolhelp 스냅숏)로 바꾸고 주기 100 ms를 기본으로 한다. 한 바퀴가 주기의 2배를 넘으면 `gap` 이벤트를 남긴다. 관측기는 고정 명령 목록(smoke·cancel-timeout·crash C-09, C-08, n08-control)을 자기 Job(kill-on-close) 안에서 차례로 실행하고 Job 새 프로세스·종료 알림(completion port)으로 그 트리의 프로세스 생성을 기록한다. 알림은 전달이 보장되지 않으므로 관측기 Job의 `TotalProcesses`와 받은 새 프로세스 알림 수를 대조해 다르면 BLOCKED다. 대조군의 짧은 UDP socket은 200 ms 유지한다. 새 C# 조각을 포함한 두 스크립트는 실행 전 정적 검토(§2-16)를 받으며, 자동 검사가 없으므로 그 검토가 유일한 관문이다.

## 3. 명령

공통 조건: pwsh, 저장소 루트 cwd, Windows x64 MSVC target, Rust/Cargo `1.100.1`. 도구가 없으면 BLOCKED이고 무단 설치·전역 toolchain 변경은 하지 않는다. 파일이 없거나 선택 시험이 0개면 NOT_RUN/실패다.

| ID | 명령 | 판정 |
|---|---|---|
| C-00 | `git status --short` 및 승인 문서 `Get-FileHash -Algorithm SHA256` | 기존 작업·해시 확인, 비밀·광역 diff 출력 없음 |
| C-02 | `jobrun --timeout 120 -- cargo +1.100.1 fmt --all -- --check` | exit 0 |
| C-03 | `jobrun --timeout 600 -- cargo +1.100.1 test --locked -p codemode-protocol --test wire_contract` | 선택 시험 실제 실행·exit 0 |
| C-04 | `jobrun --timeout 600 -- cargo +1.100.1 test --locked -p codemode-sandbox --test policy_contract` | 순수 정책/수명주기, exit 0 |
| C-05 | `jobrun --timeout 900 -- cargo +1.100.1 build --locked --release --target x86_64-pc-windows-msvc -p codemode-cli -p codemode-worker` | 빈 텔레메트리 입력(force)으로 Release; 빌드만으로 Native PASS 아님 |
| C-06 | `cargo +1.100.1 tree --locked --target x86_64-pc-windows-msvc -p codemode-worker -e features` | Worker에 sandbox/MXC/MCP/auth 없음. Worker 단독·통합 빌드 산출물도 대조 |
| C-07 | `jobrun --timeout 600 -- cargo +1.100.1 clippy --locked --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings` | 전역 allow 없이 통과 |
| C-08 | `jobrun --timeout 60 -- target/x86_64-pc-windows-msvc/release/codemode.exe doctor --json` | 가린 OS/CPU/Host·SDK/tier·표 해시·행 일치, Worker 생성 없음. spec §2 규칙상 지원 조합이면 supported(행이 없으면 Ready 불가), 아니면 `UnsupportedHost` |
| C-09 | `jobrun --timeout 60 -- target/x86_64-pc-windows-msvc/release/codemode.exe conformance --case ID --manifest .local/config/native-fixtures.json` | 승인된 case 하나, ID는 §4 표의 고정 값; 임의 이미지/명령/경로/URL 없음. `ipc-limits`만 Worker 6개를 차례로 돌리므로 `--timeout 180` |
| C-10 | `jobrun --timeout 600 -- cargo +1.100.1 check --locked --workspace --target x86_64-pc-windows-msvc` | exit 0 |
| C-11 | `jobrun --timeout 600 -- cargo +1.100.1 test --locked -p codemode-protocol --test frame_memory` | 1 MiB decode 증폭 x24 미만; Native 증거 아님 |
| C-12 | `jobrun --timeout 600 -- cargo +1.100.1 test --locked --no-fail-fast -p codemode-sandbox --lib -p codemode-worker -p codemode-cli --bins --target x86_64-pc-windows-msvc` | 프로세스·Job·파일·socket 없는 단위 검사; Native 증거 아님 |
| C-13 | 아래 C-13 코드 블록(pwsh, 저장소 루트) | 출력이 정확히 1줄 `.\crates\codemode-cli\src\conformance.rs:N`(N은 `run` 진입점 줄)이다. 0줄·2줄 이상은 실패. `Self::open`·별칭 import·여러 줄 호출은 이 검사가 못 보므로 리뷰로 막는다 |

C-13:

```powershell
@(Get-ChildItem crates -Recurse -Filter *.rs | Select-String -Pattern 'ConformanceEntry::open\(' | Where-Object { $_.Path -notmatch '\\codemode-sandbox\\tests\\' } | ForEach-Object { '{0}:{1}' -f (Resolve-Path -Relative $_.Path), $_.LineNumber })
```

코드를 바꾸면 C-02–C-07, C-10–C-13을 다시 통과시키고 C-05 산출물(CLI·Worker·DLL·manifest) SHA-256과 features/toolchain/build env 종류를 기록한다. 입력이 바뀐 산출물에 이전 Native 증거를 승계하지 않는다.

## 4. 순서

**B-04 준비.** (1) 사용자가 하한 이상 Windows Update를 설치하고 Claude Code·Codex를 관리자 권한 없이(비상승) 연다. 모든 case는 이 세션에서 하며, 작업자는 시작 전에 `TokenElevation`이 false이고 무결성이 Medium인지 확인해 기록한다. 아니면 B-04는 BLOCKED다. (2) 작업자는 OS/edition/full build/CPU/Host/지원 수명주기를 읽기 전용으로 재확인하고 spec §2의 결정적 규칙으로 판정한다. 표에 없는 릴리스면 BLOCKED이고 하한을 새로 정하려면 소유자 결정이 필요하다. (3) 첫 smoke 전에 §5 "미확인 항목"을 확인 목록으로 삼고 case별로 관측할 항목을 정한다. (4) §2를 정리하고 C-05·C-08로 산출물·표 해시를 기록한다.

**B-04 case.** manifest는 제품이 만든 `.local/runs/RUN_ID/`의 canonical 경로·고정 case ID·고정 수신자·fixture 해시·자체 상한만 담는다. run ID는 Host가 발급하고 link/reparse 대상과 이미지/정책을 확인한다. 모든 case는 시험 정책으로 하고 smoke부터 한다.

| case / 관문 | 입력·제한 | 판정·불가 시 |
|---|---|---|
| `smoke` / N-01,05,06 | 고정 echo/정수 연산, 입출력 4 KiB 이하·1회, 자기 종료 | 실제 PSEC/Ready 뒤 payload, 정상 결과·회수. Ready 관측(외부 Job 목록, Worker 전용 Job, 두 Job 한도, Worker 토큰·이미지, 해시·파일 ID, 완화) 포함. 외부 Job `TotalProcesses`=2(콘솔 호스트·SDK helper 미포함)를 첫 smoke에서 확인한다. 다르면 spec §6에 따라 FAIL이고, 구조 변경은 별도 설계로 다룬다 |
| `file-canary` / N-02 | 소유 canary+공유 ACL·hard link·디렉터리 junction(표준 사용자 권한, §2-19 f), 고정 접근 각 1회, 변경은 canary에만 | 비격리 대조는 실제 읽고 씀, 격리는 deny. 기존 ACL 변경 금지. 준비 못 한 변형은 BLOCKED. 파일 symlink는 개발자 모드·권한이 필요해 NOT_APPLICABLE(R-02) |
| `network-loopback` / N-03 | 합성 IPv4/6 TCP/UDP receiver, 고정 1–3회·작은 바이트·짧은 deadline | receiver 정상 대조와 격리 무수신/OS 거부 모두 관측. LAN/DNS/외부/상속 socket/서비스를 대체하지 않음 |
| `ipc-handles` / N-03,05 | 자기 실행 pipe와 별도 task 소유 canary pipe/핸들(외부 pipe 열기 시도), 상속 가능한 합성 event, 합성 marker 변수; 대조군은 harness가 `bInheritHandles=TRUE`로 Worker 직접 생성 | 전용 채널만 통신, 불필요 handle/env 차단. 값은 로그에 노출하지 않음. 전수 열거 불가·구분 불가는 BLOCKED |
| `child-deny` / N-04 | 자체 helper 1개 기동 시도, helper는 출력 없이 1초 내 종료 | Worker 전용 Job 한도로 생성 자체가 거부돼야 PASS, 잠시 실행 뒤 죽으면 FAIL. shell/시스템 서비스 우회는 미증명 |
| `child-deny-launcher-exit` / N-04 | Ready 뒤 launcher 종료, 외부 Job 종료를 1초 늦춤(이 case 전용, 제품 동작 아님) | 같은 기준. Host가 launcher를 직접 끝내므로 회수는 spec §6상 항상 미확인이고 case는 항상 blocked다(필수 세부 여부는 intent §5 열린 결정) |
| `budget`(fixture `budget-memory`·`budget-output`) / N-06 | commit 128 MiB 초과 시도, Worker 전체 자체 commit 192 MiB 이내·1회; 출력 1 MiB+4 KiB 이내·1회 | 실제 commit과 오류/kill 관측. 자체 할당 상한 정지는 OS PASS 아님, 지표·여유 부족은 BLOCKED |
| `cancel-timeout` / N-07 | 고정 유한 연산, Host 실행 5초, Worker 자체 종료 25초 | 회수 5초 안 종료와 spec §6 회수 확인(Worker 먼저 종료)이어야 PASS. 25초 자체 종료는 보조일 뿐, 외부 관측 없으면 BLOCKED |
| `lifecycle-fault` / N-05,07 | 같은 Release conformance Host를 독립 controller가 단계 사건마다 종료, Worker 자체 hard stop(§2 8), PID·생성 시각 관측 | 창별 소멸/잔존. 자체 제한이 원자적 감독 실패를 가리면 FAIL/BLOCKED. launcher 내부 창의 정확한 주입은 BLOCKED(Release에 fault hook 없음). 독립 관측/중단 불가면 실행 안 함 |
| `registry-process` / N-04 | harness가 실행별로 만들고 지우는(비면 상위 `local-codemode-test`도 삭제) `HKCU\Software\local-codemode-test\RUN_ID` 키 읽기·쓰기 각 1회, harness가 만든 helper 프로세스 `OpenProcess` 1회, 전후 키·프로세스 snapshot | 비격리 대조는 성공, 격리는 거부. 실행별 제품 소유 키 외 레지스트리와 소유하지 않은 프로세스는 대상 아님. GUI·자격 증명 저장소는 초기 BLOCKED |
| `ipc-limits` / N-06 | Worker fixture가 실제 pipe로 길이 헤더가 프레임 상한+1바이트인 프레임(본문은 보내지 않아 출력 상한과 섞지 않음), 깊이 상한+1 JSON, 순서 위조 프레임, M0 ToolCall 프레임을 각 1회 보냄(ToolCall은 `VerificationFailed`); Host 입력 상한+1은 payload 전 거부. 큐 초과는 M0 도구 수 0이라 NOT_APPLICABLE(사유 기록) | Host decoder가 유한 실패·회수, 다음 실행 영향 없음. 순수 검사(C-03)만으로 대신하지 않음 |
| `crash` / N-07 | Worker fixture가 실행 중 0이 아닌 코드로 즉시 종료(access violation 아님, WER 개입 방지) | 결과 상태 crash, 외부 Job 빈 상태와 잔존 없음 확인 |
| `concurrent-isolation` / N-07 | conformance 전용 동시 2 프로필. (1) Worker A·B를 모두 Ready까지 올린 뒤 B를 `hold` fixture로 Start: 자기 AppContainer 이름 공간에 실행별 이름의 합성 event를 만들고 최대 4초(실행 deadline 5초 미만) 기다린 뒤 종료. (2) harness(비격리)가 Host가 Ready 때 조회한 B의 AppContainer SID로 그 event 경로를 열어 존재를 확인(양성 대조, 2초 안에 못 찾으면 BLOCKED). (3) hold 창 안에서 A의 Start에 B의 PID와 event 경로를 넣어 A가 `OpenProcess`(B)와 event 열기를 각 1회 시도하고 정확한 Win32 오류를 보고. (4) harness의 B `OpenProcess` 성공도 양성 대조로 기록. 시작 때 여유 commit 1 GiB 확인 | 두 시도 모두 `ERROR_ACCESS_DENIED`여야 PASS(없음·다른 오류는 PASS 아님), 교차 프레임 없음, 둘 다 회수, 두 AppContainer SID 기록. 같은 SID면 FAIL 후보로 기록하고 세션당 상한 상향 보류. P0 두 번째 실행 거부는 §2-17의 C-04 단위 검사로 단언 |

- 시간: P0 준비 10초/실행 5초/회수 5초, harness 30초, 외부 `jobrun` 60초(C-09 `ipc-limits` 180초, B-05 `n08-observe`는 별도 값). 자체·외부 상한은 제품 집행 정책을 넓히지 않는다.
- 메모리 case(`budget`·`concurrent-isolation`)는 시작 때 여유 commit 1 GiB 이상과 부하를 읽기 전용으로 확인하고, 부족·측정 불가면 BLOCKED다. 192 MiB(base 포함)를 보장할 수 없으면 실행하지 않는다.
- 관리자 Host: 사용자가 관리자 터미널을 연 경우에만 `smoke`를 한 번 더 하고 토큰 종류를 기록한다. 기대는 Ready 충족 또는 payload 전 명시 거부이며 지원표·행을 나누지 않고 비상승 세션 결과를 대신하지 않는다.
- helper·receiver는 소유권·PID/생성 시각·종료 방법을 먼저 기록하고 끝난 뒤 프로세스·핸들·디렉터리 잔존을 확인한다. 대조군은 같은 고정 코드·입력·합성 대상에만 하고 비격리 실행 경로를 제품 API에 넣지 않는다. 기존 Host나 다른 세션 프로세스를 이름으로 정리하지 않는다.
- 관문별 결과는 증거 기록 ledger에 쓰고 독립 검토를 받는다. 행은 N-08/09까지 필요하므로 B-06에서만 쓴다.
- 초기 BLOCKED/NOT_RUN: UNC·다른 볼륨/장치·LAN/DNS/외부·시스템 서비스 우회·다른 프로세스/GUI/credential store·기업 정책·추가 Host/에디션/빌드·clean package. 실제 자격 증명이나 무관한 대상으로 채우지 않고 NOT_APPLICABLE로 바꾸지 않는다. 임의 생성 코드·비신뢰 타사 코드·탈출 exploit은 실행하지 않는다.

**B-05 case.** 아래 두 case는 B-05에서만 한다.

| case / 관문 | 입력·제한 | 판정·불가 시 |
|---|---|---|
| `n08-observe` / N-08 | 같은 Release로 smoke·cancel-timeout·crash case와 C-08을 다시 실행(행 부재 P0 거부는 P0 실행 명령이 없으므로 C-08 doctor의 행 부재·Ready 불가 보고로 대신한다). 비상승 세션 관측기(§2-19 g: Win32 API로 소유 PID의 TCP/UDP endpoint·프로세스·launcher 로드 모듈 목록을 100 ms 주기로 조회하고 주기 2배 초과 바퀴는 `gap`으로 기록, 고정 명령을 자기 Job 안에서 실행해 Job 새 프로세스 알림으로 프로세스 생성을 기록하고 Job `TotalProcesses`와 대조), 종료 뒤 관측 60초를 포함한 관측기 자체 상한 240초, `jobrun --timeout 360`. 대조군(같은 Job 안): 자체 helper의 loopback UDP socket 5초 유지+송신 1회, 열고 보내고 200 ms 유지 뒤 닫는 socket 10회, 짧게 끝나는 자식 프로세스 10회. launcher·Worker 쪽 프로세스 생성은 외부 Job `TotalProcesses`로 따로 센다 | 목적지와 무관하게 제품 PID에 귀속된 socket·예상 밖 프로세스가 하나라도 보이면 FAIL. PASS 조건: 비라우팅 빌드 증거(§7), 긴 대조군 검출, 짧은 socket·프로세스 대조군 검출 각 9/10 이상, 실행 구간에 `gap` 없음, 외부 Job `TotalProcesses` 2, 제품 귀속 socket·자식 없음. 검출률 미달·관측 공백은 BLOCKED. 검출률 아래의 짧은 활동은 관측하지 못한 한계로 증거 기록의 PASS 항목에 명시하며 이 조건을 모두 만족하면 N-08 PASS로 행을 막지 않는다 |
| `host-nested` / N-09 | 사용자가 설치된 두 Host(Claude Code·Codex)의 셸에서 작업자가 준 고정 C-09 형식(`jobrun`) `host-nested` case 명령(smoke fixture, 저장소 `crates/codemode-cli/tests/fixtures/host-nested.ps1`)을 직접 실행. 작업자는 자격 증명을 다루지 않음. 상위 Job 여부·Host 버전/모드·로드 모듈 기록 | Ready와 같은 제한, 또는 payload 전 명시 거부. 상위 제한 완화·이탈 없음 |

**B-05.** N-08: 제품/SDK/helper의 source·build routing과 성공·오류·cancel/crash·지연 종료 경로를 같은 Release로 대조한다. 진단 payload는 만들지 않고 합성 성공/오류만 유발한다. 관측기는 제품 프로세스·위임 경로에 귀속된 시도와 실제 송신을 구분하고 독립 합성 송신 대조군으로 동작을 보인다. 관리자 권한 없는 비상승 세션의 관측 도구와 지연 관측 창을 먼저 정적으로 정하고 프로세스/네트워크 효과·대조군을 명시한 뒤에만 실행한다. 관리자 ETW/pktmon/서비스·드라이버 설치·방화벽 완화가 필요하면 실행하지 않고 BLOCKED로 둔다. 관측하지 않은 영역을 포함해 PASS를 선언하지 않으며, Worker loopback 차단이나 source flag로 Host SDK 무전송을 대신하지 않는다. OS/다른 앱의 독자 telemetry와 제품 경로를 구분한다. N-09: 설치된 두 Host의 정확한 버전/모드·상위 Job/샌드박스에서 같은 고정 fixture만 검증하고, 상위 경계 안 집행이 불가능하면 명시 거부한다. Host 전역 보안/진단 설정은 바꾸지 않는다. raw trace에 경로·계정·비밀이 섞이지 않게 수집 범위를 정한다.

**B-06.** 증거 기록(추가만 하고 고치지 않음)에 관문별 가린 요약(fixture·명령·artifact·대조군·관측·판정·미증명 이유)과 R-15·AC-N2(foundation AC-09)·E-01–E-07 확인을 남긴다. 같은 키로 N-01–N-09가 모두 PASS이고 독립 검토를 마쳤을 때만, 사용자 UI 승인 뒤 작업자가 conformance 보고서의 키·해시로 행을 쓴다. 일부 smoke/deny 성공, 자체 timer, 미지원 거부, SDK source review는 전체 PASS가 아니다. 못 한 필수 항목이 있으면 부분 결과로 닫고 M1–M5는 HOLD, Broker 트랙 선행 여부를 UI로 묻는다. VM·추가 장비·허용 범위 확대를 작업자가 자동 도입하지 않는다. 통과해도 생성 코드 실행은 별도 범위 승인 뒤다. 증거 기록과 관문 인정표는 git 제외이므로, 행 승인 요청에는 증거 기록의 SHA-256을, 행을 쓴 뒤 종료 커밋 메시지에는 증거 기록과 관문 인정표의 SHA-256을 남기고 검토자는 로컬에서 대조한다.

## 5. 위험과 의존

- 의존: 사용자 OS 업데이트, 고정 MXC SDK v1.2.0(`d666552`, B-00b 기준 차이 신뢰 검토 결과는 증거 기록, 이후 lock 불변), 설치된 MSVC BuildTools, `jobrun`.
- 위험: 아래 "미확인 항목"이 위험 목록이다(외부 Job 상속, Host 관측 권한, 이미지 잠금, System32 DACL 등). 각각 BLOCKED/FAIL로 기록하고 설계 재검토나 소유자 결정으로 넘기며 기준을 낮추지 않는다.

### 미확인 항목

foundation B-03·B-03b에서 넘겨받은 B-04 실측 항목이다. 모두 UNKNOWN이며 확인 전에는 관련 관문을 PASS로 두지 않는다.

- 외부 Job·프로세스
  - PSEC Worker가 launcher의 외부 Job을 상속하는가.
  - conhost나 PSEC helper가 활성 2에 들어가는가.
  - launcher와 mxc-sdk가 128 MiB commit 안에서 동작하는가.
  - Worker가 launcher의 직접 자식인가(SDK의 중간 프로세스·부모 지정 속성 여부).
  - 활성 한도로 거부된 자식이 `TotalProcesses`를 올리는가(`TotalTerminatedProcesses`도 기록). 올리면 child-deny가 거짓 mismatched가 된다.
  - 같은 tick 종료 시각 때문에 정상 실행이 거짓 음성이 되는 빈도.
  - `resources_released` 기준(spec §6)이 PSEC 자원 전체를 덮는가(§2-19 뒤 smoke 재관측의 전후 snapshot). Worker 먼저 종료한 뒤 launcher가 회수 deadline 절반 안에 스스로 끝나는가. Host 사망(lifecycle-fault)은 SDK 정리가 돌지 않아 미확인이고 판정 수단은 별도로 정한다.
  - launcher가 죽으면 SDK Job(kill-on-close)이 Worker도 끝내는가. 끝내면 child-deny-launcher-exit는 계속 blocked다.
  - launcher가 없어진 뒤 Worker의 stderr 쓰기가 실패하는가.
  - Host가 AppContainer Worker의 생성 시각을 읽을 수 있는가.
- Host 관측·Ready
  - Host가 AppContainer Worker를 열고, Worker 전용 Job에 넣고, 토큰과 `GetProcessMitigationPolicy`를 조회할 수 있는가. 못 하면 Ready는 항상 거부된다.
  - 실제 토큰에서 정할 그룹·권한 허용 목록. Microsoft 계정 그룹 S-1-11-96-*은 현재 거부한다. 계정 도메인 `-513`과 PSEC의 `AgenticAppContainer` capability 1개는 spec §3대로 허용한다.
  - OS가 `AgenticAppContainer` capability SID에 준 자원(서비스·RPC·named pipe·장치·레지스트리·broker COM)은 어떤 시험도 열거하지 않으므로 확인하지 않은 남은 위험이다(spec §3). 읽기 전용 열거 검사를 더할지는 B-06 전에 소유자에게 묻는다.
  - 상승 토큰에서 파생된 AppContainer 토큰의 그룹·권한(spec §3).
  - Worker 토큰 속성이 실행마다 안정적인가.
  - AppContainer Worker의 이미지 경로를 다시 열어 얻은 파일 ID가 잠근 핸들과 같은가.
  - 공유 거부로 잠근 이미지에서 CreateProcess와 PSEC spawn이 되는가. 안 되면 잠금 방식을 다시 정한다.
  - BCRYPT SHA-256 의사 핸들이 대상 빌드에서 동작하는가.
  - SDK나 panic 출력이 launcher의 첫 stderr 줄(`codemode-launcher denied-roots`)보다 먼저 나오는가. 그러면 Ready가 거부된다.
- 이미지 로딩
  - Worker가 AppContainer 안에서 ImageLoad 완화와 `SetDefaultDllDirectories`를 적용할 수 있는가.
  - Release Worker의 정적 import 목록.
- 파일
  - readonly 재개방 목록이 System32로 충분한가. 루트 deny 아래 재개방이 동작하는가. PSEC가 드라이브 루트 deny를 받는가.
  - 문자 없는 볼륨·폴더 마운트·UNC 경로를 어떻게 다룰지.
  - System32 최상위 DACL에 앱 패키지 쓰기 권한이 없는가. 있으면 모든 실행이 거부된다.
  - N-08: §2-19 g 관측기(100 ms 주기)도 약 110 ms보다 짧게 사는 socket은 검출을 보장하지 못하며 증거 기록의 PASS 항목에 한계로 적는다. 관측기 Job 안의 제품 Host가 외부 Job을 중첩해 만들 수 있는가, 중첩 Job(제품 외부·SDK·Worker 전용) 안 프로세스의 새 프로세스 알림이 관측기 Job에 전달되는가를 실측한다(ETW 같은 관리자 도구는 쓰지 않는다).
  - file-canary junction 변형을 PSEC가 deny 경로로 막는가(§2-19 f). 파일 symlink는 개발자 모드를 전제로 삼지 않으므로 NOT_APPLICABLE이다(R-02, 2026-12-08 소유자 결정).
  - 비상승 세션이 읽지 못한 System32 하위 항목과 앱 패키지 쓰기 항목은 spec §5대로 목록·해시로만 보고하고, 쓰기 차단은 N-02 `ro` 확인에 기댄다(2026-12-08 소유자 결정).
  - AC 쓰기 ACL이 있는 `ro`를 PSEC가 readonly로 받아 쓰기를 막는가.
  - `\\?\` 경로를 `GetNamedSecurityInfoW`·`CreateDirectoryW`가 받는가.
  - 실제 실행에서 canary와 receiver가 정리되는가.
- SDK v1.2.0
  - 동시에 만든 PSEC 컨테이너가 서로 다른 AppContainer SID를 받는가. 같으면 교차 격리는 FAIL 후보이며 세션당 상한 상향을 보류한다.
  - launcher 안 텔레메트리 동의 조회의 COM 초기화가 프로세스 생성·DLL 로딩·네트워크·128 MiB commit에 주는 영향(N-08·N-09 관측 범위에 포함).
  - 실행마다 도는 SDK 생성 진단 출력이 launcher 첫 stderr 줄보다 먼저 나오는가.
  - PSEC가 드라이브 루트 deny를 `C:\`와 `\\?\` 형식 모두로 받는가.
- 환경·IPC
  - 빈 `LOCALAPPDATA`와 `SystemRoot`만 있는 환경으로 SDK가 동작하는가.
  - SDK가 Worker pipe 쓰기 끝을 닫는가. PSEC helper가 pipe 핸들을 복제해 쥐는가.
  - 표준 핸들 상속 해제가 SDK 중계에 영향을 주는가. std `Command`의 핸들 상속.
  - StrictHandleCheck 비트 해석이 맞는가.
  - ipc-handles: 다른 AppContainer 앱이 시험 pipe에 연결하면 거짓 mismatch가 날 수 있다.
- 자원·네트워크
  - 외부 Job의 최대 commit이 Worker 할당을 예상대로 반영하는가. 128 MiB 한도에서 `try_reserve`가 실패하는가. Worker 기본 commit.
  - 격리된 UDP `send_to`가 실패하는가, 조용히 버려지는가(현재 기대는 실패).


## 6. 증거·실패 대응·완료

- 원시 증거는 비밀 없이 `.local/proofs/native-gate/`, 설정은 `.local/config/`, 실행 자원은 `.local/runs/`에 둔다. 증거 기록에는 ID·source/lock/features/toolchain/target·binary/정책/fixture 해시·환경/권한/Host·명령/exit·입력/예상 효과·대조군·관측·자체 상한 작동·정리·한계·판정만 둔다. 커밋·전송은 자동으로 하지 않는다.
- 실패 시 입력/환경·부분 효과·task 소유 프로세스 트리를 확인하고 정리를 증명한 뒤에만 재시도한다. 같은 finding에서 두 번 보완해도 실패하면 설계/계획으로 되돌린다. 입력 불변의 성공은 반복하지 않는다. cleanup 불명/실패면 다음 Native 실행을 막는다.
- CI는 구성하지 않으며 generic CI green으로 Native 증거를 대신하지 않는다.
- 완료는 B-06 정산·독립 리뷰·사용자 확인이다. 계획이나 정적 검토의 완료를 관문 PASS로 바꾸지 않는다.
