//! Integration smoke test for the public `test-util` re-export.
//! Run with `cargo test --features test-util`.

#[cfg(feature = "test-util")]
#[test]
fn test_framework_is_publicly_reexported() {
    use sourcery::{Aggregate, Apply, DomainEvent, test::TestFramework};

    #[derive(Clone, serde::Serialize, serde::Deserialize)]
    struct Happened;

    impl DomainEvent for Happened {
        const KIND: &'static str = "happened";
    }

    #[derive(Default, Aggregate)]
    #[aggregate(id = String, error = std::convert::Infallible, events(Happened))]
    struct Empty;

    impl Apply<Happened> for Empty {
        fn apply(&mut self, _event: &Happened) {}
    }

    let _ = TestFramework::<Empty>::new();
}

#[cfg(not(feature = "test-util"))]
#[test]
fn test_util_feature_is_required() {
    panic!(
        "Integration tests require the `test-util` feature. Run `cargo test --features test-util` \
         to execute them."
    );
}
