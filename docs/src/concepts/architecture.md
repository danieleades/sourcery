# Architecture

This page shows how the crate's components connect and where your domain code fits in.

## Component Overview

```d2
App: "Your Application" {
  Command
  Aggregate Definition
  Event Definitions
  Projection Definition
}

Crate: "sourcery crate" {
  Repository
  EventStore: "event::Store" {shape: cylinder}
  SnapshotStore: "snapshot::Store" {shape: cylinder}

  Repository -> EventStore
  Repository -> SnapshotStore: {style.stroke-dash: 3}
}

App.Command -> Crate.Repository
App.Aggregate Definition -> Crate.Repository
App.Event Definitions -> Crate.Repository
App.Projection Definition -> Crate.Repository
```

**You define**: Aggregates, events, commands, projections

**The crate provides**: Repository orchestration, store abstraction, serialisation

## The Envelope Pattern

Events travel with metadata, but domain types stay pure:

- **Aggregates** receive only the pure event—no IDs or metadata
- **Projections** receive the full envelope—aggregate ID and metadata included
- **Stores** persist the envelope but deserialise only what's needed

This keeps domain logic free of infrastructure concerns.

## Command Execution Flow

```d2
shape: sequence_diagram

App: Application
Repo: Repository (snapshots enabled)
Store: "event::Store"
Agg: Aggregate
Snap: "snapshot::Store"

App -> Repo: "create/update(id, cmd, meta)"
Repo -> Snap: "load(id)?"
Snap -> Repo: "Optional snapshot" {style.stroke-dash: 3}
Repo -> Store: "load_events(filters)"
Store -> Repo: "Stream of event::Envelope" {style.stroke-dash: 3}
Repo -> Agg: "apply(event) [As each arrives]"
Repo -> Agg: "handle(command)"
Agg -> Repo: "Vec<Event>" {style.stroke-dash: 3}
Repo -> Store: "commit_events()"
Repo -> Snap: "save(), if the policy says so"
Repo -> App: "Ok(())" {style.stroke-dash: 3}
```

## Projection Loading Flow

```d2
shape: sequence_diagram

App: Application
Repo: Repository
Store: "event::Store"
Proj: Projection

App -> Repo: "load_projection::<P>(&instance_id)"
Repo -> Proj: "P::filters(&instance_id)"
Proj -> Repo: "Filters (event filters + handlers)" {style.stroke-dash: 3}
Repo -> Proj: "P::init(&instance_id)"
Repo -> Store: "load_events(filters)"
Store -> Repo: "Stream of event::Envelope" {style.stroke-dash: 3}
Repo -> Proj: "apply_projection(ctx, event) [As each arrives]"
Repo -> App: "Projection" {style.stroke-dash: 3}
```

Projections define their event filters centrally in the `Projection` trait.
The repository calls `filters()` to determine which events to load, then
replays them into the projection.

## Key Types

| Type | Role |
|------|------|
| `Repository` | Orchestrates command execution, aggregate loading, and projection loading |
| `event::Store` | Trait for event persistence |
| `subscription::Store` | Trait for event stores that push new events to subscribers |
| `snapshot::Store` | Trait for aggregate/projection snapshots |
| `Aggregate` | Trait for command-side entities |
| `Projection` | Base trait for projections (`KIND`, identity types, `init`, `filters`) |
| `ApplyProjection<E>` | Per-event handler for projections |
| `Reactor` | Trait for acting on saved events |
| `React<E>` | Per-event handler for reactors |
| `projection::Filters` | Builder for event filter specs + handler closures |
| `DomainEvent` | Marker trait for event structs |

For exact generic signatures, see the API docs on docs.rs. This page is intentionally focused on responsibilities and flow.

## Next

[Installation](../getting-started/installation.md) — Add the crate to your project
