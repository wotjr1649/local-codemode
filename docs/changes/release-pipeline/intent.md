# Intent: Release pipeline without a draft
Status: draft

## Problem

A release needs two runs of `release.yml` on the same commit: a dry run, then a real run that rebuilds everything and creates a draft. The draft's bytes are tested on the development PC, and a failed test means deleting the draft and starting again.

Observed on the nine runs so far (all successful, 10 to 14 minutes each):

- The draft run repeats the dry run. For the three commits compared (d09765c, 1434b05, b37e6ea) both runs produced the same three hashes. The four draft runs took about 50 minutes together.
- The build step is about 90 % of a run (779 s of 14.3 min in run 50923105876): a Worker-only build and two full builds, one after the other on one runner.
- The one job holds `contents: write`, `id-token: write` and `attestations: write` while it builds.

## Outcome

- One run per candidate. It builds the candidate twice in parallel, compares the bytes and waits. The owner tests those files and approves, and the same files are published without a rebuild.
- No draft to create, test or delete by hand, and no separate dry run.
- Nothing is attested, tagged or released before the owner's approval.
- Only the publish job has write permissions.

## Decisions

- Owner, 2026-12-22 (UI): improve the workflow before v0.3.0 is released; v0.3.0 is the first release that uses it.
- Owner, 2026-12-22 (UI): attest after the publication approval, not at build time, so a rejected candidate leaves no attestation, tag or release.
- Proposal: the approval is a required reviewer (the owner) on a GitHub environment named `release`. It is free for a public repository, and a run may wait up to 30 days ([limits](https://docs.github.com/en/actions/reference/limits)).
- Proposal: a version without a published release may be used again by the next candidate. This replaces the P5-14 rule that a failed conformance takes a new version. A published version is never reused.
- Accepted with this design: the candidate files are workflow artifacts of a public repository, so anyone who may read the repository can download them from the run until they expire. A draft's assets were not visible. They expire after 35 days, just over the 30-day approval window.
- Proposal: no build cache in this workflow. A cache restored into a release build is a known poisoning path ([zizmor](https://docs.zizmor.sh/audits/)).

## Scope

In: `.github/workflows/release.yml`, the `release` environment, the release sentences in workspace §1 and conformance §10, one decision row, and the release gates of v0.3.0 and later.

Out: product code, dependencies, the build commands and flags, the four assets and their names, what C-05, C-06, C-16 and C-18 require (only where the C-05 and Worker-only builds run changes), every Native and Host smoke requirement, a pull-request CI, an automatic `release.json` pin PR, and a marketplace listing.

## Acceptance

See [spec](spec.md) S7.
