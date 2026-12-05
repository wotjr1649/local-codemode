# native-gate 현재 상태

초안: 독립 감사와 사용자 승인 전. 승인 전에는 구현·실행 범위가 아니다.

기준일 2026-12-05. 계약은 [intent](intent.md), [spec](spec.md), [plan](plan.md)이다. 이 ID가 진행 중인 동안 미확인 목록은 길어질 수 있다(소유자 결정).

## 현재 범위

- 단계: intent·spec·plan 초안. 구현·Native 실행·OS 변경은 승인 전 범위 밖이다.
- 출처: 2026-12-05 사용자 결정으로 [foundation](../local-codemode-foundation/status.md)에서 B-04–B-06을 넘겨받았다. B-03b까지의 sandbox·worker·cli 코드가 부분 구현이다.
- 미정: 브랜치와 BASE, 로컬 assignment 등록(운영자).
- 다음 행동: 사용자가 Windows Update(`26200.9278` 이상)를 설치하고 표준 사용자 토큰 조건을 확인한다. 그다음 B-04 준비(plan §4).

## 미확인 항목

foundation B-03·B-03b에서 넘겨받은 B-04 실측 항목이다. 모두 UNKNOWN이며 확인 전에는 관련 관문을 PASS로 두지 않는다.

- 외부 Job·프로세스
  - PSEC Worker가 launcher의 외부 Job을 상속하는가.
  - conhost나 PSEC helper가 활성 2에 들어가는가.
  - launcher와 mxc-sdk가 128 MiB commit 안에서 동작하는가.
  - Worker가 launcher의 직접 자식인가(SDK의 중간 프로세스·부모 지정 속성 여부).
  - 활성 한도로 거부된 자식이 `TotalProcesses`를 올리는가(`TotalTerminatedProcesses`도 기록). 올리면 child-deny가 거짓 mismatched가 된다.
  - 같은 tick 종료 시각 때문에 정상 실행이 거짓 음성이 되는 빈도.
  - `resources_released` 판정 기준(정해지기 전에는 matched 불가).
  - launcher가 죽으면 SDK Job(kill-on-close)이 Worker도 끝내는가. 끝내면 child-deny-launcher-exit는 계속 blocked다.
  - launcher가 없어진 뒤 Worker의 stderr 쓰기가 실패하는가.
  - Host가 AppContainer Worker의 생성 시각을 읽을 수 있는가.
- Host 관측·Ready
  - Host가 AppContainer Worker를 열고, Worker 전용 Job에 넣고, 토큰과 `GetProcessMitigationPolicy`를 조회할 수 있는가. 못 하면 Ready는 항상 거부된다.
  - 실제 토큰에서 정할 그룹·권한 허용 목록. Microsoft 계정 그룹 S-1-11-96-*은 현재 거부한다.
  - 상승 토큰에서 파생된 AppContainer 토큰의 그룹·권한(spec §3).
  - Worker 토큰 속성이 실행마다 안정적인가.
  - AppContainer Worker의 이미지 경로를 다시 열어 얻은 파일 ID가 잠근 핸들과 같은가.
  - 공유 거부로 잠근 이미지에서 CreateProcess와 PSEC spawn이 되는가. 안 되면 잠금 방식을 다시 정한다.
  - BCRYPT SHA-256 의사 핸들이 대상 빌드에서 동작하는가.
  - SDK나 panic 출력이 launcher의 첫 stderr 줄(`codemode-launcher denied-roots`)보다 먼저 나오는가. 그러면 Ready가 거부된다.
- 이미지 로딩
  - Worker가 AppContainer 안에서 ImageLoad 완화와 `SetDefaultDllDirectories`를 적용할 수 있는가.
  - Release Worker의 정적 import 목록.
- 파일
  - readonly 재개방 목록이 System32로 충분한가. 루트 deny 아래 재개방이 동작하는가. PSEC가 드라이브 루트 deny를 받는가.
  - 문자 없는 볼륨·폴더 마운트·UNC 경로를 어떻게 다룰지.
  - System32 최상위 DACL에 앱 패키지 쓰기 권한이 없는가. 있으면 모든 실행이 거부된다.
  - 표준 사용자가 System32 하위 일부를 읽지 못하면 하위 트리 검사가 complete가 되지 못해 행을 쓸 수 없다. smoke 보고서의 읽지 못한 항목 수를 본 뒤 허용 범위를 소유자가 정한다.
  - AC 쓰기 ACL이 있는 `ro`를 PSEC가 readonly로 받아 쓰기를 막는가.
  - `\\?\` 경로를 `GetNamedSecurityInfoW`·`CreateDirectoryW`가 받는가.
  - 실제 실행에서 canary와 receiver가 정리되는가.
- 환경·IPC
  - 빈 `LOCALAPPDATA`와 `SystemRoot`만 있는 환경으로 SDK가 동작하는가.
  - SDK가 Worker pipe 쓰기 끝을 닫는가. PSEC helper가 pipe 핸들을 복제해 쥐는가.
  - 표준 핸들 상속 해제가 SDK 중계에 영향을 주는가. std `Command`의 핸들 상속.
  - StrictHandleCheck 비트 해석이 맞는가.
  - ipc-handles: 다른 AppContainer 앱이 시험 pipe에 연결하면 거짓 mismatch가 날 수 있다.
- 자원·네트워크
  - 외부 Job의 최대 commit이 Worker 할당을 예상대로 반영하는가. 128 MiB 한도에서 `try_reserve`가 실패하는가. Worker 기본 commit.
  - 격리된 UDP `send_to`가 실패하는가, 조용히 버려지는가(현재 기대는 실패).

## 검증

이 ID의 검사는 아직 실행하지 않았다(NOT_RUN). C-00, C-02–C-12, N-01–N-09 모두 NOT_RUN이며 관문 인정표 행은 없다. foundation의 이전 검사 결과는 같은 입력이 유지될 때만 재사용하고, 재사용 여부는 첫 검사 때 여기에 기록한다.
