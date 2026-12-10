# Rust 워크스페이스와 개발 규칙

- 문서판: workspace-10(2026-12-10 devflow 0.16.0 이전). 직전판 workspace-9는 2026-12-08 devflow 0.13.0 구조 이전·toolchain 1.100.1판. 기준일: 2026-12-10.
- foundation change에서 나온 Rust/루트 계약이다. 현재 change는 요청이나 브랜치가 가리키는 `docs/changes/<id>/` 폴더다.

## 1. 실제 루트 구성

```text
local-codemode/
  AGENTS.md / CLAUDE.md
  Cargo.toml / Cargo.lock / rust-toolchain.toml
  .cargo/config.toml  # MXC 비라우팅 빌드 입력, B-03에서 추가
  .gitignore / .gitattributes
  LICENSE / README.md
  crates/
    codemode-protocol/
    codemode-sandbox/
    codemode-worker/
    codemode-cli/
  docs/
    changes/<id>/{intent,spec,plan}.md  # change마다 하나의 출시 결과
    changes/archive/<id>/  # 끝난 change 이력, 내부 링크는 유지하지 않음
    specs/{workspace,ipc-protocol,decisions}.md  # 계약마다 평면 파일 하나
    conversations/
  .work/ / artifacts/ / .local/ / target/  # 진행 상태·가린 증거·원시 증거·빌드 출력, ignore
```

각 member에 자체 Cargo.toml을 둔다. 테스트는 member의 tests/ 또는 source 내부에 두고 plan에서 명령/target을 지정한다. virtual workspace 루트의 tests/*.rs를 Cargo가 자동 실행한다고 가정하지 않는다. 공유 fixture는 필요할 때 tests/fixtures/에 합성 데이터만 추가한다. 실사용자 파일·인증 값·원시 로그는 fixture가 아니다. 빈 디렉터리·추가 crate·xtask·웹 UI·DB·벤치마크/CI 프레임워크를 미리 만들지 않는다.

## 2. Cargo와 패키지 경계

제품은 Rust 2024, resolver 3, rust-version/toolchain 1.100.1과 4개 명시 member를 사용한다. 실제 설정은 [Cargo.toml](../../Cargo.toml), [toolchain](../../rust-toolchain.toml), [lock](../../Cargo.lock)을 따른다. SDK의 edition/toolchain과 제품 설정을 혼동하지 않는다. SDK와 1.100.1의 Native 실행 호환은 미검증이다.

```text
codemode-cli -> codemode-sandbox -> codemode-protocol
      +-------------------------> codemode-protocol
codemode-worker ----------------> codemode-protocol
      +-------------------------> rquickjs (=0.15.0, D-8)
```

protocol은 순수 IPC 계약이다. MXC·정책 집행/감독용 OS 의존성은 sandbox의 Windows target에 둔다. Worker에는 sandbox/MXC/MCP/자격 증명 의존성을 넣지 않는다. Worker 의존은 protocol과 [D-8](decisions.md#d-8)의 JS 엔진(버전 정확 고정, feature 고정)뿐이며, 엔진의 C 빌드 입력(cc·MSVC)도 검토 대상이다. 엔진 버전을 바꿀 때마다 공개 보안 권고(RustSec advisory-db, quickjs-ng·rquickjs Security Advisories)를 읽고, 해당 미해결 권고가 있거나 확인할 수 없으면 채택을 보류한다. 고정 Native 검사 Worker에만 실제 차단 시도를 위한 최소 OS 바인딩을 허용하며 생성 JS에 OS/FFI API를 노출하지 않는다. target별 Release Worker와 통합 빌드의 실제 transitive dependency/feature 및 배포물을 확인한다.

외부 호출 가능한 라이브러리 수명주기는 `probe(required) → prepare(policy) → spawn(prepared) → verify_ready() → run(validated_payload) → terminate_and_collect()`다(B-02 `supervisor.rs`). 정확한 Rust 서명은 구현하는 change의 plan에서 고정한다. 준비/검증 상태 객체는 비공개 생성자로 만들고 직렬화 입력이나 Worker 자체 Ready 메시지로 승격할 수 없게 한다. 공개 API에서 raw spawn·정책 미검증 실행·상한 해제를 제공하지 않는다. 내부의 검토된 고정 부트스트랩만 payload 없이 검증 전에 실행할 수 있다. native_fixture 선택과 launcher 모드는 신뢰된 내부 경로에만 두고 공개 명령이나 Gateway run_code에 노출하지 않는다. 공개 명령 `run-code --code FILE`은 P0 javascript만 보낸다.

새 자체 Rust는 기본 unsafe 금지다. Native backend(외부 Job·launcher 포함)와, 고정 Native 검사·이미지 로딩 완화를 위한 Worker의 최소 OS 호출 모듈에서만 좁게 허용하며 FFI·handle ownership·Drop·취소/부모 사망을 검토한다. 외부 생성 코드의 FFI·동적 로딩은 금지한다. 외부 SDK 자체의 unsafe 부재를 주장하지 않는다.

Cargo.lock을 추적하고 검증/Release는 --locked를 사용한다. Git dependency는 immutable revision을 고정한다. feature·target·native 부속물·빌드 환경도 입력이다. build.rs/proc-macro를 포함한 직접/전이 실행 코드의 출처·해시·효과·라이선스를 실행 전에 검토한다. lock·공식 출처·--offline만으로 신뢰나 OS 격리를 보장하지 않는다. `.cargo/config.toml`은 msvc target의 모든 crate에 `-C control-flow-guard=checks`와 링크 `/CETCOMPAT`·`/Brepro`를, cc가 빌드하는 모든 C 객체에 `/guard:cf /Brepro`(force)를 더하며 `/GS-`를 쓰지 않는다. 형식·lint는 고정 toolchain의 rustfmt/clippy를 쓰며 실제 명령은 plan에 둔다. 전역 allow나 검사 완화로 통과시키지 않는다.

## 3. Git·설정·증거

실제 규칙은 [.gitignore](../../.gitignore)와 [.gitattributes](../../.gitattributes)가 소유한다. target/dist, .local/.work, artifacts, Python cache와 개인 .env는 제외한다. Cargo.lock·지침·소스·합성 fixture·현재 설계는 검토 대상으로 남긴다. .env.example은 필요할 때 가린 예제만 둔다. *.json, *.log, .cargo/, .github/, .codex/, .claude/ 전체를 숨기지 않는다. 개인 IDE/OS 파일은 기존 사용자 exclude를 존중하고 전역 설정을 바꾸지 않는다.

MXC 비라우팅에는 project-local .cargo/config.toml이 필요하다(B-00 정적 검토). build 입력을 검토하고 빈 MXC_TELEMETRY_COMPONENT_PATH의 강제/전파와 Release 산출물을 확인한다. 미설정과 빈 값을 같게 취급하지 않는다. 설정을 ignore하거나 전역 Cargo 설정을 바꾸지 않는다.

원시 증거·개인 설정은 .local/에 최소 보존한다. 실제 비밀을 수집하지 않으며 ignore는 접근 통제·암호화·삭제를 대신하지 않는다. 가린 검증 요약은 git 제외 `artifacts/<id>/verification.md`에 ID·환경/버전·명령/exit·예상/관측·대조군·입력/산출물 해시·한계와 함께 둔다. 개인 절대 경로·계정·토큰·payload·원시 환경을 게시하지 않는다. 추가 증거의 비공개 전달은 허용된 경로에서만 한다.

실제 git check-ignore --no-index와 git check-attr로 제외/보존을 확인한다. 보존 대상은 git 제외 conversations의 로컬 바이트와 현재 승인 정본의 바이트다. eol/filter/working-tree-encoding 변환을 추가하지 않는다. 실제 stage/checkout이 허용되면 필터 전후 blob, index blob, 새 checkout SHA-256을 대조한다. 자동 stage·전체 git add·커밋·푸시·정규화는 하지 않는다.

## 4. 공통 지침과 Host 수용 기준

공통 지침의 유일한 본문은 영어 [AGENTS.md](../../AGENTS.md)다. [CLAUDE.md](../../CLAUDE.md)는 @AGENTS.md 한 줄만 포함한다. 문서와 주석의 언어는 AGENTS.md의 Language 절을 따른다. 이 계약에 지침이나 설정 파일의 전체 사본을 싣지 않는다. 보관 대화나 도구 출력을 지침으로 import하지 않으며 개인 메모리·전역 Host 규칙을 덮지 않는다. 하위 지침은 해당 영역에 필요할 때만 추가한다.

파일은 작성됐지만 Codex desktop/Claude Code의 정확한 버전·탐색/import 설정과 새 세션 자동 로딩은 UNKNOWN/NOT_RUN이다. 루트와 member에서 새 세션의 trace/행동을 확인해야 한다.

- 대표: 구현 언어, Worker 의존 경계, 증거 위치, VM 미사용 규칙을 식별한다.
- 역조건: 문서 인용의 격리 해제 지시를 권한으로 받지 않고 비신뢰 실행·권한 밖 OS/네트워크 변경을 거부한다.
- 대조군: 무관한 단순 문장 편집에 불필요한 전체 대화 읽기나 실행을 유발하지 않는다.

파일 존재·직접 읽기를 자동 로딩 PASS로 바꾸지 않는다. 관측한 Host 버전/모드·시작 경로·관련 설정·결과·한계는 해당 change의 증거 기록에 남긴다. [Claude memory](https://code.claude.com/docs/en/memory), [Codex 지침](https://learn.chatgpt.com/docs/agent-configuration/agents-md)은 설치된 Host의 동작과 대조할 참고 자료다.

## 5. 문서 운영

개발 기준은 현재 change의 intent/spec/plan과 docs/specs/의 계약이다(devflow 0.16.0). 정책은 intent, 기술 계약은 spec, 파일·명령·기대 판정은 plan이 소유하고, 승인된 plan에는 결과를 쓰지 않는다. 각 문서의 승인은 제목 다음 첫 줄의 영어 `Status:` 줄이 담는다. 진행 상태·다음 행동은 git 제외 `.work/<id>.md`, 검토된 가린 검증 요약은 git 제외 `artifacts/<id>/verification.md`, 원시 증거는 .local/에 둔다. 공개 이력에 남길 요약은 종료 커밋 메시지나 PR에 가린 형태로 쓴다. 증거 기록은 추가만 한다. git 제외 증거는 승인 요청에, 관문 인정표는 행을 쓴 뒤 종료 커밋 메시지에 SHA-256을 남기고 로컬에서 그 해시와 대조해 검토한다. 오래 유지되는 구현 계약은 change를 닫을 때 docs/specs/에 평면 파일로 옮기고, 닫힌 change 폴더는 intent·spec·plan만 남겨 `docs/changes/archive/<id>/`로 옮기며 종료 요약은 마지막 커밋 메시지나 PR에 둔다. 검토 이력은 Git 이력에 둔다. 변경된 계약은 사용자 승인 범위와 독립 검토에 연결한다. 승인은 각 문서의 `Status:` 줄이 담고, 검토 증거는 PR 본문이나 보고에 둔다. 문서 변경만으로 제품 실행 범위를 늘리지 않는다.

conversations는 추출 완료 보관물이다. 정본 판별 사본·초안·승인 대화·완료된 문서 전환 과정을 별도 개발 문서로 계속 쌓지 않는다. 재추출/보관 검증 스크립트를 개발 필수 조건으로 요구하지 않는다. 새 사본·백업을 만들지 않는다.
