# Plan: A lighter check before a Worker starts
Status: draft

## Goal

Run the probe of [spec R2](spec.md#r2-probe-first) first, then make the change of the [spec](spec.md), measure it and supply the regression evidence, each step on its own approval after the Codex main measurement ends.

## Files and order

1. Probe code, statically reviewed before any build:
   - `crates/codemode-sandbox/src/windows/policy.rs`: in `subtree_dacl_scan_until` each root is listed once; a direct subfolder goes to a new folder list of `SubtreeScan` (its `readonlyN\name` path and one record line) and nothing below it is listed or read; the root and its files are read and recorded as now. `list_tree` is told whether to go down, so `subtree_scan_dir` (the `file-canary` `ro` check) stays recursive. `deny_list` adds the folder list. A constant `LISTED_FOLDER_ENTRY` (`readonly2\listed-folder`), which `file_canary_deny_list` puts before `LISTED_HARDLINK_ENTRY`. The protected-canary maker takes its path, so it makes both protected canaries.
   - `crates/codemode-protocol/src/lib.rs`: `FILE_CANARIES` gains `(r"ro\listed-folder\d1\canary.txt", false)`: the flag says whether a read is an allowed control, and this canary is denied, like `ro\listed-deny.txt`. The Worker's fixture code does not change: it walks that list, and `canary.txt` is already in `TARGET_NAMES`.
   - `crates/codemode-cli/src/conformance.rs`: `variant()` also returns `Protected` for the new path, so the new canary gets the protected DACL; `canary_variants_point_only_at_this_runs_plain_canaries` accepts a protected canary either reopened at depth 3 (flag `true`, `ro\sub\protected.txt`) or deny-listed at depth 4 (flag `false`, the new one); the verdict of spec R5; one more alias base. `FILE_TARGETS_MAX` (64) is raised only if the target count needs it.
   - Expected size: about 50–80 changed code lines.
2. Probe run (owner approval; commands below). Go, end, stop or blocked by spec R2. End: revert step 1, keep today's rule, record the result. Stop: spec R4; the owner decides on a trace.
3. The unit tests of spec R7, with the changed variant test of step 1; the comments they touch in English.
4. Docs in the same change: native-gate §5 and §9, conformance §3 and §4, decisions ([spec](spec.md#contracts-changed)).
5. Local checks (below).
6. Measurement (owner approval) on the final C-05 build, spec R1 (command below).
7. Native regression (owner approval): the C-09 regression set on the candidate, one case at a time in the conformance §3 order with the residue snapshots and stop rules; or the release's full conformance when the release follows directly.
8. Release (its own change and approval): conformance §10 as it reads when the release runs. [Spec R7](spec.md#r7-tests-conformance-and-owner-steps) states only what this change touches; the release change judges B-05 and the evidence of the whole version.

## Git

Base `origin/main` at `f47a8ba`, branch `feat/lighter-start`, in a separate local worktree. Planned merge order: short-tool-text, then this change, then the first PR of marketplace-listing, all before the version commit A; this branch is rebased on `main` before its PR and needs nothing from the other two. No commit, push or approval record without the owner.

## Inputs and conditions

- The Codex main measurement has ended and `tether --list` shows none of its processes.
- A non-elevated pwsh 7 at the worktree root; the PC's support rechecked with C-08 ([native-gate §2](../../../specs/native-gate.md#2-support-and-refusal)); no `cleanup-uncertain` lock in either root.
- The v0.5.0 published `codemode.exe` and `codemode-worker.exe` with their `SHA256SUMS` (the copies kept for perf-effect-proof; never the real install or state).
- Two throwaway roots under `.local\lighter-start\`: `B` (v0.5.0) and `C` (the candidate), each with `bin\codemode.exe`, `bin\codemode-worker.exe` and the synthetic `mock-broker.json` of C-17 (only `mock/echo`); paths without spaces.
- Manifests (conformance §4, version 2) with each root's two image hashes and the receivers and caps of the v0.5.0 release run, statically reviewed; the echo fixture's SHA-256 recorded (run-code §6).
- `.local\lighter-start\measure.ps1` as below, statically reviewed before it runs. It starts only the two roots' `codemode.exe` with fixed arguments and writes only under `-Out`.

```powershell
param([Parameter(Mandatory)][string]$Base, [Parameter(Mandatory)][string]$Cand, [Parameter(Mandatory)][string]$Out, [int]$N = 30)
$ErrorActionPreference = 'Stop'
$echo = (Resolve-Path 'crates/codemode-cli/tests/fixtures/run-code/echo.js').Path
New-Item -ItemType Directory -Force $Out | Out-Null
function Once([string]$root, [string[]]$arguments, [string]$file) {
    $p = Start-Process -FilePath (Join-Path $root 'bin\codemode.exe') -ArgumentList $arguments -NoNewWindow -PassThru -RedirectStandardOutput $file
    $null = $p.Handle
    if (-not $p.WaitForExit(60000)) { $p.Kill($true); throw "over 60 s: $file" }
    [ordered]@{ exit = $p.ExitCode; wallMs = ($p.ExitTime - $p.StartTime).TotalMilliseconds; cpuMs = ($p.UserProcessorTime + $p.PrivilegedProcessorTime).TotalMilliseconds }
}
foreach ($i in 1..$N) {
    $order = if ($i % 2) { 'B', 'C' } else { 'C', 'B' }
    foreach ($side in $order) {
        $root = if ($side -eq 'B') { $Base } else { $Cand }
        $doctor = Once $root @('doctor', '--json') (Join-Path $Out "doctor-$side-$i.json")
        $run = Once $root @('run-code', '--code', $echo) (Join-Path $Out "run-$side-$i.json")
        [ordered]@{ i = $i; side = $side; doctor = $doctor; run = $run } | ConvertTo-Json -Compress | Add-Content -Encoding utf8NoBOM (Join-Path $Out 'rows.jsonl')
        if ($doctor.exit -ne 0 -or $run.exit -ne 0) { throw "stopped at round $i, side $side" }
    }
}
```

## Probe commands (step 2)

```powershell
$p = '.local\lighter-start'
$snap = 'crates/codemode-cli/tests/fixtures/residue-snapshot.ps1'
# One snapshot per root (-StateRoot is required, the -Out folder must exist and the file must be new) and one comparison
# per root; either stops at the first error or difference (exit 1 or 2).
function Snap([string]$dir, [string]$name) { foreach ($r in 'B', 'C') { pwsh -NoProfile -File $snap -Out "$dir\$name-$r.json" -StateRoot "$p\$r"; if ($LASTEXITCODE -ne 0) { throw "snapshot $name $r" } } }
function Same([string]$dir, [string]$a, [string]$b) { foreach ($r in 'B', 'C') { pwsh -NoProfile -File $snap -Compare "$dir\$a-$r.json" "$dir\$b-$r.json"; if ($LASTEXITCODE -ne 0) { throw "residue from $a to $b in $r" } } }
New-Item -ItemType Directory -Force "$p\probe" | Out-Null
# C-05: build, hash, delete the two outputs, build again; the hashes must be equal before any Native run.
tether --timeout 900 -- cargo +1.100.1 build --locked --release --target x86_64-pc-windows-msvc -p codemode-cli -p codemode-worker
Get-FileHash -Algorithm SHA256 target\x86_64-pc-windows-msvc\release\codemode.exe, target\x86_64-pc-windows-msvc\release\codemode-worker.exe
# Stage the two roots as in "Inputs and conditions", then: C-08 and C-17 echo on both sides, 5 rounds.
Snap "$p\probe" s0
tether --timeout 300 -- pwsh -NoProfile -File "$p\measure.ps1" -Base "$p\B" -Cand "$p\C" -Out "$p\probe\m" -N 5
Snap "$p\probe" s1; Same "$p\probe" s0 s1
# C-09 on the candidate, smoke first; a snapshot and a comparison after each case.
tether --timeout 60 -- "$p\C\bin\codemode.exe" conformance --case smoke --manifest "$p\manifest-C.json"
Snap "$p\probe" s2; Same "$p\probe" s1 s2
tether --timeout 60 -- "$p\C\bin\codemode.exe" conformance --case file-canary --manifest "$p\manifest-C.json"
Snap "$p\probe" s3; Same "$p\probe" s2 s3
# Only when a candidate case failed: the same case once on B with manifest-B.json, to tell the rule from the PC state.
tether --list
```

Read only the fields the go rule needs: from the `doctor` files `verdict` and `denyScan` (`ok`, `entries`, `denied`, `reparse`, `took_ms`); from `rows.jsonl` exit codes, wall and CPU; from the case reports the verdicts, the new canary's and its controls' results and the alias rows. No report is printed whole, and SIDs and personal paths are masked before any output.

## Measurement command (step 6)

```powershell
# $p, $snap, Snap and Same as in the probe commands.
New-Item -ItemType Directory -Force "$p\measure-snap" | Out-Null
Snap "$p\measure-snap" s0
tether --timeout 1200 -- pwsh -NoProfile -File "$p\measure.ps1" -Base "$p\B" -Cand "$p\C" -Out "$p\measure" -N 30
Snap "$p\measure-snap" s1; Same "$p\measure-snap" s0 s1
tether --list
```

About 3 minutes are expected (60 doctors and 60 runs); the cap is about twice the upper estimate. The summary gives per side p50 and p95 by nearest rank and the paired difference per round, for core CPU and wall time of `run-code`, `doctor` CPU, `took_ms`, `entries` and `denied` (spec R1).

## Local checks (step 5)

```text
tether --timeout 600 -- cargo fmt --all -- --check
tether --timeout 1800 -- cargo clippy --locked --workspace --all-targets -- -D warnings
tether --timeout 3600 -- cargo test --locked --workspace --no-fail-fast
```

fmt prints nothing; clippy ends with "Finished" and no warning; every "test result" line shows 0 failed, the new tests included, and Native conformance tests stay ignored. Then the conformance §2 Rerun list (C-02 to C-07, C-10 to C-13, C-16, C-18, C-20), with C-05 built twice at equal hashes. The Gateway workspace does not change. Documents: `git diff --check` and `pwsh -NoProfile -File scripts/privacy-check.ps1`.

## CI

There is no CI on a pull request: `.github/workflows` holds only `release.yml`, started by `workflow_dispatch`. The local checks above are the gate.

## Risks

- P1 or P2 of spec R2 may fail. The probe runs before any other code, and the change then ends or stops for the owner.
- A Worker path that no test covers may read a file below a subfolder; it fails closed for that path. The Host smoke of each release and user reports find it, and spec R4 handles it.
- The environment half of the saving is unproven; the numbers may show only the scan half.
- Other PCs have other System32 contents; the rule is the same, the counts differ.
- Undo: revert the change. A release that already shipped it needs a new release.

## Dependencies

The end of the Codex main measurement; the owner's approvals for steps 2, 6, 7 and 8.

## Evidence links

- Raw evidence: `.local/lighter-start/`
- Redacted summary: `artifacts/lighter-start/verification.md`
- Progress: `.work/lighter-start.md`

## Decided

The owner decided on 2026-12-24 (UI) to reduce the check of the system folder first, measure again, and only then decide on starting a Worker ahead of the first call. Design choices made here, open to the owner's review: one rule for both reopened roots (spec R3), the measurement through `doctor` and `run-code` (spec R1), and the reading of D-20 and D-23 (spec R7).

## Rejected alternatives

- Denying only the folders with many unreadable entries: a smaller saving, most reads stay.
- Skipping known folders by name while scanning the rest recursively: a list to keep and a guess about each PC.
- perf-effect-proof's `Latency` mode: it keys its sides by the Gateway's version, which both sides share here.
- A new conformance case: the harness is frozen; a `file-canary` sub-item suffices.
- Spec R8: a cache, prestart, build profiles, the per-entry cost and the reader count.

Results go to the PR body or the report, never here.
