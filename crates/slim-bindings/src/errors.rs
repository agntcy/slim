// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use display_error_chain::ErrorChainExt;

use slim_auth::errors::AuthError;
use slim_service::errors::ServiceError;
use slim_session::errors::SessionError;

/// Error types for SLIM operations
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SlimError {
    #[error("service error: {message}")]
    ServiceError { message: String },
    #[error("Session error: {message}")]
    SessionError { message: String },
    #[error("Receive error: {message}")]
    ReceiveError { message: String },
    #[error("Send error: {message}")]
    SendError { message: String },
    #[error("Authentication error: {message}")]
    AuthError { message: String },
    #[error("Configuration error: {message}")]
    ConfigError { message: String },
    #[error("RPC error: {message}")]
    RpcError { message: String },
    #[error("Operation timed out")]
    Timeout,
    #[error("Invalid argument: {message}")]
    InvalidArgument { message: String },
    #[error("Internal error: {message}")]
    InternalError { message: String },
    /// A message could not be decrypted or authenticated and was dropped.
    /// The session is still open: keep receiving. Match on this variant, not on the
    /// text, which differs between the bindings. Kept last so the indices of the
    /// other variants do not move.
    #[error("Message dropped: {message}")]
    DecryptionFailed { message: String },
}

macro_rules! impl_from_error_for_slim {
    ($source:ty, $variant:ident) => {
        impl From<$source> for SlimError {
            fn from(err: $source) -> Self {
                SlimError::$variant {
                    message: err.chain().to_string(),
                }
            }
        }
    };
}

impl_from_error_for_slim!(ServiceError, ServiceError);

impl From<SessionError> for SlimError {
    fn from(err: SessionError) -> Self {
        let message = err.chain().to_string();
        match err {
            SessionError::DecryptionFailed { .. } => SlimError::DecryptionFailed { message },
            _ => SlimError::SessionError { message },
        }
    }
}
impl_from_error_for_slim!(AuthError, AuthError);

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Test SlimError Display implementations
    #[test]
    fn test_slim_error_display() {
        let errors = vec![
            SlimError::SessionError {
                message: "session".to_string(),
            },
            SlimError::ReceiveError {
                message: "receive".to_string(),
            },
            SlimError::SendError {
                message: "send".to_string(),
            },
            SlimError::AuthError {
                message: "auth".to_string(),
            },
            SlimError::ConfigError {
                message: "config".to_string(),
            },
            SlimError::RpcError {
                message: "rpc".to_string(),
            },
            SlimError::Timeout,
            SlimError::InvalidArgument {
                message: "invalid".to_string(),
            },
            SlimError::InternalError {
                message: "internal".to_string(),
            },
        ];

        for error in errors {
            let display = format!("{error}");
            assert!(!display.is_empty(), "Error display should not be empty");
        }

        // Specific checks
        assert!(format!("{}", SlimError::Timeout).contains("timed out"));
    }

    #[test]
    fn a_dropped_message_is_told_apart_from_a_session_error() {
        let dropped = SessionError::DecryptionFailed {
            sender: Box::new(
                slim_datapath::api::ProtoName::from_strings(["a", "b", "c"]).with_id(1),
            ),
            message_id: 7,
            suppressed: 0,
            cause: Box::new(SessionError::MissingPayload { context: "test" }),
        };

        match SlimError::from(dropped) {
            SlimError::DecryptionFailed { message } => {
                assert!(message.contains("message 7"), "{message}");
                assert!(message.contains("missing payload"), "{message}");
            }
            other => panic!("expected DecryptionFailed, got {other:?}"),
        }
        assert!(matches!(
            SlimError::from(SessionError::SessionClosed),
            SlimError::SessionError { .. }
        ));
    }
}
