# direction-docs 개발 계획

상태: 초안(소유자 승인 전).

## 목표

[spec](spec.md) §1–§5를 반영해 방향 계약·README·Dependabot·privacy-check를 고친다.

## 파일과 순서

- **T-1 product:** `docs/specs/product.md`(새, spec §1).
- **T-2 decisions:** `docs/specs/decisions.md` D-9–D-12 행(spec §2).
- **T-3 README:** `README.md`(spec §5).
- **T-4 Dependabot:** `.github/dependabot.yml`(새, spec §3).
- **T-5 privacy-check:** `scripts/privacy-check.ps1`(spec §4). 인터페이스 변화 없음(인자 없음, 출력·종료 코드 같음).
- **T-6 검사:** 아래 C-1–C-5, C-7.
- **T-7 통합(소유자 승인 뒤):** 커밋 → push → PR(base main) → merge → C-6 관측.

재사용: 기존 decisions 표 형식, run-code-fixes에서 쓴 privacy-check 양성 시험 방식(임시 index).

## Git

BASE `0eed3bc`(PR #1 병합 커밋, main), 브랜치 `direction-docs`. 남의 변경과 untracked는 보존한다. 자동 stage·commit·push는 하지 않으며 커밋·push·merge는 각각 소유자 UI 승인 뒤에 한다. merge는 merge commit 방식이다.

## 입력과 조건

- pwsh 7, Git, gh(인증된 소유자 계정). 빌드와 Native 실행은 없다.
- 승인 문서 SHA-256, `change-check build direction-docs` ready.

## 명령과 기대 단언

- **C-1** `pwsh -NoProfile -File scripts/privacy-check.ps1` → exit 0, 출력 없음.
- **C-2** 양성·음성 시험(임시 `GIT_INDEX_FILE`, 끝나면 지움):
  - 양성: 합성 파일 하나에 세 줄 — 로그인 이름의 `"C:\Users\<이름>"`(따옴표 끝), 합성 프로필 이름의 `C:/Users/<프로필>`(줄 끝), `"C:\\Users\\<프로필>"`. `USERPROFILE`을 `C:\Users\<프로필>`(합성 이름)로 두고 실행 → exit 1, 출력은 `account-path` 줄이며 이름 값이 없다. 형식마다 한 줄씩만 둔 별도 실행 셋으로 각각 exit 1도 본다.
  - 음성: 더 긴 이름(`C:\Users\<프로필>x\a`)만 둔 파일 → exit 0.
- **C-3** 링크·앵커 대조: git 제외 작업 스크립트 `.work/devflow/linkcheck.mjs`(node)가 바뀐 Markdown의 상대 링크마다 파일 존재와, `#` 앵커가 대상 문서 제목의 GitHub slug(소문자, 구두점 제거, 공백→`-`) 또는 `<a id>`와 같은지 본다 → 실패 0건. 출력 요약을 증거 기록에 남긴다.
- **C-4** `git diff --stat 0eed3bc` → `README.md`, `docs/specs/product.md`, `docs/specs/decisions.md`, `.github/dependabot.yml`, `scripts/privacy-check.ps1`, `docs/changes/direction-docs/*`만 있다.
- **C-5** 공개 검토: 바뀐 파일에 PC 고유 값(빌드·UBR·에디션·키 해시·측정 시간)과 Host 설치 버전이 없다(검토, C-1 보완).
- **C-7** 문자열 단언(`rg`): README에 `B-04`와 `아직 구현하지 않았다`가 없고 `## 현재 상태`·`## 방향`·`## 개발 문서`·`## 커밋 전 검사`·`exec pwsh -NoProfile -File scripts/privacy-check.ps1`(한 줄 전체)·`D-1–D-12`가 있다. product에 spec §1의 일곱 제목이 그대로 있다. decisions에 `id="d-9"`–`id="d-12"`가 있고 `git diff -U0 0eed3bc -- docs/specs/decisions.md`에 `-`로 시작하는 내용 줄이 없다.
- **C-6**(main 반영 뒤) `gh pr list --author app/dependabot`와 저장소 Dependabot 화면에서 설정 오류가 없고 PR이 열렸는지 본다. 오류가 있으면 고치는 작은 후속 커밋을 소유자 승인으로 낸다.

## CI

CI는 구성하지 않는다. 위 로컬 검사가 필수이며 문서가 바뀔 때마다 다시 돈다.

## 위험

- Dependabot이 첫 실행에서 여러 PR을 연다(serde_json 권고의 보안 PR 포함). PR은 자동 merge되지 않으며 반영은 정비 change의 신뢰 검토·재관문 절차를 따른다. PR을 merge하면 관문 행이 무효가 되므로 정비 전에는 merge하지 않는다.
- privacy-check 단어 경계 일치가 새 오탐을 낼 수 있다(계정 이름이 흔한 단어일 때, `…/users/<이름>` 꼴 URL). 오탐은 커밋을 막을 뿐 데이터 손실이 없으며 해당 줄을 고쳐 다시 커밋한다.
- 되돌리기: 커밋 revert. Dependabot alerts·security updates는 저장소 설정에서 끌 수 있다. 되돌릴 수 없는 효과: 공개 저장소에 push한 문서는 이력에 남는다(그래서 C-1·C-5를 커밋 전에 한다).

## 의존

PR #1 병합(완료). 소유자의 문서 승인, 커밋·push·merge 승인.

## 증거 위치

`.work/devflow/direction-docs.md`, `artifacts/direction-docs/verification.md`.

## 결정됨

- 2026-12-10 소유자(UI): intent "결정"의 항목 모두. ID·브랜치 `direction-docs`, BASE `0eed3bc`.

## 버린 대안

- 목표·비목표를 README나 decisions 행에만 둠: README는 계약이 아니고, 표 한 행에는 보류 조건 표가 들어가지 않는다.
- 운영 규칙을 workspace·native-gate에 나눠 넣음: 이 change가 구현 계약을 건드리게 된다. 해당 구현 change(정비·M2)가 옮긴다.
- hook을 `core.hooksPath`로 자동 설치: Git 설정 변경은 요청 범위 밖이라 안내만 한다.
- Dependabot 월간 검사: 보안 외 갱신 발견이 늦다(소유자가 주간을 골랐다).

결과는 체크포인트나 증거 기록에 두고 여기에는 쓰지 않는다.
