# Plan: Let the first H tool list collect every server within its bound
Status: draft

1. `guard.rs` `RequestBudget`: a per-step window (sends and received bytes counted from the step's start, capped at 8 and 1 MiB) that replaces the request totals while the list collects, enforced at the existing send and receive boundaries of the list's scope; at a step's end its link leaves the list's scope (the scope's joined connections drop it).
2. `downstream.rs` `collect_first`: open each step's window; drop the remaining-sends check; start the current step's link with the request-start capacity rule (one grace eviction, wait on `freed` up to `CAPACITY_WAIT` and the bound); a Full start ahead only defers. A link flag marks a collection start until a request uses the link; cleanup and the background step's skip follow spec S3.
3. Tests of spec S5 (lib, scripted peers, paused clock); adjust existing first-list tests whose expectations named the shared budget.
4. Contract text of spec S6 (server-scale S3, S6, acceptance 7; gateway §3, §10.4, §10.7, §12.7).
5. Gateway workspace fmt, clippy -D warnings, test (each exit 0); root workspace unchanged.
6. pY implementation review; fixes; owner-authorized H smoke rerun; then the owner's commit, PR, merge and v0.2.0 gates.
