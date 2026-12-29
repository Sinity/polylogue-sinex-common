use crate::{Result, junit};
use serde_json::Value;
use std::{
    env, fmt, fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{self, Command, ExitCode, Stdio},
    time::{Duration, Instant, SystemTime},
};

mod bindings;
mod cache;
pub const LINTS: &[&str] = &[
    "--",
    "-Dwarnings",
    "-Dclippy::let_underscore_must_use",
    "-Dclippy::map_err_ignore",
    "-Dclippy::dbg_macro",
];

pub(crate) const RESULT_ENV: &str = "DEVKIT_RUN_RESULT";
/// Set by a merge check: every test step selects the tests affected since
/// the merge base with this commit, as `--base` does.
const TEST_BASE_ENV: &str = "DEVKIT_TEST_BASE";
/// JUnit reports of an earlier run: every test step runs only the tests
/// that failed there.
const TEST_RERUN_ENV: &str = "DEVKIT_TEST_RERUN";
const JUNIT_DIR: &str = "DEVKIT_JUNIT_DIR";

// Multiple steps or processes can share the job's report directory. Never
// replace another invocation's report, even after a PID has been recycled.
fn save_report(directory: &Path, xml: &str) -> Result {
    use std::{
        os::unix::fs::OpenOptionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    loop {
        let path = directory.join(format!(
            "nextest-{}-{}.xml",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                return file
                    .write_all(xml.as_bytes())
                    .map_err(|e| Failed(format!("{}: {e}", path.display())));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display()).into()),
        }
    }
}

/// A step that did not succeed. The message ends up in the summary and in
/// the recorded run.
#[derive(Debug, Clone)]
pub struct Failed(pub String);

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Failed> for String {
    fn from(failed: Failed) -> Self {
        failed.0
    }
}

impl From<String> for Failed {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for Failed {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

/// Where a failed test had already failed without this run's change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BaseFailure {
    pub run: i64,
    pub commit: String,
    /// How many default-branch commits before the change's base that was.
    pub behind: usize,
}

impl fmt::Display for BaseFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let commit = self.commit.get(..10).unwrap_or(&self.commit);
        write!(f, "already failed at {commit}, ")?;
        match self.behind {
            0 => write!(f, "this change's base")?,
            1 => write!(f, "1 commit before this change's base")?,
            n => write!(f, "{n} commits before this change's base")?,
        }
        write!(f, ", in run {}", self.run)
    }
}

/// Failed tests, by binary and name, that the base has too.
pub(crate) type BaseFailures = std::collections::BTreeMap<(String, String), BaseFailure>;

/// One timed step of a run.
#[derive(Debug, Clone)]
pub struct Stage {
    pub name: String,
    pub duration: Duration,
    pub ok: bool,
}

/// The units of one Cargo invocation, from its artifact messages.
#[derive(Debug, Clone, Default)]
pub(crate) struct Build {
    #[cfg_attr(not(feature = "history"), allow(dead_code))]
    pub stage: String,
    pub fresh: usize,
    /// `[package, target, kind, is_test]` of each unit that was not fresh.
    pub rebuilt: Vec<Value>,
    /// How long after the command started the compiler reported its first error.
    pub first_error: Option<Duration>,
}

impl Build {
    fn add(&mut self, message: &Value) {
        if message["fresh"] == true {
            self.fresh += 1;
            return;
        }
        self.rebuilt.push(serde_json::json!([
            package_name(message["package_id"].as_str().unwrap_or_default()),
            message["target"]["name"],
            message["target"]["kind"][0],
            message["profile"]["test"],
        ]));
    }
}

/// A compiler or clippy message at warning level or above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub package: String,
    pub level: String,
    pub code: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
    /// The rendered message without terminal colours.
    pub text: String,
}

/// Messages of the kernel, the linker and the allocator, not of the code.
pub(crate) fn exhausted(text: &str) -> Option<&'static str> {
    [
        ("No space left on device", "a disk or tmpfs is full"),
        ("Disk quota exceeded", "a disk quota is exhausted"),
        ("Cannot allocate memory", "memory could not be allocated"),
        ("Too many open files", "the open file limit was reached"),
        (
            "Resource temporarily unavailable",
            "a process or memory limit was reached",
        ),
        ("(signal: 9, SIGKILL: kill)", "a build process was killed"),
        (
            "(signal: 7, SIGBUS",
            "a mapped file could not be read, often because its disk is full",
        ),
    ]
    .into_iter()
    .find(|(needle, _)| text.contains(needle))
    .map(|(_, meaning)| meaning)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestStatus {
    Passed,
    Failed,
    /// Failed, then passed on a retry.
    Flaky,
    /// Excluded by nextest's run-ignored selection (also non-ignored tests
    /// when `--run-ignored only` is selected).
    Ignored,
    /// Excluded by a filter, default filter, or partition.
    Filtered,
    /// Another or unrecognized skip reason; the reason is kept.
    Skipped,
}

impl TestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Flaky => "flaky",
            Self::Ignored => "ignored",
            Self::Filtered => "filtered",
            Self::Skipped => "skipped",
        }
    }
}

/// One test's result. Output is kept only for tests that did not pass.
#[derive(Debug, Clone)]
pub struct TestOutcome {
    /// The nextest binary ID, such as `polylogue-store` or `sinexd::postgres`.
    pub binary: String,
    pub name: String,
    pub status: TestStatus,
    pub duration: Duration,
    pub output: Option<String>,
}

/// What a run tested: the commit, and a hash of every uncommitted change
/// (tracked diffs and untracked files) if there are any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    pub head: Option<String>,
    pub dirty: Option<String>,
    /// The committed Git tree object, separate from uncommitted content.
    pub git_tree: Option<String>,
    /// Why the checkout could not be read; a missing dirty hash then says nothing.
    pub observation_error: Option<String>,
}

impl Tree {
    pub fn observe(root: &Path) -> Self {
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
        let git = |args: &[&str]| -> std::result::Result<Vec<u8>, String> {
            let output = Command::new("git")
                .args(args)
                .current_dir(root)
                .stderr(Stdio::null())
                .output()
                .map_err(|e| format!("git {} unavailable: {e}", args[0]))?;
            if !output.status.success() {
                return Err(format!("git {} failed", args[0]));
            }
            Ok(output.stdout)
        };
        let mut observed = Self {
            head: None,
            dirty: None,
            git_tree: None,
            observation_error: None,
        };
        let result = (|| -> std::result::Result<(), String> {
            observed.head = Some(
                String::from_utf8_lossy(&git(&["rev-parse", "HEAD"])?)
                    .trim()
                    .to_owned(),
            );
            let tree = String::from_utf8_lossy(&git(&["rev-parse", "HEAD^{tree}"])?)
                .trim()
                .to_owned();
            let diff = git(&["diff", "--no-ext-diff", "--no-textconv", "HEAD", "--binary"])?;
            let untracked = git(&["ls-files", "--others", "--exclude-standard", "-z"])?;
            if !diff.is_empty() || !untracked.is_empty() {
                let mut hasher = blake3::Hasher::new();
                hasher.update(&(diff.len() as u64).to_le_bytes());
                hasher.update(&diff);
                for name in untracked.split(|b| *b == 0).filter(|n| !n.is_empty()) {
                    hasher.update(&(name.len() as u64).to_le_bytes());
                    hasher.update(name);
                    let path = root.join(std::ffi::OsStr::from_bytes(name));
                    let metadata = fs::symlink_metadata(&path)
                        .map_err(|e| format!("untracked metadata unreadable: {e}"))?;
                    if metadata.file_type().is_symlink() {
                        hasher.update(b"symlink\0");
                        let target = fs::read_link(&path)
                            .map_err(|e| format!("untracked symlink unreadable: {e}"))?;
                        let bytes = target.as_os_str().as_bytes();
                        hasher.update(&(bytes.len() as u64).to_le_bytes());
                        hasher.update(bytes);
                    } else if metadata.is_file() {
                        hasher.update(b"file\0");
                        hasher.update(&(metadata.permissions().mode() & 0o111).to_le_bytes());
                        let bytes = fs::read(&path)
                            .map_err(|e| format!("untracked file unreadable: {e}"))?;
                        hasher.update(&(bytes.len() as u64).to_le_bytes());
                        hasher.update(&bytes);
                    } else {
                        return Err("untracked entry is not a file or symlink".into());
                    }
                    hasher.update(&[0]);
                }
                observed.dirty = Some(hasher.finalize().to_hex().to_string());
            }
            // A commit made while reading the worktree makes the reading unusable.
            let head = String::from_utf8_lossy(&git(&["rev-parse", "HEAD"])?)
                .trim()
                .to_owned();
            if observed.head.as_deref() != Some(&head) {
                return Err("HEAD changed during observation".into());
            }
            observed.git_tree = Some(tree);
            Ok(())
        })();
        if let Err(error) = result {
            observed.git_tree = None;
            observed.observation_error = Some(error);
        }
        observed
    }
}

#[derive(Debug)]
enum BuildOutcome {
    Passed,
    TestsFailed,
}

/// How [`Run::nextest`] runs the tests.
#[derive(Debug, Default, Clone)]
pub struct Nextest {
    /// Arguments after `cargo nextest run`: packages, filtersets, test names.
    pub args: Vec<String>,
    /// Put `TMPDIR` in job-owned scratch, or a standalone tmpfs child,
    /// removed afterwards. Give durability tests a real-filesystem directory in
    /// `TEST_DURABLE_TMPDIR`.
    pub tmpfs: bool,
    /// Extra environment for the build and the tests.
    pub env: Vec<(String, String)>,
    /// Succeed when the arguments select no tests. By default that fails,
    /// so a typo in a filter cannot pass silently.
    pub allow_no_tests: bool,
    /// Where to copy the run's JUnit report, also when tests fail.
    pub junit: Option<PathBuf>,
}

/// The resolved arguments and comparison shared by product setup, execution
/// and history. Products may adjust Cargo features and package scope before
/// running, without passing a branch name back to the selector.
pub struct SelectedTests {
    name: String,
    pub options: Nextest,
    comparison: Option<crate::select::Comparison>,
    unchanged: bool,
    failed_run: Option<i64>,
    failed: Option<std::collections::BTreeSet<junit::FailedTest>>,
    rerun: bool,
}

impl SelectedTests {
    pub fn comparison(&self) -> Option<&crate::select::Comparison> {
        self.comparison.as_ref()
    }
}

/// One xtask invocation: its steps, test outcomes and diagnostics.
pub struct Run {
    pub project: String,
    pub command: String,
    pub args: Vec<String>,
    pub root: PathBuf,
    pub started: SystemTime,
    pub tree: Tree,
    pub stages: Vec<Stage>,
    pub diagnostics: Vec<Diagnostic>,
    pub tests: Vec<TestOutcome>,
    pub failure: Option<String>,
    pub(crate) builds: Vec<Build>,
    /// What each nextest step was asked to run; see the store's `selections`.
    pub(crate) selections: Vec<Value>,
    stalled: bool,
    cache: Option<cache::CompilerCache>,
    clock: Instant,
    target: Option<PathBuf>,
    test_reported: bool,
    json_result: bool,
    pub(crate) job_id: Option<String>,
    #[cfg(feature = "history")]
    record: Option<(crate::history::Store, i64)>,
}

impl Run {
    /// Starts a run in the current directory's checkout and records it.
    pub fn start(project: &str, command: &str, args: &[String]) -> Self {
        #[allow(unused_mut)]
        let mut run = Self::unrecorded(project, command, args);
        #[cfg(feature = "history")]
        {
            run.record = match crate::history::Store::open() {
                Ok(store) => match store.begin(&run) {
                    Ok(id) => {
                        if let Err(error) = crate::history::watch_ending(id) {
                            eprintln!(
                                "devkit: a signal ending this run will not be recorded: {error}"
                            );
                        }
                        Some((store, id))
                    }
                    Err(error) => {
                        eprintln!("devkit: not recording this run: {error}");
                        None
                    }
                },
                Err(error) => {
                    eprintln!("devkit: not recording this run: {error}");
                    None
                }
            };
        }
        run
    }

    /// A run that is not written to the history store.
    pub fn unrecorded(project: &str, command: &str, args: &[String]) -> Self {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let root = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&cwd)
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
            .unwrap_or(cwd);
        let tree = Tree::observe(&root);
        Self {
            project: project.to_owned(),
            command: command.to_owned(),
            args: args.to_vec(),
            root,
            started: SystemTime::now(),
            tree,
            stages: Vec::new(),
            diagnostics: Vec::new(),
            tests: Vec::new(),
            failure: None,
            builds: Vec::new(),
            selections: Vec::new(),
            stalled: false,
            cache: cache::CompilerCache::start(),
            clock: Instant::now(),
            target: None,
            test_reported: false,
            json_result: env::var(RESULT_ENV).as_deref() == Ok("json"),
            job_id: env::var("DEVKIT_JOB_ID").ok(),
            #[cfg(feature = "history")]
            record: None,
        }
    }

    /// The recorded run's ID, if the history store is in use.
    pub fn id(&self) -> Option<i64> {
        #[cfg(feature = "history")]
        return self.record.as_ref().map(|(_, id)| *id);
        #[cfg(not(feature = "history"))]
        None
    }

    /// Makes an error outside any step the run's failure, unless a step
    /// already failed, so a caller that drops the error cannot finish green.
    pub fn fail_with<T, E: std::fmt::Display>(&mut self, result: &std::result::Result<T, E>) {
        if let Err(error) = result {
            self.failure.get_or_insert_with(|| error.to_string());
        }
    }

    /// Runs one timed step. The first failing step's message becomes the
    /// run's failure.
    pub fn step<T>(&mut self, name: &str, step: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.announce(name);
        let began = Instant::now();
        let result = step(self);
        self.record_step(name, began.elapsed(), result)
    }

    /// Names the stage that is beginning, for a run that never finishes.
    fn announce(&self, _stage: &str) {
        #[cfg(feature = "history")]
        if let Some((store, id)) = &self.record
            && let Err(error) = store.begin_stage(*id, _stage)
        {
            eprintln!("devkit: could not record the stage {_stage}: {error}");
        }
    }

    fn record_step<T>(&mut self, name: &str, duration: Duration, result: Result<T>) -> Result<T> {
        self.stages.push(Stage {
            name: name.to_owned(),
            duration,
            ok: result.is_ok(),
        });
        if let Err(failed) = &result {
            self.failure
                .get_or_insert_with(|| format!("{name}: {failed}"));
        }
        result
    }

    /// Runs a command as one step.
    pub fn command(&mut self, name: &str, command: &mut Command) -> Result {
        self.step(name, |run| {
            command.current_dir(&run.root);
            if run.json_result {
                command
                    .stdout(Stdio::from(io::stderr()))
                    .env_remove(RESULT_ENV);
            }
            status(command)
        })
    }

    /// Runs a cargo subcommand that accepts `--message-format` (check, clippy,
    /// build, test, doc) as one step, printing compiler messages as usual and
    /// keeping warnings and errors as diagnostics.
    pub fn cargo(&mut self, name: &str, args: &[&str]) -> Result {
        self.cargo_with(name, args, &[])
    }

    /// Scan Rust sources for ignored errors even when Clippy is deferred.
    pub fn ignored_errors(&mut self) -> Result {
        self.step("ignored errors", |run| bindings::check(&run.root))
    }

    /// The same strict lint gate for all workspaces, including database-backed builds.
    pub fn clippy(&mut self, extra: &[&str], env: &[(String, String)]) -> Result {
        self.ignored_errors()?;
        let mut args = vec!["clippy", "--locked", "--all-targets", "--keep-going"];
        if !extra.contains(&"-p") && !extra.contains(&"--package") {
            args.push("--workspace");
        }
        args.extend_from_slice(extra);
        args.extend_from_slice(LINTS);
        self.cargo_with("clippy", &args, env)
    }

    pub fn cargo_with(&mut self, name: &str, args: &[&str], env: &[(String, String)]) -> Result {
        let (subcommand, rest) = args.split_first().ok_or("cargo needs a subcommand")?;
        let mut command = crate::cargo_command();
        command
            .arg(subcommand)
            .arg("--message-format=json-diagnostic-rendered-ansi")
            .args(cargo_arguments(rest.iter().copied()))
            .envs(env.iter().cloned());
        self.step(name, |run| {
            command.current_dir(&run.root);
            run.capture_cargo_json(name, &mut command, None).map(|_| ())
        })
    }

    /// Builds the tests (stage `<name> build`), then runs them under nextest
    /// (stage `<name>`), keeping each test's outcome. Every selected test runs
    /// unless the arguments ask for `--fail-fast` or `--max-fail`, and
    /// selecting no tests fails unless allowed. Nextest owns the build and
    /// runner options in one invocation. An empty changed-file selection
    /// succeeds without building. When DEVKIT_JUNIT_DIR is set, each
    /// invocation leaves its own report in that job directory, including
    /// test failures. Nested tests inherit neither the destination nor the
    /// merge-check narrowing. Checks and isolated retries keep running after
    /// reported test failures so callers can finish validation. Only finish()
    /// returns exit 100, and only if those failures are the sole error.
    pub fn nextest(&mut self, name: &str, options: &Nextest) -> Result {
        self.nextest_with(
            name,
            options,
            crate::cargo_command,
            &["nextest", "run"],
            |_| Ok(Vec::new()),
        )
    }

    pub(crate) fn nextest_with(
        &mut self,
        name: &str,
        options: &Nextest,
        cargo: impl FnOnce() -> Command,
        prefix: &[&str],
        setup: impl FnOnce(&mut Self) -> Result<Vec<(String, String)>>,
    ) -> Result {
        let selected = self.select_tests(name, options.clone())?;
        self.execute_tests(&selected, cargo, prefix, setup)
    }

    /// Resolve selectors before any product step needs the changed files or packages.
    pub fn select_tests(&mut self, name: &str, mut options: Nextest) -> Result<SelectedTests> {
        #[cfg(feature = "pg")]
        crate::pg::Server::prepare_run(&options.env);
        self.step(&format!("{name} selection"), |run| {
            let (args, failed_run) = crate::select::take_failed(&options.args)?;
            let failed = failed_run.map(|id| run.failed_in(id)).transpose()?;
            let narrowing = crate::select::Narrowing {
                failed,
                base: env::var(TEST_BASE_ENV).ok().filter(|v| !v.is_empty()),
                rerun: env::var_os(TEST_RERUN_ENV)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from),
            };
            let narrowed = crate::select::nextest_args(&run.root, &run.tree, &args, &narrowing)?;
            options.args = narrowed.args;
            options.allow_no_tests = failed_run.is_none()
                && (options.allow_no_tests
                    || narrowing.base.is_some()
                    || narrowing.rerun.is_some());
            Ok(SelectedTests {
                name: name.into(),
                options,
                comparison: narrowed.comparison,
                unchanged: narrowed.unchanged,
                failed_run,
                failed: narrowing.failed,
                rerun: narrowing.rerun.is_some(),
            })
        })
    }

    /// Run exactly this selection. Setup is skipped for an empty comparison.
    pub fn run_selected(
        &mut self,
        selected: &SelectedTests,
        setup: impl FnOnce(&mut Self) -> Result<Vec<(String, String)>>,
    ) -> Result {
        self.execute_tests(selected, crate::cargo_command, &["nextest", "run"], setup)
    }

    fn execute_tests(
        &mut self,
        selected: &SelectedTests,
        cargo: impl FnOnce() -> Command,
        prefix: &[&str],
        setup: impl FnOnce(&mut Self) -> Result<Vec<(String, String)>>,
    ) -> Result {
        let options = &selected.options;
        let name = selected.name.as_str();
        let selected_args = &options.args;
        if let Some(comparison) = selected.comparison() {
            comparison.changes.verify_source()?;
        }
        self.selections.push(serde_json::json!({
            "stage": name,
            "arguments": selected_args,
            "changes": selected.comparison().map(|diff| diff.plan.to_json()),
            "rerun_reports": selected.rerun,
            "failed_run": selected.failed_run,
            "linked_common": crate::local_link::linked(&self.root),
            "environment": environment_digest(env::vars_os()),
        }));
        if selected.unchanged {
            return self.step(name, |_| Ok(()));
        }
        let mut env = options.env.clone();
        let started = setup(self)?;
        // A server the setup started is reaped once it exists.
        #[cfg(feature = "pg")]
        crate::pg::Server::prepare_run(&started);
        env.extend(started);
        let (temp, state, env, junit, config) = self.step(&format!("{name} setup"), |run| {
            let temp = RunTemp::new()?;
            // Tests keep state, such as a history store of runs they start, in a
            // directory of their own, never the user's.
            let state = temp.path().join("state");
            fs::create_dir(&state).map_err(|e| format!("{}: {e}", state.display()))?;
            if options.tmpfs {
                let durable = run.target_dir()?.join("tmp");
                fs::create_dir_all(&durable).map_err(|e| format!("{}: {e}", durable.display()))?;
                env.push(("TMPDIR".into(), temp.path().display().to_string()));
                env.push(("TEST_DURABLE_TMPDIR".into(), durable.display().to_string()));
            }
            // The invocation already owns this exclusive scratch child. Cargo's
            // target lock ends before tests run, so reports and configuration must
            // never live at shared target-directory paths.
            let junit = temp.path().join("junit.xml");
            let config = temp.path().join("nextest.toml");
            // Nextest's default store is workspace-relative. Name our own absolute
            // report path, independently of the shared compiler cache.
            let report_path = serde_json::to_string(&junit).map_err(|e| format!("JUnit path: {e}"))?;
            fs::write(
                &config,
                format!("nextest-version = \"0.9.143\"\n[profile.default.junit]\npath = {report_path}\nstore-success-output = false\nstore-failure-output = true\nreport-skipped = \"all\"\n"),
            )
            .map_err(|e| format!("{}: {e}", config.display()))?;
            Ok((temp, state, env, junit, config))
        })?;
        // The caller's own fail-fast choice, either way, replaces devkit's.
        let fail_fast_chosen = selected_args
            .iter()
            .take_while(|arg| arg.as_str() != "--")
            .any(|arg| {
                arg == "--fail-fast"
                    || arg == "--no-fail-fast"
                    || arg == "--max-fail"
                    || arg.starts_with("--max-fail=")
            });

        let mut test = cargo();
        test.args(prefix)
            .args(["--cargo-message-format", "json-diagnostic-rendered-ansi"]);
        if !fail_fast_chosen {
            test.arg("--no-fail-fast");
        }
        test.arg(if options.allow_no_tests {
            "--no-tests=pass"
        } else {
            "--no-tests=fail"
        })
        .arg("--tool-config-file")
        .arg(format!("devkit:{}", config.display()))
        .args(selected_args)
        .envs(env)
        .env_remove(JUNIT_DIR)
        .env_remove(TEST_BASE_ENV)
        .env_remove(TEST_RERUN_ENV)
        .env("XDG_STATE_HOME", &state)
        .current_dir(&self.root);
        let build_name = format!("{name} build");
        self.announce(&build_name);
        let began = Instant::now();
        let mut build_finished = None;
        let start = self.tests.len();
        let result = self.capture_cargo_json(&build_name, &mut test, Some(&mut build_finished));
        let result = if let Some(finished) = build_finished {
            self.record_step(&build_name, finished.duration_since(began), Ok(()))?;
            let elapsed = finished.elapsed();
            let listing = self.listing(&junit, elapsed);
            if let Some(listing) = listing {
                self.record_step(&format!("{name} listing"), listing, Ok(()))?;
            }
            let duration = elapsed - listing.unwrap_or_default();
            if matches!(result, Ok(BuildOutcome::TestsFailed)) {
                // A failed test stage doesn't imply a failed validation stage.
                self.stages.push(Stage {
                    name: name.into(),
                    duration,
                    ok: false,
                });
                result
            } else {
                self.record_step(name, duration, result)
            }
        } else {
            let built = match result {
                Ok(BuildOutcome::TestsFailed) => {
                    Err("nextest failed before a successful build".into())
                }
                other => other,
            };
            self.record_step(&build_name, began.elapsed(), built)?;
            Ok(BuildOutcome::Passed)
        };
        let report = self.step(&format!("{name} report"), |run| {
            let xml = fs::read_to_string(&junit)
                .map_err(|error| format!("no test report at {}: {error}", junit.display()))?;
            if let Some(directory) = env::var_os(JUNIT_DIR) {
                save_report(Path::new(&directory), &xml)?;
            }
            if let Some(copy) = &options.junit {
                fs::write(copy, &xml).map_err(|error| format!("{}: {error}", copy.display()))?;
            }
            let outcomes = junit::outcomes(&xml)
                .map_err(|error| format!("invalid test report at {}: {error}", junit.display()))?;
            if let Some(requested) = &selected.failed
                && !outcomes.iter().any(|test| {
                    matches!(
                        test.status,
                        TestStatus::Passed | TestStatus::Flaky | TestStatus::Failed
                    ) && requested
                        .contains(&(junit::binary_id(&test.binary).to_owned(), test.name.clone()))
                })
            {
                return Err("--failed did not run any requested test".into());
            }
            // Only a completed test run can leave validation to the caller.
            // A runner fault, missing report or failed validation is never retryable.
            if matches!(result, Ok(BuildOutcome::TestsFailed)) {
                if !outcomes
                    .iter()
                    .any(|test| test.status == TestStatus::Failed)
                {
                    return Err("nextest reported failure without a failed case".into());
                }
                if run.command == "check" || selected.rerun {
                    run.tests.extend(outcomes);
                    run.test_reported = true;
                    return Ok(());
                }
            }
            run.report_tests(outcomes)
        });
        drop(temp);
        if let (Some(failed), Some(run)) = (&selected.failed, selected.failed_run) {
            let gone: Vec<String> = failed
                .iter()
                .filter(|(binary, name)| {
                    !self.tests[start..]
                        .iter()
                        .any(|test| junit::binary_id(&test.binary) == binary && test.name == *name)
                })
                .map(|(binary, name)| format!("{binary} {name}"))
                .collect();
            if report.is_ok() && !gone.is_empty() {
                eprintln!(
                    "devkit: {} of the tests that failed in run {run} were not found here and did not run: {}",
                    gone.len(),
                    gone.join(", ")
                );
            }
        }
        if let Some(comparison) = selected.comparison() {
            comparison.changes.verify_source()?;
        }
        result.and(report)
    }

    /// The tests that failed in a recorded run of this project. A run without
    /// any is an error: `--failed` never passes by running nothing.
    fn failed_in(&self, _run: i64) -> Result<std::collections::BTreeSet<junit::FailedTest>> {
        #[cfg(feature = "history")]
        {
            let store = crate::history::Store::open().map_err(|e| e.to_string())?;
            let row = store
                .run(_run)
                .map_err(|e| e.to_string())?
                .filter(|row| row.project == self.project)
                .ok_or_else(|| format!("--failed: this project has no run {_run}"))?;
            let failed: std::collections::BTreeSet<_> = store
                .failures(row.id)
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|test| test.status == "failed")
                .map(|test| (crate::junit::binary_id(&test.binary).to_owned(), test.name))
                .collect();
            if failed.is_empty() {
                return Err(format!(
                    "--failed: run {_run} recorded no failed tests; see cargo xtask why {_run}"
                )
                .into());
            }
            Ok(failed)
        }
        #[cfg(not(feature = "history"))]
        Err("--failed needs the run history".into())
    }

    /// How long nextest listed tests before running them: from the end of
    /// the build, `elapsed` ago, to the report's start time. `None` when the
    /// report does not place its start within that interval.
    fn listing(&self, _junit: &Path, _elapsed: Duration) -> Option<Duration> {
        #[cfg(feature = "history")]
        {
            let (store, _) = self.record.as_ref()?;
            let started = crate::junit::started(&fs::read_to_string(_junit).ok()?)?;
            let started = SystemTime::UNIX_EPOCH
                + Duration::from_millis(store.time_ms(&started).ok()??.try_into().ok()?);
            let ran = SystemTime::now().duration_since(started).ok()?;
            _elapsed.checked_sub(ran)
        }
        #[cfg(not(feature = "history"))]
        None
    }

    /// The workspace's cargo target directory.
    pub fn target_dir(&mut self) -> Result<PathBuf> {
        if let Some(target) = &self.target {
            return Ok(target.clone());
        }
        let metadata = crate::cargo_metadata(&self.root, &["--no-deps"])?;
        let target = metadata["target_directory"]
            .as_str()
            .map(PathBuf::from)
            .ok_or("cargo metadata has no target_directory")?;
        self.target = Some(target.clone());
        Ok(target)
    }

    fn capture_cargo_json(
        &mut self,
        stage: &str,
        command: &mut Command,
        build_finished: Option<&mut Option<Instant>>,
    ) -> Result<BuildOutcome> {
        self.builds.push(Build {
            stage: stage.to_owned(),
            ..Build::default()
        });
        self.capture_build(command, build_finished, Duration::from_secs(15 * 60))
    }

    /// Runs `command` as a build is run, for tests of how one ends.
    #[cfg(all(test, feature = "history"))]
    pub(crate) fn cargo_like(&mut self, command: &mut Command) -> Result {
        self.capture_build(command, None, Duration::from_secs(60))
            .map(|_| ())
    }

    fn capture_build(
        &mut self,
        command: &mut Command,
        build_finished: Option<&mut Option<Instant>>,
        idle: Duration,
    ) -> Result<BuildOutcome> {
        let nextest = build_finished.is_some();
        if self.json_result {
            command.env_remove(RESULT_ENV);
        }
        // Cargo reports what is not a compiler message (an unknown package, a
        // failed build script, a bad filterset) only on standard error. A
        // terminal keeps that stream, with its colours and progress.
        let keep_errors = !io::IsTerminal::is_terminal(&io::stderr());
        if keep_errors {
            command.stderr(Stdio::piped());
        }
        let errors_before = self.errors();
        let mut child = crate::process::Process::start(command.stdout(Stdio::piped()))?;
        let output = BufReader::new(child.stdout());
        let errors = child.stderr().map(|stream| {
            let (found, text) = std::sync::mpsc::sync_channel(1);
            std::thread::spawn(move || {
                // The run may have stopped waiting for this text.
                found.send(forward_errors(stream)).ok();
            });
            text
        });
        let (progress, events) = std::sync::mpsc::sync_channel::<Option<String>>(1);
        let (result, stalled) = std::thread::scope(|scope| {
            let group = &child;
            let timer = scope.spawn(move || {
                use std::sync::mpsc::RecvTimeoutError;
                let mut last = String::from("command started");
                loop {
                    match events.recv_timeout(idle) {
                        Ok(Some(event)) => last = event,
                        Ok(None) => return None,
                        Err(RecvTimeoutError::Disconnected) => return None,
                        Err(RecvTimeoutError::Timeout) => {
                            if let Err(error) = group.kill_group() {
                                eprintln!("devkit: could not stop stalled build: {error}");
                            }
                            return Some(last);
                        }
                    }
                }
            });
            let result = self
                .read_build(output, build_finished, &progress)
                .and_then(|()| child.await_exit().map_err(Into::into));
            drop(progress);
            (result, timer.join().expect("build timer"))
        });
        if let Some(last) = stalled {
            child.finish_command()?;
            self.stalled = true;
            return Err(format!("build stalled after {idle:?} without progress, last event: {last}, running tests: none").into());
        }
        result?;
        let status = child.finish_command()?;
        // Let the forwarded output drain before the summary. A process the
        // command left behind can hold the stream open, so not for long.
        let errors = errors.and_then(|text| text.recv_timeout(Duration::from_secs(2)).ok());
        if status.success() {
            return Ok(BuildOutcome::Passed);
        }
        if nextest && status.code() == Some(100) && self.errors() == errors_before {
            return Ok(BuildOutcome::TestsFailed);
        }
        let mut failure = format!("`{}` exited with {status}", describe(command));
        // Nextest's 100 means tests failed; the report says which. Recorded
        // compiler errors likewise say more than Cargo's closing line.
        if status.code() != Some(100)
            && self.errors() == errors_before
            && let Some(text) = errors
            && !text.is_empty()
        {
            failure += &format!(": {text}");
        }
        Err(failure.into())
    }

    fn errors(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.level == "error")
            .count()
    }

    fn read_build(
        &mut self,
        mut output: BufReader<process::ChildStdout>,
        mut build_finished: Option<&mut Option<Instant>>,
        progress: &std::sync::mpsc::SyncSender<Option<String>>,
    ) -> Result {
        let began = Instant::now();
        let mut stderr = io::stderr();
        for line in (&mut output).lines() {
            let line = line.map_err(|e| e.to_string())?;
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                writeln!(stderr, "{line}").map_err(|e| e.to_string())?;
                continue;
            };
            let reason = message["reason"].as_str().unwrap_or_default();
            if matches!(
                reason,
                "compiler-artifact" | "compiler-message" | "build-script-executed"
            ) {
                let package = package_name(message["package_id"].as_str().unwrap_or_default());
                if progress.send(Some(format!("{reason} {package}"))).is_err() {
                    break;
                }
            }
            match reason {
                "compiler-artifact" => {
                    if let Some(build) = self.builds.last_mut() {
                        build.add(&message);
                    }
                }
                "compiler-message" => {
                    // The same message arrives once per target that compiles
                    // the file (the library, then its tests); show and keep it once.
                    let found = diagnostic(&message);
                    if found.as_ref().is_some_and(|d| self.diagnostics.contains(d)) {
                        continue;
                    }
                    let rendered = message["message"]["rendered"].as_str().unwrap_or_default();
                    stderr
                        .write_all(rendered.as_bytes())
                        .map_err(|e| e.to_string())?;
                    if found.as_ref().is_some_and(|d| d.level == "error")
                        && let Some(build) = self.builds.last_mut()
                    {
                        build.first_error.get_or_insert_with(|| began.elapsed());
                    }
                    self.diagnostics.extend(found);
                }
                "build-finished" => {
                    if progress.send(None).is_err() {
                        break;
                    }
                    if message["success"] == true
                        && let Some(finish) = build_finished.as_deref_mut()
                    {
                        *finish = Some(Instant::now());
                        // Preserve the test runner's output byte for byte.
                        if self.json_result {
                            io::copy(&mut output, &mut stderr)
                        } else {
                            io::copy(&mut output, &mut io::stdout())
                        }
                        .map_err(|e| e.to_string())?;
                        break;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Takes one step's reported test outcomes. A failed test among them
    /// fails the step even when the test runner exited successfully; an
    /// earlier step's failures are that step's.
    fn report_tests(&mut self, outcomes: Vec<TestOutcome>) -> Result {
        let failed = outcomes
            .iter()
            .filter(|outcome| outcome.status == TestStatus::Failed)
            .count();
        self.tests.extend(outcomes);
        self.test_reported = true;
        match failed {
            0 => Ok(()),
            failed => Err(format!("{failed} reported tests failed").into()),
        }
    }

    /// Ends the run: checks that the checkout did not change underneath it,
    /// records it, prints a summary and returns the exit code.
    pub fn finish(mut self) -> ExitCode {
        if Tree::observe(&self.root) != self.tree {
            let reason = "checkout changed or could not be observed consistently during the run";
            self.tree.git_tree = None;
            self.tree.observation_error = Some(reason.into());
            self.failure.get_or_insert_with(|| reason.into());
        }
        let failed_tests = self.count(TestStatus::Failed);
        let tests_only = self.failure.is_none() && failed_tests > 0 && self.errors() == 0;
        if failed_tests > 0 {
            self.failure
                .get_or_insert_with(|| format!("{failed_tests} reported tests failed"));
        }
        let elapsed = self.clock.elapsed();
        if let Some(cache) = self.cache.take() {
            cache.report();
        }
        #[cfg(feature = "history")]
        let median = self
            .record
            .as_ref()
            .and_then(|(store, id)| store.prior_median(*id).ok().flatten())
            .filter(|ms| *ms > 0.);
        #[cfg(not(feature = "history"))]
        let median: Option<f64> = None;
        let id = self.finish_history(elapsed);
        let known = self.failed_on_base(id);
        eprintln!("{}", self.summary(elapsed, id, &known));
        // A failure this change may have caused, before one the base has too.
        let is_new = |t: &&TestOutcome| !known.contains_key(&(t.binary.clone(), t.name.clone()));
        let failed = || self.tests.iter().filter(|t| t.status == TestStatus::Failed);
        let first = failed()
            .find(is_new)
            .or_else(|| failed().next())
            .map(|t| format!("{} {}", t.binary, t.name))
            .or_else(|| {
                self.diagnostics
                    .iter()
                    .find(|d| d.level == "error")
                    .map(|d| d.text.clone())
            })
            .or_else(|| self.failure.clone())
            .unwrap_or_default();
        let comparison = median.map_or_else(
            || "no baseline".to_string(),
            |ms| format!("{:.2}× median", elapsed.as_secs_f64() * 1000. / ms),
        );
        eprintln!(
            "{} {} {:.2}s ({comparison}) {}",
            if self.failure.is_some() {
                "FAIL"
            } else {
                "PASS"
            },
            self.command,
            elapsed.as_secs_f64(),
            first.lines().next().unwrap_or_default()
        );
        if self.json_result {
            let written = writeln!(io::stdout().lock(), "{}", self.result_json(id));
            if let Err(error) = written {
                eprintln!("devkit: could not write run result: {error}");
                return ExitCode::FAILURE;
            }
        }
        #[cfg(feature = "history")]
        let tests_only = tests_only && crate::process::ending_signal().is_none();
        if tests_only {
            ExitCode::from(100)
        } else if self.failure.is_some() {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }

    /// The failed tests that already failed at the commit this change starts
    /// from, as far as earlier runs recorded.
    fn failed_on_base(&self, _id: Option<i64>) -> BaseFailures {
        #[cfg(feature = "history")]
        if let Some(id) = _id
            && self.tests.iter().any(|t| t.status == TestStatus::Failed)
        {
            let known = crate::history::Store::open()
                .and_then(|store| store.failed_on_base(id, &self.root));
            match known {
                Ok(known) => return known,
                Err(error) => eprintln!("devkit: could not compare with the base: {error}"),
            }
        }
        BaseFailures::new()
    }

    fn finish_history(&mut self, _elapsed: Duration) -> Option<i64> {
        #[cfg(feature = "history")]
        if let Some((store, id)) = self.record.take() {
            crate::process::forget_ending(id);
            // A signal is also how a development stack is stopped in order.
            // Only where a step failed too was the run cut short, and what
            // the stopped children reported is then a consequence.
            if self.failure.is_some()
                && let Some(signal) = crate::process::ending_signal()
            {
                let stage = self.stages.iter().find(|stage| !stage.ok);
                self.failure = Some(crate::history::ended_by(
                    signal,
                    stage.map(|stage| stage.name.as_str()),
                ));
            }
            match store.finish(id, self, _elapsed) {
                Ok(()) => return Some(id),
                Err(error) => eprintln!("devkit: could not record this run: {error}"),
            }
        }
        None
    }

    #[cfg(feature = "history")]
    pub(crate) fn history_status(&self) -> &'static str {
        if self.failure.is_some() && crate::process::ending_signal().is_some() {
            "interrupted"
        } else if self.stalled {
            "stalled"
        } else {
            self.status()
        }
    }

    fn status(&self) -> &'static str {
        if self.failure.is_some() {
            "failed"
        } else {
            "passed"
        }
    }

    fn count(&self, status: TestStatus) -> usize {
        self.tests.iter().filter(|t| t.status == status).count()
    }

    /// What the machine did to stop a step, which says nothing about the code.
    fn machine_fault(&self) -> Option<&str> {
        let failure = self.failure.as_deref()?;
        if self.stalled || failure.contains("exited with signal: ") {
            return Some(failure);
        }
        exhausted(failure).or_else(|| {
            self.diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.level == "error")
                .find_map(|diagnostic| exhausted(&diagnostic.text))
        })
    }

    fn result_json(&self, run_id: Option<i64>) -> Value {
        let tree = &self.tree;
        let clean =
            if tree.observation_error.is_none() && tree.head.is_some() && tree.git_tree.is_some() {
                Some(tree.dirty.is_none())
            } else {
                None
            };
        // Keep the result independent of the number and length of test names.
        // History owns the individual outcomes and their diagnostic output.
        let tests = self.test_reported.then(|| {
            serde_json::json!({
                "passed": self.count(TestStatus::Passed),
                "failed": self.count(TestStatus::Failed),
                "flaky": self.count(TestStatus::Flaky),
                "skipped": self.count(TestStatus::Skipped),
                "ignored": self.count(TestStatus::Ignored),
                "filtered": self.count(TestStatus::Filtered),
            })
        });
        serde_json::json!({
            "project": self.project,
            "checkout": self.root.display().to_string(),
            "head": tree.head,
            "git_tree": tree.git_tree,
            "clean": clean,
            "dirty": tree.dirty,
            "observation_error": tree.observation_error,
            "job_id": self.job_id,
            "command": self.command,
            "args": self.args,
            "tests": tests,
            "compiler_errors": self.errors(),
            "machine_fault": self.machine_fault(),
            "status": self.status(),
            "run_id": run_id,
        })
    }

    fn summary(&self, elapsed: Duration, id: Option<i64>, known: &BaseFailures) -> String {
        let errors = self
            .diagnostics
            .iter()
            .filter(|d| d.level == "error")
            .count();
        let warnings = self
            .diagnostics
            .iter()
            .filter(|d| d.level == "warning")
            .count();
        let stages: Vec<String> = self
            .stages
            .iter()
            .map(|s| format!("{} {}", s.name, seconds(s.duration)))
            .collect();
        let mut out = format!(
            "{} {}: {} in {} ({})",
            self.project,
            self.command,
            if self.failure.is_some() {
                "FAILED"
            } else {
                "passed"
            },
            seconds(elapsed),
            stages.join(", ")
        );
        if !self.tests.is_empty() {
            out += &format!(
                "\n  reported tests: {} passed, {} failed, {} flaky, {} skipped ({} by ignore selection, {} filtered)",
                self.count(TestStatus::Passed),
                self.count(TestStatus::Failed),
                self.count(TestStatus::Flaky),
                self.count(TestStatus::Skipped)
                    + self.count(TestStatus::Ignored)
                    + self.count(TestStatus::Filtered),
                self.count(TestStatus::Ignored),
                self.count(TestStatus::Filtered)
            );
        }
        if self.test_reported && self.tests.is_empty() {
            out += "\n  tests: no outcomes reported; unlisted binaries are not counted";
        }
        if errors + warnings > 0 {
            out += &format!("\n  diagnostics: {errors} errors, {warnings} warnings");
            if let Some(after) = self.builds.iter().find_map(|build| build.first_error) {
                out += &format!(", first error after {}", seconds(after));
            }
        }
        if !self.builds.is_empty() {
            let rebuilt: usize = self.builds.iter().map(|build| build.rebuilt.len()).sum();
            let fresh: usize = self.builds.iter().map(|build| build.fresh).sum();
            out += &format!("\n  Cargo units: {rebuilt} compiled, {fresh} fresh");
        }
        let (old, new): (Vec<_>, Vec<_>) = self
            .tests
            .iter()
            .filter(|t| t.status == TestStatus::Failed)
            .map(|t| (t, known.get(&(t.binary.clone(), t.name.clone()))))
            .partition(|(_, before)| before.is_some());
        for (test, before) in new.into_iter().chain(old) {
            out += &format!("\n  failed: {} {}", test.binary, test.name);
            if let Some(before) = before {
                out += &format!(" ({before})");
            }
        }
        if let Some(failure) = &self.failure {
            out += &format!("\n  {failure}");
        }
        match (id, self.failure.is_some()) {
            (Some(id), true) => {
                out += &format!(
                    "\n  recorded as run {id}; details: {} why {id}",
                    crate::cargo::xtask(&self.root)
                )
            }
            (Some(id), false) => out += &format!("\n  recorded as run {id}"),
            (None, _) => {}
        }
        out
    }
}

/// Cargo's spelling of arguments shared with `test`: nextest calls the
/// compiler's job count `--build-jobs`, Cargo `--jobs`.
pub(crate) fn cargo_arguments<'a>(args: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut own = true;
    args.map(|arg| {
        own &= arg != "--";
        match arg.strip_prefix("--build-jobs") {
            Some(value) if own && (value.is_empty() || value.starts_with('=')) => {
                format!("--jobs{value}")
            }
            _ => arg.to_owned(),
        }
    })
    .collect()
}

/// A hash of the variables that change what Cargo builds or how nextest and
/// the tests run, without those that only place output, name services or
/// identify the job. Equal hashes are needed to call two scopes the same.
pub(crate) fn environment_digest(
    variables: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> String {
    let mut relevant: Vec<(String, String)> = variables
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .filter(|(name, _)| {
            ["CARGO", "RUST", "NEXTEST", "PROPTEST", "DEVKIT_", "SQLX_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                && !["CARGO_MANIFEST", "CARGO_PKG_", "CARGO_BIN_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                && !matches!(
                    name.as_str(),
                    "CARGO"
                        | "CARGO_HOME"
                        | "CARGO_MAKEFLAGS"
                        | "CARGO_TARGET_DIR"
                        | "CARGO_PRIMARY_PACKAGE"
                        | "RUSTUP_HOME"
                        | "RUSTC_WRAPPER"
                        | "DEVKIT_JOB_ID"
                        | "DEVKIT_SCRATCH"
                        | "DEVKIT_JUNIT"
                        | "DEVKIT_JUNIT_DIR"
                        | "DEVKIT_RUN_RESULT"
                        | "DEVKIT_PG_SOCKET"
                        | "DEVKIT_NATS_URL"
                )
        })
        .collect();
    relevant.sort();
    let mut hasher = blake3::Hasher::new();
    for (name, value) in relevant {
        for text in [name, value] {
            hasher.update(&(text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
    }
    hasher.finalize().to_hex().to_string()
}

/// Copies a child's standard error to this process's and returns its first
/// error with the lines that explain it, without colours, at most 2 KiB.
fn forward_errors(stream: process::ChildStderr) -> String {
    const LIMIT: usize = 2048;
    let mut stream = BufReader::new(stream);
    let mut line = Vec::new();
    let mut found = String::new();
    loop {
        line.clear();
        match stream.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                eprintln!("devkit: reading command errors: {error}");
                break;
            }
        }
        // Losing our own stderr must not stop the child from being drained.
        io::stderr().write_all(&line).ok();
        if found.len() < LIMIT {
            let text = strip_ansi(&String::from_utf8_lossy(&line));
            if !found.is_empty() || text.trim_start().starts_with("error") {
                found.push_str(&text);
            }
        }
    }
    let end = found
        .char_indices()
        .map(|(at, _)| at)
        .take_while(|at| *at <= LIMIT)
        .last()
        .filter(|_| found.len() > LIMIT)
        .unwrap_or(found.len());
    found.truncate(end);
    found.trim_end().to_owned()
}

fn seconds(duration: Duration) -> String {
    format!("{:.1}s", duration.as_secs_f64())
}

/// A command's program and leading subcommands, such as `cargo nextest run`.
fn describe(command: &Command) -> String {
    let mut words = vec![command.get_program().to_string_lossy().into_owned()];
    words.extend(
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .take_while(|a| !a.starts_with('-')),
    );
    words.join(" ")
}

pub(crate) fn status(command: &mut Command) -> Result {
    let status = command.status().map_err(|e| format!("{command:?}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{}` exited with {status}", describe(command)).into())
    }
}

fn diagnostic(message: &Value) -> Option<Diagnostic> {
    let inner = &message["message"];
    let level = inner["level"].as_str()?;
    if !matches!(level, "error" | "warning") {
        return None;
    }
    let mut primary = inner["spans"]
        .as_array()
        .and_then(|spans| spans.iter().find(|s| s["is_primary"] == true));
    // An error inside a library macro points into that library. Name the
    // place in the workspace that called it.
    while let Some(span) = primary
        && span["file_name"]
            .as_str()
            .is_some_and(|file| Path::new(file).is_absolute())
        && span["expansion"]["span"].is_object()
    {
        primary = Some(&span["expansion"]["span"]);
    }
    Some(Diagnostic {
        package: package_name(message["package_id"].as_str().unwrap_or_default()),
        level: level.to_owned(),
        code: inner["code"]["code"].as_str().map(str::to_owned),
        file: primary
            .and_then(|s| s["file_name"].as_str())
            .map(str::to_owned),
        line: primary
            .and_then(|s| s["line_start"].as_u64())
            .map(|l| l as u32),
        text: strip_ansi(inner["rendered"].as_str().unwrap_or_default()),
    })
}

/// The package name in a cargo package ID: `path+file:///x/foo#0.1.0` is
/// `foo`, `path+file:///x/crates/model#polylogue-model@0.1.0` is
/// `polylogue-model`.
fn package_name(id: &str) -> String {
    match id.rsplit_once('#') {
        Some((_, fragment)) if fragment.contains('@') => {
            fragment.split('@').next().unwrap_or(fragment).to_owned()
        }
        Some((path, _)) => path.rsplit('/').next().unwrap_or(path).to_owned(),
        None => id.to_owned(),
    }
}

pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Owns only its exclusive child, never the inherited job scratch parent,
/// which the job runner removes after the job, even one killed before Drop.
/// The path is the directory's own, never an alias through a link: code under
/// test may refuse links, and does.
pub(crate) struct RunTemp {
    directory: PathBuf,
}

impl RunTemp {
    pub(crate) fn new() -> Result<Self> {
        Self::with_roots(
            &env::temp_dir(),
            env::var_os("DEVKIT_SCRATCH").as_deref().map(Path::new),
        )
    }

    fn with_roots(inherited: &Path, job: Option<&Path>) -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = if let Some(job) = job {
            let metadata = fs::symlink_metadata(job)
                .map_err(|error| format!("job scratch {}: {error}", job.display()))?;
            if !job.is_absolute() || !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err("DEVKIT_SCRATCH must name an existing absolute directory".into());
            }
            job
        } else if Path::new("/dev/shm").is_dir() {
            Path::new("/dev/shm")
        } else {
            inherited
        };
        loop {
            let path = base.join(format!(
                "dk-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Ok(Self { directory: path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("{}: {error}", path.display()).into()),
            }
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.directory
    }
}

impl Drop for RunTemp {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.directory) {
            eprintln!("devkit: {}: {error}", self.directory.display());
        }
    }
}

#[cfg(test)]
mod temp_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod nextest_tests;

#[cfg(test)]
mod tree_tests;
