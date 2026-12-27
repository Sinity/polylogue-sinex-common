use super::{COMMON_PATCH_FILE, LINKS, LocalLink, linked};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Fixture {
    directory: tempfile::TempDir,
    repository: String,
    first: PathBuf,
    second: PathBuf,
}

impl Fixture {
    /// A committed consumer of the crate `shared` from a Git repository, and
    /// two local checkouts: `first` satisfies it, `second` does not.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let remote = directory.path().join("remote");
        package(&remote, "shared", "1.0.0", "");
        commit(&remote);
        let repository = format!("file://{}", remote.display());
        let consumer = directory.path().join("consumer");
        package(
            &consumer,
            "consumer",
            "0.1.0",
            &dependency("shared", &repository, "1"),
        );
        fs::create_dir(consumer.join(".cargo")).unwrap();
        fs::write(
            consumer.join(".cargo/config.toml"),
            "include = [{ path = \"local.toml\", optional = true }]\n",
        )
        .unwrap();
        fs::write(consumer.join(".gitignore"), "/.cargo/local.toml\n").unwrap();
        cargo(&consumer, &["metadata", "--format-version", "1"]);
        commit(&consumer);
        let first = directory.path().join("checkout with \"quotes\"");
        let second = directory.path().join("new checkout");
        package(&first, "shared", "1.0.0", "");
        package(&second, "shared", "2.0.0", "");
        Self {
            directory,
            repository,
            first,
            second,
        }
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join("consumer")
    }

    fn link(&self, checkout: &Path) -> Result<Vec<String>, String> {
        LocalLink {
            root: &self.root(),
            repository: &self.repository,
        }
        .link(checkout)
    }

    fn unlink(&self) -> bool {
        LocalLink {
            root: &self.root(),
            repository: &self.repository,
        }
        .unlink()
        .unwrap()
    }

    /// Every file of the consumer outside `.git`, with its bytes.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn collect(directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    files.insert(path.clone(), fs::read(&path).unwrap());
                } else if path.file_name().unwrap() != ".git" {
                    collect(&path, files);
                }
            }
        }
        let mut files = BTreeMap::new();
        collect(&self.root(), &mut files);
        files
    }

    /// Where a build that may not change its lock takes the crate `name`
    /// from: a local directory, or None for the pinned repository.
    fn built_from(&self, name: &str) -> Option<PathBuf> {
        let graph = crate::cargo_metadata(&self.root(), &["--locked"]).unwrap();
        let package = graph["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|package| package["name"] == name)
            .unwrap();
        package["source"].is_null().then(|| {
            let manifest = Path::new(package["manifest_path"].as_str().unwrap());
            manifest.parent().unwrap().to_owned()
        })
    }
}

#[test]
fn a_link_changes_no_tracked_file_and_unlinking_leaves_nothing() {
    let fixture = Fixture::new();
    let original = fixture.files();
    assert_eq!(fixture.built_from("shared"), None);
    assert_eq!(fixture.link(&fixture.first).unwrap(), ["shared"]);
    assert_eq!(fixture.built_from("shared"), Some(fixture.first.clone()));
    let during = fixture.files();
    for (path, bytes) in &original {
        assert_eq!(during.get(path), Some(bytes), "{}", path.display());
    }
    let status = command(&fixture.root(), "git", &["status", "--porcelain"]);
    assert_eq!(status, "", "Git sees the link");
    assert!(fixture.unlink());
    assert_eq!(fixture.files(), original);
    assert_eq!(fixture.built_from("shared"), None);
    assert!(!fixture.unlink());
}

#[test]
fn a_shared_crate_reached_only_through_another_dependency_is_linked() {
    let fixture = Fixture::new();
    package(
        &fixture.directory.path().join("bridge"),
        "bridge",
        "0.1.0",
        &dependency("shared", &fixture.repository, "1"),
    );
    package(
        &fixture.root(),
        "consumer",
        "0.1.0",
        "[dependencies]\nbridge = { path = \"../bridge\" }\n",
    );
    assert_eq!(fixture.link(&fixture.first).unwrap(), ["shared"]);
    assert_eq!(fixture.built_from("shared"), Some(fixture.first.clone()));
}

#[test]
fn a_checkout_that_does_not_satisfy_the_workspace_changes_nothing() {
    let fixture = Fixture::new();
    let original = fixture.files();
    let error = fixture.link(&fixture.second).unwrap_err();
    assert!(error.contains("shared still resolves to Git"), "{error}");
    assert_eq!(fixture.files(), original);

    fixture.link(&fixture.first).unwrap();
    let linked = fixture.files();
    fixture.link(&fixture.second).unwrap_err();
    assert_eq!(fixture.files(), linked);
    assert_eq!(fixture.built_from("shared"), Some(fixture.first.clone()));
}

#[test]
fn a_relink_builds_from_the_new_checkout_alone() {
    let fixture = Fixture::new();
    fixture.link(&fixture.first).unwrap();
    let moved = fixture.directory.path().join("moved");
    fs::rename(&fixture.first, &moved).unwrap();
    fixture.link(&moved).unwrap();
    assert_eq!(fixture.built_from("shared"), Some(moved));
    let resolved = fs::read_dir(fixture.root().join(LINKS))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().is_dir())
        .count();
    assert_eq!(resolved, 1, "the lock of the replaced link stays");
}

#[test]
fn a_new_shared_package_links_before_it_exists_in_the_git_source() {
    let fixture = Fixture::new();
    add_new_packages(&fixture.first, "1.0.0");
    let manifest = fixture.root().join("Cargo.toml");
    let mut text = fs::read_to_string(&manifest).unwrap();
    let new = dependency("new-package", &fixture.repository, "1");
    text.push_str(new.strip_prefix("[dependencies]\n").unwrap());
    fs::write(&manifest, text).unwrap();
    assert_eq!(
        fixture.link(&fixture.first).unwrap(),
        ["new-package", "shared"]
    );
    let patch = fs::read_to_string(fixture.root().join(COMMON_PATCH_FILE)).unwrap();
    assert!(!patch.contains("unused-package"));
    assert_eq!(
        fixture.built_from("new-package"),
        Some(fixture.first.join("new-package"))
    );
}

/// The Cargo calls of one link: the checkout's crates, the workspace with
/// every crate patched, and with the crates it uses.
const CALLS: usize = 3;

/// A link killed after any of its Cargo calls leaves what builds use as it
/// was, and the next link or unlink works.
#[test]
fn a_killed_link_leaves_the_build_as_it_was() {
    let fixture = Fixture::new();
    let original = fixture.files();
    for call in 1..=CALLS {
        killed_link(&fixture, call);
        assert!(!linked(&fixture.root()), "call {call}");
        assert_eq!(fixture.built_from("shared"), None, "call {call}");
        fixture.unlink();
        assert_eq!(fixture.files(), original, "call {call}");
    }
    let other = fixture.directory.path().join("other");
    package(&other, "shared", "1.0.0", "");
    fixture.link(&other).unwrap();
    for call in 1..=CALLS {
        killed_link(&fixture, call);
        assert_eq!(fixture.built_from("shared"), Some(other.clone()), "{call}");
    }
    fixture.link(&fixture.first).unwrap();
    assert_eq!(fixture.built_from("shared"), Some(fixture.first.clone()));
    fixture.unlink();
    assert_eq!(fixture.files(), original);
}

const KILLED_ROOT: &str = "DEVKIT_TEST_LINK_ROOT";
const KILLED_REPOSITORY: &str = "DEVKIT_TEST_LINK_REPOSITORY";
const KILLED_CHECKOUT: &str = "DEVKIT_TEST_LINK_CHECKOUT";

/// Links `first` in a process that dies by SIGKILL once its Cargo `call` ran.
fn killed_link(fixture: &Fixture, call: usize) {
    use std::os::unix::{fs::PermissionsExt as _, process::ExitStatusExt as _};
    let path = env::var_os("PATH").unwrap();
    let real = env::split_paths(&path)
        .map(|directory| directory.join("cargo"))
        .find(|cargo| cargo.is_file())
        .unwrap();
    let shim = fixture.directory.path().join("shim");
    let calls = shim.join("calls");
    fs::create_dir_all(&shim).unwrap();
    fs::write(&calls, "").unwrap();
    let cargo = shim.join("cargo");
    fs::write(
        &cargo,
        format!(
            "#!/bin/sh\n'{}' \"$@\"\nended=$?\necho >>'{calls}'\n\
             [ \"$(wc -l <'{calls}')\" -lt {call} ] || kill -9 $PPID\nexit $ended\n",
            real.display(),
            calls = calls.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let status = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "--ignored",
            "local_link::tests::link_until_killed",
        ])
        .env(
            "PATH",
            env::join_paths([shim].into_iter().chain(env::split_paths(&path))).unwrap(),
        )
        .env(KILLED_ROOT, fixture.root())
        .env(KILLED_REPOSITORY, &fixture.repository)
        .env(KILLED_CHECKOUT, &fixture.first)
        .output()
        .unwrap()
        .status;
    assert_eq!(status.signal(), Some(9), "call {call}: {status}");
}

#[test]
#[ignore = "the process a_killed_link_leaves_the_build_as_it_was kills"]
fn link_until_killed() {
    let Some(root) = env::var_os(KILLED_ROOT) else {
        return;
    };
    LocalLink {
        root: Path::new(&root),
        repository: &env::var(KILLED_REPOSITORY).unwrap(),
    }
    .link(Path::new(&env::var_os(KILLED_CHECKOUT).unwrap()))
    .unwrap();
}

fn dependency(name: &str, repository: &str, version: &str) -> String {
    format!(
        "[dependencies]\n{name} = {{ git = {}, branch = \"master\", version = \"{version}\" }}\n",
        serde_json::to_string(repository).unwrap()
    )
}

fn commit(root: &Path) {
    command(root, "git", &["init", "-q", "--initial-branch=master"]);
    command(root, "git", &["add", "."]);
    let author = [
        "-c",
        "user.name=Synthetic",
        "-c",
        "user.email=synthetic@example.invalid",
    ];
    command(
        root,
        "git",
        &[&author[..], &["commit", "-qm", "synthetic"]].concat(),
    );
}

fn add_new_packages(checkout: &Path, version: &str) {
    let manifest = checkout.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap().replace(
        "[workspace]",
        "[workspace]\nmembers = [\"new-package\", \"unused-package\"]",
    );
    fs::write(manifest, text).unwrap();
    for name in ["new-package", "unused-package"] {
        let directory = checkout.join(name);
        package(&directory, name, version, "");
        let manifest = directory.join("Cargo.toml");
        let text = fs::read_to_string(&manifest)
            .unwrap()
            .replace("[workspace]\n", "");
        fs::write(manifest, text).unwrap();
    }
}

fn package(root: &Path, name: &str, version: &str, dependencies: &str) {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();
    fs::write(root.join("Cargo.toml"), format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n[workspace]\n{dependencies}")).unwrap();
}

fn command(root: &Path, executable: &str, args: &[&str]) -> String {
    let output = Command::new(executable)
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn cargo(root: &Path, args: &[&str]) {
    let output = crate::cargo_command()
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
