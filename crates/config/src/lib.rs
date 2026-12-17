// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

pub mod conn_type;

cfg_if::cfg_if! {
    if #[cfg(not(target_arch = "wasm32"))] {
        pub mod auth;
        pub mod backoff;
        pub mod client;
        pub mod component;
        pub mod errors;
        pub mod grpc;
        pub mod pqc;
        pub mod provider;
        pub mod server;
        pub mod server_handler;
        pub mod testutils;
        pub mod tls;
        pub mod transport;
        mod transport_common;
        pub mod websocket;

        mod opaque;

        #[cfg(test)]
        mod test_env;

        pub use pqc::EnforcePqcPolicy;
        pub use server_handler::ServerHandler;

        pub const CLIENT_CONFIG_SCHEMA_JSON: &str =
            include_str!("./schema/client-config.schema.json");
        pub const SERVER_CONFIG_SCHEMA_JSON: &str =
            include_str!("./schema/server-config.schema.json");
    } else {
        // Browser (wasm32) build: a minimal client-only transport surface. The data
        // plane connects out over `wss://` using `gloo_net`; the gRPC/native-WebSocket
        // server side, TLS, proxy and auth modules are native-only and stay disabled.
        pub mod client;
        pub mod component;
        pub mod errors;
        pub mod transport;
        pub mod websocket;
    }
}

/// Default maximum size (in MiB) of a single message exchanged over a gRPC
/// connection. Matches the tonic default decoding limit.
pub const DEFAULT_MAX_MESSAGE_SIZE_MIB: u32 = 4;

/// Default for `max_message_size` in serde-deserialized configurations.
pub(crate) fn default_max_message_size() -> u32 {
    DEFAULT_MAX_MESSAGE_SIZE_MIB
}
