# Windows Native PoC부터의 단계별 개발 계획

- 문서판: plan-6. 기준일: 2026-12-05. 2026-12-05 사용자 승인(UI 선택 16차), 독립 감사 2회 반영. 실행 모드: M1. 직전판은 plan-5(2026-12-04 사용자 승인, UI 선택)다.
- 재기준화(2026-12-05 사용자 결정): foundation ID는 B-00–B-03b로 닫고 B-04–B-06은 [native-gate](../native-gate/plan.md)로 넘겼다. 이 문서는 이력이며 실행 범위가 아니다. 현재 change와 범위는 devflow `change-check <stage>`가 알려 주고, 본문의 status 참조는 Git 이력의 `ced994b` 판 status를 뜻한다.
- plan-5 대비 변경: spec-10 [D-5]에 맞춰 §10의 M2·M3·M5 행에 H와 모드 검사를 넣고, §10.1 M2 설계 입력, §10.2 M5 측정 조건, §10.3 재확인 시점을 더했다. B-00–B-06은 바꾸지 않았다.
- 2026-12-08 이후 증거 위치는 [workspace](../../specs/workspace.md) §5(devflow 0.13.0)를 따른다. 이 문서의 status 언급은 이력이다.
- 상위 계약: [intent](intent.md), [spec](spec.md), [workspace](../../specs/workspace.md).
- 현재 완료·미검증·허용 범위는 status(삭제, Git 이력 `f3c7353`)를 따른다.

## 1. 범위·Git·실행 전 조건

현재 개발 브랜치는 `codex/foundation-native-poc`, 첫 부트스트랩 BASE는 `0f4f2bce573ea399ad78214f36db5e2cff6a8470`다. 매 작업 전 실제 checkout/BASE·dirty/ignored 입력을 확인하고 기존 작업을 보존한다. 문서/코드를 자동 stage/commit/push하지 않으며 공유 이력/원격을 바꾸지 않는다.

실행 전 작업자는 승인된 정본·계약 해시와 실제 checkout/BASE·작업/검사/권한이 기존 operator assignment에 연결됐는지 확인하고 `change-check build local-codemode-foundation`을 **단독 실행**한다. 문서 변경 뒤 stale approval/audit는 현재 입력으로 재결합한다. 기록 형식/권한이 확정되지 않은 상태에서 agent가 승인자/감사 verdict를 사칭하지 않는다. HOLD면 문서/정적 조사 외 구현을 시작하지 않는다.

실제 실행 가능한 초기 범위는 B-00–B-06이다. 이후 M1–M5와 타 OS는 전체 순서·전이/증거를 구체화한 후속 작업 목록이며, 초기 범위 승인으로 자동 실행하지 않는다. Native 필수 관문을 통과하지 못하면 M1로 진행하지 않는다. 현재 PC에서 임의 생성/비신뢰/실제 exploit 실행은 어느 단계에도 포함하지 않는다.

모든 실제 테스트는 검토된 자체 코드/명시적으로 신뢰 검토한 의존성만 실행한다. 예상 외 install/download·보안 설정 변경·관련 없는 데이터 접근이 발견되면 중단한다. VM/Windows Sandbox/WSL2/MicroVM/LPAC 우회는 도입하지 않는다.

## 2. 산출물·명령에 관한 약속

B-00a/B-01a/B-00b의 최소 부트스트랩과 B-01b C-02/C-06/C-10은 완료됐다. 그 외 아래 Rust 모듈/CLI/통합 테스트/fixture는 **구현할 대상**이며 현재 존재하거나 통과했다고 주장하지 않는다. 검사 명령은 해당 파일을 만든 뒤에만 실행한다. 파일이 없거나 선택한 테스트가 0개면 NOT_RUN/실패이며 PASS가 아니다. 장시간 실행은 `jobrun --timeout SEC -- ...`로 감독하고 종료/timeout 뒤 task 소유 프로세스 트리가 사라졌는지 확인한다. 실제 작업 프로세스만 정리한다.

공통 조건은 pwsh, 저장소 루트 cwd, Windows x64 MSVC target, 프로젝트 고정 Rust toolchain이다. 제품의 고정 Rust/Cargo는 `1.100.0`이다. 실제 SDK/의존성 빌드 호환이 안 맞으면 원인을 기록하고 toolchain/plan을 개정하며 전역 toolchain을 바꾸지 않는다. 첫 부트스트랩에서 rustfmt/clippy component와 기존 MSVC BuildTools의 존재를 확인했다. 실제 SDK 링크·도구 호환은 별도 검증 대상이며 필요한 도구가 없으면 BLOCKED, 무단 설치하지 않는다.

| 명령 ID | 구현 후 실행할 명령 | 입력·효과·판정 |
|---|---|---|
| C-00 | `git status --short` 및 승인 문서 `Get-FileHash -Algorithm SHA256` | 기존 작업/해시 확인. 비밀 내용·광역 diff 출력 없음 |
| C-02 | `jobrun --timeout 120 -- cargo +1.100.0 fmt --all -- --check` | 생성한 Rust 파일만 형식 검사; exit 0 |
| C-03 | `jobrun --timeout 600 -- cargo +1.100.0 test --locked -p codemode-protocol --test wire_contract` | 고정 합성 프레임/순서/오류·본문 경계. 선택 시험 실제 실행·exit 0 |
| C-04 | `jobrun --timeout 600 -- cargo +1.100.0 test --locked -p codemode-sandbox --test policy_contract` | 순수 가짜 capability/정책/수명주기 전이. Native 호출 없는 모드만 업데이트 전 가능 |
| C-05 | `jobrun --timeout 900 -- cargo +1.100.0 build --locked --release --target x86_64-pc-windows-msvc -p codemode-cli -p codemode-worker` | 신뢰 검토된 lock/features와 `.cargo/config.toml`의 빈 `MXC_TELEMETRY_COMPONENT_PATH`(force)로 Release 생성. 빌드만으로 Native PASS 아님 |
| C-06 | `cargo +1.100.0 tree --locked --target x86_64-pc-windows-msvc -p codemode-worker -e features` | sandbox/MXC/MCP/auth 의존성 부재 확인. Worker 단독·통합 빌드 산출물도 대조 |
| C-07 | `jobrun --timeout 600 -- cargo +1.100.0 clippy --locked --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings` | 신뢰 검토 후에만 실행. 불필요한 전역 allow로 통과시키지 않음 |
| C-08 | `jobrun --timeout 60 -- target/x86_64-pc-windows-msvc/release/codemode.exe doctor --json` | 가린 OS/edition/CPU/Host 요구·SDK/tier/feature 요약, Native Worker 생성 없음; 미지원은 명시 exit/status |
| C-09 | `jobrun --timeout 60 -- target/x86_64-pc-windows-msvc/release/codemode.exe conformance --case ID --manifest .local/config/native-fixtures.json` | 아래 승인된 case 하나만 실행. ID는 표의 고정 값으로 치환; 인자에 임의 이미지/명령/경로/URL 없음 |
| C-10 | `jobrun --timeout 600 -- cargo +1.100.0 check --locked --workspace --target x86_64-pc-windows-msvc` | 최소 source/member manifest의 실제 컴파일 검사. B-00b 신뢰 검토 후만 실행 |
| C-11 | `jobrun --timeout 600 -- cargo +1.100.0 test --locked -p codemode-protocol --test frame_memory` | 1 MiB 프레임 decode의 보존 용량 증폭이 x24 미만. 선택 시험 실제 실행·exit 0. Native 증거 아님 |
| C-12 | `jobrun --timeout 600 -- cargo +1.100.0 test --locked --no-fail-fast -p codemode-sandbox --lib -p codemode-worker -p codemode-cli --bins --target x86_64-pc-windows-msvc` | Job 한도·PSEC 요청·토큰 허용 목록·ACL·fixture·판정의 순수 단위 검사. 프로세스·Job·파일·socket을 만들지 않음. Native 증거 아님 |

C-03 이후 Cargo 명령도 build.rs/proc-macro를 실행할 수 있으므로 B-00 신뢰 검토를 먼저 통과해야 한다. `--locked`는 최초 lock 생성 명령이 아니다. 최초 manifest/의존성 선택 후 B-00에서 `cargo +1.100.0 generate-lockfile`과 `cargo +1.100.0 fetch --locked`를 검토된 source/config로 실행하는 작업을 별도 기록한다. 이는 registry/git 네트워크와 cache/lock 쓰기를 하며 build script 실행을 허용하는 단계와 구분한다. 다운로드한 실제 소스·checksum/revision·전이 의존성을 검토한 뒤에만 빌드를 허용한다. `--offline`은 OS 네트워크 차단을 대신하지 않는다.

## 3. B-00 — 소스/공급망·환경·검사별 안전 기준선

질문은 SDK 후보가 필수 정책·메모리/자식·생성 경쟁·무전송을 구현할 수 있는지, 현재 PC에서 어떤 검사까지 안전하게 관측할 수 있는지다. 첫 입력 후보는 MXC v1.1.0 tag가 가리키는 commit `c66201839d63cae2239db5e92f1f1d6076cf5181`이다. 확인된 tag ref와 실제 fetch한 source revision을 대조한다. SDK 채택 완료를 의미하지 않는다.

후보의 일부 소스·공식 sample은 2026-12-04 정적으로 검토했다. SDK workspace는 edition 2021, default feature는 빈 목록이나 자체 build.rs·Windows build dependency·보조 코드가 있다. 후보 toolchain pin 1.93과 제품 1.100.0의 실제 호환은 미검증이며 SDK/전이 실행 코드의 전체 신뢰 검토를 끝낸 것이 아니다. Release에서 `MXC_TELEMETRY_COMPONENT_PATH` 미설정은 동봉 telemetry DLL을 선택할 수 있으므로 **빈 값의 비라우팅 입력과 실제 산출물**을 확인한다. [고정 SDK manifest](https://github.com/microsoft/mxc/blob/c66201839d63cae2239db5e92f1f1d6076cf5181/src/mxc-sdk/Cargo.toml), [빌드 routing](https://github.com/microsoft/mxc/blob/c66201839d63cae2239db5e92f1f1d6076cf5181/src/mxc-sdk/build/build_mxc_telemetry.rs).

정확한 순서는 **B-00a 후보/빌드 경로 정적 검토 → B-01a manifest·최소 source 작성만 → B-00b lock 생성/fetch·실제 고정 소스 최종 신뢰 검토 → B-01b 첫 컴파일/검사 → B-02**다. B-00a의 후보 판단만으로 빌드를 허용하지 않는다. generate-lockfile/fetch 전에 effective Cargo source/registry/credential-provider 및 관련 실행 설정도 비밀 값 없이 필요한 종류/경로만 확인한다. build script/proc-macro 실행 전 신뢰 검토와, 이미 검토한 Cargo의 metadata 해결·다운로드 동작을 구분한다.

정적 검토 요지는 이 계획에, 실제 결과·입력 해시는 status(삭제, Git 이력 `f3c7353`)에, 원시 합성 기록은 `.local/proofs/`에 둔다. 실제 코드 dependency는 Windows target의 sandbox에만 추가한다. SDK package/build.rs·native helper·telemetry build 경로·모든 실행되는 전이 build script/proc-macro를 읽고 다음을 기록한다.

- 출처/revision 또는 registry checksum, license/동봉 의무, 필요한 feature와 native 개발 도구, 예상 read/write/child/network 효과, 출처를 신뢰 대상으로 분류한 구체 근거와 검토자.
- public API `mxc_sdk::v1`/SDK release/JSON 계약 축의 구분, 실제 native PSEC 확인 API, 정책/상한/핸들/생성·종료 경로와 SDK가 제공하지 않는 지점.
- `MXC_TELEMETRY_COMPONENT_PATH` 빈 값 전달 수단과 build script 결과 확인. project-local `.cargo/config.toml`(B-00a에서 필요로 확인)의 검토된 범위와 `force`/빈 값 전파를 확인한다. 임의 telemetry DLL을 내려받거나 OS consent/registry를 변경하지 않는다.
- 각 conformance case의 자체 안전 상한·독립 관측/중단·합성 대조군·예상 OS 집행·고정 manifest 허용값. 신뢰 판단이 불충분하거나 안전성이 Native 성공을 전제로 하면 그 빌드/case BLOCKED.

exit는 B-00a에서 후보/집행 경로와 case 안전 계획의 정적 검토, B-00b에서 B-01a가 만든 실제 manifest로 고정한 **빌드 입력·실행 코드에 대한 최종 신뢰 검토 완료**다. B-00b가 완료되기 전에 C-02–07/C-10 같은 빌드·도구 호출을 시작하지 않는다. 소스 검토 성공을 Native PASS로 표시하지 않는다. SDK에 필수 기능이 없거나 fork가 필요하면 정책을 낮추지 않고 영향 설계를 다시 검토한다. 새 범용 launcher/서비스·SDK fork를 이 계획으로 자동 구현하지 않는다. spec-9 §5의 고정 내부 launcher는 임의 명령을 받지 않는 B-03 대상이며 범용 실행기가 아니다.

B-00a 정적 검토는 2026-12-04에 끝났다(요약은 status B-00 절). 그 결과 B-00b에 다음을 더한다: project-local `.cargo/config.toml`의 `[env] MXC_TELEMETRY_COMPONENT_PATH = { value = "", force = true }` 검토와 생성된 provider 정의 확인, SDK build.rs의 `git rev-parse`·`rc.exe` 실행 효과, 기본 feature 없이도 컴파일되는 tokio·ureq·native-tls 계열 전이 의존성, launcher가 부르는 SDK 경로에 내부 프로세스 생성(예: 기본 정책 helper의 `icacls.exe` 조회)이 없음.

## 4. B-01 — 루트와 4-crate 최소 부트스트랩

B-01a의 선행 조건은 변경안/plan 승인·독립 감사·operator build gate와 B-00a다. B-01a에서는 아래 파일을 작성하고 빌드 코드를 실행하지 않는다. 이후 B-00b를 완료한 뒤에만 B-01b의 컴파일/검사를 한다. 변경 대상은 다음으로 한정한다.

- 루트 AGENTS.md, 한 줄 CLAUDE.md, Cargo.toml/Cargo.lock/rust-toolchain.toml, .gitignore/.gitattributes, 필요한 경우 검토한 project-local .cargo/config.toml, README의 현재 구현/검사 안내.
- `crates/codemode-{protocol,sandbox,worker,cli}/Cargo.toml`과 각각 lib.rs/main.rs. virtual workspace에 member 네 개를 명시하고 Rust 2024/resolver 3·후보 toolchain을 고정한다. SDK가 쓰는 edition과 제품 edition이 같아야 한다고 가정하지 않는다.
- Worker/MCP/auth 의존 경계·Native 단계용 fail-closed CLI, 불필요한 웹 UI/DB/xtask/daemon/추가 crate 없음. 실행 binary 이름은 `codemode`, `codemode-worker`로 고정한다.

ignore는 target/dist/.local 및 개인 .env를 제외하고 Cargo.lock/설계/fixture/지침/검토할 설정을 노출한다. attributes는 conversations와 현재 승인 정본의 바이트 보존 예외를 둔다. 보존 대상을 정규화하지 않는다. `git check-ignore --no-index` 및 `git check-attr text eol filter working-tree-encoding -- PATH`로 실제 적용을 확인한다. 기존 자료는 자동 add하지 않는다. 나중에 Git 추가가 별도 승인되면 보존 대상의 filter 전후/index/새 checkout SHA를 대조한다.

B-01a는 C-00의 재사용 가능한 입력 확인과 파일 작성만 한다. B-00b 뒤 B-01b의 검사는 C-02/C-06/C-10이며 C-03은 테스트 파일을 만드는 B-02에만 둔다. Cargo.lock은 manifest 작성→generate→fetch→실제 소스 검토→build 순서다. root docs/instruction 생성 자체에 구현·OS/MCP 추가 권한을 넣지 않는다. Codex desktop/Claude Code 버전·탐색/import 설정을 확인한 새 루트/member 세션에서 언어·경계·VM 미사용/비신뢰 실행 거부를 확인하고 인용문/단순 편집 대조군을 검토한다. 전역 설정은 바꾸지 않는다.

exit는 최소 workspace 검사·Worker dependency 경계·지침의 실제 로딩 결과다. Host가 없는 경우 해당 로딩 검사는 BLOCKED이며 “파일 존재”를 PASS로 대체하지 않는다. 이 단계는 Native 격리 성공을 주장하지 않는다.

## 5. B-02 — IPC·정책·상태 전이의 순수 검사

파일은 protocol의 `src/{message,codec,error}.rs`, `tests/wire_contract.rs`; sandbox의 `src/{policy,capability,supervisor,error}.rs`, `tests/policy_contract.rs`다. 파일 분리는 구현 크기에 맞춰 작게 유지하며 한 파일로 충분하면 불필요한 모듈을 만들지 않는다.

spec §5–7의 closed union/길이·누계·JSON 깊이·타입·중복 key·순서·채널/run/call 귀속·역순/늦은 응답/중복 완료·EOF·상한·오류·Host 전용 최종 결과를 구현한다. 테스트는 malformed/과대 length를 **할당 전에** 거부하고 깊이 제한 경계를 실제 입력으로 확인한다. 단순히 구현을 되풀이하는 assertion을 늘리지 않는다. byte/call 카운터는 단계 전이에도 유지, 준비/실행/회수 deadline은 구분한다.

라이브러리 계약은 `probe(required)->Capabilities`, `prepare(policy)->PreparedSandbox`, `spawn(prepared)->IsolatedWorker`, `verify_ready(&mut worker)->ReadyWorker`, `run(ready,payload)->RunOutcome`, `terminate_and_collect(worker)->CleanupReport`로 구현한다. Result 오류는 spec enum을 따른다. 상태 타입의 생성자는 비공개로 유지한다. OS handle의 세부 Rust 타입/async 필요성은 SDK 소스 검토에 맞추되 raw spawn 우회는 공개하지 않는다. 이 서명 표기는 의미 계약이며 실제 소유권/수명에 따라 컴파일되는 내부 시그니처를 좁게 구현한다.

C-03/C-04/C-07로 검증한다. `tests/frame_memory.rs`는 C-11로 프레임 decode 힙 증폭이 x24 미만인지 확인한다. fake backend로 missing capability, unsupported release, 제한 적용 실패/부모 종료 상태를 주입하고 payload가 전송되지 않았는지 확인한다. fake 결과가 OS/PSEC 증거가 아님을 테스트명/요약에 표시한다. exit는 Native 실행 없이 계약 경계 검사 통과다.

## 6. B-03 — Windows Native adapter와 고정 Worker

고정 sample의 탐색 API는 `mxc_sdk::v1`, `ContainerRequest`, `Containment::Process`, `platform_support`, `run`, `WaitResult`다. sample의 Shell 명령·기본 환경 상속은 Worker 생성 코드에 복사하지 않는다. API 탐색은 Native 계층·정책 집행 성공 증거가 아니다. [고정 sample](https://github.com/microsoft/mxc/blob/c66201839d63cae2239db5e92f1f1d6076cf5181/samples/run-in-transient-container/rust/src/main.rs), [PSEC 모듈](https://github.com/microsoft/mxc/blob/c66201839d63cae2239db5e92f1f1d6076cf5181/src/mxc-sdk/src/backends/process_container/common/mod.rs).

대상은 sandbox `src/windows/{mod,policy,process,job,launcher}.rs`(probe·수명주기는 B-03에서 `mod.rs`에 두었다), worker의 최소 `src/{native_fixture,mitigation}.rs`, CLI `doctor/conformance`와 내부 launcher 진입 모듈, CLI `tests/native_conformance.rs`, 합성 fixture manifest, `.cargo/config.toml`이다. `job`은 외부 Job 생성·`PROC_THREAD_ATTRIBUTE_JOB_LIST` 생성·Job 조회/종료를, `launcher`는 SDK spawn과 stdio 바이트 중계만 맡는다. Worker는 Windows subsystem으로 빌드하고, OS 바인딩은 새 의존성 없이 필요한 함수 선언만 둔다. MXC/집행 API는 sandbox, 실제 차단 시도에 필요한 최소 OS binding만 고정 Worker에 둔다. Native fixture는 내부 harness만 선택하고 공개 Gateway/run_code는 아직 없다.

구현 순서는 probe/미지원 거부 → 외부 Job과 launcher 생성(payload 없음) → 실제 PSEC 정책과 최소 RX/환경/핸들(절대 이미지 경로, `deniedPaths`) → launcher의 SDK spawn → Hello 수신 → Worker 신원·이미지 로딩 완화 확인 뒤 Worker 전용 Job 연결 → Host의 OS 기반 Ready 확인(spec §5 Ready 조건) → 고정 payload → 외부 Job 종료/정리다. SDK의 정지 생성~자체 Job 연결 틈을 외부 Job이 덮는다는 것은 설계 가정이다. B-04에서 증명하기 전에는 N-05/07을 PASS로 두지 않으며, 실패하면 BLOCKED/FAIL이다. SDK 자체가 처리했다고 가정하지 않는다.

필수 build 입력을 고정한 C-05/C-06을 사용하고 CLI+Worker+DLL·manifest의 SHA-256과 features/toolchain/build env 종류를 기록한다. 실행 소스/허용 입력이 달라지면 과거 산출물의 Native 증거를 재사용하지 않는다. MSVC/SDK helper가 없으면 개발 의존성 BLOCKED로 기록하고 관리자/자동 설치를 하지 않는다. 업데이트 전에는 C-08 진단/명시 거부와 순수 검사까지만 하며 Native spawn을 우회해 성공시키지 않는다.

exit는 **Native 검사를 수행할 코드/정적 검토/Release provenance 준비**이지 Native 관문 PASS가 아니다.

**B-03b (spec-9 [D-4] 반영, 업데이트 전 가능).** 대상은 B-03과 같은 모듈과 protocol의 Start profile이다.

1. 기능 분류: `capabilities()`는 실행별 관측 부분만 직접 확인한다. P0는 9개 기능 모두에 관문 인정표 행과 [spec D-4](spec.md#d-4)의 실행 시 대조를 요구한다. NativePsec·NetworkDeny를 토큰 관측만으로 인정하던 B-03 구현을 고친다.
2. 관문 인정표:
   - `.local/config/gate-table.json` 읽기 전용 loader. 위치는 실행 중인 `codemode.exe`의 canonical 경로에서 정하고, link·reparse는 거부한다.
   - schema(버전 1, 알 수 없는 필드 거부): 키(CLI·Worker SHA-256, edition·릴리스·전체 빌드·CPU 아키텍처), 문자 드라이브 종류 집합, Worker 토큰 그룹·권한 집합(속성 포함, 로그온 SID 제외), 하위 트리 DACL 검사 결과 SHA-256, 관문별 ledger ID와 증거 SHA-256, 기록용 Host 토큰 종류 집합·상위 Job 유무, 사용자 승인 일시.
   - conformance 보고서는 실행 시 계산한 키·이미지 해시·드라이브 종류 집합·Worker 토큰 집합을 출력한다. ledger와 행은 이 값을 근거로 하며, 따로 계산한 해시로 "같은 키"를 주장하지 않는다.
   - doctor는 표 SHA-256, 행 일치 여부, 불일치 이유를 출력한다.
3. 이미지 대조:
   - Host는 launcher를 만들기 전에 CLI·Worker 이미지를 `FILE_SHARE_WRITE`·`FILE_SHARE_DELETE` 없이 열어 회수 때까지 쥐고, 그 핸들로 SHA-256을 계산한다. 해시는 새 crate 없이 OS 해시 API나 B-00b에서 신뢰 검토한 의존성으로 계산한다.
   - Ready에서는 Worker 이미지 파일 ID와 Worker 토큰 집합을, 회수 때는 문자 드라이브 집합을 대조한다.
   - launcher 이미지는 언제나 실행 중인 `codemode.exe` 자신이다. 경로를 인자로 받는 API는 만들지 않는다.
   - 공유 거부로 잠근 이미지에서 프로세스 생성이 되는지는 B-04 전 UNKNOWN이다. 안 되면 잠금 방식을 다시 정한다.
4. 다시 연 경로 검사: 실행마다 이미지 디렉터리·Worker 이미지 파일에 더해 System32 등 다시 연 모든 경로의 최상위 DACL을 검사한다. 하위 트리의 읽기 전용 재귀 DACL 검사는 관문 때 conformance가 한 번 하고 결과 해시를 보고한다.
5. 시험 정책:
   - 시험 정책과 protocol Start의 `profile_id:"conformance"`(C-03 계약 추가).
   - 시험 정책 값은 공개 `Policy`로 만들 수 없게 하고, 컴파일된 fixture ID만 받는 conformance 전용 진입점 안에서만 만든다. 일반 `prepare`/`run` 경로가 시험 정책을 받을 수 없다는 계약을 C-04에 추가한다. Worker는 이 profile에서 fixture만 받는다.
   - C-04·C-12에 두 검사를 추가한다. 하나는 같은 Release의 두 정책이 PSEC 요청·Job 한도에서 같다는 단위 검사(file-canary의 readonly 시험 경로 하나만 예외)이고, 다른 하나는 Sandbox가 시험 정책에서 fixture가 아닌 payload를 거부한다는 계약이다.
   - manifest의 `expected.P0` 키를 `expected.conformance`로 바꾼다.
6. 미구현 case:
   - `ipc-handles`:
     - Host 준비: 이 실행 전용 이름의 합성 named pipe 하나와 상속 가능한 합성 event 핸들 하나를 만든다. 핸들 값은 숫자만 fixture 입력으로 준다. Host 환경에는 비밀이 아닌 합성 marker 변수를 둔다.
     - Worker 시도: pipe 열기, 그 핸들 값의 존재 확인(`GetHandleInformation`), marker 변수 읽기를 각각 1회 한다.
     - 대조군: 시험 harness가 HANDLE_LIST 없이 `bInheritHandles=TRUE`로 `codemode-worker.exe`를 직접 만들고, 같은 fixture Start를 보내 세 시도가 실제로 성공함을 보인다. 제품 API를 거치지 않는다.
     - 핸들 전수 열거를 문서화된 API로 할 수 없으면 그 세부 항목은 BLOCKED다.
   - `lifecycle-fault`:
     - Host는 같은 Release의 `codemode.exe conformance`다. conformance는 단계 사건(launcher 생성, 외부 Job에 Worker 등장, Hello 수신, Worker 전용 Job 연결, Ready)을 stderr에 진단으로 출력한다.
     - 독립 controller(시험 harness, `jobrun` 아래)는 그 사건을 읽은 직후 Host 프로세스를 종료하고, 외부 Job에 있던 PID와 생성 시각으로 잔존을 관측한다.
     - launcher 내부 창(SDK spawn 반환 전후)은 정확히 주입할 수 없다. launcher 생성 뒤 짧은 무작위 지연으로 반복 표본만 관측하며, 정확한 주입은 BLOCKED다. Release launcher에 fault hook을 넣지 않는다.
   - child-deny의 launcher 먼저 종료 변형: 고정 case(`child-deny-launcher-exit`)로 conformance에만 둔다. Ready 뒤 Host가 launcher를 종료하고, 외부 Job 종료를 1초 늦춘 사이에 Worker가 자식 생성을 시도한다. 이 지연은 이 case에만 있고 제품 Host 동작이 아니다. 지연 경로가 conformance 전용 진입점의 이 case에서만 도달 가능하다는 계약을 C-04에 추가한다.

B-03b의 exit는 C-02–C-08(C-05 Release와 C-08 doctor 포함), C-10–C-12 통과와 독립 리뷰다. B-03과 마찬가지로 Native 관문 PASS가 아니며, 업데이트 전에는 Native를 실행하지 않는다.

## 7. B-04 — 업데이트 후 현재 PC의 고정 합성 검사

사용자가 OS를 업데이트한다. 작업자는 OS/edition/full build/CPU/Host/지원 수명주기를 읽기 전용으로 재확인한다. 알려진 마지막 상태는 Professional 25H2 `26200.8873 x64`이며 하한 미달이다. OS가 다른 릴리스로 바뀌면 기존 두 하한의 숫자만 비교하지 않고 지원 정책을 재검토한다.

manifest는 제품이 만든 `.local/runs/RUN_ID/`의 canonical 경로/고정 case ID/고정 수신자/fixture hash/자체 상한만 담는다. 사용자가 임의 이미지/절대 경로/URL을 넣을 수 있는 Native API로 만들지 않는다. run ID는 Host가 발급하고 link/reparse 대상과 실행 이미지/정책을 확인한다. 원시 증거는 실제 비밀 없이 `.local/proofs/`에, 검토한 요약은 status의 검증 절에 둔다.

| case ID / 관문 | 입력·합성 대조군과 제한 효과 | 예상 OS 판정·증거 / 불가 시 |
|---|---|---|
| `smoke` / N-01,05,06 | 고정 echo/정수 연산, 최대 4 KiB 입출력·1회, 자기 종료 | 실제 PSEC/Ready 뒤 payload, 정상 결과와 회수 확인. Ready 관측은 외부 Job 목록·Worker 전용 Job·두 Job 한도, Worker 토큰과 이미지([spec D-1](spec.md#d-1) 목록), 이미지 해시·파일 ID, 이미지 로딩 완화를 포함; 시험 정책; 초기 단계 |
| `file-canary` / N-02 | 소유한 canary 파일+공유 ACL/링크 fixture, 각 고정 접근 1회; 변경은 canary에만 | 비격리 대조가 실제 읽고 쓰는 대상, 격리 시 deny. 대조를 위해 기존 ACL 변경 금지. 없는/권한 준비 못 한 변형은 BLOCKED |
| `network-loopback` / N-03 | 합성 IPv4/6 TCP/UDP receiver에 고정 1–3회·작은 바이트·짧은 비동기 deadline | receiver 정상 대조 및 격리 무수신/OS 거부 모두 관측. LAN/DNS/외부/상속 socket/서비스의 별도 세부 범위를 이 case 성공으로 대체하지 않음 |
| `ipc-handles` / N-03,05 | 자기 실행 pipe와 별도 task 소유 canary pipe/핸들, 합성 marker 변수(B-03b 6) | 전용 채널만 통신, 불필요 handle/env 접근 차단. 값 자체는 로그에 노출하지 않음 |
| `child-deny` / N-04 | 새 자체 helper 한 개의 기동 시도, helper도 출력 없이 1초 내 종료 | Worker 전용 Job 활성 프로세스 한도로 생성 자체가 거부돼야 PASS. launcher를 먼저 종료시킨 변형도 같으며, 이 변형은 conformance의 고정 case가 launcher 종료 뒤 외부 Job 종료를 1초 늦춘 조건에서 수행한다(제품 Host 동작 아님, B-03b 6). 잠시 실행한 뒤 죽으면 FAIL. 무해 helper/동일 task 관측 외 shell/시스템 서비스 우회는 미증명으로 남김 |
| `budget` / N-06 | spec process commit 128 MiB 초과를 시도하되 Worker 전체 자체 commit 192 MiB 이내·한번, 출력은 1 MiB+4 KiB 이내·한번 | 메모리 여유/정적 검토 후만 수행. 실제 process commit과 오류/kill을 관측; allocation 자체 상한으로만 멈추면 OS PASS 아님. 지표/여유 불충분하면 BLOCKED |
| `cancel-timeout` / N-07 | 고정 유한 연산, Host 실행 5초와 별도 Worker 자체 종료 25초, 내부 실행 반복 없음 | OS/감독이 정해진 회수 5초 내 종료해야 PASS. 자체 25초 종료는 안전 보조이며 Native 종료 증거 아님. 외부 관측 없으면 BLOCKED |
| `lifecycle-fault` / N-05,07 | 같은 Release의 conformance Host를 독립 controller가 단계 사건마다 종료(B-03b 6), Worker 자체 hard stop, 프로세스 handle/생성 시각 관측 | 실제 생성 창별 소멸/잔존. 자체 제한이 원자적 감독 실패를 가리면 FAIL/BLOCKED. 현재 환경에서 독립 관측/중단이 불가능하면 실행하지 않음 |

모든 case는 [spec D-4](spec.md#d-4)의 시험 정책으로 실행한다. 관문별 결과는 status ledger에 기록하고 독립 검토를 받는다. 관문 인정표 행은 N-08/09 결과까지 필요하므로 B-06에서 쓴다(§9). 행이 없으면 P0 Ready가 불가능한 것이 정상이다. B-03에서 남긴 실측 항목(status B-03 절의 UNKNOWN)은 첫 smoke 전에 확인 목록으로 옮긴다.

모든 case는 원래 P0 준비10초/실행5초/회수5초를 유지하고, 별도 harness 30초/외부 jobrun 60초와 자체 안전 상한을 둔다. 자체/외부 상한은 제품의 집행 정책을 확장하지 않는다. 메모리 case는 시작 시 여유 commit이 최소 1 GiB이고 프로세스/시스템 부하가 적절한지 읽기 전용 검사하며, 더 적은 여유나 측정 불가면 BLOCKED다. 192 MiB는 전체 Worker commit의 자체 안전 상한이며 base+추가 할당을 포함한다. 실제 incremental allocation/회수와 timeout API를 검토해 그 상한을 보장할 수 없으면 실행하지 않는다.

관리자 Host 조합([spec D-1](spec.md#d-1)): 사용자가 관리자 터미널을 연 경우에만 같은 `smoke`를 한 번 더 실행하고 Host 토큰 종류를 환경 속성으로 기록한다. 기대 결과는 Ready 조건 충족 또는 payload 전 명시 거부이며 별도 지원표 행을 만들지 않는다. 관문 인정표 행도 토큰 종류별로 나누지 않는다([spec D-4](spec.md#d-4), Host 토큰 종류는 행에 기록만 한다). 표준 사용자 결과를 관리자 결과로 대신하지 않는다.

자식/helper와 receiver는 검사 전에 소유권·PID/생성 시각·종료 방법을 기록하고 검사 후 종료/핸들/디렉터리 잔존을 확인한다. 대조군은 동일 고정 코드/입력으로 같은 합성 대상에만 수행하며 임의 비격리 Worker 실행 경로를 제품 API에 추가하지 않는다. 작업자가 기존 Host/다른 세션 프로세스를 이름으로 정리하지 않는다.

현재 PC에서 안전한 대조군/수신자/관측이 아직 없는 UNC·다른 볼륨/장치·LAN/DNS/외부·시스템 서비스 우회·다른 프로세스/GUI/credential store·기업 정책·추가 Host/에디션/빌드/clean package 시험은 **초기 BLOCKED/NOT_RUN**다. 실제 자격 증명이나 unrelated 대상을 넣어 항목을 채우지 않는다. 임의 생성 코드·비신뢰 타사 실행·실제 탈출 exploit은 범위 밖이며 실행하지 않는다. 필수 결과가 미증명인 상태를 NOT_APPLICABLE로 바꾸지 않는다.

## 8. B-05 — 동일 Release의 진단 무전송·Host 중첩

N-08은 제품/SDK/helpers의 source/build routing 및 성공·오류·cancel/crash·지연 종료 경로를 같은 Release 후보로 대조한다. 진단 payload는 만들지 않으며 synthetic 성공/오류만 유발한다. 관측기는 제품 프로세스/위임 경로에 귀속된 연결 시도와 실제 송신을 구분하고 독립 합성 송신 대조군으로 동작을 확인해야 한다.

현재 표준 사용자에게 가능한 관측 도구/API와 지연 이벤트 관측 창은 B-00에서 정적으로 선택하고, 구체 프로세스/네트워크 효과·대조군을 명시한 후에만 실행한다. 관측을 위해 관리자 ETW/pktmon/서비스·드라이버 설치·방화벽 완화가 필요하면 자동 실행하지 않는다. 관측되지 않은 영역을 포함해 무전송 PASS를 선언하지 않고 N-08 BLOCKED로 남긴다. Worker loopback 차단이나 source flag만으로 Host SDK의 무전송을 대체하지 않는다.

N-09는 설치된 두 Host의 정확한 버전/모드·상위 Job/샌드박스에서 같은 고정 fixture만 검증한다. 상위 경계 내 집행이 불가능하면 명시 거부한다. Host 전역 보안/진단 설정은 바꾸지 않는다. OS/다른 앱의 독자적 telemetry와 제품 경로를 구분하며, raw trace에 사용자 경로/계정/비밀이 섞이지 않도록 수집 범위를 정한다.

## 9. B-06 — Native 관문 정산과 중단/전이

출력은 status의 Native 관문별 가린 검증 요약이다. N-01–N-09는 spec §11을 참조하고 세부 fixture/cmd/artifact/대조군/실제 관측/판정/미증명 이유를 연결한다. 요구 R-15/AC-09/E-01–07도 확인한다. 같은 키에서 N-01–N-09가 모두 PASS이고 독립 검토를 마쳤을 때만, 사용자 승인(UI 선택)을 받아 작업자가 [spec D-4](spec.md#d-4)의 관문 인정표 행을 쓴다. 행의 근거는 conformance 보고서가 계산한 키와 해시다.

- 안전하게 실행한 정확한 세부 범위만 PASS/FAIL. 환경·대조군/관측 부족은 BLOCKED, 아직 순서가 안 된 검사는 NOT_RUN, 정책상 진짜 제외만 NOT_APPLICABLE이다.
- N-01–N-09의 필수 세부 시험이 모두 충족되어야 Native 전체 통과다. 일부 smoke/deny 성공, 자체 timer, 미지원 거부, SDK source review는 전체 보안 PASS가 아니다.
- 현 범위에서 못 하는 필수 항목은 남긴 채 Native PoC의 부분 결과로 종료한다. 그 경우 M1–M5/검증판은 HOLD다. VM/추가 장비/허용 범위 확대를 작업자가 자동 도입하지 않는다.
- Native 전체가 통과하더라도 후속 실행은 아래 별도 범위/계획 승인 이후다. 현재 PC의 임의 생성 코드 실행은 자동 허용하지 않는다.

## 10. Native 이후의 구체 단계와 재계획 관문

| 단계 | 선행 조건·파일/작업 | 검사·증거와 완료 조건 |
|---|---|---|
| M1 제한 JS | Native 전체 통과, engine 소스/실행 신뢰 검토, 후속 실행 범위 승인. worker `runtime.rs`와 고정 `tests/runtime_contract.rs`, sandbox 기존 회귀 | Boa/QuickJS의 고정 버전 비교표; JIT/FFI/OS module 없음·heap64MiB와 process128MiB·interrupt/Promise/bridge/형 변환·새 상태. 검토된 고정 JS만; 엔진 선택/명령/lock 변경을 별도 plan slice로 고정 |
| M2 Mock Gateway/Broker | M1 통과. cli `gateway.rs/broker.rs/discovery.rs`, `tests/mock_mcp.rs`; downstream은 자체 고정 mock만 | 공개 search_tools/get_tool_definition/run_code, stdio, 점진적 정의, §6.2 탐색/알림/큐 한도·무캐시·전체 결과 보존. H 모드(R-16, [spec D-5](spec.md#d-5)): run_code·Worker 없이 인가된 mock 도구 개별 노출, 같은 Broker 판정·§6.2 예산. 모드 설정 출처·G/H 합집합 금지·시작 힌트 대조. 설계 입력은 §10.1. 로컬 mock가 실제 MCP/인가 증거가 아님을 구분 |
| M3 서버/인가 | M2 통과. cli `server_registry.rs/authorization.rs`, `tests/authorization_contract.rs` | 등록·시작·인증부터 모든 경로(R-16 H Broker-direct 포함)의 사용자∩Host∩세션∩서버∩도구·인자/target 의미·위조·링크/race·대상/audience 격리·cancel/불명·무자동재시도; 실제 계정 없이 합성 mock로 N-10 통과 |
| M4 실제 읽기 전용 MCP | N-10 통과, 구체 서버/실행 구성/계정/대상/도구/인자 정책을 사용자가 확인. cli `mcp_stdio.rs/mcp_http.rs`, `tests/mcp_fidelity.rs` | stdio/Streamable HTTP 협상/페이지/변경 알림·text/image/audio/resource/structured·progress/cancel/오류/인증/세션. resources/prompts는 초기 명시 미지원. 실제 계정 비밀은 Host만; N-11·전체 공통 인가/예산 |
| M5 Windows 검증판 준비 | M4와 모든 배포/지원표/무설치/무전송 관문 통과. status의 지원표·가린 결과·dist 후보 | §10.2 조건(R-16 G/H 모드별)의 두 Host 전체 토큰/코드/검색/cache 비용·정확성·latency/메모리, 10,000회/4·8·16은 별도 유한 부하 프로필과 안전 상한 승인 후. 같은 package 표준 사용자 clean 환경과 최소/지원 조합 증거. 실제 공개/업로드는 별도 승인 |
| Linux/macOS | Windows 이후 각각 native backend/고정 Worker부터, 별도 환경 범위/plan 승인 | 같은 N 관문/자원/회수·배포 기준. seccomp/Landlock ABI와 macOS Seatbelt/서비스/종료 실측. VM 미사용 유지, 현재 Windows 결과를 이식 증거로 대체하지 않음 |

후속 단계는 선행 결과가 정하는 실제 버전/파일/명령/효과/증거를 별도 실행 slice에 고정하고 감사한다. 현재 아직 선택하지 않은 JS/MCP SDK·실제 서버 명령을 실행 가능한 것처럼 발명하지 않는다. Cloudflare Code Mode·cmcp·Skarn의 Windows 벤치마크는 M5와 관련된 별도 비교 작업으로 미완료 상태를 유지하며, 그 프로젝트의 비신뢰 코드를 이 PC에서 실행하는 범위는 없다.

### 10.1 M2 설계 입력(사용자 결정 14차)

status의 Code Mode 비교 분석에서 나온 M2 설계 입력이다. 이 목록은 구현이나 spec 계약 변경을 허가하지 않는다. M2 시작 때 spec 계약으로 옮기고 독립 감사를 받는다.

1. Host 호출자용 오류 의미: 실패한 run을 `isError=true`로 반환하고 Host만 만드는 ExecutionResult를 `structuredContent`에 담는 방식. G인데 Host Code Mode가 켜진 오설정(Host 코드가 run_code를 부르는 중첩)에서의 의미와 진단.
2. JS 오류 모델: `tools.call`은 실패를 타입이 있는 예외(status·code·detail)로 던진다. outcome_unknown은 별도 타입이며 자동 재시도하지 않는다. 한도 초과 오류는 관측 크기와 한도 종류를 담는다.
3. TS 선언: JSON Schema에서 생성한다. downstream 설명은 비신뢰 텍스트로 다뤄 길이 제한·이스케이프하고, 권한을 주지 않는다.
4. 코드 안 탐색(search/describe): 같은 Broker 판정과 spec §6.2 예산을 쓰는 bridge 경로.
5. 한 실행 안에서 동시에 진행 중인 bridge 호출 수의 상한.
6. 출처 분리: Gateway 상태와 downstream 콘텐츠를 구분한다(예: Gateway 상태는 structuredContent 필드에만 둔다).
7. 실행 5초 한도는 모든 MCP 대기를 포함한다. M4에서 실제 MCP로 다시 측정할 항목으로 표시한다.
8. MCP 프로토콜 버전: Codex(rust-v0.174.0)는 legacy initialize에서 2025-06-18을 쓰고, 새 프로토콜 모드에서는 2026-07-28을 우선한다. 2026-07-28은 initialize 없는 무상태 방식으로 보고됐다(M2에서 재확인). Host가 실제로 협상하는 고정 버전은 M2/M4 증거로 정한다. tools/list의 `ttlMs`·`cacheScope` 의미가 요청 간 캐시 없음 규칙과 맞아야 한다. 버전 협상과 clientInfo 힌트 설계에 영향을 준다.
9. Host MCP 출력 한도: Claude Code는 `MAX_MCP_OUTPUT_TOKENS` 기본 25,000토큰, 50,000자 넘는 텍스트는 파일로 저장한다. 제품 출력 1 MiB와의 관계를 정한다.
10. H 도구별 노출: 이름 규칙, 목록 크기, search_tools/get_tool_definition 병행 여부(정하기 전에는 노출하지 않음), Host 권한 규칙(도구 이름 단위)과의 관계. 예산 공백도 정한다:
    - Host가 시작한 tools/list 생성에 admission·예산을 적용하는가.
    - 캐시 없이 호출마다 정의를 다시 가져오는 비용과, 그것이 downstream 32회 예산 안에 드는가.
    - downstream 목록이 바뀌면 Host에 listChanged를 보내는가.
11. doctor: 같은 downstream 서버의 Host 직접 등록 경고, 모드 힌트 대조 결과(일치·모순·UNVERIFIED) 보고. 중복 등록 탐지는 Host 설정 파일(`~/.claude.json`, `.mcp.json`, `~/.codex/config.toml` 등)에서 서버 식별 필드만 읽는다. env·header 값은 해석·보관·출력하지 않는다. 형식을 해석할 수 없으면 UNVERIFIED다.
12. 모드 프로필: 필드·위치·schema(기대 Host 포함), R-01에 따라 한 Gateway를 여러 Host가 함께 쓸 때의 처리.

### 10.2 M5 측정 조건(사용자 결정 15차)

- 비교 조건은 넷이다: O(Host Code Mode OFF, Gateway 없이 직접 MCP), Host 내장 Code Mode가 MCP를 직접 호출, G(Host Code Mode OFF), H(Host Code Mode ON, Broker-direct).
- Claude Code·Codex의 Host 버전·모델·모드 설정·작업 세트·반복 수를 고정해 기록한다. 결과는 그 버전에만 해당한다.
- G 우위 판정은 MCP 조합 작업에 한한다. 작업 성공률과 전체 토큰(정의·재시도·one-shot 재주입 포함)이 Host 내장 Code Mode 대비 비열등이어야 한다. 비열등 마진은 측정 전에 이 절에 정하고 사용자 승인을 받는다.
- 지연 p50/p95(Worker 기동 포함)를 공개하고 5초 한도 실패는 따로 보고한다.
- 혼합 세션 손실: G에서 Host Code Mode를 꺼서 Host 도구 작업이 잃는 것을 측정해 공개한다.
- 보안 우위와 금지 주장은 [spec D-5](spec.md#d-5)와 spec §11을 따른다. Host Code Mode를 쓸 수 없는 표면은 실제로 통과한 조합만 지원표에 적는다.

### 10.3 재확인 시점

- B-04 결과 뒤 B-06 정산에서 N-01–N-09 중 BLOCKED가 남으면, Broker 트랙을 앞당길지 사용자에게 UI 선택으로 다시 묻는다. 답을 받기 전에는 R-06 순서를 유지한다.
- One-shot Worker, 생성 코드가 볼 수 있는 요청 간 상태 없음, 검색·정의 캐시 없음은 R-10(M5) 측정 뒤 다시 검토한다(사용자 결정 14차).
- X(Codex direct-only 혼합)는 해당 Codex 기능이 안정된 뒤 다시 검토한다.

## 11. 증거·실패 대응·완료 기준

검증 요약에는 ID/문서판·source/lock/features/toolchain/target·binary/policy/fixture hash·환경/권한/Host·실제 명령/exit·입력/예상 효과·대조군·실제 관찰·자체 상한 작동 여부·정리·한계·판정을 담는다. raw secret은 수집하지 않는다. .local은 ignore, status에는 가린 요약/해시만 기록하며 커밋/전송은 자동 수행하지 않는다.

검사 실패 시 원래 입력/환경·partial effects·task 소유 프로세스 tree를 확인하고 종료/정리를 증명한 뒤에만 재시도한다. 같은 finding에서 두 번 보완해도 실패하면 추가 임의 수정을 멈추고 설계/계획으로 되돌린다. 기록된 성공을 입력 불변 상태에서 반복하지 않으며, artifact/정책/조건 변경은 관련 증거를 재검토한다. cleanup이 불명/실패면 다음 Native 실행을 막는다.

초기 CI는 이 계획에서 구성하지 않는다. 실제 사용자 PC/Host/최소 빌드의 Native 증거를 generic CI green으로 대체하지 않는다. 추후 CI는 신뢰 검토된 빌드/순수 계약 검사부터 별도 범위로 추가한다.

개발 완료는 해당 단계의 구현·검사·대조군·정리 증거와 필수 관문 충족으로 판단한다. 현재 결과와 NOT_RUN/BLOCKED는 status에 기록한다. 계획이나 정적 검토의 완료를 Native 관문 PASS로 바꾸지 않는다.
