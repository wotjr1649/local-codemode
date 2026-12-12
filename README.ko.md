# local-codemode

[English](README.md) | [한국어](README.ko.md)

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고, 모델이 쓴 제한된 JS 코드로 조합해 필요한 결과만 돌려주도록 한다. 생성 코드는 실행마다 새 Worker에서만 돌며, Windows에서는 MXC Native PSEC로 격리하고 관문 검증을 통과한 조합에서만 실행한다.

## 현재 상태

- 마감한 change: native-gate(Windows Native 관문), run-code-slice(P0 `run-code`), run-code-fixes(결함 수정과 관문 행 재수집), maint-2026-12(의존성 갱신·재관문 자동화), m2-synthetic-gateway(M2 첫 change: 별도 Cargo workspace의 stdio MCP Gateway `codemode-gateway.exe`, 고정 합성 MCP 서버, G 모드 탐색 도구, H 모드 Broker 직접 도구), m2-run-code(M2 두 번째 change: G 모드의 `run_code`는 검토된 고정 fixture만 `codemode.exe relay`를 거쳐 관문 검증된 새 Worker에서 실행하고, Worker는 Gateway의 Broker 판정을 거쳐 허용된 합성 도구에만 닿는다. 내부 IPC 버전 2, 코드 안 탐색(`tools.search`, `tools.describe`), `get_tool_definition` 결과의 TS 선언, 명시적 콘텐츠 블록(`tools.result`)).
- 있는 것: Rust 1.100.1의 4-crate 코어(protocol·sandbox·worker·cli), rquickjs 기반 Worker JS 런타임, `codemode run-code`용 Mock Broker 인가, 관문 인정표 행 대조, doctor·conformance, Gateway workspace.
- 없는 것: 실제 MCP 서버·인증·실제 Broker 연결. 지금 실행할 수 있는 도구는 합성 도구(Mock Broker 도구와 합성 서버의 도구)뿐이다.
- 관문 인정표 행은 PC마다 git 제외 위치에 있고, 맞는 행이 없으면 실행을 거부한다(fail-closed). 검사와 한계는 각 change의 로컬 증거 기록(git 제외 `artifacts/<id>/verification.md`)을 따른다.

## `run_code`가 실행하는 것

- 검토된 고정 fixture만: 코어가 받은 코드의 SHA-256을 컴파일된 목록(`g-echo`, `g-blocks`, `g-deny`, `g-errors`, `g-discover`, `g-slow`, `throw`)과 대조하고, 그 밖의 텍스트는 Worker가 생기기 전에 `InvalidRequest`로 거부한다. 일반 코드 실행기가 아니며, 범위를 넓히려면 소유자 결정과 재관문이 필요하다.
- 이 PC와 현재 이미지에 맞는 관문 행이 없으면 목록에 있는 fixture도 `Probed` 단계에서 `MissingCapability`로 거부되고 Worker는 만들어지지 않는다.
- 실행 하나가 Gateway의 활성 슬롯 하나를 최대 약 26초(준비·실행·회수·점검) 차지한다. 그동안 Host의 다른 도구 호출은 대기열에서 기다리고, 5초 안에 시작하지 못하면 `Busy`를 받는다.
- 토큰·왕복·지연 이득은 주장하지 않는다. 고정 fixture만 돌리므로 모델이 쓴 코드에 대해서는 아무것도 측정하지 않는다.

## 실행 잠금과 소유자 복구

중계 코어는 Worker 생성을 시도하기 전에 `.local/runs/cleanup-uncertain.relay-<RUN_ID>`에 실행 잠금을 기록한다. 잠금을 쓴 코어만 정리 결과가 `verified`이거나 Sandbox가 백엔드를 호출하지 않았음을 입증한 경우에 잠금을 자동으로 지울 수 있다. Host 종료, 코어 중단, 삭제 실패로 Worker가 시작되지 않아도 잠금이 남을 수 있다. 잠금이 남아 있는 동안 해당 루트의 `run_code`와 `codemode run-code` 요청은 `CleanupFailed`로 거부된다. 남은 잠금은 소유자만 복구할 수 있다.

1. 이 루트에서 Gateway를 사용하는 Host 세션을 종료한다. 해당 루트에서 `codemode` 명령을 새로 실행하지 않는다. 루트에서 `tether --list .`를 실행하고 프로세스 목록도 살펴 이 루트의 `codemode` 및 `codemode-gateway` 프로세스가 남아 있는지 확인한다.
2. `codemode doctor --json`을 실행한다. 소유 프로세스가 실행 중이면 `live`, 조회에 성공해 종료를 확인했으면 `ended`, 그 밖의 경우에는 `unproven`으로 표시된다. 실행 ID가 정확히 32자리 소문자 16진수가 아니면 항상 `unproven`이다. 이 명령은 잠금을 지우지 않는다.
3. `residue-snapshot.ps1`로 관측하고, 실행 전 마지막 스냅숏이 있으면 그것과 비교한다. 읽기 실패는 깨끗함이 아니라 미증명으로 본다.
4. 2단계가 `ended`이고 3단계에 잔여물이 없을 때만, 확인한 그 `cleanup-uncertain.relay-<RUN_ID>` 파일 하나만 지운다. `live`·`unproven`·식별되지 않은 잠금은 그대로 둔다. 경과 시간, 실패한 요청, Worker가 없다는 사실은 삭제 근거가 아니다. 다른 `cleanup-uncertain*` 잠금은 각자의 규칙을 따른다.

자세한 내용은 [gateway §11.10](docs/specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock)과 [native-gate §9](docs/specs/native-gate.md#9-implementation-and-preservation)를 본다.

## 방향

목표·비목표·단계·보류 조건·개발 운영은 [product](docs/specs/product.md)가 소유한다. 현재 단계는 합성 MCP Gateway(M2)이며 두 change로 나눠 낸다. 첫 번째(마감)는 Gateway와 합성 서버, 두 번째(마감)는 `run_code` 중계다.

## 문제 해결

- Claude Code의 G 모드: Claude Code가 Gateway에 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`을 넘기면 Gateway가 시작을 거부한다(그 밖에는 진행하며, `0`일 때만 일치로 보고한다). 설정 `env` 값이 셸 값을 대체하고, 프로젝트 `.claude/settings.local.json` 값은 이 변수에 대해 Gateway에 전달되지 않는다. `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`을 담은 파일로 `--settings <file>`을 주어 세션을 시작한다. 자세한 내용은 [gateway §1](docs/specs/gateway.md#1-execution-modes)을 본다.

## 개발 문서

| 문서 | 역할 |
|---|---|
| [product](docs/specs/product.md) | 목표·비목표·단계·MCP 버전 원칙·보류 조건·가치 측정·개발 운영 |
| [workspace](docs/specs/workspace.md) | Rust 패키지·빌드·Git·Host 지침 연결 |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v2·실행 상태·P0 상한·오류 계약 |
| [native-gate](docs/specs/native-gate.md) | Windows Native 관문: 지원 조건·관문 인정표 행·Host 강등·Worker 격리·남은 위험 |
| [conformance](docs/specs/conformance.md) | Native conformance case·명령(C-nn)·판정·N-08 관측기·회귀 규칙 |
| [run-code](docs/specs/run-code.md) | `run-code`·`relay` 실행 경로·Worker JS 표면·Mock Broker 인가·Host 중계·고정 fixture와 중계 fixture 기대·알려진 한계 |
| [gateway](docs/specs/gateway.md) | Gateway·Broker 설계 입력(실행 권한 없음, §10과 §11은 두 M2 change의 구속 계약이며 §11은 `run_code` 중계): 실행 모드 G/H/X·인가·예산·단계별 MCP 기능·관문 N-10–N-12·Host 지원표 |
| [regate](docs/specs/regate.md) | 재관문 절차·`scripts/regate.ps1` 단계·행 초안 규칙·드라이브 변경 시험 |
| [decisions](docs/specs/decisions.md) | 사용자 설계 결정 D-1–D-14 |

현재 change는 요청이나 브랜치가 가리키는 `docs/changes/<id>/` 폴더다. 끝난 change는 `docs/changes/archive/<id>/`로 옮겨 intent·spec·plan만 이력으로 남고, 종료 요약은 Git 이력에 있다.

공통 작업 지침은 [AGENTS.md](AGENTS.md)를 따른다. VM 없이 현재 PC의 검토된 고정 합성 검사부터 시작하며 필수 Native 관문이 미증명이면 후속 단계로 전이하지 않는다. 문서 정리가 제품 코드·실행·OS 변경·실제 MCP·배포·커밋/푸시를 자동 허용하지 않는다.

## 커밋 전 검사

저장소는 공개다. clone마다 한 번 `.git/hooks/pre-commit`을 다음 내용으로 만들어 커밋 전에 개인 정보 검사를 돌린다.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```
