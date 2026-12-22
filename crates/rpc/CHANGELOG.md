# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.6.2](https://github.com/agntcy/slim/compare/slim-rpc-v3.6.1...slim-rpc-v3.6.2) - 2026-12-22

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-session, agntcy-slim-datapath, agntcy-slim-service, agntcy-slim-bindings

## [3.6.1](https://github.com/agntcy/slim/compare/slim-rpc-v3.6.0...slim-rpc-v3.6.1) - 2026-12-21

### Other

- release ([#2531](https://github.com/agntcy/slim/pull/2531))

## [3.6.0](https://github.com/agntcy/slim/compare/slim-rpc-v3.5.2...slim-rpc-v3.6.0) - 2026-12-17

### Fixed

- *(session)* [**breaking**] tell the application when a message cannot be decrypted ([#2508](https://github.com/agntcy/slim/pull/2508))
- *(rpc)* fail a call whose consumer falls too far behind ([#2388](https://github.com/agntcy/slim/pull/2388))

### Other

- bump Rust toolchain to 1.100.1 ([#2501](https://github.com/agntcy/slim/pull/2501))

## [3.5.1](https://github.com/agntcy/slim/compare/slim-rpc-v3.5.0...slim-rpc-v3.5.1) - 2026-11-25

### Fixed

- *(rpc)* keep the public constructors of the response readers ([#2435](https://github.com/agntcy/slim/pull/2435))
- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(service)* initialize the identity in create_app ([#2450](https://github.com/agntcy/slim/pull/2450))
- *(release)* split workspace version into node and app version groups ([#2433](https://github.com/agntcy/slim/pull/2433))

## [3.4.5](https://github.com/agntcy/slim/compare/slim-rpc-v3.4.4...slim-rpc-v3.4.5) - 2026-10-18

### Fixed

- *(session)* fail a group invite with a clear error when a member can't be added ([#2326](https://github.com/agntcy/slim/pull/2326))

## [3.4.2](https://github.com/agntcy/slim/compare/slim-rpc-v3.4.1...slim-rpc-v3.4.2) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim-bindings

## [3.4.0](https://github.com/agntcy/slim/compare/slim-rpc-v3.3.1...slim-rpc-v3.4.0) - 2026-10-14

### Added

- *(rpc)* pin channels to expected identities and return responders' identities ([#2271](https://github.com/agntcy/slim/pull/2271))

### Fixed

- *(session)* tie data messages and peer_subject() to the MLS sender ([#2282](https://github.com/agntcy/slim/pull/2282))

## [3.3.1](https://github.com/agntcy/slim/compare/slim-rpc-v3.3.0...slim-rpc-v3.3.1) - 2026-10-13

### Fixed

- *(rpc)* unicast server RPC errors to the caller in group sessions ([#2256](https://github.com/agntcy/slim/pull/2256))

## [3.2.0](https://github.com/agntcy/slim/compare/slim-rpc-v3.1.0...slim-rpc-v3.2.0) - 2026-10-09

### Fixed

- *(session,rpc)* expose the caller's verified identity to slim-rpc handlers ([#2204](https://github.com/agntcy/slim/pull/2204))

## [3.1.0](https://github.com/agntcy/slim/compare/slim-rpc-v3.0.1...slim-rpc-v3.1.0) - 2026-10-09

### Other

- release ([#2153](https://github.com/agntcy/slim/pull/2153))

## [3.0.2](https://github.com/agntcy/slim/compare/slim-rpc-v3.0.1...slim-rpc-v3.0.2) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-config, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim-bindings

## [3.0.1](https://github.com/agntcy/slim/compare/slim-rpc-v3.0.0...slim-rpc-v3.0.1) - 2026-09-30

### Other

- update Cargo.toml dependencies

## [3.0.0](https://github.com/agntcy/slim/compare/slim-rpc-v2.3.3...slim-rpc-v3.0.0) - 2026-09-29

### Other

- remove redundant caller routes for default gateway ([#2097](https://github.com/agntcy/slim/pull/2097))

## [2.3.3](https://github.com/agntcy/slim/compare/slim-rpc-v2.3.2...slim-rpc-v2.3.3) - 2026-09-17

### Other

- update Cargo.toml dependencies

## [2.1.0](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0...slim-rpc-v2.1.0) - 2026-08-12

### Fixed

- *(rpc)* signal end-of-stream with the status header, not an empty payload ([#1961](https://github.com/agntcy/slim/pull/1961))

## [2.0.0-alpha.11](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.10...slim-rpc-v2.0.0-alpha.11) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim-bindings

## [2.0.0-alpha.10](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.9...slim-rpc-v2.0.0-alpha.10) - 2026-07-31

### Fixed

- *(coverage)* exclude agntcy-slim-rpc from workspace --all-features coverage pass ([#1924](https://github.com/agntcy/slim/pull/1924))

## [2.0.0-alpha.9](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.8...slim-rpc-v2.0.0-alpha.9) - 2026-07-31

### Other

- fix tutorial code bugs and update versions to alpha.8 / bindings alpha.5 ([#1922](https://github.com/agntcy/slim/pull/1922))

## [2.0.0-alpha.8](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.7...slim-rpc-v2.0.0-alpha.8) - 2026-07-29

### Other

- update Cargo.toml dependencies

## [2.0.0-alpha.6](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.5...slim-rpc-v2.0.0-alpha.6) - 2026-07-20

### Fixed

- stream types export async interfaces ([#1880](https://github.com/agntcy/slim/pull/1880))

### Other

- remove slimrpc from bindings ([#1864](https://github.com/agntcy/slim/pull/1864))

## [2.0.0-alpha.5](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.4...slim-rpc-v2.0.0-alpha.5) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service

## [2.0.0-alpha.4](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.3...slim-rpc-v2.0.0-alpha.4) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service

## [2.0.0-alpha.3](https://github.com/agntcy/slim/compare/slim-rpc-v2.0.0-alpha.2...slim-rpc-v2.0.0-alpha.3) - 2026-07-15

### Added

- *(rpc)* extract native agntcy-slim-rpc crate from the FFI bindings ([#1830](https://github.com/agntcy/slim/pull/1830))

### Other

- *(rpc)* version agntcy-slim-rpc on the 2.0.0-alpha line ([#1852](https://github.com/agntcy/slim/pull/1852))
- *(slim-bindings)* reuse agntcy-slim-rpc, drop duplicated slimrpc ([#1850](https://github.com/agntcy/slim/pull/1850))
