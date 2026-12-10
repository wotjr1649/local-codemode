# 제품 방향

- 이 문서는 local-codemode의 목표, 비목표, 개발 단계, MCP 버전 원칙, 보류 항목과 해제 조건, 가치 측정, 개발 운영, 요구 ID 색인(§8)을 소유한다. 2026-12-10 소유자 결정([decisions](decisions.md) D-9–D-12)으로 정했다. 기술 계약 본문은 각 계약 문서가 소유하며, 아직 구현하지 않은 계약은 해당 단계의 change spec이 다시 기술한다.

## 1. 목표

Claude Code와 Codex에서 같은 읽기 전용 MCP 자료를 가져와 필요한 결과와 출처만 돌려주고, 직접 호출(O)·Host 앱(Claude Code·Codex) 내장 Code Mode(Native)·Gateway `run_code`(G)·Broker 직접(H)을 품질·비용·지연으로 비교할 수 있는 상태를 만든다. 이 과정에서 다음 성질을 유지한다.

- 생성 코드는 실행마다 새 Worker에서만 돈다. Windows에서는 MXC Native PSEC로 격리하고 관문 인정표 행과 대조한다([native-gate](native-gate.md)).
- 모든 Broker 경로를 인가한다. 주석·프로젝트 내용·도구 출력은 권한을 주거나 넓히지 않는다.

## 2. 비목표

지금 만들지 않는다. 다시 열려면 소유자 결정이 필요하고, §5에 있는 항목은 그 해제 조건도 충족해야 한다.

- 실행 상태의 영속 저장과 재개(journal, Replay)
- Windows 밖 OS, 두 번째 JS 엔진
- Worker 재사용, 요청 간 캐시, Promise 병렬 호출
- 제품이 Host 앱 설정을 바꾸는 일(설정 안내만 한다)
- 원격·HTTP Gateway와 세션 결속(Gateway는 stdio다)
- MCP 전체 적합성 주장(지원하는 부분집합의 계약 시험만 한다)
- 웹 관리 화면과 상주 서비스
- 변경(쓰기) 도구와 범용 롤백
- 자동 설치·다운로드, WSL·Docker·VM 필수 의존
- JIT·FFI·동적 플러그인
- Worker 안의 Broker(Worker에 서버 연결·토큰·자격 증명을 두는 일)
- 퍼징(생성 입력 대량 실행): 먼저 AGENTS.md 개정이 필요하며 별도 change로 한다

## 3. 단계

1. 문서: 이 방향과 운영 규칙을 계약으로 둔다.
2. 정비: 의존성 갱신(§7), 재관문 자동화, subst 드라이브 변경 Native 시험, n08 관측 예열.
3. M2 합성 Gateway: 고정 합성 MCP 서버, stdio Gateway의 `search_tools`·`get_tool_definition`·`run_code`, H Broker 직접(mock), 두 세대 계약 시험, 합성 도구만 쓰는 Host 앱 smoke. 실제 서버·인증은 없다. 합성 서버도 고정 로컬 등록과 허용 목록 인가를 거친다.
4. M3: 서버 등록·인가.
5. M4: 실제 읽기 전용 MCP 서버 하나를 연결하고 §6의 비교를 한다.

각 단계는 자기 change의 승인으로만 진행하고, 순서는 소유자 결정으로만 바뀐다. Gateway·Broker 단계(M2–M5)의 설계 입력은 [gateway](gateway.md)이며 각 change spec이 다시 기술한다.

- **M0 Native 관문:** 고정 자체 Worker로 IPC·정책·예산·종료를 검증한다. JS·MCP 실행은 없다. N-01–N-09가 모두 PASS여야 M1로 전이한다([native-gate §8](native-gate.md#8-수용-시험과-남은-위험)).
- **M1 제한 JS:** [D-8](decisions.md#d-8) 엔진의 순수 연산·입출력과 mock `tools.call`이다. JIT·FFI·동적 모듈/파일/네트워크/Shell/플러그인은 없다([run-code](run-code.md)).
- **M5 Windows 검증판:** M4와 배포·지원표·무설치·무전송 관문을 모두 통과한 뒤 준비한다. 두 Host의 실제 경로(G/H 모드별), 같은 배포 후보의 깨끗한 표준 사용자 환경 검증([D-6](decisions.md#d-6))과 최소·지원 조합 증거, 배포물·지원표·무전송·회귀, 검증판 관문 N-11·N-12([gateway §8](gateway.md#8-인가검증판-관문과-host-지원표)), 서명된 관문 인정표([native-gate §4](native-gate.md#4-기능-인정))를 다룬다. 미검증 OS/CPU/Host 조합은 지원으로 선언하지 않는다. 10,000회 반복과 4/8/16 동시 부하는 별도 유한 부하 프로필과 안전 상한을 승인한 뒤에만 한다(§5). 실제 공개·업로드는 별도 승인이다.

## 4. MCP 버전 원칙

- Gateway(서버)와 Broker(클라이언트)는 검증된 최신 개정(현재 2026-07-28)을 우선하고, 이전 세대(2025-11-25 이하)의 승인된 부분집합을 명시적으로 지원한다. Host 앱↔Gateway와 Broker↔upstream의 버전 선택은 서로 독립이다.
- 이전 세대로 표현할 수 없는 최신 기능은 dispatch 전에 판별할 수 있으면 거부하고, dispatch 뒤에 발견하면 효과 상태를 보존해 돌려준다. 성공 텍스트로 평탄화하지 않는다.
- 캐시 힌트는 보수적으로 둔다(목록 TTL 0, private). SDK의 암묵 캐시는 끈다.
- Host 앱이 접속한 세대는 실제 관측으로만 판정해 doctor가 보고한다. 이전 세대가 관측되면 Host 앱 문서 기준의 수동 설정 안내만 보여 주고, 개발 중 기능이면 그렇게 표시한다. 제품은 Host 앱 설정을 바꾸지 않는다.
- 이전 세대 지원의 제거는 별도 결정이다.

## 5. 보류 항목과 해제 조건

| 항목 | 지금 지킬 경계 | 해제 조건 |
|---|---|---|
| 실행 기록 DB | run·call ID, 사건 순서, 종료 상태, dispatch와 효과의 구분을 의미로만 정한다. 인자·결과 원문·자격 증명은 사건에 넣지 않는다. | 재시작 뒤 조회·재개가 필수 요구가 되고, 영속·보존·삭제·민감 정보 정책을 소유자가 승인할 때 |
| Replay | 재실행·기록 조회·중단 재개를 다른 기능으로 정의하고, 비멱등 호출과 결과 불명 호출의 자동 재호출을 금지한다. | 복구할 업무·재현 범위·외부 멱등성 전략이 정해지고 영속 기록의 crash 시험을 설계할 때 |
| 두 번째 엔진(V8 등) | 엔진은 Worker 안에 두고 core·protocol에 엔진 타입을 드러내지 않는다. | 대표 작업에서 호환성·성능 문제가 측정되고, 신뢰 검토·메모리 한도·관문 재증명 비용을 넣어도 이득일 때 |
| Windows 밖 OS | MCP·Gateway 계층이 플랫폼 격리 core에 의존하는 방향을 지키고, capability 부족은 명시적으로 거부한다. | 실제 수요와 OS별 보장·배포·시험 환경, 소유자 승인이 있을 때(OS마다 검증된 core를 둔다) |
| Worker 재사용 | 요청 상태가 Worker 밖으로 새지 않게 하고 pool API를 만들지 않는다. | 먼저 "실행마다 새 Worker" 규칙의 변경 결정이 필요하다. 그 뒤 상태·권한 잔류·누적 한도·종료 보장을 다시 증명할 수 있을 때 |
| 요청 간 캐시 | 도구 메타데이터와 실행 결과를 구분하고, 인가 주체·개정·정책 변경에 따른 무효화 경계를 문서화한다. | 승인된 실제 읽기 호출에서 비용이 반복 측정되고 TTL·총량·무효화·분리 정책을 합의할 때 |
| Promise 병렬 호출 | call ID·호출 예산·취소 뒤 늦은 응답의 귀속을 보존하고, 순차 API 뒤에 숨은 동시 실행을 넣지 않는다. | 독립 I/O의 순차 대기가 실측 병목이고 동시성 상한·총 기한·upstream 한도를 함께 검증할 승인된 단계가 있을 때 |
| 세션 안 동시 Worker | P0는 Worker 1개다([ipc-protocol §3](ipc-protocol.md#3-p0-상한), [run-code](run-code.md)). conformance 전용 동시 2 프로필(`concurrent-isolation`)은 그 시험 안에 격리하며 제품 프로필을 넓히지 않는다([D-6](decisions.md#d-6)). | 세션당 동시 4 프로필이나 4/8/16 부하 측정은 보류 입력이며 그 자체의 승인된 change가 있어야 한다. 동시 2 시험을 통과해도 자동으로 진행하지 않는다. Promise 병렬 호출의 해제 조건은 위 행 그대로다 |

- **Windows 밖 OS 후보:** Linux는 seccomp+Landlock+no_new_privs, macOS는 Seatbelt+감독이 후보다. 커널 ABI·배포판·macOS 버전·CPU 하한은 미확정이다. 각 OS는 Windows 이후 native backend·고정 Worker부터 별도 환경 범위와 change 승인을 받아 같은 N 관문(자원·부모 사망·서비스 우회·회수·배포)을 통과해야 지원되며, Windows 결과나 Windows SDK·Job의 의미를 이식 증거로 쓰지 않는다. 지원하지 못하는 환경은 실행을 거부하고 지원 목록에 넣지 않는다([R-03](#r-03)). 외부 bwrap·VM 설치를 제품 실행 조건으로 넣지 않고 VM을 쓰지 않는다. 다른 OS의 관문 통과는 Windows 검증판 완료와 별개다.
- **두 번째 엔진:** 엔진 선정 기준(하나라도 미달이면 채택하지 않음)은 [workspace §2](workspace.md#2-cargo와-패키지-경계)다.

## 6. 가치 측정

- M4에서 O/Native/G/H를 작은 과제로 비교한다. 비열등 여유와 반복 횟수는 실험 전에 소유자 UI로 정하고, 측정값은 git 제외 기록에만 둔다.
- 합성 단계까지 P0 한도([ipc-protocol §3](ipc-protocol.md#3-p0-상한))와 동기 `tools.call`을 유지한다. 실측이 병목을 보이면 계약과 증거로 개정한다.

## 7. 개발 운영

- 관문 행 키는 완화하지 않는다(부분 해시·UBR 제외 없음, [native-gate §4](native-gate.md#4-기능-인정)).
- CLI·Worker 이미지 해시를 바꾸는 변경은 어느 crate가 원인이든 행을 무효로 만든다. 공유 lockfile의 의존성 해석과 protocol·중계 계약 개정은 core·Worker를 바꾼다. Gateway를 별도 실행 파일로 내는 목적은 Gateway만 바뀌는 릴리스에서 재관문을 없애는 것이며, M2는 Gateway 의존성 갱신이 core·Worker 이미지를 바꾸지 않게 하는 방법(예: 의존성 해석 분리, workspace 개정)을 보이거나 바뀌는 경우 재관문한다.
- 재관문 비용은 다음으로 줄인다.
  - 재관문 자동화([regate](regate.md)). 상승 실행과 행 승인은 소유자 몫이다.
  - 일상 개발은 Debug와 fake Backend로 하고, Release·재관문은 안정된 최종 후보에만 한다.
  - Windows 누적 업데이트 뒤 월간 정비 창에서 일반 의존성 갱신을 묶는다.
- 주기 밖 재관문은 보안 권고, 키를 바꾸는 긴급 OS 업데이트, 중요한 core 결함 수정, 관문 증거 오류일 때만 한다.
- 의존성 갱신은 신뢰 검토(공개 권고·소스·build script·proc macro·native 라이브러리) 뒤에만 한다. windows-sys(FFI), mxc-sdk(PSEC SDK, 검토한 릴리스 커밋으로 고정, main의 미릴리스 커밋은 쓰지 않음), rquickjs(엔진), rmcp(MCP SDK)는 따로 검토한다.
- Dependabot([.github/dependabot.yml](../../.github/dependabot.yml), 설정은 그 파일이 소유)은 주간 후보 발견이다. 묶음 PR을 포함해 그 PR은 신뢰 승인이 아니며 자동 merge를 두지 않는다. Dependabot alerts와 security updates를 켜 둔다.
  - lock에만 있는 간접 의존성도 후보로 본다. 묶음에서 뺀 의존성(위의 따로 검토하는 핵심 의존성)은 갱신에서 빠지는 것이 아니라 개별 PR이 된다.
  - 0.x의 minor 묶음은 Cargo 호환 보증이 아니므로 검토한다.
  - git 고정 의존성(mxc-sdk)은 PR이 생기지 않을 수 있으므로 월간 정비 창에서 수동으로 본다.
  - rust-toolchain PR은 `rust-toolchain.toml`만 바꾸므로 `Cargo.toml`의 `rust-version`과 검사 명령은 사람이 맞춘다.
  - merge가 CLI·Worker 이미지를 바꾸면 관문 행이 무효가 되므로(위), Dependabot PR은 신뢰 검토와 재관문 절차([regate](regate.md)) 밖에서 merge하지 않는다.

## 8. 요구 ID

foundation 요구 R-01–R-16의 현재 형태와 소유 문서다. 본문은 소유 문서가 정하며, 이 색인과 다르면 소유 문서가 앞선다.

| ID | 현재 요구 | 소유 |
|---|---|---|
| <a id="r-01"></a>R-01 | 독립 Rust 로컬 Gateway로 여러 프로젝트와 MCP 서버에서 재사용하고, 개별 MCP 서버에 Code Mode 구현을 요구하지 않는다 | §1, [gateway §1](gateway.md#1-실행-모드) |
| <a id="r-02"></a>R-02 | 별도 Sandbox·VM·상주 서비스·관리자 권한 없이 동작하고 기존 Host 보안 설정을 바꾸지 않는다 | [native-gate R-02](native-gate.md#r-02) |
| <a id="r-03"></a>R-03 | 지원 OS는 같은 필수 기능·결과·보안·오류·거부·종료 계약을 만족해야 하고, 지원하지 못하는 환경은 실행을 거부하며 지원 목록에 넣지 않는다. Windows 밖 OS는 보류다 | §2, §5 |
| <a id="r-04"></a>R-04 | Windows 지원 하한과 릴리스·빌드 판정, 한 PC 성공을 다른 조합으로 넓히지 않음 | [native-gate R-04](native-gate.md#r-04) |
| <a id="r-05"></a>R-05 | MXC Native PSEC 단독, fallback 없음, 적용·확인할 수 없으면 payload 전 거부 | [native-gate R-05](native-gate.md#r-05) |
| <a id="r-06"></a>R-06 | 단계 순서는 §3이며 각 단계는 자기 change 승인으로만 진행하고 순서는 소유자 결정으로만 바뀐다 | §3 |
| <a id="r-07"></a>R-07 | 실행마다 새 Worker(One-shot)와 Native 차단 범위. 생성 코드가 볼 수 있는 요청 간 상태·검색·정의 캐시와 Worker 재사용은 두지 않는다 | [native-gate R-07](native-gate.md#r-07), §2, §5 |
| <a id="r-08"></a>R-08 | 서버 등록·시작·인증부터 모든 도구 호출까지 신뢰 설정과 권한 교집합으로 인가하고, 저장소·Worker·MCP 응답·annotations는 권한을 주지 않는다 | [gateway §2](gateway.md#2-서버-등록인가), M2 전 Mock은 [run-code §4](run-code.md#4-mock-broker-등록인가) |
| <a id="r-09"></a>R-09 | 첫 실제 MCP는 명시적으로 허용한 읽기 전용 서버·계정·대상·도구·인자만 쓰고 변경·Shell·권한 확장 호출을 차단한다 | [gateway §2](gateway.md#2-서버-등록인가), §3 M4 |
| <a id="r-10"></a>R-10 | 점진적 정의 노출과 코드 안 중간 처리를 제공하고 O/Native/G/H를 측정한다. 절감률을 미리 약속하지 않고 G 우위는 주장 규칙 안에서만 쓴다 | §6, [gateway §6](gateway.md#6-주장-규칙과-측정) |
| <a id="r-11"></a>R-11 | MCP transport·협상·결과 보존과 Resources/Prompts의 인가 라우팅 또는 명시적 미지원, 모든 경로에 같은 인가·예산, 결과를 조용히 버리지 않음 | §4, [gateway §5](gateway.md#5-mcpjs-단계별-기능과-보존) |
| <a id="r-12"></a>R-12 | 입력·출력·시간·메모리·도구/브리지 호출·큐·동시 실행 예산의 실제 강제와 회수, 외부 MCP 취소·결과 불명을 Worker 종료와 구분하고 자동 재실행하지 않음 | [native-gate R-12](native-gate.md#r-12), [ipc-protocol §3](ipc-protocol.md#3-p0-상한), [gateway §3](gateway.md#3-예산)·[§4](gateway.md#4-외부-호출-의미) |
| <a id="r-13"></a>R-13 | 진단 데이터 무전송, 승인 MCP 통신에 제품 진단을 섞지 않음 | [native-gate R-13](native-gate.md#r-13), [gateway §2](gateway.md#2-서버-등록인가) |
| <a id="r-14"></a>R-14 | SDK·JSON 계약·커밋·feature·빌드 환경·toolchain·의존성·배포물 해시 고정, 같은 산출물로 검증 | [native-gate R-14](native-gate.md#r-14) |
| <a id="r-15"></a>R-15 | 현재 PC의 검토된 고정 합성 검사, VM 없음, 미충족 필수 관문은 BLOCKED | [native-gate R-15](native-gate.md#r-15) |
| <a id="r-16"></a>R-16 | 세션마다 코드 실행 소유자는 하나다: 기본 G, 선택 H, X 보류, 모드는 신뢰된 사용자 설정으로만 정한다 | [D-5](decisions.md#d-5), [gateway §1](gateway.md#1-실행-모드) |
