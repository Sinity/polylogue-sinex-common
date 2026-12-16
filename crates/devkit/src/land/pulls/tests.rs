use super::*;
use serde_json::json;
#[test]
fn only_explicit_verification_can_include_a_draft_and_never_a_fork() {
    let mut pr = json!({"state":"open","draft":true,"base":{"ref":"master"},"head":{"repo":{"full_name":"org/project"}}});
    assert!(!eligible(&pr, "Org/Project", "master", false));
    assert!(eligible(&pr, "Org/Project", "master", true));
    pr["draft"] = json!(false);
    assert!(eligible(&pr, "Org/Project", "master", false));
    pr["head"]["repo"]["full_name"] = json!("fork/project");
    assert!(!eligible(&pr, "Org/Project", "master", true));
}
