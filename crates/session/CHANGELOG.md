# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.2](https://github.com/agntcy/slim/compare/slim-session-v0.9.1...slim-session-v0.9.2) - 2026-12-22

### Fixed

- *(session)* drop pending notification when a session is deleted ([#2552](https://github.com/agntcy/slim/pull/2552))

## [0.9.1](https://github.com/agntcy/slim/compare/slim-session-v0.9.0...slim-session-v0.9.1) - 2026-12-21

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-auth, agntcy-slim-mls

## [0.9.0](https://github.com/agntcy/slim/compare/slim-session-v0.8.2...slim-session-v0.9.0) - 2026-12-17

### Added

- *(session)* renew the credential in a member's leaf before it expires ([#2515](https://github.com/agntcy/slim/pull/2515))

### Fixed

- *(session)* verify the join request sender before building the session ([#2521](https://github.com/agntcy/slim/pull/2521))
- *(session)* bound discovery requests and split pre-session slots ([#2520](https://github.com/agntcy/slim/pull/2520))
- *(session)* drop join requests when slots are full ([#2440](https://github.com/agntcy/slim/pull/2440))
- *(session)* replay-check control messages by type and id ([#2513](https://github.com/agntcy/slim/pull/2513))
- *(session)* bind a rejoin request to its sender ([#2512](https://github.com/agntcy/slim/pull/2512))
- *(session)* [**breaking**] tell the application when a message cannot be decrypted ([#2508](https://github.com/agntcy/slim/pull/2508))

### Other

- *(deps)* lock file maintenance ([#2492](https://github.com/agntcy/slim/pull/2492))
- bump Rust toolchain to 1.100.1 ([#2501](https://github.com/agntcy/slim/pull/2501))

## [0.8.2](https://github.com/agntcy/slim/compare/slim-session-v0.8.1...slim-session-v0.8.2) - 2026-11-26

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-persistence, agntcy-slim-mls, agntcy-slim-auth

## [0.8.1](https://github.com/agntcy/slim/compare/slim-session-v0.8.0...slim-session-v0.8.1) - 2026-11-25

### Fixed

- *(release)* bump crate versions past the yanked releases ([#2412](https://github.com/agntcy/slim/pull/2412))
- revert "chore: release" ([#2410](https://github.com/agntcy/slim/pull/2410))

### Other

- *(auth)* make Verifier::verify and get_claims synchronous ([#2438](https://github.com/agntcy/slim/pull/2438))
- remove opt-in self-certified did:key admission ([#2358](https://github.com/agntcy/slim/pull/2358)) ([#2434](https://github.com/agntcy/slim/pull/2434))
- *(deps)* lock file maintenance ([#2242](https://github.com/agntcy/slim/pull/2242))
- *(deps)* update rust crate arbitrary to v1.5.0 ([#2331](https://github.com/agntcy/slim/pull/2331))

## [0.7.27](https://github.com/agntcy/slim/compare/slim-session-v0.7.26...slim-session-v0.7.27) - 2026-10-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-mls, agntcy-slim-datapath

## [0.7.26](https://github.com/agntcy/slim/compare/slim-session-v0.7.25...slim-session-v0.7.26) - 2026-10-18

### Fixed

- *(session)* fail a group invite with a clear error when a member can't be added ([#2326](https://github.com/agntcy/slim/pull/2326))

## [0.7.25](https://github.com/agntcy/slim/compare/slim-session-v0.7.24...slim-session-v0.7.25) - 2026-10-18

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.24](https://github.com/agntcy/slim/compare/slim-session-v0.7.23...slim-session-v0.7.24) - 2026-10-16

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-persistence, agntcy-slim-mls

## [0.7.23](https://github.com/agntcy/slim/compare/slim-session-v0.7.22...slim-session-v0.7.23) - 2026-10-15

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.22](https://github.com/agntcy/slim/compare/slim-session-v0.7.21...slim-session-v0.7.22) - 2026-10-15

### Fixed

- *(session)* keep a p2p session's first message when it arrives late ([#2303](https://github.com/agntcy/slim/pull/2303))

### Other

- *(session)* end-to-end p2p delivery when the first message is lost ([#2309](https://github.com/agntcy/slim/pull/2309))

## [0.7.21](https://github.com/agntcy/slim/compare/slim-session-v0.7.20...slim-session-v0.7.21) - 2026-10-14

### Fixed

- *(session)* build for wasm32 again ([#2289](https://github.com/agntcy/slim/pull/2289))

## [0.7.20](https://github.com/agntcy/slim/compare/slim-session-v0.7.19...slim-session-v0.7.20) - 2026-10-14

### Added

- *(session)* pin peers to an expected identity and expose verified identities ([#2270](https://github.com/agntcy/slim/pull/2270))

### Fixed

- *(session)* sign control-message payloads ([#2283](https://github.com/agntcy/slim/pull/2283))
- *(session)* tie data messages and peer_subject() to the MLS sender ([#2282](https://github.com/agntcy/slim/pull/2282))
- *(session)* accept membership changes only from the moderator ([#2281](https://github.com/agntcy/slim/pull/2281))
- *(session)* hold peers' name ids and channels to their verified identities ([#2267](https://github.com/agntcy/slim/pull/2267))

## [0.7.19](https://github.com/agntcy/slim/compare/slim-session-v0.7.18...slim-session-v0.7.19) - 2026-10-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-auth, agntcy-slim-mls

## [0.7.18](https://github.com/agntcy/slim/compare/slim-session-v0.7.17...slim-session-v0.7.18) - 2026-10-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.17](https://github.com/agntcy/slim/compare/slim-session-v0.7.16...slim-session-v0.7.17) - 2026-10-11

### Fixed

- *(session)* fail the invite when handling its DiscoveryReply fails ([#2214](https://github.com/agntcy/slim/pull/2214))
- *(deps)* accept tokio_with_wasm 0.9, now that 0.10 is yanked ([#2209](https://github.com/agntcy/slim/pull/2209))

## [0.7.16](https://github.com/agntcy/slim/compare/slim-session-v0.7.15...slim-session-v0.7.16) - 2026-10-09

### Fixed

- *(session,rpc)* expose the caller's verified identity to slim-rpc handlers ([#2204](https://github.com/agntcy/slim/pull/2204))

## [0.7.15](https://github.com/agntcy/slim/compare/slim-session-v0.7.14...slim-session-v0.7.15) - 2026-10-09

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-auth, agntcy-slim-mls

## [0.7.14](https://github.com/agntcy/slim/compare/slim-session-v0.7.13...slim-session-v0.7.14) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.13](https://github.com/agntcy/slim/compare/slim-session-v0.7.12...slim-session-v0.7.13) - 2026-09-30

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.12](https://github.com/agntcy/slim/compare/slim-session-v0.7.11...slim-session-v0.7.12) - 2026-09-29

### Added

- *(fuzz)* add session-persistence and cipher targets ([#2135](https://github.com/agntcy/slim/pull/2135))

### Fixed

- *(session)* close three receiver recovery gaps ([#2132](https://github.com/agntcy/slim/pull/2132))
- *(session)* retire recovered receive retries ([#2128](https://github.com/agntcy/slim/pull/2128))

### Other

- *(session)* add property-based stateful testing for SessionReceiver ([#2145](https://github.com/agntcy/slim/pull/2145))

## [0.7.11](https://github.com/agntcy/slim/compare/slim-session-v0.7.10...slim-session-v0.7.11) - 2026-09-01

### Fixed

- *(session)* accept multicast join requests in unreliable mode ([#1995](https://github.com/agntcy/slim/pull/1995))

### Other

- move to rust 1.98 ([#2009](https://github.com/agntcy/slim/pull/2009))

## [0.7.10](https://github.com/agntcy/slim/compare/slim-session-v0.7.9...slim-session-v0.7.10) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-auth, agntcy-slim-mls

## [0.7.9](https://github.com/agntcy/slim/compare/slim-session-v0.7.8...slim-session-v0.7.9) - 2026-08-13

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.8](https://github.com/agntcy/slim/compare/slim-session-v0.7.7...slim-session-v0.7.8) - 2026-08-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.7](https://github.com/agntcy/slim/compare/slim-session-v0.7.6...slim-session-v0.7.7) - 2026-08-12

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.6](https://github.com/agntcy/slim/compare/slim-session-v0.7.5...slim-session-v0.7.6) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-auth, agntcy-slim-mls

## [0.7.5](https://github.com/agntcy/slim/compare/slim-session-v0.7.4...slim-session-v0.7.5) - 2026-08-04

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.4](https://github.com/agntcy/slim/compare/slim-session-v0.7.3...slim-session-v0.7.4) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-datapath, agntcy-slim-auth, agntcy-slim-mls

## [0.7.3](https://github.com/agntcy/slim/compare/slim-session-v0.7.2...slim-session-v0.7.3) - 2026-08-03

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.7.2](https://github.com/agntcy/slim/compare/slim-session-v0.7.1...slim-session-v0.7.2) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.1](https://github.com/agntcy/slim/compare/slim-session-v0.7.0...slim-session-v0.7.1) - 2026-07-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.7.0](https://github.com/agntcy/slim/compare/slim-session-v0.6.0...slim-session-v0.7.0) - 2026-07-29

### Added

- *(slim-bindings)* browser/WASM support ([#1886](https://github.com/agntcy/slim/pull/1886))
- *(channel-manager)* add storage ([#1901](https://github.com/agntcy/slim/pull/1901))
- increase post-quantum crypto coverage for wasm and add hybrid key exchange ([#1887](https://github.com/agntcy/slim/pull/1887))
- *(bindings)* expose session close/rejoin ([#1896](https://github.com/agntcy/slim/pull/1896))
- *(session)* encrypted MLS + session state persistence and restore ([#1820](https://github.com/agntcy/slim/pull/1820))
- *(session)* add mls re-key on rejon ([#1875](https://github.com/agntcy/slim/pull/1875))

### Fixed

- prevent fail if a participant is offline ([#1895](https://github.com/agntcy/slim/pull/1895))
- *(session)* remove record + MLS state + pool entry on close (both roles) ([#1902](https://github.com/agntcy/slim/pull/1902))
- *(session)* restore control-sender group name on session restore ([#1899](https://github.com/agntcy/slim/pull/1899))
- *(session)* process rejoin from online participant on MLS epoch mismatch ([#1893](https://github.com/agntcy/slim/pull/1893))

### Other

- *(session)* unify close into close() + close_with_mode(CloseMode) ([#1900](https://github.com/agntcy/slim/pull/1900))

## [0.6.0](https://github.com/agntcy/slim/compare/slim-session-v0.5.5...slim-session-v0.6.0) - 2026-07-20

### Added

- *(session)* add close and rejoin functions ([#1873](https://github.com/agntcy/slim/pull/1873))
- *(session)* Heartbeat-Based Disconnection Detection with Epoch ([#1868](https://github.com/agntcy/slim/pull/1868))

## [0.5.5](https://github.com/agntcy/slim/compare/slim-session-v0.5.4...slim-session-v0.5.5) - 2026-07-20

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.5.4](https://github.com/agntcy/slim/compare/slim-session-v0.5.3...slim-session-v0.5.4) - 2026-07-16

### Fixed

- *(auth,mls)* stop mid-handshake MLS signing-key rotation ([#1869](https://github.com/agntcy/slim/pull/1869))

## [0.5.3](https://github.com/agntcy/slim/compare/slim-session-v0.5.2...slim-session-v0.5.3) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.5.2](https://github.com/agntcy/slim/compare/slim-session-v0.5.1...slim-session-v0.5.2) - 2026-07-16

### Other

- updated the following local packages: agntcy-slim-datapath

## [0.5.1](https://github.com/agntcy/slim/compare/slim-session-v0.5.0...slim-session-v0.5.1) - 2026-07-15

### Added

- *(session)* use uuid for channel ids ([#1809](https://github.com/agntcy/slim/pull/1809))
- add websocket supports for the browser ([#1775](https://github.com/agntcy/slim/pull/1775))

## [0.5.0](https://github.com/agntcy/slim/compare/slim-session-v0.4.0...slim-session-v0.5.0) - 2026-07-06

### Other

- *(session)* optimise ProducerBuffer — swap field roles ([#1674](https://github.com/agntcy/slim/pull/1674))

## [0.4.0](https://github.com/agntcy/slim/compare/slim-session-v0.3.0...slim-session-v0.4.0) - 2026-07-01

### Added

- network segmentation ([#1761](https://github.com/agntcy/slim/pull/1761))
- add header integrity check and replay protection to control messages ([#1740](https://github.com/agntcy/slim/pull/1740))

## [0.3.0](https://github.com/agntcy/slim/compare/slim-session-v0.2.1...slim-session-v0.3.0) - 2026-06-17

### Added

- *(websocket)* Enable the compilation of data-plane for wasm32 ([#1695](https://github.com/agntcy/slim/pull/1695))
- e2e header integrity validation ([#1677](https://github.com/agntcy/slim/pull/1677))

### Other

- *(session)* remove SessionTransmitter, return SessionOutput from layers ([#1702](https://github.com/agntcy/slim/pull/1702))

## [0.2.1](https://github.com/agntcy/slim/compare/slim-session-v0.2.0...slim-session-v0.2.1) - 2026-06-03

### Other

- updated the following local packages: agntcy-slim-datapath, agntcy-slim-mls

## [0.2.0](https://github.com/agntcy/slim/compare/slim-session-v0.1.15...slim-session-v0.2.0) - 2026-06-03

### Added

- increase Name ID from u64 to u128 ([#1680](https://github.com/agntcy/slim/pull/1680))
- *(dataplane)* remove group creation ([#1594](https://github.com/agntcy/slim/pull/1594))
- split data and control channel ([#1418](https://github.com/agntcy/slim/pull/1418))

### Fixed

- *(session)* skip buffer clone in unreliable mode ([#1673](https://github.com/agntcy/slim/pull/1673))
- *(session)* apply backpressure on outbound channel send ([#1669](https://github.com/agntcy/slim/pull/1669))
- *(session)* fix need_drains with app direction set to None ([#1574](https://github.com/agntcy/slim/pull/1574))
- *(session)* guard against late GroupAck after task completion ([#1628](https://github.com/agntcy/slim/pull/1628))

### Other

- Replace async-trait with trait-variant in auth module ([#1684](https://github.com/agntcy/slim/pull/1684))
- *(auth)* cache HMAC key and claims, drop per-call allocations in SharedSecret ([#1671](https://github.com/agntcy/slim/pull/1671))
- *(session)* drop AppTransmitter, Transmitter trait, and MockTransmitter ([#1679](https://github.com/agntcy/slim/pull/1679))
- *(session)* replace interceptor layer with direct identity handling ([#1676](https://github.com/agntcy/slim/pull/1676))
- *(session)* drop async_trait from MessageHandler and Transmitter ([#1667](https://github.com/agntcy/slim/pull/1667))
- *(data-plane)* replace encoder::Name with ProtoName throughout ([#1596](https://github.com/agntcy/slim/pull/1596))

## [0.1.15](https://github.com/agntcy/slim/compare/slim-session-v0.1.14...slim-session-v0.1.15) - 2026-05-13

### Other

- updated the following local packages: agntcy-slim-datapath, agntcy-slim-mls

## [0.1.14](https://github.com/agntcy/slim/compare/slim-session-v0.1.13...slim-session-v0.1.14) - 2026-05-12

### Other

- updated the following local packages: agntcy-slim-datapath, agntcy-slim-mls

## [0.1.13](https://github.com/agntcy/slim/compare/slim-session-v0.1.12...slim-session-v0.1.13) - 2026-05-11

### Added

- Bindings uniffi version updates ([#1590](https://github.com/agntcy/slim/pull/1590))

## [0.1.12](https://github.com/agntcy/slim/compare/slim-session-v0.1.11...slim-session-v0.1.12) - 2026-04-21

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.1.11](https://github.com/agntcy/slim/compare/slim-session-v0.1.10...slim-session-v0.1.11) - 2026-03-31

### Other

- updated the following local packages: agntcy-slim-version, agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.1.10](https://github.com/agntcy/slim/compare/slim-session-v0.1.9...slim-session-v0.1.10) - 2026-03-30

### Added

- slimrcp multicast examples ([#1346](https://github.com/agntcy/slim/pull/1346))

## [0.1.9](https://github.com/agntcy/slim/compare/slim-session-v0.1.8...slim-session-v0.1.9) - 2026-03-26

### Added

- ack for remote subscriptions ([#1364](https://github.com/agntcy/slim/pull/1364))
- MLS identity key integration and security dependency upgrades ([#1394](https://github.com/agntcy/slim/pull/1394))

### Fixed

- *(session)* delay invite ACK until MLS update sequence completes ([#1393](https://github.com/agntcy/slim/pull/1393))

## [0.1.8](https://github.com/agntcy/slim/compare/slim-session-v0.1.7...slim-session-v0.1.8) - 2026-03-20

### Added

- add agntcy-slim-version crate as single source of truth for version and build info ([#1360](https://github.com/agntcy/slim/pull/1360))

## [0.1.7](https://github.com/agntcy/slim/compare/slim-session-v0.1.6...slim-session-v0.1.7) - 2026-02-27

### Other

- updated the following local packages: agntcy-slim-auth, agntcy-slim-datapath, agntcy-slim-mls

## [0.1.6](https://github.com/agntcy/slim/compare/slim-session-v0.1.5...slim-session-v0.1.6) - 2026-02-12

### Added

- slimrpc-compiler for golang + example ([#1163](https://github.com/agntcy/slim/pull/1163))

## [0.1.5](https://github.com/agntcy/slim/compare/slim-session-v0.1.4...slim-session-v0.1.5) - 2026-02-06

### Added

- remove lock from mls state ([#1203](https://github.com/agntcy/slim/pull/1203))

### Other

- *(data-plane)* upgrade to rust 1.93 ([#1190](https://github.com/agntcy/slim/pull/1190))

## [0.1.4](https://github.com/agntcy/slim/compare/slim-session-v0.1.3...slim-session-v0.1.4) - 2026-01-30

### Other

- updated the following local packages: agntcy-slim-datapath, agntcy-slim-mls

## [0.1.3](https://github.com/agntcy/slim/compare/slim-session-v0.1.2...slim-session-v0.1.3) - 2026-01-29

### Added

- add reference count to subscription table ([#1143](https://github.com/agntcy/slim/pull/1143))
- *(session)* Add direction to slim app to control message flow ([#1121](https://github.com/agntcy/slim/pull/1121))
- generate python bindings with uniffi ([#1046](https://github.com/agntcy/slim/pull/1046))
- *(bindings)* expose participant list to the application ([#1089](https://github.com/agntcy/slim/pull/1089))
- send group acknowledge from the session ([#1050](https://github.com/agntcy/slim/pull/1050))
- *(bindings)* expose complete configuration for auth and creating clients, servers ([#1084](https://github.com/agntcy/slim/pull/1084))
- *(session)* handle moderator unexpected stop ([#1024](https://github.com/agntcy/slim/pull/1024))
- Update group state on unexpected application stop ([#1014](https://github.com/agntcy/slim/pull/1014))
- detect and handle unexpected participant disconnections ([#1004](https://github.com/agntcy/slim/pull/1004))

### Fixed

- add missing routes to participants ([#1131](https://github.com/agntcy/slim/pull/1131))
- check if a participant is already in the group before invite ([#1085](https://github.com/agntcy/slim/pull/1085))
- *(session)* send ping messages to the right destination ([#1066](https://github.com/agntcy/slim/pull/1066))
- *(session)* route dataplane errors to correct session ([#1056](https://github.com/agntcy/slim/pull/1056))
- *(session)* remove participants from the group list ([#1059](https://github.com/agntcy/slim/pull/1059))
- *(bindings)* improve identity error handling ([#1042](https://github.com/agntcy/slim/pull/1042))
- *(session)* correctly remove routes on session close ([#1039](https://github.com/agntcy/slim/pull/1039))
- *(moderator_task.rs)* typo ([#1008](https://github.com/agntcy/slim/pull/1008))

### Other

- unified typed error handling across core crates ([#976](https://github.com/agntcy/slim/pull/976))

## [0.1.2](https://github.com/agntcy/slim/compare/slim-session-v0.1.1...slim-session-v0.1.2) - 2025-11-21

### Added

- add publish_to on group session ([#975](https://github.com/agntcy/slim/pull/975))

### Fixed

- remove participants and ack management in controller sender ([#987](https://github.com/agntcy/slim/pull/987))

## [0.1.1](https://github.com/agntcy/slim/compare/slim-session-v0.1.0...slim-session-v0.1.1) - 2025-11-17

### Added

- *(session)* graceful session draining + reliable blocking API completion ([#924](https://github.com/agntcy/slim/pull/924))
- improve logging configuration ([#943](https://github.com/agntcy/slim/pull/943))
- add async initialize func in the provider/verifier traits ([#917](https://github.com/agntcy/slim/pull/917))
- Integrate SPIRE-based mTLS & identity, unify TLS sources, enhance gRPC config, and add flexible metadata support ([#892](https://github.com/agntcy/slim/pull/892))
- *(mls)* identity claims integration, strengthened validation, and PoP enforcement ([#885](https://github.com/agntcy/slim/pull/885))
- async mls ([#877](https://github.com/agntcy/slim/pull/877))
- expand SharedSecret Auth from simple secret:id to HMAC tokens ([#858](https://github.com/agntcy/slim/pull/858))
- derive name ID part from identity token ([#851](https://github.com/agntcy/slim/pull/851))x
- *(session)* create sender and receiver ([#836](https://github.com/agntcy/slim/pull/836))

### Fixed

- *(session)* prevent session queue saturation ([#903](https://github.com/agntcy/slim/pull/903))

### Other

- unify multicast and P2P session handling ([#904](https://github.com/agntcy/slim/pull/904))
- split mls state and channel endpoint ([#875](https://github.com/agntcy/slim/pull/875))
- implement all control message payload in protobuf ([#862](https://github.com/agntcy/slim/pull/862))
- *(agntcy-slim-session)* release v0.1.0 ([#856](https://github.com/agntcy/slim/pull/856))

## [0.1.0](https://github.com/agntcy/slim/releases/tag/slim-session-v0.1.0) - 2025-10-17

### Added

- move session code in a new crate ([#828](https://github.com/agntcy/slim/pull/828))

### Fixed

- *(session)* correctly handle multiple subscriptions ([#838](https://github.com/agntcy/slim/pull/838))
