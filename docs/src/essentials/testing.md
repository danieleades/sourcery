# Testing

Enable the `test-util` feature in your dev dependencies:

```shell
cargo add --dev sourcery --features test-util
```

## Aggregates

`test::Framework` tests command handlers without an event store. Provide the existing events, execute a command, and check the result:

```rust,ignore
{{#include ../../../examples/guide/src/testing.rs:aggregate}}
```

To test a command that creates an aggregate, use `new` and `when_create`:

```rust,ignore
{{#include ../../../examples/guide/src/testing.rs:create}}
```

These assertions are available:

| Method | Asserts that the command |
|--------|--------------------------|
| `then_expect_events(&[...])` | Produced exactly these events |
| `then_expect_no_events()` | Succeeded, but produced no events |
| `then_expect_error_eq(&error)` | Failed with this error |
| `then_expect_error_message("text")` | Failed with an error whose message contains this text |
| `then_expect_error()` | Failed with any error |

For other checks, `into_result()` returns the handler's result. To compare events, the aggregate needs `derives(Debug, PartialEq)`.

## Projections

Use `seed_events` to store events in an in-memory repository without executing commands, and then load the projection:

```rust,ignore
{{#include ../../../examples/guide/src/testing.rs:projection}}
```

`seed_events` uses the metadata type's `Default` value. If your test needs specific metadata, execute commands instead.

## Reactors

Store the events first, then start the reactor and wait for it to process them:

```rust,ignore
{{#include ../../../examples/guide/src/testing.rs:reactor}}
```
