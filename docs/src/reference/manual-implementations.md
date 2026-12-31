# Manual Implementations

The derive macros generate ordinary trait implementations. You can write these yourself if you need something that the macros don't support, such as a different serialisation format for events.

This page shows the equivalent of `#[derive(Aggregate)]` for an account with two events. For `Projection` and `Reactor`, see [Custom Filters](../advanced/custom-filters.md).

## Events

```rust,ignore
{{#include ../../../examples/guide/src/manual_implementations.rs:event}}
```

## Event Enum

An aggregate needs one type that can represent any of its events:

```rust,ignore
{{#include ../../../examples/guide/src/manual_implementations.rs:enum}}
```

For an aggregate with `create(...)`, the derive generates two more enums. `AccountCreationEvent` contains the creation events, and `AccountUpdateEvent` contains the update events. These are the types that handlers return.

## Serialisation

```rust,ignore
{{#include ../../../examples/guide/src/manual_implementations.rs:save}}
```

## Deserialisation

```rust,ignore
{{#include ../../../examples/guide/src/manual_implementations.rs:decode}}
```

`KINDS` must include every event kind that `from_stored` accepts. The compiler can't check this.

## Aggregate

```rust,ignore
{{#include ../../../examples/guide/src/manual_implementations.rs:aggregate}}
```
