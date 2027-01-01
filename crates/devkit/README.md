# devkit

The core of each product's `xtask`: test and check runs and their recorded
history, changed-package selection, test databases and NATS servers, the
`#[devkit::test]` fixtures, and the bench, coverage, fuzz and VM runners. A
product's `xtask` is a thin binary that starts a `devkit::Run`, adds its own
steps and checks, and passes the shared commands (`status`, `history`,
`changed`, `land`) to `devkit::cli`.

Devkit targets data and guarantees, not one machine. It starts what a run
needs and stops it on drop, takes paths and services from configuration or
the environment, and names its interfaces neutrally (`DEVKIT_JOB_ID`,
`DEVKIT_SCRATCH`, `DEVKIT_PG_SOCKET`, `DEVKIT_NATS_URL`) so that any job
runner can set them. Nothing here knows a particular runner or host.

## Build features

Fixture consumers use `default-features = false` and select `pg` and/or
`nats` when needed. This keeps `Fixture`, `#[devkit::test]`, service ownership
and process helpers available without the run recorder or source parser.
The basic helpers need neither BLAKE3 nor JSON. The watcher hashes its
inputs, and PostgreSQL reads its capabilities as JSON.
The `runner` feature adds `Run`, result/diagnostic types, changed-test
selection, Cargo metadata and local dependency linking. `history` includes `runner`; the
default `cli` feature includes history, and `bench` includes history too.
`serve` adds the source watcher and restarts of a development stack.
`user_manager` asks the systemd user manager and reads its answers without any
feature. Units, limits and the fallback without a manager stay with callers.
Products opt into CLI or runner features in their xtask dependency.
`cargo xtask check` compiles fixture-only, service-fixture and runner builds
separately before checking and testing every feature together.

## Runs

A run is one `xtask` invocation. It adds steps (`cargo` commands with
captured diagnostics, a nextest run with each test's outcome, the product's
own checks), prints a short summary and records itself in one machine-wide
SQLite store at `$XDG_STATE_HOME/devkit/runs.db` (`XDG_STATE_HOME` defaults
to `~/.local/state`, and setting it moves the store). History is data, never
a gate: a store that cannot be opened is reported and the run continues.

Use `Run::validate` around independent checks. During a developer or scheduled `check`, a formatting
error, a denied lint or a stale generated file leaves a failed stage and
the remaining checks and tests still run. Keep dependent steps together
inside one validation, such as installing an extension and then checking it.
A termination signal or compiler error stops the build. Selection, setup and execution are
prerequisites and propagate errors directly. Standalone `lint` still stops
at its first failure. A merge check with a nonempty `DEVKIT_TEST_BASE`
returns the first failed validation before starting later builds or tests.
An explicit `--base` alone keeps the full diagnostics. The summary and run history retain all failed stages.

The store stays small without deleting anything: a run's passed, ignored and
filtered tests are one compressed set of interned test IDs with their
durations, only failed, flaky and skipped tests are rows with their output,
and each test name, binary ID and diagnostic text is stored once. A thousand
runs of three thousand passing tests take under 20 MB. Run IDs are never
reused. The store has one format; `history.rs` documents its tables.

During a Cargo build, 15 minutes without a compiler artifact, diagnostic
or build-script event stops the build process group. This limit restarts
with each event, so one silent compilation can reach it. It applies to
`Run::cargo`, the build phase of nextest, and shared `compile` and `build`
commands with the default message format. Cargo's build-finished event
ends monitoring. Nextest owns per-test timeouts. History records a
`stalled` build with its last event and no running tests. The command
fails and its machine result remains `failed`.

A run records its process ID, the process's start time and the kernel's
boot ID. A run still marked running reads as `interrupted` once the machine
has booted since, its process is gone, or its process ID names a later
process; nothing rewrites the record.

Each `Run::nextest` invocation keeps its generated configuration and JUnit
report in its existing exclusive scratch child, alongside its tests' state.
Concurrent invocations may share Cargo's target directory; neither rewrites
or removes another invocation's configuration or report. Outcomes enter the
run before its scratch child is removed. Compiler-cache locking remains Cargo's.

The tests of `Run::nextest` get an `XDG_STATE_HOME` of their own, removed
after the run, so a test that starts a run, devkit's own included, records
it in a throwaway store and never in the user's. Caller-supplied test
environment entries cannot replace this owned state directory.

Nested Cargo commands use `devkit::cargo_command()`, which drops the parent's
`CARGO_MANIFEST_DIR`, `CARGO_MANIFEST_PATH` and `CARGO_PKG_*` so they do not
invalidate build-script fingerprints.

For a focused test job, set `DEVKIT_RUN_RESULT=json`. `Run::finish` writes one
JSON object to stdout after checking the checkout and attempting to finish
the history record. Reserve stdout for this object in the caller as well.
Devkit sends test and command output to stderr in this mode. Without the
opt-in, nextest output keeps its usual streams.

The object contains `project`, `checkout` (the checkout root), `command`,
`args` (the recorded xtask arguments), `job_id` (from `DEVKIT_JOB_ID`),
`status` (`passed` or `failed`), and `run_id` (null unless finishing the
history record succeeded). `tests` contains disjoint counts of `passed`, `failed`, `flaky`, `skipped`,
`ignored` and `filtered` tests. It is null when there was no nextest report.
The last two counts cover nextest's ignore and filter selections. Individual
outcomes stay in history and logs.

To confirm a clean source match, compare `checkout` and `head` to the expected
values and require `clean: true`. `git_tree` is the committed Git tree.
`dirty` holds the hash of local changes when present.
`clean` is false for observed local changes and null when source identity
is unavailable or the start and finish observations disagree. In the latter
cases `observation_error` explains why and `git_tree` is null. As with history,
source observation compares the checkout at the start and finish.

An AgentCTL focused operation can set this environment variable and declare
`result = "json"`. After `agentctl job wait`, read its attempt with
`agentctl job result TASK --job-id JOB --attempt ATTEMPT --json`.
Read the object from `value` when `page.complete` is true. For a larger
result, retrieve the complete artifact using the result command's byte
limit or its pagination. Failures before devkit finishes may have no result.

`Run::nextest` builds and runs tests in one nextest invocation. Cargo's
build-finished message ends the build stage. The runner records compiler
diagnostics, then forwards test output. Nextest interprets the package,
target and test options. Every selected test runs unless the arguments ask
for `--fail-fast` or `--max-fail`.
`Nextest::junit` names a path the run's JUnit report is copied to after the
run, also when tests fail; a changed-file selection that selects nothing
builds and reports nothing. `Run::run_selected` runs the fixture callback
only for a nonempty selection and passes the returned environment to
both the build and the test processes. Use `-p <package>` to compile that
package's test targets and its dependencies. A nextest `-E 'package(...)'` filter selects
execution within the Cargo build scope; it does not replace `-p`. A product
keeps its full-workspace defaults for `check` and unscoped `test` runs, and
passes explicit package selectors through to Cargo.

## Local dependency links

`devkit::local_link::LocalLink` builds a Cargo workspace against a local
checkout of a Git dependency. `devkit::cli::CommonLink` is the
`link-common [CHECKOUT]` and `unlink-common` pair for polylogue-sinex-common,
which a product's xtask flattens and passes to `devkit::cli::common_link`.
The checkout defaults to `$POLYLOGUE_SINEX_COMMON`, else
`../polylogue-sinex-common`.

A link is `COMMON_PATCH_FILE` (`.cargo/local.toml`): Cargo configuration that
patches the shared crates the workspace uses to the checkout and sets
`resolver.lockfile-path` (Cargo 1.97) to a lock of its own under
`.cargo/common-link/`. Git ignores both, and no tracked file changes, so
`Cargo.lock` can be committed while linked. The product's
`.cargo/config.toml` includes the file optionally and its `.gitignore` names
it.

`link(checkout)` resolves the workspace beside whatever is in force and
replaces it by one rename. An error or a killed process leaves builds as they
were. A crate still resolving to Git is an error, including when the
checkout's version does not satisfy the workspace. The new lock starts from
`Cargo.lock`; link again after that changes. `unlink()` removes the link.

Everything built in a linked checkout uses the link, and the shared crates
are read as they are at each build. Link in a worktree nobody else builds
in, against a checkout nobody edits meanwhile. AgentCTL snapshots do not
carry the link. While linked, `--changed` also compares the checkout with the
commit `Cargo.lock` pins and selects the members that use a changed shared
crate, directly or through another shared crate, with their dependents.
`xtask changed --explain` names them and the crates. Changes to the shared
crates' own tests or prose select nothing. The whole workspace is selected
when the reach is unknown: the checkout lacks the pinned commit, its manifests,
lock or another workspace setting changed, or a package outside the workspace
uses the crate.

## Changed-package selection

`Run::nextest` accepts `--changed` (for example `cargo xtask test
--changed`); `xtask changed` prints the same selection as a nextest
filterset. The diff is taken against the merge base with `origin/master`, or
with `--base REF` (also `--base=REF`, which implies `--changed`), and
includes committed, staged, unstaged and untracked files. A product with
multiple checks calls `Run::select_tests` once. Its `SelectedTests` exposes
the comparison's workspace, paths and plan for lint, feature resolution and
service setup. Pass that selection to `Run::run_selected` to record and run
the final arguments. Moving the base ref cannot change the comparison.
Editing the source or its linked checkout invalidates it.

Two environment variables apply to every `Run::nextest` step of a command,
so a product's whole `check` follows them without arguments of its own.
`DEVKIT_TEST_BASE=COMMIT` selects as `--base COMMIT` does, unless the step
chose its own comparison. `DEVKIT_TEST_RERUN=PATH` (a JUnit report or a
directory of them) runs only the tests that failed there. With a comparison,
Cargo still builds the selected packages together so the same dependency
features are enabled. A comparison report carries the candidate package
names in an XML processing instruction that other JUnit readers ignore.
At the base, devkit builds the named packages still present there. An
explicit package scope takes precedence. Without any of these scopes,
only the failed tests' packages are built. For a plain `--tests` rerun
with only library failures, Cargo builds just the library test targets.
Either narrowing lets a step run no tests, since a computed selection can
name only ignored ones.

During a check or host retry, a successful build followed by nextest exit
100 and a report with failed cases lets the caller finish its validations.
`Run::finish` returns 100 only when the failed cases are the sole failure.
The host can then compare them with isolated and base runs. A missing
report, changed source or failed validation makes the check ineligible.
An explicit `--failed RUN` must execute at least one requested case, even
when combined with an empty comparison.

Each changed file selects by the narrowest rule that holds for it:

- `Cargo.toml`, `Cargo.lock`, `flake.nix`, `flake.lock`, `.config/` and
  `.cargo/` select the workspace.
- Markdown outside packages, and hosted workflows under `.github/`, select
  the tests that read them, and nothing when there are none. Any other file
  outside packages selects the workspace, unless a package declares which of
  its tests read it:

  ```toml
  [package.metadata.devkit.read-by-tests]
  "../../examples/cases" = ["every_case_gives_its_facts"]
  ```

  Paths are relative to the package directory, and a directory matches
  everything below it. Names match as nextest's `test(name)`. After running
  all test targets in the selected packages, `Workspace::check_input_readers`
  checks every declared name against the package's reported tests, including
  filtered cases.
- A file outside a package is read by it when a string literal in its Rust
  sources leads there through `..`, from the source file (`include_str!`) or
  from the package directory (`CARGO_MANIFEST_DIR`). A directory stands for
  everything below it, new and deleted files included. A literal inside a
  test selects that test, one in a private item of a test file that file's
  tests, one in shared test source the package's tests, and one in production
  source the package and its reverse dependencies. This also holds for a file
  inside another package. A path joined from separate pieces, or the
  workspace directory alone, is not recognised; declare such a reader.
- A Cargo-declared integration-test file selects that package's test binary.
- A change confined to test functions selects those tests within their
  package: every changed line must be inside a test in both versions, and
  the test's name must have no other use in the package's Rust sources.
  Calls between tests and partial overlaps fall to the next rule.
- A change to test-only source selects the package's own tests and not its
  reverse dependencies, which cannot see it: a file under the package's
  `tests/` directory, or a module whose declaration (`#[cfg(test)] mod
  tests;`), or an enclosing module's, carries `cfg(test)` or
  `cfg(all(test, ...))`, or that says `#![cfg(test)]` itself. A file whose name
  ends a `#[path = "..."]` value or an `include!`, `include_str!` or
  `include_bytes!` argument anywhere in the package falls to the next rule.
- Any other package file selects the package and its reverse dependencies
  through nextest's `rdeps`.

Explicit `-E` filtersets intersect the selection. A selection of nothing
succeeds without building tests.

`xtask changed --explain` shows the rule each file selected by, how many
packages it reaches, the known tests, and what the build and the tests took in
earlier passed runs on this host and toolchain that built the same packages.
Estimates name their runs and are unknown without any. `--json` prints the
same, with stable rule names: `workspace-setting`, `outside-packages`,
`no-tests`, `read-by-tests`, `read-by-test-source`, `read-by-source`,
`test-binary`, `test-functions`, `test-source`,
`package` and `covered` (an earlier file selected that package already). Once
a file selects the workspace the rest are not examined. `Workspace::plan`
returns these rules with the selection. `Plan::build` lists packages whose
test targets must be built (`None` for the whole workspace). `Plan::filter`
is the nextest expression. History and landing attribution use the same
plan to decide whether it selected a given binary and test name.

## Landing

Run `cargo xtask land NUMBER` to check and land one ready pull request.
`--verify NUMBER` checks a head (including a draft) and posts its status
without merging. `--dry-run` builds the proposal without checks or writes
to GitHub. `--queue` takes up to eight ready same-repository changes,
oldest first. `--once` stops after one cycle. A lock beside the history database
excludes concurrent controllers for the same repository across local clones
of one host. `--verify` and `--dry-run` merge nothing and do not take it.
After a confirmed advance
the queue immediately reads the next batch, even when an earlier group
failed. Without progress it waits one minute. Transient connection and
gateway errors on reads get two retries with backoff. They never count
as a failed check.

AgentCTL runs the merge check of the exact commit against the base in a
fresh committed snapshot with its locked Nix environment: the product's
`cargo xtask check` with `DEVKIT_TEST_BASE` set to the merge base, so every
test step runs only the tests the change can affect (see
[Changed-package selection](#changed-package-selection)), after formatting, lint and the build. Nextest
retries a failed test once. If only tests failed, AgentCTL runs those
cases alone on the candidate with the same comparison and
`DEVKIT_TEST_RERUN` pointing to the check's reports. Cases still failing
run at the merge base without `DEVKIT_TEST_BASE`. A failure there too
does not count against the change. Gate builds set `CARGO_INCREMENTAL=0`.
Full suites, fuzzing, properties and packaging
run on the default branch on a schedule and are fixed forward.

AgentCTL signs successful results on the host and verifies the signature
before returning or reusing one. Devkit requires a normal exit and
matching project, commit, tree and merge base. It posts `local-check` with the signed
result’s digest on each pull request head just before merging it. The
description pairs the signed digest with a BLAKE3 hash of the scope, including
the original base, ordered heads, position, expected parent, staged tree
and checked commit. The controller confirms the current status after posting.
If the correct head has no `local-check` yet, it reads again after 1, 2 and
4 seconds. It posts once and stops on a conflicting result.
The queue never reads this status as proof. Private keys, reports and test output stay on
the host.

Git builds a chain of local squash commits on the current base and checks
the whole batch once. There is no preliminary check of each head. Only a
completed failure splits a batch. The queue checks the older half first,
splitting failed halves recursively. Before staging each half it checks
that the base and those ready heads still match. If they changed, it
returns to the queue instead of rebuilding stale commits. It lands the first passing group and
reconsiders the rest on the next cycle against the new base. JUnit
attribution is diagnostic only. A failed combination cannot establish that
an individual change is broken.

AgentCTL keeps completed failures by commit and base as well as signed
successes. An interruption cannot turn a failure into another automatic
test attempt. A check the host interrupted (a kill under memory pressure,
a timeout or a cancellation) says nothing about the change, so the queue
requests it once more and stops only if that is interrupted too. The message
ends with the last line of the job's log, where the host says why.
Before sending a change back, the queue checks that it failed alone and that
both the base and that head are still current. It posts the failure before
revalidating the other heads.

A new head requeues a change. Copy the complete `cargo xtask reproduce JOB`
command from a failure comment to check the original commit again without
publishing or merging. `JOB` pairs the task number with a stable job ID
(`TASK_NUMBER/JOB_ID`) so a reused number cannot select another commit.

The queue uses GitHub squash merges, oldest first. Put mutually dependent
changes in one PR. GitHub can refuse the next squash after earlier ones
have landed. A later change can also hide a compiler error in an earlier one.
The signed gate checks the combined tree once, including tests that open
documents at runtime. Before publication the queue checks only distinct
intermediate compiler inputs. A batch of prose and one code change needs
no separate job, whichever comes first. The landing receipt records the
staged commit, base or combined commit providing that coverage (`prefix_basis`).

Root Markdown, Markdown in `docs/` and workflow YAML are runtime inputs
unless embedded. The queue checks the staged Git objects for literal
filenames passed to Rust macros, directory embeds and build scripts
that name those inputs. Put generated compiler inputs outside these paths.
When code and documentation land together, exclude runtime-only documents
before choosing which packages to type-check. Select the sources that can embed
a changed document, even through a macro that constructs its path. This does
not change test selection.
For other changes one job in a private clone runs `xtask compile --tests`
on each step's affected packages and dependents, relative to its immediate
parent. An unknown scope checks the workspace. An empty scope runs no
compiler. When a prefix fails, with or without a
compiler error, the same job compiles the tree before it and then that prefix
again. Only if the first passes and the second fails again does the queue stop
the batch before publication, name the addition on its PR and restage the
other requests for a new combined check. If the tree before it fails too,
nobody is blamed: that prefix stays unchecked, which its record in `landings`
says (`prefix_checked`), until a later check covers the unresolved packages. A fix for
a broken default branch can land. A failure the machine caused (a killed
process, a full disk, exhausted memory or handles) is an interruption. An
interrupted prefix job gets one retry. A second interruption stops the
controller. The prefix job is recorded separately from the signed combined
check.

The controller checkout owns one persistent Cargo target under
`$CARGO_TARGET_DIR/prefixes` (or `target/prefixes`). It is shared across
cycles, isolated from the verification slot’s ordinary builds and retired
with the controller checkout’s managed target. Each job owns a disposable
clone in scratch.

A refusal can leave a type-checked prefix public until a later cycle lands
the rest. Only the combined tree passed the merge gate. Type checking
includes test code but does not link or run it. A prefix can therefore
fail at runtime, fail to link or fail a test. As with other failures
discovered by scheduled checks on the default branch, fix these forward.

The queue requires two words with letters and supplies the squash subject.
It skips PRs with auto-merge enabled and explains why on the PR.
GitHub supplies the body and authorship. The controller rechecks protection,
the head, title and base before requesting each merge. GitHub enforces the
head but offers no expected-base argument for this request. Use a single
publisher. A competing push inside the request can only be detected afterward.
A refusal, unexpected result or change of base stops publication. The next
cycle stages open changes on the observed tip, those GitHub refused before
last, after a pause of five seconds. A head that GitHub called not mergeable
three times, although it had computed that it merges, is named on its PR and
left out until a new head is pushed. A base modified meanwhile, a mergeability
still being computed and a rule of the repository never count against a
change. The continuous queue counts refusals by reason and stops after three
consecutive refused batches in which nothing landed and nothing was set aside.
It never retries a PUT in place. When nothing is ready it reads the default
branch again, reports a rename and goes on with the new name.

The devkit history database records each merge attempt in `landings`.
`intent` holds the scope, title, source commits, parents, authors, author
dates, committers, controller and check job identities and digests.
A missing `controller_job` marks an older record. A null value means the
controller ran outside AgentCTL. A pending row precedes the success status.
After every request, refused or not, the queue reads the PR again for up to
seven seconds. If it has not merged, the queue marks its own success pending
again and leaves the attempt open, with an empty `outcome`. Each cycle looks
at every open attempt until the PR has landed (`merged`), or was closed, or
was not seen to land in seven days (`not landed`), even if it can no longer
be read. A landing with another head, or
one recorded for another attempt, is `not landed` for this one. `mismatch`
marks a landing that differs from what was checked. It stops the batch that
made the request. Found later, it is reported and the queue goes on.
The queue also reports recorded co-authors that the landed message lacks.
`observation` includes the parent, tree, commit, actual subject, authorship,
reviews and GitHub signature verdict. Use GitHub’s `merged_at` for integration
time. The observed ref and `observed_ms` describe a separate local read,
possibly after restart. `recorded_ms` dates the journal update. Neither the
local staging date nor PR closure establishes publication time.

## Diagnosis

`cargo xtask why [RUN]` says what decided a run and prints the exact command
to run next. Without a run it takes this checkout's last, or in a checkout
without runs the last of the same committed tree elsewhere, such as a job
runner's snapshot. `--job JOB_ID` takes the newest run of a job. A run
belonging to a job names it, and one nobody chose says so: in a shared
checkout the last run can be someone else's. With `--json` it prints one
object:

| Field | Holds |
|---|---|
| `kind` | `passed`, `running`, `cancelled`, `interrupted`, `stalled`, `test`, `build`, `lint`, `selection`, `environment`, `infrastructure`, `source-changed`, `check` (a product's own check) or `missing-evidence` |
| `stage`, `cause`, `details` | the stage that failed or was reached, and what is known about it |
| `missing` | what the run did not record and who may know it |
| `next` | commands with their purpose, the first one first |
| `failed_tests`, `flaky_tests`, `errors` | each failed test with the excerpt that says why, runs at other commits it also failed in, and in `failed_on_base` the nearest default-branch commit where it had already failed; each compiler error |
| `stages`, `builds`, `selection` | durations; Cargo's fresh and compiled units and `first_error_ms`, the time to the first compiler error; what each test step was asked to run, what each package then ran, and selected packages that ran nothing |

A signal the process can observe is recorded as `cancelled` with the stage it
hit. After a SIGKILL or a restart only the last stage begun is known; the job
runner has the reason. `missing-evidence` means the record does not settle
the cause: nothing is guessed.

`cargo xtask test --failed RUN` runs the tests that failed in a recorded run
and builds only their packages unless `-p` names others. A run without failed
tests is an error, and failed tests that no longer exist are named.

`cargo xtask doctor [--json]` checks everything a run needs, goes on after a
failure and prints the remedy for each. Items marked optional do not fail it.

## History

`cargo xtask status` shows the failing tests and compiler errors of this
checkout's last run. `cargo xtask history` queries the store; output is
formatted JSON, or the same document on one line with `--json`. Queries read the
current checkout by default, except that `unrun` reads every checkout; repeat `--checkout /absolute/path` to read
several worktrees of the same product, including ones that no longer exist,
or pass `--all-checkouts`.
Other products' runs are never included, except that `explain
--other-projects` names the other projects' runs that overlapped on the same
host (without it they are only counted). An explicit run ID may select another
checkout of the invoking product; a foreign product's ID is refused before
its diagnostics or test output are read.

Each command reads the store in one read transaction, so a run that finishes
while a report is read is seen either unfinished or with its final
observation and results together. A missing run, a checkout without runs
for `failures` or `diagnostics`, or any other failure exits nonzero; with
`--json` the failure is the answer on standard output, `{"error": {"message":
...}}`. `status` of a checkout without runs is an answer: `{"run": null}`.
`--level` accepts only `error` or `warning`.

Each run records its HEAD, the Git tree object of that commit and a hash of
its uncommitted changes (tracked diffs and untracked files). If Git fails, an
untracked file cannot be read, or the checkout changes during the run, the run
records why in `observation_error` and has no tree.

| Query | Answers |
|---|---|
| `runs`, `failures [RUN]`, `diagnostics [RUN] [--level error]` | one checkout's runs, their failing tests and their compiler messages |
| `diagnostic-changes [BEFORE AFTER]` | compiler messages that are new, gone or unchanged between two runs of the same command (default: the last run and the one before). A line move is no change. When the later build did not finish, missing messages are `not_seen`, never `gone` |
| `unrun [--days N]` | known tests no recorded run of any checkout executed in the last days, ignored ones apart, with a command that runs a sample; and failures that a narrowed passing run of the same source had not selected. Runs elsewhere, such as hosted ones, are not in the store |
| `intermittent` | tests that passed in one run and failed in another at the same tree and uncommitted-changes hash; different commits with the same tree group together. Each group lists every run with its statuses, checkout, command, toolchain and host. A `flaky` status (failed, then passed on retry) is shown but counts as neither. `results_without_tree` counts results left out because their run has no tree |
| `first-failing SUITE TEST` | every recorded result of one test in run start order, and the first that failed or was flaky, with whether that run was at a clean HEAD, had uncommitted changes, or is unknown. This is the order runs happened in, not a bisection |
| `durations COMMAND [--args-json ARGS] [--stage NAME]` | minimum, median and maximum over passed runs of the command with exactly these arguments (default none), or over the successful stage. Every selected run is listed; one left out of the summary says why (`run not passed`, `stage not recorded`, `stage failed`, `duration not recorded`) |
| `diagnostic-groups [--level error\|warning]` | compiler messages grouped by text across worktrees, each occurrence with its run, checkout, HEAD, command, package and location |
| `compare BEFORE AFTER` | two passed runs with identical command, arguments, host and toolchain: checkout and Git identity, signed duration changes per run and stage, and slower, faster or stable trends. A stage on one side only shows its duration and an unknown change; a percentage against zero stays null; different scopes or a source observation error are refused |
| `explain RUN [--other-projects]` | every test by duration, pass rate over passed, failed and flaky outcomes, stages, and the recorded runs of this project that overlapped it on the same host, with the count of other projects' overlapping runs (`--other-projects` names them). Parallel test durations are never added into wall time, and overlap alone is not reported as contention. The job runner's queue wait is linked through the `job_id` recorded from `DEVKIT_JOB_ID`, not measured here |
| `compare-days DAY DAY` | this checkout's runs on two UTC days, grouped by exact command, arguments, host and toolchain: run and pass counts and mean passed-run durations. A group present on one day only keeps that day's figures with null changes; failed source observations and invalid durations are left out of means |

A run announces each stage in `progress` as it begins. `builds` holds what
Cargo reported per build: units it found fresh and units it ran the compiler
for. A compiler wrapper may have served the latter, and a fresh unit may come
from a copied target directory. `selections` holds the arguments and changed-file
rules of each test step. The stage `NAME listing` is the time nextest took to
list tests between the end of the build and the first test.

Load and cache state at the time of a run are not recorded, so durations are
compared between runs, never asserted.

## Tests and fixtures

`#[devkit::test]` marks a test. A sync test without parameters is a plain
`#[test]`; an `async fn` test runs on a current-thread tokio runtime,
optionally with `timeout = "30s"` (scaled by `DEVKIT_WAIT_SCALE` like every
wait). `multi_thread` gives it a multi-thread
runtime, for a body that blocks a thread while spawned tasks must keep
running; the test crate then needs tokio's `rt-multi-thread` feature. Each
parameter is a fixture whose type implements `devkit::Fixture` and is created
before the body runs:

```rust,ignore
#[devkit::test(timeout = "30s")]
async fn writes_events(db: devkit::pg::TestDatabase, bus: devkit::nats::TestNats) {
    let url = db.url(None);
    let subject = bus.subject("events");
    // ...
}
```

A product can implement `Fixture` for its own types, such as a context that
wraps a database and a connection.

`Nextest { tmpfs: true, .. }` gives the tests a `TMPDIR` of their own: a child
of `DEVKIT_SCRATCH` when the job runner supplies one (and removes it after the
job, even a killed one), otherwise a child of `/dev/shm`. Tests of real
filesystem durability use `TEST_DURABLE_TMPDIR`. `TMPDIR` is the directory's own
path, not a link, because code under test may refuse links. A Unix socket's path
holds at most 107 bytes, so a job runner should supply a short `DEVKIT_SCRATCH`,
such as a private `/dev/shm`. Nextest 0.9.143 or newer is required.

`devkit::wait::until(what, ready)` blocks until `ready` holds. Every
wait fails after one shared deadline, 30 seconds times `DEVKIT_WAIT_SCALE` when set (a
positive number, at most 2880; anything else panics), so
tests do not each choose their own limit.

`devkit::process::Held::start(test, configure)` re-executes the test binary to
run one worker test and returns once that worker has stopped itself at
`process::stop_here()`; `Held::kill` then kills it exactly there. The worker
returns at once unless `process::is_held_worker()`, so ordinary runs pass it.
hashed-blobs' crash tests use it.

### Daemon children

Use `devkit::daemon::Daemon` for a test or benchmark child. `spawn` preserves
the command's streams, `logged` appends stderr to a file and silences stdout,
and `group` creates a private process group on Linux 6.9 or later. A worker
that outlives the leader is killed and makes `stop` fail. On Linux the
child dies with its spawning thread, even when the runner is killed.
`stop(deadline)` sends SIGTERM and `wait_until(deadline)` waits for exit
(on Linux through a pidfd). A timeout leaves the child owned for diagnostics.
Dropping the guard kills and reaps a remaining child. Use the development
stack API for long-running services with signal forwarding.

### PostgreSQL

With the `pg` feature, devkit provides PostgreSQL for products with
compile-time-checked SQL, over a socket: a per-user service when one is
running (its socket in `$XDG_RUNTIME_DIR/devkit/pg`), otherwise an owned
throwaway cluster on tmpfs. The product's `xtask` chooses which. Clusters and
schema templates use UTF-8 with the C locale. The encoding enters the schema
identity, so templates made with a different encoding are not reused.

`ClusterOptions.required_extensions` names the extensions schema bootstrap
needs. `Server::service_or_start` checks the running service's actual
`pg_available_extensions`, PostgreSQL major version and required preloaded
libraries before reusing it. An incompatible service stays running; devkit
starts an isolated cluster from the current development shell instead and
verifies the same requirements before returning it. A missing extension in
that shell fails by name before schema bootstrap. Further server settings
apply to newly started clusters.

`Server::open` starts a cluster whose files are in a directory the caller
names, for a development stack whose data should outlive it. It creates the
cluster when the directory is absent, keeps fsync on, and stops the server
without removing the files. PostgreSQL refuses a second server on them. It
does not run as root. `nats::Server::open` does the same for JetStream's files.

An owned cluster runs PostgreSQL as a direct child. Normal shutdown stops
and waits for that child, so a container whose init does not reap orphans
does not accumulate exited postmasters. If the owner is killed, the existing
watchdog stops the cluster and removes its files; reaping processes orphaned
by abrupt owner death remains the platform init's responsibility.

- Each schema version, named by a hash supplied by the product, is built once
  into a template database and copied to the read-only **schema database**
  that `DATABASE_URL` points at. Its builder holds a file lock in the
  server's socket directory while it builds into `<project>_building_<hash>`
  and renames that into place; a builder that was killed leaves that name
  behind, and the next builder or cleanup, finding the lock free, drops it.
  A built template accepts no connections: a copy fails while any session is
  connected to its template, and autovacuum or a TimescaleDB scheduler
  would otherwise connect to it. Ensuring a version ends sessions a template
  still has from before this rule.
- A test takes a **slot**: one of a fixed number of test database names per
  project, `<project>_test<k>`. `test_database()` (or a `TestDatabase`
  fixture) locks the slot's file in the socket directory, trying the slots
  in order and waiting for any to come free when all are taken, then drops
  whatever database the slot holds and clones the template into it. A test
  process that already holds a slot of the family never waits: two tests
  each holding one and waiting for another would wait forever, so it takes
  the first free name past the configured count. A passing test drops it. The
  kernel releases the lock however the test process ends, so a killed test's
  database is simply replaced by the next taker. Tests whose databases grow
  large, such as crash tests, use `large_test_database()` and its own slots,
  `<project>_large<k>`. Every run on the server shares the slots, so waiting
  for one also bounds the load that runs together put on a shared server.
- A failing (panicking) test's database is renamed to one of a fixed set of
  kept failed databases, `<project>_failed<j>`, replacing the oldest failure,
  and its name printed with a `psql -h <socket> <name>` line that opens it.
- Waiters check again whether their process holds a database after each
  wait. Concurrent requests within one process can use multiple overflow
  slots. `Slots` configures ordinary, large and kept failed counts. Their defaults are the
  host's parallelism (nextest's default thread count), 4 and 5, and
  `DEVKIT_PG_SLOTS`, `DEVKIT_PG_LARGE_SLOTS` and `DEVKIT_PG_FAILED_KEPT`
  replace them, set by the product's `xtask` (through `Nextest::env`) or by
  the host. A slot's name is reused by later tests, so a test that needs a
  unique path makes its own rather than deriving it from the database name.
- Every copy uses PostgreSQL's `FILE_COPY` strategy. It forces a checkpoint
  of the whole server per copy, yet on a tmpfs server without fsync it
  copied about twice as fast as `WAL_LOG`, one copy at a time and from four
  slots at once, idle and beside a writer.
- Each server value that ensured a schema version holds a shared lock on it
  until dropped. Cleanup drops versions beyond the newest eight per project
  by last use, or unused for fourteen days, never one whose lock is held or
  that has a connection; it runs at the start of `Run::nextest` only when
  the run's environment names the server in `DEVKIT_PG_SOCKET`, so the
  library never discovers a service on its own during a test run. It also
  drops the uniquely named test databases of earlier devkit versions
  (`t_<pid>_<seconds>_<number>`) once nothing is connected to them.
- Every schema acquisition sets the read-only default again, including
  after an interrupted creation. Sinex owns its `xtask db` commands.

An ignored test, `benchmark_database_clones`, times `FILE_COPY` and
`WAL_LOG` in its own throwaway cluster with a synthetic template: 50 clones
one after another, then four slots each replacing its database twelve times
at once, checking clone contents and isolation; drop times are reported
apart. `DEVKIT_BENCH_ROUNDS`, `DEVKIT_BENCH_WRITES` (adds a half-gigabyte
working set and a background writer), `DEVKIT_BENCH_TEMPLATE_BYTES` and
`DEVKIT_BENCH_DIRECTORY` (default tmpfs) set it up.

### NATS

With the `nats` feature, devkit starts a throwaway `nats-server` with
JetStream on a free loopback port. A product's `xtask` starts one per test run
and passes its URL through `DEVKIT_NATS_URL`; `TestNats` gives each test that
server and a unique subject prefix, or a server of its own when run outside
`xtask`.

## Runners

**Bench** (`bench` feature). Measures builds on the same inputs. A
product lists its corpus as candidate files, each with a stratum and the group
it is drawn with (a session with its subagents and tool results), and the
draw takes about a target size, keeping each stratum's share of bytes and
spread of sizes and each group whole. The sample is written down in a
manifest (paths, sizes, BLAKE3), copied once, and reused as a fixed corpus
until it is drawn again.

Each measured process runs as a transient service of the systemd user
manager (`systemd-run --user`) with the caller's `MemoryMax`, no swap, and
memory, CPU and I/O accounting; its peak memory, CPU time, block-device bytes
read and written and wall time come from the unit after it exits, and a
process killed at the limit is recorded with the outcome `oom-kill`. The
unit is placed in the slice of the unit that started it and bound to it, so
a cancelled job stops its measurement and the measured memory counts in the
same budget; a job runner's own unit cannot be read instead, since it also
holds the build and every other repetition. Without a user manager (a hosted
runner, a cloud session) the process runs directly and the record says no
limit was applied and why.

Host load, sampled every second between `LoadMonitor`'s start and finish, is
kept with a result and decides nothing. Results go into the history store's
`bench_results` table;
`bench runs` lists them and `bench show` prints one.

**Coverage.** Runs cargo-llvm-cov through `Run::nextest` with the caller's
package and test selection, separate instrumentation output, full LLVM JSON
and an optional HTML or LCOV report. It reports llvm-cov's own line total,
checks that each report exists, passes a caller-chosen line threshold to
`cargo llvm-cov report --fail-under-lines`, and records the exact selection
and the line regions mapped through each function's file table. Build
diagnostics, stages and test outcomes enter the same history as ordinary
runs. An empty test selection fails. Instrumented builds stay in the
checkout's `<target>/llvm-cov-target`, so a later run rebuilds only what
changed; a lock there keeps two coverage runs of one checkout from mixing their
profiles. The output directory holds only reports and is reserved exclusively
before any build, so concurrent coverage invocations cannot share one output.
Failed runs retain their output; output is never reused or broadly removed.
An error `coverage`, `fuzz` or `vm` returns is also the run's failure
(`Run::fail_with`), so `Run::finish` cannot report success after it.

**Fuzz.** Saved inputs are replayed once as ordinary tests, so a crash found
once stays a test. Longer runs use the same harness: targets are discovered
from Cargo manifest metadata and a named target runs with explicit duration
and memory budgets. Corpus and crash files stay in caller-chosen directories
after a failure. No target is generated or silently skipped. cargo-fuzz needs
unstable sanitizer flags, so the fuzz command alone sets `RUSTC_BOOTSTRAP=1`;
`DEVKIT_FUZZ_RUSTFLAGS` adds experiment-only flags to its instrumentation
(for example
[`-Zexternal-clangrt`](https://doc.rust-lang.org/unstable-book/compiler-flags/external-clangrt.html)
with a matching Clang linker when the compiler bundles no sanitizer runtimes).

**VM scenarios.** `devkit::vm` validates the whole requested set of exported
NixOS scenarios before building, refuses uncommitted source input, retrieves
each scenario's log with `nix log` even for cached builds, writes build output
separately, continues through failures and writes per-scenario results. It
exclusively creates `results.json` before any scenario command, giving the
invocation ownership of its output directory even when concurrent requests
select different scenarios. Logs and partial output remain after failure. A
product supplies its scenario names.

**Development stacks.** `devkit::process` owns a checkout's development
services as process groups, forwards SIGINT and SIGTERM to them and stops
descendants when dropped. It observes child exits without reaping the leader
until the final group signal, so an exited leader's ID cannot be reused during
cleanup. Ordinary `Run` commands stay in the caller's group and receive
terminal signals directly. `development_lock` holds one stack per checkout
through a file lock on a persistent file under the checkout's ignored `target`
directory. The kernel releases it when the process exits. A product supplies service setup, executable
arguments and a real readiness probe.

With the `serve` feature, `devkit::serve::SourceWatch` watches the inputs of a
build from before the first one and hashes them again only after a change
notice, so saving a file unchanged rebuilds nothing. `devkit::serve::Stack`
runs copies of the built programs. `replace` stops the running stack, starts
the new build and, when that does not become ready, starts the previous one
again and says why. A store the new build already changed may be unreadable to
the previous one; the stack is then down until a build that starts, and the
product reports it.

## What a product supplies

Its `xtask` binary and own checks; schema sources and a schema build for the
`pg` feature; fixture types of its own; bench corpora and metrics; fuzz
targets; VM scenario names; development-stack services and readiness probes.
