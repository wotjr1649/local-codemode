# maint-2026-12 요구사항과 범위

상태: 초안(소유자 승인 전). 기술 계약은 [spec](spec.md), 파일·명령·순서는 [plan](plan.md), 진행 상태는 git 제외 `.work/devflow/maint-2026-12.md`가 소유한다.

## 문제

- 의존성이 낡았고 공개 보안 권고가 있다. `codemode.exe`에 mxc-sdk를 거쳐 들어가는 `serde_json` 1.0.154에 RustSec 권고 3건(RUSTSEC-2026-0649·0650·0659)이 있고, 같은 경로의 `serde` 1.0.229 계열은 yank됐다. semver 호환 갱신 16건과 windows-sys 0.61.2 → 0.101.0(Dependabot PR #3)이 있다. mxc-sdk는 최신 릴리스 v1.2.0(`d666552`)이고 rquickjs `=0.15.0`과 Rust 1.100.1도 최신이다.
- 재관문 절차가 닫힌 change의 plan 여러 곳과 git 제외 보조 스크립트(특정 키 이름이 박힌 것 포함)에 흩어져 있다. case 순서·잔여물 snapshot·행 초안·표 쓰기를 손으로 하므로, 이미지 해시나 UBR이 바뀔 때마다 하는 N-01–N-09 전체 재수집이 비싸고 실수할 여지가 크다.
- n08 관측기의 첫 바퀴가 PowerShell·P/Invoke 첫 호출 준비 때문에 주기의 2배를 넘어 gap이 되고, 그 실행은 BLOCKED로 빠진다. 지난 두 수집에서 이 일이 모두 첫 바퀴에서만 일어났다.
- 실행 중 드라이브 집합 변경([native-gate §4](../../specs/native-gate.md#4-기능-인정) (3), [run-code §2](../../specs/run-code.md#2-실행-경로) 4)은 주입한 보고로 단위 시험만 했다. 고정 fixture 6개 중 성공으로 끝나면서 몇 초 도는 것이 없고, `cpu`는 4초 중단 오류가 드라이브 위반보다 우선해 이 시험에 쓸 수 없다.
- ACL 없는 볼륨(FAT·exFAT)에서 AppContainer와 PSEC `deniedPaths`가 어떻게 동작하는지는 이 PC의 canary 실측뿐이고 문헌 근거가 기록되지 않았다.

## 원하는 결과

출시 결과는 하나다. 신뢰 검토를 거친 의존성으로 만든 Release가, 추적·검토된 재관문 스크립트로 수행한 재관문에서 새 관문 행을 얻는다. 같은 재관문에서 n08 관측기가 첫 바퀴 gap 없이 돌고, 실제 드라이브 변경 Native 시험과 FAT/exFAT 문헌 확인 결과가 증거에 남는다.

## 영향받는 사용자·시스템

- 의존성: `Cargo.toml`(windows-sys), `Cargo.lock`. 필요하면 windows-sys 개정에 맞춘 `crates/codemode-sandbox/src/windows/`의 형식 조정(의미 변화 없음).
- 도구·fixture: `scripts/regate.ps1`(새), `crates/codemode-cli/tests/fixtures/n08-observe.ps1`(예열), `crates/codemode-cli/tests/fixtures/run-code/wait.js`(새).
- 계약·문서: `docs/specs/regate.md`(새), `docs/specs/run-code.md`(고정 fixture 7개), `docs/specs/product.md` §7, `README.md`.
- 이 PC: 새 Release를 빌드하면 이미지 해시가 바뀌어 지금 행이 맞지 않으므로 새 행을 쓰기 전까지 P0가 거부된다(fail-closed). git 제외 `.local/config/gate-table.json`·`native-fixtures.json`이 바뀌고, 드라이브 변경 시험 동안 사용자 세션에 `subst` 드라이브 문자 하나가 잠깐 생긴다.
- GitHub: main에 반영되면 Dependabot PR #3은 대체돼 닫힌다.

## 제약

- [AGENTS.md](../../../AGENTS.md)와 [native-gate](../../specs/native-gate.md) 규칙을 그대로 따른다. 상승·관리자 도구·OS 설정 변경을 하지 않고(소유자가 승인한 `subst` 매핑 하나만 예외), 키를 완화하지 않으며, 미증명 관문은 BLOCKED로 둔다. 검토한 고정 자체 코드와 신뢰 검토한 의존성만 실행한다.
- 새 의존성 버전은 신뢰 검토 결과를 소유자가 승인하기 전에 빌드하지 않는다(build script·proc macro가 실행된다).
- conformance case·harness Rust 코드·`ROW_EXCEPTIONS`·관문 판정 규칙을 바꾸지 않는다. Rust 소스 변경은 windows-sys 개정에 맞춘 형식 조정뿐이다.
- 재관문 스크립트는 상승하지 않고, 잠금(`cleanup-uncertain*`·`stale-gate-row`)과 `.local/runs` 항목을 지우지 않으며, 소유자가 승인한 초안의 SHA-256과 같을 때만 표를 쓴다. 행 승인·상승 단계·잠금 삭제는 소유자 몫이다.
- 공개 저장소: 이 PC의 빌드·UBR·에디션·키 해시·측정 시간은 추적 파일에 넣지 않는다.

## 결정

모두 2026-12-10 소유자 UI 결정이다.

- 범위·순서: 의존성 갱신이 첫 작업이고 호환 갱신·windows-sys·mxc-sdk를 따로 검토한다. 재관문 자동화, 드라이브 변경 시험, n08 예열, FAT/exFAT 문헌 확인을 한 change로 묶고 Release·재관문은 마지막에 한 번 한다.
- mxc-sdk: v1.2.0을 유지한다(이미 최신 릴리스). main의 미릴리스 커밋(PSEC services 정책 형식 변경 포함)은 쓰지 않고, 다음 릴리스가 나오면 월간 정비 창에서 신뢰 검토 뒤 올린다.
- 재관문 자동화: 추적 pwsh 스크립트이며 표는 승인한 초안과 SHA-256이 같을 때만 쓴다. CLI 하위 명령으로 넣지 않는다(관문 core가 커지고 고칠 때마다 재관문이 필요하다).
- 드라이브 변경 시험: 이번 재관문 뒤 비상승 세션에서 한다. 약 2.5초 바쁜 대기 뒤 값을 돌려주는 7번째 고정 합성 fixture `wait`를 더하고, 실행 중 빈 합성 디렉터리를 쓰지 않는 문자에 `subst`로 붙였다가 프로세스가 끝난 뒤 뗀다.
- Windows 업데이트: 재관문 전 Windows Update 화면 확인 의무는 두지 않는다(2026-12-10 소유자 결정). 제품은 Windows Update 상태를 판정하지 않고 UBR을 포함한 행 키로만 거부하며(D-12), 재관문은 재시작 대기 키가 있으면 시작하지 않는다(곧 무효가 될 행을 모으지 않기 위한 정비 조건이며 격리 안전 조건이 아니다).
- 이 change: ID·브랜치 `maint-2026-12`, BASE `3b559b0`(PR #2 병합 커밋).
- 제안: 재관문 절차의 지속 계약으로 새 `docs/specs/regate.md`를 둔다(지금은 닫힌 plan들에 흩어져 있다).

## 열린 질문

없음(regate.md 신설 제안은 문서 승인으로 정한다).

## 수용 기준

- [ ] AC-1 의존성: lock에 신뢰 검토한 호환 갱신과 codemode-sandbox의 windows-sys 0.101.0이 있고 mxc-sdk는 `d666552` 그대로다. `cargo deny check -D yanked advisories`가 통과한다. 검토 결과를 소유자가 승인한 뒤에만 새 lock으로 빌드했다.
- [ ] AC-2 재관문 스크립트: `scripts/regate.ps1`이 spec §2의 단계를 수행하고 자체 시험이 통과한다. 승인한 초안과 SHA-256이 다르면 표를 쓰지 않는다.
- [ ] AC-3 새 행: 새 Release 키의 행을 소유자가 승인해 썼고, doctor가 Ready·`row_matched`이며 C-17 고정 fixture 7개가 기대대로다.
- [ ] AC-4 n08: 이번 재관문의 관측기 실행 모두에서 빈 바퀴와 첫 명령 바퀴에 gap이 없고, 통과 실행이 2회 이상이다. 다른 바퀴의 gap은 그 실행만 BLOCKED로 뺀다.
- [ ] AC-5 드라이브 변경: `wait` 실행 중 `subst`를 붙이면 결과가 `failed`·`VerificationFailed`·stage `Reaped`·메시지 `drive set changed`·exit 1이고 잠금이 없다. 매핑이 남지 않고 이어진 doctor가 Ready다.
- [ ] AC-6 FAT/exFAT: plan C-28의 네 질문에 1차 자료 근거나 UNKNOWN이 기록됐고, 계약과 어긋나는 근거가 나오면 소유자에게 물었다.
- [ ] AC-7 계약·공개: regate.md·run-code.md·product §7·README가 spec §6과 같고, privacy-check가 통과하며 추적 파일에 이 PC 고유 값이 없다.

## 범위 / 제외 / 의존·권한

- 범위: 위 의존성·도구·fixture·계약 파일과 이 PC의 Release·재관문.
- 제외: mxc-sdk·rquickjs·toolchain 갱신, rmcp와 M2 작업, CI, Dependabot 설정 변경, 새 conformance case와 harness 변경, 관문 규칙 변경, `subst` 밖의 OS 변경.
- 의존: direction-docs 병합(`3b559b0`, 완료).
- 소유자 권한이 필요한 효과: 문서 승인, 의존성 신뢰 승인, 상승 단계·비상승 Ctrl-C·잠금 삭제, 행 승인, 드라이브 변경 시험 실행, 커밋·push·PR·merge.
