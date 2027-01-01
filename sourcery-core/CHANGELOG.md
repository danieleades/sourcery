# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/danieleades/sourcery/compare/sourcery-core-v0.2.0...sourcery-core-v0.3.0) - 2027-01-01

### Added

- [**breaking**] require Rust 1.100 ([#204](https://github.com/danieleades/sourcery/pull/204))
- [**breaking**] give reactors a typed instance ID ([#200](https://github.com/danieleades/sourcery/pull/200))
- [**breaking**] require a kind for aggregates and projections ([#201](https://github.com/danieleades/sourcery/pull/201))
- add a derive for Reactor ([#198](https://github.com/danieleades/sourcery/pull/198))
- [**breaking**] check where in a stream each event can come ([#197](https://github.com/danieleades/sourcery/pull/197))
- save progress when a subscription or reactor is stopped ([#195](https://github.com/danieleades/sourcery/pull/195))
- [**breaking**] order Postgres subscriptions by position ([#193](https://github.com/danieleades/sourcery/pull/193))
- [**breaking**] stream events when loading aggregates and projections ([#188](https://github.com/danieleades/sourcery/pull/188))
- [**breaking**] start reactors without waiting for them to catch up ([#184](https://github.com/danieleades/sourcery/pull/184))
- [**breaking**] give each command operation its own error type ([#189](https://github.com/danieleades/sourcery/pull/189))
- wait for a subscription or reactor to stop ([#178](https://github.com/danieleades/sourcery/pull/178))
- [**breaking**] give callers the error of the command they ran ([#154](https://github.com/danieleades/sourcery/pull/154))
- [**breaking**] give every event a unique ID ([#126](https://github.com/danieleades/sourcery/pull/126))
- [**breaking**] replace the command method variants with one builder ([#137](https://github.com/danieleades/sourcery/pull/137))
- [**breaking**] let subscriptions without snapshots skip serde ([#138](https://github.com/danieleades/sourcery/pull/138))
- [**breaking**] only let creation events start a stream ([#156](https://github.com/danieleades/sourcery/pull/156))
- add a derive for DomainEvent ([#139](https://github.com/danieleades/sourcery/pull/139))
- [**breaking**] implement "storefront" example and update ergonomics ([#54](https://github.com/danieleades/sourcery/pull/54))
- [**breaking**] read your own writes ([#53](https://github.com/danieleades/sourcery/pull/53))
- [**breaking**] add support for 'subscribing' to events to postgres backend ([#44](https://github.com/danieleades/sourcery/pull/44))
- [**breaking**] add special 'create' events and commands ([#37](https://github.com/danieleades/sourcery/pull/37))

### Fixed

- save progress when a reactor fails ([#207](https://github.com/danieleades/sourcery/pull/207))
- [**breaking**] rebuild a projection when its events change ([#185](https://github.com/danieleades/sourcery/pull/185))
- [**breaking**] report a conflict when an upsert loses the race to create ([#182](https://github.com/danieleades/sourcery/pull/182))
- [**breaking**] report unlisted events to projections and reactors ([#162](https://github.com/danieleades/sourcery/pull/162))
- [**breaking**] report events that an aggregate doesn't list ([#160](https://github.com/danieleades/sourcery/pull/160))
- [**breaking**] keep the cause of an aggregate's error ([#130](https://github.com/danieleades/sourcery/pull/130))
- [**breaking**] don't report saved tracked commands as failed ([#128](https://github.com/danieleades/sourcery/pull/128))
- allow tracked commands inside tokio::spawn ([#123](https://github.com/danieleades/sourcery/pull/123))
- keep reactors running when saving progress fails ([#125](https://github.com/danieleades/sourcery/pull/125))
- [**breaking**] stop projection snapshots skipping in-flight events ([#84](https://github.com/danieleades/sourcery/pull/84))
- [**breaking**] match events to handlers by filter, not just event kind ([#89](https://github.com/danieleades/sourcery/pull/89))
- [**breaking**] don't fail a committed command when its snapshot can't be saved ([#88](https://github.com/danieleades/sourcery/pull/88))
- [**breaking**] end updates() streams when the subscription stops ([#86](https://github.com/danieleades/sourcery/pull/86))
- *(postgres)* lock the stream before drawing event positions ([#85](https://github.com/danieleades/sourcery/pull/85))

### Other

- check the documentation of private items ([#209](https://github.com/danieleades/sourcery/pull/209))
- reorganise and rewrite the user guide ([#203](https://github.com/danieleades/sourcery/pull/203))
- share the code behind commands and event handlers ([#199](https://github.com/danieleades/sourcery/pull/199))
- read only new events in in-memory subscriptions ([#196](https://github.com/danieleades/sourcery/pull/196))
- describe what the library does now ([#187](https://github.com/danieleades/sourcery/pull/187))
- link the crates to their repository and guide ([#181](https://github.com/danieleades/sourcery/pull/181))
- fix the examples that are wrong ([#158](https://github.com/danieleades/sourcery/pull/158))
- [**breaking**] fix misleading names and give each public item one path ([#155](https://github.com/danieleades/sourcery/pull/155))
- *(postgres)* [**breaking**] use one snapshot store for every purpose ([#105](https://github.com/danieleades/sourcery/pull/105))
- move the versioned events example to serde-evolve 0.2 ([#177](https://github.com/danieleades/sourcery/pull/177))
- [**breaking**] document the commit types and hide SubscriptionHandle ([#134](https://github.com/danieleades/sourcery/pull/134))
- [**breaking**] tidy up the test helpers ([#133](https://github.com/danieleades/sourcery/pull/133))
- [**breaking**] stop repeating the module in type names ([#135](https://github.com/danieleades/sourcery/pull/135))
- update examples and comments that no longer match the API ([#124](https://github.com/danieleades/sourcery/pull/124))
- [**breaking**] return settled and unsettled events separately ([#104](https://github.com/danieleades/sourcery/pull/104))
- [**breaking**] separate snapshot policy from storage ([#95](https://github.com/danieleades/sourcery/pull/95))
- check the whole workspace, as docs.rs builds it ([#94](https://github.com/danieleades/sourcery/pull/94))
- [**breaking**] remove unchecked concurrency mode ([#91](https://github.com/danieleades/sourcery/pull/91))
- get CI green again ([#80](https://github.com/danieleades/sourcery/pull/80))
- move tests closer to code ([#56](https://github.com/danieleades/sourcery/pull/56))
- [**breaking**] relicense to AGPL-3.0 and add commercial licence ([#52](https://github.com/danieleades/sourcery/pull/52))
- remove unnecessary Box from SubscribableStore::subscribe ([#49](https://github.com/danieleades/sourcery/pull/49))

## [0.1.0](https://github.com/danieleades/sourcery/releases/tag/sourcery-core-v0.1.0) - 2025-12-16

### Added

- [**breaking**] rename the crate ('event-sourcing' -> 'sourcery') ([#16](https://github.com/danieleades/sourcery/pull/16))
