//! A query-language kind becomes the failure kind of the same name.
use command_surface::FailureKind;
use query_language::ErrorKind;

#[test]
fn every_language_kind_converts_to_the_failure_kind_of_the_same_name() {
    for kind in ErrorKind::ALL {
        let failure = FailureKind::from(kind);
        let name = serde_json::to_value(failure).unwrap();
        assert_eq!(name, kind.code(), "{kind:?}");
        assert!(FailureKind::ALL.contains(&failure));
        assert_eq!(failure.exit_code(), 2, "a refused query is a usage error");
    }
}
