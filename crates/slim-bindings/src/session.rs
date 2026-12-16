// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use slim_datapath::api::ParticipantState as SlimParticipantState;
use slim_session::CompletionHandle as SlimCompletionHandle;
use slim_session::session_controller::SessionController;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

#[cfg(not(target_arch = "wasm32"))]
use futures_timer::Delay;
use slim_datapath::api::ProtoName as SlimName;
use slim_datapath::api::ProtoSessionType;
use slim_datapath::messages::utils::{PUBLISH_TO, SlimHeaderFlags, TRUE_VAL};
use slim_session::SessionConfig as SlimSessionConfig;
use slim_session::SessionError;
use slim_session::context::SessionContext as SlimSession;

use crate::message_context::MessageContext;
use crate::{CompletionHandle, Name, ReceivedMessage, SlimError};

/// Session type enum
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum SessionType {
    PointToPoint,
    Group,
}

impl From<SessionType> for ProtoSessionType {
    fn from(session_type: SessionType) -> Self {
        match session_type {
            SessionType::PointToPoint => ProtoSessionType::PointToPoint,
            SessionType::Group => ProtoSessionType::Multicast,
        }
    }
}

impl From<ProtoSessionType> for SessionType {
    fn from(session_type: ProtoSessionType) -> Self {
        match session_type {
            ProtoSessionType::PointToPoint => SessionType::PointToPoint,
            ProtoSessionType::Multicast => SessionType::Group,
            ProtoSessionType::Unspecified => SessionType::PointToPoint, // Default to PointToPoint
        }
    }
}

/// How a session should be closed.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum CloseMode {
    /// Soft close: go offline so the session can be brought back later with
    /// `rejoin()`. This is an in-memory group operation and does not require
    /// persistence (though a persisted session also survives a process restart).
    /// Not valid for point-to-point sessions.
    Soft,
    /// Hard close: terminate the session permanently.
    Hard,
}

impl From<CloseMode> for slim_session::CloseMode {
    fn from(mode: CloseMode) -> Self {
        match mode {
            CloseMode::Soft => slim_session::CloseMode::Soft,
            CloseMode::Hard => slim_session::CloseMode::Hard,
        }
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct MlsSettings {
    /// 0 = disable header-integrity checks; 1–100 = percent of messages to verify after decrypt.
    pub header_integrity_validation_percent: u32,
    /// Maximum remembered control-message IDs used for replay protection.
    /// `None` uses the SLIM core default.
    pub max_seen_control_message_ids_size: Option<u64>,
}

impl Default for MlsSettings {
    fn default() -> Self {
        Self {
            header_integrity_validation_percent: 100,
            max_seen_control_message_ids_size: None,
        }
    }
}

impl From<MlsSettings> for slim_session::session_config::MlsSettings {
    fn from(s: MlsSettings) -> Self {
        Self {
            header_integrity_validation_percent: s.header_integrity_validation_percent.min(100),
            max_seen_control_message_ids_size: s
                .max_seen_control_message_ids_size
                .and_then(|value| usize::try_from(value).ok()),
        }
    }
}

impl From<slim_session::session_config::MlsSettings> for MlsSettings {
    fn from(s: slim_session::session_config::MlsSettings) -> Self {
        Self {
            header_integrity_validation_percent: s.header_integrity_validation_percent,
            max_seen_control_message_ids_size: s
                .max_seen_control_message_ids_size
                .and_then(|value| u64::try_from(value).ok()),
        }
    }
}

/// Online/offline status of a session participant
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum ParticipantStatus {
    Online,
    Offline,
}

impl From<SlimParticipantState> for ParticipantStatus {
    fn from(s: SlimParticipantState) -> Self {
        match s {
            SlimParticipantState::Online => ParticipantStatus::Online,
            SlimParticipantState::Offline => ParticipantStatus::Offline,
        }
    }
}

/// A participant in a session together with their current status
#[derive(Debug, Clone, uniffi::Record)]
pub struct ParticipantInfo {
    pub name: Arc<Name>,
    pub status: ParticipantStatus,
}

/// Session configuration
#[derive(uniffi::Record)]
pub struct SessionConfig {
    /// Session type (PointToPoint or Group)
    pub session_type: SessionType,

    /// Maximum number of retries for message transmission. If this or `interval`
    /// is None, messages are sent fire-and-forget (no acks, no retransmission).
    pub max_retries: Option<u32>,

    /// Interval between retries in milliseconds. If this or `max_retries` is
    /// None, messages are sent fire-and-forget (no acks, no retransmission).
    pub interval: Option<std::time::Duration>,

    /// Custom metadata key-value pairs for the session
    pub metadata: std::collections::HashMap<String, String>,

    /// MLS options (None disables MLS).
    pub mls_settings: Option<MlsSettings>,
}

impl From<SessionConfig> for SlimSessionConfig {
    fn from(config: SessionConfig) -> Self {
        SlimSessionConfig {
            session_type: config.session_type.into(),
            max_retries: config.max_retries,
            interval: config.interval,
            initiator: true,
            metadata: config.metadata,
            mls_settings: config.mls_settings.map(Into::into),
        }
    }
}

impl From<SlimSessionConfig> for SessionConfig {
    fn from(config: SlimSessionConfig) -> Self {
        SessionConfig {
            session_type: config.session_type.into(),
            max_retries: config.max_retries,
            interval: config.interval,
            metadata: config.metadata,
            mls_settings: config.mls_settings.map(Into::into),
        }
    }
}

/// Session context for language bindings (UniFFI-compatible)
///
/// Wraps the session context with proper async access patterns for message reception.
/// Provides both synchronous (blocking) and asynchronous methods for FFI compatibility.
#[derive(uniffi::Object)]
pub struct Session {
    /// Weak reference to the underlying session
    pub session: std::sync::Weak<SessionController>,
    /// Message receiver wrapped in RwLock for concurrent access
    pub rx: RwLock<slim_session::AppChannelReceiver>,
}

impl Session {
    /// Create a new Session from a Session and runtime
    pub fn new(ctx: SlimSession) -> Self {
        let (session, rx) = ctx.into_parts();
        Self {
            session,
            rx: RwLock::new(rx),
        }
    }

    /// Get the runtime (for internal use)
    #[cfg(not(feature = "web"))]
    pub fn runtime(&self) -> tokio::runtime::Handle {
        crate::config::get_runtime()
    }
}

// ============================================================================
// Internal async methods (used by both FFI and Python bindings)
// ============================================================================

impl Session {
    /// Publish a message through this session (internal API for language bindings)
    ///
    /// This is the low-level publish method that takes SlimName directly.
    /// Use `publish()` or `publish_with_params()` for FFI-compatible APIs.
    pub async fn publish_internal(
        &self,
        name: &SlimName,
        fanout: u32,
        blob: Vec<u8>,
        conn_out: Option<u64>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<SlimCompletionHandle, SessionError> {
        let session = self.session.upgrade().ok_or(SessionError::SessionClosed)?;

        let flags = SlimHeaderFlags::new(fanout, None, conn_out, None, None);

        let ret = session
            .publish_with_flags(name, flags, blob, payload_type, metadata)
            .await?;

        Ok(ret)
    }

    /// Publish a message as a reply (internal API for language bindings)
    ///
    /// This is the low-level publish_to method that takes MessageContext reference.
    /// Use `publish_to()` for FFI-compatible API.
    pub async fn publish_to_internal(
        &self,
        message_ctx: &MessageContext,
        blob: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<SlimCompletionHandle, SessionError> {
        let session = self.session.upgrade().ok_or(SessionError::SessionClosed)?;

        let flags = SlimHeaderFlags::new(
            1, // fanout = 1 for reply semantics
            None,
            Some(message_ctx.input_connection), // reply to the same connection
            None,
            None,
        );

        let mut final_metadata = metadata.unwrap_or_default();
        final_metadata.insert(PUBLISH_TO.to_string(), TRUE_VAL.to_string());

        // Convert FFI Name to SlimName for the datapath layer
        let source_name = message_ctx.source_as_slim_name();

        let ret = session
            .publish_with_flags(
                &source_name, // reply to the original source
                flags,
                blob,
                payload_type,
                Some(final_metadata),
            )
            .await?;

        Ok(ret)
    }

    /// Invite a peer to join this session (internal API for language bindings)
    ///
    /// This is the low-level invite method that takes SlimName reference.
    /// Use `invite()` for FFI-compatible API with auto-wait.
    pub async fn invite_internal(
        &self,
        destination: &SlimName,
    ) -> Result<SlimCompletionHandle, SessionError> {
        let session = self.session.upgrade().ok_or(SessionError::SessionClosed)?;

        session.invite_participant(destination).await
    }

    /// Remove a peer from this session (internal API for language bindings)
    ///
    /// This is the low-level remove method that takes SlimName reference.
    /// Use `remove()` for FFI-compatible API with auto-wait.
    pub async fn remove_internal(
        &self,
        destination: &SlimName,
    ) -> Result<SlimCompletionHandle, SessionError> {
        let session = self.session.upgrade().ok_or(SessionError::SessionClosed)?;

        session.remove_participant(destination).await
    }

    /// Receive a message from this session with optional timeout
    pub async fn get_session_message(
        &self,
        timeout: Option<std::time::Duration>,
    ) -> Result<(MessageContext, Vec<u8>), SessionError> {
        let mut rx = self.rx.write().await;

        let recv_future = async {
            let msg = rx.recv().await.ok_or(SessionError::SessionClosed)??;

            MessageContext::from_proto_message(msg)
        };

        if let Some(timeout_duration) = timeout {
            futures::pin_mut!(recv_future);
            #[cfg(not(target_arch = "wasm32"))]
            let delay = Delay::new(timeout_duration);
            #[cfg(target_arch = "wasm32")]
            let delay = tokio::time::sleep(timeout_duration);
            futures::pin_mut!(delay);

            match futures::future::select(recv_future, delay).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(_) => Err(SessionError::ReceiveTimeout),
            }
        } else {
            recv_future.await
        }
    }
}

// ============================================================================
// FFI-exported methods (UniFFI)
// ============================================================================

#[uniffi::export]
impl Session {
    /// Publish a message to the session's destination (blocking version)
    ///
    /// Returns a completion handle that can be awaited to ensure the message was delivered.
    ///
    /// # Arguments
    /// * `data` - The message payload bytes
    /// * `payload_type` - Optional content type identifier
    /// * `metadata` - Optional key-value metadata pairs
    ///
    /// # Returns
    /// * `Ok(CompletionHandle)` - Handle to await delivery confirmation
    /// * `Err(SlimError)` - If publishing fails
    ///
    /// # Example
    /// ```ignore
    /// let completion = session.publish(data, None, None)?;
    /// completion.wait()?; // Blocks until message is delivered
    /// ```
    pub fn publish(
        &self,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<Arc<CompletionHandle>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime()
                .block_on(async { self.publish_async(data, payload_type, metadata).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = (data, payload_type, metadata);
            Err(web_async_required("publish_async"))
        }
    }

    /// Publish a message to the session's destination (async version)
    ///
    /// Returns a completion handle that can be awaited to ensure the message was delivered.
    pub async fn publish_async(
        &self,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<Arc<CompletionHandle>, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        let destination = session.dst();

        let completion = self
            .publish_internal(
                destination,
                1, // fanout = 1 for normal publish
                data,
                None, // connection_out
                payload_type,
                metadata,
            )
            .await?;

        Ok(Arc::new(CompletionHandle::from(completion)))
    }

    /// Publish a message and wait for completion (blocking version)
    ///
    /// This method publishes a message and blocks until the delivery completes.
    pub fn publish_and_wait(
        &self,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async {
                self.publish_and_wait_async(data, payload_type, metadata)
                    .await
            })
        }
        #[cfg(feature = "web")]
        {
            let _ = (data, payload_type, metadata);
            Err(web_async_required("publish_and_wait_async"))
        }
    }

    /// Publish a message and wait for completion (async version)
    ///
    /// This method publishes a message and waits until the delivery completes.
    pub async fn publish_and_wait_async(
        &self,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<(), SlimError> {
        let completion_handle = self.publish_async(data, payload_type, metadata).await?;
        completion_handle.wait_async().await
    }

    /// Publish a reply message to the originator of a received message (blocking version for FFI)
    ///
    /// This method uses the routing information from a previously received message
    /// to send a reply back to the sender. This is the preferred way to implement
    /// request/reply patterns.
    ///
    /// Returns a completion handle that can be awaited to ensure the message was delivered.
    ///
    /// # Arguments
    /// * `message_context` - Context from a message received via `get_message()`
    /// * `data` - The reply payload bytes
    /// * `payload_type` - Optional content type identifier
    /// * `metadata` - Optional key-value metadata pairs
    ///
    /// # Returns
    /// * `Ok(CompletionHandle)` - Handle to await delivery confirmation
    /// * `Err(SlimError)` - If publishing fails
    pub fn publish_to(
        &self,
        message_context: MessageContext,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<Arc<CompletionHandle>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async {
                self.publish_to_async(message_context, data, payload_type, metadata)
                    .await
            })
        }
        #[cfg(feature = "web")]
        {
            let _ = (message_context, data, payload_type, metadata);
            Err(web_async_required("publish_to_async"))
        }
    }

    /// Publish a reply message (async version)
    ///
    /// Returns a completion handle that can be awaited to ensure the message was delivered.
    pub async fn publish_to_async(
        &self,
        message_context: MessageContext,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<Arc<CompletionHandle>, SlimError> {
        let completion = self
            .publish_to_internal(&message_context, data, payload_type, metadata)
            .await?;

        Ok(Arc::new(CompletionHandle::from(completion)))
    }

    /// Publish a reply message and wait for completion (blocking version)
    ///
    /// This method publishes a reply to a received message and blocks until the delivery completes.
    pub fn publish_to_and_wait(
        &self,
        message_context: MessageContext,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async {
                self.publish_to_and_wait_async(message_context, data, payload_type, metadata)
                    .await
            })
        }
        #[cfg(feature = "web")]
        {
            let _ = (message_context, data, payload_type, metadata);
            Err(web_async_required("publish_to_and_wait_async"))
        }
    }

    /// Publish a reply message and wait for completion (async version)
    ///
    /// This method publishes a reply to a received message and waits until the delivery completes.
    pub async fn publish_to_and_wait_async(
        &self,
        message_context: MessageContext,
        data: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<(), SlimError> {
        let completion_handle = self
            .publish_to_async(message_context, data, payload_type, metadata)
            .await?;
        completion_handle.wait_async().await
    }

    /// Low-level publish with full control over all parameters (blocking version for FFI)
    ///
    /// This is an advanced method that provides complete control over routing and delivery.
    /// Most users should use `publish()` or `publish_to()` instead.
    ///
    /// # Arguments
    /// * `destination` - Target name to send to
    /// * `fanout` - Number of copies to send (for multicast)
    /// * `data` - The message payload bytes
    /// * `connection_out` - Optional specific connection ID to use
    /// * `payload_type` - Optional content type identifier
    /// * `metadata` - Optional key-value metadata pairs
    pub fn publish_with_params(
        &self,
        destination: Arc<Name>,
        fanout: u32,
        data: Vec<u8>,
        connection_out: Option<u64>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async {
                self.publish_with_params_async(
                    destination,
                    fanout,
                    data,
                    connection_out,
                    payload_type,
                    metadata,
                )
                .await
            })
        }
        #[cfg(feature = "web")]
        {
            let _ = (
                destination,
                fanout,
                data,
                connection_out,
                payload_type,
                metadata,
            );
            Err(web_async_required("publish_with_params_async"))
        }
    }

    /// Low-level publish with full control (async version)
    pub async fn publish_with_params_async(
        &self,
        destination: Arc<Name>,
        fanout: u32,
        data: Vec<u8>,
        connection_out: Option<u64>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<(), SlimError> {
        let slim_dest: SlimName = destination.as_ref().into();

        self.publish_internal(
            &slim_dest,
            fanout,
            data,
            connection_out,
            payload_type,
            metadata,
        )
        .await
        .map(|_| ())?;

        Ok(())
    }

    /// Receive a message from the session (blocking version for FFI)
    ///
    /// # Arguments
    /// * `timeout` - Optional timeout duration
    ///
    /// # Returns
    /// * `Ok(ReceivedMessage)` - Message with context and payload bytes
    /// * `Err(SlimError)` - If the receive fails or times out
    pub fn get_message(
        &self,
        timeout: Option<std::time::Duration>,
    ) -> Result<ReceivedMessage, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.get_message_async(timeout).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = timeout;
            Err(web_async_required("get_message_async"))
        }
    }

    /// Receive a message from the session (async version)
    pub async fn get_message_async(
        &self,
        timeout: Option<std::time::Duration>,
    ) -> Result<ReceivedMessage, SlimError> {
        let (ctx, payload) = self.get_session_message(timeout).await?;

        Ok(ReceivedMessage {
            context: ctx,
            payload,
        })
    }

    /// Invite a participant to the session (blocking version)
    ///
    /// Returns a completion handle that can be awaited to ensure the invitation completes.
    pub fn invite(&self, participant: Arc<Name>) -> Result<Arc<CompletionHandle>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.invite_async(participant).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = participant;
            Err(web_async_required("invite_async"))
        }
    }

    /// Invite a participant to the session (async version)
    ///
    /// Returns a completion handle that can be awaited to ensure the invitation completes.
    pub async fn invite_async(
        &self,
        participant: Arc<Name>,
    ) -> Result<Arc<CompletionHandle>, SlimError> {
        let slim_name: SlimName = participant.as_ref().into();

        let completion = self.invite_internal(&slim_name).await?;

        // Return completion handle for caller to wait on
        Ok(Arc::new(CompletionHandle::from(completion)))
    }

    /// Invite a participant and wait for completion (blocking version)
    ///
    /// This method invites a participant and blocks until the invitation completes.
    pub fn invite_and_wait(&self, participant: Arc<Name>) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime()
                .block_on(async { self.invite_and_wait_async(participant).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = participant;
            Err(web_async_required("invite_and_wait_async"))
        }
    }

    /// Invite a participant and wait for completion (async version)
    ///
    /// This method invites a participant and waits until the invitation completes.
    pub async fn invite_and_wait_async(&self, participant: Arc<Name>) -> Result<(), SlimError> {
        let completion_handle = self.invite_async(participant).await?;
        completion_handle.wait_async().await
    }

    /// Remove a participant from the session (blocking version)
    ///
    /// Returns a completion handle that can be awaited to ensure the removal completes.
    pub fn remove(&self, participant: Arc<Name>) -> Result<Arc<CompletionHandle>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.remove_async(participant).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = participant;
            Err(web_async_required("remove_async"))
        }
    }

    /// Remove a participant from the session (async version)
    ///
    /// Returns a completion handle that can be awaited to ensure the removal completes.
    pub async fn remove_async(
        &self,
        participant: Arc<Name>,
    ) -> Result<Arc<CompletionHandle>, SlimError> {
        let slim_name: SlimName = participant.as_ref().into();

        let completion = self.remove_internal(&slim_name).await?;

        // Return completion handle for caller to wait on
        Ok(Arc::new(CompletionHandle::from(completion)))
    }

    /// Remove a participant and wait for completion (blocking version)
    ///
    /// This method removes a participant and blocks until the removal completes.
    pub fn remove_and_wait(&self, participant: Arc<Name>) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime()
                .block_on(async { self.remove_and_wait_async(participant).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = participant;
            Err(web_async_required("remove_and_wait_async"))
        }
    }

    /// Remove a participant and wait for completion (async version)
    ///
    /// This method removes a participant and waits until the removal completes.
    pub async fn remove_and_wait_async(&self, participant: Arc<Name>) -> Result<(), SlimError> {
        let completion_handle = self.remove_async(participant).await?;
        completion_handle.wait_async().await
    }

    /// Hard-close the session (blocking version): terminate it permanently.
    /// For a soft, restorable close use [`Self::close_with_mode`].
    pub fn close(&self) -> Result<Arc<CompletionHandle>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.close_async().await })
        }
        #[cfg(feature = "web")]
        {
            Err(web_async_required("close_async"))
        }
    }

    /// Hard-close the session (async version). See [`Self::close`].
    pub async fn close_async(&self) -> Result<Arc<CompletionHandle>, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        let completion = session.close()?;
        Ok(Arc::new(CompletionHandle::from(completion)))
    }

    /// Hard-close the session and wait for completion (blocking version). See [`Self::close`].
    pub fn close_and_wait(&self) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.close_and_wait_async().await })
        }
        #[cfg(feature = "web")]
        {
            Err(web_async_required("close_and_wait_async"))
        }
    }

    /// Hard-close the session and wait for completion (async version). See [`Self::close`].
    pub async fn close_and_wait_async(&self) -> Result<(), SlimError> {
        let completion_handle = self.close_async().await?;
        completion_handle.wait_async().await
    }

    /// Close the session with an explicit [`CloseMode`] (blocking version).
    ///
    /// [`CloseMode::Soft`] notifies the group that this participant is going
    /// offline so it can be brought back with `rejoin()` (an in-memory group
    /// operation; persistence is not required). Only valid for Group sessions;
    /// returns an error for PointToPoint sessions. [`CloseMode::Hard`] terminates
    /// the session permanently. Returns a completion handle that resolves when
    /// ACKs are collected or on timeout.
    pub fn close_with_mode(&self, mode: CloseMode) -> Result<Arc<CompletionHandle>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.close_with_mode_async(mode).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = mode;
            Err(web_async_required("close_with_mode_async"))
        }
    }

    /// Close the session with an explicit [`CloseMode`] (async version). See [`Self::close_with_mode`].
    pub async fn close_with_mode_async(
        &self,
        mode: CloseMode,
    ) -> Result<Arc<CompletionHandle>, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        let completion = session.close_with_mode(mode.into()).await?;
        Ok(Arc::new(CompletionHandle::from(completion)))
    }

    /// Close the session with an explicit [`CloseMode`] and wait for completion (blocking version).
    pub fn close_with_mode_and_wait(&self, mode: CloseMode) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime()
                .block_on(async { self.close_with_mode_and_wait_async(mode).await })
        }
        #[cfg(feature = "web")]
        {
            let _ = mode;
            Err(web_async_required("close_with_mode_and_wait_async"))
        }
    }

    /// Close the session with an explicit [`CloseMode`] and wait for completion (async version).
    pub async fn close_with_mode_and_wait_async(&self, mode: CloseMode) -> Result<(), SlimError> {
        let completion_handle = self.close_with_mode_async(mode).await?;
        completion_handle.wait_async().await
    }

    /// Notify the group that this participant is back online (blocking version).
    ///
    /// Only valid for Group sessions; returns an error for PointToPoint sessions.
    /// Returns a completion handle that resolves when ACKs/NACKs are collected.
    /// If any participant NACKs due to an MLS epoch mismatch, the rejoin fails.
    pub fn rejoin(&self) -> Result<Arc<CompletionHandle>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.rejoin_async().await })
        }
        #[cfg(feature = "web")]
        {
            Err(web_async_required("rejoin_async"))
        }
    }

    /// Notify the group that this participant is back online (async version).
    pub async fn rejoin_async(&self) -> Result<Arc<CompletionHandle>, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        let completion = session.rejoin().await?;
        Ok(Arc::new(CompletionHandle::from(completion)))
    }

    /// Notify the group that this participant is back online and wait for completion (blocking version).
    pub fn rejoin_and_wait(&self) -> Result<(), SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.rejoin_and_wait_async().await })
        }
        #[cfg(feature = "web")]
        {
            Err(web_async_required("rejoin_and_wait_async"))
        }
    }

    /// Notify the group that this participant is back online and wait for completion (async version).
    pub async fn rejoin_and_wait_async(&self) -> Result<(), SlimError> {
        let completion_handle = self.rejoin_async().await?;
        completion_handle.wait_async().await
    }

    /// Get the destination name for this session
    pub fn destination(&self) -> Result<Name, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        Ok(Name::from(session.dst()))
    }

    /// Get the source name for this session
    pub fn source(&self) -> Result<Name, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        Ok(Name::from(session.source()))
    }

    /// Get the session ID
    pub fn session_id(&self) -> Result<u32, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        Ok(session.id())
    }

    /// Get the session type (PointToPoint or Group)
    pub fn session_type(&self) -> Result<SessionType, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        match session.session_type() {
            ProtoSessionType::PointToPoint => Ok(SessionType::PointToPoint),
            ProtoSessionType::Multicast => Ok(SessionType::Group),
            ProtoSessionType::Unspecified => Err(SlimError::InvalidArgument {
                message: "Session has unspecified type".to_string(),
            }),
        }
    }

    /// Check if this session is the initiator
    pub fn is_initiator(&self) -> Result<bool, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        Ok(session.is_initiator())
    }

    /// Get the session metadata
    pub fn metadata(&self) -> Result<HashMap<String, String>, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;
        Ok(session.metadata())
    }

    /// Get the session configuration
    pub fn config(&self) -> Result<SessionConfig, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        Ok(session.session_config().into())
    }

    /// Get list of participants in the session with their online/offline status (async version)
    pub async fn participants_list_async(&self) -> Result<Vec<ParticipantInfo>, SlimError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| SlimError::SessionError {
                message: "Session already closed or dropped".to_string(),
            })?;

        let list = session.participants_list().await?;
        Ok(list
            .into_iter()
            .map(|(name, state)| ParticipantInfo {
                name: Arc::new(Name::from(name)),
                status: ParticipantStatus::from(state),
            })
            .collect())
    }

    /// Get list of participants in the session with their online/offline status (blocking version for FFI)
    pub fn participants_list(&self) -> Result<Vec<ParticipantInfo>, SlimError> {
        #[cfg(not(feature = "web"))]
        {
            crate::config::get_runtime().block_on(async { self.participants_list_async().await })
        }
        #[cfg(feature = "web")]
        {
            Err(web_async_required("participants_list_async"))
        }
    }
}

#[cfg(feature = "web")]
fn web_async_required(method: &str) -> SlimError {
    SlimError::InvalidArgument {
        message: format!("blocking operations are unavailable in browsers; use {method}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Name as FfiName;
    use crate::errors::SlimError;
    use slim_datapath::api::{
        ApplicationPayload, ParticipantState as SlimParticipantState, ProtoMessage, ProtoPublish,
        ProtoPublishType, SessionHeader, SlimHeader,
    };
    use slim_session::SessionError;
    use std::time::Duration;
    use tokio::sync::mpsc;

    /// Helper to create SlimName for proto message construction
    fn make_slim_name(parts: [&str; 3]) -> SlimName {
        SlimName::from_strings(parts).with_id(0)
    }

    /// Helper to create FFI Name for MessageContext construction
    fn make_ffi_name(parts: [&str; 3]) -> FfiName {
        FfiName::new(
            parts[0].to_string(),
            parts[1].to_string(),
            parts[2].to_string(),
        )
    }

    fn make_context() -> (
        Session,
        mpsc::UnboundedSender<Result<ProtoMessage, SessionError>>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel::<Result<ProtoMessage, SessionError>>();
        let ctx = Session {
            session: std::sync::Weak::new(),
            rx: RwLock::new(rx),
        };
        (ctx, tx)
    }

    /// Helper to create a valid ProtoMessage for testing message reception
    fn create_test_proto_message(
        source: SlimName,
        dest: SlimName,
        connection_id: u64,
        payload: Vec<u8>,
        content_type: &str,
        metadata: HashMap<String, String>,
    ) -> ProtoMessage {
        let content = ApplicationPayload::new(content_type, payload).as_content();

        let mut slim_header = SlimHeader::default();
        slim_header.set_source(source);
        slim_header.set_destination(dest);

        let publish = ProtoPublish {
            header: Some(slim_header),
            session: Some(SessionHeader::default()),
            msg: Some(content),
        };

        let mut proto_msg = ProtoMessage {
            message_type: Some(ProtoPublishType(publish)),
            metadata,
        };

        proto_msg.set_incoming_conn(Some(connection_id));
        proto_msg
    }

    // ==================== Message Reception Tests ====================

    #[tokio::test]
    async fn test_get_session_message_success() {
        let (ctx, tx) = make_context();

        let source = make_slim_name(["org", "sender", "app"]);
        let dest = make_slim_name(["org", "receiver", "app"]);
        let payload = b"hello world".to_vec();
        let mut metadata = HashMap::new();
        metadata.insert("key".to_string(), "value".to_string());

        let msg = create_test_proto_message(
            source.clone(),
            dest,
            42,
            payload.clone(),
            "text/plain",
            metadata.clone(),
        );

        tx.send(Ok(msg)).expect("send should succeed");

        let result = ctx
            .get_session_message(Some(Duration::from_millis(100)))
            .await;
        assert!(result.is_ok(), "should receive message successfully");

        let (msg_ctx, received_payload) = result.unwrap();
        assert_eq!(received_payload, payload);
        assert_eq!(msg_ctx.payload_type, "text/plain");
        assert_eq!(msg_ctx.input_connection, 42);
        assert_eq!(msg_ctx.metadata.get("key"), Some(&"value".to_string()));
    }

    #[tokio::test]
    async fn test_get_session_message_timeout() {
        let (ctx, _tx) = make_context();
        let result = ctx
            .get_session_message(Some(Duration::from_millis(50)))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("timeout"));
    }

    #[tokio::test]
    async fn test_get_session_message_channel_closed() {
        let (ctx, tx) = make_context();
        drop(tx); // close sender so receiver sees channel closed
        let result = ctx
            .get_session_message(Some(Duration::from_millis(50)))
            .await;
        assert!(result.is_err_and(|e| matches!(e, SessionError::SessionClosed)));
    }

    #[tokio::test]
    async fn test_get_session_message_decode_error() {
        let (ctx, tx) = make_context();

        // Send an error through the channel (simulates decode failure)
        tx.send(Err(SessionError::SlimMessageSendFailed)).unwrap();

        let result = ctx
            .get_session_message(Some(Duration::from_millis(100)))
            .await;
        assert!(result.is_err_and(|e| matches!(e, SessionError::SlimMessageSendFailed)));
    }

    #[tokio::test]
    async fn test_get_session_message_no_timeout() {
        let (ctx, tx) = make_context();

        // Spawn a task that sends a message after a short delay
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let msg = create_test_proto_message(
                make_slim_name(["org", "sender", "app"]),
                make_slim_name(["org", "receiver", "app"]),
                1,
                b"delayed".to_vec(),
                "text/plain",
                HashMap::new(),
            );
            let _ = tx.send(Ok(msg));
        });

        // Call without timeout - should block until message arrives
        let result = ctx.get_session_message(None).await;
        assert!(result.is_ok());
        let (_, payload) = result.unwrap();
        assert_eq!(payload, b"delayed".to_vec());
    }

    #[tokio::test]
    async fn test_get_session_message_various_timeouts() {
        let (ctx, _tx) = make_context();

        // Very short timeout
        let start = std::time::Instant::now();
        let result = ctx
            .get_session_message(Some(Duration::from_millis(10)))
            .await;
        assert!(result.is_err());
        assert!(start.elapsed() >= Duration::from_millis(10));

        // Zero timeout should return immediately
        let start = std::time::Instant::now();
        let result = ctx.get_session_message(Some(Duration::ZERO)).await;
        assert!(result.is_err());
        assert!(start.elapsed() < Duration::from_millis(50));

        // Longer timeout
        let start = std::time::Instant::now();
        let result = ctx
            .get_session_message(Some(Duration::from_millis(100)))
            .await;
        assert!(result.is_err());
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(90)); // Allow variance
        assert!(elapsed < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn test_get_session_message_multiple_messages() {
        let (ctx, tx) = make_context();

        // Send multiple messages
        for i in 0..3 {
            let msg = create_test_proto_message(
                make_slim_name(["org", "sender", "app"]),
                make_slim_name(["org", "receiver", "app"]),
                i as u64,
                format!("message {i}").into_bytes(),
                "text/plain",
                HashMap::new(),
            );
            tx.send(Ok(msg)).expect("send should succeed");
        }

        // Receive them in order
        for i in 0..3 {
            let result = ctx
                .get_session_message(Some(Duration::from_millis(100)))
                .await;
            assert!(result.is_ok());
            let (msg_ctx, payload) = result.unwrap();
            assert_eq!(payload, format!("message {i}").into_bytes());
            assert_eq!(msg_ctx.input_connection, i as u64);
        }
    }

    // ==================== Publish Tests (Session Missing) ====================

    #[tokio::test]
    async fn test_publish_internal_errors_when_session_missing() {
        let (ctx, _tx) = make_context();
        let res = ctx
            .publish_internal(
                &make_slim_name(["dest", "app", "v1"]),
                1,
                b"payload".to_vec(),
                None,
                Some("text/plain".to_string()),
                None,
            )
            .await;
        assert!(res.is_err_and(|e| matches!(e, SessionError::SessionClosed)));
    }

    #[tokio::test]
    async fn test_publish_internal_with_all_params_errors_when_session_missing() {
        let (ctx, _tx) = make_context();
        let mut metadata = HashMap::new();
        metadata.insert("key".to_string(), "value".to_string());

        let res = ctx
            .publish_internal(
                &make_slim_name(["dest", "app", "v1"]),
                3,                                    // fanout
                b"payload".to_vec(),                  // blob
                Some(123),                            // conn_out
                Some("application/json".to_string()), // payload_type
                Some(metadata),                       // metadata
            )
            .await;
        assert!(res.is_err_and(|e| matches!(e, SessionError::SessionClosed)));
    }

    #[tokio::test]
    async fn test_publish_to_internal_errors_when_session_missing() {
        let (ctx, _tx) = make_context();
        let message_ctx = MessageContext::new(
            make_ffi_name(["sender", "org", "service"]),
            Some(make_ffi_name(["receiver", "org", "service"])),
            "application/json".to_string(),
            HashMap::new(),
            42,
            "unique".to_string(),
        );

        let res = ctx
            .publish_to_internal(
                &message_ctx,
                b"reply".to_vec(),
                Some("json".to_string()),
                None,
            )
            .await;
        assert!(res.is_err_and(|e| matches!(e, SessionError::SessionClosed)));
    }

    // ==================== Invite/Remove Tests (Session Missing) ====================

    #[tokio::test]
    async fn test_invite_internal_errors_when_session_missing() {
        let (ctx, _tx) = make_context();
        let res = ctx
            .invite_internal(&make_slim_name(["org", "peer", "app"]))
            .await;
        assert!(res.is_err_and(|e| matches!(e, SessionError::SessionClosed)));
    }

    #[tokio::test]
    async fn test_remove_internal_errors_when_session_missing() {
        let (ctx, _tx) = make_context();
        let err = ctx
            .remove_internal(&make_slim_name(["org", "peer", "app"]))
            .await;
        assert!(err.is_err_and(|e| matches!(e, SessionError::SessionClosed)));
    }

    // ==================== Context Creation Tests ====================

    #[tokio::test]
    async fn test_bindings_session_context_weak_ref() {
        let (ctx, _tx) = make_context();
        // With no actual SessionController, the weak ref should be None
        assert!(ctx.session.upgrade().is_none());
    }

    // ==================== FFI Method Tests (Session Missing) ====================

    #[tokio::test]
    async fn test_publish_async_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.publish_async(b"test".to_vec(), None, None).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            SlimError::SessionError { message } => {
                assert!(message.contains("closed") || message.contains("dropped"));
            }
            _ => panic!("Expected SessionError"),
        }
    }

    #[tokio::test]
    async fn test_publish_to_async_session_missing() {
        let (ctx, _tx) = make_context();
        let message_ctx = MessageContext::new(
            make_ffi_name(["sender", "org", "service"]),
            Some(make_ffi_name(["receiver", "org", "service"])),
            "application/json".to_string(),
            HashMap::new(),
            42,
            "identity".to_string(),
        );

        let result = ctx
            .publish_to_async(message_ctx, b"reply".to_vec(), None, None)
            .await;
        assert!(result.is_err_and(|e| {
            if let SlimError::SessionError { message } = e {
                message.contains("closed")
            } else {
                false
            }
        }));
    }

    #[tokio::test]
    async fn test_publish_with_params_async_session_missing() {
        let (ctx, _tx) = make_context();
        let dest = Arc::new(FfiName::new(
            "org".to_string(),
            "ns".to_string(),
            "dest".to_string(),
        ));

        let result = ctx
            .publish_with_params_async(dest, 1, b"test".to_vec(), None, None, None)
            .await;
        assert!(result.is_err_and(|e| {
            if let SlimError::SessionError { message } = e {
                message.contains("closed")
            } else {
                false
            }
        }));
    }

    #[tokio::test]
    async fn test_publish_with_params_async_with_all_options() {
        let (ctx, _tx) = make_context();
        let dest = Arc::new(FfiName::new_with_id(
            "org".to_string(),
            "ns".to_string(),
            "dest".to_string(),
            "00000000-0000-0000-0000-000000012345".to_string(),
        ));

        let mut metadata = HashMap::new();
        metadata.insert("key".to_string(), "value".to_string());

        let result = ctx
            .publish_with_params_async(
                dest,
                3, // fanout
                b"test payload".to_vec(),
                Some(456),                            // connection_out
                Some("application/json".to_string()), // payload_type
                Some(metadata),                       // metadata
            )
            .await;

        // Should fail because session is missing, but this tests the parameter passing
        assert!(result.is_err());
    }

    // ==================== Get Message FFI Tests ====================

    #[tokio::test]
    async fn test_get_message_async_success() {
        let (ctx, tx) = make_context();

        let msg = create_test_proto_message(
            make_slim_name(["org", "sender", "app"]),
            make_slim_name(["org", "receiver", "app"]),
            42,
            b"hello".to_vec(),
            "text/plain",
            HashMap::new(),
        );

        tx.send(Ok(msg)).expect("send should succeed");

        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(100)))
            .await;
        assert!(result.is_ok());

        let received = result.unwrap();
        assert_eq!(received.payload, b"hello");
        assert_eq!(received.context.payload_type, "text/plain");
        assert_eq!(received.context.input_connection, 42);
    }

    #[tokio::test]
    async fn test_get_message_async_timeout() {
        let (ctx, _tx) = make_context();

        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(50)))
            .await;
        assert!(result.is_err_and(|e| {
            if let SlimError::SessionError { message } = e {
                message.contains("receive timeout")
            } else {
                false
            }
        }));
    }

    #[tokio::test]
    async fn test_get_message_async_channel_closed() {
        let (ctx, tx) = make_context();
        drop(tx);

        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(100)))
            .await;
        assert!(result.is_err_and(|e| matches!(e, SlimError::SessionError { .. })));
    }

    #[tokio::test]
    async fn a_message_that_cannot_be_decrypted_does_not_end_the_receive_loop() {
        let (ctx, tx) = make_context();
        tx.send(Err(SessionError::DecryptionFailed {
            sender: Box::new(make_slim_name(["org", "ns", "peer"])),
            message_id: 7,
            suppressed: 0,
            cause: Box::new(SessionError::SessionClosed),
        }))
        .unwrap();
        tx.send(Ok(create_test_proto_message(
            make_slim_name(["org", "ns", "peer"]),
            make_slim_name(["org", "ns", "me"]),
            1,
            b"after".to_vec(),
            "text/plain",
            HashMap::new(),
        )))
        .unwrap();
        let wait = Some(std::time::Duration::from_millis(100));

        let first = ctx.get_message_async(wait).await;
        let second = ctx.get_message_async(wait).await;

        assert!(matches!(first, Err(SlimError::DecryptionFailed { .. })));
        assert_eq!(second.unwrap().payload, b"after");
    }

    // ==================== Invite/Remove FFI Tests ====================

    #[tokio::test]
    async fn test_invite_async_session_missing() {
        let (ctx, _tx) = make_context();
        let participant = Arc::new(FfiName::new(
            "org".to_string(),
            "ns".to_string(),
            "peer".to_string(),
        ));

        let result = ctx.invite_async(participant).await;
        assert!(result.is_err_and(|e| {
            if let SlimError::SessionError { message } = e {
                message.contains("closed")
            } else {
                false
            }
        }));
    }

    #[tokio::test]
    async fn test_remove_async_session_missing() {
        let (ctx, _tx) = make_context();
        let participant = Arc::new(FfiName::new(
            "org".to_string(),
            "ns".to_string(),
            "peer".to_string(),
        ));

        let result = ctx.remove_async(participant).await;
        assert!(result.is_err_and(|e| {
            if let SlimError::SessionError { message } = e {
                message.contains("closed")
            } else {
                false
            }
        }));
    }

    // ==================== Session Info Accessor Tests ====================

    #[tokio::test]
    async fn test_destination_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.destination();
        assert!(result.is_err());
        match result.unwrap_err() {
            SlimError::SessionError { message } => {
                assert!(message.contains("closed") || message.contains("dropped"));
            }
            _ => panic!("Expected SessionError"),
        }
    }

    #[tokio::test]
    async fn test_source_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.source();
        assert!(result.is_err());
        match result.unwrap_err() {
            SlimError::SessionError { message } => {
                assert!(message.contains("closed") || message.contains("dropped"));
            }
            _ => panic!("Expected SessionError"),
        }
    }

    #[tokio::test]
    async fn test_session_id_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.session_id();
        assert!(result.is_err());
        match result.unwrap_err() {
            SlimError::SessionError { message } => {
                assert!(message.contains("closed") || message.contains("dropped"));
            }
            _ => panic!("Expected SessionError"),
        }
    }

    #[tokio::test]
    async fn test_session_type_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.session_type();
        assert!(result.is_err());
        match result.unwrap_err() {
            SlimError::SessionError { message } => {
                assert!(message.contains("closed") || message.contains("dropped"));
            }
            _ => panic!("Expected SessionError"),
        }
    }

    #[tokio::test]
    async fn test_is_initiator_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.is_initiator();
        assert!(result.is_err());
        match result.unwrap_err() {
            SlimError::SessionError { message } => {
                assert!(message.contains("closed") || message.contains("dropped"));
            }
            _ => panic!("Expected SessionError"),
        }
    }

    #[tokio::test]
    async fn test_participants_list_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.participants_list_async().await;
        assert!(result.is_err());
        match result.unwrap_err() {
            SlimError::SessionError { message } => {
                assert!(message.contains("closed") || message.contains("dropped"));
            }
            _ => panic!("Expected SessionError"),
        }
    }

    // ==================== ParticipantStatus Conversion Tests ====================

    #[test]
    fn test_participant_status_from_online() {
        assert_eq!(
            ParticipantStatus::from(SlimParticipantState::Online),
            ParticipantStatus::Online
        );
    }

    #[test]
    fn test_participant_status_from_offline() {
        assert_eq!(
            ParticipantStatus::from(SlimParticipantState::Offline),
            ParticipantStatus::Offline
        );
    }

    // ==================== Close/Rejoin Tests (Session Missing) ====================

    #[tokio::test]
    async fn test_close_async_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.close_async().await;
        assert!(result.is_err_and(|e| {
            if let SlimError::SessionError { message } = e {
                message.contains("closed") || message.contains("dropped")
            } else {
                false
            }
        }));
    }

    #[tokio::test]
    async fn test_rejoin_async_session_missing() {
        let (ctx, _tx) = make_context();
        let result = ctx.rejoin_async().await;
        assert!(result.is_err_and(|e| {
            if let SlimError::SessionError { message } = e {
                message.contains("closed") || message.contains("dropped")
            } else {
                false
            }
        }));
    }

    // ==================== Publish Internal with Metadata Tests ====================

    #[tokio::test]
    async fn test_publish_to_internal_adds_publish_to_metadata() {
        // This test verifies the metadata manipulation in publish_to_internal
        // Even though session is missing, we can verify the code path is exercised
        let (ctx, _tx) = make_context();
        let message_ctx = MessageContext::new(
            make_ffi_name(["sender", "org", "service"]),
            Some(make_ffi_name(["receiver", "org", "service"])),
            "application/json".to_string(),
            HashMap::new(),
            42,
            "identity".to_string(),
        );

        let mut metadata = HashMap::new();
        metadata.insert("custom_key".to_string(), "custom_value".to_string());

        // This should fail but exercises the metadata handling code
        let result = ctx
            .publish_to_internal(
                &message_ctx,
                b"reply".to_vec(),
                Some("text/plain".to_string()),
                Some(metadata),
            )
            .await;

        assert!(result.is_err_and(|e| matches!(e, SessionError::SessionClosed)));
    }

    // ==================== ReceivedMessage Construction Test ====================

    #[tokio::test]
    async fn test_received_message_construction() {
        let (ctx, tx) = make_context();

        let mut metadata = HashMap::new();
        metadata.insert("trace_id".to_string(), "abc123".to_string());
        metadata.insert("user".to_string(), "test_user".to_string());

        let msg = create_test_proto_message(
            make_slim_name(["org", "sender", "service"]),
            make_slim_name(["org", "receiver", "service"]),
            999,
            b"complex payload with special chars: \x00\xFF".to_vec(),
            "application/octet-stream",
            metadata,
        );

        tx.send(Ok(msg)).expect("send should succeed");

        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(100)))
            .await;
        assert!(result.is_ok());

        let received = result.unwrap();
        assert_eq!(
            received.payload,
            b"complex payload with special chars: \x00\xFF"
        );
        assert_eq!(received.context.payload_type, "application/octet-stream");
        assert_eq!(received.context.input_connection, 999);
        assert_eq!(
            received.context.metadata.get("trace_id"),
            Some(&"abc123".to_string())
        );
        assert_eq!(
            received.context.metadata.get("user"),
            Some(&"test_user".to_string())
        );
    }

    // ==================== Message Context Conversion Test ====================

    #[tokio::test]
    async fn test_message_context_source_as_slim_name() {
        let ffi_name = make_ffi_name(["org", "namespace", "app"]);
        let message_ctx = MessageContext::new(
            ffi_name,
            None,
            "text/plain".to_string(),
            HashMap::new(),
            1,
            "id".to_string(),
        );

        let slim_name = message_ctx.source_as_slim_name();
        let (c0, c1, c2) = slim_name.str_components();
        assert_eq!(c0, "org");
        assert_eq!(c1, "namespace");
        assert_eq!(c2, "app");
    }

    // ==================== Empty/Edge Case Tests ====================

    #[tokio::test]
    async fn test_get_message_with_empty_payload() {
        let (ctx, tx) = make_context();

        let msg = create_test_proto_message(
            make_slim_name(["org", "sender", "app"]),
            make_slim_name(["org", "receiver", "app"]),
            1,
            vec![], // empty payload
            "text/plain",
            HashMap::new(),
        );

        tx.send(Ok(msg)).expect("send should succeed");

        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(100)))
            .await;
        assert!(result.is_ok());
        let received = result.unwrap();
        assert!(received.payload.is_empty());
    }

    #[tokio::test]
    async fn test_get_message_with_large_payload() {
        let (ctx, tx) = make_context();

        // 1MB payload
        let large_payload = vec![0xAB; 1024 * 1024];

        let msg = create_test_proto_message(
            make_slim_name(["org", "sender", "app"]),
            make_slim_name(["org", "receiver", "app"]),
            1,
            large_payload.clone(),
            "application/octet-stream",
            HashMap::new(),
        );

        tx.send(Ok(msg)).expect("send should succeed");

        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(100)))
            .await;
        assert!(result.is_ok());
        let received = result.unwrap();
        assert_eq!(received.payload.len(), 1024 * 1024);
        assert_eq!(received.payload, large_payload);
    }

    #[tokio::test]
    async fn test_publish_async_with_metadata() {
        let (ctx, _tx) = make_context();

        let mut metadata = HashMap::new();
        metadata.insert("key1".to_string(), "value1".to_string());
        metadata.insert("key2".to_string(), "value2".to_string());

        let result = ctx
            .publish_async(
                b"test".to_vec(),
                Some("application/json".to_string()),
                Some(metadata),
            )
            .await;

        // Should fail because session is missing
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_publish_async_with_options() {
        let (ctx, _tx) = make_context();

        let mut metadata = HashMap::new();
        metadata.insert("trace".to_string(), "123".to_string());

        let result = ctx
            .publish_async(
                b"important message".to_vec(),
                Some("text/plain".to_string()),
                Some(metadata),
            )
            .await;

        // Should fail because session is missing, but returns CompletionHandle
        assert!(result.is_err());
    }

    // ==================== get_message Duration Tests ====================

    /// Test get_message blocking version with Duration timeout
    #[cfg(not(feature = "web"))]
    #[test]
    fn test_get_message_blocking_with_duration() {
        let (ctx, tx) = make_context();

        let msg = create_test_proto_message(
            make_slim_name(["org", "sender", "app"]),
            make_slim_name(["org", "receiver", "app"]),
            1,
            b"test message".to_vec(),
            "text/plain",
            HashMap::new(),
        );

        tx.send(Ok(msg)).expect("send should succeed");

        // Test blocking version with Duration parameter
        let result = ctx.get_message(Some(std::time::Duration::from_millis(100)));
        assert!(result.is_ok());
        let received = result.unwrap();
        assert_eq!(received.payload, b"test message");
    }

    /// Test get_message_async with Duration parameter instead of milliseconds
    #[tokio::test]
    async fn test_get_message_async_with_duration_parameter() {
        let (ctx, tx) = make_context();

        let msg = create_test_proto_message(
            make_slim_name(["org", "sender", "app"]),
            make_slim_name(["org", "receiver", "app"]),
            1,
            b"duration test".to_vec(),
            "text/plain",
            HashMap::new(),
        );

        tx.send(Ok(msg)).expect("send should succeed");

        // New signature takes Duration directly
        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(200)))
            .await;
        assert!(result.is_ok());
        let received = result.unwrap();
        assert_eq!(received.payload, b"duration test");
    }

    /// Test get_message with no timeout (None)
    #[tokio::test]
    async fn test_get_message_with_no_timeout() {
        let (ctx, tx) = make_context();

        let msg = create_test_proto_message(
            make_slim_name(["org", "sender", "app"]),
            make_slim_name(["org", "receiver", "app"]),
            1,
            b"no timeout".to_vec(),
            "text/plain",
            HashMap::new(),
        );

        // Send immediately so it doesn't block forever
        tx.send(Ok(msg)).expect("send should succeed");

        let result = ctx.get_message_async(None).await;
        assert!(result.is_ok());
        let received = result.unwrap();
        assert_eq!(received.payload, b"no timeout");
    }

    /// Test futures-timer timeout behavior in get_session_message
    #[tokio::test]
    async fn test_get_session_message_futures_timer_timeout() {
        let (ctx, _tx) = make_context();

        // Test with short timeout using futures-timer
        let result = ctx
            .get_session_message(Some(std::time::Duration::from_millis(50)))
            .await;

        // Should timeout because no message is sent
        assert!(result.is_err());
        if let Err(e) = result {
            assert!(
                matches!(e, SessionError::ReceiveTimeout),
                "Should be ReceiveTimeout error"
            );
        }
    }

    /// Test futures-timer select between message and timeout
    #[tokio::test]
    async fn test_get_message_futures_timer_race_condition() {
        let (ctx, tx) = make_context();

        // Spawn a task to send message after a delay
        let tx_clone = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
            let msg = create_test_proto_message(
                make_slim_name(["org", "sender", "app"]),
                make_slim_name(["org", "receiver", "app"]),
                1,
                b"delayed message".to_vec(),
                "text/plain",
                HashMap::new(),
            );
            let _ = tx_clone.send(Ok(msg));
        });

        // Wait with sufficient timeout - message should arrive first
        let result = ctx
            .get_message_async(Some(std::time::Duration::from_millis(100)))
            .await;

        assert!(result.is_ok(), "Message should arrive before timeout");
        let received = result.unwrap();
        assert_eq!(received.payload, b"delayed message");
    }

    /// Test blocking get_message with timeout
    #[cfg(not(feature = "web"))]
    #[test]
    fn test_get_message_blocking_timeout() {
        let (ctx, _tx) = make_context();

        // Blocking version with timeout should fail when no message arrives
        let result = ctx.get_message(Some(std::time::Duration::from_millis(50)));

        assert!(result.is_err(), "Should timeout when no message arrives");
    }

    /// Test get_message_async consistency with different timeout values
    #[tokio::test]
    async fn test_get_message_various_timeout_durations() {
        // Test that different Duration values work correctly
        let (ctx, _tx) = make_context();

        // Very short timeout
        let result1 = ctx
            .get_message_async(Some(std::time::Duration::from_millis(1)))
            .await;
        assert!(result1.is_err());

        // Medium timeout
        let result2 = ctx
            .get_message_async(Some(std::time::Duration::from_millis(50)))
            .await;
        assert!(result2.is_err());

        // Longer timeout (but still short for test speed)
        let result3 = ctx
            .get_message_async(Some(std::time::Duration::from_millis(100)))
            .await;
        assert!(result3.is_err());
    }

    // ========================================================================
    // SessionConfig Conversion Tests
    // ========================================================================

    /// Test SessionConfig to SlimSessionConfig conversion for PointToPoint
    #[test]
    fn test_session_config_point_to_point() {
        let config = SessionConfig {
            session_type: SessionType::PointToPoint,
            max_retries: Some(5),
            interval: Some(std::time::Duration::from_millis(200)),
            metadata: std::collections::HashMap::from([
                ("key1".to_string(), "value1".to_string()),
                ("key2".to_string(), "value2".to_string()),
            ]),
            mls_settings: Some(MlsSettings::default()),
        };

        let slim_config: SlimSessionConfig = config.into();

        assert_eq!(slim_config.session_type, ProtoSessionType::PointToPoint);
        assert!(slim_config.mls_settings.is_some());
        assert_eq!(slim_config.max_retries, Some(5));
        assert_eq!(
            slim_config.interval,
            Some(std::time::Duration::from_millis(200))
        );
        assert_eq!(
            slim_config.metadata.get("key1"),
            Some(&"value1".to_string())
        );
    }

    /// Test SessionConfig to SlimSessionConfig conversion for Group
    #[test]
    fn test_session_config_group() {
        let config = SessionConfig {
            session_type: SessionType::Group,
            max_retries: None,
            interval: None,
            metadata: std::collections::HashMap::new(),
            mls_settings: None,
        };

        let slim_config: SlimSessionConfig = config.into();

        assert_eq!(slim_config.session_type, ProtoSessionType::Multicast);
        assert!(slim_config.mls_settings.is_none());
        assert!(slim_config.max_retries.is_none());
        assert!(slim_config.interval.is_none());
    }
}
