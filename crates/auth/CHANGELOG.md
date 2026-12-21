# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.19.3](https://github.com/agntcy/slim/compare/slim-auth-v0.19.2...slim-auth-v0.19.3) - 2026-12-21

### Other

- updated the following local packages: agntcy-slim-version

## [0.19.2](https://github.com/agntcy/slim/compare/slim-auth-v0.19.1...slim-auth-v0.19.2) - 2026-12-17

### Added

- *(session)* renew the credential in a member's leaf before it expires ([#2515](https://github.com/agntcy/slim/pull/2515))
- *(auth)* report when a provider's credential expires ([#2511](https://github.com/agntcy/slim/pull/2511))
- *(mls)* let a verifier accept expired credentials of existing members ([#2509](https://github.com/agntcy/slim/pull/2509))

### Fixed

- *(auth)* trim whitespace from static JWT token files ([#2517](https://github.com/agntcy/slim/pull/2517))
- *(deps)* bump dalek crates to fix RUSTSEC-2026-0620 ([#2481](https://github.com/agntcy/slim/pull/2481))

### Other

- bump Rust toolchain to 1.100.1 ([#2501](https://github.com/agntcy/slim/pull/2501))

## [0.19.1](https://github.com/agntcy/slim/compare/slim-auth-v0.19.0...slim-auth-v0.19.1) - 2026-11-26

### Other

- updated the following local packages: agntcy-slim-version

## [0.19.0](https://github.com/agntcy/slim/compare/slim-auth-v0.18.0...slim-auth-v0.19.0) - 2026-11-25

### Fixed

- *(auth)* require an issuer for automatic key resolution ([#2444](https://github.com/agntcy/slim/pull/2444))
- *(release)* bump crate versions past the yanked releases ([#2412](https://github.com/agntcy/slim/pull/2412))
- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(service)* initialize the identity in create_app ([#2450](https://github.com/agntcy/slim/pull/2450))
- *(auth)* refresh signing keys from a task owned by each verifier ([#2449](https://github.com/agntcy/slim/pull/2449))
- say that get_claims may return cached extended claims ([#2446](https://github.com/agntcy/slim/pull/2446))
- *(auth)* serve OIDC claim-cache hits inline in the middleware ([#2445](https://github.com/agntcy/slim/pull/2445))
- *(auth)* make Verifier::verify and get_claims synchronous ([#2438](https://github.com/agntcy/slim/pull/2438))
- remove opt-in self-certified did:key admission ([#2358](https://github.com/agntcy/slim/pull/2358)) ([#2434](https://github.com/agntcy/slim/pull/2434))

## [0.17.10](https://github.com/agntcy/slim/compare/slim-auth-v0.17.9...slim-auth-v0.17.10) - 2026-10-20

### Other

- update Cargo.toml dependencies

## [0.17.9](https://github.com/agntcy/slim/compare/slim-auth-v0.17.8...slim-auth-v0.17.9) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version

## [0.17.8](https://github.com/agntcy/slim/compare/slim-auth-v0.17.7...slim-auth-v0.17.8) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version

## [0.17.7](https://github.com/agntcy/slim/compare/slim-auth-v0.17.6...slim-auth-v0.17.7) - 2026-10-16

### Other

- update Cargo.toml dependencies

## [0.17.6](https://github.com/agntcy/slim/compare/slim-auth-v0.17.5...slim-auth-v0.17.6) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-version

## [0.17.5](https://github.com/agntcy/slim/compare/slim-auth-v0.17.4...slim-auth-v0.17.5) - 2026-10-14

### Other

- *(auth)* update doctest to current API ([#2287](https://github.com/agntcy/slim/pull/2287))

## [0.17.4](https://github.com/agntcy/slim/compare/slim-auth-v0.17.3...slim-auth-v0.17.4) - 2026-10-14

### Fixed

- *(auth)* bind a token's sub to the trust-list key that signed it ([#2265](https://github.com/agntcy/slim/pull/2265))

## [0.17.3](https://github.com/agntcy/slim/compare/slim-auth-v0.17.2...slim-auth-v0.17.3) - 2026-10-13

### Other

- updated the following local packages: agntcy-slim-version

## [0.17.2](https://github.com/agntcy/slim/compare/slim-auth-v0.17.1...slim-auth-v0.17.2) - 2026-10-12

### Added

- *(slimctl)* manage channels with an owner's or operator's key; remove cmctl ([#2236](https://github.com/agntcy/slim/pull/2236))

## [0.17.1](https://github.com/agntcy/slim/compare/slim-auth-v0.17.0...slim-auth-v0.17.1) - 2026-10-11

### Fixed

- *(config)* refuse a jwt identity whose trusted_keys lacks its own key ([#2212](https://github.com/agntcy/slim/pull/2212))

## [0.17.0](https://github.com/agntcy/slim/compare/slim-auth-v0.16.4...slim-auth-v0.17.0) - 2026-10-09

### Added

- *(config,channel-manager)* JWT did:key app identity ([#2203](https://github.com/agntcy/slim/pull/2203))

## [0.16.4](https://github.com/agntcy/slim/compare/slim-auth-v0.16.3...slim-auth-v0.16.4) - 2026-10-09

### Other

- updated the following local packages: agntcy-slim-version

## [0.16.3](https://github.com/agntcy/slim/compare/slim-auth-v0.16.2...slim-auth-v0.16.3) - 2026-09-30

### Fixed

- *(auth)* use ToSec1Point in wasm MLS key generation ([#2154](https://github.com/agntcy/slim/pull/2154))

## [0.16.2](https://github.com/agntcy/slim/compare/slim-auth-v0.16.1...slim-auth-v0.16.2) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-version

## [0.16.1](https://github.com/agntcy/slim/compare/slim-auth-v0.16.0...slim-auth-v0.16.1) - 2026-09-29

### Other

- updated the following local packages: agntcy-slim-version

## [0.16.0](https://github.com/agntcy/slim/compare/slim-auth-v0.15.4...slim-auth-v0.16.0) - 2026-09-17

### Fixed

- *(security)* address code scanning alerts ([#2032](https://github.com/agntcy/slim/pull/2032))

### Other

- *(deps)* update rust crate spiffe to 0.16.0 ([#2052](https://github.com/agntcy/slim/pull/2052))
- *(deps)* remove oauth2 dep with deprecated transients ([#2048](https://github.com/agntcy/slim/pull/2048))
- *(deps)* update rust crate p256 to 0.14 ([#2043](https://github.com/agntcy/slim/pull/2043))

## [0.15.4](https://github.com/agntcy/slim/compare/slim-auth-v0.15.3...slim-auth-v0.15.4) - 2026-09-01

### Other

- *(deps)* update rust crate criterion to 0.8 ([#2013](https://github.com/agntcy/slim/pull/2013))
- *(deps)* update rust crate hmac to 0.13 ([#2018](https://github.com/agntcy/slim/pull/2018))

## [0.15.3](https://github.com/agntcy/slim/compare/slim-auth-v0.15.2...slim-auth-v0.15.3) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version

## [0.15.2](https://github.com/agntcy/slim/compare/slim-auth-v0.15.1...slim-auth-v0.15.2) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version

## [0.15.1](https://github.com/agntcy/slim/compare/slim-auth-v0.15.0...slim-auth-v0.15.1) - 2026-08-12

### Other

- updated the following local packages: agntcy-slim-version

## [0.15.0](https://github.com/agntcy/slim/compare/slim-auth-v0.14.6...slim-auth-v0.15.0) - 2026-08-12

### Added

- *(slimctl)* OIDC token refresh for long-lived nodes ([#1960](https://github.com/agntcy/slim/pull/1960))
- *(auth)* OIDC and static JWT validation with claim-based access control ([#1957](https://github.com/agntcy/slim/pull/1957))

### Fixed

- *(auth)* serialize concurrent refresh-token exchanges with file lock ([#1971](https://github.com/agntcy/slim/pull/1971))
- *(auth)* await the rotated-credential persist instead of detaching it ([#1967](https://github.com/agntcy/slim/pull/1967))

## [0.14.6](https://github.com/agntcy/slim/compare/slim-auth-v0.14.5...slim-auth-v0.14.6) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version

## [0.14.5](https://github.com/agntcy/slim/compare/slim-auth-v0.14.4...slim-auth-v0.14.5) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version

## [0.14.4](https://github.com/agntcy/slim/compare/slim-auth-v0.14.3...slim-auth-v0.14.4) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-version

## [0.14.3](https://github.com/agntcy/slim/compare/slim-auth-v0.14.2...slim-auth-v0.14.3) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version

## [0.14.2](https://github.com/agntcy/slim/compare/slim-auth-v0.14.1...slim-auth-v0.14.2) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version

## [0.14.1](https://github.com/agntcy/slim/compare/slim-auth-v0.14.0...slim-auth-v0.14.1) - 2026-07-29

### Added

- *(slim-bindings)* browser/WASM support ([#1886](https://github.com/agntcy/slim/pull/1886))
- *(session)* encrypted MLS + session state persistence and restore ([#1820](https://github.com/agntcy/slim/pull/1820))

## [0.14.0](https://github.com/agntcy/slim/compare/slim-auth-v0.13.1...slim-auth-v0.14.0) - 2026-07-20

### Fixed

- *(auth)* verify JWT against every JWKS candidate key when no `kid` is present ([#1883](https://github.com/agntcy/slim/pull/1883))

## [0.13.1](https://github.com/agntcy/slim/compare/slim-auth-v0.13.0...slim-auth-v0.13.1) - 2026-07-20

### Fixed

- *(auth)* encode WASM MLS signing keys as PKCS ([#1879](https://github.com/agntcy/slim/pull/1879))

## [0.13.0](https://github.com/agntcy/slim/compare/slim-auth-v0.12.1...slim-auth-v0.13.0) - 2026-07-16

### Fixed

- *(auth,mls)* stop mid-handshake MLS signing-key rotation ([#1869](https://github.com/agntcy/slim/pull/1869))

## [0.12.1](https://github.com/agntcy/slim/compare/slim-auth-v0.12.0...slim-auth-v0.12.1) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-version

## [0.12.0](https://github.com/agntcy/slim/compare/slim-auth-v0.11.0...slim-auth-v0.12.0) - 2026-07-15

### Added

- *(mls)* share one signing identity across an app and its sessions ([#1825](https://github.com/agntcy/slim/pull/1825))
- add websocket supports for the browser ([#1775](https://github.com/agntcy/slim/pull/1775))

## [0.11.0](https://github.com/agntcy/slim/compare/slim-auth-v0.10.0...slim-auth-v0.11.0) - 2026-07-01

### Added

- add header integrity check and replay protection to control messages ([#1740](https://github.com/agntcy/slim/pull/1740))

### Other

- restructure repo as pure Rust workspace ([#1693](https://github.com/agntcy/slim/pull/1693))

## [0.10.0](https://github.com/agntcy/slim/compare/slim-auth-v0.9.0...slim-auth-v0.10.0) - 2026-06-17

### Added

- *(websocket)* Enable the compilation of data-plane for wasm32 ([#1695](https://github.com/agntcy/slim/pull/1695))

### Other

- *(tests)* use common reserve_local_port helper across all test crates ([#1732](https://github.com/agntcy/slim/pull/1732))

## [0.9.0](https://github.com/agntcy/slim/compare/slim-auth-v0.8.0...slim-auth-v0.9.0) - 2026-06-03

### Added

- *(websocket)* add WebSocket transport for data-plane ([#1638](https://github.com/agntcy/slim/pull/1638))

### Other

- Replace async-trait with trait-variant in auth module ([#1684](https://github.com/agntcy/slim/pull/1684))
- *(auth)* cache HMAC key and claims, drop per-call allocations in SharedSecret ([#1671](https://github.com/agntcy/slim/pull/1671))

## [0.8.0](https://github.com/agntcy/slim/compare/slim-auth-v0.7.0...slim-auth-v0.8.0) - 2026-05-11

### Other

- *(deps)* upgrade to spire 0.12 ([#1557](https://github.com/agntcy/slim/pull/1557))

## [0.7.0](https://github.com/agntcy/slim/compare/slim-auth-v0.6.2...slim-auth-v0.7.0) - 2026-04-21

### Added

- update controller connection ([#1485](https://github.com/agntcy/slim/pull/1485))
- add tower auth middleware using spire ([#1452](https://github.com/agntcy/slim/pull/1452))

### Fixed

- revert "build(deps): upgrade to spire 0.12" ([#1528](https://github.com/agntcy/slim/pull/1528))
- *(spire)* typo in error message ([#1521](https://github.com/agntcy/slim/pull/1521))

### Other

- *(deps)* upgrade to spire 0.12 ([#1436](https://github.com/agntcy/slim/pull/1436))

## [0.6.2](https://github.com/agntcy/slim/compare/slim-auth-v0.6.1...slim-auth-v0.6.2) - 2026-03-31

### Other

- updated the following local packages: agntcy-slim-version

## [0.6.1](https://github.com/agntcy/slim/compare/slim-auth-v0.6.0...slim-auth-v0.6.1) - 2026-03-30

### Other

- updated the following local packages: agntcy-slim-version

## [0.6.0](https://github.com/agntcy/slim/compare/slim-auth-v0.5.2...slim-auth-v0.6.0) - 2026-03-26

### Added

- MLS identity key integration and security dependency upgrades ([#1394](https://github.com/agntcy/slim/pull/1394))

## [0.5.2](https://github.com/agntcy/slim/compare/slim-auth-v0.5.1...slim-auth-v0.5.2) - 2026-03-20

### Added

- add agntcy-slim-version crate as single source of truth for version and build info ([#1360](https://github.com/agntcy/slim/pull/1360))

## [0.5.1](https://github.com/agntcy/slim/compare/slim-auth-v0.5.0...slim-auth-v0.5.1) - 2026-02-27

### Added

- *(data-plane)* port slimctl to Rust ([#1255](https://github.com/agntcy/slim/pull/1255))

## [0.5.0](https://github.com/agntcy/slim/compare/slim-auth-v0.4.1...slim-auth-v0.5.0) - 2026-01-29

### Added

- Support different trust domains in auto route setup ([#1001](https://github.com/agntcy/slim/pull/1001))

### Fixed

- *(bindings)* improve identity error handling ([#1042](https://github.com/agntcy/slim/pull/1042))

### Other

- unified typed error handling across core crates ([#976](https://github.com/agntcy/slim/pull/976))

## [0.4.1](https://github.com/agntcy/slim/compare/slim-auth-v0.4.0...slim-auth-v0.4.1) - 2025-11-17

### Added

- enable spire as token provider for clients ([#945](https://github.com/agntcy/slim/pull/945))
- *(session)* graceful session draining + reliable blocking API completion ([#924](https://github.com/agntcy/slim/pull/924))
- add async initialize func in the provider/verifier traits ([#917](https://github.com/agntcy/slim/pull/917))
- Integrate SPIRE-based mTLS & identity, unify TLS sources, enhance gRPC config, and add flexible metadata support ([#892](https://github.com/agntcy/slim/pull/892))
- *(mls)* identity claims integration, strengthened validation, and PoP enforcement ([#885](https://github.com/agntcy/slim/pull/885))
- *(auth)* add support for setting custom claims while getting the token ([#879](https://github.com/agntcy/slim/pull/879))
- expand SharedSecret Auth from simple secret:id to HMAC tokens ([#858](https://github.com/agntcy/slim/pull/858))
- derive name ID part from identity token ([#851](https://github.com/agntcy/slim/pull/851))x
- implementation of Spire for fetching the certificates/token directly from SPIFFE Workload API ([#646](https://github.com/agntcy/slim/pull/646))

### Fixed

- *(spire)* get all x509 bundles ([#960](https://github.com/agntcy/slim/pull/960))
- handle verifier.try_verify() block call properly ([#865](https://github.com/agntcy/slim/pull/865))

### Other

- unify multicast and P2P session handling ([#904](https://github.com/agntcy/slim/pull/904))
- *(data-plane)* update project dependencies ([#861](https://github.com/agntcy/slim/pull/861))

## [0.4.0](https://github.com/agntcy/slim/compare/slim-auth-v0.3.1...slim-auth-v0.4.0) - 2025-10-17

### Added

- implementation of Identity provider client credential flow ([#464](https://github.com/agntcy/slim/pull/464))

## [0.3.1](https://github.com/agntcy/slim/compare/slim-auth-v0.3.0...slim-auth-v0.3.1) - 2025-10-09

### Added

- implement control plane group management ([#554](https://github.com/agntcy/slim/pull/554))
- remove bearer auth in favour of static jwt ([#774](https://github.com/agntcy/slim/pull/774))

### Other

- upgrade to rust toolchain 1.90.0 ([#730](https://github.com/agntcy/slim/pull/730))

## [0.3.0](https://github.com/agntcy/slim/compare/slim-auth-v0.2.0...slim-auth-v0.3.0) - 2025-09-17

### Added

- make MLS identity provider backend agnostic ([#552](https://github.com/agntcy/slim/pull/552))

### Fixed

- *(python-bindings)* default crypto provider initialization for Reqwest crate ([#706](https://github.com/agntcy/slim/pull/706))

## [0.2.0](https://github.com/agntcy/slim/compare/slim-auth-v0.1.0...slim-auth-v0.2.0) - 2025-07-31

### Added

- *(python-bindings)* update examples and make them packageable ([#468](https://github.com/agntcy/slim/pull/468))
- *(auth)* support JWK as decoding keys ([#461](https://github.com/agntcy/slim/pull/461))
- add identity and mls options to python bindings ([#436](https://github.com/agntcy/slim/pull/436))
- implement MLS key rotation ([#412](https://github.com/agntcy/slim/pull/412))
- *(control-plane)* handle all configuration parameters when creating a new connection ([#360](https://github.com/agntcy/slim/pull/360))
- push and verify identities in message headers ([#384](https://github.com/agntcy/slim/pull/384))
- add auth support in sessions ([#382](https://github.com/agntcy/slim/pull/382))
- implement MLS ([#307](https://github.com/agntcy/slim/pull/307))
- support hot reload of TLS certificates ([#359](https://github.com/agntcy/slim/pull/359))
- *(auth)* get JWT from file ([#358](https://github.com/agntcy/slim/pull/358))
- *(config)* update the public/private key on file change ([#356](https://github.com/agntcy/slim/pull/356))
- *(auth)* introduce token provider trait ([#357](https://github.com/agntcy/slim/pull/357))
- *(auth)* jwt middleware ([#352](https://github.com/agntcy/slim/pull/352))

### Fixed

- *(auth)* make simple identity usable for groups ([#387](https://github.com/agntcy/slim/pull/387))

### Other

- remove Agent and AgentType and adopt Name as application identifier ([#477](https://github.com/agntcy/slim/pull/477))
- *(session)* use parking_lot to sync access to MlsState ([#401](https://github.com/agntcy/slim/pull/401))
