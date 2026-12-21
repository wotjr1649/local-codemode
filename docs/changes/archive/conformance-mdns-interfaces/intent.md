# Intent: Join the mDNS receiver on every interface
Status: draft

## Problem

The `network-loopback` DNS sub-item ([conformance §4](../../../specs/conformance.md#4-per-case-verdict-rules)) needs the Host control label to reach the harness mDNS receiver, otherwise the item is BLOCKED. The receiver joins 224.0.0.251 with the interface address 0.0.0.0, which Windows maps to one default multicast interface of its choosing ([ip_mreq](https://learn.microsoft.com/en-us/windows/win32/api/ws2ipdef/ns-ws2ipdef-ip_mreq)). On a PC with a VPN adapter beside the physical one, the v0.2.0 release run saw no control label in two runs, while every Worker denial result stayed clean. A read-only diagnosis then showed that a receiver joined on the physical adapter's address saw the Windows DNS client's query, and a receiver joined on 0.0.0.0 saw nothing, independent of the interface metrics. The row stays BLOCKED and v0.2.0 cannot be published. Anyone running the release check on a PC with a VPN or other virtual adapter can hit the same block. RFC 6762 [§14](https://www.rfc-editor.org/rfc/rfc6762#section-14) treats each interface of a multi-homed host separately.

## Outcome

The receivers hear the DNS client's mDNS traffic on every interface that is up, over IPv4 and IPv6. The judgment stays as it is (a Worker label is FAIL, no control label is BLOCKED), and an eligible interface the receivers could not join is BLOCKED too. v0.2.0 is rebuilt from the merge commit and checked again.

## Affected users and systems

The Host side of the conformance harness in `codemode-cli`, Host-only helpers and one comment in the shared `net_os` declarations file, conformance §4, and the README network section (both languages). No change to the Worker's attempt, the product run path, the Gateway, the protocol or settings.

## Constraints

No elevation, capture driver or ETW session. A missing control stays BLOCKED (fail-closed). Reports carry counts, never addresses. Synthetic labels only.

## Decisions

- Owner, 2026-12-21 (UI): fix the harness only (minimal scope). A per-run network self-check stays out of this change.
- Owner, 2026-12-21 (UI): keep the version v0.2.0 and replace the unpublished draft after the merge; deleting the draft is asked separately at that point.
- Owner, 2026-12-21 (UI): add a README note on the residual risk of VPN or security software with broad Windows Filtering Platform permit filters.
- Owner, 2026-12-21 (UI), after the design review: cover IPv6 too (ff02::fb), and block on any eligible interface the receiver could not join. Microsoft documents no guarantee that two `DnsQueryEx` calls use the same interfaces or address family ([DNS_QUERY_REQUEST](https://learn.microsoft.com/en-us/windows/win32/api/windns/ns-windns-dns_query_request)), and RFC 6762 [§20](https://www.rfc-editor.org/rfc/rfc6762#section-20) treats IPv4 and IPv6 separately, so a control seen on one interface or family proves nothing about another.
- Proposal: join by interface index, once per interface and family, so that addresses sharing an interface cause no duplicate-join failure. The 0.0.0.0 join is dropped: its interface is one of those joined.
- Proposal: the `DNS_QUERY_MULTICAST_ONLY` flag is described by what the check observes (mDNS), not as excluding LLMNR, which the API does not guarantee.

## Open questions

None.

## Acceptance criteria

See [spec](spec.md) S5.

## Scope, exclusions, dependencies and permissions

In: the receivers, their report counts and verdict condition, the conformance §4 sentence, the README note. Out: a per-run network self-check, LLMNR receivers, the TCP timeout rule, a WFP diagnostic, the Gateway, the Worker attempt. Native runs and every release step need their own owner approval. The [release-0.2.0](../release-0.2.0/spec.md) S3 sequence restarts at step 1 on the merge commit.
