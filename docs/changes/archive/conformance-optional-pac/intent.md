# Intent: Make WinHTTP PAC observation optional in network conformance
Status: draft

## Problem

The Windows `network-loopback` case currently requires a WinHTTP proxy auto-configuration (PAC) control and a completed Worker attempt on every run. A received PAC request is already a [disclosed residual risk](../../specs/native-gate.md#8-acceptance-tests-and-residual-risks). Even so, an unavailable control or an incomplete attempt blocks the row. This couples routine release evidence to an optional Windows behavior.

## Outcome

Keep one fixed release check for the network properties the product claims. Allow a separately selected observation of PAC on the same CLI. Make the selection visible before execution and in the result. A skipped PAC observation supplies no evidence of denial.

## Affected users and systems

Release operators prepare a private manifest. Reviewers must distinguish the two scopes. Users retain the same restricted JavaScript, Broker authorization and network limitations. Only the conformance CLI and its documentation need a behavior change.

## Constraints

- Keep the [Code Mode execution boundary](../../specs/run-code.md#3-worker-js-surface-rquickjs). JavaScript uses the tool bridge. The [Gateway](../../specs/gateway.md) owns registered MCP transports and uses no proxy lookup for HTTP.
- Preserve the four direct TCP requirements, UDP, multicast, mDNS, BITS, WebDAV, isolation, supervision, independent observations and immediate stop on any first residue.
- Keep the command, case ID, manifest version, Worker, IPC and settings unchanged. No additional target, probe, privilege or runtime switch.

## Decisions

- The owner chose to omit further PAC-only and BITS-only attribution trials. Neither call is part of the JavaScript tool API. Separating them would investigate the cause of a diagnostic symptom without establishing a new product capability. This decision leaves the individual cause unresolved.
- The owner chose two exact receiver lists. The standard list excludes PAC on both sides. The existing list with PAC is a separate observation and cannot qualify a release. The reason is the scope of the guarantee, independent of whether either list leaves residue.
- Keep Background Intelligent Transfer Service (BITS) denial and cleanup mandatory. [BITS transfers can continue after the requesting application exits](https://learn.microsoft.com/en-us/windows/win32/bits/about-bits). This matters to a one-shot Worker even though [WinHTTP proxy selection](https://learn.microsoft.com/en-us/windows/win32/winhttp/winhttp-autoproxy-support) and background transfers are unnecessary for ordinary tool calls.
- Keep WebDAV controls and residual reporting unchanged. Retain the known PAC risk in user documentation even when the release check omits it.

## Open questions

None for the draft. Design approval and every execution remain separate decisions.

## Acceptance criteria

1. Strictly accept only the two selected receiver lists for this case. Bind each run to the preselected scope and exact manifest.
2. A standard run performs no PAC work and records the omission. A selected PAC attempt cannot silently become an omission.
3. Both scopes preserve the mandatory checks, other residuals and first-stop rules. No partial or inconsistent report earns credit.
4. Only the standard scope is eligible for future release review. Historical records and stops stand. Both READMEs describe the limits consistently.

## Scope, exclusions, dependencies and permissions

This proposal depends on the [network preparation](../conformance-network-timing/spec.md) and [TCP evidence](../conformance-tcp-evidence/spec.md) contracts. It does not repair an OS object lifetime, identify a sender, decide a release, or authorize implementation, private data access, Git publication, Native runs or deployment. The active contract remains in force until a separately approved change lands.
