# polylogue-sinex-common

[Polylogue](https://github.com/Sinity/polylogue) archives AI conversations. [Sinex](https://github.com/Sinity/sinex) records activity and its source evidence. This workspace contains the Rust libraries they use to store bytes, interpret queries and serve clients. To run either application, start in its repository.

## What is shared

A query such as `sessions where since:7d` needs a grammar and a definition of a session. Common parses the expression and interprets the time window. Polylogue defines which sessions exist, how they relate and which fields can be queried. The same division applies to writes. Common checks revision ancestry and stale edits. Each application defines its record types, storage and access rules.

Queries cross the application boundary as text, references as strings and failures as kind codes. Each application can therefore pin and upgrade Common independently.

## Find a crate

| If you are changing… | Start here |
| --- | --- |
| Stored bytes, stream chunks or recovery after a stop | [hashed-blobs](crates/hashed-blobs/README.md) |
| The bytes used to identify a JSON value | [canonical-json](crates/canonical-json/README.md) and its [standalone tests](crates/canonical-json-plain) |
| Repository identity across clones | [git-identity](crates/git-identity/README.md) |
| Filters, clocks, ordering, cursors or completion | [query-language](crates/query-language/README.md) |
| Object names across products | [references](crates/references/README.md) |
| Requests, callers, failures, deadlines or result streams | [command-surface](crates/command-surface/README.md) |
| An MCP server that outlives a daemon upgrade | [mcp-relaunch](crates/mcp-relaunch/README.md) |
| Authored records and concurrent edits | [authored](crates/authored/README.md) and [generated revision histories](crates/authored-generator/README.md) |
| Rankings inferred from judgments | [ranking](crates/ranking/README.md) |
| Watch rules and notification delivery | [signals](crates/signals/README.md) and [signal-delivery](crates/signal-delivery/README.md) |
| Web page layout, keyboard actions or displayed value states | [web-shell](crates/web-shell/README.md) |
| Build checks, fixtures, benchmarks or test databases | [devkit](crates/devkit/README.md) and [devkit-macros](crates/devkit-macros) |

See the [shared vocabulary](docs/vocabulary.md) for precise terms and the [development guide](docs/development.md) to run checks.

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

[Development](docs/development.md) says how a change lands and which scheduled
workflows test it afterwards, alone and with both products.

### Test a change with a product

In a dedicated product checkout, run `cargo xtask link-common PATH` with the path to this repository. Run the affected tests, then `cargo xtask unlink-common`. The [local link](crates/devkit/README.md#local-dependency-links) uses ignored Cargo configuration and preserves the tracked lockfile. Without an explicit path, the command uses `POLYLOGUE_SINEX_COMMON`, then `../polylogue-sinex-common`.

### Publish a change

1. Check affected callers in both products, then land the shared change here.
2. A change to a shipped library triggers **Update product locks**. The workflow opens or refreshes a draft on each product's `update-polylogue-sinex-common` branch. Changes confined to development tools, tests, documentation or repository operations wait for the next library update. Run the workflow manually to pick up the current tip sooner.
3. Add caller changes on the product branch. Mark the draft ready when that product can adopt the pin. A later update returns the PR to draft.

The workflow keeps caller commits, the PR description and registry versions unless resolution requires different versions. A concurrent push rejects the update. The next run starts from the new branch tip. The workflow uses `COMMON_BUMP_TOKEN` with Contents and Pull requests read/write access to both products.

Tags mark releases only; nothing depends on them.

The repository is public. Test fixtures are synthetic and neutral.

Cloud preparation uses [one shared setup implementation](dev/cloud/README.md)
for this repository and both products, with Nix and an explicit rootless
native backend.
