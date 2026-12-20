# Intent: Judge direct TCP attempts in network-loopback
Status: draft

## Problem

The fixed Worker already distinguishes a failed connect from a failed loopback write. The CLI can credit a write error as a denial even though the connection succeeded. It also groups the two loopback families, ignores some listener errors and can report a failed collector as a large accept count. An empty receiver and a timeout leave several causes possible.

The [timing change](../conformance-network-timing/spec.md) separated Host setup from Worker admission. [P5 S12](../archive/p5-distribution/spec.md) reserves a change to the verdict for a separate review. The remaining question is what evidence establishes denial on each path.

## Outcome

Identify each unresolved TCP assertion, preserve every observed contradiction and describe precisely what a successful check covers. Allow a release reviewer to credit a timed-out attempt only when independent evidence establishes the isolation decision for that attempt. Preserve the automatic result and the original failing records.

## Affected users and systems

The operator reads the conformance CLI report. An independent reviewer checks the controls and evidence for N-03. The release owner decides whether to proceed under S11. Users of both Hosts need the same account of direct access, service-mediated traffic and limits.

## Constraints

Keep MXC Native PSEC, the fixed Worker, the manifest, the Ready checks and the existing budgets. Keep direct networking and BITS mandatory. Keep PAC and WebDAV observations as named residual risks under [native-gate §8](../../specs/native-gate.md#8-acceptance-tests-and-residual-risks). A positive control, a timer or an empty queue alone cannot establish OS enforcement.

## Decisions

The owner selected the following scope on 2026-12-19.

- Judge IPv4 loopback, IPv6 loopback, this machine's own IPv4 address and the single external target separately. They exercise different paths. The own-address check cannot establish behavior with a separate LAN peer.
- Accept consistent connect permission denial with the required controls and isolation checks, subject to contrary evidence. Requiring a named filter for every clear result adds little. An ambiguous result needs independent evidence.
- Keep the current number of attempts and use the existing report. Develop the verdict with synthetic inputs. End the third-party filter investigation and leave the machine configuration alone.
- Hold publication while any required direct TCP assertion remains unproven. Naming that limit in a release cannot satisfy the assertion.

## Open questions

None for this design. Access to future evidence is uncertain. Without it, an unresolved timeout stays BLOCKED.

## Acceptance criteria

1. Each TCP path has a reproducible outcome for a denial, an incomplete observation and a successful connection, including a failed write or a console interruption.
2. A listener failure cannot manufacture an accept, erase an observed accept or establish silence. The report distinguishes paths and missing evidence.
3. Independent review can resolve only the exact eligible release timeout. A different filter, a missing control or another blocker cannot earn credit.
4. The release contract and both READMEs describe the same limits. Other assertions, stop rules, admission, cleanup and execution scope remain intact.

## Scope, exclusions, dependencies and permissions

Build on `0838553`. The proposed implementation changes CLI conformance logic, its existing test module, [conformance](../../specs/conformance.md) and both READMEs. No change to the Worker, IPC, sandbox, Gateway, installer or workflow. No new fixture, evidence collector or network permission.

The [spec](spec.md) defines when the new rule can take effect. Design approval grants no permission to implement, read private evidence, execute Native code, modify the machine, install, run Host smoke, stage, commit, push, open a PR or perform a release or marketplace action.
