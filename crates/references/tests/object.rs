//! The global form: what it reads, what it prints and what it refuses.

use proptest::prelude::*;
use references::{Object, ObjectError, Product};

fn object(product: Product, kind: &str, id: &str) -> Object {
    Object::new(product, kind, id).unwrap()
}

#[test]
fn a_global_reference_reads_and_prints_its_object() {
    for (text, expected) in [
        (
            "sinex:ev/0190a1b2",
            object(Product::Sinex, "ev", "0190a1b2"),
        ),
        // Sinex's record coordinates keep their slashes inside the identity.
        (
            "sinex:record/m1/120/shell.command/0",
            object(Product::Sinex, "record", "m1/120/shell.command/0"),
        ),
        (
            "polylogue:input/a%40b%23c%25d%20e",
            object(Product::Polylogue, "input", "a@b#c%d e"),
        ),
        // The identity is opaque: text like another reference is not reread.
        (
            "polylogue:locator/file:host/root/path",
            object(Product::Polylogue, "locator", "file:host/root/path"),
        ),
    ] {
        assert_eq!(Object::parse(text).as_ref(), Ok(&expected), "{text}");
        assert_eq!(expected.to_string(), text);
    }
    // A `%` that starts no escape is a literal `%`.
    assert_eq!(
        Object::parse("polylogue:input/100%"),
        Ok(object(Product::Polylogue, "input", "100%"))
    );
}

#[test]
fn qualified_input_names_the_same_object() {
    for (text, expected) in [
        (
            " \t<sinex:ev/a<z>%40a%2540%23>\n",
            object(Product::Sinex, "ev", "a<z>@a%40#"),
        ),
        (
            "<sinex:undeclared/x>",
            object(Product::Sinex, "undeclared", "x"),
        ),
    ] {
        assert_eq!(Object::parse(text), Ok(expected), "{text}");
    }
    // Qualified input is never read as another form, and brackets do not nest.
    for text in [
        "<session:claude-code:abc>",
        "<@1>",
        "<https://example.test/a>",
        "<<sinex:ev/a>>",
        "<sinex:ev/a",
        "<>",
    ] {
        assert!(
            matches!(Object::parse(text), Err(ObjectError::NotGlobal(_))),
            "{text}"
        );
    }
}

#[test]
fn a_revision_or_a_place_is_refused_by_name() {
    for text in [
        "sinex:ev/x@2",
        "sinex:ev/x@",
        "sinex:ev/x#b=0-4",
        "sinex:ev/x#nonsense",
        "sinex:ev/x#",
        "<sinex:ev/x@2#t=30>",
    ] {
        let error = Object::parse(text).unwrap_err();
        assert_eq!(error, ObjectError::NotWhole(text.into()));
        assert!(
            error
                .to_string()
                .starts_with(&format!("`{text}` names a revision or a place"))
        );
    }
}

#[test]
fn malformed_references_are_refused() {
    use ObjectError::{BadKind, EmptyId, NotGlobal, NotUtf8};
    for (text, expected) in [
        ("no-kind", NotGlobal("no-kind".into())),
        (
            "session:claude-code:abc",
            NotGlobal("session:claude-code:abc".into()),
        ),
        ("sinex:ev", NotGlobal("sinex:ev".into())),
        ("sinex:ev/", EmptyId("sinex:ev/".into())),
        ("sinex:Ev/x", BadKind("Ev".into())),
        ("sinex:/x", BadKind(String::new())),
        ("sinex:polylogue/x", BadKind("polylogue".into())),
        ("sinex:ev/%FF", NotUtf8("sinex:ev/%FF".into())),
    ] {
        assert_eq!(Object::parse(text), Err(expected), "{text}");
    }
}

fn identity() -> impl Strategy<Value = String> {
    prop_oneof![
        // Every character class the grammar treats specially, plus ordinary text.
        proptest::collection::vec(
            prop::sample::select(vec![
                "a1", ":", "/", "@", "#", "%", "%41", " ", "\u{e4}", "&", "<", ">",
            ]),
            1..8,
        )
        .prop_map(|parts| parts.concat()),
        proptest::collection::vec(any::<char>(), 1..40)
            .prop_map(|characters| characters.into_iter().collect::<String>()),
    ]
}

proptest! {
    #[test]
    fn round_trip(
        product in prop::sample::select(vec![Product::Polylogue, Product::Sinex]),
        kind in "[a-z][a-z0-9_-]{0,6}",
        id in identity(),
    ) {
        prop_assume!(Object::new(product, &kind, &id).is_ok());
        let object = object(product, &kind, &id);
        prop_assert_eq!(Object::parse(&object.to_string()), Ok(object));
    }
}
