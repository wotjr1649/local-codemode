# local-codemode

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고 제한된 코드로 조합하도록 한다. Windows MXC Native PSEC 보안 관문을 먼저 검증하며 이후 제한 JS·Gateway/Broker·인가·읽기 전용 MCP 순서로 개발한다.

현재 change(native-gate)는 승인된 build 단계이며 B-04(Native 관문 시험)를 진행 중이다. Rust 1.100.1의 4-crate 구성, 순수 IPC v1·정책 검사, Windows Native adapter와 고정 fixture·conformance harness가 있다. Native 실행은 smoke case의 관측 전용 실행뿐이고 N-01–N-09 중 PASS는 없으며, 관문 인정표 행이 없으므로 P0 실행은 거부된다. JS·MCP는 아직 구현하지 않았다. 실제 검사와 한계는 현재 change의 로컬 증거 기록(git 제외 `artifacts/<id>/verification.md`)을 따른다.

## 개발 문서

| 문서 | 역할 |
|---|---|
| [workspace](docs/specs/workspace.md) | Rust 패키지·빌드·Git·Host 지침 연결 |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v1·실행 상태·P0 상한·오류 계약 |
| [native-gate](docs/specs/native-gate.md) | Windows Native 관문: 지원 조건·관문 인정표 행·Host 강등·Worker 격리·남은 위험 |
| [run-code](docs/specs/run-code.md) | `run-code` 실행 경로·Worker JS 표면·Mock Broker 인가·Host 중계 |
| [decisions](docs/specs/decisions.md) | 사용자 설계 결정 D-1–D-8 |

진행 중인 change의 ID와 intent·spec·plan 경로는 devflow `change-check <stage>`가 알려 준다. 끝난 change는 `docs/changes/<id>/`에 intent·spec·plan만 이력으로 남고, 종료 요약은 Git 이력에 있다.

공통 작업 지침은 [AGENTS.md](AGENTS.md)를 따른다. VM 없이 현재 PC의 검토된 고정 합성 검사부터 시작하며 필수 Native 관문이 미증명이면 후속 단계로 전이하지 않는다. 문서 정리가 제품 코드·실행·OS 변경·실제 MCP·배포·커밋/푸시를 자동 허용하지 않는다.
