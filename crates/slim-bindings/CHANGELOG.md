# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.6.2](https://github.com/agntcy/slim/compare/slim-bindings-v3.6.1...slim-bindings-v3.6.2) - 2026-12-22

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-session, agntcy-slim-datapath, agntcy-slim-tracing, agntcy-slim-controller, agntcy-slim-service, agntcy-slim

## [3.6.1](https://github.com/agntcy/slim/compare/slim-bindings-v3.6.0...slim-bindings-v3.6.1) - 2026-12-21

### Other

- release ([#2531](https://github.com/agntcy/slim/pull/2531))

## [3.6.0](https://github.com/agntcy/slim/compare/slim-bindings-v3.5.2...slim-bindings-v3.6.0) - 2026-12-17

### Fixed

- *(session)* [**breaking**] tell the application when a message cannot be decrypted ([#2508](https://github.com/agntcy/slim/pull/2508))

### Other

- bump Rust toolchain to 1.100.1 ([#2501](https://github.com/agntcy/slim/pull/2501))
- auditing logs ([#2415](https://github.com/agntcy/slim/pull/2415))

## [3.5.2](https://github.com/agntcy/slim/compare/slim-bindings-v3.5.1...slim-bindings-v3.5.2) - 2026-11-26

### Fixed

- *(bindings)* run the async did:key helper on the bindings runtime ([#2464](https://github.com/agntcy/slim/pull/2464))

## [3.5.1](https://github.com/agntcy/slim/compare/slim-bindings-v3.5.0...slim-bindings-v3.5.1) - 2026-11-25

### Fixed

- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(service)* initialize the identity in create_app ([#2450](https://github.com/agntcy/slim/pull/2450))
- *(auth)* make Verifier::verify and get_claims synchronous ([#2438](https://github.com/agntcy/slim/pull/2438))
- remove opt-in self-certified did:key admission ([#2358](https://github.com/agntcy/slim/pull/2358)) ([#2434](https://github.com/agntcy/slim/pull/2434))
- *(release)* split workspace version into node and app version groups ([#2433](https://github.com/agntcy/slim/pull/2433))

## [3.4.4](https://github.com/agntcy/slim/compare/slim-bindings-v3.4.3...slim-bindings-v3.4.4) - 2026-10-18

### Fixed

- *(slim-bindings)* keep SPIRE enum variants on Windows ([#2319](https://github.com/agntcy/slim/pull/2319))

## [3.4.2](https://github.com/agntcy/slim/compare/slim-bindings-v3.4.1...slim-bindings-v3.4.2) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-controller, agntcy-slim-service, agntcy-slim

## [3.3.1](https://github.com/agntcy/slim/compare/slim-bindings-v3.3.0...slim-bindings-v3.3.1) - 2026-10-13

### Fixed

- *(test)* reserve test ports below the ephemeral range ([#2252](https://github.com/agntcy/slim/pull/2252))

## [3.2.1](https://github.com/agntcy/slim/compare/slim-bindings-v3.2.0...slim-bindings-v3.2.1) - 2026-10-11

### Fixed

- *(deps)* accept tokio_with_wasm 0.9, now that 0.10 is yanked ([#2209](https://github.com/agntcy/slim/pull/2209))

## [3.1.0](https://github.com/agntcy/slim/compare/slim-bindings-v3.0.1...slim-bindings-v3.1.0) - 2026-10-09

### Other

- release ([#2153](https://github.com/agntcy/slim/pull/2153))

## [3.0.2](https://github.com/agntcy/slim/compare/slim-bindings-v3.0.1...slim-bindings-v3.0.2) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-controller, agntcy-slim-service, agntcy-slim

## [3.0.1](https://github.com/agntcy/slim/compare/slim-bindings-v3.0.0...slim-bindings-v3.0.1) - 2026-09-30

### Other

- update Cargo.toml dependencies

## [3.0.0](https://github.com/agntcy/slim/compare/slim-bindings-v2.3.3...slim-bindings-v3.0.0) - 2026-09-29

### Added

- *(datapath)* implement default gateway as a fallback when route is… ([#2080](https://github.com/agntcy/slim/pull/2080))

### Other

- remove redundant caller routes for default gateway ([#2097](https://github.com/agntcy/slim/pull/2097))

## [2.3.3](https://github.com/agntcy/slim/compare/slim-bindings-v2.3.0...slim-bindings-v2.3.3) - 2026-09-17

### Other

- *(deps)* update rust crate tokio to 0.10 ([#2053](https://github.com/agntcy/slim/pull/2053))

## [2.2.0](https://github.com/agntcy/slim/compare/slim-bindings-v2.1.1...slim-bindings-v2.2.0) - 2026-08-13

### Added

- *(bindings)* expose OIDC authentication in language bindings ([#1982](https://github.com/agntcy/slim/pull/1982))

## [2.1.0](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0...slim-bindings-v2.1.0) - 2026-08-12

### Added

- *(slimctl)* OIDC token refresh for long-lived nodes ([#1960](https://github.com/agntcy/slim/pull/1960))
- *(auth)* OIDC and static JWT validation with claim-based access control ([#1957](https://github.com/agntcy/slim/pull/1957))

## [2.0.0](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.15...slim-bindings-v2.0.0) - 2026-08-04

### Added

- move to v2.0.0 stable ([#1946](https://github.com/agntcy/slim/pull/1946))

## [2.0.0-alpha.15](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.14...slim-bindings-v2.0.0-alpha.15) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-version, agntcy-slim-version, agntcy-slim-controller, agntcy-slim, agntcy-slim-auth, agntcy-slim-auth, agntcy-slim-config, agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-session, agntcy-slim-signal, agntcy-slim-service, agntcy-slim-service

## [2.0.0-alpha.14](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.13...slim-bindings-v2.0.0-alpha.14) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-version, agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-datapath, agntcy-slim-service, agntcy-slim-service, agntcy-slim, agntcy-slim-auth, agntcy-slim-auth, agntcy-slim-config, agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-session, agntcy-slim-session, agntcy-slim-signal, agntcy-slim-controller

## [2.0.0-alpha.13](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.12...slim-bindings-v2.0.0-alpha.13) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-session, agntcy-slim-controller, agntcy-slim-service, agntcy-slim-service, agntcy-slim

## [2.0.0-alpha.12](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.11...slim-bindings-v2.0.0-alpha.12) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-version, agntcy-slim-version, agntcy-slim, agntcy-slim-auth, agntcy-slim-auth, agntcy-slim-config, agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-session, agntcy-slim-signal, agntcy-slim-controller, agntcy-slim-service, agntcy-slim-service

## [2.0.0-alpha.11](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.10...slim-bindings-v2.0.0-alpha.11) - 2026-07-31

### Other

- fix tutorial code bugs and update versions to alpha.8 / bindings alpha.5 ([#1922](https://github.com/agntcy/slim/pull/1922))

## [2.0.0-alpha.10](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.9...slim-bindings-v2.0.0-alpha.10) - 2026-07-29

### Added

- *(slim-bindings)* browser/WASM support ([#1886](https://github.com/agntcy/slim/pull/1886))
- increase post-quantum crypto coverage for wasm and add hybrid key exchange ([#1887](https://github.com/agntcy/slim/pull/1887))
- *(bindings)* expose session close/rejoin ([#1896](https://github.com/agntcy/slim/pull/1896))
- *(session)* encrypted MLS + session state persistence and restore ([#1820](https://github.com/agntcy/slim/pull/1820))

### Other

- *(session)* unify close into close() + close_with_mode(CloseMode) ([#1900](https://github.com/agntcy/slim/pull/1900))
- rename group in domain ([#1891](https://github.com/agntcy/slim/pull/1891))

## [2.0.0-alpha.9](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.8...slim-bindings-v2.0.0-alpha.9) - 2026-07-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim, agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-signal, agntcy-slim-controller, agntcy-slim-service

## [2.0.0-alpha.8](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.7...slim-bindings-v2.0.0-alpha.8) - 2026-07-20

### Other

- remove slimrpc from bindings ([#1864](https://github.com/agntcy/slim/pull/1864))

## [2.0.0-alpha.7](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.6...slim-bindings-v2.0.0-alpha.7) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-version, agntcy-slim-auth, agntcy-slim-session, agntcy-slim, agntcy-slim-rpc, agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-signal, agntcy-slim-controller, agntcy-slim-service

## [2.0.0-alpha.6](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.5...slim-bindings-v2.0.0-alpha.6) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-controller, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim, agntcy-slim-rpc

## [2.0.0-alpha.5](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.4...slim-bindings-v2.0.0-alpha.5) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-controller, agntcy-slim-service, agntcy-slim, agntcy-slim-rpc

## [2.0.0-alpha.4](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.3...slim-bindings-v2.0.0-alpha.4) - 2026-07-15

### Other

- release ([#1853](https://github.com/agntcy/slim/pull/1853))
- *(slim-bindings)* reuse agntcy-slim-rpc, drop duplicated slimrpc ([#1850](https://github.com/agntcy/slim/pull/1850))
- move slim-bindings back to slim core ([#1846](https://github.com/agntcy/slim/pull/1846))

## [2.0.0-alpha.3](https://github.com/agntcy/slim/compare/slim-bindings-v2.0.0-alpha.2...slim-bindings-v2.0.0-alpha.3) - 2026-07-15

### Other

- *(slim-bindings)* reuse agntcy-slim-rpc, drop duplicated slimrpc ([#1850](https://github.com/agntcy/slim/pull/1850))
- move slim-bindings back to slim core ([#1846](https://github.com/agntcy/slim/pull/1846))
