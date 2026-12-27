# polylogue-sinex-common

Rust crates and development tooling shared by
[Polylogue](https://github.com/Sinity/polylogue) and
[Sinex](https://github.com/Sinity/sinex).

| Crate | Holds |
|---|---|
| [`hashed-blobs`](crates/hashed-blobs/README.md) | content-addressed blobs in an append-only segment container, content-defined chunking of rewritten streams, checked reads, the on-demand scan |
| [`canonical-json`](crates/canonical-json/README.md) | the one JSON encoding every identity hash reads: a domain tag, sorted object keys, numbers as spelled |
| [`git-identity`](crates/git-identity/README.md) | which Git repository a directory belongs to: root commits without shallow boundaries, the `origin` remote without credentials |
| [`query-language`](crates/query-language/README.md) | the one grammar and spelling, the syntax tree's meaning, order relations, the fusion of ranked lists, query objects and their hash, time expressions, the logical day, cursors, the completer and the shared conformance cases |
| [`command-surface`](crates/command-surface/README.md) | the `Operation` trait, the answer contract, failures with their exit and HTTP table, callers and computed authors, the MCP tool grouping, the seen mark, latency classes and deadlines, server-sent-event framing, the status format |
| [`web-shell`](crates/web-shell/README.md) | the rendering model, visual tokens, the shared key table, palette, copy, page frame and value states |
| [`authored`](crates/authored/README.md) | the authored-record header, which revisions are current (the descendant rule), stale-base checks, atomic requests, uniqueness slots, order keys |
| [`authored-generator`](crates/authored-generator/README.md) | generated revision and withdrawal histories for both products' conformance tests |
| [`ranking`](crates/ranking/README.md) | the Plackett–Luce fit of judgments with intervals, judge sets and components, and next-set selection under three rules (used by Sinex) |
| [`references`](crates/references/README.md) | the global form that names an object of either product, and the codec of a product's own stored forms |
| [`signals`](crates/signals/README.md) | the watch rule schema, evaluator, decision function and host policy, outcomes, follow and wait, and desktop notification state |
| [`signal-delivery`](crates/signal-delivery/README.md) | the one task that shows notices on the desktop or sends them to the away command |
| [`devkit`](crates/devkit/README.md), [`devkit-macros`](crates/devkit-macros) | the core of each product's `xtask`: runs and their history, changed-package selection, test databases and NATS, fixtures, bench, coverage, fuzz and VM runners |

Each crate's `README.md` is its documentation. A crate that is not yet in the
workspace is described by its page under `docs/`, which becomes its README
when the crate is created. [`docs/vocabulary.md`](docs/vocabulary.md) names
the shared mechanics.

## What is shared

Code lives here only where the two products' mechanics are identical: storing
bytes, the query language's grammar and meaning, how objects are referenced, how operations travel and fail, the rules of authored records,
the web front end's shell, signal evaluation, and development runs. Shared
signals also mean one budget for the operator's attention on a host.

Concepts stay in their product even where the words are alike. Polylogue's
assertion kinds, annotations, Pages and measures, Sinex's library precedence
and privacy rules, are different things, and neither product's concept is
bent to fit the other. What both products' authored records share is their
header and rules (current revisions, stale base, atomic requests, uniqueness, order);
each keeps its own kinds and storage. Each product supplies its own catalog, failure kinds,
budgets, views, rules and occurrence keys to the shared mechanics; each
crate's page says what a product must supply.

The wire between the products stays at the wire level: queries travel as
text, failures as kind codes, references as strings. That is why each product
can take a new commit of this repository on its own schedule.

## Conventions

[Development](docs/development.md) describes the declared Rust toolchain,
development shell and local overrides.

- An operator decision is stated in plain words with its date. Its source
  conversation stays private: no quotation, session identifier or locator
  appears in this repository. Everything unlabelled is the design.

## Depending on this repository

Both products follow this repository's `master` branch; each workspace's
`Cargo.lock` pins the exact commit, so builds are reproducible:

```toml
hashed-blobs = { git = "https://github.com/Sinity/polylogue-sinex-common", branch = "master" }
```

The [landing queue](crates/devkit/README.md) runs one host merge check
on the combined proposal and posts `local-check` on the checked commit.
Only failing batches are split. Scheduled workflows run the full suites
on master several times a day; their failures are fixed forward. The scheduled `products` workflow links both product tips to
common master for cross-repository verification.

The `Update product locks` workflow runs on pushes to `master` that change
a library the products ship. A moved pin rebuilds every shared crate in a
product, so pushes confined to `devkit`, xtask, tests, prose and this
repository's operations leave the pins alone and arrive with the next
library update. When a product needs such a change now, start the workflow
by hand: it always selects the current tip. The workflow opens or updates a pull request on
each product's `update-polylogue-sinex-common` branch to move every workspace
lock to the new commit. A fresh branch with only direct pin changes enters
the normal signed queue immediately. Cargo validates the new revision with
registry versions locked. If dependency resolution must change, the workflow
leaves the PR in draft for the caller edits. Existing drafts stay in draft.
Updates start from the branch's current tip and keep its caller commits
and pull request description, and a
concurrent push rejects the update until the next run starts from the new
tip. The workflow needs the repository secret `COMMON_BUMP_TOKEN` with
Contents and Pull requests read/write access to both products.

To work on this repository and a product together, run
`cargo xtask link-common PATH` in a worktree of the product that nobody else
builds in, and `cargo xtask unlink-common` to return to the pinned commit.
The link lives in git-ignored files under `.cargo`; the product's tracked
`.cargo/config.toml` includes `.cargo/local.toml` optionally. `Cargo.lock`
keeps the pin throughout. Without a path, Common is `POLYLOGUE_SINEX_COMMON`,
else `../polylogue-sinex-common`. [devkit](crates/devkit/README.md#local-dependency-links)
owns the mechanism.
A cross-repository change merges here first, after verifying the affected consumers;
the callers are then converted on the update
branches the workflow opens.

Tags mark releases only; nothing depends on them.

The repository is public. Test fixtures are synthetic and neutral.

Cloud preparation uses [one shared setup implementation](dev/cloud/README.md)
for this repository and both products, with Nix and an explicit rootless
native backend.
