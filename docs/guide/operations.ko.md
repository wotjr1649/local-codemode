# 운영과 문제 해결

[README](../../README.ko.md) | [English](operations.md) | [한국어](operations.ko.md)

## 운영자 요건과 현재 한계

- Gateway는 Host 앱이 설치 디렉터리에서 시작하는 stdio 서버다. 상태 루트의 설정 파일 `settings.json` 하나만 읽으며 다른 파일을 가리키게 할 수 없다. `codemode-gateway setup`은 파일이 없을 때 기본 파일을 쓰고 기존 파일은 바꾸지 않는다. 상태 루트는 실행 중인 실행 파일의 경로와 Windows Known Folder만으로 계산한다: 설치 구조의 `bin\<버전>`에서 실행하는 실행 파일은 `~\.local-codemode`(Known Folder Profile이며 환경 변수가 아니고, 조회에 실패하면 거부한다)이고, 그 밖에는 설치 디렉터리 이름이 `bin`(대소문자 무관)이면 그 부모, 아니면 설치 디렉터리 자신이다. 파일이 없으면 내장 기본값(설정 버전 3: 모드 G, 기록 켜짐이며 `setup`이 쓰는 내용과 같다)을 쓰고, 읽을 수 없거나 너무 크거나 올바르지 않은 파일은 `codemode-gateway: settings invalid: <사유>` 한 줄을 stderr에 쓰고 시작을 거부하며 그 줄에는 파일의 값이 나오지 않는다. 파일과 위쪽 디렉터리의 소유자·권한·링크는 검사하지 않으며(다른 로컬 계정은 위협 모델 밖) 재시도나 대체 경로도 없다. Gateway는 저장소 없이 설치 디렉터리에서 시작한다. 코어와 Worker도 같은 디렉터리에서 실행된다: `codemode-gateway.exe`, `codemode.exe`, `codemode-worker.exe`가 한 디렉터리에 나란히 있으면 코어도 같은 상태 루트에 닿으며, 그 루트에는 코어의 run 디렉터리와 잠금(`runs`), conformance 디렉터리(`bits`, `proofs`), 개발자 등록 파일(`mock-broker.json`)이 놓인다. 그 루트가 Worker가 읽을 수 있는 경로와 같거나 그 안에 있으면(`bin` 디렉터리 밖의 설치) 아무것도 만들기 전에 실행을 거부한다.
- 운영자가 사용자 제어 Host 설정에서 Gateway 실행 파일, 많아야 하나인 `--host claude-code|codex` 값, 두 stdio 끝점을 고정한다. 플러그인 진입점은 `--host`를 넘기지 않으며, `--host` 값은 클라이언트 신원보다 우선한다. `--host` 값과 클라이언트 이름은 호출자를 인증하지 않으며, 같은 사용자로 실행을 제어하는 쪽은 아무 Host 항목이나 고를 수 있고, 환경이나 작업 디렉터리를 통해 등록된 아무 저장소 범위나 고를 수 있다. 프로젝트가 제어하는 실행은 지원하는 배포 형태가 아니다. `--profile`은 더 이상 받지 않으며, 사용법 줄과 함께 종료 코드 2로 끝난다.
- 설정 형식은 버전 3 하나뿐이다: `mode`, Host별 `hosts.<host>.mode`, `record`, 그리고 서버 레지스트리 `servers`(전역)와 `repositories`(저장소 경로를 키로 하고 각각 자기 `servers`를 가짐)이며 모두 선택이다. 버전 1·2와 그 프로필은 D-17 단계 P4에서 제거되어 거부된다. 서버 항목은 `transport`가 `"stdio"`(`command`: 절대 경로 또는 Gateway의 `PATH`에서 찾는 이름, `args`, `env`)이거나 `"http"`(`url`: `https`, 또는 loopback 호스트에 한한 `http`, `headers` 최대 4개)이고, 선택 항목으로 `parallel`(기본 `true`, 위 설명 참고)과 도구 이름 목록 `allow`를 가진다. 동시에 유효한 서버는 최대 64개(전역 범위와 일치하는 저장소 범위를 합쳐서)이고, `allow` 목록은 서버마다 이름을 최대 64개까지 담으며, `keepAlive: true`로 설정할 수 있는 서버는 최대 8개다(그 링크는 유휴, 축출, 정리 때문에 멈추지 않는다). 등록한 stdio 서버는 신뢰하는 사용자 코드이며 sandbox 밖에서 사용자 권한으로 실행된다. Microsoft Learn도 보통 항목 하나다. 예: `{"transport":"http","url":"https://learn.microsoft.com/api/mcp","allow":["microsoft_docs_search","microsoft_docs_fetch"]}`. 설정은 시작할 때 한 번 읽으며, 바꾸려면 새 프로세스가 필요하다.
- 등록이 곧 권한이다. `allow`를 생략하면 `run_code` 스크립트(와 H 모드)가 그 서버가 나열하는 모든 도구를 호출할 수 있으며, 파일을 쓰거나 명령을 실행하는 도구도 포함된다. 그런 서버에는 명시적인 `allow` 목록을 준다. `"allow": []`는 등록만 하고 시작하지 않는 서버다. 인자는 결정에 쓰이지 않는다. 권한을 정하는 것은 등록과 `allow`뿐인데, 스크립트는 그 권한을 많이 쓸 수 있다(스크립트마다 호출 128회, 동시에 스크립트 64개). 그만큼 호출되어도 괜찮은 도구만 `allow`에 적는다.
- `env`나 헤더 값은 문자열 또는 `{"env":"NAME"}`이며, 시작할 때 Gateway 자신의 환경에서 읽는다. 해석되지 않는 참조는 그 서버만 쓸 수 없게 만들고, 값은 어디에도 출력하지 않는다. Codex에서는 Gateway가 Codex가 넘기는 변수만 보고 플러그인 서버는 사용자 변수를 하나도 받지 못하므로, 거기서는 설정 파일에 값을 직접 적는다(직접 쓴 Codex 항목은 `NAME`을 `env_vars`에 적을 수 있다).
- 저장소 범위: 저장소 키는 모든 Host에 같다. 유효한 `CLAUDE_PROJECT_DIR`, 없으면 Gateway의 유효한 작업 디렉터리, 둘 다 아니면 키가 없다. Codex는 저장소 변수를 주지 않고 항목에 `cwd`가 없으면 세션 디렉터리를 작업 디렉터리로 주므로, `cwd`를 설정하면 키가 바뀐다. 키와 같거나 키를 포함하는 등록 저장소 경로 중 가장 긴 것이 전역 서버에 자기 서버를 더한다. 키가 없으면 전역 서버만 쓴다. 레지스트리는 Host에 의존하지 않는다. 저장소 파일은 서버를 등록하지 못한다.
- Gateway는 `run_code` 스크립트 64개, 직접 요청(H 모드 호출과 첫 도구 목록) 4개, 이후 도구 목록 1개를 동시에 처리하고, 대기열 하나에 32개까지 세운다. 직접 요청과 도구 목록은 5초 안에 시작하지 못하면 `Busy`를 받는다. 직접 요청의 기한은 40초이고 다운스트림 메시지는 32개까지다. 스크립트는 자기 `timeout_seconds`를 따르며 메시지는 160개까지다. 더 긴 호출은 명시적인 오류로 끝난다. 요청 줄은 첫 바이트가 도착한 뒤 2초 안에 모두 도착해야 한다.
- 동시에 살아 있는 서버 링크는 stdio와 HTTP를 합쳐 최대 8개다. 링크는 호출, 정의 조회 또는 백그라운드 카탈로그 수집이 필요로 할 때 시작한다. 수집만을 위해 시작한 링크는 수집 직후 멈추고, 30분 동안 쓰이지 않은 링크도 멈춘다. 8자리가 모두 찼을 때는 유휴 링크 중 가장 오래전에 쓰인 것(다른 진행 중인 요청이 쓰지 않은 링크 가운데, 같은 요청이 쓴 링크 또는 60초 이상 쓰이지 않은 링크)을 멈추며, 호출이 진행 중인 링크나 `keepAlive` 링크는 멈추지 않는다. 멈출 링크가 없으면 호출은 최대 10초 기다린 뒤 `Busy`(`not_dispatched`)를 돌려받고, `run_code`에서 중계된 호출은 `ServerUnavailable`을 받는다. 호출 뒤에 서버의 연결이 교체되면 다음 도구 결과에 `_meta` 키 `io.github.wotjr1649.local-codemode/restarted: true`가 한 번 붙으므로, 모델은 서버의 상태가 사라졌을 수 있음을 알 수 있다.
- `run_code` 안의 `tools.search`와 첫 번째 이후의 Host 도구 목록은 서버가 나열한 도구 메타데이터의 메모리 내 카탈로그를 읽으며 아무것도 보내지 않는다. 카탈로그는 프로세스마다 유지하고 디스크에 쓰지 않으며, 최대 16 MiB와 도구 8,192개를 담고, 10분 뒤 새로 고치며, 서버가 목록 변경을 알리면 즉시 버린다. 카탈로그는 백그라운드에서 서버를 하나씩 채운다. 준비된 항목이 없는 서버가 있으면 검색 결과에 그 서버를 이름으로 담은 `incomplete` 객체가 붙는다(`{"<id>": "pending"}` 또는 `{"<id>": "unavailable: <Code>"}`). H 모드에서는 첫 도구 목록이 최대 30초 동안 카탈로그를 스스로 채우고, 이후 도구 집합이 바뀌면 2025-11-25 Host에는 `notifications/tools/list_changed`를 보낸다. 2026-07-28 Host는 다음 목록에서 변경을 보는데, 그 개정이 목록 변경을 Gateway가 제공하지 않는 구독에 묶기 때문이다. 카탈로그 항목은 아무것도 허용하지 않으며, 모든 호출은 등록만으로 결정된다.
- HTTP 서버가 구형 세션이 필요하다는 신호를 보내면(2025-03-26, 2025-06-18, 2025-11-25) Gateway가 세션으로 접속한다. 중단된 스트림마다 같은 메시지 한도 안에서 GET으로 한 번 이어받을 수 있다. 서버가 종료되면 이후 요청에서 다시 시작하며, 링크가 마지막으로 정상 정지된 뒤 시작 실패나 요청하지 않은 종료가 3번 쌓이면 그 서버는 프로세스가 끝날 때까지 닫힌다.
- 미입증 N-10 항목과 Native 장기 사용 보류는 그대로 유지된다. 거부할 때는 PC 고유 경로나 설정 내용 없이 고정된 한 줄만 출력한다.

## 네트워크 격리 검사

Windows는 AppContainer의 루프백·LAN 트래픽을 오류 없이 버리므로, 차단된 로컬 연결은 시간 초과로 끝난다. v0.3.1부터 검사는 아래 조건에서 이 시간 초과를 인정하며, v0.3.1 릴리스 시험에서 `network-loopback`은 VPN 어댑터가 켜진 상태로 `matched`였다.

IPv4 루프백, IPv6 루프백, 이 PC의 자체 IPv4 주소, `1.1.1.1:443`을 각각 판정한다. 자체 주소 검사는 이 PC에만 해당하며 별도 LAN 장비와의 통신까지 보증하지 않는다. 외부 연결 시험에서는 애플리케이션 데이터를 보내지 않는다.

검사는 이 PC 자체의 네트워크 구성을 관측한다. mDNS 수신기는 동작 중인 모든 인터페이스에 IPv4와 IPv6로 가입하므로 VPN이나 가상 어댑터가 대조를 가리지 않으며, 가입하지 못한 인터페이스가 있으면 검사는 `blocked`로 남는다. 넓은 Windows Filtering Platform 허용 필터를 추가하는 소프트웨어(일부 VPN·보안 제품)는 AppContainer 네트워크 차단을 약하게 만들 수 있으며, 릴리스 검사는 검사를 실행한 구성에서만 차단을 입증한다.

연결에 성공하면 이후 쓰기가 실패해도 시험은 실패한다. 시험 수신기가 대조 연결 외에 추가 연결을 수락하면 연결 주체가 불분명해도 실패로 본다. 대조군과 격리 조건이 유효하고 연결 단계의 권한 거부(10013) 기록이 일치하면 차단 근거로 인정한다. 오류 번호만으로는 차단한 필터를 특정할 수 없다.

IPv4 루프백, IPv6 루프백, 자체 주소에서 OS 오류 코드 없는 연결 시간 초과는, 실행이 검증된 정리까지 완료되고, 같은 경로의 Host 대조가 성공하고, 시험 수신기가 끝까지 살아 있으며 결함 보고가 없고 대조 이후 추가 수락이 없을 때 차단으로 인정한다. 보고서는 이 경로를 `accepted_timeouts`에 적는다. Worker 이미지에만 적용되는 필터가 있어도 똑같이 보이지만, 두 경우 모두 Worker는 연결할 수 없다. 그 밖의 시간 초과는 자동 결과에서 `blocked`로 남는다. `1.1.1.1:443`에 한해서는 새 릴리스 시험의 [릴리스 원장](../specs/conformance.md#10-release-run-on-the-release-bytes)이 시간 초과를 연결 거부로 인정할 수 있다. 단 시도가 완료되고, Host 대조가 성공하고, 격리·감독·정리와 독립 관측이 깨끗해야 한다. 별도 필터가 패킷을 버렸다는 증거가 있으면, 인정된 로컬 시간 초과를 포함해 원장에서 인정하지 않는다. 게시하려면 네 TCP 경로와 BITS를 포함한 나머지 필수 항목을 모두 입증해야 한다. Windows 서비스가 Worker를 대신해 보낸 PAC·WebDAV 요청이 관측됐으며 두 경로는 잔여 위험으로 남아 있다. 표준 네트워크 시험은 더 이상 WinHTTP PAC 경로를 관측하지 않으며(`WinHTTP PAC NOT_RUN`으로 보고하고 이는 거부의 증거가 아니다), 별도로 승인된 보충 관측만 이를 기록할 수 있고 릴리스 증거로 인정되지 않는다. BITS 거부와 정리는 계속 필수다.

## 실행 잠금과 소유자 복구

중계 코어는 Worker마다 잠금 `<상태 루트>\runs\cleanup-uncertain.relay-<id>`와 프로세스 기록 `processes.<id>`를 남긴다. 끝난 코어의 launcher나 Worker가 아직 돌고 있을 수 있으면 새 실행을 시작하지 않는다. 그 프로세스들이 모두 끝났으면 다음 시작 때 잠금이 저절로 지워지므로, 실행 중에 세션을 닫아도 보통은 따로 할 일이 없다. v0.4.0 Host 스모크에서 app-server로 실행한 Codex는 정상 종료 때도 Gateway 프로세스를 즉시 끝냈다. 그래서 Worker가 살아 있는 채 끝난 Codex 세션은 그 Worker의 실행 디렉터리, 잠금, 프로세스 기록을 남겼고, 다음 시작 때 지워졌다(Codex TUI와 daemon의 종료는 시험하지 않았다).

기록된 프로세스가 아직 실행 중이거나 확인할 수 없을 때, 또는 파일이 손상됐을 때는 잠금이 남아 `CleanupFailed`로 계속 거부한다. 주 잠금 `cleanup-uncertain`(`codemode run-code`와 conformance가 쓴다)과 close 잠금 `cleanup-uncertain.close-<id>`도 지우기 전까지 막는다. 이런 잠금은 소유자만 다음 순서로 지운다.

1. 이 도구를 쓰는 Host 세션을 모두 끝내고 `codemode` 명령을 실행하지 않는다. `Get-Process codemode, codemode-gateway, codemode-worker -ErrorAction SilentlyContinue`가 아무것도 출력하지 않아야 한다. 계속 남아 있으면 Windows를 다시 시작한다. (Codex는 세션이 끝난 뒤에도 잠시 Gateway를 계속 실행할 수 있다.)
2. pwsh에서 아래 명령을 실행한다. 아무것도 출력되지 않아야 한다(`S-1-15-2-1`과 `S-1-15-2-2`는 일반 그룹이라 걸리지 않는다).

   ```powershell
   $bin = "$env:LOCALAPPDATA\local-codemode\bin"; $d = "$bin\$((Get-Content -Raw "$bin\current").Trim())"; (Get-Acl $d).Sddl, (Get-Acl "$d\codemode-worker.exe").Sddl | Select-String 'S-1-15-2(-\d+){7}'
   ```

   오류를 포함해 무엇이든 출력되면 잠금을 그대로 두고, 어느 검사가 실패했는지만 이슈로 알린다. 출력에는 계정 SID가 들어 있으므로 붙여 넣지 않는다.
3. 같은 창에서 `& "$d\codemode.exe" doctor --json`을 실행하고 `~\.local-codemode\runs`에서 `cleanupLatch`에 나온 파일만 지운다. `cleanup-uncertain.relay-<id>`이면 그 뒤에 `processes.<id>`도 지운다. 다음 `run_code`는 새 Worker를 시작한다.

잠금이 오래됐다거나, 요청이 실패했다거나, Worker가 없다는 것은 지울 이유가 되지 않는다. 자세한 내용은 [native-gate §6](../specs/native-gate.md#6-creation-and-supervision), [native-gate §9](../specs/native-gate.md#9-implementation-and-preservation), [gateway §11.10](../specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock)을 본다.

## 문제 해결

- Claude Code의 G 모드: Claude Code가 Gateway에 `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`을 넘기면 Gateway는 stderr에 경고 한 줄을 쓰고 진행한다(그 밖에도 진행하며, `0`일 때만 일치로 보고한다). 설정 `env` 값이 셸 값을 대체하고, 프로젝트 `.claude/settings.local.json` 값은 이 변수에 대해 Gateway에 전달되지 않는다. `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`을 담은 파일로 `--settings <file>`을 주어 세션을 시작한다. 자세한 내용은 [gateway §1](../specs/gateway.md#1-execution-modes)을 본다.
- Codex의 code mode(codex-cli 0.180.0에서 확인): Codex는 기본으로 자신의 code mode를 켠다. 그러면 모델은 `run_code`를 직접 부르지 않고 Codex의 `exec` 안에서 부른다. 이렇게도 동작하고 `run_code`에 넘긴 코드는 여전히 이 도구의 Worker에서만 돌지만, 그 바깥 코드는 이 도구의 격리 밖에 있는 Codex의 프로세스에서 돈다. 공개한 측정 결과는 이 형태를 다루지 않는다. `doctor --host codex`는 Codex 설정을 읽지 않으므로 `nested_code_mode`를 `UNVERIFIED`로 보고한다.

  `run_code`를 직접 부르게 하려면 Codex에 로그인한 상태에서:

  1. PowerShell 7에서 아래 줄을 실행한다. 오류가 나오면 멈춘다.

     ```powershell
     $file = Join-Path ($env:CODEX_HOME ?? "$HOME\.codex") 'catalog-direct.json'
     [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
     $list = [Text.Json.Nodes.JsonNode]::Parse((codex debug models) -join "`n")
     foreach ($model in $list['models']) { $model['tool_mode'] = 'direct' }
     [IO.File]::WriteAllText($file, $list.ToJsonString())
     "model_catalog_json = '$file'"
     ```

  2. 마지막에 출력된 줄을 Codex `config.toml`의 맨 위에 넣고 Codex를 다시 시작한다. 이미 `model_catalog_json` 줄이 있으면 그 줄을 이 줄로 바꾼다.

  이 파일은 고정된 사본이라 새 모델이 자동으로 나타나지 않는다. 새로 받으려면 `config.toml`에서 그 줄을 지우고 1번부터 다시 한다. `tool_mode`는 Codex 문서에 없는 설정이므로 이후 버전에서 달라질 수 있다.
