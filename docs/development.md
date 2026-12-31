# Development

Run the workspace checks from the repository root. To work across repositories, follow [the local linking instructions](../README.md#test-a-change-with-a-product) before testing the affected product.

`rust-toolchain.toml` selects Rust and its components for rustup and the Nix
shell. The flake reads that file through its pinned rust-overlay input.
Changing the compiler version means changing this file in common and both
products together.

```sh
nix develop
cargo xtask check
cargo xtask test -p devkit --all-features
```

`direnv allow` loads the same shell through `.envrc`. Its ignored
`.envrc.local` is the place for personal build-output placement, job counts
and compiler wrappers. Cargo's default output directory is `target/`; a
caller may set `CARGO_TARGET_DIR` explicitly.

`nix flake check` builds sealed formatting, Clippy, nextest and browser-shell
checks. Clippy and nextest reuse one Crane dependency artifact build with the
same Rust toolchain and all workspace features. The source includes fixture
JSON and browser assets as well as Rust files.

The nextest check excludes devkit's `pg::` and `nats::` service test groups.
`cargo xtask check` also runs those service groups. Database service tools stay in the shell:
PostgreSQL 18 with TimescaleDB and pgvector, and NATS. DBus and the frontend
tools support the existing notification and browser checks.

The shell installs this checkout's Git hooks when `core.hooksPath` is unset.
An explicitly configured hook path is preserved. The hooks check staged
whitespace and staged Rust formatting before a commit using the pinned format shell.
A host merge check uses the affected packages and dependents for Clippy,
feature combinations and tests. An empty selection still checks generated
files, formatting and ignored errors. A local `cargo xtask check` without a
base and the scheduled Full check workflow (`check.yml`) cover the workspace.
Timezone tests use the shell's declared tzdata,
and notification tests start their own configured private D-Bus service.

`nix fmt` uses nixfmt. The shell also provides cargo-llvm-cov, cargo-fuzz,
cargo-deny, mold, sqlite and jq. Coverage uses the LLVM tools from the declared
Rust toolchain.

A host may queue these commands through its own job runner.

The landing queue checks the proposed tree once and requires a host-signed
result, `local-check`, for what it publishes. It splits only a failing batch.
The full suites run on master several times a day and their failures are fixed
forward. Submit complete changes as soon as the focused
checks justify them. Capacity belongs to the job runner. Leave corrected PRs
ready so a push requeues the new head without a draft cycle. See [landing](../crates/devkit/README.md)
for verification and reproduction. The scheduled `products` workflow resolves
both product tips, pins Common in their disposable checkouts using the same
Cargo and Nix lock update as the adoption drafts, and runs each product's
check. To exercise a caller change before adoption, dispatch
`product-checks.yml` on the Common branch with a full commit as the
`polylogue` or `sinex` input. Each omitted input selects that product's master.
Only the adoption workflow publishes lock changes.

For a change spanning common and a product, use the explicit
[local linking command](../README.md#depending-on-this-repository).

The common `cargo xtask test` command enables all features of the selected
packages by default, including focused runs such as `-p query-language`, so
the conformance tests and generators stay in scope. Explicit `--features`, `-F`,
`--all-features` or `--no-default-features` options are passed through unchanged
and suppress that default. `cargo xtask check` retains the complete feature
suite and separately compiles runtime and fixture feature combinations.

## Properties tested

These properties hold for every input and are checked by generated or exhaustive tests. Each crate's README describes the behaviour; the tests named here are where to look when one of these changes.

- Query filters compose: `Q | where A | where B` equals `Q | where A AND B` (`query-language`, `filter_composition`).
- An unknown value satisfies neither a condition nor its negation (`filter_three_valued`).
- Formatting a parsed query parses back to the same query, in both products' spellings (`roundtrip`, `polylogue_forms_roundtrip`, `sinex_forms_roundtrip`).
- Spellings with one normal form share one identity (`duration_gap_spellings_and_catalog_unknown_words_share_identity`, `associative_and_idempotent_conditions_share_identity`).
- Fused rankings equal an independent oracle (`fusion_oracle`).
- The current revision of authored records is a pure function of their revision links (`authored`, `current_revisions_pure_function`, `middle_withdrawal`).
- Order keys stay distinct and ordered under any sequence of insertions (`order_dense`), and a repeated request is recognised as a repeat (`request_idempotent`).
- Chunk boundaries depend only on content, and a local edit changes only nearby chunks (`hashed-blobs`, `cut_points_depend_only_on_content`, `an_edit_changes_only_nearby_chunks`).
- A crash at append, sync, commit or truncate leaves only a tail the next open removes (`crash_leaves_only_a_tail_at_append_sync_commit_and_truncate`).
- A global reference prints and parses back unchanged, whatever its identity holds (`references`, `round_trip`).
- A notice that could not be sent is retried once under the same identity, and an unanswered one is never resent (`signals`, `not_sent_retried_once_unknown_never_and_restart_keeps_identity`).


## Shared development commands

After a failed run, `cargo xtask why` names the cause and the exact next
command, and `cargo xtask test --failed RUN` repeats only what failed.
`cargo xtask changed --explain` shows what a change selects and what that has
taken before. See [devkit](../crates/devkit/README.md#diagnosis).

In the development shell, use `cargo xtask doctor` to verify tools and the
locked dependency graph. Use `lint` for formatting and strict Clippy,
`test` for nextest and `check` for the full gate. Use `compile` to type-check
and `build` to produce binaries. The profiling profile keeps debug symbols.
The shell links with mold, keeps frame pointers and uses an available
sccache server, which every Git worktree shares, for units without SQLx
externs. With a client older than 0.23 or an unknown version, the shell
leaves the wrapper off and builds locally. Run
`nix develop .#format -c cargo fmt --all` to format without building.

`cargo xtask gen --check` compares generated files without rewriting them.
The full check runs the same comparison. Generation exports the shared verb table
to `dev/verbs.json`. In each product, the operations example exports the live
declarations as JSON. Generation checks that the table parses and every operation
has a distinct name. Use `cargo run -p PACKAGE --example operations` to read it.

Handle failures where the caller can act. Propagate the error or report the
cause with context. When an error has no effect on the outcome, explain why at
the call and discard it with `.ok();`. Clippy checks bare wildcards. The shared
source check also flags underscore-prefixed bindings of calls and awaits and
ignored error parameters in `map_err`. For a guard held until scope exit, give
the binding its concrete type or handle acquisition with `?` or `expect`.

For common, select the lab with `--product polylogue` or `--product sinex`.

Use `cargo xtask reproduce JOB` with the complete `TASK_NUMBER/JOB_ID` from the landing queue comment. This identifies the original job even if another job reuses its number.
Use `fuzz list` to find targets, `coverage --output DIR` for coverage and
`vm --output DIR` to run exported checks. See `run --help` and `bench --help`
for workspace workloads. Where labd is installed, `lab -- /absolute/program`
runs a prebuilt program in a disposable product lab.
