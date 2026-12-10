# run-code-fixes 개발 계획

상태: 초안(소유자 승인 전).

## 목표

[spec](spec.md) §1–§4를 구현하고, 새 Release 키로 [run-code-slice plan](../run-code-slice/plan.md)의 T-6·T-7을 다시 수집해 행을 교체한다.

## 파일과 순서

- **T-1 빨간 시험:** [spec §4](spec.md#4-시험-공백)의 시험을 먼저 쓴다. §1·§2·§3 동작 시험은 수정 전 FAIL(또는 컴파일 실패)을 기록한다. 리뷰 공백 시험은 지금 코드에서 통과하고, 보호하는 검사를 지운 고장 변형에서 FAILED여야 한다.
  - 파일: `crates/codemode-worker/src/js.rs`, `crates/codemode-sandbox/tests/policy_contract.rs`, `crates/codemode-sandbox/src/windows/mod.rs`, `crates/codemode-cli/src/run_code.rs`의 시험 모듈.
- **T-2 드라이브 위반:** `crates/codemode-cli/src/run_code.rs`. 더하는 인터페이스: `settle(&mut HostSession, CleanupReport) -> Cleanup`(spec §1).
- **T-3 끊긴 채널 깨움:** `crates/codemode-sandbox/src/windows/mod.rs` `impl Read for WorkerOutput`(spec §2). 인터페이스 변화 없음.
- **T-4 Worker 미식별 진단:** `crates/codemode-sandbox/src/windows/mod.rs`. 더하는 인터페이스: `Unidentified`, `worker_unidentified_line`, `emit_unidentified`. 비공개 `find_worker`·핸들 확인은 사유를 함께 돌려준다(spec §3).
- **T-5 계약 이관:** `docs/specs/run-code.md`(§2·§5 동작, "알려진 결함" 삭제), `docs/specs/native-gate.md`(§4 실행 시 대조 (3), 진단 줄)(spec "바뀌는 계약").
- **T-6 Release·정적 검사:** run-code-slice plan T-6의 검사(C-02–C-07, C-10–C-13, C-16, C-18–C-20)를 다시 돈다. C-05는 `env -u CC`로 한 번, rquickjs-sys·codemode-worker·codemode-cli release 산출물을 지운 뒤 한 번 더 돌려 두 해시가 같아야 한다.
- **T-7 Native:** run-code-slice plan T-7 1–3을 그대로 한다(행 전 C-17 `echo` 거부 확인, 모든 case와 `n08-observe` 비상승, 소유자 `elevated-host`(Ctrl-C 단계 포함)·`host-nested` 2종, 비상승 Ctrl-C, 행 독립 검토와 소유자 UI 승인, C-08, C-17 6개 비상승, 소유자 상승 `echo`).

재사용하는 것: `HostSession::fail`·`finish`(겹친 오류 규칙), `record_latch`, `output_wake`, `drain`, `FirstLine`의 `seen`, `Halt`·`stop`, `process::exit_code`, `emit_stage`의 쓰기 방식, 기존 가짜 backend(`policy_contract.rs`), run-code-slice의 명령·fixture·증거 형식.

## Git

BASE는 `c718eda`(run-code-slice 마감), 브랜치는 `run-code-fixes`다. 남의 변경과 untracked는 보존하고, 자동 stage·commit·push는 하지 않는다. 커밋은 소유자 UI 승인 뒤에만 한다.

## 입력과 조건

- run-code-slice plan "입력과 조건"과 같다(pwsh, Rust 1.100.1, msvc target, MSVC C 컴파일러, 비상승 Medium 세션, 잠금 없음, `mock-broker.json`은 `mock/echo`만).
- 이 셸의 빈 `CC=`는 rquickjs-sys를 다시 빌드시키므로 Release 명령은 `env -u CC`로 돈다.
- 승인 문서 SHA-256과 독립 감사 READY 결속, `change-check build run-code-fixes` ready.

## 명령과 기대 단언

- C-02–C-20: [run-code-slice plan](../run-code-slice/plan.md#명령과-기대-단언)의 명령과 판정을 그대로 쓴다. C-17은 같은 6개 fixture와 같은 기대표다.
- 더하는 단언(C-04·C-12 안, spec "수용 기준과 단언" 표):
  - C-12 `codemode-cli` `run_code` `settle`: AC-1 행.
  - C-04 `policy_contract`: spec §4 (1)–(6). AC-2의 Host 쪽은 기존 `fake_bridged_run_fails_closed…`.
  - C-12 `codemode-sandbox` windows 단위: AC-2의 실제 `drain`+`WorkerOutput` 세 갈래, AC-3 형식·쓰기.
  - C-12 `codemode-worker` `js`: spec §4 worker 세 입력.
- 고장 변형: 시험마다 보호하는 한 줄을 지워 `cargo test`(debug)가 그 시험 이름으로 FAILED인지 보고 원복한다. 원복 뒤 `git diff --stat`이 변형 전과 같아야 한다. 변형한 트리로 Release를 빌드하지 않는다. 결과는 증거 기록에만 둔다.
- AC-3 Native 방출: 실행으로 보이지 않으므로 증거 기록에 "미증명(코드 검토만)"으로 적는다.

## CI

CI는 구성하지 않는다. 위 로컬 검사가 필수이며 코드 변경마다 다시 돈다. Native 검사는 T-7에서만 한다.

## 위험

- 새 Release는 지금 행을 무효로 만든다. 행을 교체하기 전까지 P0 Ready가 없다. 완화: T-1–T-5를 끝내고 한 번만 Release를 만든다. 행을 쓴 뒤에는 그 키를 다시 빌드하지 않는다.
- 표 크기 상한(64 KiB) 때문에 새 행은 db3d 행을 교체한다. 이전 표는 `.local/proofs/native-gate/b30/`에 보존한다.
- spec §3 줄은 진단일 뿐 원인을 정하지 않는다. 간헐 현상이 다시 나오면 멈추고 조사한다.
- 되돌리기: 커밋을 revert하고 `c718eda`를 `/Brepro`로 다시 빌드하면 db3d 해시가 나와야 한다. 보존한 db3d 행 표로 되돌리는 것도 관문 표 쓰기이므로 독립 검토와 소유자 UI 승인을 거치고, 되돌린 표의 SHA-256이 기록한 `0b52823d…`와 같아야 한다(해시가 다르면 행 재수집). 되돌릴 수 없는 효과는 없다(새 의존성 없음).

## 의존

run-code-slice 마감(`c718eda`), 소유자의 문서 승인과 감사 결속, `elevated-host`·`host-nested`·Ctrl-C 실행, 행 승인 UI.

## 증거 위치

`.work/devflow/run-code-fixes.md`, `artifacts/run-code-fixes/verification.md`, `.local/proofs/run-code-fixes/`, `.local/proofs/native-gate/`.

## 결정됨

- 2026-12-10 소유자(UI): ID·브랜치 `run-code-fixes`(BASE `c718eda`), 범위는 결함 1·2·launcher 진단·시험 공백을 한 번의 재수집으로. 드라이브 위반은 실행만 실패, 잠금 없음.
- run-code-slice와 native-gate의 결정(harness 동결, 행은 기존 절차로만, C-17 fixture 6개만)을 그대로 따른다.

## 버린 대안

- 드라이브 위반을 `CleanupFailed`로 보고하거나 잠금으로 올림: spec §1.
- launcher 단계 줄 추가, `STAGES` 확장: spec §3.
- 드라이브 위반 때 잠금: 소유자가 고르지 않음(2026-12-10 UI).
- `drain`이 예산 초과 뒤에도 송신 쪽을 붙잡음: 위반 뒤에도 스레드 수명이 늘고, 읽기 쪽 한 곳의 확인으로 충분하다.
- 결함마다 change를 나눔: 재수집(소유자 실행 포함)이 결함 수만큼 늘어난다.

결과는 체크포인트나 증거 기록에 두고 여기에는 쓰지 않는다.
