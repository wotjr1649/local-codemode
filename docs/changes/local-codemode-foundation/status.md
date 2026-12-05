# local-codemode-foundation 상태

- 단계: 재기준화로 종료 준비 중(2026-12-05 사용자 결정). B-00–B-03b를 이 ID의 완료 결과로 닫고, B-04–B-06은 후속 ID `native-gate`로 넘긴다.
- 브랜치: `codex/foundation-native-poc`(푸시 없음). 마지막 구현 커밋은 `b2c9329`(B-03b 2부)다.
- 완료: B-00·B-00b MXC 정적·의존성 신뢰 검토, B-01 4-crate 부트스트랩과 Host 지침 자동 로딩(부분 PASS, 표준 사용자 토큰 조건 NOT_RUN), B-02 순수 IPC·정책 PASS, B-03·B-03b Windows probe·doctor·외부 Job·launcher·Worker 완화·fixture·conformance·관문 인정표(컴파일과 순수 검사만).
- 옮긴 계약: [workspace](../../specs/local-codemode/workspace.md), [ipc-protocol](../../specs/local-codemode/ipc-protocol.md), [decisions](../../specs/local-codemode/decisions.md).
- 미증명: Native 관문 N-01–N-09, C-05·C-08·C-09, 무전송과 Host 중첩. 이 ID의 spec에는 이력으로 남고 native-gate spec이 다시 기술한다.
- 넘긴 결과: B-04–B-06은 [native-gate](../native-gate/status.md)로 넘긴다. B-03b까지의 sandbox·worker·cli 코드가 부분 구현이고, 다음 작업은 사용자의 Windows Update(26200.9278 이상)와 표준 사용자 토큰 확인 뒤 B-04다.
- 이후 결과: M1–M5는 [plan §10](plan.md#10-native-이후의-구체-단계와-재계획-관문) 순서대로 각각 새 ID로 연다.
- 승인: intent-8·spec-10·plan-6(2026-12-05). 재기준화 편집 뒤 재승인과 독립 검토가 필요하다. 로컬 assignment의 승인 해시는 현재 문서와 다르다(운영자 갱신 대상).
- 이력: 이전 로그·증거·검토 기록은 Git 이력(`ced994b`까지의 이 파일)에 있다.
