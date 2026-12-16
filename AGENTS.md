# polylogue-sinex-common

Shared Rust crates and devkit for Polylogue and Sinex. Share a mechanism
only where its actual semantics coincide; do not bend either product's
domain to fit a generic interface. Each product pins an exact master commit.

## Design and engineering

[README.md](README.md) and crate READMEs/module docs own the shared
interfaces; the products own their behavior. Read affected consumers in
both products. Beads holds selected work and decisions. Keep documentation
and caller changes with the implementation.

Code belongs here when both products call it now. Build the second
consumer's use in the same batch, not ahead of it. When a product stops
using something, move it to the product that still does, or delete it, in
that change. A public item without a product caller is removed, with its
tests.

One implementation per genuinely shared concept. Replace predecessors,
their callers, tests and docs in the same coherent change. Avoid redundant
representations, compatibility layers, speculative generality and repair
mechanisms. Declare a thing once: a second statement of the same types or
names, compared at run time, is a sign the first should generate it.
Ordinary open handles interruption. External input formats remain
evidence; preserve originals and paid outputs. No arbitrary input
truncation: use bounded streaming and continuations.

Name a thing by what it does, in the words an engineer outside the project
would use. [docs/vocabulary.md](docs/vocabulary.md) gives each shared
concept one name; a new shared concept enters it in the change that
introduces it, and an ordinary mechanism gets no coined word.

devkit owns how a development command works: selection, fixtures, test
services, benchmarks, the landing queue. The host's job runner owns where
and when a command runs and the record of its jobs. Do not keep a second
copy of the host's records, scheduling or limits in devkit, and do not
rebuild in a product's `xtask` what devkit already does; extend devkit.

Tests establish observable behavior against independent expectations,
including both product consumers, real durability and property tests where
useful. Never adjust expectations just to pass, test obsolete names for
absence, duplicate a helper in its oracle or assert exact internal step
counts. A test that cannot run in a build reports skipped, not passed.
Tests live in their own files, one per module or guarantee. Measure actual
resource/throughput tradeoffs; host tuning belongs to the host.

## Development and delivery

[Development](docs/development.md) owns commands, environments and local
overrides. Select packages and targets for the affected work. Verify
actual behavior through the relevant clients and retire disposable run
data.

Change common and both callers as one batch. Branch from `origin/master`,
stage explicit paths, preserve other edits, commit why. Master requires
`local-check` on the exact pull request head. Only a host-signed passing
result for a clean committed snapshot in the locked Nix environment
authorizes that status. The queue also checks the combined tree before
merging. Nightly confirmation is advisory. Use `cargo xtask land <n>` and
preserve protection. Rebase for actual conflicts. Fix a broken default
branch. PRs describe behavior, reasons, verification and any product
changes needed.

Open PRs as drafts; the queue skips them. While the campaign you work in
has a reviewer, comment `ready for review` once the change is ready, fix
the findings after `Changes requested`, push and repeat the comment, and
mark the PR ready when the reviewer ends a reply with `Fine to mark
ready`. Otherwise mark it ready when the work is finished.

The [dependency guide](README.md#depending-on-this-repository) owns pins
and local linking. Link each affected product locally and unlink before
committing its lock. Check both linked products locally. The nightly
product matrix confirms both product tips against common master. Land
common first, then publish the exact pin with the caller conversion,
reusing the generated lock-update branch as appropriate.

Public code, docs, fixtures, PRs and task exports contain no private
captures, credentials, personal data or excerpts of private analyses.
Operator decides product intent, privacy, spending, publication audience
and irreversible choices. Inspection is read-only.

Cloud: use `"${CLOUD_PREFIX:-../.cloud}/env.sh"` in every command shell
when present, otherwise [the setup guide](dev/cloud/README.md). Preserve
resumed work. Run normal xtask commands; each run owns its services.
Include affected product checkouts. Open PRs but do not merge from cloud;
report checks that need the host as not run.
