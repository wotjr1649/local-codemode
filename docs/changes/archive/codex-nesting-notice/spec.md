# Spec: Tell Codex users that run_code runs inside exec by default
Status: draft

## Goal

Users of Codex in mode G learn from the README and from doctor that `run_code` runs nested in Codex's `exec` by default, what that means and how to change it ([intent](intent.md)), with no change of the product's behaviour.

## Rules

### S1. doctor

- `codemode-gateway doctor --host codex` reports `"nested_code_mode": "UNVERIFIED"` whatever the settings, the mode and `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` say: doctor reads no Codex setting, and Codex turns its code mode on by default.
- Without `--host` and with `--host claude-code` the rule stays: `true` when the variable is `1` with effective mode G, else `false`.
- `hint` and every other member stay. The member's values are `true`, `false` and `"UNVERIFIED"`.

Code (`crates/codemode-gateway/src/doctor.rs`, `build_for`; `Host` is imported and derives `PartialEq`):

```rust
        // doctor reads no Codex setting, and Codex turns its code mode on by default (gateway §1).
        "nested_code_mode": if i.host == Some(Host::Codex) {
            json!("UNVERIFIED")
        } else {
            json!(i.hint == Some(HintResult::Contradiction))
        },
```

Before and after (`doctor --host codex`, settings `{"version":3,"mode":"G","record":true}`, no variable; other members left out):

```text
before (v0.4.0): {..., "host":"codex", "mode":"G", "nested_code_mode":false, "hint":"UNVERIFIED", ...}
after:           {..., "host":"codex", "mode":"G", "nested_code_mode":"UNVERIFIED", "hint":"UNVERIFIED", ...}
```

### S2. README texts

README.md, in "## Troubleshooting", a new item after the Claude Code item, exactly:

````markdown
- Codex's code mode (checked with codex-cli 0.180.0): Codex turns on its own code mode by default. The model then calls `run_code` from inside Codex's `exec`, not directly. This works, and the code passed to `run_code` still runs only in our Worker, but the code around it runs in a Codex process outside our isolation. The published measurements do not cover this form. `doctor --host codex` reads no Codex setting, so it reports `nested_code_mode` as `UNVERIFIED`.

  To have `run_code` called directly, signed in to Codex:

  1. Run the lines below in PowerShell 7. If an error appears, stop.

     ```powershell
     $file = Join-Path ($env:CODEX_HOME ?? "$HOME\.codex") 'catalog-direct.json'
     [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
     $list = [Text.Json.Nodes.JsonNode]::Parse((codex debug models) -join "`n")
     foreach ($model in $list['models']) { $model['tool_mode'] = 'direct' }
     [IO.File]::WriteAllText($file, $list.ToJsonString())
     "model_catalog_json = '$file'"
     ```

  2. Put the line printed last at the top of Codex's `config.toml` and restart Codex. If it already has a `model_catalog_json` line, replace that line with this one.

  The file is a fixed copy, so new models do not appear by themselves. To get them, delete that line from `config.toml` and start again at step 1. `tool_mode` is not in Codex's documentation, so it may change in a later version.
````

README.ko.md, in "## 문제 해결", a new item after the Claude Code item, exactly (approved to the letter):

````markdown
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
````

- The two say the same, sentence by sentence; their code lines are equal to each other and to the tested lines.
- Facts behind them, read from rust-v0.180.0 and the installed codex-cli 0.180.0: `core/src/tools/mod.rs` `requested_tool_mode` takes the model's `tool_mode` before the flags; with the feature `code_mode_host` (stable, on by default) `core/src/code_mode_host.rs` starts `codex-code-mode-host` as a child process and runs every cell there over gRPC on its stdio. Codex's configuration reference (read 2026-12-24) documents `model_catalog_json`, no `tool_mode` and no switch that turns code mode off for these models.
- The steps were tested with codex-cli 0.180.0 in a scratch home and a console code page that is not UTF-8: only `tool_mode` differs from Codex's own list, no BOM, Codex reads the file, and no file is written when `codex debug models` fails.

### S3. Contract text (`docs/specs/gateway.md`)

§1, a new bullet after "In G, if Host built-in Code Mode is on, Host code calls `run_code`, which is nesting. …":

```text
- Codex (codex-cli 0.180.0) turns its code mode on by default: its model catalog gives its models `tool_mode`
  `code_mode_only`, which wins over the feature flags `code_mode`, `code_mode_only` and `code_mode_host`. So `run_code`
  in a default Codex session is nested in `exec`, and the JavaScript around it runs in Codex's code-mode host process
  (`codex-code-mode-host`), outside the Worker. A catalog file set with `model_catalog_json` whose models all have
  `tool_mode` `direct` turns it off; that file is static and Codex does not document `tool_mode`. The README tells users
  this and the steps; the product changes no Host setting.
```

§10.10, replace "`nested_code_mode` (true when the variable is `1` with effective mode G)" with:

```text
`nested_code_mode` (`"UNVERIFIED"` with `--host codex`, since doctor reads no Codex setting and Codex turns its code
mode on by default, §1; otherwise true when the variable is `1` with effective mode G, else false)
```

§11.11, nesting diagnosis, after "…doctor reports the hint result and `nested_code_mode` (…)." add:

```text
With `--host codex` it is `UNVERIFIED` (§10.10); a default Codex session is nested (§1).
```

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC1 | `tests/doctor.rs` `none` (now `:437`) | host codex, no valid settings | `"UNVERIFIED"` | `false` |
| AC1 | `tests/doctor.rs` `v3` (now `:483`) | host codex, hint contradiction | `"UNVERIFIED"` | `true` |
| AC1 | `tests/install.rs` `version_3_warns_and_observes` (now `:455`, `:466`) | built doctor `--host codex` with the variable `1`, then without it | `hint` `contradiction` and `"UNVERIFIED"`; then `UNVERIFIED` and `"UNVERIFIED"` | a Boolean |
| AC2 | `tests/doctor.rs`, one new `build` | the `v3` inputs with host claude-code | `true` | `"UNVERIFIED"` |
| AC2 | `tests/doctor.rs` golden `full` (now `:381`) | host null, hint match | the whole object unchanged, `false` | any changed member |
| AC3 | review and byte comparison | the README items; their code lines without the five-space indent | equal to S2; equal to the tested lines | any difference |
| AC4 | review | gateway.md | the S3 texts | other edits |
| AC5 | the root and Gateway commands of AGENTS.md | the workspace | each exits 0 | a warning, a failed test |

## Contracts changed

gateway §1, §10.10 and §11.11 (S3). README.md and README.ko.md (S2).

## Preservation

`serve` and its start warning, records, vectors, mode H, the plugin, every other doctor member and the doctor of the other Hosts stay as they are. No test is removed; the two assertions that held `false` or `true` for host codex hold `"UNVERIFIED"`, and the `true` path gets its own assertion.
