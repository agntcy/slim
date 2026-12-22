// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Client-side RPC channel implementation
//!
//! Provides a Channel type for making RPC calls to remote services.
//! Supports all gRPC streaming patterns over SLIM sessions.
//!
//! All eight public RPC methods are built on top of `responses_from_stream_input`.
//! Single-request callers wrap their request in `futures::stream::once`.
//!
//! Both core methods dispatch based on `self.is_group`:
//! - P2P (`is_group = false`): uses a PointToPoint session; stream ends on server EOS
//! - GROUP (`is_group = true`): uses a Multicast session; stream ends when all members
//!   have sent their final response (EOS); member errors are yielded as stream items
//!
//! The "unary" variants are simply the streaming variants followed by `.next()`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_stream::stream;
use display_error_chain::ErrorChainExt;
use futures::StreamExt;
use futures::stream::Stream;
use futures_timer::Delay;
use parking_lot::RwLock as ParkingRwLock;
use slim_session::session_config::{MlsSettings, SessionConfig};
use tokio::task::JoinHandle;

use slim_auth::auth_provider::{AuthProvider, AuthVerifier};
use slim_datapath::api::ProtoName as Name;
use slim_datapath::api::ProtoSessionType;
use slim_service::app::App as SlimApp;
use slim_session::errors::SessionError;
use slim_session::{PEER_SUBJECT_KEY, PeerIdentity};

// ── Multicast response types ──────────────────────────────────────────────────

/// Per-message context attached to every item in a multicast response stream.
///
/// Identifies which group member produced the response, allowing callers to
/// correlate responses with their origin when multiple members are involved.
#[derive(Debug, Clone)]
pub struct MessageContext {
    /// SLIM name of the member app that sent this message.
    pub source: Name,
}

/// A single item in a multicast response stream: the decoded response together
/// with the context identifying its origin.
#[derive(Debug, Clone)]
pub struct MulticastItem<T> {
    /// Context identifying the member that produced this response.
    pub context: MessageContext,
    /// The decoded response message.
    pub message: T,
}

/// A multicast response with the verified identity of the member that sent
/// it, from the `multicast_*_verified` methods.
///
/// Unlike [`MulticastItem`], the source keeps its id, so two members under
/// the same readable name stay apart.
#[derive(Debug, Clone)]
pub struct VerifiedMulticastItem<T> {
    source: Name,
    identity: Option<PeerIdentity>,
    message: T,
}

impl<T> VerifiedMulticastItem<T> {
    /// The full name, id included, of the member that sent the response.
    pub fn source(&self) -> &Name {
        &self.source
    }

    /// The identity the member with this name was verified as when it joined,
    /// or `None` if it wasn't verified, as in a session without MLS.
    pub fn identity(&self) -> Option<&PeerIdentity> {
        self.identity.as_ref()
    }

    /// The decoded response.
    pub fn message(&self) -> &T {
        &self.message
    }

    /// The decoded response, taken out of the item.
    pub fn into_message(self) -> T {
        self.message
    }
}

/// A response as received, before it is shaped for the caller.
struct Response<T> {
    /// The sender's full name, id included.
    source: Name,
    /// The identity the sender was verified as when it joined.
    identity: Option<PeerIdentity>,
    message: T,
}

impl<T> Response<T> {
    fn into_item(self) -> MulticastItem<T> {
        let mut source = self.source;
        source.reset_id();
        MulticastItem {
            context: MessageContext { source },
            message: self.message,
        }
    }

    fn into_verified(self) -> VerifiedMulticastItem<T> {
        VerifiedMulticastItem {
            source: self.source,
            identity: self.identity,
            message: self.message,
        }
    }
}

use super::{
    CallQueueRx, Context, METHOD_KEY, Metadata, RPC_DIR_CANCEL, RPC_DIR_KEY, RPC_DIR_REQ,
    RPC_ID_KEY, ReceivedMessage, RpcCode, RpcError, SERVICE_KEY, SESSION_MARKER_KEY,
    SESSION_MARKER_VALUE, STATUS_CODE_KEY, calculate_timeout_duration,
    call_queue::{CallQueueTx, Pushed, call_queue, overflow_error},
    codec::{Decoder, Encoder},
    rpc_session::InFlightSends,
    send_eos,
    session_wrapper::{SessionRx, SessionTx, new_session},
};

// ── ResponseDispatcher ────────────────────────────────────────────────────────

/// Routes incoming response messages to the correct per-RPC queue.
///
/// The background `response_dispatcher_task` calls `dispatch()` for each
/// message it receives from the shared `SessionRx`. RPC callers register
/// before sending their request and unregister after receiving all responses.
struct ResponseDispatcher {
    pending: ParkingRwLock<HashMap<String, CallQueueTx>>,
}

impl ResponseDispatcher {
    fn new() -> Self {
        Self {
            pending: ParkingRwLock::new(HashMap::new()),
        }
    }

    fn register(&self, rpc_id: &str) -> CallQueueRx {
        let (tx, rx) = call_queue();
        self.pending.write().insert(rpc_id.to_string(), tx);
        rx
    }

    fn unregister(&self, rpc_id: &str) {
        self.pending.write().remove(rpc_id);
    }

    /// Forward a message to the channel registered for `rpc_id`.
    ///
    /// Returns `true` on delivery to an active RPC caller, `false` if
    /// no caller is registered for this rpc-id (message is dropped).
    ///
    /// A caller that has fallen too far behind is unregistered. It reads what
    /// is queued and then fails with `RESOURCE_EXHAUSTED`. Waiting for it here
    /// would stall every other call on the session, including cancels.
    fn dispatch(&self, msg: ReceivedMessage, rpc_id: &str) -> bool {
        let pushed = match self.pending.read().get(rpc_id) {
            Some(tx) => tx.push(msg),
            None => return false,
        };
        match pushed {
            Pushed::Queued => true,
            Pushed::Closed => false,
            Pushed::Overflowed => {
                tracing::warn!(%rpc_id, "Caller fell too far behind its responses");
                self.pending.write().remove(rpc_id);
                false
            }
        }
    }

    /// Drop all pending registrations.
    ///
    /// Called when the underlying session closes. Dropping every sender causes
    /// each waiting `rx.recv().await` to return `None`, cleanly ending the
    /// response loop in all in-flight multicast callers.
    fn close_all(&self) {
        self.pending.write().clear();
    }
}

// ── DispatcherGuard ───────────────────────────────────────────────────────────

/// RAII guard that calls `dispatcher.unregister(rpc_id)` on drop.
///
/// Ensures the per-RPC channel is always removed from the dispatcher even
/// when a stream is abandoned early (e.g. after a single `.next()` call).
struct DispatcherGuard {
    dispatcher: Arc<ResponseDispatcher>,
    rpc_id: String,
}

impl Drop for DispatcherGuard {
    fn drop(&mut self) {
        self.dispatcher.unregister(&self.rpc_id);
    }
}

// ── CancelOnDrop ──────────────────────────────────────────────────────────────

/// Cancels a call that is dropped before the server has finished it: stops
/// sending its requests and tells the server, which stops the call's handler.
/// Disarmed once every server has ended the call.
struct CancelOnDrop {
    session_tx: SessionTx,
    rpc_id: String,
    runtime: tokio::runtime::Handle,
    send_task: tokio::task::AbortHandle,
    armed: bool,
}

impl CancelOnDrop {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.send_task.abort();
        let session_tx = self.session_tx.clone();
        let rpc_id = std::mem::take(&mut self.rpc_id);
        self.runtime.spawn(async move {
            let metadata = HashMap::from([
                (RPC_ID_KEY.to_string(), rpc_id.clone()),
                (RPC_DIR_KEY.to_string(), RPC_DIR_CANCEL.to_string()),
            ]);
            let sent = session_tx
                .publish(
                    session_tx.destination(),
                    Vec::new(),
                    Some("msg".to_string()),
                    Some(metadata),
                )
                .await;
            let result = match sent {
                Ok(handle) => handle.await.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            if let Err(error) = result {
                tracing::debug!(%rpc_id, %error, "Failed to send cancel");
            }
        });
    }
}

// ── Dispatcher task ───────────────────────────────────────────────────────────

/// Reads every message from `session_rx` and routes it by `rpc-id`.
///
/// On session close `close_all()` is called so any in-flight receive loop
/// unblocks with `None`.
async fn response_dispatcher_task(mut session_rx: SessionRx, dispatcher: Arc<ResponseDispatcher>) {
    loop {
        match session_rx.get_message(None).await {
            Ok(msg) => {
                let rpc_id = msg.metadata.get(RPC_ID_KEY).cloned().unwrap_or_default();
                if !dispatcher.dispatch(msg, &rpc_id) {
                    tracing::trace!(%rpc_id, "Received message for unknown rpc-id, dropping");
                }
            }
            Err(SessionError::ParticipantDisconnected(name)) => {
                tracing::debug!(%name, "Response dispatcher: group member disconnected, continuing");
            }
            Err(e @ SessionError::DecryptionFailed { suppressed, .. }) => {
                tracing::warn!(suppressed, error = %e.chain(), "Response dispatcher: a message was dropped, the call it answered runs to its deadline");
            }
            Err(e) => {
                tracing::debug!(error = %e, "Response dispatcher: session closed");
                dispatcher.close_all();
                break;
            }
        }
    }
}

// ── ChannelSession ────────────────────────────────────────────────────────────

/// A live SLIM session together with its dispatcher, background task, and member set.
struct ChannelSession {
    tx: SessionTx,
    dispatcher: Arc<ResponseDispatcher>,
    /// Background task reading from the session. When finished the session
    /// is considered dead and will be recreated on the next RPC call.
    task: JoinHandle<()>,
}

impl ChannelSession {
    fn is_alive(&self) -> bool {
        !self.task.is_finished()
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn generate_rpc_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The configuration of the sessions a channel opens. They use MLS and check
/// every received message's headers against the ones the sender bound to it,
/// as the SLIM bindings do. The other side takes the MLS settings from the
/// join request. The join request also carries [`SESSION_MARKER_KEY`], so the
/// other side can tell a SlimRPC session from a plain one.
fn session_config(session_type: ProtoSessionType) -> SessionConfig {
    SessionConfig {
        session_type,
        max_retries: Some(10),
        interval: Some(Duration::from_secs(1)),
        initiator: true,
        metadata: HashMap::from([(
            SESSION_MARKER_KEY.to_string(),
            SESSION_MARKER_VALUE.to_string(),
        )]),
        mls_settings: Some(MlsSettings {
            header_integrity_validation_percent: 100,
            max_seen_control_message_ids_size: None,
        }),
    }
}

async fn send_invite(
    session_tx: &SessionTx,
    member: &Name,
    pin: Option<&str>,
) -> Result<(), RpcError> {
    tracing::debug!("Inviting member to rpc channel.. {}", member);
    let controller = session_tx.controller();
    let invite = match pin {
        Some(subject) => controller.invite_participant_pinned(member, subject).await,
        None => controller.invite_participant(member).await,
    };
    invite
        .map_err(|e| RpcError::internal(format!("Failed to invite {member}: {e}")))?
        .await
        .map_err(|e| RpcError::internal(format!("Failed to invite {member}: {e}")))
}

/// Generate a random group session name derived from the client name.
///
/// Uses the first two components of `client_name` and a UUID as the third,
/// so the group address lives in the same namespace as the client app.
fn generate_group_name(client_name: &Name) -> Name {
    let (c0, c1, _) = client_name.str_components();
    Name::from_strings([c0, c1, &uuid::Uuid::new_v4().to_string()])
}

/// Metadata for the first message of an RPC call.
fn first_msg_metadata(ctx: &Context, service: &str, method: &str, rpc_id: &str) -> Metadata {
    let mut meta = ctx.metadata();
    meta.insert(SERVICE_KEY.to_string(), service.to_string());
    meta.insert(METHOD_KEY.to_string(), method.to_string());
    meta.insert(RPC_ID_KEY.to_string(), rpc_id.to_string());
    meta.insert(RPC_DIR_KEY.to_string(), RPC_DIR_REQ.to_string());
    meta
}

/// Metadata for a stream continuation message (not the first).
fn continuation_metadata(rpc_id: &str) -> Metadata {
    let mut meta = HashMap::new();
    meta.insert(RPC_ID_KEY.to_string(), rpc_id.to_string());
    meta.insert(RPC_DIR_KEY.to_string(), RPC_DIR_REQ.to_string());
    meta
}

// ── Channel ───────────────────────────────────────────────────────────────────

/// Client-side channel for making RPC calls.
///
/// Manages a single persistent SLIM session: either a `PointToPoint` session
/// to a single remote server, or a `Multicast` (GROUP) session shared across
/// multiple remote servers. The session is lazily initialised and recreated
/// when dead.
///
/// ## Constructor
///
/// - `new_with_members_internal(app, members)` — Smart constructor:
///   - **1 member**: creates a P2P channel.
///   - **Many members**: creates a GROUP channel with a generated session name
///     and auto-invites all members on the first multicast call.
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct Channel {
    app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
    /// Session destination: the remote server name for P2P channels, or a
    /// generated group name (same org/namespace as the client, random UUID)
    /// for GROUP channels.
    remote: Name,
    /// `true` for GROUP channels (`new_group` / `new_group_with_connection`),
    /// `false` for P2P channels (`new` / `new_with_connection`).
    is_group: bool,
    /// Initial group members set at construction time. Used to seed a new
    /// session on the first call. Dynamically invited members are stored
    /// in `ChannelSession::members` and inherited across session recreations.
    initial_members: HashSet<Name>,
    /// The identity each member must be verified as, by readable name.
    pins: HashMap<Name, String>,
    connection_id: Option<u64>,
    pub(crate) runtime: tokio::runtime::Handle,
    /// Persistent session (lazily initialised, recreated when dead).
    /// PointToPoint for P2P channels, Multicast for GROUP channels.
    session: Arc<tokio::sync::Mutex<Option<ChannelSession>>>,
}

impl Channel {
    /// Create a channel. This is the single construction point.
    ///
    /// - `is_group = false`: P2P channel; `members` must contain exactly one entry.
    /// - `is_group = true`: GROUP channel; a random UUID session name is generated
    ///   and all `members` are auto-invited on the first multicast call.
    ///
    /// Returns an error if `members` is empty.
    pub(crate) fn new_with_members_internal(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        members: Vec<Name>,
        is_group: bool,
        connection_id: Option<u64>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, RpcError> {
        if members.is_empty() {
            return Err(RpcError::invalid_argument("members must not be empty"));
        }
        if !is_group && members.len() != 1 {
            return Err(RpcError::invalid_argument(
                "P2P channel requires exactly one member",
            ));
        }

        let members_set: HashSet<Name> = members.into_iter().collect();

        let remote = if is_group {
            generate_group_name(app.app_name())
        } else {
            members_set.iter().next().unwrap().clone()
        };

        Ok(Self {
            app,
            remote,
            is_group,
            initial_members: members_set,
            pins: HashMap::new(),
            connection_id,
            runtime,
            session: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    /// A channel whose members are each admitted only if verified as the
    /// subject paired with them.
    #[cfg(not(feature = "uniffi"))]
    pub(crate) fn new_pinned_internal(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        members: Vec<(Name, String)>,
        is_group: bool,
        connection_id: Option<u64>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, RpcError> {
        let names = members.iter().map(|(name, _)| name.clone()).collect();
        let mut channel =
            Self::new_with_members_internal(app, names, is_group, connection_id, runtime)?;
        channel.pins = members
            .into_iter()
            .map(|(mut name, subject)| {
                name.reset_id();
                (name, subject)
            })
            .collect();
        Ok(channel)
    }

    /// The identity `member` must be verified as, if it is pinned.
    fn pin_for(&self, member: &Name) -> Option<&str> {
        let mut name = member.clone();
        name.reset_id();
        self.pins.get(&name).map(String::as_str)
    }

    // ── Session management ────────────────────────────────────────────────────

    /// Return the active session, creating it if needed.
    ///
    /// - Single-member channel (`is_group == false`): uses the P2P slot.
    /// - Multi-member channel (`is_group == true`): uses the GROUP slot and
    ///   auto-invites all members on every (re)creation under the session lock.
    async fn get_or_create_session(
        &self,
    ) -> Result<(SessionTx, Arc<ResponseDispatcher>, HashMap<Name, bool>), RpcError> {
        let mut guard = self.session.lock().await;
        self.ensure_session(&mut guard).await?;
        let cs = guard
            .as_ref()
            .ok_or_else(|| RpcError::internal("session missing after creation"))?;
        let members = self
            .initial_members
            .iter()
            .map(|m| {
                let mut name = m.clone();
                name.reset_id();
                (name, false)
            })
            .collect();
        Ok((cs.tx.clone(), cs.dispatcher.clone(), members))
    }

    /// Create (or recreate) the SLIM session inside an already-held lock guard.
    ///
    /// If the session is already alive this is a no-op. Members are always
    /// taken from `self.initial_members` since the member set is fixed at
    /// channel construction time.
    async fn ensure_session(
        &self,
        guard: &mut tokio::sync::MutexGuard<'_, Option<ChannelSession>>,
    ) -> Result<(), RpcError> {
        if let Some(ref cs) = **guard
            && cs.is_alive()
        {
            return Ok(());
        }

        let session_type = if self.is_group {
            ProtoSessionType::Multicast
        } else {
            ProtoSessionType::PointToPoint
        };

        tracing::debug!(?session_type, "no persistent session — recreating");
        let (session_tx, session_rx) = self.create_raw_session(session_type).await?;
        let dispatcher = Arc::new(ResponseDispatcher::new());
        let task = self
            .runtime
            .spawn(response_dispatcher_task(session_rx, dispatcher.clone()));

        **guard = Some(ChannelSession {
            tx: session_tx.clone(),
            dispatcher: dispatcher.clone(),
            task,
        });

        // Invite all members whenever the GROUP session is (re)created.
        if self.is_group {
            for member in &self.initial_members {
                send_invite(&session_tx, member, self.pin_for(member)).await?;
            }
        }

        Ok(())
    }

    /// Create a raw SLIM session to the remote peer.
    async fn create_raw_session(
        &self,
        session_type: ProtoSessionType,
    ) -> Result<(SessionTx, SessionRx), RpcError> {
        let app = self.app.clone();
        let remote = self.remote.clone();
        let pin = (!self.is_group)
            .then(|| self.pin_for(&remote).map(str::to_string))
            .flatten();
        let runtime = &self.runtime;

        // Runs in a tokio task because create_session needs tokio runtime
        let handle = runtime.spawn(async move {
            tracing::debug!(remote = %remote, ?session_type, "Creating persistent session");

            let slim_config = session_config(session_type);

            let created = match pin {
                Some(subject) => {
                    app.create_session_pinned(slim_config, remote.clone(), subject, None)
                        .await
                }
                None => app.create_session(slim_config, remote.clone(), None).await,
            };
            let (session_ctx, completion) = created
                .map_err(|e| RpcError::unavailable(format!("Failed to create session: {e}")))?;

            completion
                .await
                .map_err(|e| RpcError::unavailable(format!("Session handshake failed: {e}")))?;

            Ok(new_session(session_ctx))
        });

        handle
            .await
            .map_err(|e| RpcError::internal(format!("Session creation task failed: {e}")))?
    }

    // ── Send helpers ──────────────────────────────────────────────────────────

    /// Send a stream of request messages.
    async fn send_request_stream<Req>(
        &self,
        session: &SessionTx,
        ctx: &Context,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        service_name: &str,
        method_name: &str,
        rpc_id: &str,
    ) -> Result<(), RpcError>
    where
        Req: Encoder,
    {
        let mut request_stream = std::pin::pin!(request_stream);
        let sending_failed = |e: SessionError| {
            RpcError::internal(format!(
                "Failed to complete sending {}-{}: {}",
                service_name,
                method_name,
                ErrorChainExt::chain(&e)
            ))
        };
        let mut in_flight = InFlightSends::default();
        let mut first = true;
        while let Some(request) = request_stream.next().await {
            let request_bytes = request.encode()?;
            let msg_meta = if first {
                first = false;
                first_msg_metadata(ctx, service_name, method_name, rpc_id)
            } else {
                continuation_metadata(rpc_id)
            };
            let handle = session
                .publish(
                    session.destination(),
                    request_bytes,
                    Some("msg".to_string()),
                    Some(msg_meta),
                )
                .await?;
            in_flight.push(handle).await.map_err(sending_failed)?;
        }
        // The client EOS always carries RPC_DIR_KEY so the server can distinguish
        // it from an echoed server EOS.  When the request stream was empty we also
        // include service + method so the server can dispatch without a data frame.
        let mut eos_meta = HashMap::from([(RPC_DIR_KEY.to_string(), RPC_DIR_REQ.to_string())]);
        if first {
            eos_meta.insert(SERVICE_KEY.to_string(), service_name.to_string());
            eos_meta.insert(METHOD_KEY.to_string(), method_name.to_string());
        }
        in_flight
            .push(send_eos(session, session.destination(), rpc_id, Some(eos_meta)).await?)
            .await
            .map_err(sending_failed)?;
        in_flight.finish().await.map_err(sending_failed)?;

        // When the stream was empty `first` is still true: the EOS must carry
        // service + method so the server can dispatch without a preceding data frame.
        let extra = if first {
            Some(HashMap::from([
                (SERVICE_KEY.to_string(), service_name.to_string()),
                (METHOD_KEY.to_string(), method_name.to_string()),
            ]))
        } else {
            None
        };
        send_eos(session, session.destination(), rpc_id, extra).await?;
        Ok(())
    }

    // ── Core streaming methods ────────────────────────────────────────────────

    /// Core streaming method for all interaction patterns (P2P and GROUP).
    ///
    /// Broadcasts `request_stream` concurrently while collecting responses.
    /// For P2P (`num_members = 1`) the stream ends on the single server EOS.
    /// For GROUP the stream ends when all members have sent their EOS.
    /// Member errors are yielded as `Err` items and count as that member's EOS.
    fn responses_from_stream_input<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<Response<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.call(
            service_name,
            method_name,
            request_stream,
            timeout,
            metadata,
            false,
        )
    }

    /// [`Self::responses_from_stream_input`]. Dropping the stream before every
    /// server has ended the call cancels it. With `single_response`, the
    /// caller takes only the first response, which ends a P2P call.
    fn call<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
        single_response: bool,
    ) -> impl Stream<Item = Result<Response<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        let service_name = service_name.to_string();
        let method_name = method_name.to_string();
        let channel = self.clone();

        stream! {
            let ctx = Context::for_rpc(timeout, metadata.clone());
            let timeout_duration = calculate_timeout_duration(timeout);
            let mut delay = Delay::new(timeout_duration);

            let (session_tx, dispatcher, members) = match tokio::select! {
                result = channel.get_or_create_session() => result,
                _ = &mut delay => Err(RpcError::deadline_exceeded("Client deadline exceeded during session setup")),
            } {
                Ok(v) => v,
                Err(e) => { yield Err(e); return; }
            };

            let rpc_id = generate_rpc_id();
            let mut rx = dispatcher.register(&rpc_id);
            let _guard = DispatcherGuard { dispatcher: dispatcher.clone(), rpc_id: rpc_id.clone() };

            let session_tx_for_send = session_tx.clone();
            let ctx_for_send = ctx.clone();
            let service_for_send = service_name.clone();
            let method_for_send = method_name.clone();
            let rpc_id_for_send = rpc_id.clone();
            let channel_for_send = channel.clone();
            let mut send_handle = channel.runtime.spawn(async move {
                channel_for_send
                    .send_request_stream(
                        &session_tx_for_send, &ctx_for_send, request_stream,
                        &service_for_send, &method_for_send, &rpc_id_for_send,
                    )
                    .await
            });
            let mut cancel = CancelOnDrop {
                session_tx: session_tx.clone(),
                rpc_id: rpc_id.clone(),
                runtime: channel.runtime.clone(),
                send_task: send_handle.abort_handle(),
                armed: true,
            };
            let mut members = members;
            let num_members = members.len();
            let single_response = single_response && num_members == 1;
            let mut num_completed = 0usize;
            let mut send_completed = false;

            loop {
                let received_opt = tokio::select! {
                    msg = rx.recv() => Ok(msg),
                    send_result = &mut send_handle, if !send_completed => {
                        send_completed = true;
                        match send_result {
                            Ok(Ok(_)) => continue,
                            Ok(Err(e)) => Err(e),
                            Err(e) => Err(RpcError::internal(format!("Send task panicked: {e}"))),
                        }
                    },
                    _ = &mut delay => Err(RpcError::deadline_exceeded(
                        "Client deadline exceeded while receiving response"
                    )),
                };

                let received = match received_opt {
                    Err(e) => { yield Err(e); break; }
                    Ok(None) if rx.overflowed() => {
                        // The servers are still sending, so the cancel stays armed.
                        yield Err(overflow_error());
                        break;
                    }
                    Ok(None) => {
                        // The session closed: there is nothing left to cancel.
                        cancel.disarm();
                        if num_completed < num_members {
                            if channel.is_group {
                                yield Err(RpcError::multicast_session_closed(
                                    members.iter().map(|(m, done)| (m, *done))
                                ));
                            } else {
                                yield Err(RpcError::internal(format!(
                                    "Session closed after {num_completed}/{num_members} EOS markers"
                                )));
                            }
                        }
                        break;
                    }
                    Ok(Some(m)) => m,
                };

                let full_source = received.source.clone();
                let mut source = received.source.clone();
                source.reset_id();

                if received.is_eos() {
                    if !*members.get(&source).unwrap_or(&true) {
                        members.insert(source, true);
                        num_completed += 1;
                    }
                    if num_completed >= num_members { cancel.disarm(); break; }
                    continue;
                }
                let code = RpcCode::from_metadata_str(
                    received.metadata.get(STATUS_CODE_KEY).map(String::as_str)
                );
                if code != RpcCode::Ok {
                    let msg_text = String::from_utf8_lossy(&received.payload).to_string();
                    if !*members.get(&source).unwrap_or(&true) {
                        members.insert(source.clone(), true);
                        num_completed += 1;
                    }
                    let err = RpcError::new(code, msg_text);
                    // A server that sent an error has ended its side of the call.
                    if num_completed >= num_members { cancel.disarm(); }
                    yield Err(if channel.is_group { err.with_origin(source.to_string()) } else { err });
                    if num_completed >= num_members { break; }
                    continue;
                }

                let response = match Res::decode(received.payload) {
                    Ok(r) => r,
                    Err(e) => {
                        if !*members.get(&source).unwrap_or(&true) {
                            members.insert(source.clone(), true);
                            num_completed += 1;
                        }
                        yield Err(if channel.is_group { e.with_origin(source.to_string()) } else { e });
                        if num_completed >= num_members { break; }
                        continue;
                    }
                };
                // The response's MLS sender, as decrypted; the identity its name joined
                // with, which keeps the issuer, when it is the same member.
                let joined = if channel.is_group {
                    session_tx.controller().participant_identity(&full_source)
                } else {
                    session_tx.peer_identity()
                };
                let identity = match received.metadata.get(PEER_SUBJECT_KEY) {
                    Some(sub) if joined.as_ref().is_some_and(|j| j.subject() == sub.as_str()) => joined,
                    Some(sub) => Some(PeerIdentity::new(sub.clone(), None)),
                    None => joined,
                };
                // The caller drops the stream after this response, before the
                // server's EOS arrives; the server has already finished.
                if single_response { cancel.disarm(); }
                yield Ok(Response { source: full_source, identity, message: response });
            }
        }
    }

    // ── RPC methods ───────────────────────────────────────────────────────────

    /// Unary RPC: single request → single response.
    ///
    /// Equivalent to `unary_stream(...).next()`.
    pub async fn unary<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request: Req,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> Result<Res, RpcError>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        let stream = self.call(
            service_name,
            method_name,
            futures::stream::once(std::future::ready(request)),
            timeout,
            metadata,
            true,
        );
        futures::pin_mut!(stream);
        stream
            .next()
            .await
            .unwrap_or_else(|| Err(RpcError::internal("No response received")))
            .map(|item| item.message)
    }

    /// Unary-stream RPC: single request → stream of responses.
    pub fn unary_stream<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request: Req,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<Res, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            futures::stream::once(std::future::ready(request)),
            timeout,
            metadata,
        )
        .map(|r| r.map(|item| item.message))
    }

    /// Stream-unary RPC: stream of requests → single response.
    ///
    /// Equivalent to `stream_stream(...).next()`.
    pub async fn stream_unary<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> Result<Res, RpcError>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        let stream = self.call(
            service_name,
            method_name,
            request_stream,
            timeout,
            metadata,
            true,
        );
        futures::pin_mut!(stream);
        stream
            .next()
            .await
            .unwrap_or_else(|| Err(RpcError::internal("No response received")))
            .map(|item| item.message)
    }

    /// Stream-stream RPC: stream of requests → stream of responses.
    pub fn stream_stream<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<Res, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            request_stream,
            timeout,
            metadata,
        )
        .map(|r| r.map(|item| item.message))
    }

    /// Multicast unary: broadcast one request, receive one `MulticastItem` per member.
    ///
    /// Each item carries a `MessageContext` identifying the source member plus the
    /// decoded response. The stream ends when all members have sent their response.
    pub fn multicast_unary<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request: Req,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<MulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            futures::stream::once(std::future::ready(request)),
            timeout,
            metadata,
        )
        .map(|r| r.map(Response::into_item))
    }

    /// Multicast unary-stream: broadcast one request, receive a stream of `MulticastItem`s.
    ///
    /// Each group member may return multiple responses. All responses from all
    /// members are interleaved in arrival order, each tagged with its source.
    /// The stream ends when all members have sent their final EOS.
    ///
    /// Transport is identical to `multicast_unary`; the semantic difference
    /// (one vs many responses per member) lives in the server handler.
    pub fn multicast_unary_stream<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request: Req,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<MulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            futures::stream::once(std::future::ready(request)),
            timeout,
            metadata,
        )
        .map(|r| r.map(Response::into_item))
    }

    /// Multicast stream-unary: broadcast a request stream, receive one `MulticastItem` per member.
    ///
    /// The request stream is broadcast to all members. Each member replies with
    /// a single response tagged with its source. The stream ends when all members
    /// have sent their response.
    pub fn multicast_stream_unary<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<MulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            request_stream,
            timeout,
            metadata,
        )
        .map(|r| r.map(Response::into_item))
    }

    /// Multicast stream-stream: broadcast a request stream, receive a stream of `MulticastItem`s.
    ///
    /// The request stream is broadcast to all members. Each member replies with
    /// its own response stream. All responses from all members are interleaved in
    /// arrival order, each tagged with its source. The stream ends when all members
    /// have sent their final EOS.
    ///
    /// Transport is identical to `multicast_stream_unary`; the semantic
    /// difference lives in the server handler.
    pub fn multicast_stream_stream<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<MulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            request_stream,
            timeout,
            metadata,
        )
        .map(|r| r.map(Response::into_item))
    }

    /// [`Self::multicast_unary`], with each response's sender identified by
    /// its full name and verified identity.
    pub fn multicast_unary_verified<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request: Req,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<VerifiedMulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            futures::stream::once(std::future::ready(request)),
            timeout,
            metadata,
        )
        .map(|r| r.map(Response::into_verified))
    }

    /// [`Self::multicast_unary_stream`], with each response's sender
    /// identified by its full name and verified identity.
    pub fn multicast_unary_stream_verified<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request: Req,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<VerifiedMulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.multicast_unary_verified(service_name, method_name, request, timeout, metadata)
    }

    /// [`Self::multicast_stream_unary`], with each response's sender
    /// identified by its full name and verified identity.
    pub fn multicast_stream_unary_verified<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<VerifiedMulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.responses_from_stream_input(
            service_name,
            method_name,
            request_stream,
            timeout,
            metadata,
        )
        .map(|r| r.map(Response::into_verified))
    }

    /// [`Self::multicast_stream_stream`], with each response's sender
    /// identified by its full name and verified identity.
    pub fn multicast_stream_stream_verified<Req, Res>(
        &self,
        service_name: &str,
        method_name: &str,
        request_stream: impl Stream<Item = Req> + Send + 'static,
        timeout: Option<Duration>,
        metadata: Option<Metadata>,
    ) -> impl Stream<Item = Result<VerifiedMulticastItem<Res>, RpcError>>
    where
        Req: Encoder + Send + 'static,
        Res: Decoder + Send + 'static,
    {
        self.multicast_stream_unary_verified(
            service_name,
            method_name,
            request_stream,
            timeout,
            metadata,
        )
    }

    /// The verified identity of a P2P channel's peer, once a call has set up
    /// its session. `None` before the first call, in a session without MLS,
    /// and for a GROUP channel, whose members the `multicast_*_verified`
    /// methods identify.
    pub async fn peer_identity(&self) -> Option<PeerIdentity> {
        if self.is_group {
            return None;
        }
        let guard = self.session.lock().await;
        guard
            .as_ref()
            .filter(|cs| cs.is_alive())
            .and_then(|cs| cs.tx.peer_identity())
    }

    pub fn app(&self) -> &Arc<SlimApp<AuthProvider, AuthVerifier>> {
        &self.app
    }

    pub fn remote(&self) -> &Name {
        &self.remote
    }

    pub fn connection_id(&self) -> Option<u64> {
        self.connection_id
    }
}

// ── Native constructors ─────────────────────────────────────────────────────

impl Channel {
    /// Create a channel to `members` (P2P if `is_group` is false, GROUP if true),
    /// running on the ambient tokio runtime.
    ///
    /// This is the native-typed public constructor. It is available in both
    /// builds; the `uniffi` build additionally exposes `#[uniffi::constructor]`
    /// wrappers below that accept the FFI `App`/`Name` types and supply the
    /// bindings-owned runtime.
    pub fn new_with_members(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        members: Vec<Name>,
        is_group: bool,
        connection_id: Option<u64>,
    ) -> Result<Self, RpcError> {
        Self::new_with_members_internal(
            app,
            members,
            is_group,
            connection_id,
            tokio::runtime::Handle::current(),
        )
    }
}

#[cfg(not(feature = "uniffi"))]
impl Channel {
    pub fn new(app: Arc<SlimApp<AuthProvider, AuthVerifier>>, remote: Arc<Name>) -> Self {
        Self::new_with_connection(app, remote, None)
    }

    pub fn new_with_connection(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        remote: Arc<Name>,
        connection_id: Option<u64>,
    ) -> Self {
        let slim_app = app.clone();
        let slim_name = remote.as_ref().clone();
        Self::new_with_members_internal(
            slim_app,
            vec![slim_name],
            false,
            connection_id,
            tokio::runtime::Handle::current(),
        )
        .expect("single non-empty member list is always valid")
    }

    /// A P2P channel that sets up a session with `remote` only if it is
    /// verified as `expected_subject`, its DID for a `did:key` identity. A
    /// peer verified as anyone else is refused, and the call fails.
    pub fn new_pinned(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        remote: Arc<Name>,
        expected_subject: impl Into<String>,
    ) -> Self {
        Self::new_pinned_internal(
            app,
            vec![(remote.as_ref().clone(), expected_subject.into())],
            false,
            None,
            tokio::runtime::Handle::current(),
        )
        .expect("single non-empty member list is always valid")
    }

    pub fn new_group(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        members: Vec<Arc<Name>>,
    ) -> Result<Self, RpcError> {
        Self::new_group_with_connection(app, members, None)
    }

    /// A GROUP channel that admits each member only if it is verified as the
    /// subject paired with its name. A member verified as anyone else isn't
    /// admitted, and the call that would invite it fails.
    pub fn new_group_pinned(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        members: Vec<(Arc<Name>, String)>,
    ) -> Result<Self, RpcError> {
        let members = members
            .into_iter()
            .map(|(name, subject)| (name.as_ref().clone(), subject))
            .collect();
        Self::new_pinned_internal(app, members, true, None, tokio::runtime::Handle::current())
    }

    pub fn new_group_with_connection(
        app: Arc<SlimApp<AuthProvider, AuthVerifier>>,
        members: Vec<Arc<Name>>,
        connection_id: Option<u64>,
    ) -> Result<Self, RpcError> {
        let slim_app = app.clone();
        let slim_names = members.iter().map(|n| n.as_ref().clone()).collect();
        Self::new_with_members_internal(
            slim_app,
            slim_names,
            true,
            connection_id,
            tokio::runtime::Handle::current(),
        )
    }
}

// ── UniFFI exports ────────────────────────────────────────────────────────────

// The blocking FFI call methods (`call_*` / `close`) live in `crate::ffi`.

impl Channel {
    /// Close the channel's active session, if any.
    ///
    /// Native Rust applications await this directly; the blocking and FFI
    /// (`close_async`) variants live in `crate::ffi`.
    ///
    /// After this call the channel can still be used; a new session will be
    /// created automatically on the next RPC call.
    pub async fn close(&self, timeout: Option<Duration>) -> Result<(), RpcError> {
        let mut guard = self.session.lock().await;
        let Some(cs) = guard.take() else {
            return Ok(());
        };

        let close_future = cs.tx.close(self.app.as_ref());
        futures::pin_mut!(close_future);

        if let Some(duration) = timeout {
            // Bound the wait with a futures-timer delay so this works across
            // all async runtimes exposed by the bindings.
            let delay = Delay::new(duration);
            futures::pin_mut!(delay);
            match futures::future::select(close_future, delay).await {
                futures::future::Either::Left((Err(e), _)) => {
                    tracing::warn!(error = %e, "Error closing session");
                }
                futures::future::Either::Right(_) => {
                    tracing::warn!("Timeout waiting for session close");
                }
                _ => {}
            }
        } else if let Err(e) = close_future.await {
            tracing::warn!(error = %e, "Error closing session");
        }

        // Closing the session tx drops the underlying receive channel; the
        // dispatcher task detects the closed channel and exits naturally.
        let _ = cs.task.await;

        Ok(())
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_status_code() {
        assert_eq!(RpcCode::try_from(0), Ok(RpcCode::Ok));
        assert_eq!(RpcCode::try_from(13), Ok(RpcCode::Internal));
        assert!(RpcCode::try_from(999).is_err());
    }

    #[test]
    fn test_sessions_check_every_message_header() {
        for session_type in [ProtoSessionType::PointToPoint, ProtoSessionType::Multicast] {
            let mls = session_config(session_type)
                .mls_settings
                .expect("session without MLS");
            assert_eq!(mls.header_integrity_validation_percent, 100);
        }
    }

    #[test]
    fn test_generate_rpc_id() {
        let id1 = generate_rpc_id();
        let id2 = generate_rpc_id();
        assert_eq!(id1.len(), 36);
        assert_eq!(id2.len(), 36);
        assert_ne!(id1, id2);
    }

    // ── ResponseDispatcher ────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_message_that_cannot_be_decrypted_does_not_stop_the_dispatcher() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let dispatcher = Arc::new(ResponseDispatcher::new());
        let mut call = dispatcher.register("rpc-a");
        let peer = Name::from_strings(["org", "ns", "server"]).with_id(1);
        tx.send(Err(SessionError::DecryptionFailed {
            sender: Box::new(peer.clone()),
            message_id: 1,
            suppressed: 0,
            cause: Box::new(SessionError::SessionClosed),
        }))
        .unwrap();
        tx.send(Ok(slim_datapath::api::ProtoMessage::builder()
            .source(peer)
            .destination(Name::from_strings(["org", "ns", "client"]))
            .metadata(RPC_ID_KEY, "rpc-a")
            .application_payload("text", b"answer".to_vec())
            .build_publish()
            .unwrap()))
            .unwrap();
        let task = tokio::spawn(response_dispatcher_task(
            SessionRx::from_receiver(rx),
            dispatcher.clone(),
        ));

        let answer = tokio::time::timeout(Duration::from_secs(5), call.recv())
            .await
            .expect("the call was never answered")
            .expect("the call queue closed");
        assert_eq!(answer.payload, b"answer");

        drop(tx);
        task.await.unwrap();
        assert!(call.recv().await.is_none());
    }

    #[test]
    fn test_response_dispatcher_close_all() {
        let dispatcher = ResponseDispatcher::new();
        let mut rx1 = dispatcher.register("rpc-a");
        let mut rx2 = dispatcher.register("rpc-b");

        dispatcher.close_all();

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            assert!(
                rx1.recv().await.is_none(),
                "rx1 should see None after close_all"
            );
            assert!(
                rx2.recv().await.is_none(),
                "rx2 should see None after close_all"
            );
        });
    }

    #[test]
    fn test_response_dispatcher_dispatch_and_unregister() {
        let dispatcher = ResponseDispatcher::new();
        let mut rx = dispatcher.register("rpc-x");

        let dummy_name = Name::from_strings(["", "", ""]);
        let msg = ReceivedMessage {
            metadata: HashMap::new(),
            payload: vec![1, 2, 3],
            source: dummy_name.clone(),
        };
        assert!(dispatcher.dispatch(msg, "rpc-x"));
        assert!(!dispatcher.dispatch(
            ReceivedMessage {
                metadata: HashMap::new(),
                payload: vec![],
                source: dummy_name.clone(),
            },
            "rpc-unknown"
        ));

        dispatcher.unregister("rpc-x");
        assert!(!dispatcher.dispatch(
            ReceivedMessage {
                metadata: HashMap::new(),
                payload: vec![],
                source: dummy_name.clone(),
            },
            "rpc-x"
        ));

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let received = rx.recv().await;
            assert!(received.is_some());
            assert_eq!(received.unwrap().payload, vec![1, 2, 3]);
        });
    }

    #[tokio::test]
    async fn test_response_dispatcher_unregisters_a_caller_that_falls_behind() {
        let dispatcher = ResponseDispatcher::new();
        let mut rx = dispatcher.register("rpc-slow");
        let other = dispatcher.register("rpc-other");
        let message = || ReceivedMessage {
            metadata: HashMap::new(),
            payload: vec![1],
            source: Name::from_strings(["", "", ""]),
        };

        for _ in 0..crate::CALL_QUEUE_LEN {
            assert!(dispatcher.dispatch(message(), "rpc-slow"));
        }
        // The queue is full: this response is refused and the call is dropped.
        assert!(!dispatcher.dispatch(message(), "rpc-slow"));
        assert!(!dispatcher.dispatch(message(), "rpc-slow"));

        // The caller still reads what was queued, then sees that the queue overflowed.
        for _ in 0..crate::CALL_QUEUE_LEN {
            assert!(rx.recv().await.is_some());
        }
        assert!(rx.recv().await.is_none());
        assert!(rx.overflowed());

        // Another call on the session is not affected.
        assert!(dispatcher.dispatch(message(), "rpc-other"));
        assert!(!other.overflowed());
    }

    // ── DispatcherGuard ───────────────────────────────────────────────────────

    #[test]
    fn test_dispatcher_guard_unregisters_on_drop() {
        let dispatcher = Arc::new(ResponseDispatcher::new());
        let _rx = dispatcher.register("rpc-guard");
        {
            let _guard = DispatcherGuard {
                dispatcher: dispatcher.clone(),
                rpc_id: "rpc-guard".to_string(),
            };
            // _guard dropped here → unregister called
        }
        // After guard drops, dispatch must fail.
        assert!(!dispatcher.dispatch(
            ReceivedMessage {
                metadata: HashMap::new(),
                payload: vec![],
                source: Name::from_strings(["", "", ""]),
            },
            "rpc-guard"
        ));
    }
}
