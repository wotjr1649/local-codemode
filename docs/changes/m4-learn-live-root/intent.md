# Intent: M4 Learn live root
Status: draft

## Problem

The one owner-authorized run of the archived [m4-learn-first-contact](../archive/m4-learn-first-contact/intent.md) driver was INCONCLUSIVE: a refused start with zero traffic. The Gateway exited with code 2 before the `initialize` reply, so no request left this PC. The cause, verified by a zero-network `doctor` (code facts at base `16d91e8`):

- The driver builds its isolated root under `target/gateway/test-roots/`. Every directory on the repository path inherits a broad write grant, and the settings-origin check refuses it: `Access::permits` (spawn.rs:157-181) is applied by `inspect` (spawn.rs:285-331) to every path component of the settings path (`Pinned::hold`, spawn.rs:387, the call at 447).
- A `doctor` run on an identical root under `target/gateway/test-roots/` reported `root_found` true and `settings_valid` false. The same settings bytes and layout in a private per-user directory, which is where the existing `PrivateRoot` fixture builds (tests/support/private_root.rs), reported `settings_valid` true and profile `h`.
- Nothing in the archived procedure rehearsed the start without traffic, and the driver discards the Gateway's stderr, so the cause had to be found afterwards.

## Outcome

After approval and Build, and still without any real call: the live driver builds its root inside `PrivateRoot` with the same layout; one shared root builder serves the ignored driver and one new normal test that runs `doctor --profile h` on that root, so the ordinary suite proves the start conditions with zero traffic; the executable-copy hash check and the removal of the run procedure are settled for a root that removes itself; and the new single live run has its own procedure and authorities, stated as differences from the archived ones.

## Affected users and systems

`crates/codemode-gateway/tests/learn_live.rs` only (the root part of the ignored driver, one shared builder, one normal test). Documents: this change, and under plan Q1 = 2 one sentence of [gateway §13.10](../../specs/gateway.md#1310-evidence-and-what-does-not-exist). No product source, dependency, vector, vector hash, core, protocol, Worker, sandbox, root lock, Host setting or Worker image changes, so no regate. In the later live step the service sees what the archived [F6](../archive/m4-learn-first-contact/spec.md) lists, unchanged.

## Constraints

- Every other rule of the archived first-contact [spec](../archive/m4-learn-first-contact/spec.md) stays: the marker check first, the messages, the waits, the printed outputs, one attempt, the archived Q1 = B limit (one `server/discover`, then the `tools/list` of the same Host request) and the rule L12 (no argument, environment variable or test helper selects the production connector). The one exception is the F3 sentence that the Learn settings exist only inside the authorized run (spec LR2, plan Q1).
- AGENTS.md boundaries stay. Build and test are offline with fixed synthetic inputs; the only network use is the later live step.
- No Host setting is read or changed, and the repository's own `.local/config` is neither read nor written.

## Decisions

Owner (2026-12-18): documents-only change for the smallest complete fix, as scoped in the task: (1) the driver root inside `PrivateRoot`, (2) one shared builder with one normal `doctor` test, (3) the hash check and removal for a self-removing root, (4) the procedure and authorities of the new single run. `tests/relay_exe.rs` has the same latent placement defect; the owner deferred it to the regate, so it is out of scope here.

## Open owner decisions

Q1 in the [plan](plan.md#open-owner-questions): whether the ordinary suite may write the Learn settings in its private fixture root.

## Acceptance criteria

- Every row of the [spec](spec.md) acceptance table passes with its own evidence; a row not run is NOT_RUN.
- The three Gateway commands exit 0, every `test result` line shows 0 failed, the ignored count equals the base count (the driver stays the one ignored live test) and the normal test count grows by exactly one.
- `git diff` of `crates/codemode-gateway/src` against the base is empty; the Build diff touches only `tests/learn_live.rs` (plus these documents).
- No live step has run: it is NOT_RUN until its own owner authority exists.

## Scope, exclusions, dependencies and permissions

In scope: items LR1 to LR5 of the [spec](spec.md).

Out of scope: `tests/relay_exe.rs`, any product code, the vectors and their hashes, any contract text except the §13.10 sentence under plan Q1 = 2, capturing the Gateway's stderr, any new dependency, a retry or second run, any `microsoft_docs_search` or `microsoft_docs_fetch` call, any Host setting change.

Needs separate owner authority: design approval; Build; approval of the changed driver's SHA-256 after its review; the new live run, which must name the exact messages; local commit; push. This change grants none of them.
