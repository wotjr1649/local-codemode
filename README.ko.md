# local-codemode

**Claude Code와 Codex가 짧은 스크립트 하나로 MCP 도구를 조합하고 필요한 결과만 받게 합니다.**

[English](README.md) | [한국어](README.ko.md)

> **상태:** 초기 개발 단계, 개발 PC 한 대에서 확인([최신 릴리스](https://github.com/wotjr1649/local-codemode/releases/latest)) | Windows 11 24H2 이상 x64

## 왜 쓰나
AI 도구를 외부 도구에 연결하는 규약인 MCP에서는 도구를 호출한 결과가 모두 대화에 들어갑니다. local-codemode를 쓰면 모델이 JavaScript 스크립트 하나로 도구를 호출하고 결과를 걸러, 작업에 필요한 것만 돌려받을 수 있습니다.

| 지금 | local-codemode를 쓰면 |
|---|---|
| 모델이 열여섯 페이지를 읽으려고 도구를 열여섯 번 호출한다 | 모델이 스크립트 하나를 작성한다 |
| 열여섯 페이지가 모두 대화에 들어간다 | 스크립트의 결과만 들어간다 |
| 모델이 숫자를 더한다 | 스크립트가 숫자를 더한다 |

## 측정 결과
목표는 MCP 도구를 직접 호출할 때보다 토큰(모델이 읽고 쓰는 단위)을 적게 쓰는 것입니다. 지금까지의 결과는 엇갈리며, 절감을 약속하지 않습니다.

| 토큰(직접 호출 = 1.00) | Claude Code(자체 code mode 끔) | Codex(자체 code mode 끔) |
|---|---|---|
| 도구 호출 1번 | 0.94 (0.90~0.98) | 1.16 (1.04~1.29) |
| 도구 호출 4번 | 1.15 (1.05~1.26) | 0.99 (0.94~1.05) |
| 도구 호출 16번 | 0.94 (0.90~0.97) | 0.25 (0.23~0.27) |

낮을수록 좋고 괄호는 95% 구간입니다. 호출이 1번인 작업은 답까지 걸린 시간도 Claude Code에서 1.68배(1.49~1.90), Codex에서 1.45배(1.29~1.64)였습니다.

2026-12-24에 v0.5.0으로 PC 한 대에서 합성 서버를 써서 앱마다 따로 쟀습니다. Claude Code 2.1.358은 claude-opus-5-6, effort medium(180회), Codex 0.180.0은 gpt-6.1-sol, effort high(480회)입니다. Codex의 기본 설정은 재지 않았고, 보통 세션은 문맥이 더 커서 비율이 달라집니다. [전체 결과, 판정, 한계](docs/guide/run-code.ko.md#모델과-함께-잰-토큰-사용량)를 봅니다.

## 설치
x64의 Windows 11 24H2(빌드 26100) 이상, Claude Code 또는 Codex, github.com과 릴리스 다운로드 접속이 필요합니다. 쓰는 앱에 플러그인을 추가하고 새 세션에서 첫 메시지를 보내면 플러그인이 프로그램을 내려받고 해시를 확인합니다.

```sh
# Claude Code
claude plugin marketplace add wotjr1649/local-codemode
claude plugin install local-codemode@local-codemode

# Codex
codex plugin marketplace add wotjr1649/local-codemode
codex plugin add local-codemode@local-codemode
```

Codex에서는 먼저 `/hooks`에서 플러그인의 시작 hook을 검토하고 신뢰해야 하며, 그러지 않으면 아무것도 내려받지 않습니다. 처음에 서버가 시작되지 않았다면 다운로드가 끝난 뒤 다시 연결하거나 새 세션을 시작하고, PowerShell에서 버전을 확인합니다.

```powershell
$bin = "$env:LOCALAPPDATA\local-codemode\bin"
& "$bin\$((Get-Content -Raw "$bin\current").Trim())\codemode-gateway.exe" version
```

`0.6.1`처럼 설치된 버전이 출력됩니다.

## 처음 사용
local-codemode는 직접 등록한 MCP 서버에만 연결합니다. 설치할 때 `~\.local-codemode\settings.json`(`~`는 사용자 프로필 폴더)이 만들어집니다. 처음 세 설정은 그대로 두고 `servers`를 추가합니다. 아래 예시는 공개된 Microsoft Learn 문서 서버를 등록합니다.

```json
{
  "version": 3,
  "mode": "G",
  "record": true,
  "servers": {
    "learn": {
      "transport": "http",
      "url": "https://learn.microsoft.com/api/mcp",
      "allow": ["microsoft_docs_search", "microsoft_docs_fetch"]
    }
  }
}
```

같은 서버를 앱에도 직접 등록하지 마세요. 그 호출은 local-codemode와 `allow` 목록을 거치지 않습니다. Codex는 [끄지 않으면](docs/guide/operations.ko.md#문제-해결) 자체 code mode 안에서 `run_code`를 실행합니다. 이제 세션을 다시 시작하고 다음 요청을 붙여 넣습니다. `run_code`는 local-codemode가 추가하는 도구입니다.

```text
run_code로 Microsoft Learn에서 "Windows AppContainer"를 검색해 줘. 앞의 결과 세 개의 제목과 URL만 돌려줘.
```

AI가 서버를 검색하는 스크립트로 `run_code`를 호출하고, 전체 검색 결과 대신 제목과 링크 세 개로 답합니다.

| 할 일 | 방법 |
|---|---|
| 서버에서 스크립트가 쓸 도구 제한하기 | `"allow": ["tool_name"]` |
| 서버에 호출을 한 번에 하나씩 보내기 | `"parallel": false` |
| 설치 상태 진단하기(위 명령에 이어서) | `& "$bin\$((Get-Content -Raw "$bin\current").Trim())\codemode-gateway.exe" doctor` |
| 갱신하거나 제거하기 | [설치 안내](docs/guide/install.ko.md#설치갱신제거) |

## 동작 방식
```mermaid
flowchart LR
  A["모델이 스크립트를 작성"] --> B["격리된 프로세스가 실행"]
  B --> C["로컬 게이트웨이가 등록된 서버인지 확인"]
  C --> D["MCP 서버가 응답"]
  D --> E["스크립트의 결과를 반환"]
```

스크립트는 이렇게 생겼습니다(서버와 도구 이름은 예시입니다).

```js
const pages = await Promise.all(
  [1, 2, 3, 4].map((page) => tools.call("shop", "orders", { page })),
);
pages.flatMap((p) => p.structuredContent.orders).filter((o) => o.late).length
```

스크립트에는 파일, 네트워크, 프로세스 접근 권한이 없고, 밖으로 나가는 길은 등록한 도구뿐입니다. 스크립트마다 격리된 Windows 프로세스 안에서 새 JavaScript 런타임을 만들며, 필요한 보호 기능을 확인할 수 없으면 실행을 거부합니다.

## 한계
- **서버를 등록하면 그 도구를 허용한 것입니다.** `allow` 목록이 없으면 파일을 쓰거나 명령을 실행하는 도구까지 모두 호출할 수 있고, 로컬에서 시작하는 서버는 격리 밖에서 사용자 권한으로 실행됩니다.
- **동시에 실행되는 스크립트는 프로세스를 함께 쓸 수 있습니다.** Windows가 이들을 서로 격리하지 않으므로, 섞이면 안 되는 작업은 세션을 나눕니다.
- **`run_code`에 넘긴 코드만 격리됩니다.** 기본으로 켜진 Codex 자체 code mode는 그 바깥의 코드를 이 격리 밖에서 실행합니다.
- **격리는 개발 PC 한 대에서만 확인했습니다.** Windows 서비스가 스크립트를 대신해 보내는 요청은 [알려진 위험](docs/guide/operations.ko.md#네트워크-격리-검사)으로 남아 있습니다.

## 문서
- [설치 안내](docs/guide/install.ko.md): 갱신, 제거, v0.2.0에서 옮기기, 자동 설치가 실패할 때 할 일, 플러그인이 요청마다 더하는 것.
- [run_code 동작](docs/guide/run-code.ko.md): 스크립트 함수, 한도, 병렬 실행, 측정한 비용.
- [운영과 문제 해결](docs/guide/operations.ko.md): 전체 설정, 격리 검사, 남은 실행 잠금, Codex code mode.
- [개발 현황과 문서](docs/guide/development.ko.md): 이력, 방향, 계약 문서, 커밋 전 검사.

## 라이선스
[Apache License 2.0](LICENSE)
