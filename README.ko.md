# local-codemode

[English](README.md) | [한국어](README.ko.md)

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고, 모델이 쓴 제한된 JS 코드로 조합해 필요한 결과만 돌려주도록 한다. 생성 코드는 실행마다 새 Worker에서만 돌며, Windows에서는 MXC Native PSEC로 격리하고 관문 검증을 통과한 조합에서만 실행한다.

## 현재 상태

- 마감한 change: native-gate(Windows Native 관문), run-code-slice(P0 `run-code`), run-code-fixes(결함 수정과 관문 행 재수집), maint-2026-12(의존성 갱신·재관문 자동화).
- 있는 것: Rust 1.100.1의 4-crate 구성(protocol·sandbox·worker·cli), 순수 IPC v1, rquickjs 기반 Worker JS 런타임과 `tools.call`, Mock Broker 인가, 관문 인정표 행 대조, doctor·conformance.
- 진행 중: M2 첫 번째 change(m2-synthetic-gateway). 별도 Cargo workspace의 stdio MCP Gateway `codemode-gateway.exe`, 고정 합성 MCP 서버, G 모드 탐색 도구, H 모드 Broker 직접 도구. G의 `run_code`는 목록에는 있지만 중계와 재관문을 넣는 두 번째 M2 change 전까지 쓸 수 없다.
- 없는 것: 실제 MCP 서버·Broker 연결, Gateway `run_code` 중계. 지금 실행할 수 있는 도구는 합성 도구(Mock Broker 도구와 M2 첫 change의 합성 서버)뿐이다.
- 관문 인정표 행은 PC마다 git 제외 위치에 있고, 맞는 행이 없으면 실행을 거부한다(fail-closed). 검사와 한계는 각 change의 로컬 증거 기록(git 제외 `artifacts/<id>/verification.md`)을 따른다.

## 방향

목표·비목표·단계·보류 조건·개발 운영은 [product](docs/specs/product.md)가 소유한다. 현재 단계는 합성 MCP Gateway(M2)이며 두 change로 나눠 낸다. 첫 번째는 Gateway와 합성 서버, 두 번째는 `run_code` 중계다.

## 문제 해결

- Claude Code의 G 모드: Claude Code가 Gateway에 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`을 넘기면 Gateway가 시작을 거부한다(그 밖에는 진행하며, `0`일 때만 일치로 보고한다). 설정 `env` 값이 셸 값을 대체하고, 프로젝트 `.claude/settings.local.json` 값은 이 변수에 대해 Gateway에 전달되지 않는다. `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`을 담은 파일로 `--settings <file>`을 주어 세션을 시작한다. 자세한 내용은 [gateway §1](docs/specs/gateway.md#1-execution-modes)을 본다.

## 개발 문서

| 문서 | 역할 |
|---|---|
| [product](docs/specs/product.md) | 목표·비목표·단계·MCP 버전 원칙·보류 조건·가치 측정·개발 운영 |
| [workspace](docs/specs/workspace.md) | Rust 패키지·빌드·Git·Host 지침 연결 |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v1·실행 상태·P0 상한·오류 계약 |
| [native-gate](docs/specs/native-gate.md) | Windows Native 관문: 지원 조건·관문 인정표 행·Host 강등·Worker 격리·남은 위험 |
| [conformance](docs/specs/conformance.md) | Native conformance case·명령(C-nn)·판정·N-08 관측기·회귀 규칙 |
| [run-code](docs/specs/run-code.md) | `run-code` 실행 경로·Worker JS 표면·Mock Broker 인가·Host 중계·고정 fixture 기대·알려진 한계 |
| [gateway](docs/specs/gateway.md) | Gateway·Broker 설계 입력(실행 권한 없음, §10은 M2 첫 change의 구속 계약): 실행 모드 G/H/X·인가·예산·단계별 MCP 기능·관문 N-10–N-12·Host 지원표 |
| [regate](docs/specs/regate.md) | 재관문 절차·`scripts/regate.ps1` 단계·행 초안 규칙·드라이브 변경 시험 |
| [decisions](docs/specs/decisions.md) | 사용자 설계 결정 D-1–D-13 |

현재 change는 요청이나 브랜치가 가리키는 `docs/changes/<id>/` 폴더다. 끝난 change는 `docs/changes/archive/<id>/`로 옮겨 intent·spec·plan만 이력으로 남고, 종료 요약은 Git 이력에 있다.

공통 작업 지침은 [AGENTS.md](AGENTS.md)를 따른다. VM 없이 현재 PC의 검토된 고정 합성 검사부터 시작하며 필수 Native 관문이 미증명이면 후속 단계로 전이하지 않는다. 문서 정리가 제품 코드·실행·OS 변경·실제 MCP·배포·커밋/푸시를 자동 허용하지 않는다.

## 커밋 전 검사

저장소는 공개다. clone마다 한 번 `.git/hooks/pre-commit`을 다음 내용으로 만들어 커밋 전에 개인 정보 검사를 돌린다.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```
