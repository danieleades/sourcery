# Event Versioning

Stored events are never modified, so your code must be able to read events that were stored by earlier versions of your application.

| Change | What to do |
|--------|------------|
| Rename the event's struct | Nothing. Events are stored under their `kind` |
| Add a field | [Provide a default](#add-a-field) |
| Rename a field | Add `#[serde(alias = "old_name")]` |
| Make a larger change | [Add a new version](#add-a-new-version) |
| Stop using an event | [Keep it, but ignore it](#remove-an-event) |

If several instances of your application are running, deploy code that can read a new event to all of them before any of them stores it. An instance that doesn't recognise an event can't load the aggregate it belongs to.

## Add a Field

```rust,ignore
{{#include ../../../examples/guide/src/event_versioning.rs:default}}
```

It's a good idea to test this with an example of the old format:

```rust,ignore
{{#include ../../../examples/guide/src/event_versioning.rs:test}}
```

## Add a New Version

Keep the old struct with its existing `kind`, and create a new struct with a different one. Write a conversion from the old version to the new one:

```rust,ignore
{{#include ../../../examples/guide/src/event_versioning.rs:versions}}
```

List both versions in the aggregate, and convert the old one when you handle it:

```rust,ignore
{{#include ../../../examples/guide/src/event_versioning.rs:aggregate}}
```

Projections and reactors that use the event also need to handle both versions.

## Remove an Event

Loading an aggregate fails if it has an event that isn't listed, because ignoring it could lead to incorrect state. If you no longer use an event, keep it in the list with an empty handler:

```rust,ignore
{{#include ../../../examples/guide/src/event_versioning.rs:ignore}}
```

This also applies to projections and reactors that handle all of an aggregate's events. Those that list specific events ignore the others.

## Manage Many Versions

For events that change often, you can use the [`serde-evolve`](https://crates.io/crates/serde-evolve) crate. You need to use it from the first version of an event, because it can't read events that were stored without it.

Derive `Versioned` on the current version of the event, and list all versions:

```rust,ignore
{{#include ../../../examples/versioned_events.rs:versioned_event}}
```

Define a conversion from each version to the next:

```rust,ignore
{{#include ../../../examples/versioned_events.rs:event_versions}}
```
