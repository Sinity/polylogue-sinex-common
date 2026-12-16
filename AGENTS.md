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
Master requires `local-check` on the exact pull request head. Only a
host-signed passing result for a clean committed snapshot in the
locked Nix environment authorizes that status. The queue also checks
the combined tree before merging. Nightly confirmation is advisory.
Use `cargo xtask land <n>` and preserve protection. Open PRs as drafts.
Comment `ready for review` when the change is ready. After `Changes requested`,
fix the findings, push and repeat the comment. Mark ready only after the
reviewer ends a reply with `Fine to mark ready`. Rebase for actual conflicts.
PRs describe behavior, reasons, verification and any product
changes needed. Fix a broken default branch.

The [dependency guide](README.md#depending-on-this-repository) owns pins and
local linking. Link each affected product locally and unlink before
committing its lock. Check both linked products locally. The nightly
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
