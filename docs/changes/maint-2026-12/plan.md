# maint-2026-12 개발 계획

상태: 초안(소유자 승인 전).

## 목표

[spec](spec.md) §1–§6을 반영하고, 신뢰 검토한 의존성으로 만든 Release의 새 관문 행을 regate 절차(spec §2)로 얻는다.

## 파일과 순서

- **T-1 의존성 검토(정적):** U-1 `cargo +1.100.1 update`와 그 lock 차이 기록 → U-2 `Cargo.toml` windows-sys `0.101.0`, `cargo +1.100.1 update --workspace`(새 요구만 해석) → `cargo +1.100.1 fetch --locked --target x86_64-pc-windows-msvc`(내려받기만) → U-3 `gh api repos/microsoft/mxc/compare/d666552…main`·릴리스 목록 요약. 독립 검토자가 spec §1 검토 항목과 C-22를, 리드가 C-21·C-23을 한다. 결과를 증거에 남기고 소유자 UI 신뢰 승인을 받는다. 승인 전에는 빌드·`cargo check`·test를 하지 않는다.
- **T-2 windows-sys 형식 조정:** 승인 뒤 `crates/codemode-sandbox/src/windows/`에서 컴파일에 필요한 경로·형식 이름 조정만 한다(C-22 판정 범위 안). 필요 없으면 소스 변경 없음.
- **T-3 fixture·run-code:** `crates/codemode-cli/tests/fixtures/run-code/wait.js`(새), `docs/specs/run-code.md` fixture 목록.
- **T-4 n08 예열:** `crates/codemode-cli/tests/fixtures/n08-observe.ps1`(spec §3).
- **T-5 재관문 스크립트:** `scripts/regate.ps1`(새, spec §2·§4). git 제외 보조 스크립트(`.work/devflow/c13.ps1`·`c1618.ps1`·`libcheck.ps1`·`ctrlc-nonelevated.ps1`)의 명령을 옮기되 키 이름·빌드 해시 경로는 넣지 않는다. 그 보조 스크립트는 지우지 않는다.
- **T-6 계약·README:** `docs/specs/regate.md`(새), `docs/specs/product.md` §7, `README.md`(spec §6).
- **T-7 커밋 전 검사:** C-02–C-04, C-07, C-10–C-13, C-20(Release 없이 도는 것), C-24, C-29, T-2–T-5의 독립 정적 검토(READY).
- **T-8 로컬 커밋(소유자 UI 승인 뒤):** Release가 커밋과 대응하도록 재관문 전에 커밋한다. push는 하지 않는다.
- **T-9 재관문:** `preflight`(월간 창 확인 기록) → `build` → `static` → `cases` → 소유자 잠금 확인·삭제 → `lifecycle` → `n08` → `host-nested`(Claude Code 셸은 리드, Codex 셸은 Codex pane) → 소유자 `elevated-host.ps1`·`ctrlc` → `draft` → 독립 초안 검토 → 잘못된 해시 `apply` 시험 → 소유자 행 승인(UI, 초안 SHA-256) → `apply` → 소유자 상승 `echo` → `post` → `drive-change`. 실패하면 원인을 고친 뒤 영향받은 단계부터 다시 하고, Release가 바뀌는 수정이면 `build`부터 다시 한다.
- **T-10 FAT/exFAT 문헌 확인(C-28):** 언제든 한다. 독립 조사자가 공개 문서만 읽는다.
- **T-11 마감:** 증거 정리, 계약 재결속, 독립 검토(test), 소유자 승인 뒤 push·PR(base main)·merge, Dependabot PR #3이 대체돼 닫혔는지 확인(안 닫히면 소유자 승인으로 닫는다). 표 SHA-256은 증거 기록에만 둔다(AGENTS.md 공개 규칙, run-code-fixes 선례).

재사용: native-gate·run-code-slice plan의 C-02–C-20, 기존 고정 fixture(`residue-snapshot.ps1`·`n08-observe.ps1`·`host-nested.ps1`·`elevated-host.ps1`), 기존 보조 스크립트의 명령, 직전 행과 증거 목록 형식, `.work/devflow/linkcheck.mjs`, privacy-check. 새로 만들지 않는 것: 행 검증 코드(제품 doctor·표 parser가 strict하게 검사한다), Pester 같은 새 시험 도구.

## Git

BASE `3b559b0`(direction-docs 병합 커밋, main), 브랜치 `maint-2026-12`. 남의 변경과 untracked는 보존한다. 자동 stage·commit·push는 하지 않으며 커밋·push·merge는 각각 소유자 UI 승인 뒤에 한다. merge는 merge commit 방식이다. Dependabot PR #3은 merge하지 않는다.

## 입력과 조건

- pwsh 7, Git, gh, jobrun, Rust 1.100.1(`x86_64-pc-windows-msvc`)과 MSVC, cargo-deny 0.22.1. 없으면 BLOCKED이고 무단 설치·전역 설정 변경은 하지 않는다.
- 승인 문서 SHA-256과 `change-check`가 HOLD가 아닐 것. T-2 이후는 신뢰 승인 뒤, T-9는 커밋 뒤.
- Native 전: 비상승 Medium 세션, C-08 지원 조건 재확인, 잠금 없음, 재시작 대기 키 없음(Windows Update 화면 확인은 하지 않는다).
- 장시간 명령은 `jobrun`으로 감독하고 끝나면 자기 프로세스 트리가 사라졌는지 확인한다.

## 명령과 기대 단언

C-02–C-13은 [native-gate plan §3](../native-gate/plan.md#3-명령), C-16–C-20은 [run-code-slice plan](../run-code-slice/plan.md#명령과-기대-단언)의 명령·판정을 그대로 쓴다. 달라지는 점: C-06의 lock 대조 기준은 T-1 검토 목록이고, C-16 허용 집합은 직전 행 Worker의 import DLL 이름(run-code-fixes T-6 증거)과 `api-ms-win-crt-*`이며 스크립트 상수로 둔다. C-17은 `wait`를 더한 7개다. C-19는 rquickjs를 바꾸지 않아 하지 않는다(C-23이 전체 lock을 본다). C-05·C-06·C-08·C-09·C-16–C-18은 regate 단계 안에서 돈다.

- **C-21 lock 대조:** U-1 전 `cargo +1.100.1 update --dry-run --verbose` 목록과 T-1 뒤 `git diff 3b559b0 -- Cargo.lock`의 바뀐 패키지(이름·버전·source·checksum)가 검토 목록(U-1과 U-2의 windows-sys 해석)과 정확히 같다. mxc-sdk source는 `d666552d…` 그대로다. `cargo +1.100.1 tree --locked --target x86_64-pc-windows-msvc -i windows-sys@0.101.0 -e normal`의 직접 사용자는 codemode-sandbox뿐이다. Worker 트리(`cargo +1.100.1 tree --locked --target x86_64-pc-windows-msvc -p codemode-worker -e normal,build --prefix none`)의 crate 이름 집합이 갱신 전과 같다.
- **C-22 FFI 대조:** codemode-sandbox의 `windows_sys::` 경로와 `use windows_sys` 묶음이 쓰는 항목마다 0.61.2·0.101.0 정의 대조 목록. 모두 "같음" 또는 "의미가 같은 경로·형식 이름 차이"이고 미판정 0건. 아니면 HOLD.
- **C-23 권고:** `jobrun --timeout 300 -- cargo deny check -D yanked advisories` → exit 0(취약점·yank 없음). 경고가 나오면 항목을 증거에 남기고 소유자에게 묻는다.
- **C-24 자체 시험:** `pwsh -NoProfile -File scripts/regate.ps1 -SelfTest` → exit 0, spec §2 자체 시험 항목 모두 참, 제품 프로세스 생성 없음, `.local/config` 두 파일 SHA-256 불변.
- **C-25 재관문 단계:** 각 단계가 `state.json`에 PASS. 판정 경로: case 판정은 보고서 `row.verdict`, `row`가 없는 capability-grants는 최상위 `verdict`. 키는 `probe.key`(여섯 필드). Worker 토큰은 `runs[].host.worker_token`의 null 아닌 값. 하위 트리는 `subtree_dacl.verdict_sha256`과 `subtree_dacl.modifiable_entries[].path`·`unreadable_entries[].path`. Host 토큰 종류는 최상위 `host_token.kind`(elevated-host 기록의 `report`와 cancel-timeout 보고서 포함). doctor는 `host.edition`·`probe.drive_types`·`row_matched`·`gate_table_sha256`. elevated-host 증거는 `<stamp>.json`과 같은 stamp의 `.cancel-timeout.report.json`·`.cancel-timeout.json`(`exit_hex`). 기대: `build` 두 해시 같음, `static` 전부 PASS, case 14개 `matched`·키 일치·snapshot 같음, host-nested 두 Host `matched`, 두 Ctrl-C `0xC000013A`, `draft` 미충족 0건, 잘못된 `-DraftSha256`의 `apply`는 실패하고 표 SHA-256 전후 같음(실제 `apply` 전에 한다), `apply` 뒤 C-08 Ready·`row_matched`, 소유자 상승 `echo` `completed`·`verified`, `post` 7개 기대대로. regate.md에 `# 재관문 절차`와 스크립트 단계 이름 12개(preflight, build, static, cases, lifecycle, n08, host-nested, ctrlc, draft, apply, post, drive-change)가 있다.
- **C-26 n08:** 이번 `n08` 단계의 관측 기록마다 `warmup` 사건이 있고, 첫 `command_start` 앞에 빈 바퀴가 2개 이상이며, 빈 바퀴와 첫 명령 바퀴 다음 간격에 `gap`이 없다. 통과 실행(spec §2 6)이 2회 이상이다.
- **C-27 드라이브 변경:** spec §4 기대. 전후 `subst` 목록과 논리 드라이브 목록이 같고, 대상 디렉터리가 없으며, `.local/runs`에 새 잠금이 없고, 이어진 C-08이 Ready·`row_matched`다.
- **C-28 문헌:** 다음 넷마다 답과 1차 자료 URL 또는 UNKNOWN이 증거에 있다. (1) 보안 설명자가 없는 볼륨(FAT32·exFAT)에서 AppContainer 토큰의 파일 열기 접근 검사, (2) PSEC `deniedPaths` 집행이 볼륨 ACL 지원과 무관한지(고정 SDK v1.2.0 문서·소스), (3) FAT32와 exFAT의 차이, (4) 이동식·네트워크 문자 드라이브에도 같은지. 계약과 어긋나면 HOLD.
- **C-29 공개·범위:** 커밋 전 임시 index에 변경을 올려 `pwsh -NoProfile -File scripts/privacy-check.ps1` → exit 0. `node .work/devflow/linkcheck.mjs`로 바뀐 Markdown의 상대 링크·앵커 실패 0. `git diff --stat 3b559b0`이 `Cargo.toml`, `Cargo.lock`, `crates/codemode-sandbox/src/windows/*`(T-2가 필요할 때), `crates/codemode-cli/tests/fixtures/n08-observe.ps1`, `crates/codemode-cli/tests/fixtures/run-code/wait.js`, `scripts/regate.ps1`, `docs/specs/{regate,run-code,product}.md`, `README.md`, `docs/changes/maint-2026-12/*`뿐이다. 바뀐 파일에 이 PC의 빌드·UBR·에디션·키 해시·측정 시간이 없다(검토). run-code.md에 `wait`와 `7개`가 있다(`rg`).

## CI

CI는 구성하지 않는다. 위 로컬 검사가 필수다. 코드를 바꾸면 C-02–C-07, C-10–C-13을 다시 통과시키고 Release가 바뀌면 T-9를 `build`부터 다시 한다. 입력이 바뀐 산출물에는 이전 Native 증거를 승계하지 않는다.

## 위험

- 새 Release를 빌드하면 새 행을 쓰기 전까지 P0가 거부된다(의도한 fail-closed). 되돌리기: 직전 커밋을 체크아웃해 재현 빌드하면 `gate-table-before.json`의 행이 다시 맞는다.
- 재관문 도중 누적 업데이트가 설치되면 키가 바뀐다. 처음부터 다시 한다.
- windows-sys 개정의 숨은 의미 차이: C-22, 컴파일, 정적 검사, 전체 재관문이 막는다.
- 스크립트 결함으로 잘못된 초안: 독립 초안 검토, 직전 행과의 다름 요약, 제품 표 parser·doctor의 strict 검사, 소유자 승인이 막는다.
- snapshot이 무관한 OS 변화로 어긋날 수 있다. 멈추고 리드가 판정해 소유자에게 묻는다(규칙을 느슨하게 하지 않는다. 예외는 2026-12-10 소유자 결정인 자기 `container_sid`의 `acno` 정리 지연 재확인(spec §2 4)과 lifecycle-fault 마지막 표본 run 디렉터리의 smoke 정리 확인(spec §2 5)뿐이다).
- 예열로도 gap이 남으면 그 실행은 BLOCKED로 빠지고 AC-4는 미충족으로 기록한다.
- `subst` 매핑이 남으면 이후 드라이브 집합이 달라진다. `finally` 정리, 전후 대조, 떼는 명령 안내(로그오프 때도 사라진다).
- 되돌릴 수 없는 효과: push한 내용은 공개 이력에 남는다(그래서 C-29를 커밋 전에 한다).

## 의존

direction-docs 병합(완료). 소유자의 문서 승인, 신뢰 승인, 상승 단계·Ctrl-C·잠금 삭제, 행 승인, 드라이브 변경 시험 실행, 커밋·push·merge 승인. Codex pane(host-nested Codex 셸).

## 증거 위치

`.work/devflow/maint-2026-12.md`, `artifacts/maint-2026-12/verification.md`, `.local/proofs/regate/<ID>/`, 신뢰 검토 원본 `.local/review/maint-2026-12/`.

## 결정됨

- 2026-12-10 소유자(UI): intent "결정"의 항목 모두. ID·브랜치 `maint-2026-12`, BASE `3b559b0`.

## 버린 대안

- mxc-sdk main 최신 커밋 고정: 미릴리스 코드와 PSEC 정책 형식 변경 검토, 재증명 범위 확대(소유자가 v1.2.0 유지).
- 재관문 자동화를 CLI 하위 명령으로: 관문 core가 커지고 고칠 때마다 재관문.
- 표 쓰기까지 수동: 승인한 초안과 쓴 행이 같다는 보장을 사람에게 맡긴다.
- `cpu` fixture로 드라이브 시험: 중단 오류가 드라이브 위반보다 우선한다. conformance case로 감지만 보기: run-code 결과로의 연결을 실행으로 보이지 못한다.
- Windows Update COM 조회: 온라인 조회를 일으킨다.
- `parent_job`·관문별 `ledger`를 증거에서 새로 판정: 보고서에 근거 필드가 없다. 직전 행에서 잇고 검토자가 대조한다.
- 직전 행을 표에 남김: 새 바이너리와 맞지 않고 64 KiB 상한을 쓴다. `gate-table-before.json`으로 보존한다.
- 스크립트가 잠금을 지움: 잠금은 소유자만 확인 뒤 지운다.
- 항목마다 change를 나눔: Release·재관문을 여러 번 한다.

결과는 체크포인트나 증거 기록에 두고 여기에는 쓰지 않는다.
