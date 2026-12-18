# Plan: M3 peer death, split claims
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for review. Scope ends at documents; approval grants no Build or
execution authority.

## Files and order

1. These three drafts; check links, language and privacy. 2. Independent review of D1 to D6. 3. Later, on owner
authority: in the p6 section of `run.rs`, move `PeerDies` into the A2 predicate and pairing table, replace its
contradictory pairing assertion, add the D2 observation (`Bare::window`, its caller, `HistoryEnd`) and update the comment; then the §8.3.1 paragraph
(four to five, seven to six, the `PeerDies` exception replaced).

## Git

Base: the current feature branch; branch `<type>/m3-peer-death`, created only on owner request. Nothing is staged.

## Inputs and conditions

The approved earlier changes and the existing `eligible`. No new crate, tool or privilege.

## Commands and expected assertions

After a future Rust change, the checks of [AGENTS.md](../../../AGENTS.md), each exiting 0; no test removed or filtered.

## CI

None configured.

## Risks

D2's observation may not hold at the callback (the reader thread polls); then the selector fails with no retry credit,
and any fix beyond D2 returns to the owner. The adapter failure of `PeerDies` becomes OS-dependent. Undo: revert the Build diff.

## Dependencies

The owner's separate decisions for Git, Build, execution and hold release.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md) only.

## Decided

Owner: the split amendment and the retained C3 and busy-worker proofs.

## Rejected alternatives

- A missing error as a completion: it claims what was not observed.
- Holding the worker to order `PeerDies`: adds a job and changes coverage (p6 A5).
