# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/danieleades/sourcery/compare/sourcery-postgres-v0.2.0...sourcery-postgres-v0.3.0) - 2027-01-01

### Added

- [**breaking**] require Rust 1.100 ([#204](https://github.com/danieleades/sourcery/pull/204))
- [**breaking**] give reactors a typed instance ID ([#200](https://github.com/danieleades/sourcery/pull/200))
- [**breaking**] require a kind for aggregates and projections ([#201](https://github.com/danieleades/sourcery/pull/201))
- [**breaking**] check where in a stream each event can come ([#197](https://github.com/danieleades/sourcery/pull/197))
- [**breaking**] order Postgres subscriptions by position ([#193](https://github.com/danieleades/sourcery/pull/193))
- [**breaking**] stream events when loading aggregates and projections ([#188](https://github.com/danieleades/sourcery/pull/188))
- [**breaking**] start reactors without waiting for them to catch up ([#184](https://github.com/danieleades/sourcery/pull/184))
- wait for a subscription or reactor to stop ([#178](https://github.com/danieleades/sourcery/pull/178))
- [**breaking**] give callers the error of the command they ran ([#154](https://github.com/danieleades/sourcery/pull/154))
- [**breaking**] give every event a unique ID ([#126](https://github.com/danieleades/sourcery/pull/126))
- add a derive for DomainEvent ([#139](https://github.com/danieleades/sourcery/pull/139))
- [**breaking**] implement "storefront" example and update ergonomics ([#54](https://github.com/danieleades/sourcery/pull/54))
- [**breaking**] read your own writes ([#53](https://github.com/danieleades/sourcery/pull/53))
- [**breaking**] add support for 'subscribing' to events to postgres backend ([#44](https://github.com/danieleades/sourcery/pull/44))
- [**breaking**] add special 'create' events and commands ([#37](https://github.com/danieleades/sourcery/pull/37))

### Fixed

- allow several instances to migrate at the same time ([#206](https://github.com/danieleades/sourcery/pull/206))
- [**breaking**] rebuild a projection when its events change ([#185](https://github.com/danieleades/sourcery/pull/185))
- [**breaking**] report a conflict when an upsert loses the race to create ([#182](https://github.com/danieleades/sourcery/pull/182))
- *(deps)* [**breaking**] update sqlx to 0.9 and require Rust 1.94 ([#173](https://github.com/danieleades/sourcery/pull/173))
- [**breaking**] report events that an aggregate doesn't list ([#160](https://github.com/danieleades/sourcery/pull/160))
- [**breaking**] keep the cause of an aggregate's error ([#130](https://github.com/danieleades/sourcery/pull/130))
- [**breaking**] don't report saved tracked commands as failed ([#128](https://github.com/danieleades/sourcery/pull/128))
- [**breaking**] stop projection snapshots skipping in-flight events ([#84](https://github.com/danieleades/sourcery/pull/84))
- *(postgres)* keep subscriptions running when the database is unavailable ([#98](https://github.com/danieleades/sourcery/pull/98))
- *(postgres)* keep a stream's events in order when writers race to create it ([#96](https://github.com/danieleades/sourcery/pull/96))
- [**breaking**] match events to handlers by filter, not just event kind ([#89](https://github.com/danieleades/sourcery/pull/89))
- *(postgres)* lock the stream before drawing event positions ([#85](https://github.com/danieleades/sourcery/pull/85))

### Other

- reorganise and rewrite the user guide ([#203](https://github.com/danieleades/sourcery/pull/203))
- describe what the library does now ([#187](https://github.com/danieleades/sourcery/pull/187))
- link the crates to their repository and guide ([#181](https://github.com/danieleades/sourcery/pull/181))
- [**breaking**] fix misleading names and give each public item one path ([#155](https://github.com/danieleades/sourcery/pull/155))
- *(postgres)* [**breaking**] use one snapshot store for every purpose ([#105](https://github.com/danieleades/sourcery/pull/105))
- [**breaking**] stop repeating the module in type names ([#135](https://github.com/danieleades/sourcery/pull/135))
- [**breaking**] return settled and unsettled events separately ([#104](https://github.com/danieleades/sourcery/pull/104))
- [**breaking**] separate snapshot policy from storage ([#95](https://github.com/danieleades/sourcery/pull/95))
- *(postgres)* [**breaking**] announce commits outside the event transaction ([#97](https://github.com/danieleades/sourcery/pull/97))
- get CI green again ([#80](https://github.com/danieleades/sourcery/pull/80))
- move tests closer to code ([#56](https://github.com/danieleades/sourcery/pull/56))
- [**breaking**] relicense to AGPL-3.0 and add commercial licence ([#52](https://github.com/danieleades/sourcery/pull/52))
- remove unnecessary Box from SubscribableStore::subscribe ([#49](https://github.com/danieleades/sourcery/pull/49))

## [0.2.0](https://github.com/danieleades/sourcery/compare/sourcery-postgres-v0.1.0...sourcery-postgres-v0.2.0) - 2026-02-12

### Added

- [**breaking**] add support for projection subscriptions ([#30](https://github.com/danieleades/sourcery/pull/30))
- add snapshot store implementations for postgres backend  ([#25](https://github.com/danieleades/sourcery/pull/25))
- add Projection derive macro ([#24](https://github.com/danieleades/sourcery/pull/24))
- [**breaking**] add support for projection snapshotting ([#23](https://github.com/danieleades/sourcery/pull/23))

### Other

- [**breaking**] simplify the public API ([#31](https://github.com/danieleades/sourcery/pull/31))
- [**breaking**] tidy the docs ([#28](https://github.com/danieleades/sourcery/pull/28))
- [**breaking**] simplify "Repository" code ([#29](https://github.com/danieleades/sourcery/pull/29))
- [**breaking**] remove 'Codec' trait ([#26](https://github.com/danieleades/sourcery/pull/26))
- update crate README and metadata ([#20](https://github.com/danieleades/sourcery/pull/20))

## [0.1.0](https://github.com/danieleades/sourcery/releases/tag/sourcery-postgres-v0.1.0) - 2025-12-16

### Added

- [**breaking**] rename the crate ('event-sourcing' -> 'sourcery') ([#16](https://github.com/danieleades/sourcery/pull/16))
