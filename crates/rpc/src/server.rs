// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Server-side RPC handling implementation
//!
//! Provides a Server type for handling incoming RPC requests and dispatching
//! them to registered service implementations.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::future::join_all;

use futures::stream::Stream;

use display_error_chain::ErrorChainExt;
use futures::{FutureExt, StreamExt, stream};
use parking_lot::RwLock;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};

use slim_auth::auth_provider::{AuthProvider, AuthVerifier};
use slim_datapath::api::ProtoName as Name;
use slim_service::app::App as SlimApp;
use slim_session::errors::SessionError;
use slim_session::notification::Notification;

use super::{RPC_DIR_CANCEL, RPC_DIR_KEY, RPC_DIR_REQ};

use super::{
    Context, HandlerInfo, METHOD_KEY, RPC_ID_KEY, ReceivedMessage, RpcCode, RpcError, RpcSession,
    SERVICE_KEY,
    call_queue::{CallQueueTx, Pushed, call_queue},
    send_error_to,
    session_wrapper::{SessionRx, SessionTx, new_session},
    stream_types::StreamSource,
};

use super::{
    codec::{Decoder, Encoder},
    send_response_stream,
    stream_types::DecodedStream,
};

pub type Item = Vec<u8>;
pub type ResponseStream = BoxFuture<'static, Result<(), RpcError>>;

/// Handler function type for RPC methods (unary input)
pub type RpcHandler =
    Arc<dyn Fn(Item, Context, SessionTx, Name, Arc<str>) -> ResponseStream + Send + Sync>;

/// Handler function type for stream-input RPC methods
pub type StreamRpcHandler =
    Arc<dyn Fn(StreamSource, Context, SessionTx, Name, Arc<str>) -> ResponseStream + Send + Sync>;

/// Type of RPC handler
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerType {
    /// Unary request, unary response
    UnaryUnary,
    /// Unary request, streaming response
    UnaryStream,
    /// Streaming request, unary response
    StreamUnary,
    /// Streaming request, streaming response
    StreamStream,
}

/// Registry for RPC service methods (internal implementation detail)
#[derive(Clone)]
struct ServiceRegistry {
    /// Map of method paths to handlers (for unary-input methods)
    handlers: HashMap<String, RpcHandler>,
    /// Map of method paths to stream handlers (for stream-input methods)
    stream_handlers: HashMap<String, StreamRpcHandler>,
}

impl ServiceRegistry {
    /// Create a new service registry
    fn new() -> Self {
        Self {
            handlers: HashMap::new(),
            stream_handlers: HashMap::new(),
        }
    }

    /// Register a unary-unary handler
    fn register_unary_unary<F, Req, Res, Fut>(
        &mut self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(Req, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        let method_path = format!("{service_name}/{method_name}");
        let wrapper = Arc::new(
            move |bytes: Vec<u8>,
                  ctx: Context,
                  session_tx: SessionTx,
                  source: Name,
                  rpc_id: Arc<str>| {
                let fut = Req::decode(bytes).map(|req| handler(req, ctx));
                async move {
                    let encoded = fut?.await?.encode()?;
                    send_response_stream(
                        &session_tx,
                        stream::once(std::future::ready(Ok(encoded))),
                        &rpc_id,
                        &source,
                    )
                    .await
                }
                .boxed()
            },
        );

        self.handlers.insert(method_path, wrapper);
    }

    /// Register a unary-stream handler
    pub fn register_unary_stream<F, Req, Res, S, Fut>(
        &mut self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(Req, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<S, RpcError>> + Send + 'static,
        S: Stream<Item = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        let method_path = format!("{service_name}/{method_name}");
        let wrapper = Arc::new(
            move |bytes: Vec<u8>,
                  ctx: Context,
                  session_tx: SessionTx,
                  source: Name,
                  rpc_id: Arc<str>| {
                let fut = Req::decode(bytes).map(|req| handler(req, ctx));
                async move {
                    let response_stream = fut?.await?;
                    let byte_mapped = response_stream.map(|res| res.and_then(|r| r.encode()));
                    send_response_stream(&session_tx, byte_mapped, &rpc_id, &source).await
                }
                .boxed()
            },
        );

        self.handlers.insert(method_path, wrapper);
    }

    /// Register a stream-unary handler
    pub fn register_stream_unary<F, Req, Res, Fut>(
        &mut self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(DecodedStream<Req>, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        let method_path = format!("{service_name}/{method_name}");
        let wrapper = Arc::new(
            move |source: StreamSource,
                  ctx: Context,
                  session_tx: SessionTx,
                  target: Name,
                  rpc_id: Arc<str>| {
                let decode_fn: fn(Result<Vec<u8>, RpcError>) -> Result<Req, RpcError> =
                    |res| res.and_then(|bytes| Req::decode(bytes));
                let decoded: DecodedStream<Req> = source.into_raw_stream().map(decode_fn);
                let fut = handler(decoded, ctx);
                async move {
                    let encoded = fut.await?.encode()?;
                    send_response_stream(
                        &session_tx,
                        stream::once(std::future::ready(Ok(encoded))),
                        &rpc_id,
                        &target,
                    )
                    .await
                }
                .boxed()
            },
        );

        self.stream_handlers.insert(method_path, wrapper);
    }

    /// Register a stream-stream handler
    pub fn register_stream_stream<F, Req, Res, S, Fut>(
        &mut self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(DecodedStream<Req>, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<S, RpcError>> + Send + 'static,
        S: Stream<Item = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        let method_path = format!("{service_name}/{method_name}");
        let wrapper = Arc::new(
            move |source: StreamSource,
                  ctx: Context,
                  session_tx: SessionTx,
                  target: Name,
                  rpc_id: Arc<str>| {
                let decode_fn: fn(Result<Vec<u8>, RpcError>) -> Result<Req, RpcError> =
                    |res| res.and_then(|bytes| Req::decode(bytes));
                let decoded: DecodedStream<Req> = source.into_raw_stream().map(decode_fn);
                let fut = handler(decoded, ctx);
                async move {
                    let response_stream = fut.await?;
                    let byte_mapped = response_stream.map(|res| res.and_then(|r| r.encode()));
                    send_response_stream(&session_tx, byte_mapped, &rpc_id, &target).await
                }
                .boxed()
            },
        );

        self.stream_handlers.insert(method_path, wrapper);
    }

    /// Get handler info (either stream or unary) in one lookup
    fn get_handler_info(&self, method_path: &str) -> Option<HandlerInfo> {
        self.stream_handlers
            .get(method_path)
            .cloned()
            .map(HandlerInfo::Stream)
            .or_else(|| {
                self.handlers
                    .get(method_path)
                    .cloned()
                    .map(HandlerInfo::Unary)
            })
    }

    /// Get all registered method paths
    fn methods(&self) -> Vec<String> {
        let mut methods: Vec<String> = self.handlers.keys().cloned().collect();
        methods.extend(self.stream_handlers.keys().cloned());
        methods
    }
}

impl Default for ServiceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Enum to hold either an owned or shared notification receiver
enum NotificationReceiver {
    Owned(mpsc::Receiver<Result<Notification, SessionError>>),
    Shared(Arc<tokio::sync::RwLock<mpsc::Receiver<Result<Notification, SessionError>>>>),
}

/// Result handed back from the spawned `serve_handle` task: the notification
/// receiver (so the caller can keep consuming after shutdown) plus the run
/// outcome.
type ServeHandleResult = (NotificationReceiver, Result<(), RpcError>);

/// RPC Server
///
/// Handles incoming RPC requests by creating sessions and dispatching
/// to registered service handlers.
///
/// # Example
///
/// ```ignore
/// # use slim_bindings::{Server, Context, RpcError, Decoder, Encoder, App, Name};
/// # use std::sync::Arc;
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # use slim_bindings::{IdentityProviderConfig, IdentityVerifierConfig};
/// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
/// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
/// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
/// # let app = App::new(app_name, provider, verifier)?;
/// # let core_app = app.inner();
/// # let notification_rx = app.notification_receiver();
/// # #[derive(Default)]
/// # struct Request {}
/// # impl Decoder for Request {
/// #     fn decode(_buf: impl Into<Vec<u8>>) -> Result<Self, RpcError> { Ok(Request::default()) }
/// # }
/// # #[derive(Default)]
/// # struct Response {}
/// # impl Encoder for Response {
/// #     fn encode(self) -> Result<Vec<u8>, RpcError> { Ok(vec![]) }
/// # }
/// let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
/// let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
///
/// // Register handlers
/// server.register_unary_unary_internal(
///     "MyService",
///     "MyMethod",
///     |request: Request, _ctx: Context| async move {
///         Ok(Response::default())
///     }
/// );
/// # Ok(())
/// # }
/// ```
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct Server {
    /// The SLIM app instance
    app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
    /// Service registry containing all registered handlers
    registry: RwLock<ServiceRegistry>,
    /// Base service name
    base_name: Name,
    /// Optional connection ID for subscription propagation
    connection_id: Option<u64>,
    /// Notification receiver for incoming sessions (either owned or shared)
    notification_rx: parking_lot::Mutex<Option<NotificationReceiver>>,
    /// Drain signal for graceful shutdown
    drain_signal: RwLock<Option<drain::Signal>>,
    /// Drain watch for session handlers
    drain_watch: RwLock<Option<drain::Watch>>,
    /// Runtime handle for spawning tasks (resolved at construction)
    pub(crate) runtime: tokio::runtime::Handle,
}

/// Spawn a handler task for a new RPC call and, for stream-input handlers, register the mpsc
/// sender in `pending_streams` so that subsequent messages can be routed to the same task.
/// Returns the task's abort handle, so a cancel from the caller can stop it.
fn spawn_handler_task(
    handler_info: HandlerInfo,
    msg: ReceivedMessage,
    rpc_id: Arc<str>,
    method_path: String,
    session_tx: SessionTx,
    pending_streams: &mut HashMap<Arc<str>, CallQueueTx>,
    session_drain_watch: drain::Watch,
) -> AbortHandle {
    // For stream-input handlers, create the mpsc channel and register the sender
    // so that subsequent messages can be routed to the same handler task.
    // Only register if the first message is not already terminal; otherwise drop
    // stream_tx immediately so the handler's channel closes after the first message.
    let stream_rx = match &handler_info {
        HandlerInfo::Stream(_) => {
            let (stream_tx, stream_rx) = call_queue();
            if !msg.is_eos() {
                pending_streams.insert(rpc_id.clone(), stream_tx);
            }
            Some(stream_rx)
        }
        HandlerInfo::Unary(_) => None,
    };

    tokio::spawn(async move {
        let caller = msg.source.clone();
        let session = match stream_rx {
            Some(rx) => RpcSession::new_stream(&session_tx, rx, &method_path, msg),
            None => RpcSession::new_unary(&session_tx, &method_path, msg),
        };
        let handler_fut = async {
            match session.handle(handler_info, rpc_id.clone()).await {
                Ok(_) => None,
                Err(e) => {
                    tracing::error!(%method_path, error = %e, "Error in RPC handler");
                    Some(e)
                }
            }
        };
        let error = tokio::select! {
            err = handler_fut => err,
            _ = session_drain_watch.signaled() => {
                tracing::debug!(%method_path, %rpc_id, "Session closed, aborting handler");
                Some(RpcError::cancelled("Server shutting down"))
            }
        };
        if let Some(e) = error {
            let _ = send_error_to(&session_tx, &caller, e, &rpc_id).await;
        }
    })
    .abort_handle()
}

/// The calls a session's handler tasks are running, with who made each one.
#[derive(Default)]
struct RunningCalls {
    calls: HashMap<Arc<str>, (Name, AbortHandle)>,
}

impl RunningCalls {
    fn insert(&mut self, rpc_id: Arc<str>, caller: Name, task: AbortHandle) {
        self.calls.retain(|_, (_, task)| !task.is_finished());
        self.calls.insert(rpc_id, (caller, task));
    }

    /// Stop the call `rpc_id` if `sender` made it. In a group session every
    /// member sees the others' calls, so only the caller may cancel one.
    fn cancel(&mut self, rpc_id: &str, sender: &Name) -> bool {
        if !self
            .calls
            .get(rpc_id)
            .is_some_and(|(caller, _)| caller == sender)
        {
            return false;
        }
        if let Some((_, task)) = self.calls.remove(rpc_id) {
            task.abort();
        }
        true
    }
}

/// What the session yielded to the demultiplexer.
enum Incoming {
    Message(ReceivedMessage),
    /// A message was lost. The session is still open.
    Dropped,
    Closed,
}

async fn next_incoming(session_rx: &mut SessionRx) -> Incoming {
    match session_rx.get_message(None).await {
        Ok(m) => Incoming::Message(m),
        Err(SessionError::ParticipantDisconnected(name)) => {
            tracing::warn!(%name, "Participant disconnected, closing session");
            Incoming::Closed
        }
        Err(e @ SessionError::DecryptionFailed { suppressed, .. }) => {
            tracing::warn!(suppressed, error = %e.chain(), "Session demux: a message was dropped, the call it belonged to runs to its deadline");
            Incoming::Dropped
        }
        Err(e) => {
            tracing::debug!(error = %e, "Session closed by peer");
            Incoming::Closed
        }
    }
}

/// Per-session demultiplexer: routes incoming messages by `rpc-id` and dispatches each new
/// RPC call to a dedicated handler task.  Runs until the drain signal fires or the session
/// closes, then aborts any still-running handler tasks and cleans up the session.
async fn run_session_demux(
    session_tx: SessionTx,
    mut session_rx: SessionRx,
    registry: ServiceRegistry,
    app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
    drain_watch: drain::Watch,
) {
    // Map rpc_id → mpsc sender for live stream-input handlers.
    let mut pending_streams: HashMap<Arc<str>, CallQueueTx> = HashMap::new();
    // Running calls, so a cancel from a call's caller can stop it.
    let mut running = RunningCalls::default();

    // Per-session drain: signals all active handler tasks when the session closes.
    // drain().await serves as a barrier — it resolves once every task has dropped its Watch.
    let (session_drain_signal, session_drain_watch) = drain::channel();

    let mut drain_fut = std::pin::pin!(drain_watch.signaled());

    loop {
        let msg = tokio::select! {
            _ = &mut drain_fut => {
                tracing::info!("Session demux task: server shutdown");
                break;
            }
            incoming = next_incoming(&mut session_rx) => match incoming {
                Incoming::Message(m) => m,
                Incoming::Dropped => continue,
                Incoming::Closed => break,
            }
        };

        let Some(rpc_id_str) = msg.metadata.get(RPC_ID_KEY).filter(|s| !s.is_empty()) else {
            tracing::trace!("Skipping message with missing or empty rpc-id");
            continue;
        };

        if msg.metadata.get(RPC_DIR_KEY).map(String::as_str) == Some(RPC_DIR_CANCEL) {
            if running.cancel(rpc_id_str, &msg.source) {
                tracing::debug!(%rpc_id_str, "Call cancelled by its caller");
                pending_streams.remove(rpc_id_str.as_str());
            } else {
                tracing::debug!(%rpc_id_str, src = %msg.source, "Ignoring cancel for no call of this sender");
            }
            continue;
        }

        if let Some((rpc_id, tx)) = pending_streams.get_key_value(rpc_id_str.as_str()) {
            // Route client request messages (data or EOS) to the existing stream-input handler.
            //
            // All client-originated messages carry RPC_DIR_KEY="req".  Server responses
            // (data frames, EOSes, and error replies — including echoes of this server's own
            // responses in a GROUP session and responses from peer servers) do not carry
            // this key.  Drop anything that isn't tagged as a client request.
            if msg.metadata.get(RPC_DIR_KEY).map(String::as_str) != Some(RPC_DIR_REQ) {
                tracing::trace!(%rpc_id_str, src = %msg.source, "Skipping server response for active stream");
                continue;
            }
            // Copy what is needed from `rpc_id_str`, which borrows `msg.metadata`,
            // before `msg` moves into the queue.
            let rpc_id = rpc_id.clone();
            let is_terminal = msg.is_eos();
            // A handler that falls too far behind fails with RESOURCE_EXHAUSTED once
            // it has read what is queued. Waiting for it here would stall every
            // other call on the session, including cancels.
            let overflowed = matches!(tx.push(msg), Pushed::Overflowed);
            if overflowed {
                tracing::warn!(%rpc_id, "Handler fell too far behind its request stream");
            }
            if is_terminal || overflowed {
                pending_streams.remove(&rpc_id);
            }
            continue;
        }

        // No active stream for this rpc_id.
        // Drop server responses: every client-originated message — data frame or
        // EOS — carries RPC_DIR_KEY="req", so anything without it is a response
        // echoed back to us on a shared session.  (This used to key off
        // STATUS_CODE_KEY, which no longer holds now that response data frames
        // carry no status.)
        if msg.metadata.get(RPC_DIR_KEY).map(String::as_str) != Some(RPC_DIR_REQ) {
            tracing::trace!(src = %msg.source, "Skipping server response (no pending stream)");
            continue;
        }

        // New RPC call — create Arc now that we know we need it.
        let rpc_id: Arc<str> = Arc::from(rpc_id_str.as_str());

        let (Some(service), Some(method)) = (
            msg.metadata
                .get(SERVICE_KEY)
                .filter(|s| !s.is_empty())
                .map(|s| s.as_str()),
            msg.metadata
                .get(METHOD_KEY)
                .filter(|s| !s.is_empty())
                .map(|s| s.as_str()),
        ) else {
            tracing::trace!(%rpc_id, "Skipping message missing service or method key");
            continue;
        };

        let method_path = format!("{service}/{method}");

        tracing::debug!(%method_path, %rpc_id, "Dispatching new RPC call");

        let Some(handler_info) = registry.get_handler_info(&method_path) else {
            tracing::error!(%method_path, "No handler registered");
            let _ = send_error_to(
                &session_tx,
                &msg.source,
                RpcError::unimplemented(format!("Method not found: {method_path}")),
                &rpc_id,
            )
            .await;
            continue;
        };

        let caller = msg.source.clone();
        let task = spawn_handler_task(
            handler_info,
            msg,
            rpc_id.clone(),
            method_path,
            session_tx.clone(),
            &mut pending_streams,
            session_drain_watch.clone(),
        );
        running.insert(rpc_id, caller, task);
    }

    // Drop mpsc senders so stream-input handlers see channel close at their next recv.
    drop(pending_streams);
    // Drop watch otherwise next call to drain would also wait for this
    drop(session_drain_watch);
    // Fire the session drain and wait: resolves once every handler task drops its Watch,
    // so when each task completes
    session_drain_signal.drain().await;

    // Close session_tx. This might fail if session was already dropped by the channel endpoint
    let _ = tokio::time::timeout(Duration::from_secs(10), session_tx.close(app.as_ref())).await;
}

impl Server {
    /// Create a new RPC server
    ///
    /// # Arguments
    /// * `app` - The SLIM app to use for communication
    /// * `base_name` - The base name for this server (e.g., "org/namespace/app")
    /// * `notification_rx` - Receiver for session notifications
    ///
    /// # Example
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// # Ok(())
    /// # }
    /// ```
    /// Create a new RPC server on the ambient tokio runtime.
    ///
    /// This is the native public API. The `uniffi` build instead exposes the
    /// `#[uniffi::constructor] new`/`new_with_connection` below (which supply the
    /// bindings-owned runtime).
    #[cfg(not(feature = "uniffi"))]
    pub fn new(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        base_name: Name,
        notification_rx: mpsc::Receiver<Result<Notification, SessionError>>,
    ) -> Self {
        Self::construct_internal(
            app,
            base_name,
            None,
            NotificationReceiver::Owned(notification_rx),
            None,
        )
    }

    /// Create a new RPC server with optional connection ID
    ///
    /// # Arguments
    /// * `app` - The SLIM app to use for communication
    /// * `base_name` - The base name for this server (e.g., "org/namespace/app")
    /// * `connection_id` - Optional connection ID for subscription propagation to next SLIM node
    /// * `notification_rx` - Receiver for session notifications
    /// * `runtime` - Optional tokio runtime handle for spawning tasks
    pub fn new_with_connection_and_runtime(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        base_name: Name,
        connection_id: Option<u64>,
        notification_rx: mpsc::Receiver<Result<Notification, SessionError>>,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Self {
        Self::construct_internal(
            app,
            base_name,
            connection_id,
            NotificationReceiver::Owned(notification_rx),
            runtime,
        )
    }

    /// Create a new RPC server with shared notification receiver
    ///
    /// # Arguments
    /// * `app` - The SLIM app to use for communication
    /// * `base_name` - The base name for this server (e.g., "org/namespace/app")
    /// * `notification_rx` - Shared Arc to the notification receiver
    pub fn new_with_shared_rx(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        base_name: Name,
        notification_rx: Arc<
            tokio::sync::RwLock<mpsc::Receiver<Result<Notification, SessionError>>>,
        >,
    ) -> Self {
        Self::new_with_shared_rx_and_connection(app, base_name, None, notification_rx, None)
    }

    /// Create a new RPC server with shared notification receiver and connection ID
    ///
    /// # Arguments
    /// * `app` - The SLIM app to use for communication
    /// * `base_name` - The base name for this server (e.g., "org/namespace/app")
    /// * `connection_id` - Optional connection ID for subscription propagation to next SLIM node
    /// * `notification_rx` - Shared Arc to the notification receiver
    /// * `runtime` - Optional tokio runtime handle for spawning tasks
    pub fn new_with_shared_rx_and_connection(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        base_name: Name,
        connection_id: Option<u64>,
        notification_rx: Arc<
            tokio::sync::RwLock<mpsc::Receiver<Result<Notification, SessionError>>>,
        >,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Self {
        Self::construct_internal(
            app,
            base_name,
            connection_id,
            NotificationReceiver::Shared(notification_rx),
            runtime,
        )
    }

    /// Internal constructor - single point of truth for Server construction
    ///
    /// # Arguments
    /// * `app` - The SLIM app to use for communication
    /// * `base_name` - The base name for this server
    /// * `connection_id` - Optional connection ID for subscription propagation
    /// * `notification_rx` - Notification receiver (owned or shared)
    /// * `runtime` - Optional tokio runtime handle for spawning tasks
    fn construct_internal(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        base_name: Name,
        connection_id: Option<u64>,
        notification_rx: NotificationReceiver,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Self {
        let (drain_signal, drain_watch) = drain::channel();

        // Resolve runtime handle: use provided or try to get current
        let runtime = runtime.unwrap_or_else(|| {
            tokio::runtime::Handle::try_current()
                .expect("No tokio runtime found. Either provide a runtime handle or call from within a tokio runtime context")
        });

        Self {
            app,
            registry: RwLock::new(ServiceRegistry::new()),
            base_name,
            connection_id,
            notification_rx: parking_lot::Mutex::new(Some(notification_rx)),
            drain_signal: RwLock::new(Some(drain_signal)),
            drain_watch: RwLock::new(Some(drain_watch)),
            runtime,
        }
    }

    /// Register a unary-unary RPC handler
    ///
    /// Handles a single request and returns a single response.
    ///
    /// # Arguments
    /// * `service_name` - The name of the service
    /// * `method_name` - The name of the method
    /// * `handler` - An async function that takes a request and context, returns a response
    ///
    /// # Example
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, Context, RpcError, Decoder, Encoder, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// # let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// # let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// # #[derive(Default)]
    /// # struct Request { name: String }
    /// # impl Decoder for Request {
    /// #     fn decode(_buf: impl Into<Vec<u8>>) -> Result<Self, RpcError> { Ok(Request::default()) }
    /// # }
    /// # #[derive(Default)]
    /// # struct Response { greeting: String }
    /// # impl Encoder for Response {
    /// #     fn encode(self) -> Result<Vec<u8>, RpcError> { Ok(vec![]) }
    /// # }
    /// server.register_unary_unary_internal(
    ///     "GreeterService",
    ///     "SayHello",
    ///     |request: Request, _ctx: Context| async move {
    ///         Ok(Response {
    ///             greeting: format!("Hello, {}", request.name)
    ///         })
    ///     }
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub(crate) fn register_unary_unary_internal<F, Req, Res, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(Req, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.registry
            .write()
            .register_unary_unary(service_name, method_name, handler);
    }

    /// Register a unary-stream RPC handler
    ///
    /// Handles a single request and returns a stream of responses.
    ///
    /// # Arguments
    /// * `service_name` - The name of the service
    /// * `method_name` - The name of the method
    /// * `handler` - An async function that takes a request and returns a stream of responses
    ///
    /// # Example
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, Context, RpcError, Decoder, Encoder, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # use futures::stream;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// # let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// # let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// # #[derive(Default)]
    /// # struct Request { count: i32 }
    /// # impl Decoder for Request {
    /// #     fn decode(_buf: impl Into<Vec<u8>>) -> Result<Self, RpcError> { Ok(Request::default()) }
    /// # }
    /// # #[derive(Default)]
    /// # struct Response { value: i32 }
    /// # impl Encoder for Response {
    /// #     fn encode(self) -> Result<Vec<u8>, RpcError> { Ok(vec![]) }
    /// # }
    /// server.register_unary_stream_internal(
    ///     "NumberService",
    ///     "GenerateNumbers",
    ///     |request: Request, _ctx: Context| async move {
    ///         let numbers: Vec<Result<Response, RpcError>> = (0..request.count)
    ///             .map(|i| Ok(Response { value: i }))
    ///             .collect();
    ///         Ok(stream::iter(numbers))
    ///     }
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub(crate) fn register_unary_stream_internal<F, Req, Res, S, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(Req, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<S, RpcError>> + Send + 'static,
        S: Stream<Item = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.registry
            .write()
            .register_unary_stream(service_name, method_name, handler);
    }

    /// Register a stream-unary RPC handler
    ///
    /// Handles a stream of requests and returns a single response.
    ///
    /// # Arguments
    /// * `service_name` - The name of the service
    /// * `method_name` - The name of the method
    /// * `handler` - An async function that takes a request stream and returns a response
    ///
    /// # Example
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, Context, RpcError, Decoder, Encoder, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # use futures::StreamExt;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// # let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// # let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// # #[derive(Default)]
    /// # struct Request { value: i32 }
    /// # impl Decoder for Request {
    /// #     fn decode(_buf: impl Into<Vec<u8>>) -> Result<Self, RpcError> { Ok(Request::default()) }
    /// # }
    /// # #[derive(Default)]
    /// # struct Response { sum: i32 }
    /// # impl Encoder for Response {
    /// #     fn encode(self) -> Result<Vec<u8>, RpcError> { Ok(vec![]) }
    /// # }
    /// # use slim_bindings::DecodedStream;
    /// server.register_stream_unary_internal(
    ///     "AggregateService",
    ///     "SumNumbers",
    ///     |mut request_stream: DecodedStream<Request>, _ctx: Context| async move {
    ///         let mut sum = 0;
    ///         while let Some(result) = request_stream.next().await {
    ///             let request = result?;
    ///             sum += request.value;
    ///         }
    ///         Ok(Response { sum })
    ///     }
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub(crate) fn register_stream_unary_internal<F, Req, Res, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(DecodedStream<Req>, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.registry
            .write()
            .register_stream_unary(service_name, method_name, handler);
    }

    /// Register a stream-stream RPC handler
    ///
    /// Handles a stream of requests and returns a stream of responses.
    ///
    /// # Arguments
    /// * `service_name` - The name of the service
    /// * `method_name` - The name of the method
    /// * `handler` - An async function that takes a request stream and returns a response stream
    ///
    /// # Example
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, Context, RpcError, Decoder, Encoder, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # use futures::StreamExt;
    /// # use async_stream::stream;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// # let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// # let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// # #[derive(Default)]
    /// # struct Request { message: String }
    /// # impl Decoder for Request {
    /// #     fn decode(_buf: impl Into<Vec<u8>>) -> Result<Self, RpcError> { Ok(Request::default()) }
    /// # }
    /// # #[derive(Default)]
    /// # struct Response { reply: String }
    /// # impl Encoder for Response {
    /// #     fn encode(self) -> Result<Vec<u8>, RpcError> { Ok(vec![]) }
    /// # }
    /// # use slim_bindings::DecodedStream;
    /// server.register_stream_stream_internal(
    ///     "EchoService",
    ///     "Echo",
    ///     |mut request_stream: DecodedStream<Request>, _ctx: Context| async move {
    ///         let responses = stream! {
    ///             while let Some(result) = request_stream.next().await {
    ///                 match result {
    ///                     Ok(request) => {
    ///                         yield Ok(Response {
    ///                             reply: format!("Echo: {}", request.message)
    ///                         });
    ///                     }
    ///                     Err(e) => {
    ///                         yield Err(e);
    ///                         break;
    ///                     }
    ///                 }
    ///             }
    ///         };
    ///         Ok(responses)
    ///     }
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub(crate) fn register_stream_stream_internal<F, Req, Res, S, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(DecodedStream<Req>, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<S, RpcError>> + Send + 'static,
        S: Stream<Item = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.registry
            .write()
            .register_stream_stream(service_name, method_name, handler);
    }

    /// Get all registered method paths
    ///
    /// Returns a list of all registered service/method paths in the format "Service/Method".
    ///
    /// # Example
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// # let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// # let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// let methods = server.methods();
    /// for method in methods {
    ///     println!("Registered: {}", method);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn methods(&self) -> Vec<String> {
        self.registry.read().methods()
    }

    /// Start the server and listen for incoming RPC requests in a separate task
    ///
    /// This method spawns a background task that listens for incoming sessions and
    /// dispatches them to registered handlers. The service/method routing is determined
    /// by metadata in the session.
    ///
    /// The spawned task runs indefinitely until [`shutdown`](Self::shutdown) is called
    /// or an error occurs.
    ///
    /// # Returns
    ///
    /// Returns a `JoinHandle` for the spawned server task. The task result is `Result<(), RpcError>`.
    ///
    /// # Example
    ///
    /// This is a private internal method. Use the public `serve()` or `serve_async()` methods instead:
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// # let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// # let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// // Register handlers first...
    ///
    /// // For async contexts, use serve_async():
    /// // server.serve_async().await?;
    ///
    /// // For blocking contexts, use serve():
    /// // server.serve()?;
    /// # Ok(())
    /// # }
    /// ```
    fn serve_handle(&self) -> Result<JoinHandle<ServeHandleResult>, RpcError> {
        let notification = self
            .notification_rx
            .lock()
            .take()
            .ok_or(RpcError::internal("server already running"))?;

        let registry = self.registry.read().clone();
        let base_name = self.base_name.clone();
        let app = self.app.clone();
        let connection_id = self.connection_id;
        let drain_watch = self
            .drain_watch
            .read()
            .clone()
            .ok_or_else(|| RpcError::internal("drain_watch not available"))?;

        let ret = self.runtime.spawn(Server::serve_internal(
            notification,
            registry,
            connection_id,
            base_name,
            app,
            drain_watch,
        ));

        Ok(ret)
    }

    /// Internal server loop implementation
    ///
    /// This method contains the actual server loop logic and is called by [`serve`](Self::serve)
    /// in a spawned task.
    async fn serve_internal(
        mut rx: NotificationReceiver,
        registry: ServiceRegistry,
        connection_id: Option<u64>,
        base_name: Name,
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        drain_watch: drain::Watch,
    ) -> (NotificationReceiver, Result<(), RpcError>) {
        tracing::info!(
            %base_name,
            "SlimRPC server starting"
        );

        // Subscribe to the base name so that the SLIM network routes incoming
        // sessions to this server.
        tracing::info!(%base_name, "Subscribing");
        if let Err(e) = app.subscribe(&base_name, connection_id).await {
            let status = RpcError::internal(format!("Failed to subscribe to {base_name}: {e}"));
            return (rx, Err(status));
        }

        // Save spawned tasks
        let mut tasks = vec![];

        // Pin the drain watch for use in select (clone to avoid moving)
        let mut drain_signaled = std::pin::pin!(drain_watch.clone().signaled());

        // Main server loop - listen for sessions
        loop {
            tokio::select! {
                // Handle shutdown signal via drain
                _ = &mut drain_signaled => {
                    tracing::info!("Server received drain signal, waiting for {} tasks to complete", tasks.len());
                    break;
                }
                // Handle incoming sessions
                session_result = Server::listen_for_session(&mut rx) => {
                    tracing::debug!("Received session notification");

                    let session_ctx = match session_result {
                        Ok(ctx) => ctx,
                        Err(e) => {
                            tracing::error!("Error receiving session: {}", e);
                            return (rx, Err(e));
                        }
                    };

                    tracing::debug!("Received new session — starting per-session demux task");

                    let (session_tx, session_rx) = new_session(session_ctx);
                    tasks.push(tokio::spawn(run_session_demux(
                        session_tx,
                        session_rx,
                        registry.clone(),
                        app.clone(),
                        drain_watch.clone(),
                    )));
                }
            }
        }

        // Wait for all tasks to finish
        tracing::debug!("Waiting for {} session tasks to complete", tasks.len());
        let results = join_all(tasks).await;

        // Log any panicked tasks
        let mut panicked_count = 0;
        for (idx, result) in results.iter().enumerate() {
            if let Err(e) = result {
                tracing::error!(task_index = idx, error = %e, "Session task panicked");
                panicked_count += 1;
            }
        }

        if panicked_count > 0 {
            tracing::warn!("{} session tasks panicked during shutdown", panicked_count);
        } else {
            tracing::info!("All session tasks completed successfully");
        }

        (rx, Ok(()))
    }

    /// Shutdown the server gracefully
    ///
    /// This signals all active session handlers to terminate and waits for them to drain.
    /// After shutdown completes, the server can be restarted by calling [`serve`](Self::serve) again.
    ///
    /// # Example
    ///
    /// ```ignore
    /// # use slim_bindings::{Server, App, Name, IdentityProviderConfig, IdentityVerifierConfig};
    /// # use std::sync::Arc;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let app_name = Arc::new(Name::new("test".to_string(), "app".to_string(), "v1".to_string()));
    /// # let provider = IdentityProviderConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let verifier = IdentityVerifierConfig::SharedSecret { id: "test".to_string(), data: "secret".to_string() };
    /// # let app = App::new(app_name, provider, verifier)?;
    /// # let core_app = app.inner();
    /// # let notification_rx = app.notification_receiver();
    /// # let base_name = Name::new("org".to_string(), "namespace".to_string(), "service".to_string());
    /// # let server = Server::new_with_shared_rx_and_connection(core_app, base_name.as_slim_name(), None, notification_rx, None);
    /// // In another task or signal handler:
    /// # slim_bindings::get_runtime().block_on(async {
    /// server.shutdown_async().await;
    /// # });
    /// # Ok(())
    /// # }
    /// ```
    pub(crate) async fn shutdown_internal(&self) {
        tracing::info!("Shutting down SlimRPC server");

        // Take the drain signal and watch
        let drain_signal = self.drain_signal.write().take();
        let drain_watch = self.drain_watch.write().take();

        // Drop the watch to complete the drain
        drop(drain_watch);

        // Signal all session handlers to terminate
        if let Some(signal) = drain_signal {
            signal.drain().await;
        }

        // Recreate drain signal and watch so the server can be restarted
        let (new_signal, new_watch) = drain::channel();
        *self.drain_signal.write() = Some(new_signal);
        *self.drain_watch.write() = Some(new_watch);

        tracing::debug!("Server shutdown complete, ready to restart");
    }

    /// Listen for an incoming session from the notification receiver
    async fn listen_for_session(
        notification_rx: &mut NotificationReceiver,
    ) -> Result<slim_session::context::SessionContext, RpcError> {
        tracing::debug!("Waiting for incoming session notification");
        let notification_opt = match notification_rx {
            NotificationReceiver::Owned(rx) => rx.recv().await,
            NotificationReceiver::Shared(rx_arc) => {
                // For shared receiver, put it back immediately and work with the Arc
                tracing::debug!("Acquiring shared notification receiver");

                // Now lock and receive from the shared receiver
                let mut rx = rx_arc.write().await;
                tracing::debug!("Receiving from shared notification receiver");
                rx.recv().await
            }
        };

        if notification_opt.is_none() {
            return Err(RpcError::internal("notification channel closed"));
        }

        let notification = notification_opt
            .unwrap()
            .map_err(|e| RpcError::internal(format!("Session error: {e}")))?;

        match notification {
            Notification::NewSession(session_ctx) => Ok(session_ctx),
            _ => Err(RpcError::internal("Unexpected notification type")),
        }
    }
}

// UniFFI constructors taking the `agntcy-slim-bindings` `App`/`Name` wrappers.
// The UniFFI Server constructors live in `crate::ffi`.

// Native registration API — generic over handler closures. This is the public
// API for native Rust applications. The `uniffi` build instead exposes the
// `Arc<dyn *Handler>` trait-object methods below.
#[cfg(not(feature = "uniffi"))]
impl Server {
    /// Register a unary-to-unary RPC handler.
    pub fn register_unary_unary<F, Req, Res, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(Req, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.register_unary_unary_internal(service_name, method_name, handler)
    }

    /// Register a unary-to-stream RPC handler.
    pub fn register_unary_stream<F, Req, Res, S, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(Req, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<S, RpcError>> + Send + 'static,
        S: Stream<Item = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.register_unary_stream_internal(service_name, method_name, handler)
    }

    /// Register a stream-to-unary RPC handler.
    pub fn register_stream_unary<F, Req, Res, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(DecodedStream<Req>, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.register_stream_unary_internal(service_name, method_name, handler)
    }

    /// Register a stream-to-stream RPC handler.
    pub fn register_stream_stream<F, Req, Res, S, Fut>(
        &self,
        service_name: &str,
        method_name: &str,
        handler: F,
    ) where
        F: Fn(DecodedStream<Req>, Context) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<S, RpcError>> + Send + 'static,
        S: Stream<Item = Result<Res, RpcError>> + Send + 'static,
        Req: Decoder + Send + 'static,
        Res: Encoder + Send + 'static,
    {
        self.register_stream_stream_internal(service_name, method_name, handler)
    }
}

// UniFFI-compatible methods for foreign language bindings.
//
// The `register_*` trait-object (`Arc<dyn *Handler>`) methods here are the FFI
// callback API and are individually gated on `uniffi` (the native generic
// registration API lives in the `#[cfg(not(feature = "uniffi"))]` block above).
// The remaining methods (serve/shutdown/…) are shared.
// Native async serve/shutdown API. The blocking and FFI (`*_async`) variants
// live in `crate::ffi`.
impl Server {
    /// Serve RPC requests until the server is shut down.
    ///
    /// Listens for incoming RPC calls and dispatches them to registered handlers.
    /// Native Rust applications await this directly.
    pub async fn serve(&self) -> Result<(), RpcError> {
        let handle = self.serve_handle()?;

        // Wait for the server task to complete and restore the NotificationReceiver
        let (notification_rx, result) = handle
            .await
            .map_err(|e| RpcError::new(RpcCode::Internal, format!("Server task panicked: {e}")))?;

        // Restore the NotificationReceiver back to the server
        *self.notification_rx.lock() = Some(notification_rx);

        // Return the result from the server task
        result.map_err(|e| RpcError::new(RpcCode::Internal, e.to_string()))
    }

    /// Shut down the server gracefully.
    ///
    /// Signals the server to stop accepting new requests and waits for in-flight
    /// requests to complete.
    pub async fn shutdown(&self) {
        self.shutdown_internal().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> Name {
        Name::from_strings(["org", "ns", "client"]).with_id(1)
    }

    #[tokio::test]
    async fn a_message_that_cannot_be_decrypted_does_not_end_the_session() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut session_rx = SessionRx::from_receiver(rx);
        tx.send(Err(SessionError::DecryptionFailed {
            sender: Box::new(peer()),
            message_id: 1,
            suppressed: 0,
            cause: Box::new(SessionError::SessionClosed),
        }))
        .unwrap();
        tx.send(Ok(slim_datapath::api::ProtoMessage::builder()
            .source(peer())
            .destination(Name::from_strings(["org", "ns", "server"]))
            .application_payload("text", b"next".to_vec())
            .build_publish()
            .unwrap()))
            .unwrap();

        assert!(matches!(
            next_incoming(&mut session_rx).await,
            Incoming::Dropped
        ));
        assert!(matches!(
            next_incoming(&mut session_rx).await,
            Incoming::Message(_)
        ));
    }

    #[tokio::test]
    async fn the_session_demux_runs_on_after_a_dropped_message() {
        use slim_auth::shared_secret::SharedSecret;
        use slim_config::component::id::{ID, Kind};
        use slim_datapath::api::ProtoSessionType;
        use slim_service::service::Service;
        use slim_session::context::SessionContext;
        use slim_session::session_config::SessionConfig;

        const SECRET: &str = "test-shared-secret-value-0123456789abcdef";
        let id = ID::new_with_name(Kind::new("slim").unwrap(), "demux-dropped").unwrap();
        let service = Service::new(id);
        let mut apps = Vec::new();
        for leaf in ["server", "client"] {
            let secret = SharedSecret::new(leaf, SECRET).unwrap();
            let (app, notifications) = service
                .create_app(
                    &Name::from_strings(["org", "ns", leaf]),
                    AuthProvider::shared_secret(secret.clone()),
                    AuthVerifier::shared_secret(secret),
                )
                .await
                .unwrap();
            apps.push((Arc::new(app), notifications));
        }
        let (client, _client_notifications) = apps.pop().unwrap();
        let (server, mut notifications) = apps.pop().unwrap();
        let server_name = server.app_name().clone();
        server.subscribe(&server_name, None).await.unwrap();

        let (_client_session, established) = client
            .create_session(
                SessionConfig {
                    session_type: ProtoSessionType::PointToPoint,
                    initiator: true,
                    ..Default::default()
                },
                server_name,
                None,
            )
            .await
            .unwrap();
        let (established, notification) = tokio::join!(established, notifications.recv());
        established.unwrap();
        let Some(Ok(Notification::NewSession(session))) = notification else {
            panic!("expected the server to be offered the session");
        };

        let (session_weak, _session_rx) = session.into_parts();
        let (inject, rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_tx, session_rx) = new_session(SessionContext {
            session: session_weak,
            rx,
        });
        let (_signal, watch) = drain::channel();
        let mut demux = tokio::spawn(run_session_demux(
            session_tx,
            session_rx,
            ServiceRegistry::new(),
            server.clone(),
            watch,
        ));

        inject
            .send(Err(SessionError::DecryptionFailed {
                sender: Box::new(peer()),
                message_id: 1,
                suppressed: 0,
                cause: Box::new(SessionError::SessionClosed),
            }))
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), &mut demux)
                .await
                .is_err(),
            "the session demux ended on a dropped message"
        );

        drop(inject);
        tokio::time::timeout(Duration::from_secs(15), demux)
            .await
            .expect("the demux ends when the session channel closes")
            .unwrap();
        service.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn another_session_error_ends_the_session() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut session_rx = SessionRx::from_receiver(rx);
        tx.send(Err(SessionError::ParticipantDisconnected(peer())))
            .unwrap();

        assert!(matches!(
            next_incoming(&mut session_rx).await,
            Incoming::Closed
        ));
        drop(tx);
        assert!(matches!(
            next_incoming(&mut session_rx).await,
            Incoming::Closed
        ));
    }

    #[test]
    fn test_service_registry_new() {
        let registry = ServiceRegistry::new();
        assert_eq!(registry.methods().len(), 0);
    }

    #[test]
    fn test_build_method_name() {
        // Test name building logic without requiring full App setup
        let base_name = Name::from_strings(["org", "namespace", "app"]);
        let (_, _, c2) = base_name.str_components();
        let expected = format!("{}-{}-{}", c2, "MyService", "MyMethod");

        assert_eq!(expected, "app-MyService-MyMethod");
    }

    #[test]
    fn test_parse_method_from_destination() {
        // Test parsing logic
        let full_method = "app-MyService-MyMethod";
        let base_app = "app";

        if let Some(suffix) = full_method.strip_prefix(&format!("{base_app}-")) {
            let parts: Vec<&str> = suffix.splitn(2, '-').collect();
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[0], "MyService");
            assert_eq!(parts[1], "MyMethod");
        } else {
            panic!("Failed to parse method name");
        }
    }

    #[test]
    fn test_handler_type_equality() {
        assert_eq!(HandlerType::UnaryUnary, HandlerType::UnaryUnary);
        assert_ne!(HandlerType::UnaryUnary, HandlerType::UnaryStream);
    }

    #[tokio::test]
    async fn test_only_the_caller_can_cancel_its_call() {
        let caller = Name::from_strings(["org", "ns", "caller"]);
        let other = Name::from_strings(["org", "ns", "other"]);
        let task = tokio::spawn(std::future::pending::<()>());

        let mut running = RunningCalls::default();
        running.insert(Arc::from("call-1"), caller.clone(), task.abort_handle());

        assert!(!running.cancel("call-1", &other), "another sender's cancel");
        assert!(!task.is_finished());
        assert!(
            !running.cancel("unknown", &caller),
            "a call that isn't running"
        );

        assert!(running.cancel("call-1", &caller));
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!running.cancel("call-1", &caller), "already cancelled");
    }
}
