# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/danieleades/sourcery/compare/sourcery-v0.2.0...sourcery-v0.3.0) - 2027-01-01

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
- [**breaking**] let the Projection derive follow one aggregate per instance ([#122](https://github.com/danieleades/sourcery/pull/122))
- [**breaking**] let subscriptions without snapshots skip serde ([#138](https://github.com/danieleades/sourcery/pull/138))
- [**breaking**] only let creation events start a stream ([#156](https://github.com/danieleades/sourcery/pull/156))
- add a derive for DomainEvent ([#139](https://github.com/danieleades/sourcery/pull/139))
- [**breaking**] implement "storefront" example and update ergonomics ([#54](https://github.com/danieleades/sourcery/pull/54))
- [**breaking**] read your own writes ([#53](https://github.com/danieleades/sourcery/pull/53))
- [**breaking**] add support for 'subscribing' to events to postgres backend ([#44](https://github.com/danieleades/sourcery/pull/44))
- [**breaking**] add special 'create' events and commands ([#37](https://github.com/danieleades/sourcery/pull/37))
- add doc comments to generated structs ([#35](https://github.com/danieleades/sourcery/pull/35))

### Fixed

- save progress when a reactor fails ([#207](https://github.com/danieleades/sourcery/pull/207))
- [**breaking**] rebuild a projection when its events change ([#185](https://github.com/danieleades/sourcery/pull/185))
- [**breaking**] report a conflict when an upsert loses the race to create ([#182](https://github.com/danieleades/sourcery/pull/182))
- *(deps)* [**breaking**] update sqlx to 0.9 and require Rust 1.94 ([#173](https://github.com/danieleades/sourcery/pull/173))
- pin the macro crate to the same version ([#175](https://github.com/danieleades/sourcery/pull/175))
- [**breaking**] report unlisted events to projections and reactors ([#162](https://github.com/danieleades/sourcery/pull/162))
- [**breaking**] report events that an aggregate doesn't list ([#160](https://github.com/danieleades/sourcery/pull/160))
- [**breaking**] keep the cause of an aggregate's error ([#130](https://github.com/danieleades/sourcery/pull/130))
- [**breaking**] don't report saved tracked commands as failed ([#128](https://github.com/danieleades/sourcery/pull/128))
- allow tracked commands inside tokio::spawn ([#123](https://github.com/danieleades/sourcery/pull/123))
- keep reactors running when saving progress fails ([#125](https://github.com/danieleades/sourcery/pull/125))
- [**breaking**] stop projection snapshots skipping in-flight events ([#84](https://github.com/danieleades/sourcery/pull/84))
- *(postgres)* keep subscriptions running when the database is unavailable ([#98](https://github.com/danieleades/sourcery/pull/98))
- [**breaking**] match events to handlers by filter, not just event kind ([#89](https://github.com/danieleades/sourcery/pull/89))
- [**breaking**] don't fail a committed command when its snapshot can't be saved ([#88](https://github.com/danieleades/sourcery/pull/88))
- [**breaking**] end updates() streams when the subscription stops ([#86](https://github.com/danieleades/sourcery/pull/86))
- *(macros)* accept trailing commas and unimported DomainEvent ([#93](https://github.com/danieleades/sourcery/pull/93))

### Other

- *(deps)* update taiki-e/install-action digest ([#213](https://github.com/danieleades/sourcery/pull/213))
- *(deps)* update taiki-e/install-action digest ([#210](https://github.com/danieleades/sourcery/pull/210))
- check the documentation of private items ([#209](https://github.com/danieleades/sourcery/pull/209))
- reorganise and rewrite the user guide ([#203](https://github.com/danieleades/sourcery/pull/203))
- *(deps)* update taiki-e/install-action digest ([#202](https://github.com/danieleades/sourcery/pull/202))
- describe what the library does now ([#187](https://github.com/danieleades/sourcery/pull/187))
- link the crates to their repository and guide ([#181](https://github.com/danieleades/sourcery/pull/181))
- *(deps)* update taiki-e/install-action digest ([#180](https://github.com/danieleades/sourcery/pull/180))
- *(deps)* update taiki-e/install-action digest to fe39cc1 ([#179](https://github.com/danieleades/sourcery/pull/179))
- fix the examples that are wrong ([#158](https://github.com/danieleades/sourcery/pull/158))
- [**breaking**] fix misleading names and give each public item one path ([#155](https://github.com/danieleades/sourcery/pull/155))
- *(postgres)* [**breaking**] use one snapshot store for every purpose ([#105](https://github.com/danieleades/sourcery/pull/105))
- move the versioned events example to serde-evolve 0.2 ([#177](https://github.com/danieleades/sourcery/pull/177))
- *(deps)* update actions-rs-plus/clippy-check action to v2.8.1 ([#171](https://github.com/danieleades/sourcery/pull/171))
- *(deps)* pin dependencies ([#170](https://github.com/danieleades/sourcery/pull/170))
- [**breaking**] document the commit types and hide SubscriptionHandle ([#134](https://github.com/danieleades/sourcery/pull/134))
- [**breaking**] tidy up the test helpers ([#133](https://github.com/danieleades/sourcery/pull/133))
- add the missing create to the hand-written aggregate ([#157](https://github.com/danieleades/sourcery/pull/157))
- [**breaking**] stop repeating the module in type names ([#135](https://github.com/danieleades/sourcery/pull/135))
- update examples and comments that no longer match the API ([#124](https://github.com/danieleades/sourcery/pull/124))
- [**breaking**] separate snapshot policy from storage ([#95](https://github.com/danieleades/sourcery/pull/95))
- support auto-merge with a single required check ([#100](https://github.com/danieleades/sourcery/pull/100))
- check the whole workspace, as docs.rs builds it ([#94](https://github.com/danieleades/sourcery/pull/94))
- [**breaking**] remove unchecked concurrency mode ([#91](https://github.com/danieleades/sourcery/pull/91))
- *(deps)* bump syn to 3 and darling to 0.24 ([#83](https://github.com/danieleades/sourcery/pull/83))
- replace dependabot with renovate and pin nightly ([#81](https://github.com/danieleades/sourcery/pull/81))
- get CI green again ([#80](https://github.com/danieleades/sourcery/pull/80))
- *(deps)* bump actions-rs-plus/clippy-check from 2.7.0 to 2.7.1 ([#65](https://github.com/danieleades/sourcery/pull/65))
- *(deps)* bump the patch-updates group with 10 updates ([#64](https://github.com/danieleades/sourcery/pull/64))
- *(deps)* bump actions-rs-plus/clippy-check from 2 to 2.7 ([#63](https://github.com/danieleades/sourcery/pull/63))
- *(deps)* bump uuid from 1.23.4 to 1.24.0 ([#59](https://github.com/danieleades/sourcery/pull/59))
- *(deps)* bump the patch-updates group with 5 updates ([#58](https://github.com/danieleades/sourcery/pull/58))
- *(deps)* bump actions/checkout from 6 to 7 ([#57](https://github.com/danieleades/sourcery/pull/57))
- move tests closer to code ([#56](https://github.com/danieleades/sourcery/pull/56))
- *(deps)* bump codecov/codecov-action from 6 to 7 ([#55](https://github.com/danieleades/sourcery/pull/55))
- [**breaking**] relicense to AGPL-3.0 and add commercial licence ([#52](https://github.com/danieleades/sourcery/pull/52))
- remove unnecessary Box from SubscribableStore::subscribe ([#49](https://github.com/danieleades/sourcery/pull/49))
- *(deps)* bump actions/upload-pages-artifact from 4 to 5 ([#43](https://github.com/danieleades/sourcery/pull/43))
- *(deps)* bump actions/configure-pages from 5 to 6 ([#41](https://github.com/danieleades/sourcery/pull/41))
- *(deps)* bump codecov/codecov-action from 5 to 6 ([#40](https://github.com/danieleades/sourcery/pull/40))
- *(deps)* bump actions/deploy-pages from 4 to 5 ([#39](https://github.com/danieleades/sourcery/pull/39))
- *(deps)* bump tokio from 1.49.0 to 1.50.0 ([#46](https://github.com/danieleades/sourcery/pull/46))
- *(deps)* bump the patch-updates group across 1 directory with 2 updates ([#48](https://github.com/danieleades/sourcery/pull/48))
- *(deps)* bump uuid from 1.21.0 to 1.23.2 ([#47](https://github.com/danieleades/sourcery/pull/47))
- *(deps)* bump transitive deps to fix cargo-deny advisories ([#45](https://github.com/danieleades/sourcery/pull/45))

## [0.2.0](https://github.com/danieleades/sourcery/compare/sourcery-v0.1.0...sourcery-v0.2.0) - 2026-02-12

### Added

- [**breaking**] add support for projection subscriptions ([#30](https://github.com/danieleades/sourcery/pull/30))
- add snapshot store implementations for postgres backend  ([#25](https://github.com/danieleades/sourcery/pull/25))
- add Projection derive macro ([#24](https://github.com/danieleades/sourcery/pull/24))
- [**breaking**] add support for projection snapshotting ([#23](https://github.com/danieleades/sourcery/pull/23))

### Fixed

- *(ci)* fix typo in project metadata category slug ([#32](https://github.com/danieleades/sourcery/pull/32))

### Other

- [**breaking**] simplify the public API ([#31](https://github.com/danieleades/sourcery/pull/31))
- [**breaking**] tidy the docs ([#28](https://github.com/danieleades/sourcery/pull/28))
- [**breaking**] simplify "Repository" code ([#29](https://github.com/danieleades/sourcery/pull/29))
- [**breaking**] remove 'Codec' trait ([#26](https://github.com/danieleades/sourcery/pull/26))
- update crate README and metadata ([#20](https://github.com/danieleades/sourcery/pull/20))
- *(deps)* bump actions/checkout from 4 to 6

## [0.1.0](https://github.com/danieleades/sourcery/releases/tag/sourcery-v0.1.0) - 2025-12-16

### Added

- [**breaking**] rename the crate ('event-sourcing' -> 'sourcery') ([#16](https://github.com/danieleades/sourcery/pull/16))
- [**breaking**] add an optional postgres event store implementation ([#15](https://github.com/danieleades/sourcery/pull/15))
- [**breaking**] switch to an async API ([#14](https://github.com/danieleades/sourcery/pull/14))
- [**breaking**] improve ergonomics by using associated generics ([#13](https://github.com/danieleades/sourcery/pull/13))
- [**breaking**] add support for optimistic concurrency ([#12](https://github.com/danieleades/sourcery/pull/12))

### Fixed

- *(ci)* update release job perms ([#17](https://github.com/danieleades/sourcery/pull/17))
- *(ci)* allow codecov job to run from fork PRs ([#6](https://github.com/danieleades/sourcery/pull/6))

### Other

- *(deps)* bump actions/upload-pages-artifact from 3 to 4
- *(deps)* bump actions/configure-pages from 4 to 5
- add docs/ ([#8](https://github.com/danieleades/sourcery/pull/8))
- *(test)* expand test coverage and refactor ([#7](https://github.com/danieleades/sourcery/pull/7))
- *(deps)* bump the patch-updates group across 1 directory with 3 updates
- *(deps)* bump thiserror from 1.0.69 to 2.0.17 ([#2](https://github.com/danieleades/sourcery/pull/2))
- *(ci)* add ci workflows ([#1](https://github.com/danieleades/sourcery/pull/1))
- initial commit
