use super::*;

#[test]
fn only_a_definite_mergeability_refusal_is_asked_again() {
    for refusal in [
        "gh exit status: 1: gh: Base branch was modified. Review and try the merge again. (HTTP 405)",
        "gh exit status: 1: gh: Pull Request is not mergeable (HTTP 405)",
    ] {
        assert!(awaits_mergeability(refusal), "{refusal}");
    }
    for other in [
        "gh exit status: 1: gh: Required status check \"local-check\" is expected. (HTTP 405)",
        "gh exit status: 1: gh: Head branch was modified. Review and try the merge again. (HTTP 409)",
        "gh exit status: 1: Connection reset by peer",
        "gh exit status: 1: gh: Bad Gateway (HTTP 502)",
    ] {
        assert!(!awaits_mergeability(other), "{other}");
    }
}
