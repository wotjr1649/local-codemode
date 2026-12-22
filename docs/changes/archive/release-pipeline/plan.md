# Plan: Release pipeline without a draft
Status: draft

## Git

Branch `maint/release-pipeline` from main 32a3d20. One PR holds these documents, their approval, the workflow and the contract edits. Commit, push, PR, merge, the environment and each workflow run have their own owner approval.

## Steps

1. Documents; independent design audit; owner approval recorded in `approval.json`.
2. `release.yml` (S1 to S4) and the contracts (S8).
3. Local checks of the S3 and S4 step 1 and 2 commands (S7); independent review of the diff.
4. Owner approval: create the `release` environment (S5) and read its settings back.
5. Owner approval: commit, push, and one run on the branch (S7). `publish` must be skipped.
6. Owner approval: PR and merge. The PR states the reviewed commit and the branch run.
7. The v0.3.0 gates of S6, each on its own approval. The archive of this folder goes into the pin PR.

## Commands and expected assertions

```text
git diff --stat main                       # only release.yml, the three contracts and this folder
gh workflow run release.yml --ref maint/release-pipeline -f version=0.3.0
gh run view <run> --json jobs              # build x2 and candidate succeed, publish skipped
gh run download <run> -n candidate         # four files; hashes equal the run summary and run 50923105876
gh release list; git ls-remote --tags origin   # unchanged by the branch run
```

No Rust, Cargo or `.cargo` file changes, so the six cargo checks of AGENTS.md do not apply.

## Risks

- The publish path is new and runs first on v0.3.0. Its checks run before the attestation. A cancelled or lost job can leave a draft (S6).
- A missing or unprotected environment: the S3 gate check fails the run before `publish`.
- A workflow file changed on `main` between the candidate run and the approval: the S4 check fails before the attestation; dispatch a new candidate.

## Evidence

Progress in ignored `.work/release-pipeline.md`; run IDs, hashes and check results in ignored `artifacts/release-pipeline/verification.md`.
