# Spec: M3 server registration and authorization
Status: draft

## Goal

Implement the [intent](intent.md) in the separate Gateway workspace when the owner authorizes Build. Prove
the common authorization decision with fixed synthetic participants. This proposal defines no real connection
and does not record a passing [N-10](../../specs/gateway.md#n-10) result.

## Rules

### R1. Scope, versions and settings origin

Keep [the M2 executable layout and fixed settings path](../../specs/gateway.md#102-settings-profiles-and-registration).
Use one operator-controlled file at `<root>/.local/config/gateway.json`. Apply these checks in order for
both `serve --profile NAME` and `doctor --profile NAME`. No other launch form selects policy.

1. Establish the origin **before reading a selector**. Starting from the running executable, verify the
   installation root, directory chain, private settings directory and regular file under R5. Require current
   user ownership of the private directory and file. Only the operator and trusted system administrators
   may control them or change any parent binding. Preserve the existing layout and link checks. Missing,
   ambiguous or conflicting proof refuses both versions before reading settings or starting any peer.
2. Hold those objects while reading one bounded snapshot from the same file handle. Verify that identities,
   contents and control stayed stable through the read. On a change or missing proof discard the snapshot
   without inspecting its version. This stricter common check can refuse a previously accepted v1 location.
3. Only now use the original bytes and the strict settings visitor to select exactly one schema by the
   required top-level integer `version`. No second filename, command-line version, merged source,
   environment override, cwd, project discovery, tool output, `serverInfo` or implicit version.

- **Version 1.** Keep the exact [v1 schema](../../specs/gateway.md#102-settings-profiles-and-registration),
  fixed `synth` catalog, M2 object arguments and existing tool behavior. Convert it to a distinct compatibility
  policy in the same decision engine. Only explicitly registered v1 pairs can be effective. Its Host and session
  ceilings are those legacy synthetic pairs for its one selected profile, bounded by the compiled catalog.
  It cannot mint v2 operations, supply defaults to v2, instantiate the test model or authorize a real action.
- **Version 2.** Require all of R2. Missing, ambiguous, malformed, unreadable, unsupported or failed v2
  settings prevent startup. Never retry parsing as v1. An explicit later v1 operator selection in a new
  process is a new compatibility session. There is no downgrade within a session.
- Both formats keep the 64 KiB plus one-byte oversize probe, UTF-8, one complete object, exact fields and types,
  unique decoded names at every depth, and no duplicate entries. Reject signed, fractional, exponential,
  string, Boolean or null selectors. Parse once with the strict settings visitor before selecting a schema.
  No loader retries after discovering an error. Both modes have fixed, data-free errors.
- The trusted operator fixes the executable, argument vector including the one profile name, and both
  stdio endpoints in user-controlled launch settings. A profile selects a preapproved entry. Neither a
  name nor a matching hint authenticates a caller. A party that can choose the launch as the same user
  can select another configured profile. No separation from that party is claimed. A project-controlled
  launch is ineligible for deployment or N-10 profile-isolation evidence. Do not infer provenance from
  argv. Check launch control separately in the evidence. No input on stdio can select another profile.
- Validate all profiles and registrations, including unselected entries, before constructing an immutable
  process snapshot. Changes require a deliberate new launch. No file watcher or policy reload.
  `doctor` uses the same loader, never launches a peer, never authenticates, never issues a grant and does
  not print lists, arguments, targets, filesystem identities or proof material.

### R2. Exact synthetic policy

The v2 file has exactly these five members. The following is illustrative synthetic data, never installed by
the product. A name uses the existing ASCII grammar `[a-z0-9-]{1,32}`. Each grant list is an array of distinct
strings in the table below with the placement restrictions that follow. Compare all identifiers and decoded values by exact UTF-8 string equality.

```json
{
  "version": 2,
  "user": ["run-fixed", "echo-synthetic", "echo-found", "slow-empty"],
  "hosts": {"codex": ["run-fixed", "echo-synthetic", "echo-found"], "claude-code": ["echo-found"]},
  "profiles": {
    "example-g": {"host": "codex", "mode": "G", "record": false, "allow": ["run-fixed", "echo-synthetic"]},
    "example-h": {"host": "claude-code", "mode": "H", "record": false, "allow": ["echo-found"]}
  },
  "servers": [{"server_id": "synth", "allow": ["echo-synthetic", "echo-found"]}]
}
```

| Compiled grant | Server and tool | Complete allowed arguments | Semantic target |
| --- | --- | --- | --- |
| `run-fixed` | Local G entry `run_code` | Existing §11.9 bounded Gateway request | Submission for independent core fixture validation only |
| `echo-synthetic` | `synth/echo` | `{"message":"synthetic"}` | One fixed echo value |
| `echo-found` | `synth/echo` | `{"message":"found"}` | The other fixed echo value |
| `slow-empty` | `synth/slow` | `{}` | The existing bounded-delay fixture |

`user` is the operator ceiling. `hosts` has exactly the two keys shown, each present even if its list is empty.
The selected profile defines the session ceiling. Profiles must be a nonempty map. Each has exactly the four
members shown, a listed Host, the exact mode G or H and a Boolean recording choice. `servers` is empty or
contains one entry with exactly `server_id` equal to `synth` and `allow`. The local `run-fixed` grant is valid in
`user`, either Host list and G profiles only. Reject it in a server or H profile list. An empty list grants
nothing at that layer. Unknown grants, wildcards, aliases, extra fields, duplicate names or list items, reserved IDs, other
servers, executable paths, flags, environment maps, endpoint or redirect fields, and authentication material are
invalid. Reject the entire file. A missing required list is not an empty list.

Neither synthetic downstream tool addresses a file, remote resource or account. The two messages match the existing
`g-echo` and `g-discover` fixtures. Do not accept arbitrary strings, alternate keys or extra fields.
Absent H arguments become the empty object only where M2 already supplies that default. Explicit null
is invalid. A relay must carry an object. Exact shape and value checks precede any downstream effect.

### R3. Session and decision

Use one Gateway policy function and typed operation inputs. Keep the policy, selected profile, Host, mode,
protocol context, server binding, connection generation, current request and optional relay run identity
inside the Gateway. No permission flag, rule string, authorization result, SDK metadata or cancellation identity
supplied by a peer is an authority. Reuse the fixed `Principal` information and bind its selected profile and
policy instead of treating the Host string as a credential.

In v2 compute the intersection **on complete grant IDs**, then select the named tool and check its exact argument
and target semantics. Each ID binds one immutable tuple of server, tool and meaning. Apply the user list, selected
Host list, selected profile list, registered server list and compiled tool contract. The session may narrow further
for route, budget, termination, invalidation or run state. Intersect before projecting to a server, tool name or
schema. For example, user allowing only `echo-found` and Host allowing only `echo-synthetic` give an empty
intersection even though both mention `echo`. No argument can restore a missing grant.

The same operation decision covers policy admission, startup eligibility, fixed negotiation, mock authentication,
list pages, visibility, definitions, invocation and owned cancellation. A discovery path uses the nonempty
projection of the same effective calls. A call also needs matching arguments. Read-only annotations, a tool
description, a Host permission prompt, a server's claimed name, a previous response or the core's announced
pair list cannot add authority. The local G entry is separate. It requires the `run-fixed` grant at the
user, selected Host and G session layers plus the existing local entry and core guards. It cannot permit a
server start, discovery, tool effect or broader code. A denial at any required layer wins. Never union policies across Hosts, sessions, servers,
accounts, targets or operations.

Preserve the [mode and hint rules](../../specs/gateway.md#103-start-mode-hints-and-host-identity). Mode and expected Host
are frozen before stdio. A definite environment contradiction refuses startup. Check the client identity wherever
the negotiated generation carries it. A contradictory request is refused independently of earlier requests.
Missing required identity is refused. Optional unknown hints permit the existing UNVERIFIED behavior with no
new grant. Version metadata alone never changes scope. A new Host combination earns no previous compatibility
claim. The settings version is independent of both protocol revisions.

### R4. Every route has an effect boundary

For v2 reject ambiguous JSON before conversion to a map. Use strict decoding of the original settings and
authorization-bearing Host, relay and synth messages, including nested duplicate decoded names. A malformed
Host envelope follows the existing guard protocol-failure path. A malformed relay frame is a relay violation.
A malformed downstream line closes the connection, preserving any send already started. Malformed argument
shape is distinct from an unauthorized well-formed operation. Preserve raw byte, depth and admission limits
when checking original messages. V1 retains its M2 wire behavior. No untrusted scope marker survives ingress.

| Operation | Required decision before effect | What to observe |
| --- | --- | --- |
| Registration and profile | Exact settings, provenance, profile, mode and hint checks | Refusal before child start, authentication, negotiation or tool traffic |
| Start or reuse synth | At least one effective downstream grant for this session and a currently authorized purpose, valid launch binding, live scope and Job | At most one allowed launch per process, no retry after failure. A local run permission alone never starts synth |
| Negotiate | Same owner and startup decision, permitted protocol control and phase, live deadline and budget | Account each attempt. Protocol version negotiation never changes policy |
| Authenticate | No credentials in v1 or v2. Test-only typed identities must satisfy R5 before mock binding or use | No authentication exchange in the shipped Gateway. No cross-identity receipt in the simulation |
| G public list | Fixed G surface | Exactly the three M2 wrappers. Listing a wrapper grants no right to invoke it |
| G search and H list | Effective server before every page, then effective tool and compatible presentation | Empty projection means no start, list or call. No hidden entry, count, cursor or schema |
| G definition | Authorized pair before metadata lookup, same projection at publication | Denied or unknown gives the existing indistinguishable denial, with no metadata send on policy denial |
| G run entry | Explicit local grant for v2, fixed mode, original input, Job and readiness checks | Policy denial gives AuthorizationDenied without a run or child. The core independently validates fixture bytes before any Worker |
| Core create, resume and first `run` handoff | Recheck the same G permission, run owner, stop and deadline at each R6 boundary | Measure creates, resumes, handed-off bytes and waits independently. Never splice a cancel into a broken frame |
| Announce to core | Unique effective downstream pairs only, then the two existing reserved discovery pairs | No grant IDs or trusted labels on the wire. No inference of authority from an announcement |
| In-code discovery | Current owned relay and run, reserved pair, same search or definition decision using parent scope | Existing discovery response, send accounting and denial mapping. Unknown reserved names never dispatch |
| Relayed tool | Current owned run and call, exact effective tuple and arguments | Denial before send is not_dispatched with AuthorizationDenied. A pair blocked in the core cannot be forwarded |
| H direct call | Exact H name mapped to the registered pair, live session, matching tuple, arguments and target | Unauthorized well-formed request and unknown tool both get the same -32602 unknown-tool error, with no downstream effect |
| Final send or cancel | R6, including inside the asynchronous writer | No duplicate effect or stale owner, no new authority at the queue boundary |
| Publish a result | Same owner and R6 final check at the Host or relay writer | An unpublished success can still be suppressed or replaced. Never retract a committed frame |
| Resources, prompts and unknown methods | Existing non-support | No advertised capability or forwarding. Keep the existing protocol response |

Keep [G/H input and denial behavior](../../specs/gateway.md#104-tools-per-mode) and the
[relay mappings](../../specs/gateway.md#116-reserved-discovery-id-routing-authorization-and-accounting) elsewhere.
For H, classify structural invalid arguments under the existing error rule. A valid object that does not match
the permitted tuple is a policy denial. An explicitly authorized local fixed G run
does not require an effective downstream grant. In that case only the reserved discovery pairs are announced
and there is no downstream permission. No real or unrestricted code is added.

The local grant authorizes submitting the bounded §11.9 input to the fixed core **for validation**.
The Gateway keeps its schema, input cap and Job checks. For a well-formed v2 G request missing this
grant, refuse with `AuthorizationDenied` before core creation, with no `run` object. In v1, or v2
with the grant, only the core decides fixture membership. Under otherwise valid conditions, a
well-formed in-limit unlisted input reaches one core unchanged. It returns `rejected`, `InvalidRequest`,
stage `Validated` with zero latch, probe, preparation, Worker or synth effects. Never copy the hash
allowlist into the Gateway or treat local admission as execution permission.

**Catalog and metadata.** The reviewed executable and the fixed compiled catalog define meanings. In v2 a list can
only subtract from the visible set. Validate the authorized subset against the reviewed synth schema, reject
duplicate returned identities across pages and never interpret annotations, result links or text as destinations.
Authorize each bounded continuation separately. Filter before matching, counting, sorting or constructing
a cursor. Keep the existing page size of 20 and the private, zero-TTL hints. Never cache across requests.
Use the fixed compiled descriptor for each eligible v2 entry after checking the returned identity and schema.
Do not expose, search or incorporate unrelated untrusted metadata. Emit only the permitted projection. For `echo`, constrain the input schema to one required string `message` with the currently
allowed values in stable order and no extra properties. For `slow`, require an empty object. Generate TS only
from the projected schema, under the original caps. Preserve H name encoding, metadata sanitation and
per-generation result handling. A direct H or relay call does not acquire permission from a list and needs no
prior lookup. Its authority comes from the fixed reviewed binding and the current exact operation decision.

In v2 a catalog mismatch for an effective entry, duplicate identity, tools change or uncertain binding stops
new sends on that binding and invalidates pending metadata. A definition missing from the returned catalog
keeps the existing AuthorizationDenied result. Its permitted metadata sends still count. Never publish stale metadata or automatically rediscover,
restart or retry. A tools change uses the existing MetadataChanged outcome where applicable. The invalidation is latched for this binding for the life
of the process. A future session must establish an approved binding from scratch. No mode-driven list change and no revival of an old scope.

### R5. Object identity and simulated authentication

**Local boundaries.** Keep [the launcher contract](../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection)
and the [core boundary](../../specs/gateway.md#112-process-chain-and-relay-transport). The v2 server is exclusively
the existing reviewed synth executable at its fixed location, without arguments, using the existing minimal
environment and handle list. No path or command from settings, protocol input or test metadata is executable.
Both versions retain the current launch checks and use R1 for the settings. Additionally v2 requires
the image proof below for both core and synth. Never change permissions, elevate or copy a policy.

**Common object proof.** For the R1 checks and the v2 image proof, use read-only, non-inheritable
handles. Pin ancestor bindings during resolution and use, reject reparse points at every component and
exclude conflicting writes or deletion of the file. Check the expected final path, volume and file ID,
type, owner and control on the opened objects. Require a single link to the regular file. Establish
that untrusted principals cannot write, replace, redirect, delete, delete a child, change ownership or
modify the policy of the relevant bindings. Account for inherited and effective rights. Restrict control
to the operator and trusted system principals. Missing proof on any component or an unsupported file
system refuses the operation. Neither a normalized string nor a separate open by name proves equality.
Keep the same bindings through the bounded read and stability check. No reopening to parse a version.
The trusted operator and system administrators are outside the adversary model.

**Additional v2 image proof.** Verify the approved installation and executable identity under the
same rules. Hold the exact fixed image binding through suspended creation and compare the actual
suspended process image to it before resume. Recheck the Job, launch authority and ownership at the
R6 boundaries. Preserve the retained startup slots and failure cleanup in §10.6. A discrepancy before
create gives zero launches. A failed proof after creation gives zero resumes and zero peer messages.
Record termination requests and observed exits separately. This checks local launch identity only.

**Synthetic-only identity model.** Use the same typed decision and effect boundary with a test-only supplier.
Represent two distinct synthetic servers, principal labels, tenant labels, audience labels and finite target
objects in memory. These labels are closed test values. No secret, URL, account, authentication flow, actual
file target or configurable mock backend exists. The request supplies no identity evidence. Bind one approved
principal, tenant, server, audience, tool, operation, target identity and generation together. A distinct server
with the same tool name cannot consume the decision. A mismatch or missing proof denies before the affected
operation. Use independent mock receipt counters to demonstrate this. Exclude test identities and constructors
from production inputs and shipped builds.

Simulate the target as an immutable identity plus generation with deterministic changes before resolution,
between check and use and at consumption. Authorize and consume the same binding. Exercise a changed final
identity, link or alias, case normalization ambiguity, an unexpected destination or redirect and unavailable
inspection. If a binding cannot be proven, withhold the effect. Neither a lexical match nor a later return to
the same name suffices. These controls test the policy contract and do not prove a real server's path, OAuth
or account enforcement. An unverifiable real tool remains excluded.

### R6. Ordering, cancellation and uncertainty

Reuse the existing request scopes, connection state, bounded pipes, one writer, counters, in-flight table
and stop controller. Keep a small per-scope, single-use decision for the **exact** next work message.
Bind method, normalized arguments or list cursor, policy, Host and route, connection generation, scope
serial, optional current run and relay call, and the expected operation. Never attach rights to a bare
request ID or a user-controlled metadata value. Strip all internal correlation data before sending.
A missing, stale, repeated or mismatched binding cannot substitute a different active owner. Revocation
means a binding invalidation, policy-generation change in the simulator, scope abandonment or termination.
Editing the operator file does not revoke a running snapshot. To withdraw a profile, stop its session and
use a newly approved snapshot. Never use the unchanged process as evidence of a reload.

These ordering rules apply to both formats. Keep the v1 tool contract and existing budgets. V2 adds
the exact grants and image proof. Separate three kinds of invalidation.

- A `tools/list_changed` notification in v1 invalidates only the affected request and any pending
  publication for it. For a G run this includes its shared downstream scope. Do not rediscover or
  continue sending work in that scope. Provided the transport is intact, a later independently
  authorized request can reuse the same connection. An idle notification grants no new permission.
- In v2 a tools change invalidates the entire binding under R4, even if idle. Withhold all later
  work on it, including work in new requests. A new session needs a new approved binding.
- A transport failure closes the connection for the process in either version. No automatic restart.
  In all cases retain any deliverable owned cancel. A synth invalidation cannot itself grant, revoke
  or extend the independent G entry permission.

**Where work starts.** Validate original input, operation, profile, mode and budget before lazy startup.
A refusal here charges admission and input only. It creates no child or protocol message. Order the Host
guard's accepted cancellation and shutdown with the effect checks below. Consult the current stop state
at the boundary even if the handler or watcher has yet to run. Check the owner, applicable authority,
invalidation, current time and remaining budget again after a wait and at each boundary. Use a single
ordering for each competing decision and effect. Do not insert an await or queue hop after the final
check. Never hold a synchronous lock across an await. A blocked writer must not delay a stop decision.

**Children.** Check before each suspended create and separately before each resume. Bind the selected
profile, current request, unique run for core or startup owner for synth, and approved image. Core also
needs G and the local permission under R4. Synth needs the effective downstream purpose. A stop that
wins before create means zero creates. If it wins after create and before resume, never resume or
send. Terminate and observe the suspended child under §10.6, retaining its slot on uncertain exit.
A failed synth start closes the latch. Check the negotiation owner and permitted phase on each handshake
write, including the existing legacy negotiation. It cannot repeat work or select a settings format.

**What the Windows writer knows.** Apply this model to the real `ChildStdin` and Host stdout
adapters as well as their test equivalents. Order the decision at the last point at which the Gateway can still withhold the bytes.
Keep these four observations distinct.

| Observation | Meaning |
| --- | --- |
| First nonempty write poll | One attempted write. A pending poll adds no bytes from that buffer |
| Positive `poll_write` return | Irrevocable handoff of that prefix to the adapter. Advance the offset once |
| Successful flush after full handoff | Completion reported by the adapter for that frame |
| Matching raw reply or independent test receipt | Separate evidence of the peer's behavior |

On Windows the pinned Tokio adapter can copy bytes and schedule a blocking write before returning a
positive count. Those bytes may reach the pipe after a stop. A later pending poll or a dropped future
cannot recall them or prove that a handle was closed. Recheck the owner before every further handoff of
work. Once stopped, submit no more work bytes. Already handed-off bytes remain potentially effective.
Never infer physical delivery, non-delivery, EOF or child exit from a poll, flush, drop or cancel.

Keep one bounded writer owner per child kind until pending writes have settled. Observe the original
adapter, including any pending flush. A closed binding rejects new work immediately. Supervise
possibly outstanding I/O and the process separately. A failed or unobserved drain forbids binding
reuse. While an earlier writer may still hold pending bytes, refuse another start of that kind
(`VerificationFailed` for core and `ServerUnavailable` for synth). Do not accumulate orphan tasks
or wait past existing shutdown or backstop bounds. Missing completion evidence stays uncertain.

**Core transport.** Preserve [§11.3](../../specs/gateway.md#113-relay-frames-phases-handshake-and-versioning).
Resume, valid `hello` and queued `run` are pre-run. Recheck the G decision, run owner, stop, applicable
deadline and frozen frame at the relay writer. Order the check, poll and progress update together.

- With proven zero handoff of `run`, a stop, expiry or failure discards the frame irreversibly. After
  resume terminate and observe the core under the pre-run rules. Zero `run` bytes and zero relay cancels.
  Keep the existing Host cancellation, pre-run failure and shutdown outcomes.
- The first handoff, even of one length-prefix byte, makes the run active. Treat uncertain progress
  as active too. If a stop wins before full handoff, withhold the remainder and request closure of
  relay input. Do not depend on immediate EOF. Never splice a cancel behind an incomplete or uncertain
  frame. After a full handoff, allow the pending flush to complete and send the one applicable cancel
  in order on a usable relay. On failure close it. In every active case keep the possible-Worker
  assumption, independent process supervision, wait and §11.8 backstop. No early kill, replay or reset.

**Relay call order.** Keep the [one-call rule](../../specs/decisions.md#d-14) distinct from Host
admission, downstream receipt and publication. Before admitting `started` or bridge work, require a
fully handed-off `run` and the §11.3 frame order. Classify an early frame by the current pre-run or
active phase. Reserve the bridge slot at ingress of the first valid `tool_call`. Order the reader's
acceptance of each complete frame against the writer's progress before asynchronous queueing. A
stalled consumer cannot turn an early second call into a valid one. Keep the slot through dispatch,
result enqueue and partial publication until the **last** byte of that `tool_result` has been irrevocably handed off. Keep any earlier writer and
flush ownership separately. The next strictly increasing call can then enter under existing live
run checks even while flush observation is pending. Never interleave the frames on output.

A second call before complete handoff is a relay violation, even if its ID increased. Never
start or dispatch the second call. Preserve the first effect state, abandon pending
work and follow §11.3 with `VerificationFailed` and the one `cancel{violation}` on a usable relay.
An unpublished first result is discarded. If already partially published, finish only that immutable
result within the existing bounds before the violation cancel. On failure request input closure
without splicing or replay. Drain under the active rules and never reopen admission after a violation.
A stopped or abandoned slot cannot pass to a new call or run. A terminal core result still follows
§11.3, including abandonment with no further call.

**Synth transport.** Prepare the complete bounded line including the delimiter. Compare the actual SDK
message with the single-use decision at the final writer. Serialize that check, the first nonempty
`poll_write` to synth stdin, accounting and progress with invalidation, stop, abandonment and guard
receipt. A withheld operation wakes its owner with bounded failure.

- Before the first poll, loss of authority gives zero send charges and zero handoff. The first poll
  counts as §10 send start even on pending, zero or error. Bind the wire ID, consume the decision,
  charge once and reserve one cancellation for a tool call. Count discovery and negotiation separately.
- Continue only that immutable line from the saved offset for its live owner within its budget.
  If work loses authority after only pending polls and zero handoff is proved for the whole line,
  atomically discard it. Retire the ID, keep the send charge and conservative `outcome_unknown` for
  a tool, release its reservation once and send no cancel for an ID never handed off. This qualifies
  §10.8's cancel rule. Reject any later queued copy. On an otherwise healthy connection this does not
  break framing. V1 permits a fresh request after request-local invalidation. V2 retains its binding
  block after a tools change. Failed negotiation still closes the connection.
- A zero-byte **completion** on a nonempty write, an I/O error, uncertain progress or interruption
  with a positive partial handoff closes the transport. A pending poll after a prefix is still partial.
  No refund, replay, following line or cancel. Retire any reservation once on closure.
- After full handoff an interrupted outstanding call owes one cancel against its original reservation
  on a usable channel, including after expiry or invalidation. Finish any pending flush before the
  cancel. Use the existing bounded cancel write window for both drain and cancel, subject to the
  existing transport and shutdown limits. The work deadline cannot revive work or erase this separate
  cancel obligation. Never reset a deadline. A failed or stalled drain closes the binding with the
  cancel undeliverable. A broken cancel also closes it. Never replay either frame.
  Check the matching session, connection, generation, operation, ID and reservation at the cancel writer.
  Cancel cannot start new work or reconnect. Suppress duplicate, unknown or completed targets. Release
  the reservation once on guard receipt, cancel commitment, proven zero-handoff retirement or terminal
  closure. A waiting Host cancel frees its slot without a send.

**Outcome order.** Keep a bounded receipt for the exact session, connection generation, scope serial,
operation, relay run and call when present, and wire ID. At the guard, accept only a complete matching
JSON-RPC response or error to a fully handed-off request, within the receive cap and deadline before
abandonment or invalidation. Record acceptance before SDK decoding or waking the consumer. Keep it until
the owning operation settles, including abandonment. A valid response can precede observed flush completion.
Keep such a receipt even if a subsequent flush fails. A negotiation, page or earlier call cannot supply a
tool receipt. Keep discovery accounting and its separate §11.6 result mapping.

| First decisive event for a downstream tool call | H call state and G downstream state | Consequence |
| --- | --- | --- |
| Refusal or stop before send start | `not_dispatched` | Zero tool sends, no cancel |
| Interruption after send start before acceptance | `outcome_unknown` | No retry. Discard late replies without rewriting the state |
| Complete accepted reply before interruption | `response_received` | No cancel for that call. Preserve receipt through consumer abandonment, decode or presentation failure, expiry and list changes |

Preserve [H errors](../../specs/gateway.md#108-results-errors-and-effect-state) and the
[G ledger](../../specs/gateway.md#116-reserved-discovery-id-routing-authorization-and-accounting).
Use the receipt in both paths even if only the stop handler settles the call. Never reconstruct it from
aggregate sends or an SDK error. The core may independently record `cancel_requested`.
A cancel cannot prove the effect stopped. Preserve deadlines, late-message handling and original caps.
Retire every unused decision on termination.

**Which result to publish.** A live Host or relay owner may still receive a bounded terminal error
after loss of downstream permission, a closed binding or an expired work deadline. Returning an error
requires no new synth grant. It needs the original local owner, correct correlation, an open output
route and its existing frame, byte and write limits. Never suppress a required error merely because
another downstream send would be forbidden. Apply the receipt table independently to H tool state
and G tool outcomes. Keep the §11.6 discovery mapping and §10.8 Host error forms.

| Ordered event before publication | Disposition for that owner |
| --- | --- |
| Host cancel or session end, or an actual run stop for the relay | Suppress the unsent reply for that work. Preserve the ledger, run cleanup and applicable stop path |
| No accepted tool receipt when a downstream deadline, cap or tools change wins | `Timeout`, `ResourceLimitExceeded` with existing limit accounting, or `MetadataChanged`, respectively |
| No receipt when the synth pipe closes or its write or flush fails | `ServerUnavailable` for the closed connection. Keep `ProtocolError` for incompatible negotiation or a separately classified protocol refusal |
| Complete tool receipt, then SDK timeout or closure before it delivers a variant, including closure from a failed flush | `UnsupportedFeature` with `response_received` under the existing mapping |
| Complete tool receipt, then a delivered variant | Use the existing supported result, sanitized JSON-RPC error or fixed presentation error. Plain connection loss or failed flush after delivery closes the binding for future work but does not retract the available tool reply |
| A tools change or cap trip after receipt, before SDK delivery or while success awaits publication | End that operation with `MetadataChanged` or `ResourceLimitExceeded`. Keep a received tool's `response_received` state |
| A discovery fetch loses its binding before publication | Discard stale metadata. Use `MetadataChanged` on invalidation, `ServerUnavailable` on transport loss or the existing classified fetch error. A metadata deadline gives `Timeout` |

Order terminal causes with the writer. The first classified error stands. A later owner stop before
publication still suppresses the output. On a simultaneous tools change and cap trip preserve the
existing tools-change priority, then limits, then work timeout. A valid complete reply that the SDK
cannot decode keeps `UnsupportedFeature`. An actual protocol refusal retains its own code.
The work deadline governs acquisition and preparation. If it expires during preparation after SDK
delivery, replace pending success with `Timeout`, keeping the prior receipt. Once a result has been
prepared in time, the separate output budgets and publication checks govern its delivery.
Never extend a work deadline. For G the narrowed downstream deadline can produce a `Timeout` tool result while the relay is live.
It is distinct from a stop of the run, the core's own decision and the §11.8 backstop. Never promote
a per-call code to a run error or rewrite the outer run and cleanup outcome.

**Publication of results.** Guard receipt and outgoing publication are different decisions. Carry bounded
internal ownership through the SDK and output queue to the actual Host writer and through the relay
queue to the `tool_result` writer. Check the operation serial, binding generation, stop and invalidation
at the first irrevocable handoff of the specific result, including a delimiter or frame prefix.
A queued response, SDK completion or initial pending poll has not published anything. Keep this check
and progress ordered against stop and invalidation. Bind the queued result to the original internal owner.
Never bind a stale response to a later use of a Host ID. Use existing bounded slots, distinguish
control responses and refuse ambiguous ownership. Keep downstream IDs unique throughout the process.
Respect the [modern outstanding-ID rule](https://modelcontextprotocol.io/specification/2026-07-28/basic)
and the [legacy session rule](https://modelcontextprotocol.io/specification/2025-11-25/basic). Do not
introduce a history of Host IDs or treat a Host ID alone as a session credential.

- Use the table above for unpublished replies, including successes already queued. When rechecking
  a failure or replacement, validate only its original local ownership, correlation, stop state,
  safe presentation and output limits. A matching downstream binding can be closed. If no result
  bytes were handed off, a usable relay can still carry its applicable run cancel.
- The first positive handoff commits the result for publication. A later event cannot replace it.
  On a list change alone, finish the same frame within existing bounds. A late Host cancellation
  after Host reply commitment is a completed-request cancel. Session end stops Host output.
  For a user, deadline or shutdown stop during relay publication, apply the active `run` rule.
  The second-call violation above has its own ordering. With a partial handoff, withhold the
  rest, request closure of relay input and keep the active wait. With full handoff, flush then send
  the applicable cancel on the usable relay. A broken writer or uncertain progress closes the affected
  output without appending a frame. Never replay, expose a second result or assume complete reception.
  Free each admission slot once the handler and its output disposition have both settled.

### R7. Protocol, lifecycle, resource and privacy limits

- Preserve both pinned MCP revisions on both sides independently and all existing generation-specific
  vectors. Keep [the current caps](../../specs/gateway.md#107-io-guard-admission-and-budgets) and
  [the run deadlines](../../specs/gateway.md#118-budgets-and-the-deadline-composition). One active request,
  32 waiting, one owned downstream operation at a time and at most one synth connection. Use the existing
  32-message downstream cap including reservations. Every discovery page is charged. No separate authorization
  queue, nested quota, reset, cross-request definition cache or lifetime history.
- Prevent partial success on budget failure. Count all bytes before conversion. Reuse the existing terminal
  effect rules on malformed replies, output limits, cancellation and unsupported result variants. No policy
  or workflow change to permit a retry of an unknown result.
- Keep the original fixed stdio startup, parent Job, handle restrictions, cancellation, cleanup and uncertain
  lock policy. No new production backend, endpoint, connection protocol, actual path tool or credential.
  No change to the CLI, Worker, IPC, sandbox, core allow checks or relay framing. Existing synthetic version
  1 fixture and smoke settings remain untouched.
- Retain [the bounded local record format](../../specs/gateway.md#1011-local-records-and-the-host-smoke).
  No new policy data in records. The existing historical Host observation says nothing about a v2 policy.
  Diagnostic output and denials contain no arguments, private target or permission lists, raw exceptions,
  identity labels or path data. Internal test counters use closed categories only. No diagnostics leave the
  machine. Review public material separately from ignored evidence.

### R8. Evidence, release gates and reference points

N-10 needs all rows of the following matrix. A passing design audit is distinct from implementation,
test evidence and authorization of a real connection. Missing fixtures, absent positive controls, contradictory
results, an uncertain effect, failed observation or an unexercised mandatory path cannot count as a pass.
An expected `outcome_unknown` qualifies only with independent evidence of what the mock received and no
retry. Evidence for one revision or profile cannot stand in for another.

Use [client guidance on Code Mode](https://modelcontextprotocol.io/docs/2026-07-28/develop/clients/client-best-practices),
the [MCP tooling rules](https://modelcontextprotocol.io/specification/2026-07-28/server/tools),
[version model](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning) and
[stdio cancellation semantics](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation).
The [HTTP authorization contract](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)
and [resource identity guidance](https://www.rfc-editor.org/rfc/rfc8707.html) inform the synthetic
separation tests only. The [earlier generation](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)
retains its own wire rules. Strict duplicate handling is a local decision consistent with the interoperability
concerns in [RFC 8259 §4](https://www.rfc-editor.org/rfc/rfc8259.html#section-4).

## Acceptance criteria and assertions

Each future test name below belongs to the [plan](plan.md). Observe starts, resumes, negotiation, mock
authentication, every list page, tool writes, recipient effects, cancels and terminal outcomes separately.
Use a positive counterpart through the same path. An expected denial alone never proves a working test.

| Criterion | Test | Input | Expected | Must not |
| --- | --- | --- | --- | --- |
| AC-1 | N10-01 settings | Both formats, missing origin, changed file or ancestor, mixed, oversized or invalid inputs | Only the explicitly selected valid format starts | Retry another schema or create a child on refusal |
| AC-1 | N10-02 modes | Operator and project launch controls, both Hosts, modes and revisions, contradictory and absent hints | Fixed separate surfaces and correct refusal or UNVERIFIED result | Infer privilege from identity or switch modes |
| AC-2 | N10-03 intersection | All combinations of five allow or deny factors, disjoint targets, empty ceilings | Only the exact allowed tuple is effective | Combine a name from one layer and a target from another |
| AC-2 | N10-04 run authority | Local grant on or off, unlisted input, empty downstream grant set, stop at create, resume and first fake core write | Only an authorized G request can reach the fixed core adapter | Announce an ungranted downstream pair or permit an H run |
| AC-3 | N10-05 discovery | Both G routes, H list, filtered pages, repeated returned identities, changed metadata | Equivalent projection and separate v1 request and v2 binding invalidation | Reveal a denied definition or publish an invalidated list |
| AC-3 | N10-06 direct and relay | H direct and fake G relay, allowed, denied, reserved and premature calls | One permitted effect, zero on denied paths, no second effect until full handoff | Use an announcement as authority or bypass the final guard |
| AC-4 | N10-07 arguments | Two echo values, empty delay, malformed and duplicate members, arbitrary metadata claims | Exact decisions before startup and before the write | Accept a broader object or a peer scope marker |
| AC-4 | N10-08 identity | Same tool name on two mock principals, tenants, audiences and servers | Only the correctly bound mock can consume its decision | Create a real identity or send across recipients |
| AC-4 | N10-09 target | Fixed local proof and simulated final-target changes, aliases and missing evidence | Verified binding used once or no effect | Accept a name-only check or resume a mismatched child |
| AC-5 | N10-10 scheduling | G and H, stopped owner, pending and partial writes, both reply and stop orders | No stale handoff or early second call, one cancel at most and stable final state | Reassign a decision, refund a send or retry |
| AC-5 | N10-11 limits | Page and message limits, cancellation reservation, timeout, closure, late or unsupported reply | Original caps, explicit failure and preserved receipt or uncertainty | Grow an unbounded queue or convert a failed presentation into success |
| AC-6 | N10-12 evidence | Complete path matrix, settings and public-text controls, baseline and final checks | Redacted evidence, preserved inputs and independent review | Infer an unobserved PASS or authorize M4 |

## Contracts changed

This proposal would add a v2 section to [gateway](../../specs/gateway.md) and a synthetic N-10 matrix to
[conformance](../../specs/conformance.md). It would also clarify §§10–11 for both formats. R1 requires
the common origin proof. R6 defines write, receipt, failure and result ordering, the zero-handoff
exception to cancel delivery, and refusal of new starts while the old writer remains unsettled.
The implementation would document any separately approved
Windows feature boundary in [workspace](../../specs/workspace.md) and keep both READMEs aligned. These
documents are future implementation targets. The current change has no live contract or product effect.

## Preservation

Retain [product R-08, R-09, R-11, R-12, R-13 and R-16](../../specs/product.md#8-requirement-ids),
the [M2 synthetic contract](../../specs/gateway.md#10-m2-first-change-synthetic-gateway-contract), the
[relay](../../specs/gateway.md#11-m2-second-change-run_code-relay-contract), the
[standalone mock](../../specs/run-code.md#4-mock-broker-registration-and-authorization) and the
[IPC states](../../specs/ipc-protocol.md#5-errors-and-result-status). Preserve all Native exceptions and
the separate sustained-use hold. A passing future N-10 review still requires a separately approved M4
policy before any real server, account or target is used.
