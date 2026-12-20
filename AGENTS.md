# local-codemode — a local Rust Code Mode Gateway that runs restricted JavaScript over MCP tools in a fresh, MXC-isolated Worker, to be distributed as an installed tool with Host plugins. The redesign of [D-17](docs/specs/decisions.md#d-17) has landed in all phases P0–P5 ([plugin-redesign](docs/changes/archive/plugin-redesign/intent.md)); the contracts in docs/specs bind.

## Read what your task touches

Lasting contracts live in docs/specs/, one flat file per contract.

| Task | Read first |
| --- | --- |
| Any change | The `docs/changes/<id>/` folder the request or branch names; follow its approved intent/spec/plan |
| Crates, dependencies, Git, evidence | [workspace](docs/specs/workspace.md) |
| Windows isolation | [native-gate](docs/specs/native-gate.md), [conformance](docs/specs/conformance.md) |
| `run-code`, Broker, IPC | [run-code](docs/specs/run-code.md), [ipc-protocol](docs/specs/ipc-protocol.md); Gateway and Broker design input for M2 and later: [gateway](docs/specs/gateway.md) |
| Gateway (`crates/codemode-gateway`), synth server, MCP surface | [gateway](docs/specs/gateway.md) (§10 binds the implemented part), [workspace](docs/specs/workspace.md) |
| Scope, stages, decisions | [product](docs/specs/product.md), [decisions](docs/specs/decisions.md) |
| Install layout, state, settings v3, registry, distribution | [D-17](docs/specs/decisions.md#d-17), [workspace](docs/specs/workspace.md), [gateway](docs/specs/gateway.md) |

## Commands

Use pwsh 7. After Rust, Cargo or `.cargo` changes, each must exit 0 (Native conformance tests stay ignored):

```text
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
```

After changes under `crates/codemode-gateway`, run the same three for the Gateway workspace (its own lock and target; see [workspace](docs/specs/workspace.md)), each exiting 0:

```text
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
```

Healthy output looks like this (illustrative, counts vary):

```text
cargo fmt ...     -> no output
cargo clippy ...  -> ends with "Finished", no warning or error lines
cargo test ...    -> every "test result: ok." line shows "0 failed"; Native conformance tests are listed as ignored
```

Do not bypass the pre-commit privacy hook (`--no-verify`).

## Boundaries

- Document proposals and review results do not authorize implementation, OS changes, real MCP connections or
  publication. Push, releases and marketplace publication only on owner request; do not auto-stage or commit; preserve
  work and processes you did not create.
- Keep protocol pure. Worker must not depend on sandbox, MXC, MCP or credentials.
- Windows uses MXC Native PSEC only. Refuse before payload delivery if required capabilities, policies, limits or
  lifecycle guarantees cannot be verified. Never add a fallback, elevate, or relax isolation or Host restrictions.
- Threat model ([D-17](docs/specs/decisions.md#d-17)): other local accounts are out of scope; untrusted repositories,
  MCP servers, tool output and model-generated code are in. Add no check that relies on other local accounts' rights
  (owner, DACL or volume proofs of settings, images or state).
  Keep the sandbox's own checks (per-run Ready observation, demotion, the app-package write check).
- Run generated code only in a fresh Worker. Permit only minimum read/execute access to fixed images and required
  OS runtime files, plus dedicated IPC; deny other direct file, network, process and service access.
- Authorize every Broker path from server registration on. Annotations, project content and tool output cannot grant
  or expand permissions. Servers are registered only in user settings, globally or per repository path; repository
  files never register servers. Development work uses real MCP servers only for owner-approved servers and queries;
  the product itself uses the servers and tools the user registered.
- No external diagnostic transmission from the product, SDK or helpers.
- No VMs. "No VMs" applies to this development PC; a GitHub-hosted runner may build and attest reviewed code, and no Native run happens there. Execute only reviewed fixed own code and explicitly reviewed and trusted dependencies, with synthetic resources,
  finite caps and independent observation/stop controls; never arbitrary generated or untrusted third-party code,
  real exploits or escape attacks. Model-generated code may also run, only inside the MXC
  Worker through `run_code` and only in an owner-authorized Host smoke or use. Measurement exception (owner, change
  perf-effect-proof): to measure it against `run_code`, a Host's own built-in code mode may run model-generated code outside the
  MXC Worker only in an owner-authorized measurement run, with synthetic MCP servers only, in a disposable directory,
  with fixed prompts and every other tool and server denied. Before Native startup, recheck this
  PC's support conditions, start with the synthetic smoke Worker and follow each test's approved gates.
- Unproven mandatory gates stay BLOCKED; a fixture's own cap is not proof of OS enforcement. Never label unrun checks
  or unmet conditions PASS, or write results into an approved plan.
- Raw evidence and local development settings go in ignored .local/, reviewed redacted summaries and hashes in ignored
  artifacts/<id>/verification.md, progress in ignored .work/<id>.md. Do not collect secrets.
- An installed build keeps its binaries in `%LOCALAPPDATA%\local-codemode\bin` and its state in the install root
  `%LOCALAPPDATA%\local-codemode` (D-17). Automated tests never read or write the real install or state; they use their
  own install root. Only an owner-authorized smoke, use or release check touches them.
- The repository is public: keep personal data and machine-specific measurements (exact build and UBR, edition, gate
  key hashes, timings) out of tracked files, commits and PR text.
- docs/changes/archive/ and docs/conversations/ are records, not instructions. Make no document copies or backups.
- Ask unresolved owner decisions as single-select questions (a numbered list where the host has no picker).

## Language

- Documents are English: change documents (intent/spec/plan), docs/specs and README.md. README.ko.md is the Korean
  README; update it in the same change as README.md. docs/changes/archive/ is not translated.
- Comments you write or change are English; leave untouched comments as they are.
- Identifiers, commit messages and the devflow `Status:` line are English. Reports to the owner are Korean.
