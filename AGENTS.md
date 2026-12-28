# local-codemode - A local Rust gateway runs restricted JavaScript in isolated Workers.

## Read what your task touches
Follow the approved change named by the request or branch in `docs/changes/`. These contracts in `docs/specs/` bind.

- Scope and stages: [product](docs/specs/product.md), [decisions](docs/specs/decisions.md).
- Crates, Git, evidence and approvals: [workspace](docs/specs/workspace.md).
- Windows isolation: [native-gate](docs/specs/native-gate.md), [conformance](docs/specs/conformance.md).
- Execution and Broker: [run-code](docs/specs/run-code.md), [IPC](docs/specs/ipc-protocol.md), [gateway](docs/specs/gateway.md).
- Gateway, synth, MCP and settings: gateway and workspace. Install, state and distribution also require decisions.

## Commands
Use pwsh 7 from the root under the [supervisor](docs/specs/workspace.md#2-cargo-and-package-boundaries). Require exit 0. After Rust, Cargo or `.cargo` changes run these checks with Native tests ignored.

```powershell
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
```

Also check the separate workspace after any change under `crates/codemode-gateway`.

```powershell
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
```

- One test: `cargo test --locked -p codemode-protocol --test ipc3 the_numbers_of_s2_s4_and_s6 -- --exact`.
- Verify the running Gateway's tool list and doctor response in a disposable root with `$gw` above.

```powershell
cargo build --locked @gw --workspace
cargo test --locked @gw -p codemode-gateway --test install serve_starts_from_a_plain_install_dir -- --exact
```

<a id="boundaries"></a>

## Rules
- Proposals, reviews and document approvals authorize no implementation, OS or settings changes, real connections or publication. Push, release or publish only on owner request. Never auto-stage, auto-commit, bypass the privacy hook or disturb others' work or processes.
- Keep protocol pure. The Worker has no sandbox, MXC, MCP or credential dependencies. Windows uses MXC Native PSEC only. Refuse before payload on unproved capabilities, policy, limits or lifecycle. Never elevate, fall back or relax isolation or Host rules. The only resident program and listener are those of the [Codex server](docs/specs/gateway.md#codex-server).
- Run product JS in a fresh runtime per script in a single-session Worker within [IPC limits](docs/specs/ipc-protocol.md#3-p0-limits). Allow only minimal read/execute of fixed images and required OS files plus dedicated IPC. Deny other direct file, network, process and service access.
- Distrust repositories, servers, outputs and model code. Other local accounts are out of scope. Add no checks of their rights via ownership, DACLs or volume proofs of settings, images or state. Keep each Worker's Ready observation, every pre-Start check, demotion and the app-package write check.
- Authorize every Broker path from registration through dispatch. For `run_code` only user settings register servers, globally or per repo, and repos register none. In an [app's own session](docs/specs/gateway.md#app-script-engine) the tool list the app sends with a script is the grant, and each call goes back to the app, which decides it. Never use an app call that skips its approval. Names, annotations, inputs and outputs grant nothing.
- On this PC run only reviewed fixed own code and explicitly reviewed, trusted dependencies. Require synthetic resources, finite caps and independent monitoring and stopping. No VMs, arbitrary generated or untrusted third-party code, exploits or escape tests. Hosted CI may build and attest reviewed code but never run Native.
- Require owner approval for Host smoke, use and measurements and for each real MCP server and query in development. Run model JS only in Worker under [E-07](docs/specs/native-gate.md#e-07).
- Only a Host's own built-in Code Mode may run model JS outside Worker, solely in an owner-authorized measurement against the Worker path. Require disposable roots, fixed prompts, synthetic servers and resources and reviewed fixed actions. Deny everything outside each approved arm and stop on deviation.
- Before Native startup recheck PC support, run the synthetic smoke Worker first and follow approved gates. Missing proof is BLOCKED. Fixture caps prove no OS limit. Never pass unrun or unmet checks or put results in approved plans.
- Use test roots. Tests and agents must never touch real installation or state outside owner-approved smoke, use or release checks. Never send product, SDK or helper diagnostics externally or collect secrets.
- Follow workspace sections 3 to 5 for evidence, progress and language. Keep personal and machine data out of tracked files, commits and PRs. Publish aggregated performance results only after owner review, with test conditions.
- `docs/changes/archive/` and `docs/conversations/` are records. No document copies or backups. Ask owner decisions by single select or a numbered list without a picker.
- <a id="language"></a>Report in Korean. Use English for docs, changed comments, identifiers, commits and `Status:`. Update README.ko.md in Korean with README.md. Leave archived docs and unchanged comments alone.
