# 설계 결정

현재 유효한 사용자 결정의 요약이다. 계약 본문은 계약 위치의 문서가 소유하며, 아직 증명되지 않은 계약은 그것을 증명할 change spec이 다시 기술한다.

| ID | 결정 | 계약 위치 |
|---|---|---|
| <a id="d-1"></a>D-1 | 2026-12-04, 구분 없이 허용. Host가 관리자(상승) 토큰이라는 사실만으로 거부하지 않는다. 제품은 권한을 요구하거나 올리지 않으며, Ready는 Host 토큰 종류와 무관하게 실행마다 Worker 토큰과 프로세스를 관측해 확정한다. 확인 불가나 불일치는 payload 전 거부다. | [native-gate §3](native-gate.md#3-host-토큰) (이력: [foundation D-1](../changes/local-codemode-foundation/spec.md#d-1)) |
| <a id="d-2"></a>D-2 | 2026-12-04. AppContainer 암묵 읽기를 ACL 조사에 기대지 않는다. 실행마다 모든 문자 드라이브 루트를 PSEC `deniedPaths`로 거부하고, 필요한 경로만 readonly로 다시 연다. | [native-gate §5](native-gate.md#5-native-격리-정책) (이력: [foundation §4](../changes/local-codemode-foundation/spec.md#4-native-격리-정책)) |
| <a id="d-3"></a>D-3 | 2026-12-04. 쓰기 불가를 확인한 고정 이미지 디렉터리와 절대 경로로 Worker를 만들고, Worker가 프레임을 읽기 전에 이미지 로딩 완화를 적용하며 Host가 이를 확인한다. | [native-gate §5](native-gate.md#5-native-격리-정책) (이력: [foundation §4](../changes/local-codemode-foundation/spec.md#4-native-격리-정책)) |
| <a id="d-4"></a>D-4 | 2026-12-04, 조합 관문과 실행 시 대조. 실행마다 관측할 수 없는 성질(PSEC 적용, 파일·네트워크 차단, 핸들과 통신 경로, 서비스 경유 자식 생성, 생성 틈 회수)은 같은 조합으로 관문을 통과한 관문 인정표 행으로만 인정한다. 행의 키에 Host 실행 맥락(관리자 토큰 여부, 상위 Job)은 넣지 않는다(10차). 2026-12-08: 에디션도 키에서 빼고 실측 속성으로 기록한다. | [native-gate §4](native-gate.md#4-기능-인정) (이력: [foundation D-4](../changes/local-codemode-foundation/spec.md#d-4)) |
| <a id="d-5"></a>D-5 | 2026-12-04(15차), 2026-12-05(16차) 해석 확정. 실행 모드는 G 기본(Gateway run_code, Host 내장 Code Mode OFF가 배포 조건)과 H 선택(Broker-direct 도구 개별 노출, Worker 없음, 코드 격리 주장 없음)이다. 한 세션에서 G와 H를 합치지 않고, X는 보류한다. H에서 Host Code Mode가 꺼져 있으면 Broker 인가 도구의 직접 호출은 허용하되 H 측정·주장에서 제외한다. | M2·M3 change spec이 다시 기술 (이력: [foundation D-5](../changes/local-codemode-foundation/spec.md#d-5)) |
| <a id="d-6"></a>D-6 | 2026-12-08. 관리자 권한 없는 동작은 현재 계정의 비상승 세션으로 검증하고 별도 표준 계정 clean 검증은 M5로 옮긴다. 세션 간 실행은 이미 병렬이며, 세션 안 동시 상한(P0 1)을 올리기 전에 conformance 전용 동시 2 프로필로 Worker 간 교차 격리를 실측한다. 에디션은 지원 판정·행 키가 아닌 실측 속성이다. | [native-gate intent §5](../changes/native-gate/intent.md) |
| <a id="d-7"></a>D-7 | 2026-12-09. Windows Native 관문은 MXC Native PSEC가 실제로 강제하는 범위로 판정한다. AppContainer가 닿는 OS 서비스를 거친 네트워크 요청은 LPAC 없는 백엔드(R-05)의 이름 붙은 남은 위험으로 받아들이고, 제한 JS 런타임(FFI·OS 모듈 없음)과 Broker 인가로 보완한다. | [native-gate §8](native-gate.md#8-남은-위험과-철회-항목) (근거: [native-gate intent §5](../changes/native-gate/intent.md)) |
| <a id="d-8"></a>D-8 | 2026-12-09. Worker JS 런타임은 `rquickjs = "=0.15.0"`(기본 feature `std`만, 번들 QuickJS-NG 커밋 `d06a85c`)이다. 모듈 로더·동적 로딩·FFI·OS 모듈 없이 표준 내장과 `tools.call`만 둔다. 버전을 바꾸면 의존성 신뢰 검토와 공개 보안 권고 확인을 다시 한다. | [workspace §2](workspace.md#2-cargo와-패키지-경계) (근거: [run-code §3](run-code.md#3-worker-js-표면rquickjs-기준), [run-code-slice spec §1·§6](../changes/run-code-slice/spec.md)) |

사용자 결정 14차의 M2 설계 입력(One-shot Worker 유지, 요청 간 상태·캐시 없음, R-10 측정 뒤 재검토)은 [foundation plan §10.1](../changes/local-codemode-foundation/plan.md#101-m2-설계-입력사용자-결정-14차)에 있으며 M2 change spec이 다시 기술한다.
