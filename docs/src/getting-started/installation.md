# Installation

Sourcery requires Rust 1.100 or later.

```shell
cargo add sourcery
cargo add serde --features derive
cargo add tokio --features full
cargo add thiserror
```

## Features

| Feature | Description |
|---------|-------------|
| `postgres` | The [PostgreSQL](../essentials/postgresql.md) event store and snapshot store |
| `test-util` | [Test helpers](../essentials/testing.md). Enable this in your dev dependencies |
