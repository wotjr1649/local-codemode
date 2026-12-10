# run-code-slice 개발 계획

상태: 소유자 승인(2026-12-09). 계약은 [spec](spec.md)에 있다.

## 목표

[spec](spec.md)의 `run-code` 수직 슬라이스와 런타임 채택을, 기존 감독·관문 코드를 재사용해 한 Release 키로 구현하고 검증한다.

## 파일과 순서

- **T-0 소유자 결정과 배정.** Q-1(rquickjs)·Q-2는 2026-12-09에 답을 받았다. operator가 assignment(`.work/devflow/change.json`)를 `run-code-slice`로 맞춘다. 그 뒤 `devflow-state change-check build run-code-slice`를 실행한다. 이 초안 시점 결과는 HOLD(배정 없음)라서 문서 작업만 했다.
- **T-1 의존성 신뢰 검토**(내려받기·빌드 전): 대상은 rquickjs·rquickjs-core·rquickjs-sys 0.15.0, hashbrown과 그 전이 의존, build 의존 cc와 그 전이 의존, rquickjs-sys에 들어 있는 QuickJS-NG C 소스다. crates.io checksum, 라이선스, build.rs 효과(cc 컴파일만, 네트워크 없음, wasi 분기 미사용), feature를 기록한다. feature는 기본(`std`)만 쓰고 §3 금지 feature는 쓰지 않는다. 버전은 `rquickjs = "=0.15.0"`로 정확히 고정하고, fetch 뒤 `Cargo.lock`의 모든 새 패키지의 `checksum`을 crates.io와 대조해 기록한다. spec §6 권고 확인(C-19)을 한다. 승인된 뒤에만 `cargo fetch`를 한다. 파일: `Cargo.toml`(workspace 의존), `Cargo.lock`, `crates/codemode-worker/Cargo.toml`.
- **T-2 protocol:** `src/lib.rs` `limits`에 `JS_HEAP`(64 MiB), `JS_STACK`(256 KiB), `JS_TIME_MS`(4000)를 더한다. wire 형식은 바꾸지 않는다. `tests/wire_contract.rs`에서 P0 javascript Start·ToolCall·ToolResult 왕복과 conformance JS 거부를 단언한다.
- **T-3 worker:** 새 `src/js.rs`에 `pub fn run(code: &str, call: &mut dyn FnMut(&str, &str, Json) -> CallOutcome, started: Instant) -> Result<Json, ErrorBody>`를 둔다. `src/main.rs`는 `dispatch`에서 P0 javascript를 `js::run`으로 보내고, 입력 감시가 기다리는 call_id의 ToolResult를 받게 하며, 입력 누계를 spec §3 값으로 바꾼다. 단위 시험(C-12)의 JS는 소스에 고정한 자체 작성 합성 문자열뿐이며 생성 코드가 아니다. 경계 fixture(spec §6)도 여기에 둔다. 단언: `args`가 객체가 아니면 ToolCall 없이 `InvalidRequest`; 256 KiB stack 초과 재귀는 `RuntimeError`; 완료 값 `undefined`는 `null`; 순환 객체·BigInt 직렬화 실패는 `RuntimeError`; 메모리 64 MiB와 시간 상한(시험용 시작 시각 주입) 초과는 `ResourceLimitExceeded`; Start 뒤 기다리지 않은 call_id의 ToolResult, 두 번째 Start, 다른 run·seq 프레임은 `VerificationFailed`.
- **T-4 sandbox:** `src/supervisor.rs`에 `Backend::write`와 `Sandbox::run_bridged`를 더한다. `src/windows/mod.rs`는 기존 `p.input` 송신자로 `write`를 구현하고 "ToolResult 전송은 범위 밖" 주석을 고친다. `tests/policy_contract.rs`(C-04)의 가짜 backend로 허용·거부·위반·쓰기 실패·deadline Cancel·conformance 세션 거부, 행 없음이면 `spawn` 0회를 단언한다. 새 conformance case는 없다.
- **T-5 cli:** 새 `src/broker.rs`에 `Registration::load(root)`, `authorize`, mock 카탈로그·실행을 둔다. 새 `src/run_code.rs`에 spec §2 흐름과 ExecutionResult JSON 출력을 둔다. `src/main.rs`에는 `run-code` arm과 usage를 더한다. 합성 JS는 `tests/fixtures/run-code/{echo,deny,memory,cpu,surface,throw}.js`다. 단위 시험(C-12, 프로세스 없음)의 단언: 입력은 UTF-8이 아니거나 64 KiB를 넘으면 `InvalidRequest`이고, 이때 backend `prepare`·`spawn`이 0회이며, Start `input`은 `null`이다. 등록은 모르는 필드·중복·카탈로그 밖 항목·`version`≠1이면 거부하고, link·reparse 경로를 거부하며, 루트는 실행 파일 경로에서만 얻는다(cwd·환경 변수를 바꿔도 같다). 파일이 없거나 allow가 없는 서버는 모두 거부한다. `authorize`는 annotations·도구 출력과 무관하다. echo 결과 형식도 본다.
- **T-5b 강화 설정:** `.cargo/config.toml`에 spec §6의 `[target.x86_64-pc-windows-msvc] rustflags`와 `[env] CFLAGS_x86_64_pc_windows_msvc = { value = "/guard:cf /Brepro", force = true }`를 더한다. 기존 `MXC_TELEMETRY_COMPONENT_PATH` 항목은 그대로 둔다. 2026-12-10 보강: 링크와 C 컴파일에 `/Brepro`를 더하고, C-05를 같은 폴더에서 산출물을 지운 뒤 한 번 더 돌려 두 해시가 같은지 확인한다(다르면 행을 쓰지 않는다). target rustflags는 그 target의 모든 crate(CLI, MXC SDK와 그 의존, 시험 바이너리)에, CFLAGS는 cc가 빌드하는 모든 C 객체(MXC SDK 의존 포함)에 적용된다. 그래서 C-07·C-12도 이 설정으로 다시 통과해야 한다.
- **T-6 Release·정적 검사:** C-02–C-07, C-10–C-13, C-16, C-18–C-20을 돌리고 C-05 산출물(CLI·Worker) SHA-256과 크기를 기록한다.
- **T-7 Native**(이 순서로만):
  1. C-08로 지원 조건을 다시 확인한다. 행을 쓰기 전에 C-17 `echo`를 돌려 AC-6을 본다.
  2. 새 키로 관문 행을 다시 쓴다. 절차는 native-gate plan §2-30 f 그대로다: spec §4가 요구하는 모든 case(동결 10 case 포함)와 `n08-observe`를 비상승 세션에서 실행하고, 소유자가 `elevated-host`와 `host-nested`를 실행한 뒤, 소유자 UI 승인으로 행을 쓴다. 이 단계가 마일스톤의 비상승·상승 `smoke`를 겸한다.
  3. C-17 6개 ID를 비상승 세션에서 실행한다. 소유자는 상승 세션에서 `echo` 하나를 실행한다.
- **T-8 계약 이관:** 소유자 승인 뒤 spec "바뀌는 계약"대로 `docs/specs/`를 고치고 `run-code.md`를 만든다.

재사용하는 것: `Sandbox` P0 수명주기(`probe`/`prepare`/`spawn`/`verify_ready`/`terminate_and_collect`), `Backend::send`/`supervise`/`cancel`, `HostSession`(순서, call_id, 도구 32, 브리지 누계, `finish`), `FrameReader`/`encode`/`decode`, `gate::repo_root`와 행 대조, `latch` 잠금 거부, `demote`·`control`(main 진입), `new_run_id`, `redact_io`, Worker hard stop·Cancel 종료·이미지 로딩 완화, native-gate C-02–C-13 명령과 C-09 동결 case.

## Git

BASE는 `a280473`(native-gate 마감)이고, 브랜치는 Q-2로 정한다(`run-code-slice`). 남의 변경과 untracked는 보존하고, 자동 stage·commit·push는 하지 않는다.

## 입력과 조건

- pwsh, 저장소 루트, Rust 1.100.1, `x86_64-pc-windows-msvc`. C11 atomics를 지원하는 MSVC C 컴파일러가 필요하고, 없으면 BLOCKED이며 무단 설치는 하지 않는다.
- Q-1·Q-2 답(2026-12-09 받음)과 T-1 기록(checksum·C-19 포함), 승인 문서 SHA-256, `change-check`가 HOLD가 아닐 것.
- Native 전: 비상승 세션(`TokenElevation` false, Medium), native-gate §2 지원 조건 재확인, `cleanup-uncertain*`·`stale-gate-row` 잠금 없음.
- `.local/config/mock-broker.json`은 `mock/echo` 하나만 허용하는 합성 파일이다.
- 장시간 명령은 `jobrun`으로 감독하고, 끝나면 자기 프로세스 트리가 사라졌는지 확인한다.

## 명령과 기대 단언

C-00, C-02–C-13은 [native-gate plan §3](../native-gate/plan.md#3-명령)의 명령·판정을 그대로 쓴다. 덧붙이는 것: C-06은 Worker 빌드 트리(`cargo tree -e normal,build`, msvc target)에 rquickjs 계열·hashbrown과 그 전이 의존(foldhash·allocator-api2·equivalent)·cc(build) 밖의 새 crate가 없고 `dlopen2`·`relative-path`·sandbox·MXC가 없어야 한다. 또한 `crates/codemode-worker/Cargo.toml`(또는 workspace 의존)이 `rquickjs = "=0.15.0"`이고, `Cargo.lock`의 새 패키지 이름·버전·`checksum`이 T-1 기록(보충 포함, lock에만 있는 optional 의존 포함)과 정확히 같아야 한다(다르면 FAIL). C-09는 동결 10 case가 기존 예외 규칙 안에서 matched여야 한다.

| ID | 명령 | 판정 |
|---|---|---|
| C-16 | `& (& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -find "VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" \| Select-Object -First 1) /nologo /dependents target\x86_64-pc-windows-msvc\release\codemode-worker.exe` | 모든 DLL이 intent 기준선(현재 행 키 Release Worker `c5632969b39f…`의 import 표) 안이거나 `api-ms-win-crt-*`이다(대소문자 무시). delay import도 같은 규칙이다. 하나라도 밖이면 FAIL이고 채택을 다시 묻는다 |
| C-17 | `jobrun --timeout 60 -- target/x86_64-pc-windows-msvc/release/codemode.exe run-code --code crates/codemode-cli/tests/fixtures/run-code/ID.js` | 아래 표. ID는 아래 6개 고정값뿐이고, 실행 전 fixture SHA-256을 증거에 기록한다. 다른 파일·실제 JS·모델이 생성한 JS에는 쓰지 않는다(native-gate E-07) |
| C-18 | `& (& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -find "VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" \| Select-Object -First 1) /nologo /headers /loadconfig target\x86_64-pc-windows-msvc\release\codemode-worker.exe`, 같은 명령을 `codemode.exe`에, `/headers`를 rquickjs-sys build 출력의 `quickjs` 라이브러리에 | 두 이미지: 헤더 "Guard"와 "Dynamic base", load config "CF Instrumented"와 "FID table present", CET 호환 표시. C 라이브러리 객체: T-6에서 확정한 CFG 표식(`.gfids` 섹션 예상). 표식을 정하지 못하면 BLOCKED. cc 빌드 명령에 `/GS-`가 없다 |
| C-19 | GitHub API GET `repos/rustsec/advisory-db/contents/crates/<crate>`(lock의 새 crate마다), `repos/quickjs-ng/quickjs/security-advisories`, `repos/DelSkayn/rquickjs/security-advisories` | 응답 판정: advisory-db `contents`의 404는 "항목 없음"이다. 그 밖의 비200(401·403·rate limit·5xx)이나 파싱할 수 없는 본문은 BLOCKED다. 번들 커밋 `d06a85c`에 해당하는 미해결 권고가 0건이어야 하며, 있거나 BLOCKED면 채택을 보류한다. 결과와 확인 시각은 증거에 기록한다 |
| C-20 | C-12 안의 `codemode-worker` `js::edge` 시험(`--exact` 없이 이름 필터 `js::edge`) | 재귀는 `RuntimeError`, 거대 할당은 `ResourceLimitExceeded`, 파국적 정규식(시험용 짧은 시간 상한)은 interrupt로 `ResourceLimitExceeded`, 순환 직렬화는 `RuntimeError`, 유한 예외 폭주는 정상 완료다. 시험 프로세스가 살아 있고 선택된 시험 수는 5 이상이다 |

| C-17 ID | 기대 |
|---|---|
| `echo` (행 쓰기 전) | `rejected`, `MissingCapability`, stage `Probed`, Worker 생성 없음, exit 1 |
| `echo` | `completed`, `verified`, value에 echo 결과, calls `[{0, response_received}]`, exit 0 |
| `deny` | `completed`, value `["AuthorizationDenied"×3]`, calls 0–2 `not_dispatched`, exit 0 |
| `memory` / `cpu` | `failed`, `ResourceLimitExceeded`, stage `Running`, `verified`, exit 1. `cpu`는 Start 뒤 5초 안 |
| `surface` | `completed`, 모든 탐침이 `"undefined"`이거나 거부 |
| `throw` | `failed`, `RuntimeError`, `verified`, exit 1 |

코드를 바꾸면 C-02–C-07, C-10–C-13, C-16, C-18, C-20을 다시 통과시킨다. 버전을 바꾸면 T-1과 C-19를 다시 한다. 입력이 바뀐 산출물에는 이전 Native 증거를 승계하지 않는다.

## CI

CI는 구성하지 않는다. 위 로컬 검사가 필수이며 코드 변경마다 다시 돈다. Native 검사는 T-7에서만 한다.

## 위험

- Worker 해시가 바뀌면 기존 행이 무효가 되어 전체 case 재실행과 소유자 실행이 필요하다. 완화: 구현을 한 번에 끝내고 한 Release 키로 재관문한다. 행을 쓴 뒤에는 그 키의 Release를 다시 빌드하지 않는다. QuickJS C 객체는 다시 빌드하면 Worker 해시가 바뀔 수 있다(2026-12-09 마감 점검 사고). 재빌드가 필요하면 행 재수집과 함께 계획한다.
- C 엔진의 메모리 안전성: 엔진이 장악돼도 Native 경계(행 인정 범위)가 유지된다는 전제에 기댄다. 남은 위험은 D-7과 native-gate §8 그대로다.
- 정적 import가 늘어나 C-16이 실패하면 채택을 보류한다. 소유자 결정 없이 집합을 넓히지 않는다.
- `tools.call` 대기 중에는 interrupt가 돌지 않는다. 이 동안은 Host 5초 Cancel이 덮는다. 엔진 메모리 한도는 엔진 할당만 세고, Rust 쪽 버퍼는 Job commit 128 MiB가 막는다.
- 미확인(spec §6 강화, T-6에서 확인하고 못 정하면 BLOCKED이거나 한계로 기록):
  - rustc가 링커에 `/GUARD:CF`를 넘기는지. 이미지 판정 C-18로 확인한다.
  - C 객체별 CFG 표식. `.gfids` 섹션으로 예상한다.
  - `/CETCOMPAT`의 dumpbin 표기.
  - 배포 std가 CFG로 빌드됐는지. `-Zbuild-std`는 nightly라 쓰지 않으며, 이는 한계다.
- 되돌리기: 해당 커밋을 revert하면 된다. 행은 키별이지만 표 크기 상한(64 KiB) 때문에 이전 행을 교체할 수 있다(이 change는 e374 행을 교체했다). 되돌리면 그 Release의 행을 다시 수집해야 한다. 되돌릴 수 없는 효과는 로컬 Cargo 내려받기 캐시뿐이다.

## 의존

T-1 승인(Q-1·Q-2는 2026-12-09 답함), native-gate 마감 상태(`a280473`), 소유자의 `elevated-host`·`host-nested` 실행과 행 승인 UI.

## 증거 위치

`.work/devflow/run-code-slice.md`, `artifacts/run-code-slice/verification.md`, `.local/proofs/run-code-slice/`.

## 결정됨

- 2026-12-09 소유자: 런타임 선정과 슬라이스를 한 change로 한다. 과설계는 하지 않는다.
- 2026-12-09 소유자(UI): Q-1 rquickjs 0.15.0, Q-2 승인, QuickJS C 저비용 강화 묶음(spec §6) 채택. fuzzing은 범위 밖이다(AGENTS.md 개정이 필요해 별도 change).
- 2026-12-09 소유자(native-gate plan §2-30 d·f): harness는 동결하고, 회귀는 10 case로 하며, 마일스톤마다 비상승·상승 `smoke`를 돌린다. 행은 기존 절차로만 쓴다.

## 버린 대안

- Boa: 엔진 내부 메모리·시간 상한이 없다(spec §1).
- fuzzing: 생성 입력 대량 실행이라 AGENTS.md 개정이 먼저 필요하다. 별도 change로 둔다.
- rquickjs·QuickJS-NG 패치나 fork: 저비용 묶음 범위 밖이다.
- MCP Gateway stdio를 이 change에 넣는 것: M2 범위이며 출시 결과가 둘이 된다.
- Promise 기반 `tools.call`: job loop가 필요하고, 슬라이스에는 필요 없다.
- Broker 전용 새 crate: workspace §1이 추가 crate를 막는다. Worker 안의 Broker: Worker는 MCP·인가에 의존하지 않는다.
- JS를 conformance fixture로 싣는 것: 시험 정책은 JS를 실을 수 없다.

결과는 체크포인트나 증거 기록에 두고 여기에는 쓰지 않는다.
