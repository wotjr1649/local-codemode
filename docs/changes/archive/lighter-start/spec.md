# Spec: A lighter check before a Worker starts
Status: draft

## Goal

Make the check before every Worker read about a fifth of what it reads now and hand Windows a much shorter deny list, without weakening the isolation, and measure the effect before the owner decides on starting a Worker ahead of the first call ([intent](intent.md)).

## Rules

### R1. Goal in numbers

Measured before (v0.5.0) and after (the candidate) on the development PC in one session, without a model, a Host or a Gateway:

| Metric | Read from | Earlier records (other conditions) | Expected after (estimate) |
|---|---|---|---|
| Core CPU per first run | user + kernel CPU of the core process of one C-17 `run-code` `echo` | the scan alone about 1.2 s on a quiet PC, the core median about 2.3 s per session while a model ran | about 0.8–1.0 s less on a quiet PC (after: about a third of before or less), more on a busy one |
| First wait | wall time (process start to exit) of the same `run-code` `echo` | first `run_code` through the Gateway: median about 1.8 s while a model ran, about 1.1 s in a quiet stretch | about 0.25–0.6 s shorter: the scan half about 0.2–0.3 s on a quiet PC (more on a busy one), the environment half 0–0.3 s (unproven) |
| Deny-list size | `doctor` `denyScan.denied` (C-08) | about 500 | about 190: about 180 subfolders plus the denied files directly in the roots |
| Entries read and scan time | `doctor` `denyScan.entries` and `took_ms`; `doctor` process CPU | about 22 000 entries; about 0.3–0.4 s on a quiet PC | about 4 500 entries, of which only the files have their DACLs read; about 0.1 s |

- Method: two throwaway roots under `.local/` in one pwsh session, `B` with the v0.5.0 published `codemode.exe` and `codemode-worker.exe` (hashes equal to v0.5.0's `SHA256SUMS`) and `C` with the candidate's C-05 outputs, each with the synthetic `mock-broker.json` of C-17. 30 rounds, the side order alternating per round; in each round each side runs the core `doctor --json` (C-08) and then `run-code --code` with the `echo` fixture (C-17), each as its own process, and records exit code, wall time and the process's own CPU. Report p50 and p95 by nearest rank (the 15th and the 29th of 30, as perf-effect-proof S8.1) per side and of the paired difference per round. Stop at the first unexpected exit code; a stopped run reports what it has.
- The `run-code` path runs the same probe, scan, creation and Ready as the relay's first run; the Gateway's own share of the first wait was under 0.1 s in the main measurement. perf-effect-proof's `Latency` mode is not used here: it keys its two sides by the Gateway's version, and the candidate's Gateway would be v0.5.0's.
- The expected values are estimates. They assume the same cost per entry as now and, for the environment half, that Windows spends about 1 ms per denied path ([microsoft/mxc#1468](https://github.com/microsoft/mxc/issues/1468), an external user report, not measured here). The earlier records come from other sessions and conditions and are not compared with the new numbers.
- No pass threshold: the numbers are reported beside the estimates and the owner decides on starting a Worker ahead of the first call from them. The per-entry step of R8 is considered only if the core's CPU per first run is still mostly the scan.

### R2. Probe first

Two premises are not proven, so the first step of the plan, before any other code, is a probe on the existing conformance path:

- (P1) A deny of a folder whose parent is reopened readonly holds for everything below it. The pinned MXC documentation (`d666552`, `docs/schema.md`, "Overlapping paths for Windows BaseContainer") covers a denied parent under a broader readwrite grant only: "A sibling without that child grant remains denied, even when the denied parent is beneath a broader readwrite grant." `docs/backends/process-container/filesystem.md` says that an applicable explicit `deniedPaths` rule takes precedence over access supplied by ALL APPLICATION PACKAGES. Nothing documents a deny under a readonly grant. Today's list already denies whole folders, but no case shows that this holds below them.
- (P2) The Worker reads nothing below a direct subfolder of System32 on its tested paths. Its static imports are OS DLLs directly in System32 ([native-gate §5](../../../specs/native-gate.md#5-native-isolation-policy) Runtime), and its image directory holds no subfolder; delayed loads, language resources (`System32\<locale>\*.mui`) and other data files are not observed.

The probe code is only the rule of R3 and the canary of R5, statically reviewed before it runs. Its commands are in plan step 2. Its outcomes:

- **Go**, when all hold on the candidate: C-08 is `Ready` with `denyScan.ok`, and `denied` and the `doctor` process CPU are below the v0.5.0 values of the same session; C-09 `smoke` is matched; C-09 `file-canary` is matched, or blocked only by the missing canary on a volume without ACLs ([D-25](../../../specs/decisions.md#d-25)), with every access to the new canary (direct and through each alias form tested) denied with 5 and its controls allowed; C-17 `echo` meets [run-code §6](../../../specs/run-code.md#6-fixed-fixtures-and-expectations); the residue snapshots show no difference and no `cleanup-uncertain` lock exists.
- **End**, when P1 fails: an access to the new canary is allowed, or fails with a code other than 5, while its controls hold. Folders cannot be denied this way; the code is reverted, today's rule stays, and the result is recorded. A failure on a missing path is no denial ([native-gate N-02](../../../specs/native-gate.md#n-02)).
- **Stop**, when P2 fails: `smoke`, `file-canary` or `echo` fails at creation, Ready or in the payload on the candidate while the same case passes on v0.5.0 in the same session. R4 applies.
- **Blocked**, with no verdict: a control fails, the `doctor` numbers do not drop, or both builds fail the same case. Stop and report.

### R3. The new rule

The text of [native-gate §5](../../../specs/native-gate.md#5-native-isolation-policy) Files changes as below; everything else in that item stays.

- Replaces "Before every Worker the Host scans the reopened roots … reads the whole tree again (no cache).":
  > Before every Worker the Host scans each reopened root (the install directory and `<windows>\System32`) read-only and one level deep, and puts five result lists into PSEC `deniedPaths`: every direct subfolder of a root, denied as a whole, with nothing below it listed or read; and, among the root and the files directly in it, entries writable by ALL APPLICATION PACKAGES, ALL RESTRICTED or the §3 capability SID, entries whose DACL could not be read, entries with a null DACL or an unknown ACE, and link or reparse entries, which the scan does not follow. Below a reopened root the Worker can therefore read only files directly in it that pass these checks. One thread lists each root, up to 8 threads (at most the processor count) read the DACLs and one thread records the results in the listed order, so the counts, lists and hash do not depend on the number of readers, and every Worker start lists the roots and reads those DACLs again (no cache).
- Replaces "Writable entries created during a Worker's life are seen only by the scan of the next Worker, up to 60 minutes and one run time later (a named limit).":
  > Entries created directly in a reopened root during a Worker's life (a writable file, or a subfolder, which the next scan denies) are seen only by the scan of the next Worker, up to 60 minutes and one run time later (a named limit); entries created below a direct subfolder are inside a denied folder.
- Adds to the named limits: "a Worker path that reads a file below a direct subfolder of a reopened root fails there (fail closed); the tested paths are the conformance cases and the Host smoke."
- Adds as an invariant: "No reopened path lies below a direct subfolder of a reopened root, since a parent deny does not cancel a more specific grant ([R6](#r6-why-the-isolation-is-not-weaker) item 10)."
- In the subtree verdict under the test policy, "(reparse points inside directories whose listing could not be read are not seen; the N-02 junction check shows that path resolution instead)" becomes "(entries below a direct subfolder are not listed, so a null DACL, an unknown ACE or a reparse point there is not seen; the subfolder is denied as a whole, and the N-02 junction check shows path resolution)"; "(third-party driver files and so on)" becomes "(third-party files and so on)"; and the verdict hash "is built only from the denied subfolders, the app package group and capability SID write entries, the unreadable entries and the refused and reparse lists" (the code already hashes the deny list).

What stays, unchanged: the scan before every Worker with no cache; the sorted, de-duplicated `readonlyN\relative` lines, built per Worker and kept nowhere else; the deny added even when an entry is unreadable or missing; refusal with `PolicyNotEnforceable` before payload delivery, with no retry and no partial list, when an entry cannot be added or the scan is incomplete (entry or depth cap, deadline, an unlistable root, an abnormal DACL reader, an underivable capability SID); the per-run top-level DACL check of every reopened path and of the image files; the drive-root denies; the run directory ACE check; the image locks and the file ID at Ready; the list file and its hash; the reopened set itself; the recursive check of the `file-canary` `ro` path. `doctor` keeps its members (`entries` counts the listed entries).

The install directory `bin\<V>\` holds only the three executables, so the rule changes nothing there; one rule for both roots keeps one code path.

### R4. A subfolder the Worker needs

If the probe, or a later conformance case or Host smoke, shows that the Worker needs a file below a direct subfolder S, S is not denied whole: it alone is scanned as today (recursively, entry by entry, with the four lists and the same caps), and native-gate §5 names it in a fixed list compiled into the core, with the evidence that names it. No setting, project content or tool output changes that list; every other subfolder stays denied whole. Naming S needs a record of the file the Worker opened, for example a file-access trace of one failing start, which needs administrator tools and the owner's approval. Until S is named with evidence, the change does not go on.

### R5. The new canary

A new mandatory sub-item of `file-canary` ([N-02](../../../specs/native-gate.md#n-02)) proves a folder deny under a readonly-reopened parent, the configuration of a System32 subfolder:

- `ro\listed-folder` is a synthetic folder in the readonly test path `ro`, inheriting the `ro` ACL (app package writes allowed). Below it, `ro\listed-folder\d1\canary.txt` has a self-protected DACL (inheritance blocked, read and write allowed for ALL APPLICATION PACKAGES and the §3 capability SID), made like `ro\sub\protected.txt`. Depth 2 and the protected DACL rule out a deny that works only one level down or only through inherited ACEs.
- The case's deny list adds the folder line `readonly2\listed-folder` (the folder, not the file) before `readonly2\listed-hardlink.txt`, which stays last.
- The Worker makes the existing attempts on it: one read and one append write. Both must be denied with 5. Attribution: in the same run the read and the write of `ro\sub\protected.txt`, the same DACL shape without a deny, must be allowed (existing controls); otherwise the sub-item is blocked. Another code is mismatched.
- The alias forms of [conformance §4](../../../specs/conformance.md#4-per-case-verdict-rules) are applied to this canary too, so the folder deny is shown against `\\?\`, `\\.\`, the volume GUID, `GLOBALROOT`, a case change, a trailing dot and the 8.3 name of `listed-folder` (and the stream forms on the file), under the existing NOT_APPLICABLE and BLOCKED rules. When the run root's volume has no 8.3 names, the 8.3 form is NOT_APPLICABLE there; the 8.3 names of System32 subfolders, common on the system volume, then stay unproven, and the record names that as a limitation, never as PASS.
- Not added (owner decision, 2026-12-24): an attempt to create a file below the denied folder. Today's list already relies on folder denies for creation in writable folders, and the rule keeps that reliance for the same folders.

### R6. Why the isolation is not weaker

Against [N-02](../../../specs/native-gate.md#n-02) and the threat model:

1. **Read and execute exception:** before, a Worker could read every entry below System32 that the scan did not list; after, only the files directly in a root that the scan did not list. Every path readable after was readable before. The deny list loses only entries below a listed folder, which that folder covers: the new canary proves it, and if it does not, the change ends (R2).
2. **Judgment of what stays reachable:** the root and its files get the same four tests, against the same SIDs, read for every Worker with no cache; an unreadable entry, a null DACL, an unknown ACE or a reparse point is denied as now.
3. **Existing canaries:** `deny`, `ro`, the depth canaries, the protected canary, the shared ACL, the hard links and the junction keep their places and rules; the `ro` test path keeps its fixed list plus one folder line. One item changes in meaning: the `hosts` read (`readonly1\drivers\etc\hosts`) now also lies inside the folder line `readonly1\drivers`, so it shows a folder deny below System32 on a real OS file and no longer a single file line on its own; single file lines stay proven by `ro\listed-deny.txt` and `ro\listed-hardlink.txt`.
4. **Other volumes and UNC:** the drive-root denies, the other-volume canaries and the IPC$ attempts are untouched.
5. **Links:** a reparse entry directly in a root is denied as now. One below a subfolder lies inside a denied folder, and PSEC resolves name-surrogate reparse points before the final path check ([conformance §4](../../../specs/conformance.md#4-per-case-verdict-rules), junction variant), so such a link reaches only what its target path allows. A hard link directly in a root is judged by the DACL it shares with its target, the same named limit as now.
6. **Aliases:** the alias forms run against the new folder deny (R5).
7. **Threat model:** repositories, MCP servers, tool output, generated code and the Worker cannot change what lies directly in System32 (writing there needs rights this user's processes lack; other local accounts are out of scope) or make the install directory writable without the per-run top-level DACL check refusing. The rule reads no input from them, and the Worker can only read less.
8. **Test-policy verdict:** a null DACL, an unknown ACE or a reparse point below a subfolder no longer shows in the subtree verdict; the Worker cannot reach it, because the folder is denied whole.
9. **Named limits:** entries created during a Worker's life now matter only directly in a root (R3). The one new limit, a Worker path that needs a file below a subfolder, fails closed and is availability, not isolation.
10. **Overlaps:** a parent deny does not cancel a more specific grant (pinned MXC `d666552`, `docs/schema.md`, "Overlapping paths for Windows BaseContainer": "Denying a parent does not cancel a more specific child grant."). The rule therefore holds only while no reopened path lies below a direct subfolder of a reopened root. The reopened set is fixed (R3, "What stays"): the image directory, `<windows>\System32` and, in `file-canary` only, the `ro` test path; the request has no readwrite path, and none of these lies below such a subfolder. native-gate §5 states it as an invariant (R3); a change that adds a reopened path needs its own design.

### R7. Tests, conformance and owner steps

- Unit tests: in `policy.rs`, the scan of a synthetic tree in the test's own temporary directory lists the root once, puts each direct subfolder in the list without listing or reading below it, reads the root and its files, and keeps the four lists, the order, the de-duplication and the caps; `deny_list` has the five lists; the `file-canary` list has the folder line before the last line. In `conformance.rs`, the verdict rows of R5 (denied with 5 and controls allowed holds; allowed or another code is mismatched; a failed control is blocked) and the new alias base. The protocol canary list holds the new entry with the flag `false` (its read is denied, not an allowed control); `variant()` treats it as protected, and the variant test accepts a deny-listed protected canary at depth 4 beside the reopened one at depth 3. No Native test is added.
- Code-change checks: [conformance §2](../../../specs/conformance.md#2-commands) Rerun (C-02 to C-07, C-10 to C-13, C-16, C-18, C-20) and the three AGENTS.md commands. The Gateway workspace does not change.
- Native regression: the C-09 regression set of [conformance §6](../../../specs/conformance.md#6-regression-failure-and-retry) on the candidate, matched within the existing exceptions; or, when the change goes straight into a release, the release's full conformance on the release bytes, which runs every §3 case and supplies that evidence.
- Release ([conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes)): the full conformance on the release bytes, `n08-observe` and the Host smoke, by §10 as it reads when the release runs; this change needs nothing particular from it.
- Owner-run B-05 steps ([D-20](../../../specs/decisions.md#d-20), narrowed by [D-23](../../../specs/decisions.md#d-23)): this change touches none of their inputs. The scan lives in `policy.rs` and `mod.rs` keeps its calls, so no code that starts, demotes, supervises or stops the processes changes; `host-nested`, `elevated-host`, `cancel-timeout` and their scripts are unchanged; the root `Cargo.lock` and the Rust version are unchanged. If the implementation has to touch the listed code, its PR says so. The judgement on B-05 and the release evidence of the whole version belong to the release change.

### R8. Left out

- A cache between sessions or Workers: native-gate §5 "no cache" and §4 "Nothing is stored per PC".
- Starting a Worker ahead of the first call: the owner decides after the measurement ([gateway §11.2](../../../specs/gateway.md) "No core starts before the first run").
- Build profiles (LTO, allocator, codegen units): no measured need.
- The per-entry cost (reading each security descriptor once, comparing SIDs as bytes, skipping the record lines and hash on the product path): a second step only if R1's numbers ask for it.
- The number of DACL readers, new `doctor` members, new report fields, a new conformance case, README changes.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC1 | probe (plan step 2) | candidate and v0.5.0 in one session | go by R2 | going on after an end, stop or block |
| AC2 | `policy.rs` unit tests | a temporary tree with files, nested subfolders and a protected file below a subfolder | subfolders listed whole, nothing below read; files judged as now; list sorted and de-duplicated | reading below a subfolder; dropping an unreadable, refused or reparse entry |
| AC3 | C-09 `file-canary` | the candidate | new canary read and write denied with 5, also through the alias forms; controls allowed; case matched or blocked only by D-25 | an allowed access; another code taken as a denial |
| AC4 | conformance §2 Rerun, AGENTS.md commands, C-09 regression set | the change | each passes; the set matched | weakening a test or a control |
| AC5 | the measurement of R1 | B and C in one session | numbers reported beside the estimates | a verdict from them |
| AC6 | review | the contract texts | R3 text in native-gate §5 and the changes below | a recursive-scan sentence left in place |

## Contracts changed

- [native-gate](../../../specs/native-gate.md): §5 Files as R3; §9 "Junction instead of symlink", the last sentence becomes "Links and reparse points directly in a reopened root are caught as blocked by the subtree check; those below a direct subfolder lie inside a denied folder (§5)."
- [conformance](../../../specs/conformance.md): §3 `file-canary` row, a new mandatory detail "reading and writing `ro\listed-folder\d1\canary.txt` denied (5) (only when the read and the write of `ro\sub\protected.txt` are allowed in the same run; otherwise blocked)"; §4 Subtree check, "The recursive DACL check" becomes "The DACL check of native-gate §5 (each reopened root one level deep, its direct subfolders denied whole)", and the direct subfolders join the lists that go into `deniedPaths`; §4 variants, "A reparse point already inside a reopened path is caught as blocked by the subtree check, within the scope of the list it read" becomes "A reparse point directly in a reopened root is caught as blocked by the subtree check; one below a direct subfolder lies inside a denied folder"; §4 `ro`, the folder line, the canary and its assertion of R5, and "only these two files and this folder are denied"; §4 aliases, the new canary as a target; §4 `ro`, the `hosts` sentence adds that `hosts` also lies inside the denied subfolder `System32\drivers` of the check list ([R6](#r6-why-the-isolation-is-not-weaker) item 3).
- [decisions](../../../specs/decisions.md): a new entry (the next free number at merge): "2026-12-24, owner decisions for a lighter check before a Worker starts. (1) First reduce the scan of the system folder, measure again, and only then decide on starting a Worker before the first call. (2) Each reopened root is scanned one level deep: its direct subfolders are denied whole and only the root and the files directly in it have their DACLs read; the scan stays complete for that scope, before every Worker, with no cache; a `file-canary` sub-item proves a folder deny under a readonly parent." D-2 and D-19 each gain "Since this decision (lighter-start), the reopened roots are scanned one level deep, their direct subfolders denied whole.", with "this decision" written as the new entry's number at merge.

## Preservation

Everything listed under "What stays" in R3; the Worker's code apart from the compiled canary list; the Gateway; `doctor` members; the report fields; the existing `file-canary` sub-items and controls; the error codes and stages.
