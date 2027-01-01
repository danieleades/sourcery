# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/danieleades/sourcery/compare/sourcery-macros-v0.2.0...sourcery-macros-v0.3.0) - 2027-01-01

### Added

- [**breaking**] require Rust 1.100 ([#204](https://github.com/danieleades/sourcery/pull/204))
- [**breaking**] give reactors a typed instance ID ([#200](https://github.com/danieleades/sourcery/pull/200))
- [**breaking**] require a kind for aggregates and projections ([#201](https://github.com/danieleades/sourcery/pull/201))
- add a derive for Reactor ([#198](https://github.com/danieleades/sourcery/pull/198))
- [**breaking**] check where in a stream each event can come ([#197](https://github.com/danieleades/sourcery/pull/197))
- wait for a subscription or reactor to stop ([#178](https://github.com/danieleades/sourcery/pull/178))
- [**breaking**] give callers the error of the command they ran ([#154](https://github.com/danieleades/sourcery/pull/154))
- [**breaking**] let the Projection derive follow one aggregate per instance ([#122](https://github.com/danieleades/sourcery/pull/122))
- [**breaking**] only let creation events start a stream ([#156](https://github.com/danieleades/sourcery/pull/156))
- add a derive for DomainEvent ([#139](https://github.com/danieleades/sourcery/pull/139))
- [**breaking**] read your own writes ([#53](https://github.com/danieleades/sourcery/pull/53))
- [**breaking**] add special 'create' events and commands ([#37](https://github.com/danieleades/sourcery/pull/37))
- add doc comments to generated structs ([#35](https://github.com/danieleades/sourcery/pull/35))

### Fixed

- allow a `Result` alias next to `#[derive(Aggregate)]` ([#205](https://github.com/danieleades/sourcery/pull/205))
- [**breaking**] keep the cause of an aggregate's error ([#130](https://github.com/danieleades/sourcery/pull/130))
- *(macros)* accept trailing commas and unimported DomainEvent ([#93](https://github.com/danieleades/sourcery/pull/93))

### Other

- reorganise and rewrite the user guide ([#203](https://github.com/danieleades/sourcery/pull/203))
- describe what the library does now ([#187](https://github.com/danieleades/sourcery/pull/187))
- link the crates to their repository and guide ([#181](https://github.com/danieleades/sourcery/pull/181))
- fix the examples that are wrong ([#158](https://github.com/danieleades/sourcery/pull/158))
- [**breaking**] fix misleading names and give each public item one path ([#155](https://github.com/danieleades/sourcery/pull/155))
- [**breaking**] stop repeating the module in type names ([#135](https://github.com/danieleades/sourcery/pull/135))
- *(deps)* bump syn to 3 and darling to 0.24 ([#83](https://github.com/danieleades/sourcery/pull/83))
- move tests closer to code ([#56](https://github.com/danieleades/sourcery/pull/56))
- [**breaking**] relicense to AGPL-3.0 and add commercial licence ([#52](https://github.com/danieleades/sourcery/pull/52))

## [0.1.0](https://github.com/danieleades/sourcery/releases/tag/sourcery-macros-v0.1.0) - 2025-12-16

### Added

- [**breaking**] rename the crate ('event-sourcing' -> 'sourcery') ([#16](https://github.com/danieleades/sourcery/pull/16))
