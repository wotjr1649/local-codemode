# Intent: Reliability of v0.3.1
Status: draft

## Problem

v0.3.0 works on the development PC, but these cases make it refuse, wait or stop without a real fault.

| # | Case | Cause | Evidence |
| --- | --- | --- | --- |
| 1 | A server address does not answer, for example because of the route a VPN adapter sets | The Gateway tries up to 4 addresses one at a time with no limit per address | One unanswered address took 21 s on the development PC; a server start has 30 s in total. Not seen in use |
| 2 | `run_code` is slow to start and sometimes refused | Every run reads the access list of about 22,000 files, one after the other, within the 10 s preparation deadline | 35 stored results: 33 passed (median 2.2 s, highest 5.1 s), 2 timed out |
| 3 | Another app registers itself while a run ends | A new `Storage` key that cannot be tied to the run makes the cleanup unconfirmed, and the persistent lock then refuses every later run | Read from the code. Not seen in use |
| 4 | Notepad is opened during a conformance run | The residue snapshot lists the namespace of every app in the session, and an added one stops the run | One of 46 stored snapshots; the entry belonged to Notepad, which was registered before the run |
| 5 | The Windows session was signed in over RDP or SSH, or the account is in Remote Desktop Users | These groups are not in the fixed group list of the Worker token | Read from the code. Not reproduced: a console session that is only reconnected over RDP works |
| 6 | Every release needs the owner to judge the same three TCP timeouts | Windows drops loopback traffic of an AppContainer without an error, and the harness blocks every timeout | The same result with and without a VPN adapter |
| 7 | The first session after installing the plugin shows a failed connection | The plugin entry exits at once while the background hook still installs (5 to 6 s) | v0.3.0 Host smoke |

## Outcome

- A running VPN adapter or a remote sign-in is no reason for the product to refuse. One unanswered address costs a fraction of a second.
- The scan before a run is several times faster on a warm system and reads exactly the same things. The cold case is measured at the release.
- Opening an app that was registered before a run no longer stops a conformance run, and another app that registers during a run no longer locks the product when its registration can be read.
- The owner judges a TCP result only when something is unusual.
- In Claude Code, the first session connects without a manual Reconnect when the install finishes within the Host's start limit. Codex runs the hook only at the first turn, so its first session still needs one.

## Decisions

Owner, 2026-12-22 (UI):

- One bundle for v0.3.1, because a core change needs the full release conformance once.
- Addresses: skip an unanswered one fast. `http://` stays loopback only.
- TCP timeouts: accept them automatically when the conditions hold, else stop as today.
- Remote sign-in: allow RDP and SSH. The Remote Desktop Users group is allowed too. RDP is checked once by the owner. SSH is implemented and not tested.
- Network drive letters: not needed now; the refusal stays a documented limit.

Proposals, approved with this design:

- The scan stays complete on every run. No cache: a cached result would not show a change made since.
- A timeout is accepted for the three local TCP paths only. The external path keeps its rule.
- The plugin entry waits about 25 s at most, and only when nothing is installed.
- Accepted: an app that is installed during a conformance run still stops it (the `mappings`, `storage` and `packages` groups differ), and `lifecycle-fault` still blocks on it.

## Scope

In: the seven cases, their contracts, both READMEs, version 0.3.1 and its release gates.

Out: network and removable drives, `http://` beyond loopback, an SSH test, a scan cache, a new setting or option, dependency updates, Codex `exec`, the performance proof, and a marketplace listing.

## Acceptance

See [spec](spec.md) S9.
