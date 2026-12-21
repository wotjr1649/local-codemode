# Spec: Join the mDNS receiver on every interface
Status: draft

## S1 Receivers

- `net_os` (the declarations file the Host and the Worker share) gains Host-only helpers, loaded dynamically like the file's other calls:
  - `mdns_interfaces`: walks `GetAdaptersAddresses` (`AF_UNSPEC`, skipping the unicast, anycast, multicast, DNS server and friendly name lists) and returns, for each adapter whose `OperStatus` is up and whose flags lack `IP_ADAPTER_NO_MULTICAST`, its `IfIndex` when `IP_ADAPTER_IPV4_ENABLED` is set and its `Ipv6IfIndex` when `IP_ADAPTER_IPV6_ENABLED` is set. The eligibility test on (flags, status) is a separate pure function.
  - `shared_udp6`: the IPv6 counterpart of `shared_udp4` (`[::]:port` with `SO_REUSEADDR`).
- `mdns_receiver` binds one IPv4 socket (`shared_udp4(5353)`) when an interface is IPv4-eligible and one IPv6 socket (`shared_udp6(5353)`) when one is IPv6-eligible, both with multicast loopback on. It joins 224.0.0.251 once per IPv4 index and ff02::fb once per IPv6 index. The IPv4 join passes the index in the interface-index form of [ip_mreq](https://learn.microsoft.com/en-us/windows/win32/api/ws2ipdef/ns-ws2ipdef-ip_mreq): an address in 0.0.0.0/8 whose low 24 bits, in network byte order, are the index (index 257 is 0.0.1.1). An index of 0 or above 2^24 − 1 is never truncated or replaced by the default interface; it counts as a failed join. The conversion is a separate pure function. A socket that cannot be created counts as a failed join for each index it would serve. The 0.0.0.0 join is removed. One collector reads both sockets and counts labels across them.
- A failed lookup, no eligible interface or no successful join leaves no receiver: the control is false and the item BLOCKED, as today.
- Unchanged: the labels, the control query, the timing, the other verdict rules and the Worker's attempt (`mdns_query` and the shared `procs` behaviour; the Worker's fixed import set).

## S2 Report and verdict

- `host.target.mdns` gains `joined` and `join_failed` (integers, both families together) whenever the lookup succeeded, also when no join succeeded. No address, interface name or index is reported.
- The DNS sub-item is BLOCKED also when `join_failed` is greater than 0 or the counts are missing. `MDNS_ITEM` names the uncovered interface case. A Worker label at either socket remains a FAIL.

## S3 Contract

- [conformance §4](../../../specs/conformance.md#4-per-case-verdict-rules), network-loopback DNS: replace "(no `getaddrinfo`, LLMNR or unicast)" with "(no `getaddrinfo` or unicast; the flag does not by itself exclude LLMNR, and the check observes mDNS only)". The receiver becomes "receivers on 224.0.0.251:5353 and [ff02::fb]:5353, shared, multicast loopback, joined once on every interface that is up and multicast-capable, per enabled address family, with the joined and failed counts in the report". The verdict sentence adds "an eligible interface the receivers could not join is BLOCKED".
- The `DNS_QUERY_MULTICAST_ONLY` comment in `net_os` says the same (multicast-only query, no unicast; the harness observes mDNS).

## S4 README

In "Network isolation checks" of README.md, and with the same meaning in README.ko.md, one paragraph: the checks observe this PC's own network configuration; the mDNS receivers join every interface that is up, over IPv4 and IPv6, so a VPN or virtual adapter does not hide the control, and an interface they cannot join keeps the check blocked; software that adds broad Windows Filtering Platform permit filters (some VPN or security products) could weaken the AppContainer network block, and a release check proves the block only for the configuration it ran on.

## S5 Acceptance

1. A unit test of the index conversion gives 0.0.0.1 for 1 and 0.0.1.1 for 257 and refuses 0 and 2^24. A unit test of the eligibility function covers up and not-up status, `IP_ADAPTER_NO_MULTICAST`, and each of the IPv4 and IPv6 enabled flags.
2. Verdict tests: `join_failed` 1 with the control seen and 0 Worker labels gives BLOCKED with `MDNS_ITEM`; missing counts give BLOCKED; the clean case still passes; a Worker label still fails.
3. The report target test carries the two counts.
4. Root `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings` and `cargo test --locked --workspace --no-fail-fast` exit 0, with Native conformance tests ignored. The Gateway workspace is not touched.
5. An independent implementation review reports READY.
6. After the merge, each step on its own owner approval: release-0.2.0 S3 restarts at step 1. On this PC, with the VPN adapter connected, the network-loopback mDNS control is true with `join_failed` 0, or the run is recorded BLOCKED.
