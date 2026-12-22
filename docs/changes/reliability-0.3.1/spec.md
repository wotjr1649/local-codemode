# Spec: Reliability of v0.3.1
Status: draft

Implements the [intent](intent.md). No new setting, option, dependency or error code.

## S1 Connecting to a server (`remote.rs`)

- The answer of the resolver is used as today: at most 4 addresses, in order, and for `http` every one must be loopback before any connection starts.
- The first address starts at once. The next one starts when 250 ms have passed without a connection, or at once when a started attempt fails. Started attempts go on.
- The first connected stream is used and the others are dropped before TLS. A TLS failure ends the request as today; no other address is tried.
- When all fail, the last error is returned. The existing deadlines bound the whole dial.
- Name resolution is unchanged and stays inside the same deadlines.

At most 4 TCP connections to the same registered server can be open for a moment. No byte is sent on a connection that is not used.

## S2 Scan before a run (`policy.rs`)

- One thread lists the tree in today's order, with today's entry cap, depth cap, reparse rule and list errors. Then up to 8 threads (at most the processor count) read the access lists. One thread records the results in the listed order.
- The output is identical for the same tree: counts, lists, deny list and hash.
- The deadline is checked while listing and before each read. Every incomplete outcome refuses as today, and so does a reader thread that ends abnormally.
- The 10 s preparation deadline does not change.

Measured on the development PC (22,046 entries, release build, three rounds): one thread 2.2 to 6.6 s; listing 0.25 s plus reading with 8 threads 0.44 to 0.53 s. The readers ran after the one-thread pass, so a cold start with 8 threads was not measured.

## S3 Cleanup check when another app registers (`windows/mod.rs`)

This changes only the case without a `Mappings` entry for the run at Ready. For each `Storage` name that is new since creation:

- It is another app's when a `Mappings` key with a SID other than the run's has that name as its `Moniker` (compared without case). It is then ignored.
- Otherwise, or when a key cannot be read, the cleanup stays unconfirmed as today. This includes an app whose `Storage` key is seen before its `Mappings` key.

The direct check of `Mappings\<SID>`, which fails the cleanup when the run's own key is left, and conditions (1) to (3) do not change. The `lifecycle-fault` controller keeps its rule.

## S4 Residue snapshot (`residue-snapshot.ps1`)

- New read-only form `-Compare <before> <after>`: it prints each group with the number of added and removed entries and no SID or path. Exit 0 means no difference, 1 a difference, 2 an error.
- Both snapshots must be complete: every field present, `read_errors` 0 and the named-object listing read to its end (`acno_last_status` `0x8000001A`), the rule of `complete()` in `native_g.rs`. Otherwise the exit code is 2.
- An added `AppContainerNamedObjects` entry is another app's when its SID is in `mappings` of the **before** snapshot. It is counted as `other_app` and is no difference. The SID of a run is new for that run, so an entry of the product never matches.
- Every other added entry follows the 10 s rule of conformance §3, and the other groups keep their rules.

The release conformance uses this form instead of a private script.

## S5 Remote sign-in (`process.rs`)

The fixed group list of the Worker token gains three entries: `S-1-5-14` (REMOTE INTERACTIVE LOGON, RDP), `S-1-5-2` (NETWORK, SSH) and `S-1-5-32-555` (Remote Desktop Users, which a standard user needs for RDP).

The first two say how the user signed in, like CONSOLE LOGON and INTERACTIVE, which are already allowed. The third only gives the right to sign in remotely. The Worker stays an AppContainer: an access needs a grant to the user or a group **and** one to the AppContainer, so these groups alone open nothing ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer)). An object that grants ALL APPLICATION PACKAGES already meets the second part, so there a grant to one of these groups can complete the access, as it can for the groups allowed today. Every other token check, the demotion of an elevated Host and the denied drive roots do not change.

SSH is not tested (owner decision) and is documented as such.

## S6 TCP timeouts in `network-loopback` (`conformance.rs`)

For `tcp4`, `tcp6` and `lan4`, a connect timeout without an OS error code counts as a denial when all of these hold:

1. The attempt completed, and the Host control on the same path in the same run succeeded.
2. The receiver was alive at the end, reported no fault, and accepted nothing after the control.
3. Every other condition of the case holds. A failed isolation, Ready, completion or cleanup check blocks the case as today.

The report names these paths in `accepted_timeouts`. A connection, a write error or an extra accept stays a FAIL. A timeout with code 10060, a refusal and every other error stay BLOCKED. `external` still needs 10013; a timeout there stays BLOCKED and goes to the owner's review of conformance §10.

Evidence of a separate environment filter still rules the acceptance out in the release ledger, as conformance §10 says today.

The Host control shows that the path works for a normal process while the same adapters are up. Known limit: a filter that hits only the Worker's image looks the same as the Windows block. In both cases the Worker cannot connect.

## S7 First connection (`.mcp.json`)

- When `bin\current` does not exist, the entry checks for it 25 times with a pause of about 1 s (about 26 s), then goes on as today (start the named version, or exit 9009).
- The loop has the form `(for /l %i in (1,1,25) do @if not exist <file> ping ... >nul)&`. Without `@`, `cmd /c` prints each command to standard output, which would break the MCP stream. Without the outer parentheses, the rest of the line joins the loop.
- When the file exists, nothing changes and nothing waits. The installer writes it last, so its presence means a complete install.
- The wait uses `ping.exe` from System32 on 127.0.0.1 and does not read standard input, so the Host's first message reaches the Gateway.
- No timeout key is added. An install that takes longer than the Host's start limit still needs one Reconnect, and the READMEs say so.
- Codex is not helped: it runs the hook at the first turn, after its start limit of [10 s](https://developers.openai.com/codex/mcp.md) has begun. Its first session needs a Reconnect as today.
- When the install is refused or no hook runs, the entry fails after about 26 s instead of at once.

## S8 Contracts

- gateway: the dial sentence of §13. workspace: the plugin entry paragraph, the file list and the test commands (the new `scripts/residue-snapshot.tests.ps1`).
- native-gate: the group list (§3), the scan (§5) and the `Storage` rule (§6).
- conformance: the "Mandatory details" rule at the top (§10 is no longer the only evidence for a timeout), the snapshot rule (§3), the `network-loopback` row, the direct TCP rule (§4), the loopback note (§7), and the timeout review (§10). The review then covers `external` only, and its condition 3 stays for the local paths.
- The `network-loopback` limitation text in `conformance.rs` that says a timed out connect stays blocked.
- decisions: one row D-19. product §5: the Host smoke row. Both READMEs: remote sign-in, first connection.
- Version 0.3.1 in both workspaces.

## S9 Checks

| Case | Check | Must not happen |
| --- | --- | --- |
| S1 | Unit tests with a scripted connector and a paused clock: first address silent, the second wins at 250 ms; first fails, the second starts at once; all fail; all silent until the caller's deadline; a mixed `http` answer starts nothing | A connection beyond 4 addresses, a second TLS attempt, a byte on an unused connection |
| S2 | First, on today's code, a test fixes the expected lines and hash of a synthetic tree with nested, reparse, unreadable and modifiable entries. The new code gives the same with 1 and 8 readers; an expired deadline, both caps and an unlistable root refuse | A different hash, a skipped entry, a result after an incomplete scan |
| S3 | Unit rows: another app's new name, the run's own `Mappings` key left, an unmapped name, an unreadable key, two names of which one is unmapped | Verified with an unmapped or unreadable name |
| S4 | `-Compare` on synthetic snapshots: equal, another app's entry, an unknown entry, a new run directory, a read error in both, a listing cut short in both, a missing field | Exit 0 for an unknown entry, any other group's difference or an incomplete snapshot |
| S5 | The unit list test with the three groups. Owner step in a session signed in over RDP: the `smoke` case with v0.3.0 (expected refusal, shows the cause) and with the candidate (expected match) | High-privilege groups accepted; SSH reported as tested |
| S6 | Unit rows for each condition missing, for 10060, for `external`, and for an extra accept | A timeout accepted without a Host control or a healthy receiver |
| S7 | Plugin tests run the entry against a temporary root: file present, file appears after 2 s, file never appears (9009); standard input arrives complete, and standard output holds only what the started program wrote | A wait when the file exists; lost input; any other byte on standard output |
| All | The six cargo checks of AGENTS.md and the hook tests exit 0; independent review of the final head | |

## S10 Release gates

The gates of [release-pipeline S6](../archive/release-pipeline/spec.md) in that order, each with its own owner approval, plus:

- Release conformance is complete on the new bytes, because the core changes. The RDP step of S5 is its last step and follows a restart of the PC, which ends every open session. The candidate's `doctor` runs first after that restart, before the v0.3.0 `smoke`, and records the cold scan time; a timeout there is recorded and reported, never retried silently.
- The Host smoke keeps a v0.3.0 session open while v0.3.1 is installed beside it. This is the first side-by-side check.
- The first connection of a fresh install is observed in both Hosts: Claude Code connects without a Reconnect, Codex needs one.
