# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.1](https://github.com/agntcy/slim/compare/slim-mls-v0.7.0...slim-mls-v0.7.1) - 2026-12-21

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.7.0](https://github.com/agntcy/slim/compare/slim-mls-v0.6.2...slim-mls-v0.7.0) - 2026-12-17

### Added

- *(session)* renew the credential in a member's leaf before it expires ([#2515](https://github.com/agntcy/slim/pull/2515))
- *(mls)* let a verifier accept expired credentials of existing members ([#2509](https://github.com/agntcy/slim/pull/2509))

### Fixed

- *(mls)* sign a key package and a new group with a credential minted when they are made ([#2514](https://github.com/agntcy/slim/pull/2514))

### Other

- *(deps)* lock file maintenance ([#2492](https://github.com/agntcy/slim/pull/2492))

## [0.6.2](https://github.com/agntcy/slim/compare/slim-mls-v0.6.1...slim-mls-v0.6.2) - 2026-11-26

### Other

- update Cargo.toml dependencies

## [0.6.1](https://github.com/agntcy/slim/compare/slim-mls-v0.6.0...slim-mls-v0.6.1) - 2026-11-25

### Fixed

- *(release)* bump crate versions past the yanked releases ([#2412](https://github.com/agntcy/slim/pull/2412))
- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(auth)* make Verifier::verify and get_claims synchronous ([#2438](https://github.com/agntcy/slim/pull/2438))
- remove opt-in self-certified did:key admission ([#2358](https://github.com/agntcy/slim/pull/2358)) ([#2434](https://github.com/agntcy/slim/pull/2434))
- *(deps)* lock file maintenance ([#2242](https://github.com/agntcy/slim/pull/2242))

## [0.5.1](https://github.com/agntcy/slim/compare/slim-mls-v0.5.0...slim-mls-v0.5.1) - 2026-10-20

### Other

- update Cargo.toml dependencies

## [0.5.0](https://github.com/agntcy/slim/compare/slim-mls-v0.4.12...slim-mls-v0.5.0) - 2026-10-18

### Fixed

- *(session)* fail a group invite with a clear error when a member can't be added ([#2326](https://github.com/agntcy/slim/pull/2326))

## [0.4.12](https://github.com/agntcy/slim/compare/slim-mls-v0.4.11...slim-mls-v0.4.12) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.11](https://github.com/agntcy/slim/compare/slim-mls-v0.4.10...slim-mls-v0.4.11) - 2026-10-16

### Other

- update Cargo.toml dependencies

## [0.4.10](https://github.com/agntcy/slim/compare/slim-mls-v0.4.9...slim-mls-v0.4.10) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.9](https://github.com/agntcy/slim/compare/slim-mls-v0.4.8...slim-mls-v0.4.9) - 2026-10-14

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.8](https://github.com/agntcy/slim/compare/slim-mls-v0.4.7...slim-mls-v0.4.8) - 2026-10-14

### Fixed

- *(session)* tie data messages and peer_subject() to the MLS sender ([#2282](https://github.com/agntcy/slim/pull/2282))
- *(session)* hold peers' name ids and channels to their verified identities ([#2267](https://github.com/agntcy/slim/pull/2267))

## [0.4.7](https://github.com/agntcy/slim/compare/slim-mls-v0.4.6...slim-mls-v0.4.7) - 2026-10-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.6](https://github.com/agntcy/slim/compare/slim-mls-v0.4.5...slim-mls-v0.4.6) - 2026-10-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.5](https://github.com/agntcy/slim/compare/slim-mls-v0.4.4...slim-mls-v0.4.5) - 2026-10-11

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.4](https://github.com/agntcy/slim/compare/slim-mls-v0.4.3...slim-mls-v0.4.4) - 2026-10-09

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.3](https://github.com/agntcy/slim/compare/slim-mls-v0.4.2...slim-mls-v0.4.3) - 2026-10-09

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.2](https://github.com/agntcy/slim/compare/slim-mls-v0.4.1...slim-mls-v0.4.2) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-auth

## [0.4.1](https://github.com/agntcy/slim/compare/slim-mls-v0.4.0...slim-mls-v0.4.1) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.4.0] - semver correction

`0.3.11` moved to the `mls-rs` 0.56 / `mls-rs-core` 0.27 line as a **patch**
release, and required `agntcy-slim-persistence = "^0.1.0"` — which admits
`0.1.1`, also incorrectly patch-bumped onto the same new line (see that
crate's changelog). Combined with a consumer held on `agntcy-slim-auth
0.15.x` (which pins the 0.54 line), a fresh resolve could select `slim-mls
0.3.10` (0.54) together with `slim-persistence 0.1.1` (0.56) in the same
graph and fail to build. See [#2142](https://github.com/agntcy/slim/issues/2142).

This release has no code changes from `0.3.11` beyond requiring
`agntcy-slim-persistence = "^0.2.0"` — it exists so the version number
correctly signals the breaking dependency change that `0.3.11` should have
carried.

## [0.3.11](https://github.com/agntcy/slim/compare/slim-mls-v0.3.10...slim-mls-v0.3.11) - 2026-09-17

### Other

- update Cargo.toml dependencies

## [0.3.10](https://github.com/agntcy/slim/compare/slim-mls-v0.3.9...slim-mls-v0.3.10) - 2026-09-01

### Other

- update Cargo.toml dependencies

## [0.3.9](https://github.com/agntcy/slim/compare/slim-mls-v0.3.8...slim-mls-v0.3.9) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.8](https://github.com/agntcy/slim/compare/slim-mls-v0.3.7...slim-mls-v0.3.8) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.7](https://github.com/agntcy/slim/compare/slim-mls-v0.3.6...slim-mls-v0.3.7) - 2026-08-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.6](https://github.com/agntcy/slim/compare/slim-mls-v0.3.5...slim-mls-v0.3.6) - 2026-08-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.5](https://github.com/agntcy/slim/compare/slim-mls-v0.3.4...slim-mls-v0.3.5) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.4](https://github.com/agntcy/slim/compare/slim-mls-v0.3.3...slim-mls-v0.3.4) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.3](https://github.com/agntcy/slim/compare/slim-mls-v0.3.2...slim-mls-v0.3.3) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.2](https://github.com/agntcy/slim/compare/slim-mls-v0.3.1...slim-mls-v0.3.2) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.1](https://github.com/agntcy/slim/compare/slim-mls-v0.3.0...slim-mls-v0.3.1) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.3.0](https://github.com/agntcy/slim/compare/slim-mls-v0.2.6...slim-mls-v0.3.0) - 2026-07-29

### Added

- *(slim-bindings)* browser/WASM support ([#1886](https://github.com/agntcy/slim/pull/1886))
- increase post-quantum crypto coverage for wasm and add hybrid key exchange ([#1887](https://github.com/agntcy/slim/pull/1887))
- *(session)* encrypted MLS + session state persistence and restore ([#1820](https://github.com/agntcy/slim/pull/1820))
- *(session)* add mls re-key on rejon ([#1875](https://github.com/agntcy/slim/pull/1875))

## [0.2.6](https://github.com/agntcy/slim/compare/slim-mls-v0.2.5...slim-mls-v0.2.6) - 2026-07-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.2.5](https://github.com/agntcy/slim/compare/slim-mls-v0.2.4...slim-mls-v0.2.5) - 2026-07-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.2.4](https://github.com/agntcy/slim/compare/slim-mls-v0.2.3...slim-mls-v0.2.4) - 2026-07-16

### Fixed

- *(auth,mls)* stop mid-handshake MLS signing-key rotation ([#1869](https://github.com/agntcy/slim/pull/1869))

## [0.2.3](https://github.com/agntcy/slim/compare/slim-mls-v0.2.2...slim-mls-v0.2.3) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth

## [0.2.2](https://github.com/agntcy/slim/compare/slim-mls-v0.2.1...slim-mls-v0.2.2) - 2026-07-15

### Added

- *(mls)* share one signing identity across an app and its sessions ([#1825](https://github.com/agntcy/slim/pull/1825))

## [0.2.1](https://github.com/agntcy/slim/compare/slim-mls-v0.2.0...slim-mls-v0.2.1) - 2026-07-01

### Added

- add header integrity check and replay protection to control messages ([#1740](https://github.com/agntcy/slim/pull/1740))

## [0.2.0](https://github.com/agntcy/slim/compare/slim-mls-v0.1.20...slim-mls-v0.2.0) - 2026-06-17

### Added

- *(websocket)* Enable the compilation of data-plane for wasm32 ([#1695](https://github.com/agntcy/slim/pull/1695))
- e2e header integrity validation ([#1677](https://github.com/agntcy/slim/pull/1677))

## [0.1.20](https://github.com/agntcy/slim/compare/slim-mls-v0.1.19...slim-mls-v0.1.20) - 2026-06-03

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.1.19](https://github.com/agntcy/slim/compare/slim-mls-v0.1.18...slim-mls-v0.1.19) - 2026-06-03

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-datapath

## [0.1.18](https://github.com/agntcy/slim/compare/slim-mls-v0.1.17...slim-mls-v0.1.18) - 2026-05-13

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.1.17](https://github.com/agntcy/slim/compare/slim-mls-v0.1.16...slim-mls-v0.1.17) - 2026-05-12

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.1.16](https://github.com/agntcy/slim/compare/slim-mls-v0.1.15...slim-mls-v0.1.16) - 2026-05-11

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-datapath

## [0.1.15](https://github.com/agntcy/slim/compare/slim-mls-v0.1.14...slim-mls-v0.1.15) - 2026-04-21

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath

## [0.1.14](https://github.com/agntcy/slim/compare/slim-mls-v0.1.13...slim-mls-v0.1.14) - 2026-03-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath

## [0.1.13](https://github.com/agntcy/slim/compare/slim-mls-v0.1.12...slim-mls-v0.1.13) - 2026-03-30

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-auth

## [0.1.12](https://github.com/agntcy/slim/compare/slim-mls-v0.1.11...slim-mls-v0.1.12) - 2026-03-26

### Added

- MLS identity key integration and security dependency upgrades ([#1394](https://github.com/agntcy/slim/pull/1394))

## [0.1.11](https://github.com/agntcy/slim/compare/slim-mls-v0.1.10...slim-mls-v0.1.11) - 2026-03-20

### Added

- add agntcy-slim-version crate as single source of truth for version and build info ([#1360](https://github.com/agntcy/slim/pull/1360))

## [0.1.10](https://github.com/agntcy/slim/compare/slim-mls-v0.1.9...slim-mls-v0.1.10) - 2026-02-27

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-datapath

## [0.1.9](https://github.com/agntcy/slim/compare/slim-mls-v0.1.8...slim-mls-v0.1.9) - 2026-02-12

### Added

- slimrpc-compiler for golang + example ([#1163](https://github.com/agntcy/slim/pull/1163))

## [0.1.8](https://github.com/agntcy/slim/compare/slim-mls-v0.1.7...slim-mls-v0.1.8) - 2026-02-06

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.1.7](https://github.com/agntcy/slim/compare/slim-mls-v0.1.6...slim-mls-v0.1.7) - 2026-01-30

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.1.6](https://github.com/agntcy/slim/compare/slim-mls-v0.1.5...slim-mls-v0.1.6) - 2026-01-29

### Fixed

- *(bindings)* improve identity error handling ([#1042](https://github.com/agntcy/slim/pull/1042))

### Other

- unified typed error handling across core crates ([#976](https://github.com/agntcy/slim/pull/976))

## [0.1.5](https://github.com/agntcy/slim/compare/slim-mls-v0.1.4...slim-mls-v0.1.5) - 2025-11-21

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.1.4](https://github.com/agntcy/slim/compare/slim-mls-v0.1.3...slim-mls-v0.1.4) - 2025-11-17

### Added

- add async initialize func in the provider/verifier traits ([#917](https://github.com/agntcy/slim/pull/917))
- Integrate SPIRE-based mTLS & identity, unify TLS sources, enhance gRPC config, and add flexible metadata support ([#892](https://github.com/agntcy/slim/pull/892))
- *(mls)* identity claims integration, strengthened validation, and PoP enforcement ([#885](https://github.com/agntcy/slim/pull/885))
- async mls ([#877](https://github.com/agntcy/slim/pull/877))
- expand SharedSecret Auth from simple secret:id to HMAC tokens ([#858](https://github.com/agntcy/slim/pull/858))

### Fixed

- handle verifier.try_verify() block call properly ([#865](https://github.com/agntcy/slim/pull/865))

### Other

- implement all control message payload in protobuf ([#862](https://github.com/agntcy/slim/pull/862))

## [0.1.3](https://github.com/agntcy/slim/compare/slim-mls-v0.1.2...slim-mls-v0.1.3) - 2025-10-17

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-datapath

## [0.1.2](https://github.com/agntcy/slim/compare/slim-mls-v0.1.1...slim-mls-v0.1.2) - 2025-10-09

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-datapath

## [0.1.1](https://github.com/agntcy/slim/compare/slim-mls-v0.1.0...slim-mls-v0.1.1) - 2025-09-17

### Added

- make MLS identity provider backend agnostic ([#552](https://github.com/agntcy/slim/pull/552))

### Other

- *(agntcy-slim-mls)* release v0.1.0 ([#493](https://github.com/agntcy/slim/pull/493))

## [0.1.0](https://github.com/agntcy/slim/releases/tag/slim-mls-v0.1.0) - 2025-07-31

### Added

- add identity and mls options to python bindings ([#436](https://github.com/agntcy/slim/pull/436))
- implement key rotation proposal message exchange ([#434](https://github.com/agntcy/slim/pull/434))
- implement MLS key rotation ([#412](https://github.com/agntcy/slim/pull/412))
- integrate MLS with auth ([#385](https://github.com/agntcy/slim/pull/385))
- add mls message types in slim messages ([#386](https://github.com/agntcy/slim/pull/386))
- push and verify identities in message headers ([#384](https://github.com/agntcy/slim/pull/384))
- add the ability to drop messages from the interceptor ([#371](https://github.com/agntcy/slim/pull/371))
- implement MLS ([#307](https://github.com/agntcy/slim/pull/307))

### Other

- remove Agent and AgentType and adopt Name as application identifier ([#477](https://github.com/agntcy/slim/pull/477))
- add test application for dynamic MLS groups ([#435](https://github.com/agntcy/slim/pull/435))
- 397 remove endpoints in mls groups ([#413](https://github.com/agntcy/slim/pull/413))
- *(session)* use parking_lot to sync access to MlsState ([#401](https://github.com/agntcy/slim/pull/401))
