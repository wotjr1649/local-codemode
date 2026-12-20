# Spec: Select the PAC observation before network setup
Status: draft

## Goal

Implement the [intent](intent.md) with two fixed forms of the existing `network-loopback` case. Preserve the normal release checks and make the optional observation unambiguous.

## Rules

### S1. Select exactly one scope

Use the existing C-09 command and version 2 manifest. The selected case must appear exactly once. Validate its ordered `receivers` array against the following **complete** lists.

| Report `network_scope` | Exact `receivers` in order | Use |
| --- | --- | --- |
| `standard` | `["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","bits","webdav"]` | Ordinary regression and release review |
| `pac_observation` | `["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","bits","webdav"]` | Separate owner-authorized observation only |

Keep all other validation, image checks, fixture IDs, gates, expectations and caps. Reject any other list, including duplicates, permutations and subsets, as invalid (exit 2) before setup. No fallback for a missing field. No new manifest field, free-form target, case ID, command option or environment mode. Preserve every other case.

Before a live run, preselect the scope, record the approved private manifest digest and verify the intended list and image pins. Use a separate copy for each scope. The existing eleven-entry manifest still requests PAC. Never use it as the standard copy or as authority to run PAC. Validate the manifest once in the CLI and carry that selection through setup, judgment and reporting. Never infer scope from the available controls, Worker output, report text or observed result. Operator checks of the digest and reported scope remain independent of the CLI's list validation.

### S2. Prepare and complete only the selected work

For `standard`, create no PAC listeners, collector, Host control, URL, thread or WinHTTP operation. Keep all twelve Worker input keys and their order. Send an explicit JSON null at `pac`. The unchanged Worker skips that one call and emits an explicit null at `output.pac` on completion. Do not remove the key or shift the BITS destination. Keep the other inputs as assembled, including unavailable values, `fixed=true`, external TCP and mDNS.

For `pac_observation`, keep the current full set of controls and Worker operations, including separate PAC receivers and a successful Host control before supplying the Worker target. A failed control must never cause a retry with the standard list.

In both scopes preserve the [preflight, fresh preparation and exactly-once cleanup](../conformance-network-timing/spec.md), one Worker, deadlines and stop controls. Preserve BITS control, cancellation, job comparison, directory removal and service-state checks. Keep the WebClient trigger, WebDAV control and receiver checks. A skipped PAC control contributes no wait and no fake successful observation.

### S3. Report and judge the actual scope

Add the top-level `network_scope` value from S1 to each network report built from a validated case, including early refusals. It records selection only. Invalid input keeps its existing invalid response. Other reports do not acquire the field.

| Situation | Required result |
| --- | --- |
| Completed standard run | `host.target` has no `pac` member and `output.pac` is present and null. Record `WinHTTP PAC NOT_RUN` in `limitations`. No PAC blocker, residual or credit arises from this intentional omission. |
| Standard completion missing the output key, containing a non-null PAC result or a PAC Host observation | Preserve actual evidence and block the inconsistency unless a stronger verdict applies. Preserve any observed request as a residual. Never report an observed attempt as skipped. |
| PAC selected but unavailable, control absent or unsuccessful, receiver unhealthy, attempt missing or incomplete, or apparent success without an observed request | Keep the existing blockers and any stronger verdict. A null output here cannot select the standard rules. |
| PAC selected and a Worker-attributed request observed | Retain `service-route-pac` in `residual`, even when the API returned an error. A receipt alone is neither a contradiction nor proof of denial. It cannot identify a sending process or an object holder. |
| Early stop, refusal or incomplete execution | Preserve the original stage, signal, evidence, reasons, cleanup and exit mapping. Do not require completed-output fields from an unstarted Worker. No evidence credit. |

For a completed PAC observation include `Supplemental PAC observation, no release credit` in `limitations`. Keep the verdict for the selected case, including any ordinary `matched` result. A match alone grants no release credit. Preserve the existing [verdict and sub-item rules](../../specs/conformance.md#4-per-case-verdict-rules) everywhere else. A BITS request remains a contradiction. Missing BITS proof, an unverified job inventory or cleanup, or a failed WebDAV control still prevents a match. A WebDAV request remains a named residual. The request label and receiver identify the tested route. Do not claim proof of which service sent it.

### S4. Review and preserve evidence

Only the preselected ten-entry form can satisfy the network row of an ordinary regression or [future S11 release run](../../specs/conformance.md#10-release-run-on-the-release-bytes). Verify the approved manifest against the file before and after execution, both pinned images, the report scope and the underlying observations. Any disagreement, missing scope or mixed evidence is ineligible. Never combine two scopes, reinterpret an old report or discard a failed observation by changing manifests. The eleven-entry form is never a substitute for a required row. A supplemental run needs separate authority and is subject to the same safety stops. Keep contrary evidence from either scope. A mandatory contradiction cannot be cleared by choosing the other list.

Apply the unchanged [direct TCP and S11 rules](../conformance-tcp-evidence/spec.md#s4-independent-release-evidence). Preserve a raw timeout as `blocked`. All four direct paths and every other mandatory assertion require proof on the release bytes. The standard PAC omission is a disclosed limit, outside the timeout adjudication. An unresolved path, evidence gap, unverified reap, cleanup latch, unexpected process or first residue still stops the sequence. Later disappearance never clears an earlier stop. No new S12 allowance or historical credit.

## Acceptance criteria and assertions

Planned CLI unit vectors use synthetic values only.

| Criterion | Test or review | Input | Expected | Must not |
| --- | --- | --- | --- | --- |
| 1 | `pac_scope_manifest` and existing strict manifest tests | Two literal arrays, old four-name list, missing BITS, duplicate, swapped or extra name, wrong hash or cap | Exactly the two S1 shapes accepted with otherwise valid inputs. Preserve image-pin enforcement. | Accept arbitrary combinations or change another case |
| 2 | `pac_scope_setup` | Synthetic route factory, distinct ports and BITS destination, unavailable controls | The standard factory never opens PAC. The full factory retains PAC. Both produce the exact twelve-key input. | Invoke a real service, fabricate a control or remove a common attempt |
| 2, 3 | `pac_scope_report` | Standard null, missing key, unexpected PAC, selected PAC failure, receipt after API error, early refusal | S3 scope, limitations, blockers, residual and exit behavior | Infer the scope from null, hide a receipt or label an attempted route NOT_RUN |
| 3 | Existing network vectors in both applicable scopes | TCP success or timeout, BITS receipt, failed control, remaining job, missing directory cleanup, WebDAV receipt, signal, failed reap | Preserve the prior contradiction, blocker, residual and cleanup behavior | Lower a stronger result or mask a failure behind optional PAC |
| 4 | Independent evidence review | Standard and supplemental matches, swapped manifest, legacy report, unresolved sibling timeout, later quiet snapshot | Only a complete preselected standard row can qualify for review | Count a supplemental match, restore a stopped run or treat a skipped route as denied |

## Contracts changed

On implementation, update [conformance](../../specs/conformance.md) §§2–4, 6 and 10 for selection, reporting, tests and eligibility. Clarify [native-gate §8](../../specs/native-gate.md#8-acceptance-tests-and-residual-risks) for optional PAC observation, mandatory BITS and unchanged WebDAV. Update both READMEs together. These rules replace only the previous requirement to include PAC in each network run. Retain the residual-risk decision and all previous records.

## Preservation

No change to P0, the Worker wire contract, OS isolation, capability grants, Broker, Gateway, installation, the release workflow or the frozen case set. Existing full-scope tests keep their assertions. The standard scope must exercise every shared check.
