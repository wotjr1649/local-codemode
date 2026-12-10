# maint-2026-12 기술 계약

상태: 초안(소유자 승인 전). 요구사항은 [intent](intent.md)다. 바뀌는 계약은 §6이며, 관문 행 규칙·판정·작성 주체는 [native-gate §4](../../specs/native-gate.md#4-기능-인정)가 계속 소유한다.

## 1. 의존성 갱신

세 단위를 따로 정적 검토한다(lock 해석·소스 내려받기·의존 트리 조회·권고 대조는 crate 코드를 실행하지 않는다). 소유자가 검토 결과를 UI로 승인하기 전에는 새 lock으로 빌드·검사하지 않는다(build script·proc macro가 실행된다).

- **U-1 호환 갱신:** `cargo +1.100.1 update`로 semver 호환 갱신을 모두 반영한다. 설계 시점 목록은 16건이며(serde_json 1.0.157이 intent의 권고 3건을, serde 계열 1.0.230이 yank를 해소한다) 목록은 증거 기록에 둔다. 빌드 때 목록이 달라졌으면 달라진 목록 전체를 검토한다.
- **U-2 windows-sys:** workspace 의존을 `0.101.0`으로 바꾸고 feature 목록은 그대로 둔다(16개 모두 0.101.0에 있다). mio·schannel이 쓰는 0.61 계열은 그 crate가 올릴 때까지 lock에 함께 남는다. FFI 검토: codemode-sandbox가 쓰는 windows-sys 항목(함수·상수·구조체·형식·별칭) 각각의 정의를 두 판의 소스에서 대조해 차이를 모두 나열하고 판정한다. 소스 변경은 경로·형식 이름 조정처럼 의미가 같은 것만 허용한다. 서명·값·구조체 배치·호출 규약·링크 방식(windows-link)이 달라진 항목이 있으면 HOLD하고 소유자에게 묻는다.
- **U-3 mxc-sdk:** `d666552`(v1.2.0)를 유지한다. 검토 기록에는 main과의 차이(미릴리스 커밋 수, PSEC 관련 경로)만 남긴다.
- **검토 항목([product §7](../../specs/product.md#7-개발-운영)):** 바뀐 crate마다 출처·checksum·라이선스·공개 권고, 실행되는 빌드 코드(build script·proc macro)의 소스 차이, 제품 이미지에 들어가는 코드의 unsafe·FFI·파일·네트워크·프로세스 효과 차이. Worker 빌드 트리의 crate 이름 집합은 바뀌지 않는다([workspace §2](../../specs/workspace.md#2-cargo와-패키지-경계)).
- **권고 검사:** 갱신 뒤 `cargo deny check -D yanked advisories`(설정 파일 없음)가 통과한다.
- rquickjs·toolchain은 바꾸지 않는다(빌드 때 새 판은 기록만).

## 2. 재관문 스크립트

이 절과 §4의 `drive-change` 단계는 마감 때 새 계약 `docs/specs/regate.md`(제목 `# 재관문 절차`)의 본문이 된다.

- **목적·시기:** 이미지 해시나 OS 키(UBR 포함)가 바뀌어 행을 다시 얻을 때 쓰며, 시기는 [product §7](../../specs/product.md#7-개발-운영)을 따른다.
- **도구:** 추적 스크립트 `scripts/regate.ps1`(pwsh 7). 제품 바이너리에 들어가지 않아 고쳐도 행에 영향이 없고, 고치면 실행 전 정적 검토를 다시 한다. 호출은 `-Step <단계> [-Run <ID>] [-HostName claude|codex] [-DraftSha256 <hex>]` 또는 단독 `-SelfTest`다. `-Run`은 `^\d{8}T\d{6}Z-[0-9a-f]{7}$`만 받는다.
- **공통 규칙:**
  - 저장소 루트는 스크립트 위치로 정한다. 상승(`TokenElevation`)·Administrators 역할·Medium 초과 무결성이면 아무것도 하지 않고 끝난다.
  - 외부 명령은 모두 `jobrun --timeout N --`으로 감독한다. 자식 환경에서 `CC`·`CXX`·`CFLAGS`·`CXXFLAGS`·`RUSTFLAGS`·`CARGO_ENCODED_RUSTFLAGS`·`CARGO_BUILD_RUSTFLAGS`·`RUSTC_WRAPPER`·`RUSTC_WORKSPACE_WRAPPER`를 지운다.
  - 스크립트가 직접 쓰는 곳은 실행 디렉터리 `.local/proofs/regate/<ID>/`, `.local/config/native-fixtures.json`(build), `.local/config/gate-table.json`(apply), `drive-change`의 `.local/tmp/subst-<ID>/`와 그 매핑뿐이다. 두 설정 파일은 바꾸기 전 내용을 실행 디렉터리에 남긴다. 부르는 고정 도구는 각자 정해진 곳에 쓴다(cargo `target/`, 제품 `.local/runs`, n08 관측기 `.local/proofs/native-gate/n08/`, 소유자의 elevated-host `.local/proofs/elevated-host/`).
  - 잠금(`cleanup-uncertain*`·`stale-gate-row`)과 `.local/runs` 항목은 지우지 않는다. 상승 실행·소유자 Ctrl-C·잠금 삭제·행 승인은 소유자 몫이다.
  - 표준 출력은 단계 판정·상대 경로·다음 안내·초안 SHA-256뿐이다.
  - 단계 결과는 `<ID>/state.json`에 덧붙인다. 선행 단계가 PASS가 아니면 시작하지 않는다. build 뒤 단계는 시작할 때 Release 두 이미지를 다시 해시해 build 기록과 다르면 FAIL이다.
- **단계(순서):**
  1. `preflight`: 비상승·Medium, `git status --porcelain` 빈 출력, toolchain 1.100.1, 잠금 없음, `codemode*` 프로세스 없음, 재시작 대기 키(HKLM `…\WindowsUpdate\Auto Update\RebootRequired`, `…\Component Based Servicing\RebootPending`) 없음을 확인하고 HEAD와 실행 ID(`<UTC yyyyMMddTHHmmssZ>-<커밋 7자>`)를 만든다. 재시작 대기 키 검사는 재시작 뒤 곧 무효가 될 행을 모으지 않기 위한 정비 조건이며 격리 안전 조건이 아니다. Windows Update의 설치 대기·최신 여부는 확인하지 않고 온라인 조회도 하지 않는다. 월간 창 확인(mxc 릴리스, Dependabot PR·alerts, rquickjs·toolchain·rmcp 새 판)도 이때 기록한다.
  2. `build`: Release를 빌드하고([native-gate plan](../native-gate/plan.md#3-명령) C-05), `cargo clean --locked --release --target x86_64-pc-windows-msvc -p rquickjs-sys -p codemode-worker -p codemode-cli` 뒤 다시 빌드한 두 결과의 SHA-256이 같아야 한다. 같으면 두 해시를 기록하고 manifest `images`를 바꾼다.
  3. `static`: C-02–C-04, C-06, C-07, C-10–C-13, C-16, C-18, C-20([native-gate plan §3](../native-gate/plan.md#3-명령), [run-code-slice plan](../run-code-slice/plan.md#명령과-기대-단언)), N-08 비라우팅 빌드 증거(`.cargo/config.toml`의 빈 `MXC_TELEMETRY_COMPONENT_PATH` force, Release 산출물 확인으로 출력 트리에 텔레메트리 DLL 없음, 생성 provider 정의는 mxc-sdk rev·build script 불변으로 잇는다), `cargo deny check -D yanked advisories`(권고 DB를 네트워크로 받는다). 기준선(C-06 Worker 트리 crate 이름, C-16 직전 행 Worker import DLL, C-18 CFG·CET 표식)은 스크립트에 고정한다.
  4. `cases`: 행 전 거부(C-08이 Ready가 아니고 `row_matched` false, C-17 `echo`가 `rejected`·`MissingCapability`·stage `Probed`·exit 1)를 확인한 뒤 비상승 case를 고정 순서(smoke, file-canary, network-loopback, ipc-handles, child-deny, budget, cancel-timeout, registry-process, ipc-limits, crash, concurrent-isolation, capability-grants, child-deny-launcher-exit)와 native-gate plan C-09의 시간 상한으로 실행한다. case마다 전후 잔여물 snapshot(`residue-snapshot.ps1`)을 찍고, child-deny-launcher-exit는 끝나고 10초 뒤 한 번 더 찍는다. case 판정이 `matched`, 보고서 키가 build 키와 같음, 전후 snapshot이 시각 필드 밖에서 같음(child-deny-launcher-exit는 `cleanup-uncertain*` 잠금 항목만 차이로 허용)이어야 다음 case로 가며, 처음 어긋난 곳에서 멈춘다. 단, case 직후 snapshot의 차이가 `acno`뿐이고 바뀐 항목이 모두 그 보고서 실행의 `container_sid`이면(OS의 AppContainer 이름 객체 정리 지연) 5초 간격으로 최대 30초 다시 찍어 실행 전과 같아질 때 같다고 보고, 차이와 걸린 시간을 기록한다(2026-12-10 소유자 결정). 그 잠금은 소유자가 snapshot을 확인한 뒤 지운다.
  5. `lifecycle`: 잠금이 없을 때 lifecycle-fault를 같은 규칙으로 실행한다. 단, 직후 snapshot의 차이가 `runs`뿐이고 사라진 항목 없이 새 항목이 보고서 마지막 표본의 `run_id` 디렉터리 하나(`deny-list.txt`만 있음)이면 강제 종료된 마지막 표본 Host의 설계상 잔여물로 기록하고, 이어서 smoke를 한 번 더 실행해 matched·키 일치·`stale_runs_removed`가 정확히 그 run ID·snapshot이 lifecycle-fault 실행 전과 같아야(4단계의 자기 `container_sid` `acno` 재확인 적용) 통과한다(2026-12-10 소유자 결정).
  6. `n08`: 관측기를 `jobrun --timeout 360`으로 최대 3회 실행해 통과한 실행 2회를 모은다. 실행마다 관측기 출력 디렉터리의 전후 목록 차이로 그 실행의 파일을 고른다. 통과는 summary `verdict_hint`가 `review:`로 시작하고 `gap_count`·`product_sockets`·`unexpected_product_processes`가 0인 것이다.
  7. `host-nested -HostName claude|codex`: 그 Host 앱의 셸에서 host-nested fixture를 실행해 출력을 기록하고, 든 보고서 판정이 `matched`여야 한다. 두 Host 모두 한다.
  8. 소유자 단계: 관리자 터미널의 기존 고정 fixture `elevated-host.ps1`(2단계 Ctrl-C 포함, 기대 `0xC000013A`)와 일반 터미널의 `ctrlc` 단계(Enter 뒤 cancel-timeout, 약 2초 뒤 소유자 Ctrl-C 한 번, 기대 `0xC000013A`, 시작 전 분기로 끝나면 다시 한다).
  9. `draft`: 아래 규칙으로 행 초안과 관문별 증거 목록을 만든다. 미충족이 하나라도 있으면 초안 없이 미충족 목록만 내고 실패한다.
  10. 리드가 아닌 독립 검토와 소유자 UI 승인(초안 SHA-256 지정).
  11. `apply -DraftSha256 <hex>`: 초안 SHA-256이 지정 값과 같고, Release가 build와 같고, 증거 목록 파일과 그 안의 각 파일 SHA-256이 초안 때와 같을 때만, 초안에 `approved_at`(현재 시각, 시간대 포함 ISO 8601)만 채운 행 하나로 표(`{"version":1,"rows":[행]}`)를 바꿔 쓴다(같은 디렉터리 임시 파일 뒤 교체). 이어 C-08이 Ready·`row_matched`여야 하고 표 SHA-256을 기록한다. Ready가 아니거나 doctor가 `stale-gate-row`를 쓰면 멈추고 소유자에게 묻는다.
  12. `post`: C-17 고정 fixture 7개를 실행 전 SHA-256을 기록하고 [run-code-slice plan](../run-code-slice/plan.md#명령과-기대-단언) C-17 표와 §4 `wait` 기대대로 확인한다. 소유자가 관리자 터미널에서 실행한 C-17 `echo`(스크립트가 안내하는 명령, 출력은 `<ID>/elevated-echo.json`)가 `completed`·`verified`여야 한다.
  13. `drive-change`(선택, 실행마다 소유자 승인): §4.
- **행 초안 규칙:** 증거는 이 실행의 conformance 보고서, build 뒤 만든 elevated-host 기록과 같은 시각의 cancel-timeout 기록, `ctrlc`·host-nested 기록, 고른 n08 기록이다. 든 conformance 보고서의 키가 모두 build 키와 같아야 한다.
  - `key`: 보고서 키. `edition`·`drive_types`: doctor. `worker_token`: Ready에 이른 실행의 Worker 토큰 집합(모두 같음). `subtree_dacl_sha256`·`deny_list`: 하위 트리 검사가 있는 보고서의 판정 해시와, modifiable·unreadable 경로(루트 레이블 포함)를 UTF-8 바이트 순 정렬·중복 제거한 목록(모두 같음). `host_token_kinds`: 보고서 Host 토큰 종류(null은 건너뛰고 하나 이상)의 정렬된 합집합(표가 받는 값만, 아니면 미충족). `parent_job`·관문별 `ledger`: 직전 행에서 잇는다(직전 행이 없으면 미충족). `approved_at`: `null`.
  - `gates`: N-01–N-09 순서. 관문마다 그 관문을 `gates`에 담은 보고서가 든 증거 파일(n08 기록은 N-08, host-nested 기록은 N-09)의 `<SHA-256>  <저장소 상대 경로>` 줄을 경로 순으로 쓴 `<ID>/evidence-N-0x.txt`의 SHA-256. 증거가 없는 관문은 미충족이다.
  - 함께 내는 것: 직전 행과의 필드별 같음·다름(키·증거 해시 밖의 다름은 검토자가 판정), host-nested 기록의 상위 Job 소속(`parent_job` 대조용), 공개용 요약(단계와 판정 수만).
- **자체 시험 `-SelfTest`:** 합성 보고서로 초안 규칙(필드 추출, 서로 다른 토큰 집합·키는 미충족, UTF-8 바이트 순 정렬, 증거 목록 형식, 직전 행 없음은 미충족, 표가 받지 않는 토큰 종류는 미충족), 초안·증거 SHA-256 불일치 거부, `-Run` 형식 거부, 구문 분석을 확인한다. 제품을 실행하지 않고 설정 파일을 쓰지 않으며 임시 디렉터리는 끝나면 지운다.
- **증거:** 원시 기록은 `.local/proofs/regate/<ID>/`, 가린 요약과 표 SHA-256은 해당 change의 `artifacts/<id>/verification.md`에 둔다. 공개 이력에는 공개용 요약만 둔다([AGENTS.md](../../../AGENTS.md) 공개 규칙).

## 3. n08 관측기 예열

- 예열은 stopwatch 시작 전, 어떤 바퀴에도 들지 않는 곳에서 한다. 관측 조회(`Procs`, `Socks`, `Modules`, `CreationTime`, `OpenError`)를 관측기 자신의 PID로 한 번씩 불러 결과를 버리고, 명령 시작 경로는 프로세스를 만들지 않고 거친다: Job 없이, 출력 `NUL`로, 관측기 출력 디렉터리 안의 존재하지 않는 고정 절대 경로(따옴표)로 `Start`를 한 번 불러 파일 없음 오류를 확인한다(다른 결과면 관측기는 BLOCKED로 끝난다). 소요 ms를 담은 `warmup` 사건을 적는다.
- 루프는 명령 없이 빈 바퀴 2개를 같은 gap 규칙으로 돈 뒤 첫 명령을 시작한다.
- 바꾸지 않는 것: 주기(100 ms), 첫 바퀴부터 적용하는 2배 gap 규칙, 고정 명령 목록, 자체 상한(240초·관측 60초·명령 60초), 출력 위치와 기존 사건·summary 형식, BLOCKED 규칙. 예열은 프로세스를 만들거나 socket을 열지 않는다.
- 머리 주석에 예열을 적는다. 고친 스크립트는 실행 전 정적 검토를 다시 받는다.

## 4. `wait` fixture와 드라이브 변경 시험

- **fixture:** `crates/codemode-cli/tests/fixtures/run-code/wait.js`. 머리 주석 한 줄 뒤 `Date.now()` 기준 2500 ms 바쁜 대기를 하고 완료 값 `"waited"`를 낸다(엔진 4초 중단·Host 5초 deadline 안, 다른 API 없음). C-17 기대: `completed`, cleanup `verified`, value `"waited"`, calls `[]`, exit 0.
- **`drive-change` 단계:** 새 행으로 `post`가 PASS인 뒤, 비상승 세션에서 소유자 승인이 있을 때만 한다.
  - 준비: 잠금·`codemode-worker` 프로세스 없음. 문자는 `Z`부터 `D`까지 거꾸로 훑어 논리 드라이브와 `subst` 목록에 없는 첫 문자다. 대상은 새 빈 디렉터리 `.local/tmp/subst-<ID>/`이고, 그 유효 ACE가 ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES·capability SID(`S-1-15-3-*`)에 아무 권한도 주지 않아야 한다(아니면 BLOCKED).
  - 실행: C-17 형식으로 `wait`를 시작하고, 시작 전에 없던 `codemode-worker` 프로세스가 보이면(50 ms 간격, 준비 deadline과 같은 10초 안) 그 문자에 `subst`로 대상을 붙인다. 보이지 않거나 `subst`가 실패하면 붙이지 않고 BLOCKED다. 붙인 뒤 문자 루트가 보이는지 확인하고, `codemode.exe`가 끝날 때까지 기다린다.
  - 정리: `finally`에서 그 문자의 매핑이 이 실행의 대상을 가리킬 때만 `subst <문자>: /d`로 떼고(남의 매핑은 건드리지 않고 FAIL로 기록), 문자가 사라졌는지 확인한 뒤 빈 대상 디렉터리를 지운다. 매핑이 남았으면 FAIL로 기록하고 떼는 명령을 안내한다.
  - 기대: exit 1, 결과 `failed`, error code `VerificationFailed`·stage `Reaped`·message `drive set changed`, output 없음, cleanup `verified`, `.local/runs`에 새 잠금 없음. 이어 C-08이 Ready·`row_matched`다.
  - 한계: 붙인 드라이브는 deny 목록에 없다(native-gate §4). 그래서 대상은 빈 디렉터리이고 fixture는 파일에 닿지 않는다.

## 5. FAT/exFAT 문헌 확인

보안 설명자가 없는 볼륨(FAT32·exFAT)과 고정 드라이브 밖 문자 드라이브에서 AppContainer 접근 검사와 PSEC `deniedPaths` 집행이 어떻게 되는지 1차 자료(Microsoft Learn·Windows 문서, 고정 mxc-sdk v1.2.0의 문서·소스)로 확인한다. 질문과 판정은 plan C-28이 정한다. 검색어에 이 PC·사용자 정보를 넣지 않는다. [native-gate §4·§5](../../specs/native-gate.md#5-native-격리-정책)와 어긋나는 근거가 나오면 계약을 고치지 않고 HOLD한 뒤 소유자에게 묻는다.

## 6. 계약·문서 변경

- 새 `docs/specs/regate.md`: §2와 §4의 `drive-change` 단계, 첫 항목에 소유 범위와 근거(D-12).
- `docs/specs/run-code.md`: 고정 fixture 목록에 `wait`(7개).
- `docs/specs/product.md` §7: "재관문 자동화(정비 change)"를 regate 링크로, mxc-sdk 괄호를 "검토한 릴리스 커밋으로 고정, main의 미릴리스 커밋은 쓰지 않음"으로 고친다.
- `README.md`: 문서 표에 regate 행, 현재 상태의 마감 change에 정비, 방향의 다음 단계를 M2로 고친다.
- decisions는 바꾸지 않는다(D-12가 이 운영을 이미 정한다).

## 수용 기준과 단언

intent AC의 판정은 plan 검사가 맡는다. AC-1: C-21–C-23과 소유자 신뢰 승인(승인 전 빌드 없음). AC-2: C-24·C-25와 정적 검토(상승·잠금 삭제·정해진 곳 밖 쓰기 없음). AC-3: C-25의 `apply`·`post`. AC-4: C-26(gap 규칙 완화 없음, 다른 바퀴의 gap은 그 실행만 BLOCKED로 뺀다). AC-5: C-27. AC-6: C-28(근거 없는 계약 수정 없음). AC-7: C-29.

## 보존

conformance case·harness Rust 코드·`ROW_EXCEPTIONS`·gate.rs 규칙·다른 fixture 6개(plan C-29), mxc-sdk rev·rquickjs·toolchain·Worker 트리 이름(C-06, C-21), n08 관측기의 주기·gap 규칙·명령·출력 형식(§3).
