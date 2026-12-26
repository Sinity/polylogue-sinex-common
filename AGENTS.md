# polylogue-sinex-common

Shared Rust crates and devkit for Polylogue and Sinex. Share a mechanism
only where its actual semantics coincide; do not bend either product's
domain to fit a generic interface. Each product pins an exact master commit.

## Design and engineering

[README.md](README.md) and crate READMEs/module docs own the shared
interfaces; the products own their behavior. Read affected consumers in
both products. Beads holds selected work and decisions. Keep documentation
and caller changes with the implementation.

One implementation per genuinely shared concept. Replace predecessors,
their callers, tests and docs in the same coherent change. Avoid redundant
representations, compatibility layers, speculative generality and repair
mechanisms. Ordinary open handles interruption. External input formats
remain evidence; preserve originals and paid outputs. No arbitrary input
truncation: use bounded streaming and continuations. Use plain names and
[docs/vocabulary.md](docs/vocabulary.md).

Tests establish observable behavior against independent expectations,
including both product consumers, real durability and property tests where
useful. Never adjust expectations just to pass, test obsolete names for
absence or duplicate a helper in its oracle. Tests live in their own files.
Measure actual resource/throughput tradeoffs; host tuning belongs to the host.

## Development and delivery

[Development](docs/development.md) owns commands, environments and local overrides.
Select packages and targets for the affected work. Verify actual behavior
through the relevant clients and retire disposable run data.

Change common and both callers as one batch. Branch from `origin/master`,
stage explicit paths, preserve other edits, commit why.
Master requires a signed `local-check` on the commit submitted for landing.
Use the queue for ready PRs. It checks the combined tree once and splits
only failed groups. Do not pre-verify each source head or create manual
integration PRs for routine batching. Passing every test
is not a merge prerequisite: the full check, fuzzing and the product matrix
run on master several times a day, and their failures become Beads issues
fixed forward. After a failure rerun only what failed.
Submit finished changes ready for landing. Keep incomplete changes in draft.
Use `cargo xtask land <n>` on the host and preserve protection. Do not wait
for a review phrase, a release window or approval from a second owner.
Address concrete review findings. Push a correction to the same ready PR
after a failed check. Rebase for actual conflicts.
PRs describe behavior, reasons, verification and any product
changes needed. Fix a broken default branch.

The [dependency guide](README.md#depending-on-this-repository) owns pins and
local linking. Link each affected product locally and unlink before
committing its lock. Check the affected behavior in linked products once. The scheduled
product matrix confirms both product tips against common master. Land common first, then publish the exact pin with the
caller conversion, reusing the generated lock-update branch as appropriate.

Public code, docs, fixtures, PRs and task exports contain no private
captures, credentials, personal data or excerpts of private analyses.
Operator decides product intent, privacy, spending, publication audience
and irreversible choices. Inspection is read-only.

Cloud: use `"${CLOUD_PREFIX:-../.cloud}/env.sh"` in every command shell
when present, otherwise [the setup guide](dev/cloud/README.md). Preserve
resumed work. Run normal xtask commands; each run owns its services.
Include affected product checkouts. Open PRs but do not merge from cloud;
host qualification is reported separately.
