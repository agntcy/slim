# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.6.2](https://github.com/agntcy/slim/compare/slimctl-v3.6.1...slimctl-v3.6.2) - 2026-12-22

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-session, agntcy-slim-proto, agntcy-slim-datapath, agntcy-slim-tracing, agntcy-slim-service, agntcy-slim, agntcy-slim-channel-manager

## [3.6.1](https://github.com/agntcy/slim/compare/slimctl-v3.6.0...slimctl-v3.6.1) - 2026-12-21

### Other

- update Cargo.lock dependencies

## [3.6.0](https://github.com/agntcy/slim/compare/slimctl-v3.5.2...slimctl-v3.6.0) - 2026-12-17

### Fixed

- *(session)* [**breaking**] tell the application when a message cannot be decrypted ([#2508](https://github.com/agntcy/slim/pull/2508))

### Other

- *(release)* keep the node version group at 3.6.0 ([#2528](https://github.com/agntcy/slim/pull/2528))

## [3.5.2](https://github.com/agntcy/slim/compare/slimctl-v3.5.1...slimctl-v3.5.2) - 2026-11-26

### Other

- update Cargo.lock dependencies

## [3.5.1](https://github.com/agntcy/slim/compare/slimctl-v3.5.0...slimctl-v3.5.1) - 2026-11-25

### Fixed

- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(service)* initialize the identity in create_app ([#2450](https://github.com/agntcy/slim/pull/2450))
- *(release)* split workspace version into node and app version groups ([#2433](https://github.com/agntcy/slim/pull/2433))

## [3.4.6](https://github.com/agntcy/slim/compare/slimctl-v3.4.5...slimctl-v3.4.6) - 2026-10-20

### Other

- update Cargo.lock dependencies

## [3.4.3](https://github.com/agntcy/slim/compare/slimctl-v3.4.2...slimctl-v3.4.3) - 2026-10-16

### Other

- update Cargo.toml dependencies

## [3.4.2](https://github.com/agntcy/slim/compare/slimctl-v3.4.1...slimctl-v3.4.2) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim, agntcy-slim-channel-manager

## [3.3.1](https://github.com/agntcy/slim/compare/slimctl-v3.3.0...slimctl-v3.3.1) - 2026-10-13

### Fixed

- *(slimctl)* print the help and exit 0 when run without a command ([#2258](https://github.com/agntcy/slim/pull/2258))

## [3.3.0](https://github.com/agntcy/slim/compare/slimctl-v3.2.1...slimctl-v3.3.0) - 2026-10-12

### Added

- *(slimctl)* manage channels with an owner's or operator's key; remove cmctl ([#2236](https://github.com/agntcy/slim/pull/2236))
- *(channel-manager)* ownership from the owner's signature, not the caller's identity ([#2233](https://github.com/agntcy/slim/pull/2233))

### Fixed

- report the crate version in slim and slimctl build info ([#2227](https://github.com/agntcy/slim/pull/2227))
- *(slimctl)* redact secrets in config list, write config.yaml private ([#2223](https://github.com/agntcy/slim/pull/2223))

### Other

- publish slimctl WinGet manifests on release ([#2218](https://github.com/agntcy/slim/pull/2218))

## [3.2.1](https://github.com/agntcy/slim/compare/slimctl-v3.2.0...slimctl-v3.2.1) - 2026-10-11

### Other

- update Cargo.lock dependencies

## [3.2.0](https://github.com/agntcy/slim/compare/slimctl-v3.1.0...slimctl-v3.2.0) - 2026-10-09

### Other

- update Cargo.lock dependencies

## [3.1.0](https://github.com/agntcy/slim/compare/slimctl-v3.0.1...slimctl-v3.1.0) - 2026-10-09

### Added

- *(slimctl,cmctl)* expose channel ownership, grants and TTL ([#2185](https://github.com/agntcy/slim/pull/2185))
- *(channel-manager)* expire channels created with a TTL ([#2184](https://github.com/agntcy/slim/pull/2184))
- *(channel-manager)* ask the channel owner when no grant is presented ([#2181](https://github.com/agntcy/slim/pull/2181))
- *(channel-manager)* signed-grant contract for AddParticipant/DeleteParticipant ([#2180](https://github.com/agntcy/slim/pull/2180))
- *(channel-manager)* channel ownership (owner principal per channel) ([#2178](https://github.com/agntcy/slim/pull/2178))

### Other

- release ([#2153](https://github.com/agntcy/slim/pull/2153))

## [3.0.2](https://github.com/agntcy/slim/compare/slimctl-v3.0.1...slimctl-v3.0.2) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim

## [3.0.0](https://github.com/agntcy/slim/compare/slimctl-v2.3.3...slimctl-v3.0.0) - 2026-09-29

### Other

- update Cargo.lock dependencies

## [2.3.3](https://github.com/agntcy/slim/compare/slimctl-v2.3.0...slimctl-v2.3.3) - 2026-09-17

### Other

- *(deps)* update rust crate reqwest to 0.13 ([#2044](https://github.com/agntcy/slim/pull/2044))
- *(deps)* remove oauth2 dep with deprecated transients ([#2048](https://github.com/agntcy/slim/pull/2048))

## [2.3.2](https://github.com/agntcy/slim/compare/slimctl-v2.3.1...slimctl-v2.3.2) - 2026-09-01

### Other

- update Cargo.lock dependencies

## [2.3.1](https://github.com/agntcy/slim/compare/slimctl-v2.3.0...slimctl-v2.3.1) - 2026-09-01

### Other

- update Cargo.lock dependencies

## [2.1.1](https://github.com/agntcy/slim/compare/slimctl-v2.1.0...slimctl-v2.1.1) - 2026-08-12

### Fixed

- windows build ([#1978](https://github.com/agntcy/slim/pull/1978))
- windows build ([#1977](https://github.com/agntcy/slim/pull/1977))

## [2.1.0](https://github.com/agntcy/slim/compare/slimctl-v2.0.0...slimctl-v2.1.0) - 2026-08-12

### Added

- *(slimctl)* record login credentials in the connection config ([#1965](https://github.com/agntcy/slim/pull/1965))
- *(slimctl)* OIDC token refresh for long-lived nodes ([#1960](https://github.com/agntcy/slim/pull/1960))
- *(auth)* OIDC and static JWT validation with claim-based access control ([#1957](https://github.com/agntcy/slim/pull/1957))
- *(slimctl)* add login subcommand with OIDC auth code flow and PKCE ([#1955](https://github.com/agntcy/slim/pull/1955))

## [2.0.0](https://github.com/agntcy/slim/compare/slimctl-v2.0.0...slimctl-v2.0.0) - 2026-08-04

### Other

- update Cargo.lock dependencies

## [2.0.0-alpha.12](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.11...slimctl-v2.0.0-alpha.12) - 2026-08-04

### Fixed

- *(slimctl)* resolve clap config param collision in slimctl ([#1935](https://github.com/agntcy/slim/pull/1935))

## [2.0.0-alpha.11](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.10...slimctl-v2.0.0-alpha.11) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim

## [2.0.0-alpha.9](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.8...slimctl-v2.0.0-alpha.9) - 2026-07-31

### Added

- add control-plane side override of node connection data ([#1913](https://github.com/agntcy/slim/pull/1913))

## [2.0.0-alpha.8](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.7...slimctl-v2.0.0-alpha.8) - 2026-07-29

### Other

- *(session)* unify close into close() + close_with_mode(CloseMode) ([#1900](https://github.com/agntcy/slim/pull/1900))
- rename group in domain ([#1891](https://github.com/agntcy/slim/pull/1891))

## [2.0.0-alpha.7](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.6...slimctl-v2.0.0-alpha.7) - 2026-07-20

### Added

- *(session)* add close and rejoin functions ([#1873](https://github.com/agntcy/slim/pull/1873))

## [2.0.0-alpha.5](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.4...slimctl-v2.0.0-alpha.5) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim

## [2.0.0-alpha.4](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.3...slimctl-v2.0.0-alpha.4) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim-session, agntcy-slim-service, agntcy-slim

## [2.0.0-alpha.3](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.2...slimctl-v2.0.0-alpha.3) - 2026-07-06

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-session, agntcy-slim-service, agntcy-slim-tracing, agntcy-slim-datapath, agntcy-slim

## [2.0.0-alpha.2](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.1...slimctl-v2.0.0-alpha.2) - 2026-07-01

### Added

- config mode vs api mode for topology management ([#1772](https://github.com/agntcy/slim/pull/1772))
- *(slimctl)* improve bench pub/sub commands and reporting ([#1748](https://github.com/agntcy/slim/pull/1748))

### Other

- `slimctl` CLI commands for group-based routing ([#1769](https://github.com/agntcy/slim/pull/1769))
- restructure repo as pure Rust workspace ([#1693](https://github.com/agntcy/slim/pull/1693))

## [2.0.0-alpha.1](https://github.com/agntcy/slim/compare/slimctl-v2.0.0-alpha.0...slimctl-v2.0.0-alpha.1) - 2026-06-17

### Added

- *(websocket)* Enable the compilation of data-plane for wasm32 ([#1695](https://github.com/agntcy/slim/pull/1695))
- *(peer-sync)* subscription synchronization ([#1705](https://github.com/agntcy/slim/pull/1705))
- e2e header integrity validation ([#1677](https://github.com/agntcy/slim/pull/1677))

## [2.0.0-alpha.0](https://github.com/agntcy/slim/compare/slimctl-v1.4.0...slimctl-v2.0.0-alpha.0) - 2026-06-03

### Added

- increase Name ID from u64 to u128 ([#1680](https://github.com/agntcy/slim/pull/1680))
- *(slimctl)* add bench sub/pub and channel sub/pub commands ([#1602](https://github.com/agntcy/slim/pull/1602))
- *(websocket)* add WebSocket transport for data-plane ([#1638](https://github.com/agntcy/slim/pull/1638))
- *(dataplane)* remove group creation ([#1594](https://github.com/agntcy/slim/pull/1594))
- *(slimctl)* use channel manager to create groups ([#1589](https://github.com/agntcy/slim/pull/1589))
- *(slimctl)* add commands for channel-manager ([#1586](https://github.com/agntcy/slim/pull/1586))

### Fixed

- *(bindings)* deadlock when using single thread runtime ([#1657](https://github.com/agntcy/slim/pull/1657))

### Other

- publish alpha release 2.0.0-alpha.0 ([#1704](https://github.com/agntcy/slim/pull/1704))
- remove agntcy-slim-bindings dependency from slimctl ([#1700](https://github.com/agntcy/slim/pull/1700))
- control plane in rust ([#1581](https://github.com/agntcy/slim/pull/1581))
- *(data-plane)* replace encoder::Name with ProtoName throughout ([#1596](https://github.com/agntcy/slim/pull/1596))

## [1.4.0](https://github.com/agntcy/slim/compare/slimctl-v1.3.0...slimctl-v1.4.0) - 2026-04-21

### Added

- update controller connection ([#1485](https://github.com/agntcy/slim/pull/1485))

### Fixed

- *(slimctl)* correct test name spelling (writable) ([#1464](https://github.com/agntcy/slim/pull/1464))

### Other

- prepare 1.4.0 ([#1530](https://github.com/agntcy/slim/pull/1530))

## [1.3.0](https://github.com/agntcy/slim/compare/slimctl-v1.2.0...slimctl-v1.3.0) - 2026-03-31

### Added

- add agntcy-slim-version crate as single source of truth for version and build info ([#1360](https://github.com/agntcy/slim/pull/1360))

## [1.2.0](https://github.com/agntcy/slim/releases/tag/slimctl-v1.2.0) - 2026-02-27

### Added

- remove go implementation of slimctl and refactor workflows ([#1276](https://github.com/agntcy/slim/pull/1276))
- *(data-plane)* port slimctl to Rust ([#1255](https://github.com/agntcy/slim/pull/1255))

### Fixed

- bump slimctl version ([#1286](https://github.com/agntcy/slim/pull/1286))
