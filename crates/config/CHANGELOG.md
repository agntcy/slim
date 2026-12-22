# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.18.4](https://github.com/agntcy/slim/compare/slim-config-v0.18.3...slim-config-v0.18.4) - 2026-12-22

### Other

- *(config)* regenerate the config JSON schemas ([#2487](https://github.com/agntcy/slim/pull/2487))

## [0.18.3](https://github.com/agntcy/slim/compare/slim-config-v0.18.2...slim-config-v0.18.3) - 2026-12-21

### Added

- *(config)* support unix:// endpoints on Windows ([#2530](https://github.com/agntcy/slim/pull/2530))

## [0.18.2](https://github.com/agntcy/slim/compare/slim-config-v0.18.1...slim-config-v0.18.2) - 2026-12-17

### Added

- *(auth)* report when a provider's credential expires ([#2511](https://github.com/agntcy/slim/pull/2511))
- *(mls)* let a verifier accept expired credentials of existing members ([#2509](https://github.com/agntcy/slim/pull/2509))

### Fixed

- *(auth)* trim whitespace from static JWT token files ([#2517](https://github.com/agntcy/slim/pull/2517))
- *(auth)* apply the configured duration to JWT signers ([#2472](https://github.com/agntcy/slim/pull/2472))

### Other

- *(deps)* lock file maintenance ([#2492](https://github.com/agntcy/slim/pull/2492))

## [0.18.1](https://github.com/agntcy/slim/compare/slim-config-v0.18.0...slim-config-v0.18.1) - 2026-11-26

### Other

- update Cargo.toml dependencies

## [0.18.0](https://github.com/agntcy/slim/compare/slim-config-v0.17.11...slim-config-v0.18.0) - 2026-11-25

### Fixed

- *(auth)* require an issuer for automatic key resolution ([#2444](https://github.com/agntcy/slim/pull/2444))
- *(release)* bump crate versions past the yanked releases ([#2412](https://github.com/agntcy/slim/pull/2412))
- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(auth)* refresh signing keys from a task owned by each verifier ([#2449](https://github.com/agntcy/slim/pull/2449))
- *(auth)* make Verifier::verify and get_claims synchronous ([#2438](https://github.com/agntcy/slim/pull/2438))
- remove opt-in self-certified did:key admission ([#2358](https://github.com/agntcy/slim/pull/2358)) ([#2434](https://github.com/agntcy/slim/pull/2434))
- generate test keys at test time instead of committing them ([#2428](https://github.com/agntcy/slim/pull/2428))
- mark committed keys as test-only ([#2417](https://github.com/agntcy/slim/pull/2417))

## [0.17.10](https://github.com/agntcy/slim/compare/slim-config-v0.17.9...slim-config-v0.17.10) - 2026-10-20

### Other

- update Cargo.lock dependencies

## [0.17.9](https://github.com/agntcy/slim/compare/slim-config-v0.17.8...slim-config-v0.17.9) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.17.8](https://github.com/agntcy/slim/compare/slim-config-v0.17.7...slim-config-v0.17.8) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.17.7](https://github.com/agntcy/slim/compare/slim-config-v0.17.6...slim-config-v0.17.7) - 2026-10-16

### Other

- update Cargo.toml dependencies

## [0.17.6](https://github.com/agntcy/slim/compare/slim-config-v0.17.5...slim-config-v0.17.6) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.17.5](https://github.com/agntcy/slim/compare/slim-config-v0.17.4...slim-config-v0.17.5) - 2026-10-14

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.17.4](https://github.com/agntcy/slim/compare/slim-config-v0.17.3...slim-config-v0.17.4) - 2026-10-14

### Fixed

- *(auth)* bind a token's sub to the trust-list key that signed it ([#2265](https://github.com/agntcy/slim/pull/2265))

## [0.17.3](https://github.com/agntcy/slim/compare/slim-config-v0.17.2...slim-config-v0.17.3) - 2026-10-13

### Fixed

- *(test)* reserve test ports below the ephemeral range ([#2252](https://github.com/agntcy/slim/pull/2252))

## [0.17.2](https://github.com/agntcy/slim/compare/slim-config-v0.17.1...slim-config-v0.17.2) - 2026-10-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.17.1](https://github.com/agntcy/slim/compare/slim-config-v0.17.0...slim-config-v0.17.1) - 2026-10-11

### Fixed

- *(config)* refuse a jwt identity whose trusted_keys lacks its own key ([#2212](https://github.com/agntcy/slim/pull/2212))
- *(config)* keep the AuthConfig test match exhaustive on Windows ([#2216](https://github.com/agntcy/slim/pull/2216))

## [0.17.0](https://github.com/agntcy/slim/compare/slim-config-v0.16.6...slim-config-v0.17.0) - 2026-10-09

### Added

- *(config,channel-manager)* JWT did:key app identity ([#2203](https://github.com/agntcy/slim/pull/2203))

## [0.16.6](https://github.com/agntcy/slim/compare/slim-config-v0.16.5...slim-config-v0.16.6) - 2026-10-09

### Other

- update Cargo.lock dependencies

## [0.16.5](https://github.com/agntcy/slim/compare/slim-config-v0.16.4...slim-config-v0.16.5) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-auth

## [0.16.4](https://github.com/agntcy/slim/compare/slim-config-v0.16.3...slim-config-v0.16.4) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.16.3](https://github.com/agntcy/slim/compare/slim-config-v0.16.2...slim-config-v0.16.3) - 2026-09-29

### Other

- update Cargo.lock dependencies

## [0.16.2](https://github.com/agntcy/slim/compare/slim-config-v0.16.1...slim-config-v0.16.2) - 2026-09-17

### Other

- *(deps)* update rust crate sha1 to 0.11 ([#2051](https://github.com/agntcy/slim/pull/2051))

## [0.16.1](https://github.com/agntcy/slim/compare/slim-config-v0.16.0...slim-config-v0.16.1) - 2026-09-01

### Other

- update Cargo.toml dependencies

## [0.16.0](https://github.com/agntcy/slim/compare/slim-config-v0.15.2...slim-config-v0.16.0) - 2026-08-13

### Fixed

- propagate OIDC auth through merge and diff_connections ([#1983](https://github.com/agntcy/slim/pull/1983))

## [0.15.2](https://github.com/agntcy/slim/compare/slim-config-v0.15.1...slim-config-v0.15.2) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.15.1](https://github.com/agntcy/slim/compare/slim-config-v0.15.0...slim-config-v0.15.1) - 2026-08-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.15.0](https://github.com/agntcy/slim/compare/slim-config-v0.14.5...slim-config-v0.15.0) - 2026-08-12

### Added

- *(slimctl)* record login credentials in the connection config ([#1965](https://github.com/agntcy/slim/pull/1965))
- *(slimctl)* OIDC token refresh for long-lived nodes ([#1960](https://github.com/agntcy/slim/pull/1960))
- *(auth)* OIDC and static JWT validation with claim-based access control ([#1957](https://github.com/agntcy/slim/pull/1957))

### Fixed

- *(auth)* serialize concurrent refresh-token exchanges with file lock ([#1971](https://github.com/agntcy/slim/pull/1971))

### Other

- *(config)* use DurationString for timeout and jwks_ttl in OIDC config ([#1964](https://github.com/agntcy/slim/pull/1964))

## [0.14.5](https://github.com/agntcy/slim/compare/slim-config-v0.14.4...slim-config-v0.14.5) - 2026-08-04

### Added

- move to v2.0.0 stable ([#1946](https://github.com/agntcy/slim/pull/1946))

## [0.14.4](https://github.com/agntcy/slim/compare/slim-config-v0.14.3...slim-config-v0.14.4) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.14.3](https://github.com/agntcy/slim/compare/slim-config-v0.14.2...slim-config-v0.14.3) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.14.2](https://github.com/agntcy/slim/compare/slim-config-v0.14.1...slim-config-v0.14.2) - 2026-08-03

### Fixed

- *(config)* gate default_backoff() on not(wasm32) ([#1927](https://github.com/agntcy/slim/pull/1927))

## [0.14.1](https://github.com/agntcy/slim/compare/slim-config-v0.14.0...slim-config-v0.14.1) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.14.0](https://github.com/agntcy/slim/compare/slim-config-v0.13.0...slim-config-v0.14.0) - 2026-07-31

### Added

- add control-plane side override of node connection data ([#1913](https://github.com/agntcy/slim/pull/1913))

## [0.13.0](https://github.com/agntcy/slim/compare/slim-config-v0.12.6...slim-config-v0.13.0) - 2026-07-29

### Added

- *(slim-bindings)* browser/WASM support ([#1886](https://github.com/agntcy/slim/pull/1886))
- increase post-quantum crypto coverage for wasm and add hybrid key exchange ([#1887](https://github.com/agntcy/slim/pull/1887))

## [0.12.6](https://github.com/agntcy/slim/compare/slim-config-v0.12.5...slim-config-v0.12.6) - 2026-07-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.12.5](https://github.com/agntcy/slim/compare/slim-config-v0.12.4...slim-config-v0.12.5) - 2026-07-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.12.4](https://github.com/agntcy/slim/compare/slim-config-v0.12.3...slim-config-v0.12.4) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.12.3](https://github.com/agntcy/slim/compare/slim-config-v0.12.2...slim-config-v0.12.3) - 2026-07-16

### Other

- update Cargo.lock dependencies

## [0.12.2](https://github.com/agntcy/slim/compare/slim-config-v0.12.1...slim-config-v0.12.2) - 2026-07-16

### Fixed

- *(config)* gate RequiredAuthMethod::Spire for windows ([#1855](https://github.com/agntcy/slim/pull/1855))

## [0.12.1](https://github.com/agntcy/slim/compare/slim-config-v0.12.0...slim-config-v0.12.1) - 2026-07-15

### Added

- add websocket supports for the browser ([#1775](https://github.com/agntcy/slim/pull/1775))

### Fixed

- separate server connection config ([#1778](https://github.com/agntcy/slim/pull/1778))

## [0.12.0](https://github.com/agntcy/slim/compare/slim-config-v0.11.1...slim-config-v0.12.0) - 2026-07-06

### Added

- authenticate node group membership on registration ([#1782](https://github.com/agntcy/slim/pull/1782))

## [0.11.1](https://github.com/agntcy/slim/compare/slim-config-v0.11.0...slim-config-v0.11.1) - 2026-07-01

### Added

- add header integrity check and replay protection to control messages ([#1740](https://github.com/agntcy/slim/pull/1740))

### Other

- restructure repo as pure Rust workspace ([#1693](https://github.com/agntcy/slim/pull/1693))

## [0.11.0](https://github.com/agntcy/slim/compare/slim-config-v0.10.0...slim-config-v0.11.0) - 2026-06-17

### Added

- add edge connections ([#1741](https://github.com/agntcy/slim/pull/1741))
- *(websocket)* Enable the compilation of data-plane for wasm32 ([#1695](https://github.com/agntcy/slim/pull/1695))
- *(peer-sync)* subscription synchronization ([#1705](https://github.com/agntcy/slim/pull/1705))
- *(datapath)* mandatory link negotiation with immutable connections ([#1736](https://github.com/agntcy/slim/pull/1736))
- remove UUID v4 constraint on link_id, require non-empty string ([#1713](https://github.com/agntcy/slim/pull/1713))
- e2e header integrity validation ([#1677](https://github.com/agntcy/slim/pull/1677))
- *(datapath)* add peer discovery module with static backend ([#1696](https://github.com/agntcy/slim/pull/1696))

### Other

- *(tests)* use common reserve_local_port helper across all test crates ([#1732](https://github.com/agntcy/slim/pull/1732))

## [0.10.0](https://github.com/agntcy/slim/compare/slim-config-v0.9.3...slim-config-v0.10.0) - 2026-06-03

### Added

- *(data-plane)* add node-to-node header integrity check ([#1609](https://github.com/agntcy/slim/pull/1609))
- *(websocket)* add WebSocket transport for data-plane ([#1638](https://github.com/agntcy/slim/pull/1638))

### Other

- remove bindings dependecy from channel-manager ([#1697](https://github.com/agntcy/slim/pull/1697))
- drop transport field from the config ([#1662](https://github.com/agntcy/slim/pull/1662))

## [0.9.3](https://github.com/agntcy/slim/compare/slim-config-v0.9.2...slim-config-v0.9.3) - 2026-05-13

### Other

- update Cargo.lock dependencies

## [0.9.2](https://github.com/agntcy/slim/compare/slim-config-v0.9.1...slim-config-v0.9.2) - 2026-05-12

### Other

- update Cargo.lock dependencies

## [0.9.1](https://github.com/agntcy/slim/compare/slim-config-v0.9.0...slim-config-v0.9.1) - 2026-05-11

### Other

- *(deps)* upgrade to spire 0.12 ([#1557](https://github.com/agntcy/slim/pull/1557))

## [0.9.0](https://github.com/agntcy/slim/compare/slim-config-v0.8.2...slim-config-v0.9.0) - 2026-04-21

### Added

- add tower auth middleware using spire ([#1452](https://github.com/agntcy/slim/pull/1452))

### Fixed

- revert "build(deps): upgrade to spire 0.12" ([#1528](https://github.com/agntcy/slim/pull/1528))

### Other

- *(deps)* upgrade to spire 0.12 ([#1436](https://github.com/agntcy/slim/pull/1436))

## [0.8.2](https://github.com/agntcy/slim/compare/slim-config-v0.8.1...slim-config-v0.8.2) - 2026-03-31

### Other

- update Cargo.lock dependencies

## [0.8.1](https://github.com/agntcy/slim/compare/slim-config-v0.8.0...slim-config-v0.8.1) - 2026-03-30

### Other

- update Cargo.lock dependencies

## [0.8.0](https://github.com/agntcy/slim/compare/slim-config-v0.7.0...slim-config-v0.8.0) - 2026-03-26

### Added

- MLS identity key integration and security dependency upgrades ([#1394](https://github.com/agntcy/slim/pull/1394))
- add link negotiation protocol between SLIM nodes ([#1353](https://github.com/agntcy/slim/pull/1353))

## [0.7.0](https://github.com/agntcy/slim/compare/slim-config-v0.6.3...slim-config-v0.7.0) - 2026-03-20

### Added

- add agntcy-slim-version crate as single source of truth for version and build info ([#1360](https://github.com/agntcy/slim/pull/1360))
- *(websocket)* update the config module while making sure backward compatibility ([#1333](https://github.com/agntcy/slim/pull/1333))

## [0.6.3](https://github.com/agntcy/slim/compare/slim-config-v0.6.2...slim-config-v0.6.3) - 2026-02-27

### Added

- remove go implementation of slimctl and refactor workflows ([#1276](https://github.com/agntcy/slim/pull/1276))

## [0.6.2](https://github.com/agntcy/slim/compare/slim-config-v0.6.1...slim-config-v0.6.2) - 2026-02-12

### Added

- update slimrpc compiler to use slimrpc in latest slim-bindings

## [0.6.1](https://github.com/agntcy/slim/compare/slim-config-v0.6.0...slim-config-v0.6.1) - 2026-02-06

### Other

- *(data-plane)* upgrade to rust 1.93 ([#1190](https://github.com/agntcy/slim/pull/1190))

## [0.6.0](https://github.com/agntcy/slim/compare/slim-config-v0.5.0...slim-config-v0.6.0) - 2026-01-30

### Added

- add support of gRPC using the uds for the local communication ([#1060](https://github.com/agntcy/slim/pull/1060))

## [0.5.0](https://github.com/agntcy/slim/compare/slim-config-v0.4.3...slim-config-v0.5.0) - 2026-01-29

### Added

- Support different trust domains in auto route setup ([#1001](https://github.com/agntcy/slim/pull/1001))
- *(bindings)* expose identity configuration ([#1092](https://github.com/agntcy/slim/pull/1092))
- *(bindings)* expose complete configuration for auth and creating clients, servers ([#1084](https://github.com/agntcy/slim/pull/1084))
- make backoff retry configurable ([#991](https://github.com/agntcy/slim/pull/991))

### Other

- unified typed error handling across core crates ([#976](https://github.com/agntcy/slim/pull/976))

## [0.4.3](https://github.com/agntcy/slim/compare/slim-config-v0.4.2...slim-config-v0.4.3) - 2025-11-21

### Fixed

- flaky integration test ([#981](https://github.com/agntcy/slim/pull/981))

## [0.4.2](https://github.com/agntcy/slim/compare/slim-config-v0.4.1...slim-config-v0.4.2) - 2025-11-17

### Added

- add async initialize func in the provider/verifier traits ([#917](https://github.com/agntcy/slim/pull/917))
- add backoff retry ([#939](https://github.com/agntcy/slim/pull/939))
- Integrate SPIRE-based mTLS & identity, unify TLS sources, enhance gRPC config, and add flexible metadata support ([#892](https://github.com/agntcy/slim/pull/892))
- *(auth)* add support for setting custom claims while getting the token ([#879](https://github.com/agntcy/slim/pull/879))
- implementation of Spire for fetching the certificates/token directly from SPIFFE Workload API ([#646](https://github.com/agntcy/slim/pull/646))

### Fixed

- *(spire)* get all x509 bundles ([#960](https://github.com/agntcy/slim/pull/960))

### Other

- unify multicast and P2P session handling ([#904](https://github.com/agntcy/slim/pull/904))
- *(data-plane)* update project dependencies ([#861](https://github.com/agntcy/slim/pull/861))

## [0.4.1](https://github.com/agntcy/slim/compare/slim-config-v0.4.0...slim-config-v0.4.1) - 2025-10-17

### Added

- implementation of Identity provider client credential flow ([#464](https://github.com/agntcy/slim/pull/464))

## [0.4.0](https://github.com/agntcy/slim/compare/slim-config-v0.3.0...slim-config-v0.4.0) - 2025-10-09

### Added

- implement control plane group management ([#554](https://github.com/agntcy/slim/pull/554))
- remove bearer auth in favour of static jwt ([#774](https://github.com/agntcy/slim/pull/774))

### Fixed

- load all certificates for dataplane from ca ([#772](https://github.com/agntcy/slim/pull/772))

## [0.3.0](https://github.com/agntcy/slim/compare/slim-config-v0.2.0...slim-config-v0.3.0) - 2025-09-17

### Added

- add metadata map to clients and servers ([#684](https://github.com/agntcy/slim/pull/684))
- *(grpc-client)* add support for HTTPS proxy ([#614](https://github.com/agntcy/slim/pull/614))
- notify controller with new subscriptions ([#611](https://github.com/agntcy/slim/pull/611))
- *(grpc)* add support for HTTP proxy ([#610](https://github.com/agntcy/slim/pull/610))

### Fixed

- *(python-bindings)* default crypto provider initialization for Reqwest crate ([#706](https://github.com/agntcy/slim/pull/706))
- use duration-string in place of duration-str ([#683](https://github.com/agntcy/slim/pull/683))
- *(tls)* enable loading of system ca certs by default ([#605](https://github.com/agntcy/slim/pull/605))

### Other

- SLIM node ID should be unique in a deployment ([#630](https://github.com/agntcy/slim/pull/630))

## [0.2.0](https://github.com/agntcy/slim/compare/slim-config-v0.1.8...slim-config-v0.2.0) - 2025-07-31

### Added

- *(auth)* support JWK as decoding keys ([#461](https://github.com/agntcy/slim/pull/461))
- add client connections to control plane ([#429](https://github.com/agntcy/slim/pull/429))
- *(control-plane)* handle all configuration parameters when creating a new connection ([#360](https://github.com/agntcy/slim/pull/360))
- support hot reload of TLS certificates ([#359](https://github.com/agntcy/slim/pull/359))
- *(config)* update the public/private key on file change ([#356](https://github.com/agntcy/slim/pull/356))
- *(auth)* introduce token provider trait ([#357](https://github.com/agntcy/slim/pull/357))
- *(config)* add watcher for file modifications ([#353](https://github.com/agntcy/slim/pull/353))
- *(auth)* jwt middleware ([#352](https://github.com/agntcy/slim/pull/352))

### Other

- remove Agent and AgentType and adopt Name as application identifier ([#477](https://github.com/agntcy/slim/pull/477))

## [0.1.8](https://github.com/agntcy/slim/compare/slim-config-v0.1.7...slim-config-v0.1.8) - 2025-05-14

### Fixed

- add the possibility to ignore spelling errors ([#199](https://github.com/agntcy/slim/pull/199))

## [0.1.7](https://github.com/agntcy/slim/compare/slim-config-v0.1.6...slim-config-v0.1.7) - 2025-04-24

### Added

- improve configuration handling for tracing ([#186](https://github.com/agntcy/slim/pull/186))
- *(data-plane)* support for multiple servers ([#173](https://github.com/agntcy/slim/pull/173))

### Fixed

- *(data-plane)* make new linter version happy ([#184](https://github.com/agntcy/slim/pull/184))

### Other

- declare all dependencies in workspace Cargo.toml ([#187](https://github.com/agntcy/slim/pull/187))
- *(data-plane)* tonic 0.12.3 -> 0.13 ([#170](https://github.com/agntcy/slim/pull/170))
- upgrade to rust edition 2024 and toolchain 1.86.0 ([#164](https://github.com/agntcy/slim/pull/164))

## [0.1.6](https://github.com/agntcy/slim/compare/slim-config-v0.1.5...slim-config-v0.1.6) - 2025-04-08

### Other

- update copyright ([#109](https://github.com/agntcy/slim/pull/109))

## [0.1.5](https://github.com/agntcy/slim/compare/slim-config-v0.1.4...slim-config-v0.1.5) - 2025-03-18

### Added

- propagate context to enable distributed tracing ([#90](https://github.com/agntcy/slim/pull/90))

## [0.1.4](https://github.com/agntcy/slim/compare/slim-config-v0.1.3...slim-config-v0.1.4) - 2025-03-11

### Other

- *(slim-config)* release v0.1.3 ([#75](https://github.com/agntcy/slim/pull/75))

## [0.1.3](https://github.com/agntcy/slim/compare/slim-config-v0.1.2...slim-config-v0.1.3) - 2025-03-07

### Other

- Windows Instructions ([#73](https://github.com/agntcy/slim/pull/73))

## [0.1.2](https://github.com/agntcy/slim/compare/slim-config-v0.1.1...slim-config-v0.1.2) - 2025-02-28

### Added

- add message handling metrics

## [0.1.1](https://github.com/agntcy/slim/compare/slim-config-v0.1.0...slim-config-v0.1.1) - 2025-02-14

### Other

- updated the following local packages: slim-tracing

## [0.1.0](https://github.com/agntcy/slim/releases/tag/slim-config-v0.1.0) - 2025-02-10

### Other

- reduce the number of crates to publish (#10)
