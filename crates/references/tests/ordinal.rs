use proptest::prelude::*;
use references::{
    Catalog, Input, Kind, Locator, Object, Product, ProductCatalog, Reference, Selector, Target,
    UrlPattern,
};

fn catalog() -> Catalog {
    Catalog::new(
        Product::Polylogue,
        vec![
            ProductCatalog::new(
                Product::Polylogue,
                vec![
                    Kind::new("block"),
                    Kind::new("result"),
                    Kind::new("variant"),
                ],
            )
            .with_patterns(vec![
                UrlPattern::new(
                    "results.example",
                    "/{id}/{row}",
                    &[],
                    "result:{id}#ordinal={row}",
                )
                .unwrap(),
                UrlPattern::new(
                    "literal-results.example",
                    "/{id}/{row}",
                    &[],
                    "result:{id}#ordinal={row}",
                )
                .unwrap()
                .with_literal_capture("id")
                .unwrap(),
            ]),
        ],
    )
    .unwrap()
}

#[test]
fn bad_ordinals_are_refused_in_local_and_global_forms() {
    let catalog = catalog();
    for bad in ["", "01", "+1", "-1", "x", "18446744073709551616"] {
        assert!(
            catalog
                .parse(&format!("block:codex:m#ordinal={bad}"))
                .is_err()
        );
        assert!(Reference::parse(&format!("polylogue:block/codex:m#ordinal={bad}")).is_err());
    }
    assert!(Selector::parse("ordinal=0&ordinal=0").is_err());
}

#[test]
fn an_ordinal_stands_beside_a_text_range() {
    let catalog = catalog();
    let reference = Reference::parse("polylogue:block/codex:m#ordinal=2&b=0-4").unwrap();
    let selector = reference.selector().unwrap();
    assert_eq!(selector.ordinal, Some(2));
    let range = selector.text_range.as_ref().unwrap();
    assert_eq!((range.start(), range.end()), (0, 4));
    let local = "block:codex:m#ordinal=2&b=0-4";
    assert_eq!(catalog.written(&reference), local);
    assert_eq!(catalog.parse(local).unwrap(), reference);
}

#[test]
fn producer_patterns_keep_the_ordinal_when_fragments_add_text_ranges() {
    let catalog = catalog();
    for (url, id, range) in [
        ("https://results.example/a%2Fb/0", "a/b", None),
        ("https://results.example/a%2Fb/0#b=0-4", "a/b", Some((0, 4))),
        (
            "https://literal-results.example/a%2fb/0#b=0-4",
            "a%2fb",
            Some((0, 4)),
        ),
    ] {
        let parsed = catalog.read_url(url).unwrap();
        let Target::Object(object) = parsed.target() else {
            panic!("object expected")
        };
        assert_eq!((object.kind(), object.id()), ("result", id));
        assert_eq!(parsed.selector().unwrap().ordinal, Some(0));
        assert_eq!(
            parsed
                .selector()
                .unwrap()
                .text_range
                .as_ref()
                .map(|r| (r.start(), r.end())),
            range
        );
    }
    assert!(
        catalog
            .read_url("https://results.example/k/0#ordinal=1")
            .is_err()
    );
}

#[test]
fn locator_addresses_keep_ordinals_beside_named_places() {
    let located = Locator::from_url("https://docs.example/a#ordinal=2&id=section").unwrap();
    let selected = located.selector.unwrap();
    assert_eq!(selected.ordinal, Some(2));
    assert_eq!(selected.id.as_deref(), Some("section"));
}

proptest! {
    #[test]
    fn opaque_member_identities_round_trip_without_reinterpreting_punctuation(
        kind in prop::sample::select(vec!["block", "result", "variant"]),
        id in prop::collection::vec(any::<char>(), 1..40).prop_map(|chars| chars.into_iter().collect::<String>()),
        revision in prop::option::of(prop::collection::vec(any::<char>(), 1..20).prop_map(|chars| chars.into_iter().collect::<String>())),
        ordinal in any::<u64>(),
    ) {
        let revision = if kind == "variant" { revision } else { None };
        let reference = Reference::object(Object::new(Product::Polylogue, kind, &id, revision.as_deref()).unwrap())
            .with_selector(Some(Selector { ordinal: Some(ordinal), ..Default::default() }));
        let catalog = catalog();
        prop_assert_eq!(catalog.parse(&catalog.written(&reference)).unwrap(), reference.clone());
        prop_assert_eq!(catalog.read_input(&catalog.written(&reference)).unwrap(), Input::Reference(reference.clone()));
        prop_assert_eq!(Reference::parse(&reference.global()).unwrap(), reference);
    }
}
