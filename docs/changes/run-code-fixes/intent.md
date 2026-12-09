# run-code-fixes 요구사항과 범위

상태: 초안(소유자 승인 전). 기술 계약은 [spec](spec.md), 파일·명령·순서는 [plan](plan.md), 진행 상태는 git 제외 `.work/devflow/run-code-fixes.md`가 소유한다.

## 문제

[run-code-slice](../run-code-slice/intent.md) 마감 리뷰(2026-12-10)에서 실제 MCP 연결 전에 고쳐야 할 결함 둘이 나왔다([run-code §알려진 결함](../../specs/run-code.md#알려진-결함)).

1. `run-code`는 회수 보고의 드라이브 변경 위반(`CleanupReport.violation`)을 버려, 실행 중 문자 드라이브가 붙거나 빠져도 `completed`·exit 0일 수 있다. 붙은 드라이브는 deny 목록에 없으므로 격리 보장이 깨진 실행을 성공으로 보고한다.
2. 중계 중 stdout이 출력 예산을 넘으면 읽기 스레드가 송신 쪽을 닫아 Host가 EOF로 읽는다. 실행은 실패로 닫히지만 계약의 `ResourceLimitExceeded`가 아니다.

또 간헐 현상 하나는 원인을 정할 증거가 없다. n08 210518 회차에서 launcher는 생겼지만 Worker가 `prepare` 기한 10초 안에 외부 Job에 나타나지 않아 Bootstrapping `IsolationSetupFailed`로 끝났다. launcher는 실패하지 않고 멈췄으므로 진단 파일이 없고, Host는 launcher stderr를 양만 센다. 다시 나오면 멈춘 곳을 가릴 수 없다. 리뷰는 시험 공백도 짚었다(결함을 지워도 통과하는 시험).

## 원하는 결과

출시 결과는 하나다. 위 두 결함이 계약대로 동작하고, launcher 뒤 Worker 미식별 실패가 멈춘 구간을 가린 한 줄로 남기며, 짚은 시험 공백이 결함을 잡는 시험으로 채워진 Release가 새 관문 행으로 P0 Ready를 다시 얻는다.

## 영향받는 사용자·시스템

- 소유자: CLI 사용자, 상승 세션·host-nested 실행과 관문 행 승인 주체.
- crates: cli(`run_code.rs` 위반 반영), sandbox(`windows/mod.rs` 중계 읽기·Worker 미식별 진단, 시험), worker(`js.rs` 시험만). protocol은 바꾸지 않는다.
- Worker·CLI 이미지 해시가 바뀌므로 지금 행(cli `db3dd9da…`, worker `1175884a…`)은 새 Release와 맞지 않는다. 새 키로 행을 다시 써야 P0 Ready가 가능하다.

## 제약

- [AGENTS.md](../../../AGENTS.md)와 [run-code-slice intent](../run-code-slice/intent.md)의 제약을 그대로 따른다: 생성 코드는 새 Worker에서만, MXC Native PSEC만, fallback·상승 없음, Broker 인가 경계 유지, 외부 진단 전송 없음, 실행 JS는 고정 fixture 6개뿐, conformance harness 동결(새 case 없음).
- 진단은 닫힌 형식이며 경로·계정·SID·SDK 상세를 싣지 않는다. 기존 오류 코드·잠금 규칙·`STAGES` 목록·P0 상한은 바꾸지 않는다.
- Release는 `/Brepro` 설정으로 두 번 빌드해 해시가 같아야 행을 쓴다.
- 과설계 금지: 문서마다 약 5000 tokens 이하, 추측성 옵션 없음.

## 결정

- 2026-12-10 소유자(UI): run-code-slice 결함 1·2는 다음 change에서 고친다. 이 change의 ID와 브랜치는 `run-code-fixes`(BASE `c718eda`)다. 범위는 결함 1·2, launcher 진단, 시험 공백 네 가지를 한 번의 재수집으로 묶는다.
- 2026-12-10 소유자(UI): 드라이브 변경 위반(목록을 다시 읽지 못한 경우 포함)은 그 실행만 `failed`·`VerificationFailed`(stage `Reaped`)로 끝내고 잠금은 쓰지 않는다([spec §1](spec.md#1-드라이브-변경-위반)).
- 제안: Worker 미식별 진단은 Host stderr의 닫힌 형식 한 줄이다. 근거는 [spec §3](spec.md#3-worker-미식별-진단)이다.

## 열린 질문

없음(진단 형식 제안은 문서 승인으로 정한다).

## 수용 기준

- [ ] AC-1 앞선 원인이나 취소가 없을 때 회수 보고가 드라이브 변경 위반이면 `run-code` 결과는 `failed`·`VerificationFailed`·stage `Reaped`이고 output이 없으며 exit 1이다. 앞선 원인·취소가 있으면 그것이 유지된다. cleanup 판정과 잠금 기록은 위반이 없을 때와 같다.
- [ ] AC-2 중계 중 stdout 출력 예산 초과는 `failed`·`ResourceLimitExceeded`로 끝난다. 중계가 아닌 읽기(fixture·conformance)는 지금처럼 EOF를 그대로 돌려준다.
- [ ] AC-3 launcher 생성 뒤 Worker를 식별하지 못한 `SetupFailed` 실패는 Host stderr에 spec §3 형식의 한 줄을 남기고, 오류 코드·stage·잠금은 지금과 같다. 형식·쓰기는 단위 시험으로, 실패 갈래 연결은 코드 검토로 보이며 Native 방출은 미증명으로 기록한다.
- [ ] AC-4 spec §4의 시험이 각각 보호하는 검사를 지운 고장 변형에서 실패하고 원래 코드에서 통과한다.
- [ ] AC-5 run-code-slice의 T-6 정적 검사, 동결 회귀 case, C-17 6개, 비상승·상승 `smoke`, host-nested 2종이 새 키에서 회귀하지 않고, 새 키 행은 기존 절차로만 쓴다.
- [ ] AC-6 [run-code](../../specs/run-code.md)의 "알려진 결함" 절이 없어지고 해당 동작이 계약 본문에 있다.

## 범위 / 제외 / 의존·권한

- 범위: 위 수용 기준의 코드·시험·계약 갱신, Release 재빌드, T-6/T-7 재수집, 새 키 행.
- 제외: `--code` 장치·pipe 경로 차단, 관측기(n08-observe) 예열 수정, Hello 실패 뒤 `rejected` 표기, `Backend::write`의 송신 스레드 사망 감지, 새 conformance case, 실제 MCP·생성 JS, 간헐 현상 자체의 해소(이 change는 다시 나올 때 볼 증거만 만든다).
- 의존: run-code-slice 마감 상태(`c718eda`), operator assignment와 `change-check`.
- 소유자 권한이 필요한 효과: 문서 승인, 상승 세션 실행과 host-nested, 관문 행 승인(지금 행 교체), 커밋. push·merge는 하지 않는다.
