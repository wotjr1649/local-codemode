# local-codemode

Rust로 개발하는 로컬 Code Mode Gateway다. Claude Code와 Codex에서 기존 MCP 도구를 탐색하고 제한된 코드로 조합하도록 한다. Windows MXC Native PSEC 보안 관문을 먼저 검증하며 이후 제한 JS·Gateway/Broker·인가·읽기 전용 MCP 순서로 개발한다.

현재는 Rust 1.100.0의 4-crate 부트스트랩만 구현됐다. 형식·Worker 의존 경계·cargo check를 통과했으며 CLI와 Worker는 실행을 거부한다. IPC·Native 격리·JS·MCP는 아직 구현하지 않았다. 실제 검사와 한계는 [현재 상태](docs/changes/local-codemode-foundation/status.md)를 따른다.

## 개발 문서

| 문서 | 역할 |
|---|---|
| [intent](docs/changes/local-codemode-foundation/intent.md) | 최종 목표·요구사항·범위 |
| [spec](docs/changes/local-codemode-foundation/spec.md) | 구조·보안·IPC·인가·예산·시험 계약 |
| [plan](docs/changes/local-codemode-foundation/plan.md) | 작업 순서·파일·명령·선행/종료 조건 |
| [status](docs/changes/local-codemode-foundation/status.md) | 현재 완료·허용 범위·실제 검증·미완료·다음 작업 |
| [workspace](docs/specs/local-codemode/workspace.md) | Rust 패키지·빌드·Git·Host 지침 연결 |

공통 작업 지침은 [AGENTS.md](AGENTS.md)를 따른다. VM 없이 현재 PC의 검토된 고정 합성 검사부터 시작하며 필수 Native 관문이 미증명이면 후속 단계로 전이하지 않는다. 문서 정리가 제품 코드·실행·OS 변경·실제 MCP·배포·커밋/푸시를 자동 허용하지 않는다.
