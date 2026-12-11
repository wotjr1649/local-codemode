# Intent: M2 follow-ups (deferred PR #8 issues, five-digit UBR and the December OS window)

## Problem

PR #8 (the second M2 change, merged as 135cf3b) shipped with four deferred known issues, recorded in its body and in the
progress record of the archived change ([archived spec](../archive/m2-run-code/spec.md)):

- **Finding 1:** doctor's `latch::relay_owner_state` does not validate the run-lock name suffix as a run ID, so a lock
  with a malformed suffix and otherwise valid fields can be reported `ended` instead of `unproven`. The lock still
  blocks and nothing is deleted automatically, but the owner recovery procedure reads that diagnostic.
- **L1:** the Gateway forwards a complete downstream `CallToolResult` to the core without checking it against the
  core's data contract (base64 `data` for image and audio, the parser's nesting cap). An incompatible reply fails the
  whole run as a relay violation instead of that call's `response_received` `UnsupportedFeature`, which archived spec
  R4 requires. It is unreachable with the fixed fixtures and synth, but becomes reachable as soon as M3 or M4 widens
  what a downstream server can return.
- **L2:** after the run lock is written and synced, `Sandbox::spawn` can refuse before any Worker exists (a Host
  cancel, relay EOF or preparation expiry recorded after the pre-lock stop check). The path returns cleanup `unknown`,
  so the lock stays although no Worker existed, and every later run is refused with `CleanupFailed` until owner
  recovery. It is reachable in the current synthetic scope; it fails closed but costs availability and owner effort.
- **L3:** the Gateway starts the core (and, already on main, synth) with the default Rust/Tokio spawn, which passes
  every inheritable handle of the Gateway (for example Host stdio pipe ends) to the child. The launcher's handle list
  keeps them out of the Worker, but the core and synth hold handles they never need.

Two external facts from the December window (primary sources: Microsoft's Windows release information and KB pages,
and the RustSec advisory database):

- The December security update and its out-of-band follow-up move the supported 26H2, 25H2 and 24H2 families to
  five-digit revisions (above 9999) in the security servicing channel. Installing them changes the OS part of the gate key, so the current row
  stops matching and a regate is needed. Whether every gate, doctor, regate and privacy path handles a five-digit UBR
  is unverified.
- RUSTSEC-2026-0543 marks `chrono` (all versions) unmaintained. It reaches the core lock only through `mxc-sdk`; it has
  no patched version and no exploitable vulnerability is claimed.

All other pins (Rust, rquickjs, rmcp, tokio, windows, windows-sys, serde_json, mxc-sdk) are already the latest stable
releases, so no dependency update is part of this change. The owner and the M3 stage are affected: M3 widens
registration and authorization, which makes L1 reachable and builds on the run-lock and spawn paths L2 and L3 touch.

## Outcome

- doctor keeps its three owner states and only tightens `ended`: a lock whose name suffix is not a valid run ID, whose
  ID differs from the line, or whose evidence fails is `unproven` (without consulting the lookup for a malformed
  suffix); a valid lock whose exact owner identity still runs is `live`; a valid lock whose owner identity is shown
  ended is `ended`.
- A complete downstream reply that the core's data contract cannot carry becomes that call's `response_received`
  `UnsupportedFeature` at the Gateway, before it is relayed; the run continues as for any other per-call error.
- A spawn refusal that is proven to happen before any Worker could exist does not leave a run lock (or removes the one
  just written), while every path where a Worker may have existed keeps the lock exactly as today.
- The core and synth children inherit no Gateway handle other than the standard handles the Gateway gives them.
- Repository tooling and lasting docs supervise long commands with `tether` instead of `jobrun`, with the timeout,
  stop and exit-status handling each caller relies on shown to hold under `tether`.
- Every product and tooling path that reads, stores, compares or prints the OS revision handles a five-digit UBR, shown
  by tests.
- The chrono advisory has a recorded disposition, and the cargo deny result for it stays visible.
- After the owner installs the December OS update, one regate on the final Release candidate yields a new gate row; the
  Native G checks the spec names pass on that row.

## Affected users and systems

- Core: `codemode-cli` (latch and doctor for finding 1; relay and run_code for L2), possibly `codemode-sandbox` (only if
  L2 needs a seam at the spawn boundary). The CLI image hash changes; the Worker image changes only if the spec finds it
  must.
- Gateway workspace: `run.rs` (L1 validation before relay), the core and synth spawn paths (L3), their tests and vectors
  if a relay vector changes.
- Tooling: `scripts/regate.ps1` and any helper that handles the revision, where the five-digit check finds a
  defect; `scripts/regate.ps1` and the `host-nested` and `elevated-host` fixtures, which start `jobrun` today; the public-text privacy check, which today has no build or revision rule (the spec decides whether to extend
  `scripts/privacy-check.ps1` or add a separate named scan).
- Contracts: [gateway §11](../../specs/gateway.md) (L1, L2, L3 wording, including its run-lock rule),
  [native-gate](../../specs/native-gate.md) (its run-lock deletion rule, which today allows deletion only after a
  verified cleanup: the spec settles whether proven non-creation is a verified verdict or a narrowly named exception,
  and keeps both contracts consistent; any five-digit change), [decisions](../../specs/decisions.md) for the chrono disposition, [conformance](../../specs/conformance.md),
  [regate](../../specs/regate.md) and [workspace](../../specs/workspace.md) for the supervisor change, both READMEs
  (their recovery step names `jobrun --list`, and their status lines if they change).
- Local state: the owner's OS update; the gate acceptance table gets a new row through the owner-approved regate; the
  current row stops matching.

## Constraints

- [AGENTS.md](../../../AGENTS.md) Boundaries hold unchanged: fixed fixtures and synthetic tools only, no real MCP, no
  VMs, MXC Native PSEC only, no fallback, elevation or relaxed isolation, protocol stays pure, the Worker gains no
  dependency.
- Fail closed stays the rule: a fix may remove a lock only where it is proven that no Worker could exist; anything
  uncertain keeps the lock. No automatic deletion of existing locks or records.
- No dependency version change; both Cargo.lock files stay as they are unless the spec shows a fix needs otherwise and
  the owner approves it.
- The regate follows [regate](../../specs/regate.md) on the final candidate only, with every owner step; no row is edited
  by hand or keyed without UBR.
- Public text holds no machine data (exact build and UBR of this PC, edition, key hashes, timings). A public release
  number equal to this PC's exact build and UBR pair counts as machine data.

## Decisions

- Owner (UI, 2026-12-12): do this maintenance change with one regate before M3; scope is finding 1, L1, L2, L3, the
  five-digit UBR check, the chrono disposition and the December OS window. Reason: clear known debt and the OS window
  in one regate before M3 widens inputs.
- Owner (UI, 2026-12-12, at the PR #8 merge): L1–L3 and finding 1 are deferred to this change and disclosed in PR #8.
- Owner (UI, 2026-12-12): the owner installs the December OS update (with its out-of-band follow-up) after the code
  tasks and before the regate, so the single regate runs on the new OS key; until then the current row stays valid.
- Owner (UI, 2026-12-12): chrono is recorded as an accepted maintenance warning owned upstream by mxc-sdk (no fork, no
  replacement in this change), with a recheck in each monthly window; a patched or replacement release upstream reopens
  it. Reason: no patched version exists and no vulnerability is claimed.
- Owner (UI, 2026-12-12, after the design audit): L3 is fixed for both Gateway children (core and synth) with an
  explicit per-child handle list (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), as the launcher does, not by clearing the
  inherit flag on the Gateway's own handles. Reason: a sweep cannot prove it saw every inheritable handle while other
  threads open and close handles.
- Owner (UI, 2026-12-12, after the design audit): the public-text check rejects every occurrence of this PC's exact
  build and UBR pair, even where it is quoted as a public release number; other release numbers stay permitted.
  Reason: it matches the AGENTS.md public-text rule and needs no allowlist.
- Owner (UI, 2026-12-12, after the design audit): the repository's own supervisor changes from `jobrun` to `tether`
  in this change (scripts, fixtures, lasting docs and READMEs), following the updated global guidance. Records in
  docs/changes/archive/ and docs/conversations/ stay as they are.
- Proposed: the maint-2026-12 follow-up nits and the n08 robustness item stay out of scope.

## Open questions

None

## Acceptance criteria

- Finding 1: a unit test plants a relay lock whose suffix is not a valid run ID with otherwise valid fields and an ended
  lookup; doctor reports `unproven` and the lookup is not consulted (fails before the fix, passes after). The existing
  live, ended, lookup-error and no-deletion tests still pass.
- L1: Gateway tests send a complete downstream reply with non-base64 image data and one nested past the core's cap; each
  call ends `response_received` `UnsupportedFeature`, the run continues to its fixture result, and no relay violation is
  recorded (fail before, pass after).
- L2: scripted-seam tests stop the run after the pre-lock stop check, during or right after the synced lock write, and
  before backend entry, for each pre-Worker refusal cause; the backend spawn count is 0 and no lock remains. A paired
  negative test makes the backend spawn attempt return an error after possible partial creation, alone and together
  with a cancel, EOF or expiry; its run lock stays and a later run is refused with `CleanupFailed`. Uncertain cleanup
  and a failed lock deletion still keep the lock (existing tests pass). Non-entry is proven by the seam, never
  inferred from an error stage or cause.
- L3: a test shows the core and synth children receive only their standard handles (an inheritable handle created by the
  test is not present in the child); the Worker handle-list checks still pass.
- Five-digit UBR: tests parse, match and print a gate key and doctor output with a revision of at least 10000, and the
  regate script's key handling round-trips it (its self-test today uses a one-digit revision). The public-text check
  the spec names rejects a synthetic complete build marker with a five-digit revision without printing it, accepts
  permitted public text (public release numbers other than this PC's exact pair, synthetic test values), and covers both the index and the tracked
  working tree; no value of this PC goes into a tracked fixture. A final public-text review of the change passes.
- Supervisor: no tracked file outside docs/changes/archive/ and docs/conversations/ names `jobrun` as a command to
  run; the regate script's self-test and the regate run use `tether`, and each caller that reads a supervisor exit
  status or stops a supervised run is shown to handle `tether`'s codes and stop behaviour.
- chrono: the disposition is recorded in decisions; cargo deny output for it is shown, not hidden.
- Both workspaces: the AGENTS.md fmt, clippy and test commands exit 0; linkcheck, doc-tokens and privacy-check pass.
- Regate: every mandatory step PASS in order on the final candidate after the OS update, independent review, owner row
  approval, apply, doctor Ready with `row_matched`.
- Native: the Native G tests the spec names pass on the new row.

## Scope, exclusions, dependencies and permissions

- In scope: the items above, their contracts and tests, and the regate.
- Out of scope: M3 work, dependency updates, new fixtures or a wider execution scope, the maint-2026-12 nits, n08
  robustness, legacy cleanup, Host smoke (unless the spec shows the Host-facing result changes).
- Depends on: the owner's OS update; the pinned toolchain and crates as they are; `tether` installed on this PC.
- Needs the owner's authority: approving this intent and the spec and plan, installing the OS update, every regate owner
  step and the row approval, each Native run, every commit, push and the merge.
