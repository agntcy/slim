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

pub use bytesize::ByteSize;

/// Default maximum size of a single message exchanged over a gRPC connection.
/// Matches the tonic default decoding limit.
pub const DEFAULT_MAX_MESSAGE_SIZE: ByteSize = ByteSize::mib(4);

/// Default for `max_message_size` in serde-deserialized configurations.
pub(crate) fn default_max_message_size() -> ByteSize {
    DEFAULT_MAX_MESSAGE_SIZE
}

/// Upper bound accepted for `max_message_size`.
pub const MAX_ALLOWED_MESSAGE_SIZE: ByteSize = ByteSize::mib(16);

/// Lower bound accepted for `max_message_size`, locally and when advertised by
/// a peer. Keeps a misconfigured or hostile peer from making a link unusable.
pub const MIN_ALLOWED_MESSAGE_SIZE: ByteSize = ByteSize::kib(64);

/// Reject a `max_message_size` outside [`MIN_ALLOWED_MESSAGE_SIZE`] and
/// [`MAX_ALLOWED_MESSAGE_SIZE`].
pub(crate) fn validate_max_message_size(size: ByteSize) -> Result<(), crate::errors::ConfigError> {
    if size > MAX_ALLOWED_MESSAGE_SIZE {
        return Err(crate::errors::ConfigError::MessageSizeTooLarge {
            size,
            max: MAX_ALLOWED_MESSAGE_SIZE,
        });
    }
    if size < MIN_ALLOWED_MESSAGE_SIZE {
        return Err(crate::errors::ConfigError::MessageSizeTooSmall {
            size,
            min: MIN_ALLOWED_MESSAGE_SIZE,
        });
    }
    Ok(())
}
