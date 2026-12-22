# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.20.4](https://github.com/agntcy/slim/compare/slim-datapath-v0.20.3...slim-datapath-v0.20.4) - 2026-12-22

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto

## [0.20.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.20.2...slim-datapath-v0.20.3) - 2026-12-21

### Other

- *(deps)* lock file maintenance ([#2540](https://github.com/agntcy/slim/pull/2540))

## [0.20.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.20.1...slim-datapath-v0.20.2) - 2026-12-17

### Other

- *(deps)* lock file maintenance ([#2492](https://github.com/agntcy/slim/pull/2492))

## [0.20.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.20.0...slim-datapath-v0.20.1) - 2026-11-26

### Other

- update Cargo.toml dependencies

## [0.20.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.16...slim-datapath-v0.20.0) - 2026-11-25

### Fixed

- *(release)* bump datapath, proto and tracing to a new minor ([#2452](https://github.com/agntcy/slim/pull/2452))
- *(release)* bump crate versions past the yanked releases ([#2412](https://github.com/agntcy/slim/pull/2412))
- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- release ([#2413](https://github.com/agntcy/slim/pull/2413))
- *(deps)* update kube to 5.2 and k8s-openapi to 0.29 ([#2427](https://github.com/agntcy/slim/pull/2427))
- generate test keys at test time instead of committing them ([#2428](https://github.com/agntcy/slim/pull/2428))
- *(deps)* lock file maintenance ([#2242](https://github.com/agntcy/slim/pull/2242))

## [0.19.17](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.16...slim-datapath-v0.19.17) - 2026-11-25

### Fixed

- *(release)* bump crate versions past the yanked releases ([#2412](https://github.com/agntcy/slim/pull/2412))
- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(deps)* update kube to 5.2 and k8s-openapi to 0.29 ([#2427](https://github.com/agntcy/slim/pull/2427))
- generate test keys at test time instead of committing them ([#2428](https://github.com/agntcy/slim/pull/2428))
- *(deps)* lock file maintenance ([#2242](https://github.com/agntcy/slim/pull/2242))

## [0.19.15](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.14...slim-datapath-v0.19.15) - 2026-10-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.14](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.13...slim-datapath-v0.19.14) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.13](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.12...slim-datapath-v0.19.13) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.12](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.11...slim-datapath-v0.19.12) - 2026-10-16

### Fixed

- *(deps)* take rustls 0.23.46 and drop its advisory ignores ([#2315](https://github.com/agntcy/slim/pull/2315))

## [0.19.11](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.10...slim-datapath-v0.19.11) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.10](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.9...slim-datapath-v0.19.10) - 2026-10-15

### Fixed

- *(datapath)* keep forwarding past a failed connection and drop stale routes ([#2308](https://github.com/agntcy/slim/pull/2308))
- *(datapath)* key subscription records by connection, id and name ([#2306](https://github.com/agntcy/slim/pull/2306))

## [0.19.9](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.8...slim-datapath-v0.19.9) - 2026-10-14

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.8](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.7...slim-datapath-v0.19.8) - 2026-10-14

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.7](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.6...slim-datapath-v0.19.7) - 2026-10-13

### Fixed

- *(test)* reserve test ports below the ephemeral range ([#2252](https://github.com/agntcy/slim/pull/2252))

## [0.19.6](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.5...slim-datapath-v0.19.6) - 2026-10-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-proto, agntcy-slim-config, agntcy-slim-tracing

## [0.19.5](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.4...slim-datapath-v0.19.5) - 2026-10-11

### Fixed

- *(deps)* accept tokio_with_wasm 0.9, now that 0.10 is yanked ([#2209](https://github.com/agntcy/slim/pull/2209))

## [0.19.4](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.3...slim-datapath-v0.19.4) - 2026-10-09

### Other

- update Cargo.toml dependencies

## [0.19.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.2...slim-datapath-v0.19.3) - 2026-10-09

### Other

- *(deps)* lock file maintenance ([#2140](https://github.com/agntcy/slim/pull/2140))

## [0.19.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.1...slim-datapath-v0.19.2) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.19.0...slim-datapath-v0.19.1) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.19.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.8...slim-datapath-v0.19.0) - 2026-09-29

### Added

- *(fuzz)* add header-MAC and link-ECDH datapath fuzz targets ([#2136](https://github.com/agntcy/slim/pull/2136))
- *(datapath)* implement default gateway as a fallback when route is… ([#2080](https://github.com/agntcy/slim/pull/2080))

### Other

- *(datapath,control-plane)* mark DataPathError and TopologyConfig non_exhaustive ([#2147](https://github.com/agntcy/slim/pull/2147))
- cover default gateway fallback regressions ([#2096](https://github.com/agntcy/slim/pull/2096))

## [0.18.8](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.7...slim-datapath-v0.18.8) - 2026-09-17

### Other

- *(deps)* update rust crate tokio to 0.10 ([#2053](https://github.com/agntcy/slim/pull/2053))

## [0.18.7](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.6...slim-datapath-v0.18.7) - 2026-09-01

### Other

- *(deps)* update rust crate criterion to 0.8 ([#2013](https://github.com/agntcy/slim/pull/2013))
- *(deps)* update rust crate hmac to 0.13 ([#2018](https://github.com/agntcy/slim/pull/2018))
- move to rust 1.98 ([#2009](https://github.com/agntcy/slim/pull/2009))

## [0.18.6](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.5...slim-datapath-v0.18.6) - 2026-08-13

### Fixed

- prevent unbounded span nesting on reconnect cycles ([#1986](https://github.com/agntcy/slim/pull/1986))

## [0.18.5](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.4...slim-datapath-v0.18.5) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.18.4](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.3...slim-datapath-v0.18.4) - 2026-08-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.18.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.2...slim-datapath-v0.18.3) - 2026-08-12

### Added

- *(auth)* OIDC and static JWT validation with claim-based access control ([#1957](https://github.com/agntcy/slim/pull/1957))

## [0.18.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.1...slim-datapath-v0.18.2) - 2026-08-04

### Added

- move to v2.0.0 stable ([#1946](https://github.com/agntcy/slim/pull/1946))

## [0.18.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.18.0...slim-datapath-v0.18.1) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.18.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.17.3...slim-datapath-v0.18.0) - 2026-08-03

### Added

- *(config)* derive peer deployment_name from domain_name ([#1931](https://github.com/agntcy/slim/pull/1931))

## [0.17.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.17.2...slim-datapath-v0.17.3) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.17.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.17.1...slim-datapath-v0.17.2) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.17.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.17.0...slim-datapath-v0.17.1) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.17.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.7...slim-datapath-v0.17.0) - 2026-07-29

### Added

- *(slim-bindings)* browser/WASM support ([#1886](https://github.com/agntcy/slim/pull/1886))
- increase post-quantum crypto coverage for wasm and add hybrid key exchange ([#1887](https://github.com/agntcy/slim/pull/1887))
- *(session)* add mls re-key on rejon ([#1875](https://github.com/agntcy/slim/pull/1875))

### Other

- remove sub/unsub msg cloning sent to cp ([#1897](https://github.com/agntcy/slim/pull/1897))

## [0.16.7](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.6...slim-datapath-v0.16.7) - 2026-07-20

### Added

- *(session)* add close and rejoin functions ([#1873](https://github.com/agntcy/slim/pull/1873))
- *(session)* Heartbeat-Based Disconnection Detection with Epoch ([#1868](https://github.com/agntcy/slim/pull/1868))

## [0.16.6](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.5...slim-datapath-v0.16.6) - 2026-07-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.16.5](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.4...slim-datapath-v0.16.5) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.16.4](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.3...slim-datapath-v0.16.4) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.16.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.2...slim-datapath-v0.16.3) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.16.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.1...slim-datapath-v0.16.2) - 2026-07-15

### Added

- *(session)* use uuid for channel ids ([#1809](https://github.com/agntcy/slim/pull/1809))
- add websocket supports for the browser ([#1775](https://github.com/agntcy/slim/pull/1775))

## [0.16.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.16.0...slim-datapath-v0.16.1) - 2026-07-06

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-proto, agntcy-slim-tracing

## [0.16.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.15.0...slim-datapath-v0.16.0) - 2026-07-01

### Added

- add header integrity check and replay protection to control messages ([#1740](https://github.com/agntcy/slim/pull/1740))

### Other

- `slimctl` CLI commands for group-based routing ([#1769](https://github.com/agntcy/slim/pull/1769))
- restructure repo as pure Rust workspace ([#1693](https://github.com/agntcy/slim/pull/1693))

## [0.15.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.14.1...slim-datapath-v0.15.0) - 2026-06-17

### Added

- add edge connections ([#1741](https://github.com/agntcy/slim/pull/1741))
- *(websocket)* Enable the compilation of data-plane for wasm32 ([#1695](https://github.com/agntcy/slim/pull/1695))
- *(peer-sync)* subscription synchronization ([#1705](https://github.com/agntcy/slim/pull/1705))
- *(datapath)* mandatory link negotiation with immutable connections ([#1736](https://github.com/agntcy/slim/pull/1736))
- remove UUID v4 constraint on link_id, require non-empty string ([#1713](https://github.com/agntcy/slim/pull/1713))
- *(datapath)* add TTL support for message forwarding ([#1714](https://github.com/agntcy/slim/pull/1714))
- e2e header integrity validation ([#1677](https://github.com/agntcy/slim/pull/1677))
- *(datapath)* add peer discovery module with static backend ([#1696](https://github.com/agntcy/slim/pull/1696))

### Other

- remove link recovery mechanism ([#1737](https://github.com/agntcy/slim/pull/1737))
- *(tests)* use common reserve_local_port helper across all test crates ([#1732](https://github.com/agntcy/slim/pull/1732))

## [0.14.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.14.0...slim-datapath-v0.14.1) - 2026-06-03

### Fixed

- *(build)* skip proto compilation in published packages ([#1706](https://github.com/agntcy/slim/pull/1706))

## [0.14.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.13.2...slim-datapath-v0.14.0) - 2026-06-03

### Added

- increase Name ID from u64 to u128 ([#1680](https://github.com/agntcy/slim/pull/1680))
- *(data-plane)* add node-to-node header integrity check ([#1609](https://github.com/agntcy/slim/pull/1609))
- *(websocket)* add WebSocket transport for data-plane ([#1638](https://github.com/agntcy/slim/pull/1638))
- *(dataplane)* remove group creation ([#1594](https://github.com/agntcy/slim/pull/1594))
- split data and control channel ([#1418](https://github.com/agntcy/slim/pull/1418))

### Fixed

- *(datapath)* update doctests to match current API ([#1686](https://github.com/agntcy/slim/pull/1686))
- fix ws tests port collision on fallback ([#1688](https://github.com/agntcy/slim/pull/1688))

### Other

- *(datapath)* replace is_local bool with ConnType enum ([#1689](https://github.com/agntcy/slim/pull/1689))
- remove bindings dependecy from channel-manager ([#1697](https://github.com/agntcy/slim/pull/1697))
- *(datapath)* replace RwLock with ArcSwap on the connection table read path ([#1624](https://github.com/agntcy/slim/pull/1624))
- *(datapath)* refactor SubscriptionTableImpl for cache efficiency ([#1611](https://github.com/agntcy/slim/pull/1611))
- drop transport field from the config ([#1662](https://github.com/agntcy/slim/pull/1662))
- control plane in rust ([#1581](https://github.com/agntcy/slim/pull/1581))
- *(data-plane)* replace encoder::Name with ProtoName throughout ([#1596](https://github.com/agntcy/slim/pull/1596))
- *(datapath)* eliminate allocations from publish routing hot path ([#1577](https://github.com/agntcy/slim/pull/1577))

## [0.13.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.13.1...slim-datapath-v0.13.2) - 2026-05-13

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-tracing

## [0.13.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.13.0...slim-datapath-v0.13.1) - 2026-05-12

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-tracing

## [0.13.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.12.3...slim-datapath-v0.13.0) - 2026-05-11

### Added

- recover subscriptions sent from slim server ([#1566](https://github.com/agntcy/slim/pull/1566))

### Fixed

- *(datapath)* break recursive span nesting on reconnection ([#1585](https://github.com/agntcy/slim/pull/1585))
- implement correct matching behavior ([#1438](https://github.com/agntcy/slim/pull/1438))

### Other

- *(datapath)* gate message OTEL propagation on OTLP config ([#1503](https://github.com/agntcy/slim/pull/1503))
- *(datapath)* replace Pool bitmap/vec with three-vec design ([#1496](https://github.com/agntcy/slim/pull/1496))
- *(datapath)* add pool remove and remove+insert cycle benchmarks ([#1529](https://github.com/agntcy/slim/pull/1529))

## [0.12.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.12.2...slim-datapath-v0.12.3) - 2026-04-21

### Added

- update controller connection ([#1485](https://github.com/agntcy/slim/pull/1485))

### Other

- *(datapath)* use Arc instead of Box for Name string storage ([#1435](https://github.com/agntcy/slim/pull/1435))

## [0.12.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.12.1...slim-datapath-v0.12.2) - 2026-03-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-config, agntcy-slim-tracing

## [0.12.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.12.0...slim-datapath-v0.12.1) - 2026-03-30

### Added

- slimrcp multicast examples ([#1346](https://github.com/agntcy/slim/pull/1346))

### Other

- move app ID generation from bindings to core application layer ([#1408](https://github.com/agntcy/slim/pull/1408))

## [0.12.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.11.5...slim-datapath-v0.12.0) - 2026-03-26

### Added

- ack for remote subscriptions ([#1364](https://github.com/agntcy/slim/pull/1364))
- add link negotiation protocol between SLIM nodes ([#1353](https://github.com/agntcy/slim/pull/1353))

### Fixed

- race condition between subscription forwarding and link negotiation ([#1404](https://github.com/agntcy/slim/pull/1404))

## [0.11.5](https://github.com/agntcy/slim/compare/slim-datapath-v0.11.4...slim-datapath-v0.11.5) - 2026-03-20

### Added

- add agntcy-slim-version crate as single source of truth for version and build info ([#1360](https://github.com/agntcy/slim/pull/1360))

## [0.11.4](https://github.com/agntcy/slim/compare/slim-datapath-v0.11.3...slim-datapath-v0.11.4) - 2026-02-27

### Added

- add subscribe/unsubscribe ack handling ([#1111](https://github.com/agntcy/slim/pull/1111))

## [0.11.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.11.2...slim-datapath-v0.11.3) - 2026-02-12

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-tracing

## [0.11.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.11.1...slim-datapath-v0.11.2) - 2026-02-06

### Other

- *(data-plane)* upgrade to rust 1.93 ([#1190](https://github.com/agntcy/slim/pull/1190))

## [0.11.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.11.0...slim-datapath-v0.11.1) - 2026-01-30

### Other

- updated the following local packages: agntcy-slim-config, agntcy-slim-tracing

## [0.11.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.10.3...slim-datapath-v0.11.0) - 2026-01-29

### Added

- add reference count to subscription table ([#1143](https://github.com/agntcy/slim/pull/1143))
- generate python bindings with uniffi ([#1046](https://github.com/agntcy/slim/pull/1046))
- *(bindings)* configuration file support ([#1099](https://github.com/agntcy/slim/pull/1099))
- *(bindings)* expose participant list to the application ([#1089](https://github.com/agntcy/slim/pull/1089))
- *(session)* handle moderator unexpected stop ([#1024](https://github.com/agntcy/slim/pull/1024))
- make backoff retry configurable ([#991](https://github.com/agntcy/slim/pull/991))
- Update group state on unexpected application stop ([#1014](https://github.com/agntcy/slim/pull/1014))
- detect and handle unexpected participant disconnections ([#1004](https://github.com/agntcy/slim/pull/1004))

### Fixed

- match all function send only to local applications ([#1132](https://github.com/agntcy/slim/pull/1132))
- *(session)* route dataplane errors to correct session ([#1056](https://github.com/agntcy/slim/pull/1056))
- *(session)* correctly remove routes on session close ([#1039](https://github.com/agntcy/slim/pull/1039))

### Other

- *(bindings)* do not expose tokio-specific APIs to foreign async calls ([#1110](https://github.com/agntcy/slim/pull/1110))
- *(lint)* use latest version of tools ([#1067](https://github.com/agntcy/slim/pull/1067))
- unified typed error handling across core crates ([#976](https://github.com/agntcy/slim/pull/976))

## [0.10.3](https://github.com/agntcy/slim/compare/slim-datapath-v0.10.2...slim-datapath-v0.10.3) - 2025-11-21

### Added

- add publish_to on group session ([#975](https://github.com/agntcy/slim/pull/975))

### Fixed

- flaky integration test ([#981](https://github.com/agntcy/slim/pull/981))

## [0.10.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.10.1...slim-datapath-v0.10.2) - 2025-11-17

### Added

- *(session)* graceful session draining + reliable blocking API completion ([#924](https://github.com/agntcy/slim/pull/924))
- connection drop controller update ([#901](https://github.com/agntcy/slim/pull/901))
- Integrate SPIRE-based mTLS & identity, unify TLS sources, enhance gRPC config, and add flexible metadata support ([#892](https://github.com/agntcy/slim/pull/892))
- *(auth)* add support for setting custom claims while getting the token ([#879](https://github.com/agntcy/slim/pull/879))
- expand SharedSecret Auth from simple secret:id to HMAC tokens ([#858](https://github.com/agntcy/slim/pull/858))

### Fixed

- *(service)* disconnect API ([#890](https://github.com/agntcy/slim/pull/890))

### Other

- unify multicast and P2P session handling ([#904](https://github.com/agntcy/slim/pull/904))
- implement all control message payload in protobuf ([#862](https://github.com/agntcy/slim/pull/862))
- *(data-plane)* update project dependencies ([#861](https://github.com/agntcy/slim/pull/861))

## [0.10.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.10.0...slim-datapath-v0.10.1) - 2025-10-17

### Fixed

- *(session)* correctly handle multiple subscriptions ([#838](https://github.com/agntcy/slim/pull/838))

## [0.10.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.9.0...slim-datapath-v0.10.0) - 2025-10-09

### Added

- implement control plane group management ([#554](https://github.com/agntcy/slim/pull/554))
- [**breaking**] refactor session receive() API ([#731](https://github.com/agntcy/slim/pull/731))
- add string name on pub messages ([#693](https://github.com/agntcy/slim/pull/693))

### Fixed

- *(subscription-table)* wrong iterator when matching over multiple output connection ([#815](https://github.com/agntcy/slim/pull/815))

### Other

- upgrade to rust toolchain 1.90.0 ([#730](https://github.com/agntcy/slim/pull/730))
- rename sessions in python bindings ([#698](https://github.com/agntcy/slim/pull/698))
- rename session types in rust code ([#679](https://github.com/agntcy/slim/pull/679))

## [0.9.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.8.0...slim-datapath-v0.9.0) - 2025-09-17

### Added

- notify controller with new subscriptions ([#611](https://github.com/agntcy/slim/pull/611))

### Fixed

- fix ff session ([#538](https://github.com/agntcy/slim/pull/538))

## [0.8.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.7.0...slim-datapath-v0.8.0) - 2025-07-31

### Added

- implement key rotation proposal message exchange ([#434](https://github.com/agntcy/slim/pull/434))
- *(proto)* introduce SessionType in message header ([#410](https://github.com/agntcy/slim/pull/410))
- *(control-plane)* handle all configuration parameters when creating a new connection ([#360](https://github.com/agntcy/slim/pull/360))
- add mls message types in slim messages ([#386](https://github.com/agntcy/slim/pull/386))
- push and verify identities in message headers ([#384](https://github.com/agntcy/slim/pull/384))
- add auth support in sessions ([#382](https://github.com/agntcy/slim/pull/382))
- channel creation in session layer ([#374](https://github.com/agntcy/slim/pull/374))
- implement MLS ([#307](https://github.com/agntcy/slim/pull/307))
- derive name id from provided identity ([#345](https://github.com/agntcy/slim/pull/345))
- add identity into the SLIM message ([#342](https://github.com/agntcy/slim/pull/342))
- *(data-plane)* upgrade to rust 1.87 ([#317](https://github.com/agntcy/slim/pull/317))

### Fixed

- *(channel_endpoint)* extend mls for all sessions ([#411](https://github.com/agntcy/slim/pull/411))
- [**breaking**] remove request-reply session type ([#416](https://github.com/agntcy/slim/pull/416))

### Other

- remove Agent and AgentType and adopt Name as application identifier ([#477](https://github.com/agntcy/slim/pull/477))

## [0.7.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.6.0...slim-datapath-v0.7.0) - 2025-05-14

### Added

- *(subscription_table)* add foreach to iterate over the table ([#240](https://github.com/agntcy/slim/pull/240))
- *(pool.rs)* add iterator to pool ([#236](https://github.com/agntcy/slim/pull/236))
- improve tracing in slim ([#237](https://github.com/agntcy/slim/pull/237))
- implement control API ([#147](https://github.com/agntcy/slim/pull/147))

## [0.6.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.5.0...slim-datapath-v0.6.0) - 2025-04-24

### Added

- improve configuration handling for tracing ([#186](https://github.com/agntcy/slim/pull/186))
- add beacon messages from the producer for streaming and pub/sub ([#177](https://github.com/agntcy/slim/pull/177))
- *(python-bindings)* improve configuration handling and further refactoring ([#167](https://github.com/agntcy/slim/pull/167))
- *(session layer)* send rtx error if the packet is not in the producer buffer ([#166](https://github.com/agntcy/slim/pull/166))

### Fixed

- *(data-plane)* make new linter version happy ([#184](https://github.com/agntcy/slim/pull/184))

### Other

- declare all dependencies in workspace Cargo.toml ([#187](https://github.com/agntcy/slim/pull/187))
- *(data-plane)* tonic 0.12.3 -> 0.13 ([#170](https://github.com/agntcy/slim/pull/170))
- upgrade to rust edition 2024 and toolchain 1.86.0 ([#164](https://github.com/agntcy/slim/pull/164))

## [0.5.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.4.2...slim-datapath-v0.5.0) - 2025-04-08

### Added

- *(python-bindings)* add examples ([#153](https://github.com/agntcy/slim/pull/153))
- add pub/sub session layer ([#146](https://github.com/agntcy/slim/pull/146))
- streaming session type ([#132](https://github.com/agntcy/slim/pull/132))
- request/reply session type ([#124](https://github.com/agntcy/slim/pull/124))
- add timers for rtx ([#117](https://github.com/agntcy/slim/pull/117))
- rename protobuf fields ([#116](https://github.com/agntcy/slim/pull/116))
- add receiver buffer ([#107](https://github.com/agntcy/slim/pull/107))
- producer buffer ([#105](https://github.com/agntcy/slim/pull/105))
- *(data-plane/service)* [**breaking**] first draft of session layer ([#106](https://github.com/agntcy/slim/pull/106))

### Fixed

- *(python-bindings)* fix python examples ([#120](https://github.com/agntcy/slim/pull/120))
- *(datapath)* fix reconnection logic ([#119](https://github.com/agntcy/slim/pull/119))

### Other

- *(python-bindings)* streaming and pubsub sessions ([#152](https://github.com/agntcy/slim/pull/152))
- *(python-bindings)* add request/reply tests ([#142](https://github.com/agntcy/slim/pull/142))
- improve utils classes and simplify message processor ([#131](https://github.com/agntcy/slim/pull/131))
- improve connection pool performance ([#125](https://github.com/agntcy/slim/pull/125))
- update copyright ([#109](https://github.com/agntcy/slim/pull/109))

## [0.4.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.4.1...slim-datapath-v0.4.2) - 2025-03-19

### Added

- improve message processing file ([#101](https://github.com/agntcy/slim/pull/101))

## [0.4.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.4.0...slim-datapath-v0.4.1) - 2025-03-19

### Added

- *(tables)* do not require Default/Clone traits for elements stored in pool ([#97](https://github.com/agntcy/slim/pull/97))

### Other

- use same API for send_to and publish ([#89](https://github.com/agntcy/slim/pull/89))

## [0.4.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.3.1...slim-datapath-v0.4.0) - 2025-03-18

### Added

- new message format ([#88](https://github.com/agntcy/slim/pull/88))

## [0.3.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.3.0...slim-datapath-v0.3.1) - 2025-03-18

### Added

- propagate context to enable distributed tracing ([#90](https://github.com/agntcy/slim/pull/90))

## [0.3.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.2.1...slim-datapath-v0.3.0) - 2025-03-12

### Added

- notify local app if a message is not processed correctly ([#72](https://github.com/agntcy/slim/pull/72))

## [0.2.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.2.0...slim-datapath-v0.2.1) - 2025-03-11

### Other

- *(slim-config)* release v0.1.4 ([#79](https://github.com/agntcy/slim/pull/79))

## [0.2.0](https://github.com/agntcy/slim/compare/slim-datapath-v0.1.2...slim-datapath-v0.2.0) - 2025-02-28

### Added

- handle disconnection events (#67)

## [0.1.2](https://github.com/agntcy/slim/compare/slim-datapath-v0.1.1...slim-datapath-v0.1.2) - 2025-02-28

### Added

- add message handling metrics

## [0.1.1](https://github.com/agntcy/slim/compare/slim-datapath-v0.1.0...slim-datapath-v0.1.1) - 2025-02-19

### Added

- *(tables)* distinguish local and remote connections in the subscription table (#55)

## [0.1.0](https://github.com/agntcy/slim/releases/tag/slim-data-path-v0.1.0) - 2025-02-09

### Added

- Stage the first commit of SLIM (#3)

### Other

- release process for rust crates
