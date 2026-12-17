# Plan: M3 closed-reader order for the four held closure controls
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for independent review. Scope ends at documents.

## Files and order

1. These three drafts; check links, language and privacy. 2. Independent review of Z1 to Z10, first of Z8 (is the
device adequate for H4 and H5, and `PLAN_RELEASE`). 3. Later, on owner authority only: in the pipe section of `run.rs`,
add the routing wrapper, wire it into the four cells' closed variants, add the Z2a, Z3, Z4 and Z6 checks; then the §8.3.1
sentences.

## Git

Base: the current feature branch; branch `<type>/m3-closed-order`, created only on owner request. Nothing is staged.

## Inputs and conditions

The approved earlier changes. No new crate, tool or privilege. H2 to H5 stay held under B-4.

## Commands and expected assertions

After a future Rust change, the checks of [AGENTS.md](../../../AGENTS.md) for both workspaces, each exiting 0; no test
removed, ignored or filtered.

## CI

None configured.

## Risks

The gate's `PLAN_RELEASE` and the 64 KiB single-poll handoff are structural assumptions to be shown by a separately
authorized run; a miss fails the cell and returns to the owner. The Pool's native-handle capture is a precondition shared
with p3 and p4. Undo: revert the Build diff.

## Dependencies

The owner's separate decisions for Git, Build, execution and hold release.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md) only.

## Decided

Owner: one joint minimal amendment for H2 to H5 only.

## Rejected alternatives

- A two-outcome classification (completed or `BrokenPipe`): drops claim B and needs its own decision.
- Reusing `Observed` and its gate: its target-line test fits only H2, and its window inserts pendings.
- A new selector or a sleep to order closure: adds coverage and time the existing Pool already provides.
