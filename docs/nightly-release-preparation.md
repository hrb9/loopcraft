# Windows, Linux and macOS release-ref nightly: supervised manual go-live

**Enabled for supervised manual runs, not yet qualified.** The producer (`nightly.yml`, main) and the
signer (`nightly-sign.yml`, release) keep only their exact context guards and run when one of the reviewed
manual actors dispatches them. There is no schedule and no automatic dispatcher yet. The installed policy
[`.github/nightly-signing-policy.json`](../.github/nightly-signing-policy.json) uses the v3
policy schema (`craft-nightly-release-policy/v3`). Its `producer_workflow_id` is currently `null`
because `nightly.yml` has not yet landed on `main`; once merged, populate it by reading:

```bash
gh api repos/storytold/loopcraft/actions/workflows/nightly.yml --jq .id
```

The callers pass no platform secrets. The unsigned reusable caller's maximum OIDC/attestation
permissions are for its isolated attester; its compiler narrows to contents and Actions read
only, with no OIDC, attestation write, release environment or platform signing secrets.
Shared tooling is pinned to `605d58766e8f536564da8fc81d3676ac86816dea`, the `craft-common-actions`
main commit that merged [#339](https://github.com/storytold/craft-common-actions/pull/339) (bounded
lineage compares and an issue reread at the end of candidate admission) on top of
[#342](https://github.com/storytold/craft-common-actions/pull/342) (policy v3, the `platforms` input
and the Linux and macOS legs). Both callers name it in `uses` and `tooling-revision`. A pin is reviewed
source availability, not provider, queue, native signing or crypto qualification.
Existing stable workflows are unchanged.

**First runs.** Once `producer_workflow_id`, `candidate_policy`, and platform nightly packaging
scripts are in place and promoted to `release`, the first runs are manual dispatches in this order:
`nightly.yml` on `main` (only a listed manual actor passes the producer's plan step), then
`nightly-sign.yml` on `release` with that producer run ID and attempt, by a listed manual actor.

**Manual actors.** `bflatastic`, `dylanmtaylor`, `echelon`, `FredApps` and `skylartaylor`, in the
producer's `manual-actors` and the policy's `manual_actors`. The list mirrors the `release-managers`
team (id 19837241), leaving out `echelon-robot`; update it by PR in both places when the team changes.

**Platform rows.** The producer caller lists
`platforms: '["windows-x86_64","linux-x86_64","macos-aarch64"]'` on its single job: one producer
run builds every listed platform for one all-or-nothing release (one failed or skipped platform stops
that night's release), and the release-ref signer admits platforms only from the protected policy,
so there is no separate Linux or macOS caller job and the signer caller has no platform input.

## Installed policy values and their sources

Read on 2026-11-24; re-read anything that may have moved before the policy is promoted to `release`.

| Field | Value | Source |
|---|---|---|
| `repository_id` | `1420081607` | `gh api repos/storytold/loopcraft --jq .id` |
| `producer_workflow_id` | `null` (pending merge) | Read `gh api repos/storytold/loopcraft/actions/workflows/nightly.yml --jq .id` after `nightly.yml` reaches `main` |
| `producer_tooling_revision`, `signer_tooling_revision`, `producer_workflow_ref` | `605d5876…` (`craft-common-actions` #339) | The callers' pin |
| `manual_actors` / `automatic_signer_actors` | the five release managers / `[]` | `release-managers` team (id 19837241); equals the producer caller's `manual-actors` |
| `max_age_seconds`, `max_artifact_bytes` | `86400`, `2147483648` | Go-live checklist |
| `platforms` | three rows | Storytold / Learning Machines stable signing identities (`windows-x86_64`, `linux-x86_64`, `macos-aarch64`) |
| `candidate_policy.required_workflows` | `[]` (pending CI setup) | Populate with always-run `main` push workflows before promoting policy to `release` |
| `candidate_policy.sonar` | `storytold` / `storytold_loopcraft`, app `12526` | Storytold SonarCloud convention; verify against `sonar-project.properties` and main analysis before promoting to `release` |

## Ownership and interface

- `.github/workflows/nightly.yml`: default-main registration of the unsigned producer, named
  `LoopCraft unsigned nightly`, enabled for manual dispatch by `manual-actors`; no signing secrets
  may be passed or inherited.
- `.github/workflows/nightly-sign.yml`: top-level release registration, enabled for manual dispatch,
  and identical on `main` and `release` after reviewed promotion. It rejects wrong repository/event/actual
  branch, including same-name tags. Its constant whole-run concurrency (`loopcraft-nightly-release`) is
  distinct from stable, cancellation is off and `queue: max` must be hosted-qualified. The caller itself
  passes no credentials; only the shared callee's sign jobs bind the `release` environment.
- Shared reusable entrypoints are `nightly-unsigned.yml` and `nightly-release.yml` in
  `storytold/craft-common-actions`. Both must resolve to a **real reviewed public immutable commit**;
  the defining workflow SHA and tooling input must match.
- `packaging/windows/sign.ps1 -Required` is the app-owned Windows adapter, invoked only from the
  immutable **release execution SHA** checkout.

## Local regression checks

`python3 packaging/nightly-release-tests.py` verifies the nightly caller workflows and installed
v3 policy contract:

- Exact context guards on `nightly.yml` and `nightly-sign.yml` (reading all `if:` forms and
  continuation lines).
- No registered nightly schedule.
- No cache actions, cache setup options, `environment:`, or `secrets:` in the app-owned callers.
- Literal root serialization on `nightly-sign.yml` (`loopcraft-nightly-release`, `queue: max`,
  `cancel-in-progress: false`).
- Single shared immutable commit pin in both `uses` and `tooling-revision`.
- Exact `manual_actors` parity between `nightly.yml` and `.github/nightly-signing-policy.json`,
  and empty `automatic_signer_actors`.
- Valid v3 policy schema, platform list parity with the producer, trust anchor shapes, and
  candidate-v3 structure.
