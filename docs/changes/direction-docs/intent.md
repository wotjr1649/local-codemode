# direction-docs 요구사항과 범위

상태: 초안(소유자 승인 전). 기술 계약은 [spec](spec.md), 파일·명령·순서는 [plan](plan.md), 진행 상태는 git 제외 `.work/devflow/direction-docs.md`가 소유한다.

## 문제

- README가 실제 상태와 다르다. "현재 change(native-gate)는 … B-04를 진행 중", "JS·MCP는 아직 구현하지 않았다"라고 적혀 있지만 native-gate·run-code-slice·run-code-fixes가 마감됐고 rquickjs Worker JS와 Mock Broker `run-code`가 있다.
- 2026-12-10 소유자가 정한 제품 방향(목표·비목표, MCP 버전 원칙, Gateway 구조, 결과 계층, 보류 항목과 해제 조건, 의존성 갱신·재관문 운영)이 git 제외 기록에만 있다. 다음 change(정비·M2)가 기댈 추적 계약이 없다.
- 의존성 상태를 주기적으로 보는 장치가 없다. 공개 보안 권고 점검에서 간접 의존성 `serde_json`(mxc-sdk 경유)의 RustSec 권고 3건이 나왔지만 저장소는 알려 주지 않았다.
- privacy-check 독립 검토 지적: 끝 구분자 없는 계정 경로(따옴표·줄 끝으로 끝나는 문자열)와, 로그인 이름과 다른 프로필 폴더 이름을 놓친다. 새로 clone하면 pre-commit hook이 없다는 안내도 없다.

## 원하는 결과

출시 결과는 하나다. 제품 방향과 개발 운영 규칙이 추적 계약([product](../../specs/product.md), [decisions](../../specs/decisions.md) D-9–D-12)과 README에 있고, 저장소에 주간 Dependabot 설정이 있으며, privacy-check가 위 형식을 잡는다. crates·Cargo·toolchain은 바뀌지 않으므로 관문 행에 영향이 없다.

## 영향받는 사용자·시스템

- 소유자와 개발 에이전트: 다음 change(정비·M2)의 설계 입력.
- 문서: `README.md`, `docs/specs/product.md`(새 계약), `docs/specs/decisions.md`.
- 저장소 설정·도구: `.github/dependabot.yml`(새), `scripts/privacy-check.ps1`.
- GitHub: main에 반영되면 Dependabot이 주간 PR을 연다(자동 merge 없음). Dependabot alerts·security updates는 2026-12-10 소유자 승인으로 이미 켰다(이 change 밖).

## 제약

- [AGENTS.md](../../../AGENTS.md)의 공개 저장소 규칙: 이 PC의 빌드·UBR·에디션·관문 키 해시·측정 시간과 개인 정보를 추적 파일에 넣지 않는다. 커밋 전 privacy-check가 통과해야 한다.
- `crates/`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.devflow.json`, `AGENTS.md`는 바꾸지 않는다.
- 방향 문서는 결정을 기록할 뿐 구현·OS 변경·실제 MCP 연결·배포를 허가하지 않는다. 각 단계는 자기 change의 승인으로만 진행한다.
- 추측성 옵션을 두지 않는다. M2 이후의 세부 설계는 소유자가 정한 결정만 기록하고 나머지는 각 change spec에 남긴다.

## 결정

모두 2026-12-10 소유자 UI 결정이다(분석: 리드·Codex 독립 분석·MCP 공식 1차 자료).

- 방향 A: 지금 코어를 유지하고 최신 MCP Gateway·Broker를 완성해 가치를 측정한다. 좁은 경계(Gateway crate, 개정별 MCP 어댑터, Worker 데이터 계약, 실행·호출 사건의 의미)만 먼저 고정한다. C(영속 실행·다른 OS·두 번째 엔진)는 요구가 입증된 기능 단위로만 연다.
- 순서: 문서(이 change) → 정비 → M2 합성 Gateway → M3 인가 → M4 실제 읽기 전용 MCP 하나와 O/Native/G/H 비교.
- MCP: 검증된 최신 개정 우선, 이전 세대 호환. rmcp `=3.13.0`(신뢰 검토 뒤). Host 앱의 접속 세대는 관측으로만 판정하고 제품은 Host 앱 설정을 바꾸지 않는다. MemBaton에서는 개정별 응답 형태와 두 세대 계약 시험만 참고한다.
- 구조: library crate `codemode-gateway`를 별도 실행 파일로 낸다. `codemode.exe`는 관문 core로 남는다. 결과는 세 층으로 나누고 내부 IPC 버전을 올린다. CLI·Worker 이미지 해시를 바꾸는 변경은 어느 crate가 원인이든 행을 무효로 만든다.
- 보류 항목은 M2에서 만들지 않고 지킬 경계와 해제 조건을 기록한다. P0 한도와 동기 `tools.call`은 합성 단계까지 유지한다. 가치 측정의 판정 기준은 실험 전에 소유자가 정한다.
- 재관문: 키를 완화하지 않는다. 자동화·최종 후보 집중·월간 정비 창으로 줄이고, 주기 밖 재관문은 정해진 사유일 때만 한다.
- 의존성: 갱신은 정비 change의 첫 작업이며 호환 갱신·windows-sys·mxc-sdk를 따로 검토한다. Dependabot은 주간 검사, 일반 갱신 묶음 PR, 핵심 의존성 개별 PR, 자동 merge 없음.
- 미확인 항목: 실제 협상 세대와 Codex 플래그 동작은 M2의 합성 Host smoke에서 관측한다.
- 이 change: ID·브랜치 `direction-docs`, BASE `0eed3bc`(PR #1 병합 커밋). privacy-check 지적 중 계정 경로 형식·프로필 이름·hook 안내를 함께 고친다.
- 제안: 목표·비목표·보류 조건·개발 운영의 소유 위치로 새 계약 `docs/specs/product.md`를 둔다(지금 소유 문서가 없다).

## 열린 질문

없음(product.md 신설 제안은 문서 승인으로 정한다).

## 수용 기준

- [ ] AC-1 README가 마감된 change와 맞는다. 낡은 상태 문장("B-04 진행 중", "JS·MCP는 아직 구현하지 않았다")이 없고, 현재 상태·방향·문서 표(product 포함, decisions D-1–D-12)·pre-commit hook 설치 안내가 있다.
- [ ] AC-2 `docs/specs/product.md`가 spec §1의 일곱 절을 갖고, decisions에 D-9–D-12 행이 있으며, 바뀐 문서의 상대 링크와 앵커가 모두 실제 파일·제목으로 풀린다.
- [ ] AC-3 `.github/dependabot.yml`이 spec §3과 같다. main 반영 뒤 첫 Dependabot 실행에서 설정 오류가 없고 갱신 PR이 열린다.
- [ ] AC-4 privacy-check가 spec §4의 형식을 잡는다. 임시 index 양성 시험은 exit 1이고 값을 출력하지 않으며, 현재 index는 exit 0이다.
- [ ] AC-5 변경 파일이 plan의 목록뿐이고 `crates/`·Cargo·toolchain·`.devflow.json`·`AGENTS.md`는 그대로다.

## 범위 / 제외 / 의존·권한

- 범위: README, product.md, decisions D-9–D-12, dependabot.yml, privacy-check.ps1.
- 제외: 의존성 갱신 자체(정비 첫 작업), 재관문 자동화, Gateway·IPC·중계 구현, workspace·native-gate·ipc-protocol·run-code 계약 수정(각 구현 change가 한다), Host 앱 설정 변경, hook 자동 설치(안내만).
- 의존: PR #1 병합(`0eed3bc`, 완료).
- 소유자 권한이 필요한 효과: 문서 승인, 커밋, push·PR·merge. main 반영 전에는 Dependabot이 동작하지 않는다.
