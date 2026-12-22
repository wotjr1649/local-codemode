# Spec: Release pipeline without a draft
Status: draft

Implements the [intent](intent.md). The file stays `.github/workflows/release.yml`: the installer, the READMEs and published attestations name it as the signer workflow.

## S1 Run and jobs

Trigger: `workflow_dispatch` with the one input `version` (X.Y.Z). The `dry_run` input is removed. Top-level `permissions: contents: read`. Every `uses:` is pinned to a full commit SHA. No cache is saved or restored.

| Job | Runner | Permissions | Purpose |
| --- | --- | --- | --- |
| `build` (matrix `release`, `rebuild`) | `windows-2025` | `contents: read` | Two independent clean builds in parallel |
| `candidate` | `ubuntu-24.04` | `contents: read`, `actions: read` | Compare the two builds, check the publish gate, show the hashes |
| `publish` | `ubuntu-24.04` | `contents: write`, `id-token: write`, `attestations: write` | After the owner's approval: attest, verify and publish the same files |

A run on a branch other than `main` ends after `candidate`. That is the dry run.

## S2 `build`

The matrix uses `fail-fast: false`, so one failed build does not cancel the other's evidence. Both entries run today's steps unchanged in content: line endings as committed, checkout of the dispatched commit without persisted credentials, the version rule, the approved root lock pin, the pinned toolchain, the locked fetch, and the offline `--release --locked` build of both workspaces from the repository root. The tag check becomes simpler: any existing remote tag `v<version>` is an error, because the publish job is now the only step that creates the tag.

- `release` builds with the C compiler logging, runs the runner evidence of C-06, C-16 and C-18 on its own output, and uploads two artifacts: `candidate` (the three executables and `SHA256SUMS`, nothing else) and `release-evidence-<run id>`. Its evidence no longer claims C-05 or the Worker-only equality, which it does not see.
- `rebuild` first makes the Worker-only build, records its hash and deletes `target`. It then makes the full build, requires the integrated Worker to equal the Worker-only one (C-06), and uploads the artifact `rebuild` (its own `SHA256SUMS` and the Worker-only hash). This artifact with the S3 comparison is the C-05 and Worker-only evidence.

The artifact `candidate` has `retention-days: 35`.

C-05 is now two clean builds on two fresh hosted runners at the same workspace path instead of two builds in turn on one runner. Different runner image versions during an image rollout can make the hashes differ. That is a failed candidate, and a new run is dispatched.

## S3 `candidate`

1. Read `GET /repos/{owner}/{repo}/environments/release` and require a `required_reviewers` rule with at least one reviewer. A failed or empty read fails the job. Reason: a job that names a missing environment makes GitHub create it without any protection ([manage environments](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments)), and `publish` would then run unattended.
2. Download `candidate` and `rebuild`. Require the two `SHA256SUMS` to be byte-identical, `candidate` to hold exactly four files, and the three executables to match `SHA256SUMS`.
3. Give the text of `SHA256SUMS` to `publish` as a job output, and write the version, commit and hashes to the run summary.

## S4 `publish`

Runs only when `github.ref` is `refs/heads/main`, needs `candidate`, and names `environment: release`, so it starts only after the owner approves the waiting run. In order, stopping at the first failure:

1. Download `candidate`. Require its `SHA256SUMS` to equal the job output of S3 and the three executables to match it.
2. Require that the remote tag `v<version>` still does not exist, and that the `.github/workflows` tree of the run's commit equals the one on `main`. Reason: `GITHUB_TOKEN` cannot create a release whose target commit adds or modifies a workflow file relative to the default branch ([REST releases](https://docs.github.com/en/rest/releases/releases)). A failed query is a failure, never "no tag". These checks come before the attestation, which cannot be withdrawn.
3. Attest the three executables (`actions/attest`, `subject-checksums`), then require `gh attestation verify` with the installer's `--repo` and `--signer-workflow` values to pass for each one.
4. `gh release create v<version>` with the four assets, `--target` the run's commit and today's notes, without `--draft`. `gh` itself creates a draft, uploads the assets, publishes, and deletes that draft when a step fails ([source](https://github.com/cli/cli/blob/trunk/pkg/cmd/release/create/create.go)). This is GitHub's recommended order for [immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases).

There is no checkout and no build in this job.

## S5 The `release` environment

Created once, on the owner's separate approval, before this workflow reaches `main`: required reviewer the owner, self-review allowed (the owner also dispatches), administrator bypass off, deployment branch `main` only, no secrets. The approval of a waiting run is the owner's own act on GitHub. Agents do not approve it.

## S6 Release gates from v0.3.0 on

Each gate has its own owner approval, in this order. This list replaces the words "dry run, draft" and "draft bytes" in step 11 of the approved [install-layout plan](../install-layout/plan.md), whose documents stay as approved.

1. **Candidate run** on `main`.
2. **Release conformance** ([conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes)) on the files of `gh run download <run> -n candidate`. Before use, check that the run belongs to `release.yml` on the expected commit, that `candidate` succeeded, and that the hashes equal the run summary. Record the hashes with the `rebuild` and `release-evidence-<run id>` artifacts (C-05, C-06, C-16, C-18). No attestation exists yet.
3. **Host smoke** through the smoke copy of the plugin (`path` entries for the same files). The hook compares only the version, not the bytes, so first uninstall any installed copy of that version, and count the smoke only after the three installed files have the recorded hashes.
4. **Publication.** The recorded run, commit and three hashes equal the tested ones; the owner approves the waiting job. Afterwards check that the tag points at the run's commit, `gh release verify`, `gh attestation verify` and the hashes of the publicly downloaded assets.
5. **Pin PR** for `plugins/local-codemode/release.json`.

A candidate that fails a gate is rejected on GitHub: no draft, tag or attestation exists, and the next candidate may use the same version. An attestation exists only when `publish` failed after S4 step 3; it stays public. Test evidence belongs to the three hashes, so it stays valid for a later run that produces the same three hashes (for example after the 30-day limit). After a failure inside `publish`, first read the releases (drafts included) and the tag. `gh` removes its draft only when it can still report the error, so a cancelled or lost job can leave one, and deleting it needs the owner's approval. When nothing was published, only that job is re-run on the same artifact, within 30 days of the run; a fault in the workflow file itself needs a new candidate run.

Limit: the installer's real download of the new version can be checked only after publication, because the release URLs do not exist before it. A published version is immutable, so a defect found there needs a new version. This limit exists today as well.

## S7 Checks

| Criterion | Check | Must not happen |
| --- | --- | --- |
| The build is unchanged | `git diff main` touches no file under `crates/`, `Cargo.toml`, `Cargo.lock`, `.cargo/` or `rust-toolchain.toml`; the branch run gives the three hashes of run 50923105876, or the two run logs name different runner image versions | A changed build command or flag |
| Two builds are compared | The compare commands of S3 run locally on synthetic files: equal passes; a changed sum, a changed executable, a missing file and an extra file each fail | A pass on any of the four |
| No unattended publication | The gate check of S3, run locally, fails on the absent environment (before S5) and on synthetic replies without the rule and with an empty reviewer list, and passes after S5; the review confirms that the checked name and `publish.environment` are both `release`; the settings read back after S5 equal S5; the branch run shows `publish` skipped | A release, tag or attestation from a branch run |
| Only the tested bytes, a free tag and unchanged workflow files | The S4 step 1 and 2 commands run locally with matching input and with one mismatch each: other sums, a changed executable, an existing tag, a failed tag query, another workflow tree | A pass on any mismatch |
| Least privilege | Review: write permissions only in `publish`, which has no checkout and no build | A write permission elsewhere |
| Time | The measured duration of the branch run is reported (estimate: about 9 minutes) | |
| Publish path | First run on v0.3.0, owner-approved; NOT_RUN until then | A claim that it works before that run |

## S8 Contracts

- [workspace §1](../../../specs/workspace.md#1-actual-root-layout): the sentence "the workflow only creates a draft" becomes the S1 and S4 rule: the workflow publishes only the tested candidate files, after the owner approves the `release` environment. In the same section "and never publishes" (the sentence on the one planned workflow) gets the same rule.
- [conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes): "draft" becomes the candidate artifact in the introduction, the C-05 and clean-environment rows, the direct-TCP paragraph and the order paragraph; C-05 names the two parallel runners; `gh attestation verify` moves after publication, with the run check of S6 item 2 in its place.
- [decisions](../../../specs/decisions.md): a new row D-18 with the two owner decisions, the version rule and the visibility of candidate files. It supersedes two parts of P5-14 (archived p5-distribution): the draft, and the new version after a failed conformance.
- Archived documents stay unchanged.
