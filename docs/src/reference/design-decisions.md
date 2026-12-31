# Design Decisions

This page explains the main design choices in Sourcery, and their disadvantages.

## Events Are Separate Structs

Many event-sourcing libraries define an aggregate's events as the variants of one enum. In Sourcery, each event is its own struct. This allows:

- projections to combine events from several aggregates, without depending on those aggregates
- several aggregates to use the same event.

The disadvantage is that each aggregate still needs an enum of its events internally. The derive generates it.

## Creation and Update Events Have Separate Types

An aggregate declares which events can create it and which can update it. Handlers for each kind of command have a different return type, so a mistake is a compile error instead of an aggregate that can't be loaded.

The disadvantage is that there are two handler traits (`HandleCreate` and `Handle`) and two event traits (`Create` and `Apply`). Aggregates that don't need the distinction can leave out `create(...)`, and only use `Apply`.

## Events Don't Include the Aggregate ID

The ID is passed to the repository, which stores it alongside each event. This means that an event's data can't contradict it, and aggregates don't depend on how IDs are generated.

The disadvantage is that command handlers can't access the ID. If a handler needs it, include it in the command.

## Command Handlers Are Synchronous

A handler only has access to the aggregate's state and the command. This makes handlers easy to test, and safe to run again after a concurrency conflict.

The disadvantage is that external data must be [fetched before the command is executed](../essentials/commands.md#call-external-services).

## A Command Changes One Aggregate

There are no transactions across aggregates. Commands on different aggregates never conflict with each other, and event stores are simpler to implement.

The disadvantage is that changes to several aggregates are eventually consistent, and need [a reactor](../essentials/reactors.md#coordinate-aggregates).

## Concurrency Checks Are Always Enabled

Every write is checked for conflicts. Without this check, two commands that are executed at the same time could break a business rule without causing an error.

The disadvantage is that commands can conflict even if they don't depend on the current state. Use [`retry_conflicts`](../advanced/optimistic-concurrency.md#retry-after-a-conflict) for these.

## Event Stores Control Serialisation

Each event store decides how to serialise events, using serde. There is no separate codec to configure, and a store can use the format that best suits its database.

The disadvantage is that you need a different store if you want a different format.

## Features That Aren't Included

- **Command bus.** Call the repository directly from your request handlers.
- **Message broker integrations.** Use a [reactor](../essentials/reactors.md) to publish events. A separate outbox table isn't needed, because the events are already stored and the reactor has a checkpoint.
- **Scheduler.** For timed actions, such as cancelling an unpaid order, use a separate scheduler to execute the command.
