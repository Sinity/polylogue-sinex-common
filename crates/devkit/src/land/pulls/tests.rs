use super::*;
use serde_json::json;

fn rules() -> BTreeSet<String> {
    BTreeSet::from(["quick".to_owned(), "check".to_owned()])
}

fn quick() -> Value {
    json!({"name":"quick","status":"COMPLETED","conclusion":"SUCCESS","isRequired":true})
}

#[test]
fn the_queue_needs_quick_even_if_an_earlier_batch_passed() {
    let green = json!({"context":"check","state":"SUCCESS","isRequired":true});
    assert_eq!(checks(&json!([green]), &rules()), Admission::Waiting);
    assert_eq!(checks(&json!([quick(), green]), &rules()), Admission::Stage);
    assert_eq!(checks(&json!([quick()]), &rules()), Admission::Stage);
    let mut required = rules();
    required.insert("new gate".into());
    assert_eq!(checks(&json!([quick()]), &required), Admission::Waiting);
}

#[test]
fn newest_required_result_wins_even_with_a_green_unrelated_job() {
    let pending =
        json!({"name":"quick","status":"QUEUED","isRequired":true,"startedAt":"2026-10-05"});
    let red =
        json!({"name":"quick","conclusion":"FAILURE","isRequired":true,"startedAt":"2026-10-04"});
    let green = json!({"name":"quick","conclusion":"SUCCESS","status":"COMPLETED","isRequired":false,"startedAt":"2026-10-06"});
    assert!(matches!(
        checks(&json!([red, green, quick()]), &rules()),
        Admission::Blocked(_)
    ));
    assert_eq!(
        checks(&json!([pending, red, green, quick()]), &rules()),
        Admission::Waiting
    );
}

#[test]
fn direct_landing_uses_only_the_successful_checks_base_annotation() {
    let base = "b".repeat(40);
    let required = BTreeSet::from(["check".to_string()]);
    let mut run = json!({"name":"check","status":"COMPLETED","conclusion":"SUCCESS","isRequired":true,
        "annotations":{"nodes":[{"title":"ignore","message": "a".repeat(40)},{"title":"tested base","message":base}]}});
    assert_eq!(
        checks(&json!([run]), &required),
        Admission::Direct(Some(base))
    );
    run["annotations"] = Value::Null;
    assert_eq!(checks(&json!([run]), &required), Admission::Direct(None));
}

#[test]
fn sent_back_only_blocks_the_named_head_and_never_stages_forks() {
    let head = "a".repeat(40);
    let mut row = json!({"number":8,"state":"OPEN","headRefOid":head,"title":"a title",
        "baseRefName":"master","isDraft":false,"isCrossRepository":false,"mergeable":"MERGEABLE",
        "comments":{"nodes":[{"body":format!("<!-- land-queue sent back {head} -->")}]},
        "commits":{"nodes":[{"commit":{"oid":head,"statusCheckRollup":{"contexts":{"nodes":[quick()]}}}}]}});
    let state = |r: &Value| admit(r, "master", &rules()).unwrap().1;
    assert!(matches!(state(&row), Admission::Blocked(_)));
    row["headRefOid"] = json!("b".repeat(40));
    assert_eq!(state(&row), Admission::Waiting);
    row["commits"]["nodes"][0]["commit"]["oid"] = row["headRefOid"].clone();
    assert_eq!(state(&row), Admission::Stage);
    row["isCrossRepository"] = json!(true);
    assert!(matches!(state(&row), Admission::Blocked(_)));
}

#[test]
fn nearest_manifest_and_global_configuration_control_base_overlap() {
    let dirs = ["crates/a", "crates/a/nested", "crates/ab"];
    let paths =
        "README.md\0crates/a/nested/test.rs\0docs/notes.md\0crates/abc/src/x.rs\0xtask/main.rs\0";
    assert_eq!(
        units(paths, &dirs),
        BTreeSet::from(["crates/a/nested", "crates", "xtask"])
    );
    assert_eq!(
        units(".github/workflows/check.yml\0Cargo.lock\0", &dirs),
        BTreeSet::from(["*"])
    );
}
