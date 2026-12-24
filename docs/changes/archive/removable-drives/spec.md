# Spec: Run with a removable drive attached
Status: draft

## Goal

Treat a removable drive exactly like a fixed drive, and admit it for a release only after a real NTFS stick passes that release's full conformance ([intent](intent.md)).

## Rules

### R1. Tested set

`TESTED_DRIVE_KINDS` is `["fixed", "removable"]`. Nothing else in the probe changes. Every other kind still refuses at probe with `MissingCapability`; every lettered root stays in `deniedPaths`; the Ready check that the launcher's denied roots equal the probed roots stays; and the 1 s comparison of letters and kinds stays.

### R2. Conformance targets

`synthetic_parents` (`volumes.rs`) takes non-system removable drives as targets, like fixed ones, in letter order. The harness writes only `X:\local-codemode-test\RUN_ID` and removes it, as now. It runs only when the owner runs conformance, and the owner attaches only the stick to be tested.

These parts need no change (read in `crates/codemode-cli/src/conformance.rs`):
- The leftover sweep: `clean_runs` and `orphans()` read `synthetic_parents_now()`.
- `volume_facts` per target.
- The fallbacks for volumes without ACLs: the basic canary when the volume is not NTFS; the alias base is the first volume without ACLs; named streams only with `FILE_NAMED_STREAMS`; the 8.3 form measured.
- A root that cannot be written (for example a write-protected stick) is skipped as `ROOT_NOT_WRITABLE`.

### R3. Release evidence

The release's full conformance ([conformance §6](../../../specs/conformance.md#6-regression-failure-and-retry)) runs with the owner's NTFS USB stick attached, never formatted or reset. In `smoke` and `file-canary`, the report's `probe.drives` must show the stick's letter with kind `removable`, and the `file-canary` `volumes` must show the same letter with file system `NTFS`. Both cases must be matched. P5-10 for removable records what that run shows. If it does not pass, no release is published with `removable` in the set.

### R4. Limits

- Removable exFAT and FAT32 volumes are admitted but not tested. Fixed volumes without ACLs already have this limit.
- A medium swapped under the same letter during a Worker's life (for example in a card reader) is not noticed.
- An empty card reader may be reported as `removable` by `GetDriveTypeW`. It then passes the probe, and the start may work or fail closed. This is not tested.
- An unreadable or locked drive can make a start fail closed (for example `IsolationSetupFailed`). The remedy is to repair, unlock or detach it.
- BitLocker-locked drives are not supported (one README sentence).
- Network, optical and other kinds keep refusing.

### R5. Sources

- Removable is the Removable Media Bit a device reports: "Bit 7 of byte 1 (indexed from 0) is the Removable Media Bit (RMB)." (Microsoft Learn, *USB Storage - FAQ for Driver and Hardware Developers*, dn653578).
- *Create Process In Sandbox APIs*, `app_container`: "Filesystem isolation (no access outside explicitly granted paths)", with no limit by file system or drive kind.
- The pinned MXC `d666552`, `docs/schema.md` lines 496–498: "On Windows, `deniedPaths` is enforced natively when PSEC advertises `PSE_SUPPORT_FS_DENY`".
- No source confirms removable drives by name. That is why the test with a real stick is required.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC1 | `gate.rs` `drive_kind_rows` | `E:\` `removable`; each other kind beside `C:\` `fixed` | removable admitted; the others refused; the set equals `["fixed", "removable"]` | admitting `remote`, `cdrom`, `ramdisk`, `unknown` or `no_root_dir` |
| AC2 | `volumes.rs` `synthetic_parents_are_fixed_non_system_roots_and_local_temp` (renamed for removable) | `F:` fixed, `C:` system, `E:` removable, `D:` fixed, `Z:` remote | C: temp, then `D:`, `E:`, `F:` | `Z:` or the system root as a target |
| AC3 | release full conformance (owner) | the owner's NTFS stick attached | `smoke` and `file-canary` matched; letter, `removable` and `NTFS` in their reports | publication with `removable` in the set without it |
| AC4 | the three local commands | the change | each exits 0; the docs state R4 | weakening a test |

## Contracts changed

- [native-gate §9](../../../specs/native-gate.md#9-implementation-and-preservation) Volume limits: the set and the R4 limits.
- [conformance](../../../specs/conformance.md): §4 `file-canary` other volumes ("fixed" becomes "fixed or removable"); the §10 P5-10 row (removable recorded from the release run; network stays refused).
- [decisions](../../../specs/decisions.md): a new entry with the owner's three decisions.
- README.md and README.ko.md requirements: the set, the R4 limits and the BitLocker sentence.

## Preservation

The deny list, the Ready check, the watch, the error codes and messages, `doctor` and the refusal of every other kind are unchanged. `gate.rs` keeps its refused-kind rows, and the `windows/mod.rs` and `conformance.rs` tests that use `removable` only as a changed value stay as they are.
