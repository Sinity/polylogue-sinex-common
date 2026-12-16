use super::*;

#[test]
fn renamed_discards_are_diagnosed_without_rejecting_guards_or_propagation() {
    let file = syn::parse_quote! {
        fn example() {
            let _listener: Listener = start();
            let _read = reader.read()?;
            let _checked = open().unwrap();
            let _unhandled = std::fs::remove_file("file");
            let _disconnected = tx.send(());
            let _finished: Result<(), Error> = future.await;
            read().map_err(|_cause| "lost")?;
            read().map_err(|cause| format!("reading failed: {cause}"))?;
        }
    };
    let mut bindings = Bindings::default();
    bindings.visit_file(&file);
    let errors: Vec<_> = bindings.0.into_iter().map(|(_, msg)| msg).collect();
    assert_eq!(errors.len(), 4);
    for name in ["_unhandled", "_disconnected", "_finished", "_cause"] {
        assert!(errors.iter().any(|msg| msg.contains(name)), "{errors:?}");
    }
}
