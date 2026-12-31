// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
// Standard library imports
use std::sync::Arc;
use std::time::Duration;

// Third-party crates
use display_error_chain::ErrorChainExt;
use slim_datapath::errors::ErrorPayload;
use slim_session::Direction;
use tokio::sync::mpsc;
use tracing::{Instrument, debug, error};

use slim_auth::traits::{TokenProvider, Verifier};
use slim_datapath::Status;
use slim_datapath::api::MessageType;
use slim_datapath::api::ProtoMessage as Message;
use slim_datapath::api::ProtoName;
use slim_datapath::message_processing::MessageProcessor;
use slim_datapath::messages::utils::SlimHeaderFlags;

use slim_session::{SessionConfig, session_controller::SessionController};

// Local crate
use crate::ServiceError;
use slim_session::SlimChannelSender;
use slim_session::notification::Notification;
use slim_session::subscription_manager::{SubscriptionManager, SubscriptionOps};

use slim_session::{SessionError, SessionLayer, context::SessionContext};

pub struct App<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// App name provided when creating the app
    app_name: ProtoName,

    /// Service ID for tracing
    service_id: String,

    /// Session layer that manages sessions
    session_layer: Arc<SessionLayer<P, V>>,

    /// Cancellation token for the app receiver loop
    cancel_token: tokio_util::sync::CancellationToken,

    /// Subscription manager for ACK-aware subscribe/unsubscribe operations
    subscription_manager: SubscriptionManager,

    /// Datapath handle used for explicit default-gateway selection.
    message_processor: MessageProcessor,
}

impl<P, V> std::fmt::Debug for App<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SessionPool")
    }
}

impl<P, V> Drop for App<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    fn drop(&mut self) {
        // cancel the app receiver loop
        self.cancel_token.cancel();
    }
}

/// Bootstrap an [`App`] from an existing [`MessageProcessor`].
///
/// Registers a local connection, wires the session layer, and starts the SLIM
/// receive loop. Browser clients connect over WebSocket; native clients use
/// [`Service::create_app_with_direction`] (native targets only).
#[allow(clippy::too_many_arguments)]
pub fn bootstrap_app_with_direction<P, V>(
    message_processor: &MessageProcessor,
    service_id: impl Into<String>,
    app_name: &ProtoName,
    identity_provider: P,
    identity_verifier: V,
    direction: Direction,
    persistence: Option<slim_persistence::PersistenceConfig>,
    enforce_pqc: bool,
    welcome_timeout: Duration,
) -> Result<
    (
        App<P, V>,
        mpsc::Receiver<Result<Notification, SessionError>>,
    ),
    ServiceError,
>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    let (conn_id, tx_slim, rx_slim) = message_processor.register_local_connection(false)?;
    let (tx_app, rx_app) = mpsc::channel(128);
    let app = App::new_with_direction_and_persistence(
        app_name,
        identity_provider,
        identity_verifier,
        conn_id,
        tx_slim,
        tx_app,
        direction,
        service_id.into(),
        persistence,
        enforce_pqc,
        welcome_timeout,
        message_processor.clone(),
    );
    app.process_messages(rx_slim);
    Ok((app, rx_app))
}

impl<P, V> App<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// Create new App instance
    #[allow(dead_code)]
    pub(crate) fn new(
        app_name: &ProtoName,
        identity_provider: P,
        identity_verifier: V,
        conn_id: u64,
        tx_slim: SlimChannelSender,
        tx_app: mpsc::Sender<Result<Notification, SessionError>>,
        service_id: String,
    ) -> Self {
        Self::new_with_direction(
            app_name,
            identity_provider,
            identity_verifier,
            conn_id,
            tx_slim,
            tx_app,
            Direction::Bidirectional,
            service_id,
            false,
            MessageProcessor::new(),
        )
    }

    /// Create new App instance with direction
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_direction(
        app_name: &ProtoName,
        identity_provider: P,
        identity_verifier: V,
        conn_id: u64,
        tx_slim: SlimChannelSender,
        tx_app: mpsc::Sender<Result<Notification, SessionError>>,
        direction: Direction,
        service_id: String,
        enforce_pqc: bool,
        message_processor: MessageProcessor,
    ) -> Self {
        Self::new_with_direction_and_persistence(
            app_name,
            identity_provider,
            identity_verifier,
            conn_id,
            tx_slim,
            tx_app,
            direction,
            service_id,
            None,
            enforce_pqc,
            slim_session::DEFAULT_WELCOME_TIMEOUT,
            message_processor,
        )
    }

    /// Create new App instance with direction and optional session persistence.
    ///
    /// When `persistence` is set, the app's sessions persist their MLS group and
    /// session state (encrypted at rest under the given directory), enabling
    /// [`Self::restore_sessions`] to bring them back after a restart.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_direction_and_persistence(
        app_name: &ProtoName,
        identity_provider: P,
        identity_verifier: V,
        conn_id: u64,
        tx_slim: SlimChannelSender,
        tx_app: mpsc::Sender<Result<Notification, SessionError>>,
        direction: Direction,
        service_id: String,
        persistence: Option<slim_persistence::PersistenceConfig>,
        enforce_pqc: bool,
        welcome_timeout: Duration,
        message_processor: MessageProcessor,
    ) -> Self {
        // Open the persistent store (if configured) and restore the app identity
        // through it BEFORE deriving the app id. The id is a hash of the identity
        // token, so deriving it from the fresh (pre-restore) identity would yield
        // a different id on every restart and diverge from the persisted session
        // source, breaking unicast delivery to the restored endpoint. Opening
        // here once also lets us hand the store handles straight to the layer,
        // avoiding a second open of the same database.
        let (identity_provider, group_storage, kv_store) =
            SessionLayer::<P, V>::open_persistent_store(
                app_name,
                identity_provider,
                persistence.as_ref(),
            );

        // Always generate the ID from identity token, ignoring any ID in the provided name
        let app_name_with_id = match identity_provider.get_id() {
            Ok(token_id) => app_name
                .clone()
                .with_id(slim_session::name_id::app_id(&token_id)),
            Err(e) => {
                // If we can't get the token ID, log a warning and use the name as-is
                tracing::warn!(
                    "Failed to get identity token ID: {}, using name without ID",
                    e
                );
                app_name.clone()
            }
        };

        // Create the session layer from the already-opened store handles.
        let service_id_clone = service_id.clone();
        let session_layer = Arc::new(
            SessionLayer::new_with_storage(
                app_name_with_id.clone(),
                identity_provider,
                identity_verifier,
                conn_id,
                tx_slim,
                tx_app,
                direction,
                service_id,
                group_storage,
                kv_store,
                enforce_pqc,
            )
            .with_welcome_timeout(welcome_timeout),
        );

        // Create a new cancellation token for the app receiver loop
        let cancel_token = tokio_util::sync::CancellationToken::new();

        let subscription_manager = session_layer.subscription_manager();

        Self {
            app_name: app_name_with_id,
            service_id: service_id_clone,
            session_layer,
            cancel_token,
            subscription_manager,
            message_processor,
        }
    }

    /// Pin an Edge connection as the default gateway for publishes with no route.
    pub fn set_default_gateway(&self, conn_id: u64) -> Result<(), ServiceError> {
        self.message_processor
            .set_default_gateway(conn_id)
            .map_err(ServiceError::from)
    }

    /// Remove the explicit default gateway pin.
    pub fn clear_default_gateway(&self) {
        self.message_processor.clear_default_gateway();
    }

    /// Create a new session with the given configuration
    pub async fn create_session(
        &self,
        session_config: SessionConfig,
        destination: ProtoName,
        id: Option<u32>,
    ) -> Result<(SessionContext, slim_session::CompletionHandle), SessionError> {
        self.session_layer
            .create_session(session_config, self.app_name.clone(), destination, id)
            .await
    }

    /// [`Self::create_session`] for a point-to-point session that admits its
    /// peer only if it is verified as `expected_subject` (its DID, for a
    /// `did:key` identity). See `SessionLayer::create_session_pinned`.
    pub async fn create_session_pinned(
        &self,
        session_config: SessionConfig,
        destination: ProtoName,
        expected_subject: impl Into<String>,
        id: Option<u32>,
    ) -> Result<(SessionContext, slim_session::CompletionHandle), SessionError> {
        self.session_layer
            .create_session_pinned(
                session_config,
                self.app_name.clone(),
                destination,
                expected_subject,
                id,
            )
            .await
    }

    /// Restore persisted sessions from disk (if persistence is enabled).
    ///
    /// Rebuilds each previously-persisted session — reloading its MLS group and
    /// roster and re-establishing routing over `conn_id` — without repeating the
    /// invite/welcome handshake, and returns the restored [`SessionContext`]s for
    /// the app to resume using. Empty when persistence is disabled.
    ///
    /// `conn_id` must be the live upstream connection to the node (e.g. from
    /// `Service::get_connection_id`), the same connection the app subscribes its
    /// names over — not the app's local connection.
    pub async fn restore_sessions(
        &self,
        conn_id: u64,
    ) -> Result<Vec<SessionContext>, SessionError> {
        self.session_layer.restore_sessions(conn_id).await
    }

    /// Delete a session and return a completion handle to await on
    #[allow(clippy::result_large_err)]
    pub fn delete_session(
        &self,
        session: &SessionController,
    ) -> Result<slim_session::CompletionHandle, SessionError> {
        self.session_layer.remove_session(session.id())
    }

    /// Look up a session by id in the layer pool, if still present. Returns
    /// `None` once the session has been closed/removed. Primarily for tests and
    /// introspection.
    pub fn get_session(&self, id: u32) -> Option<std::sync::Arc<SessionController>> {
        self.session_layer.get_session(id)
    }

    /// The MLS group ids currently held in the group store (for tests /
    /// introspection).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn stored_mls_group_ids(&self) -> Vec<Vec<u8>> {
        self.session_layer.stored_mls_group_ids()
    }

    /// Get the app name
    ///
    /// Returns a reference to the name that was provided when the App was created.
    /// This name is used for session management and message routing.
    pub fn app_name(&self) -> &ProtoName {
        &self.app_name
    }

    /// Send a message to SLIM with identity token attached.
    async fn send_message_without_context(&self, mut msg: Message) -> Result<(), ServiceError> {
        // These messages are not associated to a session yet.
        // Add the identity manually.
        let identity = self.session_layer.get_identity_token()?;
        msg.get_slim_header_mut().set_identity(identity);

        self.session_layer
            .tx_slim()
            .send(Ok(msg))
            .await
            .map_err(|e| {
                error!(error = %e.chain(), "error sending message");
                ServiceError::MessageSendingError(e.to_string())
            })
    }

    fn subscription_name(&self, name: &ProtoName) -> ProtoName {
        name.clone().with_id(self.session_layer.app_id())
    }

    /// Subscribe the app to receive messages for a name
    pub async fn subscribe(&self, name: &ProtoName, conn: Option<u64>) -> Result<(), ServiceError> {
        debug!(?name, ?conn, "subscribe");

        let name = self.subscription_name(name);

        let flags = if let Some(c) = conn {
            SlimHeaderFlags::default().with_forward_to(c)
        } else {
            SlimHeaderFlags::default()
        };

        let (ack_id, ack_rx) = self.subscription_manager.register_ack();
        let msg = Message::builder()
            .source(self.app_name.clone())
            .destination(name.clone())
            .flags(flags)
            .subscription_id(ack_id)
            .build_subscribe()
            .unwrap();

        if let Err(e) = self.send_message_without_context(msg).await {
            self.subscription_manager.cancel_ack(ack_id);
            return Err(e);
        }

        SubscriptionManager::await_ack(ack_rx)
            .await
            .map_err(ServiceError::SubscriptionError)?;

        // Register the subscription after ack confirms the forwarding table update.
        self.session_layer.add_app_name(name, ack_id);
        Ok(())
    }

    /// Unsubscribe the app
    pub async fn unsubscribe(
        &self,
        name: &ProtoName,
        conn: Option<u64>,
    ) -> Result<(), ServiceError> {
        debug!(?name, ?conn, "unsubscribe");

        let name = self.subscription_name(name);
        let subscription_id = self.session_layer.remove_app_name(&name);
        match subscription_id {
            Some(subscription_id) => {
                let flags = if let Some(c) = conn {
                    SlimHeaderFlags::default().with_forward_to(c)
                } else {
                    SlimHeaderFlags::default()
                };

                let ack_rx = self
                    .subscription_manager
                    .register_ack_with_id(subscription_id);
                let msg = Message::builder()
                    .source(self.app_name.clone())
                    .destination(name.clone())
                    .flags(flags)
                    .subscription_id(subscription_id)
                    .build_unsubscribe()
                    .unwrap();

                if let Err(e) = self.send_message_without_context(msg).await {
                    self.subscription_manager.cancel_ack(subscription_id);
                    return Err(e);
                }

                SubscriptionManager::await_ack(ack_rx)
                    .await
                    .map_err(ServiceError::UnsubscriptionError)?;
            }
            None => {
                tracing::warn!(%name, "no subscription_id found, skipping unsubscribe");
            }
        }
        Ok(())
    }

    /// Set a route towards another app.
    ///
    /// Waits for the datapath to ACK the route before returning, so once this
    /// resolves the forwarding table is guaranteed to be updated. Without the
    /// ACK the route install is asynchronous and a publish issued right after
    /// `set_route` can race ahead of it and be dropped at the node. The ACK is
    /// produced by the datapath for `recv_from` route subscriptions coming from
    /// a local connection (see `message_processing`). Mirrors [`Self::subscribe`].
    pub async fn set_route(&self, name: &ProtoName, conn: u64) -> Result<(), ServiceError> {
        debug!(%name, %conn, "set route");

        let (ack_id, ack_rx) = self.subscription_manager.register_ack();
        let msg = Message::builder()
            .source(self.app_name.clone())
            .destination(name.clone())
            .flags(SlimHeaderFlags::default().with_recv_from(conn))
            .subscription_id(ack_id)
            .build_subscribe()
            .unwrap();

        if let Err(e) = self.send_message_without_context(msg).await {
            self.subscription_manager.cancel_ack(ack_id);
            return Err(e);
        }

        SubscriptionManager::await_ack(ack_rx)
            .await
            .map_err(ServiceError::SubscriptionError)?;
        Ok(())
    }

    /// Remove a route towards another app
    pub async fn remove_route(&self, name: &ProtoName, conn: u64) -> Result<(), ServiceError> {
        debug!(%name, %conn, "remove route");

        let msg = Message::builder()
            .source(self.app_name.clone())
            .destination(name.clone())
            .flags(SlimHeaderFlags::default().with_recv_from(conn))
            .build_unsubscribe()
            .unwrap();

        self.send_message_without_context(msg).await
    }

    /// Close all sessions and return completion handles to await on
    pub fn clear_all_sessions(
        &self,
    ) -> HashMap<u32, Result<slim_session::CompletionHandle, SessionError>> {
        debug!(
            app = %self.app_name,
            "clearing all sessions",
        );
        self.session_layer.clear_all_sessions()
    }

    /// SLIM receiver loop
    pub(crate) fn process_messages(
        &self,
        mut rx: mpsc::Receiver<Result<Message, Status>>,
    ) -> tokio::task::JoinHandle<()> {
        let app_name = self.app_name.clone();
        let service_id = self.service_id.clone();
        let session_layer = self.session_layer.clone();
        let token_clone = self.cancel_token.clone();
        let subscription_manager = self.subscription_manager.clone();

        let loop_span = tracing::info_span!(
            parent: None,
            "process_messages",
            app = %app_name,
            service_id = %service_id,
        );

        slim_datapath::runtime::spawn(async move {
            debug!("starting message processing loop");

            // Initiate self-subscription via the subscription manager so the ACK
            // is tracked and resolved through the normal loop machinery.
            let (_init_sub_id, init_ack_rx) = subscription_manager
                .subscribe(&app_name, &app_name, None)
                .await
                .expect("error sending initial subscription");
            let mut init_ack_future = std::pin::pin!(init_ack_rx);
            let mut init_ack_done = false;

            loop {
                tokio::select! {
                    next = rx.recv() => {
                        match next {
                            None => {
                                error!(%app_name, "slim channel closed, stopping message processing loop");

                                // Send error to application
                                let tx_app = session_layer.tx_app();
                                if let Err(send_err) = tx_app.send(Err(SessionError::SlimChannelClosed)).await {
                                    // Channel closed, likely during shutdown - log but don't panic
                                    debug!("failed to send slim channel closed error to application: {:?}", send_err);
                                }

                                break;
                            }
                            Some(msg) => {
                                match msg {
                                    Ok(msg) => {
                                        debug!(?msg, "received message in service processing");

                                        // filter only the messages of type publish
                                        match msg.message_type.as_ref() {
                                            Some(MessageType::Publish(_)) => {},
                                            Some(MessageType::SubscriptionAck(ack)) => {
                                                subscription_manager.resolve_ack(ack);
                                                continue;
                                            }
                                            Some(MessageType::Subscribe(_))
                                            | Some(MessageType::Unsubscribe(_))
                                            | Some(MessageType::Link(_))
                                            | None => {
                                                continue;
                                            }
                                        }

                                        tracing::trace!(session_message_type = %msg.get_session_message_type().as_str_name(), id = msg.get_id(), "received message from SLIM");

                                        // Handle the message
                                        let res = session_layer
                                            .handle_message_from_slim(msg)
                                            .await;

                                        if let Err(e) = res {
                                            // Ignore errors due to subscription not found
                                            if let SessionError::SubscriptionNotFound(_) = e {
                                                debug!("session not found, ignoring message");
                                                continue;
                                            }
                                            error!(error = %e.chain(), "error handling message");
                                        }
                                    }
                                    Err(e) => {
                                        // Log the error
                                        debug!(error = %e.chain(), "received error from SLIM");

                                        let p = ErrorPayload::from_json_str(e.message());
                                        if let Some(payload) = p {
                                            let err = SessionError::SlimSendFailure{
                                                ctx: Box::new(payload),
                                            };

                                            let _ = session_layer.handle_error_from_slim(err).await;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    result = &mut init_ack_future, if !init_ack_done => {
                        init_ack_done = true;
                        match result {
                            Ok(Ok(())) => debug!(%app_name, "initial self-subscription confirmed"),
                            Ok(Err(e)) => error!(%app_name, error = %e, "initial self-subscription failed"),
                            Err(_) => error!(%app_name, "initial self-subscription ack channel closed"),
                        }
                    }
                    _ = token_clone.cancelled() => {
                        debug!("message processing loop cancelled");
                        break;
                    }
                }
            }
        }.instrument(loop_span))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    use crate::SubscriptionAckError;
    use slim_auth::shared_secret::SharedSecret;
    use slim_datapath::api::{
        CommandPayload, Participant, ParticipantSettings, ProtoMessage, ProtoSessionMessageType,
        ProtoSessionType,
    };
    use slim_datapath::messages::utils::SlimHeaderFlags;
    use slim_session::session_config::MlsSettings;
    use slim_testing::utils::TEST_VALID_SECRET;

    // ============================================================================
    // Test Helpers
    // ============================================================================

    /// Helper: Create a test service with a unique name
    fn create_test_service(test_name: &str) -> crate::service::Service {
        use crate::service::Service;
        use slim_config::component::id::{ID, Kind};

        let service_name = format!("test-service-{}", test_name);
        let id = ID::new_with_name(Kind::new("slim").unwrap(), &service_name).unwrap();
        Service::new(id)
    }

    /// Helper: Create a test app name
    fn create_test_name(suffix: &str) -> ProtoName {
        ProtoName::from_strings(["org", "ns", suffix])
    }

    /// Helper: Create a test app with SharedSecret auth
    async fn create_test_app(
        service: &crate::service::Service,
        name: &ProtoName,
        secret: &str,
    ) -> (
        App<SharedSecret, SharedSecret>,
        tokio::sync::mpsc::Receiver<Result<slim_session::notification::Notification, SessionError>>,
    ) {
        service
            .create_app(
                name,
                SharedSecret::new(secret, TEST_VALID_SECRET).unwrap(),
                SharedSecret::new(secret, TEST_VALID_SECRET).unwrap(),
            )
            .await
            .unwrap()
    }

    /// Helper: Create a session and wait for completion
    async fn create_and_complete_session(
        app: &App<SharedSecret, SharedSecret>,
        config: SessionConfig,
        destination: ProtoName,
    ) -> slim_session::context::SessionContext {
        let (session_ctx, completion_handle) =
            app.create_session(config, destination, None).await.unwrap();
        completion_handle.await.unwrap();
        session_ctx
    }

    /// Helper: Wait for a session notification
    async fn wait_for_session(
        notifications: &mut tokio::sync::mpsc::Receiver<
            Result<slim_session::notification::Notification, SessionError>,
        >,
    ) -> slim_session::context::SessionContext {
        match tokio::time::timeout(std::time::Duration::from_secs(2), notifications.recv())
            .await
            .expect("timeout waiting for session")
            .expect("channel closed")
            .expect("error receiving session")
        {
            slim_session::notification::Notification::NewSession(ctx) => ctx,
            _ => panic!("unexpected notification"),
        }
    }

    /// Helper: Receive a message from a session context
    async fn receive_message(ctx: &mut slim_session::context::SessionContext) -> ProtoMessage {
        tokio::time::timeout(std::time::Duration::from_secs(2), ctx.rx.recv())
            .await
            .expect("timeout waiting for message")
            .expect("channel closed")
            .expect("error receiving message")
    }

    fn create_isolated_test_app(
        suffix: &str,
    ) -> (
        App<SharedSecret, SharedSecret>,
        tokio::sync::mpsc::Receiver<Result<ProtoMessage, slim_datapath::Status>>,
    ) {
        let (tx_slim, rx_slim) = tokio::sync::mpsc::channel(16);
        let (tx_app, _rx_app) = tokio::sync::mpsc::channel(16);
        let name = create_test_name(&format!("isolated-{suffix}"));

        let app = App::new(
            &name,
            SharedSecret::new("isolated-provider", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("isolated-verifier", TEST_VALID_SECRET).unwrap(),
            0,
            tx_slim,
            tx_app,
            format!("test-service-{suffix}"),
        );

        (app, rx_slim)
    }

    async fn recv_outbound_message(
        rx_slim: &mut tokio::sync::mpsc::Receiver<Result<ProtoMessage, slim_datapath::Status>>,
    ) -> ProtoMessage {
        tokio::time::timeout(std::time::Duration::from_secs(1), rx_slim.recv())
            .await
            .expect("timeout waiting for outbound message")
            .expect("outbound channel closed")
            .expect("failed to send outbound message")
    }

    fn build_subscription_ack_message(
        ack_id: u64,
        success: bool,
        error_msg: Option<&str>,
    ) -> ProtoMessage {
        ProtoMessage::builder().build_subscription_ack(ack_id, success, error_msg.unwrap_or(""))
    }

    #[tokio::test]
    async fn test_handle_subscription_ack_message_uses_default_rejection_message() {
        let (app, mut rx_slim) = create_isolated_test_app("ack-default-rejection");
        let dst = create_test_name("ack-default-channel");

        let mut subscribe_fut = Box::pin(app.subscribe(&dst, None));
        let outbound = tokio::select! {
            res = &mut subscribe_fut => panic!("subscribe completed before ack handling: {:?}", res),
            msg = recv_outbound_message(&mut rx_slim) => msg,
        };

        let ack_id = outbound
            .get_subscription_id()
            .expect("missing ack id in outbound subscribe message");

        // Resolve with empty error — should produce the default rejection message
        let ack_msg = build_subscription_ack_message(ack_id, false, None);
        app.subscription_manager
            .resolve_ack(ack_msg.get_subscription_ack());

        let err = subscribe_fut.await.expect_err("subscribe should fail");
        match err {
            ServiceError::SubscriptionError(SubscriptionAckError::Rejected { message }) => {
                assert_eq!(message, "subscription ack failed");
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_subscribe_succeeds_when_ack_is_successful() {
        let (app, mut rx_slim) = create_isolated_test_app("subscribe-success");
        let dst = create_test_name("channel");

        let mut subscribe_fut = Box::pin(app.subscribe(&dst, None));
        let outbound = tokio::select! {
            res = &mut subscribe_fut => panic!("subscribe completed before ack handling: {:?}", res),
            msg = recv_outbound_message(&mut rx_slim) => msg,
        };

        assert_eq!(outbound.get_dst().id(), app.session_layer.app_id());
        let ack_id = outbound
            .get_subscription_id()
            .expect("missing ack id in outbound subscribe message");

        let ack_msg = build_subscription_ack_message(ack_id, true, None);
        app.subscription_manager
            .resolve_ack(ack_msg.get_subscription_ack());

        subscribe_fut.await.expect("subscribe should succeed");
    }

    #[tokio::test]
    async fn test_unsubscribe_uses_the_same_app_id_as_subscribe() {
        let (app, mut rx_slim) = create_isolated_test_app("unsubscribe-app-id");
        let dst = create_test_name("channel");
        app.session_layer.add_app_name(dst.clone(), 42);

        let mut unsubscribe_fut = Box::pin(app.unsubscribe(&dst, None));
        let outbound = tokio::select! {
            res = &mut unsubscribe_fut => panic!("unsubscribe completed before ack handling: {:?}", res),
            msg = recv_outbound_message(&mut rx_slim) => msg,
        };

        assert_eq!(outbound.get_dst().id(), app.session_layer.app_id());
        let ack_id = outbound
            .get_subscription_id()
            .expect("missing ack id in outbound unsubscribe message");
        let ack_msg = build_subscription_ack_message(ack_id, true, None);
        app.subscription_manager
            .resolve_ack(ack_msg.get_subscription_ack());
        unsubscribe_fut.await.expect("unsubscribe should succeed");
    }

    #[tokio::test]
    async fn test_subscribe_returns_rejected_ack_error() {
        let (app, mut rx_slim) = create_isolated_test_app("subscribe-rejected");
        let dst = create_test_name("channel");

        let mut subscribe_fut = Box::pin(app.subscribe(&dst, None));
        let outbound = tokio::select! {
            res = &mut subscribe_fut => panic!("subscribe completed before ack handling: {:?}", res),
            msg = recv_outbound_message(&mut rx_slim) => msg,
        };

        let ack_id = outbound
            .get_subscription_id()
            .expect("missing ack id in outbound subscribe message");

        let ack_msg =
            build_subscription_ack_message(ack_id, false, Some("forwarding update failed"));
        app.subscription_manager
            .resolve_ack(ack_msg.get_subscription_ack());

        let err = subscribe_fut.await.expect_err("subscribe should fail");
        match err {
            ServiceError::SubscriptionError(SubscriptionAckError::Rejected { message }) => {
                assert_eq!(message, "forwarding update failed");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_unsubscribe_returns_channel_closed_when_ack_sender_is_dropped() {
        let (app, mut rx_slim) = create_isolated_test_app("unsubscribe-channel-closed");
        let dst = create_test_name("channel");

        // Pre-populate the session layer's app_names so unsubscribe has an ID to use
        app.session_layer.add_app_name(dst.clone(), 42);

        let mut unsubscribe_fut = Box::pin(app.unsubscribe(&dst, None));
        let outbound = tokio::select! {
            res = &mut unsubscribe_fut => panic!("unsubscribe completed before ack handling: {:?}", res),
            msg = recv_outbound_message(&mut rx_slim) => msg,
        };

        let ack_id = outbound
            .get_subscription_id()
            .expect("missing ack id in outbound unsubscribe message");

        // Drop the sender by resolving with a closed-channel-simulating approach:
        // remove the pending entry to trigger ChannelClosed on the receiver side.
        {
            let mut pending = app.subscription_manager.pending_acks.lock();
            let sender = pending
                .remove(&ack_id)
                .expect("missing pending sender for ack id");
            drop(sender);
        }

        let err = unsubscribe_fut.await.expect_err("unsubscribe should fail");
        assert!(matches!(
            err,
            ServiceError::UnsubscriptionError(SubscriptionAckError::ChannelClosed)
        ));
    }

    #[tokio::test]
    async fn test_create_session() {
        let service = create_test_service("create-session");
        let name = create_test_name("type");
        let (app, _) = create_test_app(&service, &name, "a").await;

        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            initiator: true,
            max_retries: Some(2),
            interval: Some(std::time::Duration::from_millis(50)),
            mls_settings: None,
            metadata: HashMap::new(),
        };
        let dst = create_test_name("dst");

        // Session creation should succeed (context returned) but completion should fail
        let (_session, completion_handle) = app
            .create_session(config.clone(), dst.clone(), None)
            .await
            .unwrap();

        // Completion should fail since there's no peer to respond
        let result =
            tokio::time::timeout(std::time::Duration::from_millis(500), completion_handle).await;
        assert!(
            result.is_ok() && result.unwrap().is_err(),
            "Session completion should have failed due to no peer"
        );
    }

    #[tokio::test]
    async fn test_delete_session() {
        let service = create_test_service("delete-session");
        let name = create_test_name("type");
        let (app, _) = create_test_app(&service, &name, "a").await;

        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            initiator: true,
            interval: Some(std::time::Duration::from_millis(500)),
            max_retries: Some(5),
            mls_settings: None,
            metadata: HashMap::new(),
        };
        let dst = create_test_name("dst");
        let (res, completion_handle) = app.create_session(config, dst, None).await.unwrap();

        // The completion handle should fail, as the channel with SLIM is closed
        assert!(
            completion_handle.await.is_err(),
            "Session creation should have failed due to closed channel"
        );

        // Delete the session
        let handle = app
            .delete_session(&res.session().upgrade().unwrap())
            .expect("failed to delete session");

        // Completion handle should now complete
        handle.await.expect("error during session deletion");
    }

    #[tokio::test]
    async fn test_session_weak_after_delete() {
        let service = create_test_service("weak-after-delete");
        let name = create_test_name("type");
        let (app, _) = create_test_app(&service, &name, "a").await;

        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            initiator: true,
            mls_settings: None,
            max_retries: None,
            interval: None,
            metadata: HashMap::new(),
        };
        let dst = create_test_name("dst");
        let (session_ctx, _completion_error) = app
            .create_session(config, dst, Some(42))
            .await
            .expect("failed to create session");

        // Obtain a strong reference to delete it explicitly
        let strong = session_ctx
            .session_arc()
            .expect("expected session to be alive");
        assert_eq!(strong.id(), 42);

        // Delete the session from the app (removes it from the pool)
        let handler = app
            .delete_session(&strong)
            .expect("failed to delete session");

        // Drop the last strong reference
        drop(strong);

        // awiat for the session to be closed
        handler.await.expect("error while waiting for the handler");

        // After deletion and dropping strong refs, Weak should no longer upgrade
        assert!(
            session_ctx.session().upgrade().is_none(),
            "weak pointer should be invalid after deletion"
        );
    }

    #[tokio::test]
    async fn test_handle_message_from_slim() {
        let service = create_test_service("handle-message-from-slim");
        let source = create_test_name("source");
        let dest = create_test_name("dest");
        let (app, mut rx_app) = create_test_app(&service, &dest, "a").await;

        let identity = SharedSecret::new("a", TEST_VALID_SECRET).unwrap();

        // send join_request message to create the session
        let payload = CommandPayload::builder()
            .join_request(None, None, None, None, None)
            .as_content();

        let mut join_request = Message::builder()
            .source(source.clone())
            .destination(dest.clone())
            .identity("")
            .incoming_conn(0)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::JoinRequest)
            .session_id(1)
            .message_id(1)
            .payload(payload)
            .build_publish()
            .unwrap();

        // A join request that fails verification builds no session.
        app.session_layer
            .handle_message_from_slim(join_request.clone())
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(app.session_layer.pool_size(), 0);
        assert!(
            rx_app.try_recv().is_err(),
            "bad identity must not produce a NewSession notification"
        );

        // Set the right identity and sign the request
        join_request
            .get_slim_header_mut()
            .set_identity(identity.get_token().unwrap());
        slim_session::testing::sign_control_message(&mut join_request, &identity).unwrap();

        app.session_layer
            .handle_message_from_slim(join_request.clone())
            .await
            .unwrap();

        // The session is built off the receive loop.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while app.session_layer.pool_size() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the session must be built");

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            rx_app.try_recv().is_err(),
            "Should not receive notification yet"
        );

        // Send GroupWelcome message to complete the handshake
        let participants = vec![
            Participant::new(source.clone(), ParticipantSettings::bidirectional()),
            Participant::new(dest.clone(), ParticipantSettings::bidirectional()),
        ];
        let welcome_payload = CommandPayload::builder()
            .group_welcome(participants, None)
            .as_content();

        let welcome_message = Message::builder()
            .source(source.clone())
            .destination(dest.clone())
            .identity(identity.get_token().unwrap())
            .incoming_conn(0)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::GroupWelcome)
            .session_id(1)
            .message_id(2)
            .payload(welcome_payload)
            .build_publish()
            .unwrap();

        app.session_layer
            .handle_message_from_slim(welcome_message)
            .await
            .unwrap();

        // Now we should get the new session notification
        let mut session_ctx = wait_for_session(&mut rx_app).await;
        assert_eq!(session_ctx.session().upgrade().unwrap().id(), 1);

        let mut message = ProtoMessage::builder()
            .source(source.clone())
            .destination(create_test_name("type"))
            .identity(identity.get_token().unwrap())
            .flags(SlimHeaderFlags::default().with_incoming_conn(0))
            .application_payload("msg", vec![0x1, 0x2, 0x3, 0x4])
            .build_publish()
            .unwrap();

        // set the session id in the message
        let header = message.get_session_header_mut();
        header.session_id = 1;
        header.set_session_type(ProtoSessionType::PointToPoint);
        header.set_session_message_type(ProtoSessionMessageType::Msg);

        app.session_layer
            .handle_message_from_slim(message.clone())
            .await
            .unwrap();

        // Receive message from the session
        let msg = receive_message(&mut session_ctx).await;
        assert_eq!(msg, message);
        assert_eq!(msg.get_session_header().get_session_id(), 1);
    }

    #[tokio::test]
    async fn test_handle_message_from_app() {
        let service = create_test_service("handle-message-from-app");
        let dst = create_test_name("remote");
        let source = create_test_name("local");

        let (sender_app, _) = create_test_app(&service, &source, "a").await;
        let (receiver_app, mut receiver_notifications) = create_test_app(&service, &dst, "a").await;

        // Receiver subscribes to its own name to receive messages
        receiver_app.subscribe(&dst, None).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Create sender session
        let session_config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            initiator: true,
            max_retries: Some(5),
            interval: Some(std::time::Duration::from_millis(1000)),
            mls_settings: None,
            metadata: HashMap::new(),
        };

        let sender_session =
            create_and_complete_session(&sender_app, session_config, dst.clone()).await;
        let mut receiver_session = wait_for_session(&mut receiver_notifications).await;

        // Send a message from sender to receiver
        let test_data = vec![0x1, 0x2, 0x3, 0x4];
        let sender_arc = sender_session.session_arc().unwrap();
        let res = sender_arc
            .publish(&dst, test_data.clone(), None, None)
            .await;
        assert!(res.is_ok());

        // Verify receiver gets the message
        let msg = receive_message(&mut receiver_session).await;
        assert_eq!(msg.get_session_message_type(), ProtoSessionMessageType::Msg);
        let mut test_source = msg.get_source();
        test_source.reset_id();
        assert_eq!(test_source, source);
        let mut test_dst = msg.get_dst();
        test_dst.reset_id();
        assert_eq!(test_dst, dst);
        assert_eq!(
            msg.get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            test_data
        );
    }

    /// Test configuration for parameterized P2P session tests
    struct P2PTestConfig {
        test_name: &'static str,
        subscriber_suffix: &'static str,
        publisher_suffix: &'static str,
        subscription_names: Vec<&'static str>,
    }

    /// Test configuration for parameterized multicast session tests
    struct MulticastTestConfig {
        test_name: &'static str,
        moderator_suffix: &'static str,
        channel_suffix: &'static str,
        participant_suffixes: Vec<&'static str>,
    }

    /// Parameterized test template for point-to-point sessions with subscriptions.
    ///
    /// This test validates the following scenario:
    /// 1. Creates 2 apps from the same service (subscriber and publisher)
    /// 2. Subscriber app subscribes to the configured subscription names
    /// 3. Publisher app creates point-to-point sessions targeting each subscription name
    /// 4. Publisher sends messages through each session to initiate connections
    /// 5. Subscriber receives session notifications and verifies:
    ///    - Source name matches the publisher app name
    ///    - Destination name matches the publisher app name (from subscriber's perspective)
    ///    - Session type is PointToPoint
    ///    - Correct number of sessions (matching subscription count) are received
    async fn run_p2p_subscription_test(config: P2PTestConfig) {
        let service = create_test_service(config.test_name);

        let subscriber_name = ProtoName::from_strings(["org", "ns", config.subscriber_suffix]);
        let publisher_name = ProtoName::from_strings(["org", "ns", config.publisher_suffix]);

        let (subscriber_app, mut subscriber_notifications) =
            create_test_app(&service, &subscriber_name, "a").await;
        let (publisher_app, _publisher_notifications) =
            create_test_app(&service, &publisher_name, "a").await;

        // Generate subscription names based on configuration
        let subscription_names: Vec<ProtoName> = if config.subscription_names.len() == 1
            && config.subscription_names[0] == "subscriber"
        {
            // Special case: subscribe to the subscriber's own name
            vec![subscriber_app.app_name().clone()]
        } else {
            // Generate multiple subscription names
            config
                .subscription_names
                .iter()
                .map(|suffix| {
                    ProtoName::from_strings(["org", "ns", suffix])
                        .with_id(subscriber_app.app_name().id())
                })
                .collect()
        };

        // Subscribe to all names with the subscriber app
        for name in &subscription_names {
            subscriber_app.subscribe(name, None).await.unwrap();
        }

        // Give some time for subscriptions to be processed
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Create point-to-point sessions from publisher app to each subscription name
        let mut sessions = Vec::new();
        for name in &subscription_names {
            let session_config = SessionConfig {
                session_type: ProtoSessionType::PointToPoint,
                initiator: true,
                mls_settings: None,
                max_retries: None,
                interval: None,
                metadata: HashMap::new(),
            };

            let session_ctx =
                create_and_complete_session(&publisher_app, session_config, name.clone()).await;

            // Send a message through the session to initiate the connection
            let session_arc = session_ctx.session_arc().unwrap();
            let test_message = format!("hello {}", config.test_name).into_bytes();
            session_arc
                .publish(name, test_message, None, None)
                .await
                .unwrap();

            sessions.push(session_ctx);
        }

        // Give some time for messages to be processed
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Collect received session notifications from subscriber app
        let mut received_sessions = Vec::new();
        while let Ok(notification) = subscriber_notifications.try_recv() {
            match notification.unwrap() {
                slim_session::notification::Notification::NewSession(session_ctx) => {
                    received_sessions.push(session_ctx);
                }
                _ => continue,
            }
        }

        // Verify we received sessions for each subscription
        assert_eq!(received_sessions.len(), config.subscription_names.len());

        // Test that the received session source information matches the publisher
        let sub_names_set = subscription_names
            .iter()
            .collect::<std::collections::HashSet<_>>();
        for session_ctx in received_sessions {
            let session_arc = session_ctx.session_arc().unwrap();

            // Check that the source matches is in sub_names_set
            let src = session_arc.source();

            assert!(sub_names_set.contains(src));

            // Verify it's a point-to-point session
            assert_eq!(session_arc.session_type(), ProtoSessionType::PointToPoint);

            // Verify the destination is the publisher app (from subscriber's perspective)
            let dst = session_arc.dst();
            assert_eq!(dst, publisher_app.app_name());
        }

        // Verify we created sessions for each subscription
        assert_eq!(sessions.len(), config.subscription_names.len());
    }

    /// Test point-to-point sessions with multiple different subscription names
    #[tokio::test]
    async fn test_p2p_sessions_with_multiple_subscriptions() {
        let config = P2PTestConfig {
            test_name: "multiple-subs",
            subscriber_suffix: "subscriber",
            publisher_suffix: "publisher",
            subscription_names: vec!["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"],
        };

        run_p2p_subscription_test(config).await;
    }

    /// Test point-to-point sessions with the standard org/ns/subscriber name pattern
    #[tokio::test]
    async fn test_p2p_session_with_standard_subscriber_name() {
        let config = P2PTestConfig {
            test_name: "standard-name",
            subscriber_suffix: "subscriber",
            publisher_suffix: "publisher",
            subscription_names: vec!["subscriber"], // Special marker to use subscriber's own name
        };

        run_p2p_subscription_test(config).await;
    }

    /// Parameterized test template for multicast sessions with multiple participants.
    ///
    /// This test validates the following scenario:
    /// 1. Creates multiple apps from the same service (1 moderator + N participants)
    /// 2. Participants subscribe to the multicast channel name
    /// 3. Moderator creates a multicast session with the channel name
    /// 4. Moderator invites all participants to the multicast session
    /// 5. Moderator sends messages through the multicast session
    /// 6. Participants receive session notifications and verify:
    ///    - Source name matches the channel name (multicast sessions use channel as source)
    ///    - Destination name matches the channel name
    ///    - Session type is Multicast
    ///    - Correct number of sessions are received
    async fn run_multicast_test(config: MulticastTestConfig) {
        let service = create_test_service(config.test_name);

        // Create moderator app
        let moderator_name =
            ProtoName::from_strings(["org", "ns", config.moderator_suffix]).with_id(0);
        let (moderator_app, mut _moderator_notifications) =
            create_test_app(&service, &moderator_name, "a").await;

        // Create participant apps and collect their notification channels
        let mut participant_apps = Vec::new();
        let mut participant_notifications = Vec::new();
        let mut participant_names = Vec::new();

        for suffix in &config.participant_suffixes {
            let participant_name = ProtoName::from_strings(["org", "ns", suffix]).with_id(0);
            let (app, notifications) = create_test_app(&service, &participant_name, "a").await;

            participant_apps.push(app);
            participant_notifications.push(notifications);
            participant_names.push(participant_name);
        }

        // Create multicast channel name
        let channel_name = ProtoName::from_strings(["org", "ns", config.channel_suffix]);

        // Have all participants subscribe for their own name
        for app in &participant_apps {
            app.subscribe(app.app_name(), None).await.unwrap();
        }

        // Give some time for subscriptions to be processed
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Create multicast session from moderator
        let session_config = SessionConfig {
            session_type: ProtoSessionType::Multicast,
            max_retries: Some(5),
            interval: Some(std::time::Duration::from_millis(1000)),
            mls_settings: Some(MlsSettings::default()),
            initiator: true,
            metadata: HashMap::new(),
        };

        let session_ctx =
            create_and_complete_session(&moderator_app, session_config, channel_name.clone()).await;
        let session_arc = session_ctx.session_arc().unwrap();

        // Invite all participants to the multicast session
        for participant_name in &participant_names {
            let mut n = participant_name.clone();
            n.reset_id();
            session_arc.invite_participant(&n).await.unwrap();
        }

        // Send a test message through the multicast session
        let test_message = format!("multicast hello {}", config.test_name).into_bytes();
        session_arc
            .publish(&channel_name, test_message, None, None)
            .await
            .unwrap();

        // Wait for each participant to receive its session notification.
        let mut total_received_sessions = 0;

        for (i, mut notifications) in participant_notifications.into_iter().enumerate() {
            let received_session =
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    loop {
                        match notifications.recv().await {
                            Some(Ok(slim_session::notification::Notification::NewSession(
                                session_ctx,
                            ))) => return session_ctx,
                            Some(Ok(_)) => continue,
                            Some(Err(e)) => {
                                let err = e;
                                panic!("Participant {i} notification error: {err}")
                            }
                            None => panic!("Participant {i} notification channel closed"),
                        }
                    }
                })
                .await
                .unwrap_or_else(|_| {
                    panic!("timeout waiting for session notification for participant {i}")
                });

            let session_arc = received_session.session_arc().unwrap();

            // Verify it's a multicast session
            assert_eq!(session_arc.session_type(), ProtoSessionType::Multicast);

            // For multicast sessions, the destination is the channel name
            let dst = session_arc.dst();
            let expected_dst = channel_name.clone();
            assert!(dst.match_prefix(&expected_dst));
            assert!(
                dst.has_id(),
                "destination should have a derived ID, not NULL_COMPONENT"
            );

            total_received_sessions += 1;
        }

        // Verify total number of session notifications matches number of participants
        assert_eq!(total_received_sessions, config.participant_suffixes.len());
    }

    /// Test multicast sessions with many participants
    #[tokio::test]
    async fn test_multicast_session_with_many_participants() {
        let config = MulticastTestConfig {
            test_name: "many-participants",
            moderator_suffix: "leader",
            channel_suffix: "broadcast",
            //participant_suffixes: vec!["p1", "p2"],
            participant_suffixes: vec!["p1", "p2", "p3", "p4", "p5", "p6", "p7", "p8"],
        };

        run_multicast_test(config).await;
    }

    #[tokio::test]
    #[tracing_test::traced_test]
    async fn test_message_acknowledgment_e2e() {
        tracing::info!("SETUP: Creating service and apps");
        let service = create_test_service("ack-e2e");

        let sender_name = create_test_name("sender");
        let receiver_name = create_test_name("receiver");

        let (sender_app, _sender_notifications) =
            create_test_app(&service, &sender_name, "a").await;
        let (receiver_app, mut receiver_notifications) =
            create_test_app(&service, &receiver_name, "a").await;

        // Wait for subscription to be established
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        tracing::info!("SETUP: Creating sender and receiver sessions");
        let sender_session = create_and_complete_session(
            &sender_app,
            SessionConfig {
                session_type: slim_datapath::api::ProtoSessionType::PointToPoint,
                max_retries: Some(5),
                interval: Some(std::time::Duration::from_millis(1000)),
                mls_settings: Some(MlsSettings::default()),
                initiator: true,
                metadata: HashMap::new(),
            },
            receiver_name.clone(),
        )
        .await;

        let mut receiver_session = wait_for_session(&mut receiver_notifications).await;

        tracing::info!("SETUP: Sessions established successfully");

        tracing::info!("TEST 1: Successful message with acknowledgment");

        // Send message from sender to receiver and get ack receiver
        let message_data = b"Hello from sender!".to_vec();
        let ack_rx = sender_session
            .session()
            .upgrade()
            .unwrap()
            .publish(&receiver_name, message_data.clone(), None, None)
            .await
            .expect("failed to send message with ack");

        tracing::info!("Sender: Message sent, waiting for acknowledgment...");

        // Receiver should receive the message
        let received = receive_message(&mut receiver_session).await;

        tracing::info!("Receiver: Message received");
        assert_eq!(
            received
                .get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            message_data
        );

        // Wait for acknowledgment from network
        let ack_result = tokio::time::timeout(std::time::Duration::from_secs(2), ack_rx)
            .await
            .expect("timeout waiting for ack notification");

        tracing::info!("Sender: Acknowledgment received from network!");
        assert!(
            ack_result.is_ok(),
            "acknowledgment should succeed: {:?}",
            ack_result
        );

        tracing::info!("TEST 2: Multiple messages with acknowledgments");

        // Send multiple messages and verify all are acknowledged
        let mut ack_receivers = Vec::new();
        for i in 0..3 {
            let msg = format!("Message {}", i).into_bytes();
            let ack_rx = sender_session
                .session()
                .upgrade()
                .unwrap()
                .publish(&receiver_name, msg, None, None)
                .await
                .expect("failed to send message with ack");
            ack_receivers.push(ack_rx);

            // Receive at receiver
            let _received = receive_message(&mut receiver_session).await;
        }

        tracing::info!("Publisher: Sent 3 messages, waiting for all acknowledgments...");

        // Wait for all acknowledgments - they should all succeed
        assert!(
            futures::future::join_all(ack_receivers)
                .await
                .into_iter()
                .all(|r| r.is_ok())
        );

        tracing::info!("All acknowledgment tests passed!");

        // Cleanup
        sender_app
            .delete_session(sender_session.session().upgrade().unwrap().as_ref())
            .unwrap();
        receiver_app
            .delete_session(receiver_session.session().upgrade().unwrap().as_ref())
            .unwrap();
    }

    /// The app `org/ns/<suffix>` with its own shared-secret identity, and that
    /// identity's `sub`.
    async fn create_app_with_sub(
        service: &crate::service::Service,
        suffix: &str,
    ) -> (
        App<SharedSecret, SharedSecret>,
        tokio::sync::mpsc::Receiver<Result<slim_session::notification::Notification, SessionError>>,
        String,
    ) {
        let identity = SharedSecret::new(suffix, TEST_VALID_SECRET).unwrap();
        let sub = identity.get_id().unwrap();
        let (app, notifications) = service
            .create_app(&create_test_name(suffix), identity.clone(), identity)
            .await
            .unwrap();
        (app, notifications, sub)
    }

    fn mls_config(session_type: ProtoSessionType) -> SessionConfig {
        SessionConfig {
            session_type,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_millis(100)),
            mls_settings: Some(MlsSettings::default()),
            initiator: true,
            metadata: HashMap::new(),
        }
    }

    #[tokio::test]
    async fn a_pinned_p2p_session_admits_only_the_expected_peer() {
        let service = create_test_service("pinned-p2p");
        let (sender, _sender_events, _) = create_app_with_sub(&service, "sender").await;
        let (receiver, _receiver_events, receiver_sub) =
            create_app_with_sub(&service, "receiver").await;
        receiver
            .subscribe(&create_test_name("receiver"), None)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let (session, done) = sender
            .create_session_pinned(
                mls_config(ProtoSessionType::PointToPoint),
                receiver.app_name().clone(),
                receiver_sub.clone(),
                None,
            )
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), done)
            .await
            .expect("pinned session timed out")
            .expect("pinned session failed");
        let peer = session
            .session()
            .upgrade()
            .unwrap()
            .peer_identity()
            .expect("no verified peer");
        assert_eq!(peer.subject(), receiver_sub);

        let (_session, done) = sender
            .create_session_pinned(
                mls_config(ProtoSessionType::PointToPoint),
                receiver.app_name().clone(),
                "someone-else",
                None,
            )
            .await
            .unwrap();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), done)
            .await
            .expect("session pinned to another identity timed out");
        assert!(
            outcome.is_err(),
            "a session pinned to another identity was set up"
        );
    }

    #[tokio::test]
    async fn a_pinned_invite_admits_only_the_expected_member() {
        let service = create_test_service("pinned-group");
        let (moderator, _moderator_events, _) = create_app_with_sub(&service, "moderator").await;
        let (_member, mut member_events, member_sub) =
            create_app_with_sub(&service, "member").await;
        let (_other, _other_events, _) = create_app_with_sub(&service, "other").await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let group = create_and_complete_session(
            &moderator,
            mls_config(ProtoSessionType::Multicast),
            create_test_name("channel"),
        )
        .await;
        let controller = group.session().upgrade().unwrap();

        let invited = controller
            .invite_participant_pinned(&create_test_name("member"), member_sub.clone())
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), invited)
            .await
            .expect("pinned invite timed out")
            .expect("pinned invite failed");
        let _member_session = wait_for_session(&mut member_events).await;
        let identity = controller.participant_identity(&create_test_name("member"));
        assert_eq!(identity.map(|p| p.subject().to_string()), Some(member_sub));

        let refused = controller
            .invite_participant_pinned(&create_test_name("other"), "someone-else")
            .await
            .unwrap();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), refused)
            .await
            .expect("invite pinned to another identity timed out");
        assert!(
            outcome.is_err(),
            "a member pinned to another identity was admitted"
        );
        assert!(
            controller
                .participant_identity(&create_test_name("other"))
                .is_none()
        );
    }

    #[tokio::test]
    #[tracing_test::traced_test]
    async fn test_invite_participant_with_ack_e2e() {
        tracing::info!("SETUP: Creating service and apps");
        let service = create_test_service("invite-ack-e2e");

        let moderator_name = create_test_name("moderator");
        let participant1_name = create_test_name("participant1");
        let participant2_name = create_test_name("participant2");
        let channel_name = create_test_name("channel");

        let (moderator_app, _moderator_notifications) =
            create_test_app(&service, &moderator_name, "a").await;
        let (_participant1_app, mut participant1_notifications) =
            create_test_app(&service, &participant1_name, "a").await;
        let (_participant2_app, mut participant2_notifications) =
            create_test_app(&service, &participant2_name, "a").await;

        // Wait for subscriptions to be established
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        tracing::info!("SETUP: Creating moderator session");
        let moderator_session = create_and_complete_session(
            &moderator_app,
            SessionConfig {
                session_type: slim_datapath::api::ProtoSessionType::Multicast,
                max_retries: Some(5),
                interval: Some(std::time::Duration::from_millis(100)),
                mls_settings: None,
                initiator: true,
                metadata: HashMap::new(),
            },
            channel_name.clone(),
        )
        .await;

        let moderator_controller = moderator_session.session().upgrade().unwrap();

        tracing::info!("SETUP: Inviting participant1 (should succeed)");
        // Invite participant1 and wait for ack
        let invite_ack_rx1 = moderator_controller
            .invite_participant(&participant1_name)
            .await
            .expect("failed to invite participant1");

        // Wait for participant1 to receive session notification
        let _participant1_session = wait_for_session(&mut participant1_notifications).await;

        // Wait for invite ack to complete (after JoinReply)
        let invite_result1 =
            tokio::time::timeout(std::time::Duration::from_secs(3), invite_ack_rx1)
                .await
                .expect("timeout waiting for invite ack");

        assert!(
            invite_result1.is_ok(),
            "Expected invite to succeed, got: {:?}",
            invite_result1
        );
        tracing::info!("SETUP: Participant1 invited successfully");

        tracing::info!("SETUP: Inviting participant2 (should succeed)");
        // Invite participant2 and wait for ack
        let invite_ack_rx2 = moderator_controller
            .invite_participant(&participant2_name)
            .await
            .expect("failed to invite participant2");

        // Wait for participant2 to receive session notification
        let _participant2_session = wait_for_session(&mut participant2_notifications).await;

        // Wait for invite ack to complete (after JoinReply)
        let invite_result2 =
            tokio::time::timeout(std::time::Duration::from_secs(3), invite_ack_rx2)
                .await
                .expect("timeout waiting for invite ack");

        assert!(
            invite_result2.is_ok(),
            "Expected invite to succeed, got: {:?}",
            invite_result2
        );
        tracing::info!("SETUP: Participant2 invited successfully");

        // Verify both participants are successfully added (acks received)
        // The session is now active with both participants

        // TEST 1: Try to invite a non-existent participant
        tracing::info!("TEST 1: Invite non-existent participant");
        let nonexistent_participant = ProtoName::from_strings(["org", "ns", "ghost"]).with_id(0);

        let invite_ghost_rx = moderator_controller
            .invite_participant(&nonexistent_participant)
            .await
            .expect("failed to send invite to ghost");

        // This should fail since the participant doesn't exist
        // We do have a 3 sec timeout, but the invite should error out expire sooner (5 * 100ms)
        let ghost_result = tokio::time::timeout(std::time::Duration::from_secs(3), invite_ghost_rx)
            .await
            .expect("timeout waiting for ghost invite ack");

        assert!(
            ghost_result.is_err(),
            "Expected session error for non-existent participant, but got: {:?}",
            ghost_result
        );

        // Now try to remove an existing participant
        tracing::info!("TEST 2: Remove existing participant");

        let remove_result_rx = moderator_controller
            .remove_participant(&participant1_name)
            .await
            .expect("failed to send remove for participant1");

        let remove_result =
            tokio::time::timeout(std::time::Duration::from_secs(3), remove_result_rx)
                .await
                .expect("timeout waiting for remove ack");

        assert!(
            remove_result.is_ok(),
            "Expected remove to succeed, got: {:?}",
            remove_result
        );

        tracing::info!("TEST 3: Remove non-existent participant");
        let remove_nonexistent_rx = moderator_controller
            .remove_participant(&nonexistent_participant)
            .await
            .expect("failed to send remove for ghost");

        let remove_ghost_result =
            tokio::time::timeout(std::time::Duration::from_secs(3), remove_nonexistent_rx)
                .await
                .expect("timeout waiting for remove ack");

        assert!(
            remove_ghost_result.is_err(),
            "Expected remove to fail for non-existent participant, got: {:?}",
            remove_ghost_result
        );

        // NOTE: Remove tests are flaky in test environment and have been moved to separate test
        // The invite mechanism is verified above
        tracing::info!("All invite tests passed!");
    }

    /// E2E test to verify MLS encryption is working correctly
    /// Creates a "spy" as a raw local connection that intercepts messages
    /// Verifies that:
    /// 1. When MLS is ENABLED: messages are encrypted and spy cannot read plaintext
    /// 2. When MLS is DISABLED: messages are plaintext and spy can read them
    /// 3. Legitimate participants can always read messages (decrypt if needed)
    #[tokio::test]
    async fn test_mls_encryption_with_spy_enabled() {
        test_mls_with_spy(true).await;
    }

    #[tokio::test]
    async fn test_mls_encryption_with_spy_disabled() {
        test_mls_with_spy(false).await;
    }

    // Helper: Create a spy connection that intercepts raw messages
    async fn create_spy(
        service: &crate::service::Service,
        channel_name: &ProtoName,
    ) -> (
        tokio::sync::mpsc::Sender<Result<ProtoMessage, slim_datapath::Status>>,
        tokio::sync::mpsc::Receiver<Result<ProtoMessage, slim_datapath::Status>>,
    ) {
        let (spy_conn_id, spy_tx, spy_rx) = service
            .message_processor()
            .register_local_connection(false)
            .unwrap();

        let spy_subscribe_msg = ProtoMessage::builder()
            .source(ProtoName::from_strings(["org", "ns", "spy"]).with_id(0))
            .destination(channel_name.clone())
            .identity("")
            .incoming_conn(spy_conn_id)
            .build_subscribe()
            .unwrap();

        spy_tx
            .send(Ok::<_, slim_datapath::Status>(spy_subscribe_msg))
            .await
            .unwrap();

        (spy_tx, spy_rx)
    }

    // Helper: Receive next Msg type message from spy, skipping control messages
    async fn receive_spy_msg(
        spy_rx: &mut tokio::sync::mpsc::Receiver<Result<ProtoMessage, slim_datapath::Status>>,
    ) -> Vec<u8> {
        loop {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(2), spy_rx.recv())
                .await
                .expect("timeout waiting for spy message")
                .expect("spy channel closed")
                .expect("error receiving spy message");

            if msg.get_session_header().session_message_type() == ProtoSessionMessageType::Msg {
                return msg
                    .get_payload()
                    .unwrap()
                    .as_application_payload()
                    .unwrap()
                    .blob
                    .clone();
            } else {
                println!("Ignoring control message");
            }
        }
    }

    async fn test_mls_with_spy(mls_enabled: bool) {
        let service = create_test_service(&format!(
            "mls-spy-{}",
            if mls_enabled { "enabled" } else { "disabled" }
        ));

        let channel_name = create_test_name("secure-channel");
        let moderator_name = create_test_name("moderator");
        let participant_name = create_test_name("participant");

        let (moderator_app, _) = create_test_app(&service, &moderator_name, "moderator").await;
        let (participant_app, mut participant_notifications) =
            create_test_app(&service, &participant_name, "participant").await;

        let (_spy_tx, mut spy_rx) = create_spy(&service, &channel_name).await;

        participant_app
            .subscribe(&channel_name, None)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let session_ctx = create_and_complete_session(
            &moderator_app,
            SessionConfig {
                session_type: ProtoSessionType::Multicast,
                max_retries: Some(5),
                interval: Some(std::time::Duration::from_millis(1000)),
                mls_settings: if mls_enabled {
                    Some(MlsSettings::default())
                } else {
                    None
                },
                initiator: true,
                metadata: HashMap::new(),
            },
            channel_name.clone(),
        )
        .await;

        let session_arc = session_ctx.session_arc().unwrap();
        session_arc
            .invite_participant(&participant_name)
            .await
            .unwrap()
            .await
            .unwrap();

        let mut participant_ctx = wait_for_session(&mut participant_notifications).await;

        let msg1: &[u8] = if mls_enabled {
            b"Secret message - should be encrypted!"
        } else {
            b"Secret message - unencrypted!"
        };
        let _ = session_arc
            .publish(&channel_name, msg1.to_vec(), None, None)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        let received_msg = receive_message(&mut participant_ctx).await;
        assert_eq!(
            received_msg
                .get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            msg1
        );

        let spy_payload1 = receive_spy_msg(&mut spy_rx).await;

        if mls_enabled {
            assert_ne!(
                spy_payload1, msg1,
                "MLS ENABLED: Spy MUST NOT receive plaintext"
            );
            assert!(!spy_payload1.is_empty());
        } else {
            assert_eq!(
                spy_payload1, msg1,
                "MLS DISABLED: Spy MUST receive plaintext"
            );
        }

        let msg2 = b"Another secret message";
        let _ = session_arc
            .publish(&channel_name, msg2.to_vec(), None, None)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        let received_msg2 = receive_message(&mut participant_ctx).await;
        assert_eq!(
            received_msg2
                .get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            msg2
        );

        let spy_payload2 = receive_spy_msg(&mut spy_rx).await;

        if mls_enabled {
            assert_ne!(
                spy_payload2, msg2,
                "MLS ENABLED: Spy should still see encrypted data"
            );
        } else {
            assert_eq!(
                spy_payload2, msg2,
                "MLS DISABLED: Spy should still see plaintext"
            );
        }

        moderator_app
            .delete_session(session_ctx.session().upgrade().unwrap().as_ref())
            .unwrap();
        participant_app
            .delete_session(participant_ctx.session().upgrade().unwrap().as_ref())
            .unwrap();
    }
}
