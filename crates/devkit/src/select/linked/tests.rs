use crate::{
    Tree,
    local_link::LocalLink,
    select::{Plan, Rule, Selection, Workspace},
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// A shared repository in which `top` uses `base` and `other` stands alone,
/// and a product pinning it: `reader` uses `top`, `client` uses `reader`,
/// `media` uses `other` and `plain` uses nothing shared.
struct Fixture {
    directory: tempfile::TempDir,
    repository: String,
}

fn package(root: &Path, name: &str, dependencies: &str) {
    let directory = root.join(name);
    fs::create_dir_all(directory.join("src")).unwrap();
    fs::write(directory.join("src/lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();
    fs::write(
        directory.join("Cargo.toml"),
        format!(
            "[package]\nname = '{name}'\nversion = '1.0.0'\nedition = '2024'\n\
             [dependencies]\n{dependencies}"
        ),
    )
    .unwrap();
}

fn git(root: &Path, args: &[&str]) {
    let identity = [
        "-c",
        "user.name=Synthetic",
        "-c",
        "user.email=synthetic@example.invalid",
    ];
    super::git(root, &[&identity[..], args].concat()).unwrap();
}

fn commit(root: &Path) {
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "synthetic"]);
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let shared = directory.path().join("shared");
        package(&shared, "base", "");
        package(&shared, "top", "base = { path = '../base' }\n");
        package(&shared, "other", "");
        fs::write(
            shared.join("Cargo.toml"),
            "[workspace]\nmembers = ['base', 'top', 'other']\nresolver = '3'\n",
        )
        .unwrap();
        fs::write(shared.join("README.md"), "Shared crates.\n").unwrap();
        crate::cargo_metadata(&shared, &[""; 0]).unwrap();
        git_init(&shared);
        let fixture = Self {
            repository: format!("file://{}", shared.display()),
            directory,
        };
        let product = fixture.product();
        let uses = |name: &str| {
            format!(
                "{name} = {{ git = '{}', branch = 'master' }}\n",
                fixture.repository
            )
        };
        package(&product, "reader", &uses("top"));
        package(&product, "client", "reader = { path = '../reader' }\n");
        package(&product, "media", &uses("other"));
        package(&product, "plain", "");
        fs::create_dir(product.join(".cargo")).unwrap();
        for (path, text) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['reader', 'client', 'media', 'plain']\nresolver = '3'\n",
            ),
            (
                ".cargo/config.toml",
                "include = [{ path = 'local.toml', optional = true }]\n",
            ),
            (".gitignore", "/.cargo/local.toml\n"),
        ] {
            fs::write(product.join(path), text).unwrap();
        }
        crate::cargo_metadata(&product, &[""; 0]).unwrap();
        git_init(&product);
        fixture
    }

    fn product(&self) -> PathBuf {
        self.directory.path().join("product")
    }

    /// The linked checkout: a clone of the shared repository.
    fn checkout(&self) -> PathBuf {
        let checkout = self.directory.path().join("checkout");
        if !checkout.exists() {
            super::git(
                self.directory.path(),
                &["clone", "-q", &self.repository, "checkout"],
            )
            .unwrap();
        }
        checkout
    }

    fn link(&self) {
        LocalLink {
            root: &self.product(),
            repository: &self.repository,
        }
        .link(&self.checkout())
        .unwrap();
    }

    fn plan(&self) -> Plan {
        let workspace = Workspace::read(&self.product()).unwrap();
        workspace
            .plan(
                &crate::select::Changes::capture(
                    &self.product(),
                    "master",
                    &Tree::observe(&self.product()),
                )
                .unwrap(),
            )
            .unwrap()
    }

    /// The members whose tests run, each with its dependents.
    fn consumers(&self) -> Vec<String> {
        match self.plan().selection {
            Selection::Workspace => vec!["everything".into()],
            Selection::Tests(tests) => {
                assert!(tests.packages.is_empty() && tests.functions.is_empty());
                tests.with_dependents.into_iter().collect()
            }
        }
    }
}

fn git_init(root: &Path) {
    git(root, &["init", "-q", "-b", "master"]);
    commit(root);
}

#[test]
fn a_changed_shared_crate_selects_and_names_only_its_consumers() {
    let fixture = Fixture::new();
    fixture.link();
    assert!(
        fixture.consumers().is_empty(),
        "nothing differs from the pin"
    );

    // Uncommitted, and reaching `reader` through `top`.
    let base = fixture.checkout().join("base/src/lib.rs");
    fs::write(&base, "pub fn value() -> u16 { 1 }\n").unwrap();
    assert_eq!(fixture.consumers(), ["reader"]);
    let plan = fixture.plan();
    let text = plan.files[0].rules[0].describe();
    assert!(text.contains("reader") && text.contains("top"), "{text}");
    assert_eq!(
        plan.build,
        Some(BTreeSet::from(["client".into(), "reader".into()]))
    );

    // Committing the change in the checkout does not hide it.
    commit(&fixture.checkout());
    assert_eq!(fixture.consumers(), ["reader"]);
    fs::write(
        fixture.checkout().join("other/src/lib.rs"),
        "pub fn value() {}\n",
    )
    .unwrap();
    assert_eq!(fixture.consumers(), ["media", "reader"]);
}

#[test]
fn changes_of_the_product_and_of_the_checkout_are_both_selected() {
    let fixture = Fixture::new();
    fixture.link();
    fs::write(
        fixture.checkout().join("other/src/lib.rs"),
        "pub fn value() {}\n",
    )
    .unwrap();
    fs::write(
        fixture.product().join("plain/src/lib.rs"),
        "pub fn value() {}\n",
    )
    .unwrap();
    assert_eq!(fixture.consumers(), ["media", "plain"]);
}

#[test]
fn tests_and_prose_of_the_shared_crates_select_nothing() {
    let fixture = Fixture::new();
    fixture.link();
    fs::create_dir(fixture.checkout().join("base/tests")).unwrap();
    fs::write(
        fixture.checkout().join("base/tests/behavior.rs"),
        "#[test]\nfn holds() {}\n",
    )
    .unwrap();
    fs::write(fixture.checkout().join("README.md"), "Changed.\n").unwrap();
    let plan = fixture.plan();
    assert!(plan.selection.is_empty());
    assert_eq!(plan.files[0].rules, [Rule::NoConsumer]);
}

#[test]
fn a_change_of_unknown_reach_selects_the_workspace() {
    // A workspace setting of the shared crates.
    let fixture = Fixture::new();
    fixture.link();
    let manifest = fixture.checkout().join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, format!("{text}\n[profile.dev]\nopt-level = 1\n")).unwrap();
    assert_eq!(fixture.consumers(), ["everything"]);

    // A checkout without the pinned commit.
    let fixture = Fixture::new();
    let checkout = fixture.checkout();
    fs::remove_dir_all(checkout.join(".git")).unwrap();
    git(&checkout, &["init", "-q", "-b", "master"]);
    git(&checkout, &["add", "."]);
    git(&checkout, &["commit", "-qm", "unrelated"]);
    fixture.link();
    assert_eq!(fixture.consumers(), ["everything"]);
}

#[test]
fn a_shared_crate_used_outside_the_workspace_selects_everything() {
    let fixture = Fixture::new();
    let outside = fixture.directory.path().join("outside");
    package(
        &outside,
        "bridge",
        &format!(
            "base = {{ git = '{}', branch = 'master' }}\n[workspace]\n",
            fixture.repository
        ),
    );
    package(
        &fixture.product(),
        "plain",
        &format!(
            "bridge = {{ path = '{}' }}\n",
            outside.join("bridge").display()
        ),
    );
    crate::cargo_metadata(&fixture.product(), &[""; 0]).unwrap();
    commit(&fixture.product());
    fixture.link();
    assert!(fixture.consumers().is_empty());
    fs::write(
        fixture.checkout().join("base/src/lib.rs"),
        "pub fn value() {}\n",
    )
    .unwrap();
    assert_eq!(fixture.consumers(), ["everything"]);
}

#[test]
fn a_checkout_edited_after_the_capture_is_refused() {
    let fixture = Fixture::new();
    fixture.link();
    let root = fixture.product();
    let captured = crate::select::Changes::capture(&root, "master", &Tree::observe(&root)).unwrap();
    fs::write(
        fixture.checkout().join("other/src/lib.rs"),
        "pub fn value() {}\n",
    )
    .unwrap();
    let error = Workspace::read(&root)
        .unwrap()
        .affected(&captured)
        .unwrap_err();
    assert!(error.contains("linked checkout changed"), "{error}");
}
