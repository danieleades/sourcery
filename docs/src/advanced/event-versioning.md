# Event Versioning

Events are immutable and stored forever. When your domain model evolves, you need strategies to read old events with new code.

Old events lack fields that new code expects.

## Strategy 1: Serde Defaults

The simplest approach—use serde attributes:

```rust,ignore
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserRegistered {
    pub email: String,
    #[serde(default)]
    pub marketing_consent: bool,  // Defaults to false for old events
}
```

Works for:
- Adding optional fields
- Fields with sensible defaults

## Strategy 2: Explicit Versioning

Keep the old type under its original `KIND`, and give the new type a new one:

```rust,ignore
// Original event (still in storage)
#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "user.registered")]
pub struct UserRegisteredV1 {
    pub email: String,
}

// Current event
#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "user.registered.v2")]
pub struct UserRegistered {
    pub email: String,
    pub marketing_consent: bool,
}

impl From<UserRegisteredV1> for UserRegistered {
    fn from(v1: UserRegisteredV1) -> Self {
        Self {
            email: v1.email,
            marketing_consent: false, // Assumed for old users
        }
    }
}
```

List both in the aggregate's `events(...)`, and convert the old one where it is applied:

```rust,ignore
impl Apply<UserRegisteredV1> for User {
    fn apply(&mut self, event: &UserRegisteredV1) {
        self.apply(&UserRegistered::from(event.clone()));
    }
}
```

If the event can start a stream, as this one can, the old type must be able to as well. Otherwise, existing users can't be loaded. List both in `create(...)` too, if you use it, and implement `Create` for the old type:

```rust,ignore
#[derive(Aggregate)]
#[aggregate(
    id = String,
    events(UserRegisteredV1, UserRegistered),
    create(UserRegisteredV1, UserRegistered)
)]
pub struct User { /* ... */ }

impl Create<UserRegisteredV1> for User {
    fn create(event: &UserRegisteredV1) -> Self {
        Self::create(&UserRegistered::from(event.clone()))
    }
}
```

Projections and reactors that use the event need to handle both types too.

## Strategy 3: Using serde-evolve

The [`serde-evolve`](https://crates.io/crates/serde-evolve) crate saves a version number with each event, and migrates old events as they are loaded. List every version you have saved:

```rust,ignore
{{#include ../../../examples/versioned_events.rs:versioned_event}}
```

Then keep a type for each version, and write the conversion from each one to the next:

```rust,ignore
{{#include ../../../examples/versioned_events.rs:event_versions}}
```

An event is saved as `{"v3": {...}}`. When it is loaded, the version is read first, and then the conversions run from that version up to `OrderPlaced`. A missing conversion is a compile error.

Decide on this before you save the first event of a kind. Events that were saved without a version can't be loaded this way.

## Which Strategy to Use?

| Scenario | Recommended Approach |
|----------|---------------------|
| Adding optional field | Serde defaults |
| Adding required field with known default | Serde defaults |
| Complex migration logic | Explicit versions + From |
| Multiple version hops | serde-evolve |

## Event KIND Stability

The `KIND` constant must never change for stored events:

```rust,ignore
// BAD: Changing KIND breaks deserialisation
impl DomainEvent for UserRegistered {
    const KIND: &'static str = "user.created";  // Was "user.registered"
}

// GOOD: Use new event type, migrate in code
impl DomainEvent for UserCreated {
    const KIND: &'static str = "user.created";
}
// Old UserRegistered events still deserialise, then convert
```

## Removing an Event

Loading an aggregate fails if its stream has an event that isn't in `events(...)`, because skipping it could give the wrong state. So if an event has ever been saved, keep it in the list after you stop producing it. If it no longer matters, ignore it:

```rust,ignore
impl Apply<NicknameChanged> for User {
    // No longer used, but old streams still have it.
    fn apply(&mut self, _event: &NicknameChanged) {}
}
```

The same goes for projections and reactors that follow all of an aggregate's events, with `events_for` or `#[projection(aggregate = ...)]`. An unlisted event is an error when loading a projection, and stops a running subscription or reactor. Filters that name their events, such as `event` and `events`, skip the others.

So deploy code that understands a new event everywhere before anything starts saving it.

## Testing Migrations

Include serialised old events in your test suite:

```rust,ignore
#[test]
fn deserializes_v1_events() {
    let v1_json = r#"{"email":"old@example.com"}"#;
    let event: UserRegistered = serde_json::from_str(v1_json).unwrap();
    assert!(!event.marketing_consent);
}
```

This catches regressions when refactoring.

## Next

[Custom Metadata](custom-metadata.md) — Adding infrastructure context to events
