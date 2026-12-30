//! Integration smoke test for the public `test-util` re-export.
//! Run with `cargo test --features test-util`.

#[cfg(feature = "test-util")]
#[test]
fn test_framework_is_publicly_reexported() {
    use sourcery::{Aggregate, test};

    struct Empty;

    impl Aggregate for Empty {
        type CreationEvent = ();
        type Event = ();
        type Id = String;
        type UpdateEvent = ();

        const KIND: &'static str = "empty";

        fn from_first_event(_event: &Self::CreationEvent) -> Self {
            Self
        }

        fn apply_event(&mut self, _event: &Self::Event) {}
    }

    let _ = test::Framework::<Empty>::new();
}

#[cfg(not(feature = "test-util"))]
#[test]
fn test_util_feature_is_required() {
    panic!(
        "Integration tests require the `test-util` feature. Run `cargo test --features test-util` \
         to execute them."
    );
}
