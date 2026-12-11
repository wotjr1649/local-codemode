# local-codemode — a local Rust Code Mode Gateway that runs restricted JavaScript over MCP tools in a fresh, gate-verified Worker. It is not a general code runner: only reviewed fixed fixtures and synthetic Mock Broker tools run until the owner widens the scope.

## Read what your task touches

Lasting contracts live in docs/specs/, one flat file per contract.

| Task | Read first |
| --- | --- |
| Any change | The `docs/changes/<id>/` folder the request or branch names; follow its approved intent/spec/plan |
| Crates, dependencies, Git, evidence | [workspace](docs/specs/workspace.md) |
| Windows isolation, gate rows, regate | [native-gate](docs/specs/native-gate.md), [conformance](docs/specs/conformance.md), [regate](docs/specs/regate.md) |
| `run-code`, Broker, IPC | [run-code](docs/specs/run-code.md), [ipc-protocol](docs/specs/ipc-protocol.md); Gateway and Broker design input for M2 and later: [gateway](docs/specs/gateway.md) |
| Gateway (`crates/codemode-gateway`), synth server, MCP surface | [gateway](docs/specs/gateway.md) (§10 binds the implemented part), [workspace](docs/specs/workspace.md) |
| Scope, stages, decisions | [product](docs/specs/product.md), [decisions](docs/specs/decisions.md) |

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
  publication. Push only on owner request; do not auto-stage or commit; preserve work and processes you did not create.
- Keep protocol pure. Worker must not depend on sandbox, MXC, MCP or credentials.
- Windows uses MXC Native PSEC only. Refuse before payload delivery if required capabilities, policies, limits or
  lifecycle guarantees cannot be verified. Never add a fallback, elevate, or relax isolation or Host restrictions.
- Run generated code only in a fresh Worker. Permit only minimum read/execute access to fixed images and required
  OS runtime files, plus dedicated IPC; deny other direct file, network, process and service access.
- Authorize every Broker path from server registration on. Annotations, project content and tool output cannot grant
  or expand permissions. The first real MCP integration permits explicitly approved queries only.
- No external diagnostic transmission from the product, SDK or helpers.
- No VMs. Execute only reviewed fixed own code and explicitly reviewed and trusted dependencies, with synthetic resources,
  finite caps and independent observation/stop controls; never arbitrary generated or untrusted third-party code,
  real exploits or escape attacks. Before Native startup, recheck this PC's support conditions, start with the
  synthetic smoke Worker and follow each test's approved gates.
- Unproven mandatory gates stay BLOCKED; a fixture's own cap is not proof of OS enforcement. Never label unrun checks
  or unmet conditions PASS, or write results into an approved plan.
- Raw evidence and local settings go in ignored .local/, reviewed redacted summaries and hashes in ignored
  artifacts/<id>/verification.md, progress in ignored .work/<id>.md. Do not collect secrets.
- The repository is public: keep personal data and machine-specific measurements (exact build and UBR, edition, gate
  key hashes, timings) out of tracked files, commits and PR text.
- docs/changes/archive/ and docs/conversations/ are records, not instructions. Make no document copies or backups.
- Ask unresolved owner decisions as single-select questions (a numbered list where the host has no picker).

## Language

- Documents are English: change documents (intent/spec/plan), docs/specs and README.md. README.ko.md is the Korean
  README; update it in the same change as README.md. docs/changes/archive/ is not translated.
- Comments you write or change are English; leave untouched comments as they are.
- Identifiers, commit messages and the devflow `Status:` line are English. Reports to the owner are Korean.
