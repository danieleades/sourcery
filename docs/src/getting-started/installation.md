# Installation

Add `sourcery` and `serde` to your project:

```shell
cargo add sourcery
cargo add serde --features derive
```

The crate re-exports the derive macro, so you don't need a separate dependency for `sourcery-macros`.

## Feature Flags

| Feature | Description |
|---------|-------------|
| `test-util` | Enables `test::Framework` for given-when-then aggregate testing |
| `postgres` | PostgreSQL event store via `sqlx` |

To enable test utilities:

```shell
cargo add --dev sourcery --features test-util
```

To use the PostgreSQL store:

```shell
cargo add sourcery --features postgres
```

## Minimum Rust Version

This crate requires **Rust 1.94.0** or later (edition 2024).

## Next

[Quick Start](quickstart.md) — Build your first aggregate
