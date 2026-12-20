# Intent: Plugin redesign (installed Gateway with Host plugins)
Status: draft

## Problem

The owner's goal (2026-12-18): distributed through a marketplace as Host plugins for Claude Code and Codex, local-codemode must run in any repository or workspace without defects or refusals. The current product is built to run only from its own development clone and for a narrow verification scope. Each item below was checked in the code:

1. **Root layout.** The Gateway derives its root from its own path (`<root>\target\gateway\x86_64-pc-windows-msvc\(release|debug)\`) and requires `Cargo.toml` and `.local` there (`root.rs` `root_from_exe`). An install or plugin directory has neither, so the start is refused.
2. **State under `<root>\.local`.** Gateway settings and records, core run directories, launcher diagnostics and the gate table all live there, and a plugin directory changes on every update.
3. **Account-based proofs.** The settings-origin proof ([gateway §12.2](../../specs/gateway.md#122-settings-origin-and-format-selection)) and the v2 image proof (§12.8) refuse any path that another local account could modify. A clone under a directory that inherits a broad write grant (common on non-system volumes) can never start; the first Learn contact was refused this way.
4. **Missing settings.** A missing settings file refuses the start.
5. **Exact gate rows.** G mode needs a gate-table row that matches the OS build, including its monthly revision, and the image hashes on every run ([D-4](../../specs/decisions.md#d-4), [D-12](../../specs/decisions.md#d-12)). Most user PCs have no row.
6. **Fixed fixtures.** `run_code` runs reviewed fixed fixtures only ([D-14](../../specs/decisions.md#d-14)).
7. **Closed downstream set.** Downstream servers are the compiled synth catalog and four exact Learn calls ([D-16](../../specs/decisions.md#d-16)). Users cannot register servers.
8. **No distribution.** There is no prebuilt release, installer or Host plugin.

Also, `doctor` reports `settings_valid` as a boolean only and drops the refusal category, so a refused start had to be diagnosed by comparing roots.

## Outcome

When all phases have landed, an installed build in `%LOCALAPPDATA%\local-codemode\bin`, started by a Host plugin, runs in any repository or workspace:
- It starts with built-in defaults when no settings file exists and states the exact reason when the file is invalid.
- On a Windows build that MXC supports, it runs model-generated code in a fresh MXC-isolated Worker.
- It uses the MCP servers the user registered globally or for the current repository.

This change (P0) records the decisions, marks the decisions they supersede and amends AGENTS.md. It changes no code. Each later phase is its own change with its own spec, plan and approval. Until a phase lands, the current contracts and code stay binding.

## Affected users and systems

Over all phases: the Gateway (`crates/codemode-gateway`), the core CLI and sandbox (`codemode-cli`, `codemode-sandbox`), the relay fixtures, settings, records, `docs/specs`, AGENTS.md, both READMEs, `scripts/regate.ps1` and the tests. P0 touches this folder, `docs/specs/decisions.md` and AGENTS.md.

## Constraints

Threat model: other local accounts are out of scope. Untrusted repositories, MCP servers, tool output and model-generated code are in scope. These properties are not account-related and stay in every phase:
- MXC Native PSEC only, with no fallback and no elevation. A run whose sandbox cannot be established, or whose Ready observations fail (the Job set, the Worker-only Job, the token, the image-load mitigations, the Job limits), is refused before any payload. An elevated Host is demoted.
- Every drive root is denied per run and only the required paths are reopened read-only ([D-2](../../specs/decisions.md#d-2)). The app-package write check on reopened paths and run directories stays. Settings and records in the install root are never reopened to the Worker.
- A fresh Worker per run, one per session, with no reuse or retry. Restricted JS ([D-8](../../specs/decisions.md#d-8)) and the P0 caps.
- Job kill-on-close and no breakaway for every child, registered stdio servers included.
- One decision function for every Broker path, with denial first. Repository files, MCP output and annotations never register servers or grant permissions (R-08); a repository key only selects entries the user registered.
- Credentials stay in the Gateway. Secrets are referenced by environment-variable name and are never printed, logged or recorded.
- No diagnostic transmission from the product, SDK or helpers. `serve` has no download or update code. The empty MXC telemetry component path is checked on the release bytes.
- Strict parsing and the 64 KiB settings cap. No silent truncation, unknown effect states are preserved, and nothing is retried automatically.
- An unrun check is never PASS.

## Decisions

Owner decisions of 2026-12-18, asked one by one and reviewed by the independent reviewer before this record.

| # | Decision | Reason |
|---|---|---|
| 1 | Binaries (Gateway, core CLI, Worker) are installed in `%LOCALAPPDATA%\local-codemode\bin`. The Gateway uses its own executable directory as the install directory, with no marker files. | The owner's membaton layout; a machine-local per-user location. |
| 2 | State (settings, records, run directories) lives in the install root, the parent of `bin` (`%LOCALAPPDATA%\local-codemode`), for the Gateway and the core. The root is computed from the executable's own path; an executable outside a `bin` directory uses its own directory. Amended by the owner on 2026-12-18 in the P1 design (P-5); first chosen: `~/.local-codemode`. | No profile lookup, environment variable, `unsafe` call or test hook at run time; tests isolate by placing the executables in their own root; kept across updates, not roamed, removed with one folder. |
| 3 | Every account-based check is removed: the settings-origin proof of gateway §12.2 and the v2 image proof of §12.8. Kept: the size cap, strict parsing, R-08 and the Worker's app-package write check. | Other local accounts are out of the threat model. |
| 4 | `setup` writes a default settings file. A missing file means built-in defaults. An invalid file refuses the start and states the exact reason on stderr and in `doctor`, never a secret value. | No refusal without a reason; silently ignoring an invalid file would hide missing servers. |
| 5 | OS support is checked only by `setup`, `update` and `doctor`: "Windows 11 24H2 or later" as the readable precheck, and the MXC runtime probe (PSEC and deny-path support) as the decision; the MXC build table only words the "install the latest cumulative update" hint (amended by the owner on 2026-12-18, applied in P5; first chosen: the MXC minimum OS build). There is no OS key, image hash or gate-table match at run time, and the gate table and per-key regate are removed. A run whose sandbox setup or Ready observation fails stops before payload. Full conformance runs on the development PC on the release bytes of each release. | MXC states its supported builds; the per-run sandbox checks are cheap and stay; exact rows would refuse most PCs. |
| 6 | `run_code` runs model-generated code, only inside restricted JS, the MXC Worker and the caps. Automated tests on the development PC keep fixtures and synthetic tools; generated code runs on this PC only in an owner-authorized Host smoke or use. | The product is not usable with fixtures only. |
| 7 | Downstream MCP servers are registered in user settings, globally (every repository) or per repository path (that repository only). Repository files are never read. Transports: stdio (command, args, env) and HTTP (URL, headers that name environment variables for secrets). Each server may list its allowed tools: an omitted list allows every tool the server lists, `[]` allows none. Registration is the grant; `tools/list` only enumerates. | Similar scopes to the Hosts' user and per-project settings, without reading repository content. |
| 8 | Distribution as membaton: a GitHub Release with the executables, SHA-256 sums, `install.ps1` and build-provenance attestation, and the commands `setup`, `update`, `uninstall` and `doctor`. Host plugins from the owner's marketplace point at the installed executable; plugin installation is designed separately. | A known working pattern; users need no Rust toolchain. |
| 9 | Mode and Host: the plugin passes the fixed argument `serve --host claude-code\|codex`. `settings.json` holds the default `mode` (initially G) and per-Host overrides (`hosts.<host>.mode`). Without `--host` the default applies. `doctor` shows the effective mode per Host. A `clientInfo` mismatch is reported, not refused. Profiles are removed. | The plugin file is per Host; `clientInfo` names are undocumented and vary. |
| 10 | Run lock: a relay run lock (`cleanup-uncertain.relay-<RUN_ID>`, which records its owner's process ID and creation time) is judged by that process. Live: other runs proceed. Ended: released automatically once the existing orphan cleanup of its run directory succeeds, since kill-on-close leaves no process; otherwise it counts as unproven. Unproven: runs are refused and `doctor` reports it. The main `cleanup-uncertain` lock, the close locks and the controller locks keep their rules; the P2 spec decides how a main-lock entry stops blocking every repository. | One stale run lock must not block every repository. |
| 11 | The reviewer's remaining recommendations are adopted. A set nested Host Code Mode variable gives a warning, not a refusal. Settings schema version 3, with no migration: old files are neither read nor deleted. An invalid file refuses as a whole. The `run-fixed` grant is removed, so G works with no servers. Multi-server budgets, the stdio launch contract, the HTTP scope and the repository key are fixed in the P4 spec. H stays an optional mode. The newest 100 records are kept. `update` stages `bin.new` and swaps when no process uses the binaries, otherwise it names the sessions to close. `uninstall` removes data only with `--purge`. Synth is not shipped; tests register it as an ordinary stdio server. | Reviewed defaults; the details belong to each phase spec. |
| 12 | The earlier first-live-call Learn change is folded into P4: Learn becomes a registered HTTP server, and the audit defects D4–D6 are fixed there. The approved doctor refusal-category change is folded into P1. | One general path instead of special cases. |

Superseded as the phases land: [D-3](../../specs/decisions.md#d-3) (the non-writable image directory), [D-4](../../specs/decisions.md#d-4), [D-11](../../specs/decisions.md#d-11) (the gate-row requirement), [D-12](../../specs/decisions.md#d-12) (the key rule, the regate procedure and off-cycle regates), [D-13](../../specs/decisions.md#d-13) (item 3, profiles), [D-14](../../specs/decisions.md#d-14) (the fixed-fixture scope and its regate items), [D-15](../../specs/decisions.md#d-15) (its regate link) and [D-16](../../specs/decisions.md#d-16). The per-run Ready observation of [D-1](../../specs/decisions.md#d-1) and the standard-account verification of [D-6](../../specs/decisions.md#d-6) stay.

## Phases

A phase lands when its change is merged to main after its acceptance criteria hold.

| Phase | Content | Must hold when it lands |
|---|---|---|
| P0 | This record, [D-17](../../specs/decisions.md#d-17), the supersession notes and the AGENTS.md amendment. | No code changes. |
| P1 | The Gateway starts from an install directory: the install directory is the executable directory; state in the install root (tests use their own root); settings v3 with `--host` and the default mode; a missing file gives defaults and an invalid file the exact reason; the account proofs are removed; `doctor` reports `root_error` and `settings_error` (closed names). Gateway workspace only. Until P4 the loader also accepts versions 1 and 2 for synthetic tests only, with `--profile` kept for them. | `serve` and `doctor` work from a directory without `Cargo.toml` or `.local`. G `run_code` ends with an explicit error until P2. |
| P2 | Core and sandbox: install and state directories instead of the repository root; the gate table and per-run row matching removed; the deny list computed per run; OS support checked by `doctor`; the liveness-based run lock. | Native verification of the sandbox on this PC before the phase closes. |
| P3 | Model-generated code: the relay fixture list and the `run-fixed` grant are removed; fixtures stay as test inputs. | An owner-authorized Host smoke. |
| P4 | The settings v3 registry: global and per-repository servers, stdio and HTTP, several servers, the repository key (Claude Code `CLAUDE_PROJECT_DIR`; the Codex mechanism measured; unknown means global only); Learn as a registered HTTP server; D4–D6; the v1 and v2 parsers and the compiled Learn origin removed. | Learn reached through the general path in an owner-authorized run. |
| P5 | Distribution: `setup`, `update`, `uninstall`, `doctor`, `install.ps1`, the release workflow and attestation, and conformance on the release bytes. Host plugins are designed separately. | A release only on owner request. |

## Restated items absorbed from earlier work

These existed only in ignored notes. They bind through this intent until their phase spec restates them.
- **doctor refusal category (P1):** `doctor` adds the closed string fields `root_error` and `settings_error`, each `null` or the start-error name, and `settings_detail`, the same exact reason as the stderr line (never a value). The booleans stay.
- **Volume-root idea:** obsolete. No account proof remains, and the per-run deny list of P2 replaces the list taken from the gate row.
- **D4 (P4):** on a non-200 status the error body is read with close-delimited framing and any media type (the `remote.rs` error-status path). A close-delimited error body must be a violation; any media type is accepted, and only an `application/json` body is parsed as JSON-RPC. An over-cap body gives a limit error where the approved spec said violation.
- **D5 (P4):** `Wire::crlf_line` returns a line longer than its cap when the terminator was already buffered. It must refuse it.
- **D6 (P4):** `remote_lost` adds a second waiter to a `Notify` that the trip sites signal with `notify_one`. The redundant `wait_tripped` arm is removed.

## Open questions

None for the owner now. P4 measures whether `CLAUDE_PROJECT_DIR` reaches MCP stdio children and how Codex exposes the project directory.

## Acceptance criteria

P0:
- [D-17](../../specs/decisions.md#d-17) records decisions 1–12, and D-3, D-4, D-11, D-12, D-13, D-14, D-15 and D-16 each carry a note that they are superseded as the named phase lands and stay binding until then.
- AGENTS.md states the target, the phase rule, the threat model, the install and state locations with the test-home rule, and the registration rule, and it weakens none of the properties listed under Constraints, which bind through this intent.
- The pre-commit privacy hook passes, and no machine-specific measurement or personal path is in the change.

Each later phase states its own criteria in its spec; the column "Must hold when it lands" is the minimum.

## Scope, exclusions, dependencies and permissions

- In scope for P0: documents only. No code, Host settings, network, release or publication.
- At closing, the D-17 contract link becomes a commit permalink, as for the other entries.
- Out of scope for the redesign: Host plugin installation (designed separately), OAuth and operating systems other than Windows.
- Permissions: the owner asked for this record and the AGENTS.md amendment (2026-12-18). Commit on `design/plugin-redesign` after review; push, PR, release and marketplace publication only on owner request. Generated code runs on this PC only after P3 lands and only in a run the owner authorizes.
