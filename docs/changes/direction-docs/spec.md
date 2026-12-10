# direction-docs 기술 계약

상태: 초안(소유자 승인 전). 요구사항은 [intent](intent.md)다. 마감 뒤 계약은 이 change가 만드는 [product](../../specs/product.md)와 [decisions](../../specs/decisions.md) D-9–D-12다.

## 1. product.md

새 파일 `docs/specs/product.md`, 제목 `# 제품 방향`. 첫 목록 항목에 소유 범위(아래 일곱 절)와 근거(2026-12-10 소유자 결정, D-9–D-12)를 적는다. 기술 계약 본문은 각 계약 문서가 소유한다고 밝힌다. 절 제목은 아래 그대로다(decisions 링크의 앵커).

1. `## 1. 목표`: Claude Code와 Codex에서 같은 읽기 전용 MCP 자료를 가져와 필요한 결과와 출처만 돌려주고, 직접 호출(O)·Host 앱(Claude Code·Codex) 내장 Code Mode(Native)·Gateway `run_code`(G)·Broker 직접(H)을 품질·비용·지연으로 비교할 수 있는 상태. 유지할 성질: 생성 코드는 실행마다 새 Worker에서만, Windows는 MXC Native PSEC와 관문 행 대조, 모든 Broker 경로 인가(주석·프로젝트 내용·도구 출력은 권한을 주거나 넓히지 않음).
2. `## 2. 비목표`: 실행 상태의 영속 저장과 재개(journal·Replay), Windows 밖 OS, 두 번째 JS 엔진, Worker 재사용, 요청 간 캐시, Promise 병렬 호출, 제품이 Host 앱 설정을 바꾸는 일, 원격·HTTP Gateway와 세션 결속, MCP 전체 적합성 주장. 다시 열려면 소유자 결정이 필요하고, §5에 있는 항목은 그 해제 조건도 충족해야 한다.
3. `## 3. 단계`: 문서 → 정비(의존성 갱신, 재관문 자동화, subst 드라이브 변경 Native 시험, n08 관측 예열) → M2 합성 Gateway(고정 합성 MCP 서버, stdio Gateway의 `search_tools`·`get_tool_definition`·`run_code`, H Broker 직접(mock), 두 세대 계약 시험, 합성 도구만 쓰는 Host 앱 smoke, 실제 서버·인증 없음. 합성 서버도 고정 로컬 등록과 허용 목록 인가를 거친다) → M3 서버 등록·인가 → M4 실제 읽기 전용 MCP 서버 하나와 §6 비교. 각 단계는 자기 change의 승인으로만, 순서는 소유자 결정으로만 바뀐다.
4. `## 4. MCP 버전 원칙`: 검증된 최신 개정(현재 2026-07-28)을 우선하고 이전 세대(2025-11-25 이하)의 승인된 부분집합을 명시적으로 지원한다. Host 앱↔Gateway와 Broker↔upstream의 버전 선택은 서로 독립이다. 이전 세대로 표현할 수 없는 최신 기능은 dispatch 전에 판별할 수 있으면 거부하고, dispatch 뒤에 발견하면 효과 상태를 보존해 돌려준다(성공 텍스트로 평탄화하지 않는다). 캐시 힌트는 보수적으로(목록 TTL 0, private) 두고 SDK의 암묵 캐시는 끈다. Host 앱이 접속한 세대는 관측으로만 판정해 doctor가 보고하고, 이전 세대가 관측되면 Host 앱 문서 기준의 수동 설정 안내만 보여 준다(개발 중 기능이면 그렇게 표시). 제품은 Host 앱 설정을 바꾸지 않는다. 이전 세대 지원의 제거는 별도 결정이다.
5. `## 5. 보류 항목과 해제 조건`: 표(항목 | 지금 지킬 경계 | 해제 조건), 일곱 행.
   - 실행 기록 DB: run·call ID, 사건 순서, 종료 상태, dispatch와 효과의 구분을 의미로만 정한다. 인자·결과 원문·자격 증명은 사건에 넣지 않는다. | 재시작 뒤 조회·재개가 필수 요구가 되고 영속·보존·삭제·민감 정보 정책을 소유자가 승인할 때.
   - Replay: 재실행·기록 조회·중단 재개를 다른 기능으로 정의하고, 비멱등 호출과 결과 불명 호출의 자동 재호출을 금지한다. | 복구할 업무·재현 범위·외부 멱등성 전략이 정해지고 영속 기록의 crash 시험을 설계할 때.
   - 두 번째 엔진(V8 등): 엔진은 Worker 안에 두고 core·protocol에 엔진 타입을 드러내지 않는다. | 대표 작업에서 호환성·성능 문제가 측정되고 신뢰 검토·메모리 한도·관문 재증명 비용을 넣어도 이득일 때.
   - Windows 밖 OS: MCP·Gateway 계층이 플랫폼 격리 core에 의존하는 방향을 지키고 capability 부족은 명시적으로 거부한다. | 실제 수요와 OS별 보장·배포·시험 환경, 소유자 승인이 있을 때(OS마다 검증된 core를 둔다).
   - Worker 재사용: 요청 상태가 Worker 밖으로 새지 않게 하고 pool API를 만들지 않는다. | 먼저 "실행마다 새 Worker" 규칙의 변경 결정이 필요하다. 그 뒤 상태·권한 잔류·누적 한도·종료 보장을 다시 증명할 수 있을 때.
   - 요청 간 캐시: 도구 메타데이터와 실행 결과를 구분하고 인가 주체·개정·정책 변경에 따른 무효화 경계를 문서화한다. | 승인된 실제 읽기 호출에서 비용이 반복 측정되고 TTL·총량·무효화·분리 정책을 합의할 때.
   - Promise 병렬 호출: call ID·호출 예산·취소 뒤 늦은 응답의 귀속을 보존하고, 순차 API 뒤에 숨은 동시 실행을 넣지 않는다. | 독립 I/O의 순차 대기가 실측 병목이고 동시성 상한·총 기한·upstream 한도를 함께 검증할 승인된 단계가 있을 때.
6. `## 6. 가치 측정`: M4에서 O/Native/G/H를 작은 과제로 비교한다. 비열등 여유와 반복 횟수는 실험 전에 소유자 UI로 정하고 측정값은 git 제외 기록에만 둔다. 합성 단계까지 P0 한도와 동기 `tools.call`을 유지하고, 실측이 병목을 보이면 계약과 증거로 개정한다.
7. `## 7. 개발 운영`:
   - 관문 행 키는 완화하지 않는다(부분 해시·UBR 제외 없음).
   - 재관문 비용은 (a) 재관문 자동화(정비 change. 상승 실행과 행 승인은 소유자 몫), (b) 일상 개발은 Debug·fake Backend, Release·재관문은 안정된 최종 후보에만, (c) Windows 누적 업데이트 뒤 월간 정비 창에서 일반 의존성 갱신과 묶기로 줄인다.
   - 주기 밖 재관문은 보안 권고, 키를 바꾸는 긴급 OS 업데이트, 중요한 core 결함 수정, 관문 증거 오류일 때만 한다.
   - CLI·Worker 이미지 해시를 바꾸는 변경은 어느 crate가 원인이든 행을 무효로 만든다. 공유 lockfile의 의존성 해석, protocol·중계 계약 개정은 core·Worker를 바꾼다. Gateway를 별도 실행 파일로 내는 목적은 Gateway만 바뀌는 릴리스에서 재관문을 없애는 것이며, M2는 Gateway 의존성 갱신이 core·Worker 이미지를 바꾸지 않게 하는 방법(예: 의존성 해석 분리, workspace 개정)을 보이거나 바뀌는 경우 재관문한다.
   - 의존성 갱신은 신뢰 검토(공개 권고·소스·build script·proc macro·native 라이브러리) 뒤에만 한다. windows-sys(FFI)·mxc-sdk(PSEC SDK, 검토한 커밋으로 고정)·rquickjs(엔진)·rmcp(MCP SDK)는 따로 검토한다.
   - Dependabot PR은 묶음 PR을 포함해 후보 발견이며 신뢰 승인이 아니다. 자동 merge를 두지 않는다. Dependabot alerts·security updates를 켜 둔다.

## 2. decisions D-9–D-12

D-8 행 뒤에 네 행을 더한다. 기존 행과 표 뒤 문단은 바꾸지 않는다. 각 행은 기존 행처럼 `<a id="d-N"></a>D-N` 앵커로 시작하고 날짜, 결정, 계약 위치를 담는다.

- D-9: 제품 방향 A(지금 코어 유지, 최신 MCP Gateway·Broker 완성, 가치 측정). C는 요구가 입증된 기능 단위로만. 목표·비목표·단계·해제 조건은 product가 소유. 위치: [product](../../specs/product.md).
- D-10: MCP 최신 우선·이전 세대 호환, rmcp `=3.13.0`(신뢰 검토 뒤, 기본 feature 끔, 필요한 transport만), Host 앱의 접속 세대는 관측으로만 판정·doctor 보고, Host 앱 설정 불변, MemBaton 참고 범위. 위치: [product §4](../../specs/product.md#4-mcp-버전-원칙), M2 change spec이 다시 기술.
- D-11: library crate `codemode-gateway`를 별도 실행 파일 `codemode-gateway.exe`로 낸다. `codemode.exe`는 관문 core(native-gate의 Host·launcher·Worker 감독)이고 Gateway와는 버전 있는 좁은 중계 계약으로만 통신한다. core는 격리 정책과 P0 상한을 Gateway 입력과 무관하게 정하고, 실행별 호출 예산과 Gateway가 알린 허용 호출 집합 밖의 ToolCall을 거부한다(이 집합은 권한 근거가 아니라 대조용이다). 인가·자격 증명은 Gateway가 소유한다. 도구 결과는 Gateway의 개정별 MCP 어댑터·Gateway의 제어 결과(추가 입력 요구·task·RPC 오류·미지원)·protocol의 Worker 데이터 계약(없음과 null 구분, 임의 JSON, 오류 의미 분리)으로 나누고 내부 IPC 버전을 올린다. 검증은 고정한 공식 schema 커밋·사람이 검토한 golden vector·끝단 합성 시험이다. 제품 판정은 core·Worker 관문 행, Gateway 계약·보안 시험, 두 실행 파일의 버전 handshake 시험을 모두 요구한다. M2 전까지는 [run-code §4](../../specs/run-code.md#4-mock-broker-등록인가)(Mock Broker는 cli 안)와 IPC v1이 유효하다. 위치: M2 change spec이 다시 기술.
- D-12: 관문 행 키 비완화, 재관문 자동화·최종 후보 집중·월간 정비 창, 주기 밖 사유 넷, 의존성 신뢰 검토와 핵심 의존성 개별 검토, Dependabot은 후보 발견(자동 merge 없음). 위치: [product §7](../../specs/product.md#7-개발-운영).

## 3. Dependabot

`.github/dependabot.yml`은 다음과 같다.

```yaml
version: 2
updates:
  - package-ecosystem: cargo
    directory: /
    schedule:
      interval: weekly
      day: monday
      time: "09:00"
      timezone: Asia/Seoul
    cooldown:
      default-days: 7
    allow:
      - dependency-type: all
    groups:
      routine-rust:
        applies-to: version-updates
        patterns: ["*"]
        exclude-patterns: ["windows*", "mxc-sdk", "rquickjs*", "rmcp*"]
        update-types: ["minor", "patch"]
  - package-ecosystem: rust-toolchain
    directory: /
    schedule:
      interval: weekly
      day: monday
      time: "09:00"
      timezone: Asia/Seoul
    cooldown:
      default-days: 7
```

- `allow: all`은 lock에만 있는 간접 의존성도 후보로 본다(직접 의존성이 셋뿐이다). 묶음 제외는 갱신 제외가 아니다. 제외한 의존성은 개별 PR이 된다.
- 0.x의 minor 묶음은 Cargo 호환 보증이 아니므로 검토 대상이다. git 고정 의존성(mxc-sdk)의 PR 생성 여부는 첫 실행에서 관측하고, 생기지 않으면 월간 정비 창에서 수동으로 본다.
- rust-toolchain PR은 `rust-toolchain.toml`만 바꾸므로 `Cargo.toml`의 `rust-version`과 `.devflow.json`의 검사 명령은 사람이 맞춘다.

## 4. privacy-check

- 계정 경로 세 형식(`Users\<이름>`, `Users/<이름>`, `Users\\<이름>`)에서 끝 구분자를 빼고 단어 경계 일치(`git grep -w`)로 찾는다. 뒤에 구분자·따옴표·공백·줄 끝이 와도 잡고, 더 긴 이름의 앞부분이면 잡지 않는다.
- 비교 이름은 로그인 이름과 `USERPROFILE`의 마지막 폴더 이름이다(같으면 하나). 시험은 `USERPROFILE`을 합성 경로로 바꿔 둘째 이름 갈래를 돈다(새 인자·옵션 없음).
- 출력 형식(종류·파일·개수, 값 없음)·종료 코드·나머지 검사는 그대로다. `-I`가 UTF-16·NUL 포함 파일을 건너뛰는 한계는 스크립트 주석에 적는다.

## 5. README

- 첫 문단: 제품 한 줄 설명(로컬 Code Mode Gateway, 새 Worker에서만 실행, Windows는 MXC Native PSEC와 관문 검증).
- `## 현재 상태`: 마감한 change(native-gate, run-code-slice, run-code-fixes)와 있는 것(4-crate, 순수 IPC v1, rquickjs Worker JS와 `tools.call`, Mock Broker 인가, 관문 행 대조), 없는 것(실제 MCP Gateway·Broker). 관문 행은 PC마다 git 제외 위치에 있고 맞는 행이 없으면 실행을 거부한다.
- `## 방향`: product 링크와 다음 단계 한 줄.
- `## 개발 문서`: 기존 표에 product를 더하고 decisions를 D-1–D-12로 고친다.
- `## 커밋 전 검사`: `.git/hooks/pre-commit`에 `exec pwsh -NoProfile -File scripts/privacy-check.ps1` 한 줄을 두는 설치 안내(clone마다 한 번).
- 끝 문단: AGENTS.md를 따른다는 문장은 유지한다. 진행 중인 change 문장은 `change-check` 안내만 남긴다.

## 수용 기준과 단언

| 기준 | 검사 | 입력 | 기대 | 하면 안 됨 |
|---|---|---|---|---|
| AC-1 | plan C-7(문자열 단언), C-5 | 바뀐 README | 낡은 문장 없음, §5 절·hook 줄·D-1–D-12 있음 | PC 고유 값 |
| AC-2 | plan C-3(링크·앵커), C-7(제목·행 단언, decisions 추가만) | 바뀐 Markdown 파일 | product 일곱 절 제목, D-9–D-12 앵커 행, 모든 상대 링크의 파일·앵커 존재, decisions diff에 삭제 줄 없음 | 깨진 링크, D-1–D-8 변경 |
| AC-3 | 파일 대조, main 반영 뒤 관측(plan C-6) | dependabot.yml | §3과 같음, 설정 오류 없음, PR 열림 | 자동 merge |
| AC-4 | privacy-check 양성·음성(plan C-1·C-2) | 임시 index의 합성 파일(세 형식·두 이름 갈래, 더 긴 이름), 현재 index | 양성 exit 1·종류 account-path·파일 하나, 더 긴 이름과 현재 index는 exit 0 | 값 출력, 임시 index를 커밋 |
| AC-5 | `git diff --stat` 범위(plan C-4) | BASE 대비 변경 | plan 목록뿐 | crates·Cargo·toolchain 변경 |

## 바뀌는 계약

- 새 `docs/specs/product.md`, `docs/specs/decisions.md`에 D-9–D-12 추가.
- 다른 계약은 바꾸지 않는다. D-11의 IPC 개정·중계 계약은 M2가, 재관문 자동화는 정비 change가 각 계약 문서에 넣는다.

## 보존

- D-1–D-8 행과 표 뒤 문단 문구 불변(plan C-7의 diff 단언).
- `crates/`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.devflow.json`, `AGENTS.md` 불변(plan C-4).
- privacy-check의 기존 검사 종류와 출력 형식 불변(plan C-1·C-2).
