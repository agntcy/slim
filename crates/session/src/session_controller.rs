// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

// Standard library imports
use std::{
    collections::HashMap,
    num::NonZeroUsize,
    sync::{Arc, OnceLock},
    time::Duration,
};

use display_error_chain::ErrorChainExt;
use parking_lot::Mutex;
use tokio::sync::{self, oneshot};
// Third-party crates
use lru::LruCache;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug};

use serde_json::Value;
use slim_auth::errors::AuthError;
use slim_auth::identity_binding::IdentityBinding;
use slim_auth::traits::{TokenProvider, Verifier};
use slim_datapath::{
    api::{
        CommandPayload, Content, GroupUpdateOp, NameId, Participant, ParticipantState,
        ProtoMessage as Message, ProtoName, ProtoSessionMessageType, ProtoSessionType, SlimHeader,
    },
    messages::utils::SlimHeaderFlags,
};

// Local crate
use crate::identity_check::binding_mismatch;
use crate::name_id;
use crate::peer_identity::{PEER_SUBJECT_KEY, PeerIdentities, PeerIdentity};
use crate::{
    MessageDirection, SessionError,
    common::{OutboundMessage, SessionMessage, SessionOutput},
    completion_handle::CompletionHandle,
    controller_sender::{ControllerSender, HEARTBEAT_INTERVAL},
    session_builder::{ForController, SessionBuilder},
    session_config::SessionConfig,
    session_settings::{MAX_SEEN_CONTROL_MESSAGE_SENDERS_SIZE, SessionSettings},
    traits::{MessageHandler, ProcessingState},
};

/// Verifies a message's identity token and, when `e2e_integrity_required`
/// and it is a control message, the header signature made with the key the
/// token names. Returns the token's claims in that case, since only then are
/// they bound to this message.
/// Remove metadata a sender could set to pass as verified: only the session's
/// own MLS decryption sets [`PEER_SUBJECT_KEY`].
fn strip_reserved_metadata(msg: &mut SessionMessage) {
    if let SessionMessage::OnMessage {
        message,
        direction: MessageDirection::North,
        ..
    } = msg
    {
        message.remove_metadata(PEER_SUBJECT_KEY);
    }
}

/// The control messages seen from each remote sender, by type and id.
type SeenControlMessages = LruCache<ProtoName, LruCache<(u32, ProtoSessionMessageType), ()>>;

/// What [`verify_identity`] established about a control message.
pub(crate) struct VerifiedControl {
    /// The sender's verified token claims.
    pub(crate) claims: Value,
    /// Whether its payload and metadata were signed too. Peers predating
    /// payload signatures sign only the header.
    pub(crate) payload_signed: bool,
}

pub(crate) async fn verify_identity<V>(
    msg: &Message,
    verifier: &V,
    e2e_integrity_required: bool,
) -> Result<Option<VerifiedControl>, SessionError>
where
    V: Verifier + Send + Sync,
{
    let identity = msg.get_slim_header().get_identity();
    verifier.verify(&identity)?;

    if e2e_integrity_required && msg.get_session_message_type().is_command_message() {
        let slim_header = msg.get_slim_header();
        let Some(sig) = &slim_header.e2e_header_sig else {
            return Err(SessionError::Auth(
                slim_auth::errors::AuthError::TokenInvalid,
            ));
        };

        let claims_json: Value = verifier.get_claims(&identity)?;
        // The verifier says where the signer's key is: a claim, a DPoP confirmation, ...
        let pubkey_bytes = verifier.get_public_key(&identity).await?;

        use base64::Engine as _;

        let aad = crate::mls_state::build_aad(msg);
        let verify_res = slim_auth::utils::verify_header_aad(&aad, sig, &pubkey_bytes);
        if let Err(ref e) = verify_res {
            tracing::error!("verify_identity: verify_header_aad failed: {:?}", e);
        }
        verify_res?;

        // A payload signature that is present must verify: anything else means
        // the payload or metadata changed after signing.
        let payload_signed = match msg.get_metadata(PAYLOAD_SIG_KEY) {
            Some(encoded) => {
                let signature = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map_err(|_| {
                        SessionError::Auth(slim_auth::errors::AuthError::TokenMalformed)
                    })?;
                let input = payload_signing_input(msg, &aad);
                slim_auth::utils::verify_header_aad(&input, &signature, &pubkey_bytes)
                    .inspect_err(|e| {
                        tracing::error!("verify_identity: payload signature failed: {:?}", e)
                    })?;
                true
            }
            None => false,
        };
        return Ok(Some(VerifiedControl {
            claims: claims_json,
            payload_signed,
        }));
    }
    Ok(None)
}

pub(crate) fn sign_control_messages<P>(
    output: &mut SessionOutput,
    identity_provider: &P,
) -> Result<(), SessionError>
where
    P: TokenProvider,
{
    for msg in &mut output.messages {
        if let OutboundMessage::ToSlim(m) = msg
            && m.get_session_message_type().is_command_message()
        {
            match sign_outbound_control_message(m, identity_provider) {
                Ok(()) => {}
                Err(
                    SessionError::SignatureKeyIsEmpty
                    | SessionError::SignatureKeyCollectionFailedWithAuthErr(_),
                ) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// Metadata key carrying a control message's payload signature: over its
/// signed header data, payload and metadata, with the same key as the header.
pub(crate) const PAYLOAD_SIG_KEY: &str = "slim-payload-sig";

/// Metadata left out of the payload signature: W3C trace context, which nodes
/// rewrite in transit, and the session's own reserved keys.
const UNSIGNED_METADATA: [&str; 5] = [
    "traceparent",
    "tracestate",
    "baggage",
    PAYLOAD_SIG_KEY,
    PEER_SUBJECT_KEY,
];

/// What a control message's payload signature covers: a version tag, the
/// signed header data (`aad`), the encoded payload, and the signed metadata in
/// key order, each length-prefixed.
fn payload_signing_input(msg: &Message, aad: &[u8]) -> Vec<u8> {
    fn push(input: &mut Vec<u8>, bytes: &[u8]) {
        input.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        input.extend_from_slice(bytes);
    }
    use prost::Message as _;
    let mut input = b"slim-payload-v1".to_vec();
    push(&mut input, aad);
    let payload = msg
        .get_payload()
        .map(|p| p.encode_to_vec())
        .unwrap_or_default();
    push(&mut input, &payload);
    let mut metadata: Vec<_> = msg
        .metadata
        .iter()
        .filter(|(key, _)| !UNSIGNED_METADATA.contains(&key.as_str()))
        .collect();
    metadata.sort();
    for (key, value) in metadata {
        push(&mut input, key.as_bytes());
        push(&mut input, value.as_bytes());
    }
    input
}

pub(crate) fn sign_outbound_control_message<P>(
    msg: &mut Message,
    identity_provider: &P,
) -> Result<(), SessionError>
where
    P: TokenProvider,
{
    if !msg.get_session_message_type().is_command_message() {
        return Ok(());
    }
    let (private_key, public_key) = match identity_provider.get_signature_keys() {
        Ok((secret, public)) => {
            if secret.is_empty() || public.is_empty() {
                return Err(SessionError::SignatureKeyIsEmpty);
            }
            (secret, public)
        }
        Err(err) => return Err(SessionError::SignatureKeyCollectionFailedWithAuthErr(err)),
    };
    let aad = crate::mls_state::build_aad(msg);
    let signature = slim_auth::utils::sign_header_aad(&aad, &private_key, &public_key)?;
    msg.get_slim_header_mut().e2e_header_sig = Some(signature);
    // The payload and metadata too, which the header signature doesn't cover.
    let input = payload_signing_input(msg, &aad);
    let payload_signature = slim_auth::utils::sign_header_aad(&input, &private_key, &public_key)?;
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload_signature);
    msg.insert_metadata(PAYLOAD_SIG_KEY.to_string(), encoded);
    Ok(())
}

/// How a session should be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseMode {
    /// Soft close: notify the group that this participant is going offline so it
    /// can be brought back later via [`SessionController::rejoin`]. This is an
    /// in-memory group operation; if the session is also persisted it survives a
    /// process restart, but persistence is not required. Not valid for
    /// point-to-point sessions.
    Soft,
    /// Hard close: terminate the session permanently (cancel the processing loop).
    Hard,
}

pub struct SessionController {
    /// session id
    pub(crate) id: u32,

    /// tells this controller apart from any other that had the same id
    generation: u64,

    /// local name
    pub(crate) source: ProtoName,

    /// group or remote endpoint name
    pub(crate) destination: ProtoName,

    /// session config
    pub(crate) config: SessionConfig,

    /// channel to send messages to the processing loop
    tx_controller: sync::mpsc::Sender<SessionMessage>,

    /// use in drop implementation to gracefully close the processing loop
    pub(crate) cancellation_token: CancellationToken,

    /// handle for the processing loop
    handle: Mutex<Option<tokio::task::JoinHandle<()>>>,

    /// who set up the session, once the processing loop has verified them
    peer_identity: Arc<OnceLock<PeerIdentity>>,

    /// the identities invites are pinned to, and members joined with
    peers: Arc<PeerIdentities>,
}

impl SessionController {
    /// Returns a new SessionBuilder for constructing a SessionController
    pub fn builder<P, V>() -> SessionBuilder<P, V, ForController>
    where
        P: TokenProvider + Send + Sync + Clone + 'static,
        V: Verifier + Send + Sync + Clone + 'static,
    {
        SessionBuilder::for_controller()
    }

    /// Internal constructor for the builder to use
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts<I, P, V, M>(
        id: u32,
        source: ProtoName,
        destination: ProtoName,
        config: SessionConfig,
        settings: SessionSettings<P, V, M>,
        tx: sync::mpsc::Sender<SessionMessage>,
        rx: sync::mpsc::Receiver<SessionMessage>,
        inner: I,
    ) -> Self
    where
        I: MessageHandler + Send + Sync + 'static,
        P: slim_auth::traits::TokenProvider + Send + Sync + Clone + 'static,
        V: slim_auth::traits::Verifier + Send + Sync + Clone + 'static,
        M: crate::subscription_manager::SubscriptionOps,
    {
        let generation = settings.generation;

        // Spawn the processing loop
        let cancellation_token = CancellationToken::new();

        // setup tracing context
        let span = tracing::debug_span!(
            parent: None,
            "session_controller_processing_loop",
            session_id = id,
            service_id = %settings.service_id,
            source = %source,
            destination = %destination,
            session_type = ?config.session_type
        );

        let peer_identity = Arc::new(OnceLock::new());
        let peers = Arc::new(PeerIdentities::default());
        let handle = crate::runtime::spawn(
            Self::processing_loop_with(
                inner,
                rx,
                cancellation_token.clone(),
                settings,
                peer_identity.clone(),
                peers.clone(),
            )
            .instrument(span),
        );

        Self {
            id,
            generation,
            source,
            destination,
            config,
            tx_controller: tx,
            cancellation_token,
            handle: Mutex::new(Some(handle)),
            peer_identity,
            peers,
        }
    }

    /// Internal processing loop that handles messages with mutable access
    fn enter_draining_state<P, V, M>(
        shutdown_deadline: &mut std::pin::Pin<&mut tokio::time::Sleep>,
        settings: &SessionSettings<P, V, M>,
    ) where
        P: slim_auth::traits::TokenProvider + Send + Sync + Clone + 'static,
        V: slim_auth::traits::Verifier + Send + Sync + Clone + 'static,
        M: crate::subscription_manager::SubscriptionOps,
    {
        let shutdown_timeout = settings
            .graceful_shutdown_timeout
            .unwrap_or(Duration::from_secs(60));
        crate::runtime::reset_shutdown_deadline(shutdown_deadline, shutdown_timeout);
    }

    /// Apply the identity token to all outbound ToSlim messages.
    /// Must run before MLS encryption so header-integrity AAD matches the on-wire header.
    pub(crate) fn apply_identity_to_slim_output<P>(
        output: &mut SessionOutput,
        identity_provider: &P,
    ) -> Result<(), SessionError>
    where
        P: slim_auth::traits::TokenProvider + Send + Sync + Clone + 'static,
    {
        let identity = identity_provider.get_token()?;
        for msg in &mut output.messages {
            if let OutboundMessage::ToSlim(m) = msg {
                m.get_slim_header_mut().set_identity(identity.clone());
            }
        }
        Ok(())
    }

    /// Dispatch outbound messages from SessionOutput to actual channels.
    /// Sends ToApp messages directly to the application channel.
    async fn dispatch_output<P, V, M>(output: SessionOutput, settings: &SessionSettings<P, V, M>)
    where
        P: slim_auth::traits::TokenProvider + Send + Sync + Clone + 'static,
        V: slim_auth::traits::Verifier + Send + Sync + Clone + 'static,
        M: crate::subscription_manager::SubscriptionOps,
    {
        for msg in output.messages {
            match msg {
                OutboundMessage::ToSlim(message) => {
                    if let Err(e) = settings.slim_tx.send(Ok(message)).await {
                        tracing::error!(error = %e, "failed to send message to SLIM");
                    }
                }
                OutboundMessage::ToApp(result) => {
                    if let Err(e) = settings.app_tx.send(result) {
                        tracing::error!(error = %e, "failed to send message to application");
                    }
                }
            }
        }
    }

    async fn verify_and_check_replay<P, V, M>(
        msg: &Message,
        settings: &SessionSettings<P, V, M>,
        seen_control_message_ids: &mut SeenControlMessages,
        peer_identity: &OnceLock<PeerIdentity>,
        peers: &PeerIdentities,
    ) -> Result<(), SessionError>
    where
        P: slim_auth::traits::TokenProvider + Send + Sync + Clone + 'static,
        V: slim_auth::traits::Verifier + Send + Sync + Clone + 'static,
        M: crate::subscription_manager::SubscriptionOps,
    {
        let msg_type = msg.get_session_message_type();
        let mls = settings.config.mls_settings.is_some();

        // The JoinRequest that sets up the session is always verified, like
        // a DiscoveryRequest: its MLS settings are what enable verification
        // otherwise, so leaving them out must not skip it. Other control
        // messages are verified when MLS is enabled.
        let joining = msg_type == ProtoSessionMessageType::JoinRequest;
        // A reply to an invite pinned to an identity is always verified.
        let replying = matches!(
            msg_type,
            ProtoSessionMessageType::DiscoveryReply | ProtoSessionMessageType::JoinReply
        );
        let pinned = replying.then(|| peers.pinned(&msg.get_source())).flatten();
        let e2e_required = msg_type.is_command_message() && (mls || joining || pinned.is_some());
        // With identity binding on, every control message is verified too, so
        // its sender's name id can be checked against its identity.
        let binding = settings.identity_binding;
        let check_binding = msg_type.is_command_message() && binding != IdentityBinding::Off;

        if !e2e_required && !check_binding {
            return Ok(());
        }

        // 1. Verify E2E header signature and token
        let claims = match crate::session_controller::verify_identity(
            msg,
            &settings.identity_verifier,
            true,
        )
        .await
        {
            Ok(claims) => claims,
            Err(e) if e2e_required => return Err(e),
            // Without MLS this message used not to be verified at all.
            Err(e) => {
                let what = format!("unverified control message: {e}");
                if binding_mismatch(binding, &what, msg, None) {
                    return Err(e);
                }
                None
            }
        };
        let identity = claims
            .as_ref()
            .and_then(|verified| PeerIdentity::from_claims(&verified.claims));

        // A control message from a peer that signs only the header.
        if check_binding
            && claims
                .as_ref()
                .is_some_and(|verified| !verified.payload_signed)
            && binding_mismatch(
                binding,
                "control message whose payload isn't signed",
                msg,
                identity.as_ref().map(PeerIdentity::subject),
            )
        {
            return Err(SessionError::Auth(AuthError::TokenInvalid));
        }

        if check_binding && let Some(identity) = &identity {
            let sub = identity.subject();
            // The sender's name id must be the one its identity derives.
            if msg.get_source().id() != name_id::app_id(sub)
                && binding_mismatch(
                    binding,
                    "control message from a name id its verified identity doesn't derive",
                    msg,
                    Some(sub),
                )
            {
                return Err(SessionError::Auth(AuthError::TokenInvalid));
            }
            // An invitee joins only a channel its moderator's identity derives.
            if joining
                && settings.config.session_type == ProtoSessionType::Multicast
                && !name_id::is_channel_of(sub, &settings.destination, &settings.control)
                && binding_mismatch(
                    binding,
                    "invite to a channel its moderator's verified identity doesn't derive",
                    msg,
                    Some(sub),
                )
            {
                return Err(SessionError::Auth(AuthError::TokenInvalid));
            }
        }

        // Remember who set up the session. Only with MLS: without it, later
        // data messages aren't authenticated, so they couldn't be attributed
        // to this peer.
        // The caller asked for this identity, so a mismatch is always dropped.
        let subject = identity.as_ref().map(PeerIdentity::subject);
        if let Some(expected) = &pinned
            && subject != Some(expected.as_str())
        {
            tracing::warn!(
                source = %msg.get_source(),
                expected = %expected,
                sub = ?subject,
                "reply from a peer other than the identity its invite is pinned to"
            );
            return Err(SessionError::Auth(AuthError::TokenInvalid));
        }

        // Remember who set up the session, and whom an invite brought in.
        // Only with MLS: without it, later data messages aren't authenticated,
        // so they couldn't be attributed to these peers.
        if mls && let Some(identity) = identity {
            if joining {
                let _ = peer_identity.set(identity);
            } else if msg_type == ProtoSessionMessageType::JoinReply && settings.config.initiator {
                peers.record(&msg.get_source(), identity.clone());
                if settings.config.session_type == ProtoSessionType::PointToPoint {
                    let _ = peer_identity.set(identity);
                }
            }
        }

        // Only messages that were already verified before identity binding are
        // replay-checked, so binding doesn't change how retransmissions are handled.
        if !e2e_required {
            return Ok(());
        }

        // 2. Replay check for signed control messages, keyed by message type and id: a reply
        // or an ack carries the id of the message it answers, which its sender may have sent.
        if msg_type.is_command_message() {
            let sender = msg.get_source();
            let message_id = msg.get_session_header().get_message_id();
            if message_id == 0 {
                return Err(SessionError::Auth(
                    slim_auth::errors::AuthError::TokenInvalid,
                ));
            }

            if !seen_control_message_ids.contains(&sender) {
                seen_control_message_ids.put(
                    sender.clone(),
                    LruCache::new(settings.max_seen_control_message_ids_size),
                );
            }
            let inner = seen_control_message_ids.get_mut(&sender).unwrap();
            if inner.put((message_id, msg_type), ()).is_some() {
                return Err(SessionError::ControlMessageReplay { message_id });
            }
        }
        Ok(())
    }

    /// [`Self::processing_loop_with`], with nowhere to report the peer's
    /// identity.
    #[cfg(test)]
    async fn processing_loop<P, V, M>(
        inner: impl MessageHandler + 'static,
        rx: sync::mpsc::Receiver<SessionMessage>,
        cancellation_token: CancellationToken,
        settings: SessionSettings<P, V, M>,
    ) where
        P: slim_auth::traits::TokenProvider + Send + Sync + Clone + 'static,
        V: slim_auth::traits::Verifier + Send + Sync + Clone + 'static,
        M: crate::subscription_manager::SubscriptionOps,
    {
        Self::processing_loop_with(
            inner,
            rx,
            cancellation_token,
            settings,
            Arc::default(),
            Arc::default(),
        )
        .await
    }

    /// Processes the session's messages, recording in `peer_identity` who
    /// set up the session once their JoinRequest is verified.
    async fn processing_loop_with<P, V, M>(
        mut inner: impl MessageHandler + 'static,
        mut rx: sync::mpsc::Receiver<SessionMessage>,
        cancellation_token: CancellationToken,
        settings: SessionSettings<P, V, M>,
        peer_identity: Arc<OnceLock<PeerIdentity>>,
        peers: Arc<PeerIdentities>,
    ) where
        P: slim_auth::traits::TokenProvider + Send + Sync + Clone + 'static,
        V: slim_auth::traits::Verifier + Send + Sync + Clone + 'static,
        M: crate::subscription_manager::SubscriptionOps,
    {
        // Start with an effectively-infinite timeout (updated on graceful shutdown).
        let mut shutdown_deadline = std::pin::pin!(crate::runtime::infinite_sleep());

        // Seen control-message ids per remote sender (E2E replay protection).
        let mut seen_control_message_ids: SeenControlMessages =
            LruCache::new(NonZeroUsize::new(MAX_SEEN_CONTROL_MESSAGE_SENDERS_SIZE).unwrap());

        loop {
            tokio::select! {
                _ = cancellation_token.cancelled(), if inner.processing_state() == ProcessingState::Active => {
                    // Update the timeout to the configured grace period
                    let shutdown_timeout = settings.graceful_shutdown_timeout
                        .unwrap_or(Duration::from_secs(60)); // Default 60 seconds if not configured

                    // Finish any ongoing processing before starting drain
                    debug!("consuming pending messages before entering draining state");
                    while let Ok(mut msg) = rx.try_recv() {
                        strip_reserved_metadata(&mut msg);
                        if let SessionMessage::OnMessage { message, direction: MessageDirection::North, .. } = &msg
                            && let Err(e) = Self::verify_and_check_replay(message, &settings, &mut seen_control_message_ids, &peer_identity, &peers).await {
                                debug!(error = %e.chain(), "dropping inbound message during drain: verification or replay check failed");
                                continue;
                            }
                        match inner.on_message(msg).await {
                            Ok(output) => Self::dispatch_output(output, &settings).await,
                            Err(e) => {
                                tracing::error!(error = %e.chain(), "error processing message during draining - close immediately.");
                                break;
                            }
                        }
                    }

                    // Send drain to message to the inner to notify the beginning of the drain
                    match inner.on_message(SessionMessage::StartDrain {
                        grace_period: shutdown_timeout
                    }).await {
                        Ok(output) => Self::dispatch_output(output, &settings).await,
                        Err(e) => {
                            tracing::error!(error = %e.chain(),  "error during start drain");
                            break;
                        }
                    }

                    Self::enter_draining_state(&mut shutdown_deadline, &settings);

                    debug!("cancellation requested, entering draining state");
                }
                _ = &mut shutdown_deadline => {
                    debug!("graceful shutdown timeout reached, forcing exit");
                    break;
                }
                msg = rx.recv() => {
                    match msg {
                        Some(mut session_message) => {
                            strip_reserved_metadata(&mut session_message);
                            // Handle GetParticipantsList query immediately without going through the handler
                            if let SessionMessage::GetParticipantsList { tx } = session_message {
                                let participants_list = inner.participants_list();
                                let _ = tx.send(participants_list);
                                continue;
                            }

                            if let SessionMessage::OnMessage {
                                message,
                                direction: MessageDirection::North,
                                ..
                            } = &session_message
                               && let Err(e) = Self::verify_and_check_replay(message, &settings, &mut seen_control_message_ids, &peer_identity, &peers).await
                            {
                                        debug!(
                                            error = %e.chain(),
                                            msg_type = %message.get_session_message_type().as_str_name(),
                                            msg_id = %message.get_id(),
                                            "dropping inbound message: verification or replay check failed",
                                        );
                                        continue;
                            }

                            let draining = inner.processing_state() == ProcessingState::Draining;

                            // if draining and message is sent by the application, reject it
                            if draining && matches!(session_message, SessionMessage::OnMessage { direction: MessageDirection::South, .. }) {
                                tracing::debug!("session is draining, rejecting new messages from application");
                                if let SessionMessage::OnMessage { ack_tx: Some(ack_tx), .. } = session_message {
                                    let _ = ack_tx.send(Err(SessionError::SessionDrainingDrop));
                                }
                                continue;
                            }


                            // Capture leave/remove sender before moving session_message.
                            let leave_sender = if let SessionMessage::OnMessage {
                                message,
                                direction: MessageDirection::North,
                                ..
                            } = &session_message
                            {
                                let msg_type = message.get_session_message_type();
                                if matches!(msg_type, ProtoSessionMessageType::LeaveRequest) {
                                    Some(message.get_source())
                                } else if msg_type == ProtoSessionMessageType::GroupUpdate {
                                    // Check if this is a REMOVE operation
                                    message.extract_group_update().ok().and_then(|payload| {
                                        if payload.op == GroupUpdateOp::Remove as i32 {
                                            payload.participant.as_ref().and_then(|p| p.get_name().ok())
                                        } else {
                                            None
                                        }
                                    })
                                } else {
                                    None
                                }
                            } else {
                                None
                            };

                            match inner.on_message(session_message).await {
                                Ok(output) => {
                                    Self::dispatch_output(output, &settings).await;

                                    if let Some(sender) = leave_sender {
                                        seen_control_message_ids.pop(&sender);
                                    }


                                    // If we were active before processing and the handler switched to draining,
                                    // start (or reset) the graceful shutdown deadline just like on cancellation.
                                    if !draining && inner.processing_state() == ProcessingState::Draining {
                                        debug!("internal component requested draining, entering draining state");
                                        Self::enter_draining_state(&mut shutdown_deadline, &settings);
                                    }
                                }
                                Err(e) => {
                                    debug!(
                                        error=%e,
                                        "Error processing message{}",
                                        if draining { " during graceful shutdown" } else { "" }
                                    );
                                    if draining {
                                        debug!("Exiting processing loop due to error while draining");
                                        break;
                                    }
                                }
                            }
                        }
                        None => {
                            debug!("Session channel closed, no more messages can arrive - exiting processing loop");
                            break;
                        }
                    }
                }
            }

            // If we are in draining state and the inner component does not require drain, exit
            if inner.processing_state() == ProcessingState::Draining && !inner.needs_drain() {
                debug!("draining complete, exiting processing loop");
                break;
            }
        }

        // Perform final shutdown
        if let Err(e) = inner.on_shutdown().await {
            tracing::error!(error = %e.chain(), "error during shutdown of session");
        }

        // Signal the session layer that this session is done, so it removes it
        // from the pool and deletes its persisted footprint (record + MLS
        // state). Done here — once, for both moderator and participant — so the
        // teardown is uniform regardless of role. On a graceful process
        // shutdown the layer's receiver is already gone, so the signal is a
        // no-op and the persisted state is preserved for restore.
        let _ = settings
            .tx_to_session_layer
            .send(Ok(SessionMessage::DeleteSession {
                session_id: settings.id,
                generation: settings.generation,
            }))
            .await;
    }

    /// getters
    pub fn id(&self) -> u32 {
        self.id
    }

    /// See [`SessionSettings::generation`].
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub fn source(&self) -> &ProtoName {
        &self.source
    }

    pub fn dst(&self) -> &ProtoName {
        &self.destination
    }

    pub fn session_type(&self) -> ProtoSessionType {
        self.config.session_type
    }

    /// Who set up this session, verified from the identity token on their
    /// JoinRequest and the signature over it. `None` on the side that set
    /// it up, until the peer's JoinRequest is processed, and for sessions
    /// without MLS, whose later messages can't be attributed to the peer.
    pub fn peer_identity(&self) -> Option<PeerIdentity> {
        self.peer_identity.get().cloned()
    }

    pub fn metadata(&self) -> HashMap<String, String> {
        self.config.metadata.clone()
    }

    pub fn session_config(&self) -> SessionConfig {
        self.config.clone()
    }

    pub fn is_initiator(&self) -> bool {
        self.config.initiator
    }

    pub async fn participants_list(
        &self,
    ) -> Result<Vec<(ProtoName, ParticipantState)>, SessionError> {
        let (tx, rx) = oneshot::channel();

        // Send query to the processing loop
        self.tx_controller
            .send(SessionMessage::GetParticipantsList { tx })
            .await
            .map_err(|_| SessionError::ParticipantsListQueryFailed)?;

        // Wait for response
        rx.await
            .map_err(|_| SessionError::ParticipantsListQueryFailed)
    }

    async fn on_message(
        &self,
        message: Message,
        direction: MessageDirection,
        ack_tx: Option<oneshot::Sender<Result<(), SessionError>>>,
    ) -> Result<(), SessionError> {
        self.tx_controller
            .send(SessionMessage::OnMessage {
                message,
                direction,
                ack_tx,
            })
            .await
            .map_err(|_e| SessionError::SessionControllerSendFailed)
    }

    /// Send a message to the controller for processing
    pub async fn on_message_from_app(
        &self,
        message: Message,
    ) -> Result<CompletionHandle, SessionError> {
        let (ack_tx, ack_rx) = oneshot::channel();
        self.on_message(message, MessageDirection::South, Some(ack_tx))
            .await?;

        let ret = CompletionHandle::from_oneshot_receiver(ack_rx);

        Ok(ret)
    }

    /// Send a message to the controller for processing
    pub async fn on_message_from_slim(&self, message: Message) -> Result<(), SessionError> {
        self.on_message(message, MessageDirection::North, None)
            .await
    }

    /// Send an error message to the controller for processing
    pub async fn on_error_message_from_slim(
        &self,
        error: SessionError,
    ) -> Result<(), SessionError> {
        self.tx_controller
            .send(SessionMessage::MessageError { error })
            .await
            .map_err(|_e| SessionError::SessionControllerSendFailed)
    }

    /// Hard-close the session: terminate it permanently by cancelling the
    /// processing loop (this is what `leave()` used to do). Convenience wrapper
    /// for [`Self::close_with_mode`] with [`CloseMode::Hard`].
    pub fn close(&self) -> Result<CompletionHandle, SessionError> {
        self.terminate()
    }

    /// Close the session with an explicit [`CloseMode`].
    ///
    /// * [`CloseMode::Soft`] — notify the group that this participant is going
    ///   offline (`UpdateParticipantState(Offline)`). The session state stays
    ///   persisted and can be brought back later via [`Self::rejoin`]. The
    ///   returned handle resolves when the group's ACKs are collected or on
    ///   timeout (callers should not assume every participant acknowledged).
    ///   This is an in-memory group operation and does not require persistence.
    ///   Not valid for point-to-point sessions (returns `CannotCloseP2P`).
    ///
    /// * [`CloseMode::Hard`] — terminate the session permanently by cancelling
    ///   the processing loop. The returned handle wraps the loop's join handle
    ///   and resolves once it has stopped.
    pub async fn close_with_mode(&self, mode: CloseMode) -> Result<CompletionHandle, SessionError> {
        if mode == CloseMode::Hard {
            return self.terminate();
        }

        if self.session_type() == ProtoSessionType::PointToPoint {
            return Err(SessionError::CannotCloseP2P);
        }

        let msg = Message::builder()
            .source(self.source().clone())
            .destination(self.dst().clone())
            .identity("")
            .session_type(self.session_type())
            .session_message_type(ProtoSessionMessageType::UpdateParticipantState)
            .session_id(self.id())
            .message_id(rand::random::<u32>())
            .payload(
                CommandPayload::builder()
                    .update_participant_state(
                        self.source().clone(),
                        ParticipantState::Offline,
                        0, // epoch not needed for going offline
                    )
                    .as_content(),
            )
            .build_publish()?;

        self.publish_message(msg).await
    }

    /// Hard teardown: cancel the processing loop and hand back its join handle.
    /// Shared by the hard path of [`Self::close`] and the session layer's
    /// synchronous removal paths (`remove_session` / `clear_all_sessions`).
    pub(crate) fn terminate(&self) -> Result<CompletionHandle, SessionError> {
        self.cancellation_token.cancel();
        let handle = self
            .handle
            .lock()
            .take()
            .ok_or(SessionError::SessionAlreadyClosed)?;
        Ok(CompletionHandle::from_join_handle(handle))
    }

    /// Rejoin the session: notifies the group that this participant is back online.
    /// Includes the current MLS epoch for validation by other participants.
    /// The returned CompletionHandle resolves when ACKs/NACKs are collected.
    /// If any participant NACKs (epoch mismatch), the rejoin fails.
    pub async fn rejoin(&self) -> Result<CompletionHandle, SessionError> {
        if self.session_type() == ProtoSessionType::PointToPoint {
            return Err(SessionError::CannotRejoinP2P);
        }

        let msg = Message::builder()
            .source(self.source().clone())
            .destination(self.dst().clone())
            .identity("")
            .session_type(self.session_type())
            .session_message_type(ProtoSessionMessageType::UpdateParticipantState)
            .session_id(self.id())
            .message_id(rand::random::<u32>())
            .payload(
                CommandPayload::builder()
                    .update_participant_state(
                        self.source().clone(),
                        ParticipantState::Online,
                        // placeholder: filled by session handler before sending
                        u64::MAX,
                    )
                    .as_content(),
            )
            .build_publish()?;

        self.publish_message(msg).await
    }

    pub async fn publish_message(
        &self,
        message: Message,
    ) -> Result<CompletionHandle, SessionError> {
        self.on_message_from_app(message).await
    }

    /// Publish a message to a specific connection (forward_to)
    pub async fn publish_to(
        &self,
        name: &ProtoName,
        forward_to: u64,
        blob: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<CompletionHandle, SessionError> {
        self.publish_with_flags(
            name,
            SlimHeaderFlags::default().with_forward_to(forward_to),
            blob,
            payload_type,
            metadata,
        )
        .await
    }

    /// Publish a message to a specific app name
    pub async fn publish(
        &self,
        name: &ProtoName,
        blob: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<CompletionHandle, SessionError> {
        self.publish_with_flags(
            name,
            SlimHeaderFlags::default(),
            blob,
            payload_type,
            metadata,
        )
        .await
    }

    /// Publish a message with specific flags
    pub async fn publish_with_flags(
        &self,
        name: &ProtoName,
        flags: SlimHeaderFlags,
        blob: Vec<u8>,
        payload_type: Option<String>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<CompletionHandle, SessionError> {
        let ct = payload_type.unwrap_or_else(|| "msg".to_string());

        let mut msg = Message::builder()
            .source(self.source().clone())
            .destination(name.clone())
            .identity("")
            .flags(flags)
            .session_type(self.session_type())
            .session_message_type(ProtoSessionMessageType::Msg)
            .session_id(self.id())
            .message_id(rand::random::<u32>()) // this will be changed by the session itself
            .application_payload(&ct, blob)
            .build_publish()?;
        if let Some(map) = metadata
            && !map.is_empty()
        {
            msg.set_metadata_map(map);
        }

        // southbound=true means towards slim
        self.publish_message(msg).await
    }

    /// Creates a discovery request message with minimum required information
    fn create_discovery_request(&self, destination: &ProtoName) -> Result<Message, SessionError> {
        let payload = CommandPayload::builder().discovery_request().as_content();

        let msg = Message::builder()
            .source(self.source().clone())
            .destination(destination.clone())
            .identity("")
            .session_type(self.session_type())
            .session_message_type(ProtoSessionMessageType::DiscoveryRequest)
            .session_id(self.id())
            .message_id(rand::random::<u32>())
            .payload(payload)
            .build_publish()?;

        Ok(msg)
    }

    pub(crate) async fn invite_participant_internal(
        &self,
        destination: &ProtoName,
    ) -> Result<CompletionHandle, SessionError> {
        let msg = self.create_discovery_request(destination)?;
        self.publish_message(msg).await
    }

    pub async fn invite_participant(
        &self,
        destination: &ProtoName,
    ) -> Result<CompletionHandle, SessionError> {
        match self.session_type() {
            ProtoSessionType::PointToPoint => Err(SessionError::CannotInviteToP2P),
            ProtoSessionType::Multicast => {
                if !self.is_initiator() {
                    return Err(SessionError::NotInitiator);
                }
                self.invite_participant_internal(destination).await
            }
            _ => Err(SessionError::SessionTypeUnknown(self.session_type())),
        }
    }

    /// Invite `destination` and admit it only if it is verified as
    /// `expected_subject` (its DID, for a `did:key` identity). A reply
    /// verified as anyone else is dropped, whatever the identity-binding mode.
    pub async fn invite_participant_pinned(
        &self,
        destination: &ProtoName,
        expected_subject: impl Into<String>,
    ) -> Result<CompletionHandle, SessionError> {
        self.peers.pin(destination, expected_subject.into());
        self.invite_participant(destination).await
    }

    /// The verified identity the member `name` joined with, when this session
    /// invited it with MLS. A name without an id matches a member with that
    /// readable name.
    pub fn participant_identity(&self, name: &ProtoName) -> Option<PeerIdentity> {
        self.peers.of(name)
    }

    /// Admit `name` only if it is verified as `subject`.
    pub(crate) fn pin_peer(&self, name: &ProtoName, subject: String) {
        self.peers.pin(name, subject);
    }

    pub async fn remove_participant(
        &self,
        destination: &ProtoName,
    ) -> Result<CompletionHandle, SessionError> {
        match self.session_type() {
            ProtoSessionType::PointToPoint => Err(SessionError::CannotRemoveFromP2P),
            ProtoSessionType::Multicast => {
                if !self.is_initiator() {
                    return Err(SessionError::NotInitiator);
                }
                let msg = Message::builder()
                    .source(self.source().clone())
                    .destination(destination.clone().with_id(NameId::NULL_COMPONENT))
                    .identity("")
                    .session_type(ProtoSessionType::Multicast)
                    .session_message_type(ProtoSessionMessageType::LeaveRequest)
                    .session_id(self.id())
                    .message_id(rand::random::<u32>())
                    .payload(CommandPayload::builder().leave_request().as_content())
                    .build_publish()?;
                self.publish_message(msg).await
            }
            _ => Err(SessionError::SessionTypeUnknown(self.session_type())),
        }
    }
}

impl Drop for SessionController {
    fn drop(&mut self) {
        self.cancellation_token.cancel();
    }
}

pub fn handle_channel_discovery_message(
    message: &Message,
    app_name: &ProtoName,
    session_id: u32,
    session_type: ProtoSessionType,
) -> Result<Message, SessionError> {
    let destination = message.get_slim_header().source.clone().unwrap();

    // the destination of the discovery message may be different from the name of
    // application itself. This can happen if the application subscribes to multiple
    // service names. So we can reply using as a source the destination name of
    // the discovery message but setting the application id
    let mut source = message.get_slim_header().destination.clone().unwrap();
    source.set_id(app_name.id());
    let msg_id = message.get_id();

    let slim_header = SlimHeader::new(
        source,
        destination,
        "",
        Some(SlimHeaderFlags::default().with_forward_to(message.get_incoming_conn())),
    );

    let msg = Message::builder()
        .with_slim_header(slim_header)
        .session_type(session_type)
        .session_message_type(ProtoSessionMessageType::DiscoveryReply)
        .session_id(session_id)
        .message_id(msg_id)
        .payload(CommandPayload::builder().discovery_reply().as_content())
        .build_publish()?;

    Ok(msg)
}

pub(crate) struct PendingStatusUpdate {
    pub(crate) message_id: u32,
    pub(crate) message_type: ProtoSessionMessageType,
    pub(crate) status: ParticipantState,
    pub(crate) ack_tx: Option<tokio::sync::oneshot::Sender<Result<(), SessionError>>>,
}

pub(crate) struct SessionControllerCommon<
    P,
    V,
    M = crate::subscription_manager::SubscriptionManager,
> where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
    M: crate::subscription_manager::SubscriptionOps,
{
    /// common session fields
    pub(crate) settings: SessionSettings<P, V, M>,

    /// sender for command messages
    pub(crate) sender: ControllerSender,

    /// participant is online/offline
    pub(crate) online: bool,

    /// pending status update contains the channel to notify the application when
    /// pause or resume actions are completed
    pub(crate) pending_status_update: Option<PendingStatusUpdate>,

    /// processing state
    pub(crate) processing_state: ProcessingState,

    /// Maps (kind, name, conn) → subscription_id for route/subscription tracking.
    subscription_ids: HashMap<(SubscriptionKind, ProtoName, u64), u64>,
}

/// Distinguishes route entries from subscription entries in the subscription_ids map.
/// Both can share the same `(Name, conn)` pair, so this enum prevents key collisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SubscriptionKind {
    /// A recv_from route (`set_route` / `remove_route`).
    Route,
    /// A forward_to subscription (`subscribe` / `unsubscribe`).
    Subscription,
}

impl<P, V, M> SessionControllerCommon<P, V, M>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
    M: crate::subscription_manager::SubscriptionOps,
{
    pub(crate) fn new(settings: SessionSettings<P, V, M>) -> Self {
        // Create the controller sender.
        let controller_sender = ControllerSender::new(
            settings.config.get_timer_settings(),
            settings.source.clone(),
            settings.config.session_type,
            settings.id,
            Some(HEARTBEAT_INTERVAL),
            settings.config.initiator,
            settings.tx_session.clone(),
        );

        SessionControllerCommon {
            settings,
            sender: controller_sender,
            online: true,
            pending_status_update: None,
            processing_state: ProcessingState::Active,
            subscription_ids: HashMap::new(),
        }
    }

    pub(crate) fn sign_control_messages(
        &self,
        output: &mut SessionOutput,
        identity_provider: &P,
    ) -> Result<(), SessionError> {
        for msg in &mut output.messages {
            if let OutboundMessage::ToSlim(m) = msg {
                sign_outbound_control_message(m, identity_provider)?;
            }
        }
        Ok(())
    }

    async fn await_subscription_ack(
        rx: tokio::sync::oneshot::Receiver<
            Result<(), crate::subscription_manager::SubscriptionAckError>,
        >,
    ) -> Result<(), SessionError> {
        crate::subscription_manager::SubscriptionManager::await_ack(rx)
            .await
            .map_err(SessionError::SubscriptionAckFailed)
    }

    pub(crate) async fn add_route(
        &mut self,
        name: ProtoName,
        conn: u64,
    ) -> Result<(), SessionError> {
        if name == self.settings.source.clone() {
            // We never add a route for ourselves
            return Ok(());
        }

        let source_proto = self.settings.source.clone();
        let (subscription_id, rx) = self
            .settings
            .subscription_manager
            .set_route(&source_proto, &name, conn)
            .await
            .map_err(SessionError::SubscriptionAckFailed)?;
        Self::await_subscription_ack(rx).await?;

        debug!(%name, %conn, %subscription_id, source = %self.settings.source, "route added");

        self.subscription_ids
            .insert((SubscriptionKind::Route, name, conn), subscription_id);

        Ok(())
    }

    pub(crate) async fn delete_route(
        &mut self,
        name: ProtoName,
        conn: u64,
    ) -> Result<(), SessionError> {
        if name == self.settings.source.clone() {
            // We never remove a route for ourselves
            return Ok(());
        }

        let key = (SubscriptionKind::Route, name, conn);
        let subscription_id = self.subscription_ids.remove(&key);
        let (_, name, conn) = key;
        match subscription_id {
            Some(subscription_id) => {
                let source_proto = self.settings.source.clone();
                let rx = self
                    .settings
                    .subscription_manager
                    .remove_route(&source_proto, &name, subscription_id, conn)
                    .await
                    .map_err(SessionError::SubscriptionAckFailed)?;

                Self::await_subscription_ack(rx).await?;
                tracing::debug!(%name, %conn, %subscription_id, "route deleted");
            }
            None => {
                tracing::warn!(
                    %name, %conn, io = %self.settings.source,
                    "no subscription_id found for route, skipping delete"
                );
            }
        }

        Ok(())
    }

    pub(crate) async fn add_subscription(
        &mut self,
        name: ProtoName,
        conn: u64,
    ) -> Result<(), SessionError> {
        let source_proto = self.settings.source.clone();
        let (subscription_id, rx) = self
            .settings
            .subscription_manager
            .subscribe(&source_proto, &name, Some(conn))
            .await
            .map_err(SessionError::SubscriptionAckFailed)?;

        Self::await_subscription_ack(rx).await?;

        debug!(%name, %conn, %subscription_id, "subscription added");

        self.subscription_ids.insert(
            (SubscriptionKind::Subscription, name, conn),
            subscription_id,
        );

        Ok(())
    }

    pub(crate) async fn delete_subscription(
        &mut self,
        name: ProtoName,
        conn: u64,
    ) -> Result<(), SessionError> {
        let key = (SubscriptionKind::Subscription, name, conn);
        let subscription_id = self.subscription_ids.remove(&key);
        let (_, name, conn) = key;
        match subscription_id {
            Some(subscription_id) => {
                let source_proto = self.settings.source.clone();
                let rx = self
                    .settings
                    .subscription_manager
                    .unsubscribe(&source_proto, &name, subscription_id, Some(conn))
                    .await
                    .map_err(SessionError::SubscriptionAckFailed)?;

                Self::await_subscription_ack(rx).await?;
                debug!(%name, %conn, %subscription_id, "subscription deleted");
            }
            None => {
                tracing::debug!(
                    %name, %conn,
                    "no subscription_id found for subscription, skipping delete"
                );
            }
        }

        Ok(())
    }

    pub(crate) fn create_control_message(
        &mut self,
        dst: &ProtoName,
        message_type: ProtoSessionMessageType,
        message_id: u32,
        payload: Content,
        broadcast: bool,
    ) -> Result<Message, SessionError> {
        let mut builder = Message::builder()
            .source(self.settings.source.clone())
            .destination(dst.clone())
            .identity("")
            .session_type(self.settings.config.session_type)
            .session_message_type(message_type)
            .session_id(self.settings.id)
            .message_id(message_id)
            .payload(payload);

        if broadcast {
            builder = builder.fanout(256);
        }

        let ret = builder.build_publish()?;

        Ok(ret)
    }

    /// Send control message without creating ack channel (for internal use by moderator)
    pub(crate) fn send_control_message(
        &mut self,
        dst: &ProtoName,
        message_type: ProtoSessionMessageType,
        message_id: u32,
        payload: Content,
        metadata: Option<HashMap<String, String>>,
        broadcast: bool,
    ) -> Result<SessionOutput, SessionError> {
        let mut msg =
            self.create_control_message(dst, message_type, message_id, payload, broadcast)?;
        if let Some(m) = metadata {
            msg.set_metadata_map(m);
        }
        self.sender.on_message(&msg)
    }
}

/// Mark participants that failed to ack as offline and return the list of
/// endpoints that the caller must remove via `remove_endpoint`.
///
/// When `reset_id` is true the participant name is stripped of its instance ID
/// before the `group_list` lookup (required by the moderator, which stores
/// names without an ID).
pub(crate) fn mark_missing_offline(
    group_list: &mut HashMap<ProtoName, Participant>,
    missing: &[ProtoName],
    reset_id: bool,
) -> Vec<ProtoName> {
    let mut to_remove = Vec::new();
    for participant in missing {
        debug!(%participant, "participant did not ack, marking offline");
        let key = if reset_id {
            let mut name = participant.clone();
            name.reset_id();
            name
        } else {
            participant.clone()
        };
        if let Some(entry) = group_list.get_mut(&key)
            && entry.status == ParticipantState::Online as i32
        {
            entry.status = ParticipantState::Offline as i32;
            to_remove.push(participant.clone());
        }
    }
    to_remove
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test: internal draining transition triggered by a leave request.
    // This test sends a LeaveRequest into a multicast participant session and then
    // verifies (indirectly) that subsequent messages are still accepted while the
    // session is transitioning, indicating that graceful draining has begun.
    // Removed broken test_internal_draining_via_leave_request (incompatible mock trait implementation)

    use crate::Direction;
    use crate::session_config::MlsSettings;
    use crate::subscription_manager::{SpySubscriptionManager, SubscriptionCall};
    use slim_auth::shared_secret::SharedSecret;

    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use tokio::time::timeout;
    use tracing_test::traced_test;

    const SHARED_SECRET: &str = "kjandjansdiasb8udaijdniasdaindasndasndasndasndasndasndasndas";

    #[derive(Clone, Copy, Debug)]
    enum RetrySignal {
        Timeout,
        Failure,
    }

    impl RetrySignal {
        fn for_message(&self, source: &ProtoName, id: u32) -> SessionMessage {
            match self {
                Self::Timeout => SessionMessage::TimerTimeout {
                    message_id: id,
                    message_type: ProtoSessionMessageType::RtxRequest,
                    name: source.name,
                    timeouts: 1,
                },
                Self::Failure => SessionMessage::TimerFailure {
                    message_id: id,
                    message_type: ProtoSessionMessageType::RtxRequest,
                    name: source.name,
                    timeouts: 3,
                },
            }
        }
    }

    fn test_identity() -> String {
        SharedSecret::new("test", SHARED_SECRET)
            .unwrap()
            .get_token()
            .unwrap()
    }

    /// Test helper to create a SessionController with common setup
    struct SessionControllerTestBuilder {
        session_id: u32,
        source: ProtoName,
        destination: ProtoName,
        control: ProtoName,
        session_type: ProtoSessionType,
        mls_settings: Option<MlsSettings>,
        initiator: bool,
        max_retries: Option<u32>,
        interval: Option<Duration>,
        metadata: HashMap<String, String>,
        graceful_shutdown_timeout: Option<Duration>,
    }

    impl SessionControllerTestBuilder {
        #[allow(dead_code)]
        fn new() -> Self {
            Self {
                session_id: 10,
                source: ProtoName::from_strings(["org", "ns", "source"]).with_id(1),
                destination: ProtoName::from_strings(["org", "ns", "dest"]).with_id(2),
                control: ProtoName::from_strings(["org", "ns", "dest"]).with_id(2),
                session_type: ProtoSessionType::PointToPoint,
                mls_settings: None,
                initiator: true,
                max_retries: Some(5),
                interval: Some(Duration::from_millis(200)),
                metadata: HashMap::new(),
                graceful_shutdown_timeout: Some(Duration::from_secs(10)),
            }
        }

        fn with_session_id(mut self, id: u32) -> Self {
            self.session_id = id;
            self
        }

        #[allow(dead_code)]
        fn with_source(mut self, source: ProtoName) -> Self {
            self.source = source;
            self
        }

        #[allow(dead_code)]
        fn with_destination(mut self, destination: ProtoName) -> Self {
            self.destination = destination;
            self
        }

        #[allow(dead_code)]
        fn with_control(mut self, control: ProtoName) -> Self {
            self.control = control;
            self
        }

        fn with_session_type(mut self, session_type: ProtoSessionType) -> Self {
            self.session_type = session_type;
            self
        }

        fn with_mls_enabled(mut self, enabled: bool) -> Self {
            self.mls_settings = if enabled {
                Some(MlsSettings::default())
            } else {
                None
            };
            self
        }

        fn with_initiator(mut self, initiator: bool) -> Self {
            self.initiator = initiator;
            self
        }

        fn with_metadata(mut self, metadata: HashMap<String, String>) -> Self {
            self.metadata = metadata;
            self
        }

        fn with_graceful_shutdown_timeout(mut self, timeout: Duration) -> Self {
            self.graceful_shutdown_timeout = Some(timeout);
            self
        }

        async fn build(
            self,
        ) -> (
            SessionController,
            tokio::sync::mpsc::Receiver<Result<Message, slim_datapath::Status>>,
            tokio::sync::mpsc::UnboundedReceiver<Result<Message, SessionError>>,
        ) {
            let config = SessionConfig {
                session_type: self.session_type,
                max_retries: self.max_retries,
                interval: self.interval,
                mls_settings: self.mls_settings,
                initiator: self.initiator,
                metadata: self.metadata,
            };

            let (tx_slim, rx_slim) = tokio::sync::mpsc::channel(10);
            let (tx_app, rx_app) = tokio::sync::mpsc::unbounded_channel();
            let (tx_session_layer, _rx_session_layer) = tokio::sync::mpsc::channel(10);

            let controller = SessionController::builder()
                .with_id(self.session_id)
                .with_source(self.source.clone())
                .with_destination(self.destination.clone())
                .with_control(self.control.clone())
                .with_config(config)
                .with_identity_provider(SharedSecret::new("test", SHARED_SECRET).unwrap())
                .with_identity_verifier(SharedSecret::new("test", SHARED_SECRET).unwrap())
                .with_slim_tx(tx_slim)
                .with_app_tx(tx_app)
                .with_tx_to_session_layer(tx_session_layer)
                .ready()
                .expect("failed to validate builder")
                .build()
                .await
                .expect("failed to build controller");

            (controller, rx_slim, rx_app)
        }

        async fn assert_recovered_gap_outputs(&self, recovery_type: ProtoSessionMessageType) {
            let mut settings = create_test_settings(None);
            settings.id = self.session_id;
            settings.source = self.source.clone();
            settings.destination = self.destination.clone();
            settings.config.session_type = self.session_type;
            settings.config.interval = Some(Duration::from_secs(60));
            settings.config.max_retries = Some(2);

            let (tx, rx) = tokio::sync::mpsc::channel(16);
            let (tx_slim, mut rx_slim) = tokio::sync::mpsc::channel(16);
            let (tx_app, mut rx_app) = tokio::sync::mpsc::unbounded_channel();
            settings.slim_tx = tx_slim;
            settings.app_tx = tx_app;
            settings.tx_session = tx.clone();
            let session = crate::session::Session::new(
                settings.id,
                settings.config.clone(),
                &settings.source,
                tx.clone(),
                Direction::Bidirectional,
            );
            let publish = |id, message_type| SessionMessage::OnMessage {
                message: Message::builder()
                    .source(self.destination.clone())
                    .destination(self.source.clone())
                    .incoming_conn(1)
                    .session_type(self.session_type)
                    .session_message_type(message_type)
                    .session_id(self.session_id)
                    .message_id(id)
                    .application_payload("test", vec![id as u8])
                    .build_publish()
                    .unwrap(),
                direction: MessageDirection::North,
                ack_tx: None,
            };
            let retry = |timeouts| SessionMessage::TimerTimeout {
                message_id: 2,
                message_type: ProtoSessionMessageType::RtxRequest,
                name: self.destination.name,
                timeouts,
            };

            // Queue the fault schedule before running the loop, without clock-based waits.
            for message in [
                publish(1, ProtoSessionMessageType::Msg),
                publish(3, ProtoSessionMessageType::Msg),
                retry(1),
                publish(2, recovery_type),
                retry(2),
                SessionMessage::TimerFailure {
                    message_id: 2,
                    message_type: ProtoSessionMessageType::RtxRequest,
                    name: self.destination.name,
                    timeouts: 3,
                },
                publish(2, ProtoSessionMessageType::Msg),
                publish(4, ProtoSessionMessageType::Msg),
                SessionMessage::StartDrain {
                    grace_period: Duration::from_secs(60),
                },
            ] {
                tx.try_send(message).unwrap();
            }

            SessionController::processing_loop(session, rx, CancellationToken::new(), settings)
                .await;

            let mut delivered = Vec::new();
            let mut errors = Vec::new();
            while let Ok(result) = rx_app.try_recv() {
                match result {
                    Ok(message) => delivered.push(message.get_id()),
                    Err(error) => errors.push(error),
                }
            }
            assert_eq!(delivered, vec![1, 2, 3, 4]);
            assert!(
                errors.is_empty(),
                "{:?} recovery via {:?} reported application errors: {:?}",
                self.session_type,
                recovery_type,
                errors
            );

            let mut retries = Vec::new();
            while let Ok(result) = rx_slim.try_recv() {
                let message = result.unwrap();
                if message.get_session_message_type() == ProtoSessionMessageType::RtxRequest {
                    retries.push(message.get_id());
                }
            }
            assert_eq!(retries, vec![2, 2]);
        }

        async fn assert_recovery_drains_remaining_gap(
            &self,
            recovery_type: ProtoSessionMessageType,
            stale_signals: &[RetrySignal],
            other_sender: bool,
            exhaust_remaining: bool,
        ) {
            let mut settings = create_test_settings(Some(Duration::from_secs(5)));
            settings.id = self.session_id;
            settings.source = self.source.clone();
            settings.destination = self.destination.clone();
            settings.config.session_type = self.session_type;
            settings.config.interval = Some(Duration::from_secs(60));
            settings.config.max_retries = Some(2);
            let pending_source = if other_sender {
                self.destination.clone().with_id(3)
            } else {
                self.destination.clone()
            };
            let pending_id = if other_sender { 2 } else { 4 };

            let (tx, rx) = tokio::sync::mpsc::channel(32);
            let (tx_slim, mut rx_slim) = tokio::sync::mpsc::channel(32);
            let (tx_app, mut rx_app) = tokio::sync::mpsc::unbounded_channel();
            settings.slim_tx = tx_slim;
            settings.app_tx = tx_app;
            settings.tx_session = tx.clone();
            let session = crate::session::Session::new(
                settings.id,
                settings.config.clone(),
                &settings.source,
                tx.clone(),
                Direction::Bidirectional,
            );
            let publish = |source: &ProtoName, id: u32, message_type| SessionMessage::OnMessage {
                message: Message::builder()
                    .source(source.clone())
                    .destination(self.source.clone())
                    .incoming_conn(1)
                    .session_type(self.session_type)
                    .session_message_type(message_type)
                    .session_id(self.session_id)
                    .message_id(id)
                    .application_payload("test", id.to_le_bytes().to_vec())
                    .build_publish()
                    .unwrap(),
                direction: MessageDirection::North,
                ack_tx: None,
            };

            tx.try_send(publish(&self.destination, 1, ProtoSessionMessageType::Msg))
                .unwrap();
            tx.try_send(publish(&self.destination, 3, ProtoSessionMessageType::Msg))
                .unwrap();
            if other_sender {
                for id in [1, 3] {
                    tx.try_send(publish(&pending_source, id, ProtoSessionMessageType::Msg))
                        .unwrap();
                }
            } else {
                tx.try_send(publish(&self.destination, 5, ProtoSessionMessageType::Msg))
                    .unwrap();
            }
            tx.try_send(publish(&self.destination, 2, recovery_type))
                .unwrap();
            tx.try_send(SessionMessage::StartDrain {
                grace_period: Duration::from_secs(5),
            })
            .unwrap();
            for signal in stale_signals {
                tx.try_send(signal.for_message(&self.destination, 2))
                    .unwrap();
            }
            if exhaust_remaining {
                tx.try_send(RetrySignal::Timeout.for_message(&pending_source, pending_id))
                    .unwrap();
                tx.try_send(RetrySignal::Failure.for_message(&pending_source, pending_id))
                    .unwrap();
            } else {
                tx.try_send(publish(
                    &pending_source,
                    pending_id,
                    ProtoSessionMessageType::RtxReply,
                ))
                .unwrap();
            }

            timeout(
                Duration::from_secs(10),
                SessionController::processing_loop(session, rx, CancellationToken::new(), settings),
            )
            .await
            .expect("receiver did not finish draining the queued schedule");

            let mut delivered: HashMap<ProtoName, Vec<u32>> = HashMap::new();
            let mut errors = Vec::new();
            while let Ok(result) = rx_app.try_recv() {
                match result {
                    Ok(message) => {
                        assert_eq!(
                            message
                                .get_payload()
                                .unwrap()
                                .as_application_payload()
                                .unwrap()
                                .blob,
                            message.get_id().to_le_bytes()
                        );
                        delivered
                            .entry(message.get_source())
                            .or_default()
                            .push(message.get_id());
                    }
                    Err(error) => errors.push(error),
                }
            }
            let only_first_gap_recovers = other_sender || exhaust_remaining;
            let expected_local = if only_first_gap_recovers {
                vec![1, 2, 3]
            } else {
                vec![1, 2, 3, 4, 5]
            };
            let local_messages = delivered.remove(&self.destination).unwrap();
            let local_exhaustion = exhaust_remaining && !other_sender;
            if local_exhaustion {
                // #2129/#2132 covers release behind exhaustion; this case checks retry ownership and drain.
                assert!(local_messages.starts_with(&expected_local));
            } else {
                assert_eq!(
                    local_messages, expected_local,
                    "{recovery_type:?} retirement with {stale_signals:?} during drain"
                );
            }
            if other_sender {
                let expected_remote = if exhaust_remaining {
                    vec![1]
                } else {
                    vec![1, 2, 3]
                };
                let remote_messages = delivered.remove(&pending_source).unwrap();
                if exhaust_remaining {
                    assert!(remote_messages.starts_with(&expected_remote));
                } else {
                    assert_eq!(remote_messages, expected_remote);
                }
            }
            assert!(delivered.is_empty());
            if exhaust_remaining {
                assert!(matches!(
                    errors.as_slice(),
                    [SessionError::MessageReceiveRetryFailed { id }] if *id == pending_id
                ));
            } else {
                assert!(
                    errors.is_empty(),
                    "unexpected application errors: {errors:?}"
                );
            }

            let mut retries = Vec::new();
            while let Ok(result) = rx_slim.try_recv() {
                let message = result.unwrap();
                if message.get_session_message_type() == ProtoSessionMessageType::RtxRequest {
                    retries.push((message.get_dst(), message.get_id()));
                }
            }
            let mut expected_retries = vec![
                (self.destination.clone(), 2),
                (pending_source.clone(), pending_id),
            ];
            if exhaust_remaining {
                expected_retries.push((pending_source, pending_id));
            }
            assert_eq!(retries, expected_retries);
        }
    }

    #[tokio::test]
    #[traced_test]
    async fn test_late_publish_recovery_does_not_report_receive_failure() {
        for session_type in [ProtoSessionType::PointToPoint, ProtoSessionType::Multicast] {
            SessionControllerTestBuilder::new()
                .with_session_type(session_type)
                .assert_recovered_gap_outputs(ProtoSessionMessageType::Msg)
                .await;
        }
    }

    #[tokio::test]
    #[traced_test]
    async fn test_recovered_rtx_timer_errors_are_ignored_while_active() {
        for session_type in [ProtoSessionType::PointToPoint, ProtoSessionType::Multicast] {
            SessionControllerTestBuilder::new()
                .with_session_type(session_type)
                .assert_recovered_gap_outputs(ProtoSessionMessageType::RtxReply)
                .await;
        }
    }

    #[tokio::test]
    async fn test_recovery_drain_normal_stale_timeout() {
        SessionControllerTestBuilder::new()
            .assert_recovery_drains_remaining_gap(
                ProtoSessionMessageType::Msg,
                &[RetrySignal::Timeout],
                false,
                false,
            )
            .await;
    }

    #[tokio::test]
    async fn test_recovery_drain_normal_stale_failure() {
        SessionControllerTestBuilder::new()
            .assert_recovery_drains_remaining_gap(
                ProtoSessionMessageType::Msg,
                &[RetrySignal::Failure],
                false,
                false,
            )
            .await;
    }

    #[tokio::test]
    async fn test_recovery_drain_rtx_stale_timeout() {
        SessionControllerTestBuilder::new()
            .assert_recovery_drains_remaining_gap(
                ProtoSessionMessageType::RtxReply,
                &[RetrySignal::Timeout],
                false,
                false,
            )
            .await;
    }

    #[tokio::test]
    async fn test_recovery_drain_rtx_stale_failure() {
        SessionControllerTestBuilder::new()
            .assert_recovery_drains_remaining_gap(
                ProtoSessionMessageType::RtxReply,
                &[RetrySignal::Failure],
                false,
                false,
            )
            .await;
    }

    #[tokio::test]
    async fn test_recovery_drain_duplicate_stale_signals() {
        for recovery_type in [
            ProtoSessionMessageType::Msg,
            ProtoSessionMessageType::RtxReply,
        ] {
            SessionControllerTestBuilder::new()
                .assert_recovery_drains_remaining_gap(
                    recovery_type,
                    &[
                        RetrySignal::Timeout,
                        RetrySignal::Timeout,
                        RetrySignal::Failure,
                        RetrySignal::Failure,
                        RetrySignal::Timeout,
                    ],
                    false,
                    false,
                )
                .await;
        }
    }

    #[tokio::test]
    async fn test_recovery_drain_without_stale_signals() {
        for recovery_type in [
            ProtoSessionMessageType::Msg,
            ProtoSessionMessageType::RtxReply,
        ] {
            SessionControllerTestBuilder::new()
                .assert_recovery_drains_remaining_gap(recovery_type, &[], false, false)
                .await;
        }
    }

    #[tokio::test]
    async fn test_recovery_drain_other_sender_keeps_pending_retry() {
        for recovery_type in [
            ProtoSessionMessageType::Msg,
            ProtoSessionMessageType::RtxReply,
        ] {
            SessionControllerTestBuilder::new()
                .with_session_type(ProtoSessionType::Multicast)
                .assert_recovery_drains_remaining_gap(
                    recovery_type,
                    &[RetrySignal::Timeout, RetrySignal::Failure],
                    true,
                    false,
                )
                .await;
        }
    }

    #[tokio::test]
    async fn test_recovery_drain_unresolved_gap_exhaustion() {
        for other_sender in [false, true] {
            SessionControllerTestBuilder::new()
                .with_session_type(ProtoSessionType::Multicast)
                .assert_recovery_drains_remaining_gap(
                    ProtoSessionMessageType::Msg,
                    &[],
                    other_sender,
                    true,
                )
                .await;
        }
    }

    #[tokio::test]
    async fn test_recovery_drain_stale_signals_preserve_real_exhaustion() {
        for recovery_type in [
            ProtoSessionMessageType::Msg,
            ProtoSessionMessageType::RtxReply,
        ] {
            for other_sender in [false, true] {
                SessionControllerTestBuilder::new()
                    .with_session_type(ProtoSessionType::Multicast)
                    .assert_recovery_drains_remaining_gap(
                        recovery_type,
                        &[RetrySignal::Timeout, RetrySignal::Failure],
                        other_sender,
                        true,
                    )
                    .await;
            }
        }
    }

    #[tokio::test]
    async fn test_session_controller_getters() {
        let mut metadata = HashMap::new();
        metadata.insert("key1".to_string(), "value1".to_string());

        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_id(42)
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .with_mls_enabled(true)
            .with_metadata(metadata)
            .build()
            .await;

        assert_eq!(controller.id(), 42);
        assert_eq!(
            controller.source(),
            &ProtoName::from_strings(["org", "ns", "source"]).with_id(1)
        );
        // For multicast sessions, destination uses the provided ID
        assert_eq!(
            controller.dst(),
            &ProtoName::from_strings(["org", "ns", "group"]).with_id(2)
        );
        assert_eq!(controller.session_type(), ProtoSessionType::Multicast);
        assert!(controller.is_initiator());
        assert_eq!(
            controller.metadata().get("key1"),
            Some(&"value1".to_string())
        );

        let retrieved_config = controller.session_config();
        assert_eq!(retrieved_config.session_type, ProtoSessionType::Multicast);
        assert_eq!(retrieved_config.max_retries, Some(5));
    }

    #[tokio::test]
    async fn test_publish_basic() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new().build().await;

        let target_name = ProtoName::from_strings(["org", "ns", "target"]);
        let payload = b"Hello World".to_vec();

        controller
            .publish(
                &target_name,
                payload.clone(),
                Some("test-type".to_string()),
                None,
            )
            .await
            .expect("publish should succeed");

        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test]
    async fn test_publish_to_specific_connection() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .build()
            .await;

        let target_name = ProtoName::from_strings(["org", "ns", "target"]);
        let payload = b"Hello to specific connection".to_vec();
        let connection_id = 123u64;

        controller
            .publish_to(
                &target_name,
                connection_id,
                payload.clone(),
                Some("test-type".to_string()),
                None,
            )
            .await
            .expect("publish_to should succeed");

        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test]
    async fn test_publish_with_metadata() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .build()
            .await;

        let target_name = ProtoName::from_strings(["org", "ns", "target"]);
        let payload = b"Hello with metadata".to_vec();

        let mut metadata = HashMap::new();
        metadata.insert("custom_key".to_string(), "custom_value".to_string());

        controller
            .publish(
                &target_name,
                payload.clone(),
                Some("test-type".to_string()),
                Some(metadata),
            )
            .await
            .expect("publish with metadata should succeed");

        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test]
    async fn test_invite_participant_in_multicast() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .build()
            .await;

        let participant = ProtoName::from_strings(["org", "ns", "participant"]);

        controller
            .invite_participant(&participant)
            .await
            .expect("invite should succeed");

        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test]
    async fn test_invite_participant_not_initiator_error() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .with_initiator(false)
            .build()
            .await;

        let participant = ProtoName::from_strings(["org", "ns", "new_participant"]);

        let result = controller.invite_participant(&participant).await;
        assert!(result.is_err_and(|e| matches!(e, SessionError::NotInitiator)));
    }

    #[tokio::test]
    async fn test_invite_participant_p2p_error() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::PointToPoint)
            .build()
            .await;

        let participant = ProtoName::from_strings(["org", "ns", "participant"]);

        let result = controller.invite_participant(&participant).await;
        assert!(result.is_err_and(|e| matches!(e, SessionError::CannotInviteToP2P)));
    }

    #[tokio::test]
    async fn test_remove_participant_in_multicast() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .build()
            .await;

        let participant = ProtoName::from_strings(["org", "ns", "participant"]);

        controller
            .remove_participant(&participant)
            .await
            .expect("remove should succeed");

        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test]
    async fn test_remove_participant_not_initiator_error() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .with_initiator(false)
            .build()
            .await;

        let participant = ProtoName::from_strings(["org", "ns", "participant"]);

        let result = controller.remove_participant(&participant).await;
        assert!(result.is_err_and(|e| matches!(e, SessionError::NotInitiator)));
    }

    #[tokio::test]
    async fn test_remove_participant_p2p_error() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::PointToPoint)
            .build()
            .await;

        let participant = ProtoName::from_strings(["org", "ns", "participant"]);

        let result = controller.remove_participant(&participant).await;
        assert!(result.is_err_and(|e| matches!(e, SessionError::CannotRemoveFromP2P)));
    }

    #[test]
    fn test_handle_channel_discovery_message() {
        let app_name = ProtoName::from_strings(["org", "ns", "app"]).with_id(100);
        let session_id = 42;

        let discovery_request = Message::builder()
            .source(ProtoName::from_strings(["org", "ns", "requester"]).with_id(1))
            .destination(ProtoName::from_strings(["org", "ns", "service"]))
            .identity(test_identity())
            .incoming_conn(999)
            .session_type(ProtoSessionType::Multicast)
            .session_message_type(ProtoSessionMessageType::DiscoveryRequest)
            .session_id(session_id)
            .message_id(123)
            .payload(CommandPayload::builder().discovery_request().as_content())
            .build_publish()
            .unwrap();

        let response = handle_channel_discovery_message(
            &discovery_request,
            &app_name,
            session_id,
            ProtoSessionType::Multicast,
        )
        .expect("should create discovery response");

        assert_eq!(
            response.get_session_message_type(),
            ProtoSessionMessageType::DiscoveryReply
        );
        assert_eq!(response.get_session_header().get_session_id(), session_id);
        assert_eq!(response.get_id(), 123);
        assert_eq!(
            response.get_dst(),
            ProtoName::from_strings(["org", "ns", "requester"]).with_id(1)
        );
        assert_eq!(response.get_slim_header().get_forward_to(), Some(999));
    }

    #[tokio::test]
    async fn test_controller_drop_cancels_processing() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new().build().await;

        let token = controller.cancellation_token.clone();
        assert!(!token.is_cancelled());

        drop(controller);

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn test_close_success() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_graceful_shutdown_timeout(std::time::Duration::from_secs(2))
            .build()
            .await;

        let token = controller.cancellation_token.clone();
        assert!(!token.is_cancelled());

        let handle = controller.close();
        assert!(handle.is_ok(), "got error {}", handle.unwrap_err());
        assert!(token.is_cancelled());

        // Wait for the handle to complete
        handle
            .unwrap()
            .await
            .expect("processing task should complete");
    }

    #[tokio::test]
    async fn test_close_already_closed() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new().build().await;

        // Leave once - should succeed
        let handle = controller.close();
        assert!(handle.is_ok());
        handle
            .unwrap()
            .await
            .expect("processing task should complete");

        // Leave again - should fail with appropriate error
        let result = controller.close();
        assert!(result.is_err());
        match result {
            Err(SessionError::SessionAlreadyClosed) => {
                // expected
            }
            _ => panic!("Expected SessionError::SessionAlreadyClosed"),
        }
    }

    #[tokio::test]
    async fn test_close_cancels_token_immediately() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new().build().await;

        let token = controller.cancellation_token.clone();

        // Verify token is not cancelled before close
        assert!(!token.is_cancelled());

        // Leave returns immediately after cancelling token
        let handle = controller.close();
        assert!(handle.is_ok());

        // Token should be cancelled immediately
        assert!(token.is_cancelled());

        // Wait for processing to complete
        handle.unwrap().await.expect("processing should complete");
    }

    #[tokio::test]
    async fn test_on_message_direction_north() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new().build().await;

        let test_message = Message::builder()
            .source(controller.dst().clone())
            .destination(controller.source().clone())
            .identity(test_identity())
            .session_type(ProtoSessionType::PointToPoint)
            .session_message_type(ProtoSessionMessageType::Msg)
            .session_id(controller.id())
            .message_id(1)
            .application_payload("test", b"test data".to_vec())
            .build_publish()
            .unwrap();

        let result = controller.on_message_from_slim(test_message).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_create_discovery_request() {
        let (controller, _rx_slim, _rx_app) = SessionControllerTestBuilder::new()
            .with_session_type(ProtoSessionType::Multicast)
            .with_destination(ProtoName::from_strings(["org", "ns", "group"]).with_id(2))
            .with_control(ProtoName::from_strings(["org", "ns", "group"]).with_id(3))
            .build()
            .await;

        let target = ProtoName::from_strings(["org", "ns", "target"]);
        let discovery_msg = controller
            .create_discovery_request(&target)
            .expect("should create discovery request");

        assert_eq!(discovery_msg.get_source(), *controller.source());
        assert_eq!(discovery_msg.get_dst(), target);
        assert_eq!(
            discovery_msg.get_session_message_type(),
            ProtoSessionMessageType::DiscoveryRequest
        );
        assert_eq!(
            discovery_msg.get_session_header().get_session_id(),
            controller.id()
        );
        assert_eq!(
            discovery_msg.get_session_type(),
            ProtoSessionType::Multicast
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_end_to_end_p2p() {
        let session_id = 10;
        let moderator_name = ProtoName::from_strings(["org", "ns", "moderator"]).with_id(1);
        let participant_name = ProtoName::from_strings(["org", "ns", "participant"]);
        let participant_name_id = ProtoName::from_strings(["org", "ns", "participant"]).with_id(1);
        // create a SessionModerator
        let (tx_slim_moderator, mut rx_slim_moderator) = tokio::sync::mpsc::channel(10);
        let (tx_app_moderator, _rx_app_moderator) = tokio::sync::mpsc::unbounded_channel();
        let (tx_session_layer_moderator, _rx_session_layer_moderator) =
            tokio::sync::mpsc::channel(10);

        let moderator_config = SessionConfig {
            session_type: slim_datapath::api::ProtoSessionType::PointToPoint,
            max_retries: Some(5),
            interval: Some(Duration::from_millis(1000)),
            mls_settings: Some(MlsSettings::default()),
            initiator: true,
            metadata: std::collections::HashMap::new(),
        };

        let (spy_moderator_mgr, mut rx_spy_moderator) = SpySubscriptionManager::new();
        let moderator = SessionController::builder()
            .with_id(session_id)
            .with_source(moderator_name.clone())
            .with_destination(participant_name.clone())
            .with_config(moderator_config)
            .with_identity_provider(SharedSecret::new("moderator", SHARED_SECRET).unwrap())
            .with_identity_verifier(SharedSecret::new("moderator", SHARED_SECRET).unwrap())
            .with_slim_tx(tx_slim_moderator.clone())
            .with_app_tx(tx_app_moderator.clone())
            .with_tx_to_session_layer(tx_session_layer_moderator)
            .with_subscription_manager(spy_moderator_mgr)
            .ready()
            .expect("failed to validate builder")
            .build()
            .await
            .unwrap();

        // create a SessionParticipant
        let (tx_slim_participant, mut rx_slim_participant) = tokio::sync::mpsc::channel(10);
        let (tx_app_participant, mut rx_app_participant) = tokio::sync::mpsc::unbounded_channel();
        let (tx_session_layer_participant, _rx_session_layer_participant) =
            tokio::sync::mpsc::channel(10);

        let participant_config = SessionConfig {
            session_type: slim_datapath::api::ProtoSessionType::PointToPoint,
            max_retries: Some(5),
            interval: Some(Duration::from_millis(200)),
            mls_settings: Some(MlsSettings::default()),
            initiator: false,
            metadata: std::collections::HashMap::new(),
        };

        let (spy_participant_mgr, mut rx_spy_participant) = SpySubscriptionManager::new();
        let participant = SessionController::builder()
            .with_id(session_id)
            .with_source(participant_name_id.clone())
            .with_destination(moderator_name.clone())
            .with_config(participant_config)
            .with_identity_provider(SharedSecret::new("participant", SHARED_SECRET).unwrap())
            .with_identity_verifier(SharedSecret::new("participant", SHARED_SECRET).unwrap())
            .with_slim_tx(tx_slim_participant.clone())
            .with_app_tx(tx_app_participant.clone())
            .with_tx_to_session_layer(tx_session_layer_participant)
            .with_subscription_manager(spy_participant_mgr)
            .ready()
            .expect("failed to validate builder")
            .build()
            .await
            .unwrap();

        let completion_handle = moderator
            .invite_participant_internal(&participant_name)
            .await
            .expect("error inviting participant");

        let received_discovery_request =
            timeout(Duration::from_millis(100), rx_slim_moderator.recv())
                .await
                .expect("timeout waiting for discovery request on moderator slim channel")
                .expect("channel closed")
                .expect("error in discovery request");

        assert_eq!(
            received_discovery_request.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::DiscoveryRequest
        );

        let discovery_msg_id = received_discovery_request.get_id();

        // create a discovery reply and call the on message on the moderator with the reply (direction north)
        let participant_auth = SharedSecret::new("participant", SHARED_SECRET).unwrap();
        let participant_token = participant_auth.get_token().unwrap();
        let mut discovery_reply = Message::builder()
            .source(participant_name_id.clone())
            .destination(moderator_name.clone())
            .identity(participant_token)
            .forward_to(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::DiscoveryReply)
            .session_id(session_id)
            .message_id(discovery_msg_id)
            .payload(CommandPayload::builder().discovery_reply().as_content())
            .build_publish()
            .unwrap();
        discovery_reply
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));
        crate::session_controller::sign_outbound_control_message(
            &mut discovery_reply,
            &participant_auth,
        )
        .unwrap();

        moderator
            .on_message_from_slim(discovery_reply)
            .await
            .expect("error processing discovery reply on moderator");

        // moderator sets route for participant after discovery reply
        assert_eq!(
            rx_spy_moderator.recv().await,
            Some(SubscriptionCall::SetRoute),
            "moderator should set route after discovery reply"
        );

        // check that a join request is received by slim
        let join_request = timeout(Duration::from_millis(100), rx_slim_moderator.recv())
            .await
            .expect("timeout waiting for join request on moderator slim channel")
            .expect("channel closed")
            .expect("error in join request");

        assert_eq!(
            join_request.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::JoinRequest
        );
        assert_eq!(join_request.get_dst(), participant_name_id);

        // call the on message on the participant side with the join request (direction north)
        let mut join_request_to_participant = join_request.clone();
        join_request_to_participant
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        participant
            .on_message_from_slim(join_request_to_participant)
            .await
            .expect("error processing join request on participant");

        // participant sets route for moderator after join request
        assert_eq!(
            rx_spy_participant.recv().await,
            Some(SubscriptionCall::SetRoute),
            "participant should set route after join request"
        );

        // check that a join reply is received by slim on the participant
        let join_reply = timeout(Duration::from_millis(100), rx_slim_participant.recv())
            .await
            .expect("timeout waiting for join reply on participant slim channel")
            .expect("channel closed")
            .expect("error in join reply");

        assert_eq!(
            join_reply.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::JoinReply
        );
        assert_eq!(join_reply.get_dst(), moderator_name);

        // call the on message on the moderator with the reply (direction north)
        let mut join_reply_to_moderator = join_reply.clone();
        join_reply_to_moderator
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        moderator
            .on_message_from_slim(join_reply_to_moderator)
            .await
            .expect("error processing join reply on moderator");

        // check that a welcome message is received by slim on the moderator
        let welcome_message = timeout(Duration::from_millis(100), rx_slim_moderator.recv())
            .await
            .expect("timeout waiting for welcome message on moderator slim channel")
            .expect("channel closed")
            .expect("error in welcome message");

        assert_eq!(
            welcome_message.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::GroupWelcome
        );
        assert_eq!(welcome_message.get_dst(), participant_name_id);

        // call the on message on the participant side with the welcome message (direction north)
        let mut welcome_to_participant = welcome_message.clone();
        welcome_to_participant
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        participant
            .on_message_from_slim(welcome_to_participant)
            .await
            .expect("error processing welcome message on participant");

        // check that an ack group is received by slim on the participant
        let ack_group = timeout(Duration::from_millis(100), rx_slim_participant.recv())
            .await
            .expect("timeout waiting for ack group on participant slim channel")
            .expect("channel closed")
            .expect("error in ack group");

        assert_eq!(
            ack_group.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::GroupAck
        );
        assert_eq!(ack_group.get_dst(), moderator_name);

        // call the on message on the moderator with the ack (direction north)
        let mut ack_to_moderator = ack_group.clone();
        ack_to_moderator
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        moderator
            .on_message_from_slim(ack_to_moderator)
            .await
            .expect("error processing ack group on moderator");

        // no other message should be sent
        let no_more_moderator = timeout(Duration::from_millis(100), rx_slim_moderator.recv()).await;
        assert!(
            no_more_moderator.is_err(),
            "Expected no more messages on moderator slim channel, received {:?}",
            no_more_moderator
                .ok()
                .and_then(|opt| opt)
                .and_then(|res| res.ok())
        );

        let no_more_participant =
            timeout(Duration::from_millis(100), rx_slim_participant.recv()).await;
        assert!(
            no_more_participant.is_err(),
            "Expected no more messages on participant slim channel"
        );

        // the completion handler should now be complete
        completion_handle.await.expect("error in completion handle");

        // create an application message using the participant name
        let app_data = b"Hello from moderator to participant".to_vec();
        let app_message = Message::builder()
            .source(moderator_name.clone())
            .destination(participant_name.clone())
            .identity(test_identity())
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
            .session_id(session_id)
            .message_id(1)
            .application_payload("test-app-data", app_data.clone())
            .build_publish()
            .unwrap();

        // call on message on the moderator (direction south)
        moderator
            .on_message_from_app(app_message)
            .await
            .expect("error sending application message from moderator");

        // check that message is received from slim with destination equal to participant name id
        let app_msg_to_slim = timeout(Duration::from_millis(100), rx_slim_moderator.recv())
            .await
            .expect("timeout waiting for application message on moderator slim channel")
            .expect("channel closed")
            .expect("error in application message");

        assert_eq!(app_msg_to_slim.get_dst(), participant_name_id);
        assert!(
            app_msg_to_slim.is_publish(),
            "message should be a publish message"
        );

        let app_msg_id = app_msg_to_slim.get_id();

        // call the on message on the participant (direction north)
        let mut app_msg_to_participant = app_msg_to_slim.clone();
        app_msg_to_participant
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        participant
            .on_message_from_slim(app_msg_to_participant)
            .await
            .expect("error processing application message on participant");

        // check that the message is received by the application
        let app_msg_received = timeout(Duration::from_millis(100), rx_app_participant.recv())
            .await
            .expect("timeout waiting for application message on participant app channel")
            .expect("channel closed")
            .expect("error in application message to app");

        assert_eq!(app_msg_received.get_source(), moderator_name);
        assert!(
            app_msg_received.is_publish(),
            "message should be a publish message"
        );

        let content = app_msg_received
            .get_payload()
            .unwrap()
            .as_application_payload()
            .unwrap()
            .blob
            .clone();
        assert_eq!(content, app_data);

        // check that an ack is sent to slim
        let ack_msg = timeout(Duration::from_millis(100), rx_slim_participant.recv())
            .await
            .expect("timeout waiting for ack on participant slim channel")
            .expect("channel closed")
            .expect("error in ack");

        assert_eq!(
            ack_msg.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::MsgAck,
            "message should be an ack"
        );
        assert_eq!(ack_msg.get_dst(), moderator_name);
        assert_eq!(ack_msg.get_id(), app_msg_id);

        // call the on message with the ack on the moderator
        let mut ack_to_moderator = ack_msg.clone();
        ack_to_moderator
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        moderator
            .on_message_from_slim(ack_to_moderator)
            .await
            .expect("error processing ack on moderator");

        // check that no other message is generated
        let no_more_moderator_after_ack =
            timeout(Duration::from_millis(100), rx_slim_moderator.recv()).await;
        assert!(
            no_more_moderator_after_ack.is_err(),
            "Expected no more messages on moderator slim channel after ack"
        );

        let no_more_participant_after_ack =
            timeout(Duration::from_millis(100), rx_slim_participant.recv()).await;
        assert!(
            no_more_participant_after_ack.is_err(),
            "Expected no more messages on participant slim channel after ack"
        );

        // create a leave request and send to moderator on message (direction south)
        let leave_request = Message::builder()
            .source(moderator_name.clone())
            .destination(participant_name.clone())
            .identity(test_identity())
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::LeaveRequest)
            .session_id(session_id)
            .message_id(rand::random::<u32>())
            .payload(CommandPayload::builder().leave_request().as_content())
            .build_publish()
            .unwrap();

        moderator
            .on_message_from_app(leave_request)
            .await
            .expect("error sending leave request");

        // check that the request is received by slim on the moderator
        let received_leave_request = timeout(Duration::from_millis(100), rx_slim_moderator.recv())
            .await
            .expect("timeout waiting for leave request on moderator slim channel")
            .expect("channel closed")
            .expect("error in leave request");

        assert_eq!(
            received_leave_request.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::LeaveRequest
        );
        assert_eq!(received_leave_request.get_dst(), participant_name_id);

        // send the request to the participant (direction north)
        let mut leave_request_to_participant = received_leave_request.clone();
        leave_request_to_participant
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        participant
            .on_message_from_slim(leave_request_to_participant)
            .await
            .expect("error processing leave request on participant");

        // get the leave reply on the participant slim
        let leave_reply = timeout(Duration::from_millis(100), rx_slim_participant.recv())
            .await
            .expect("timeout waiting for leave reply on participant slim channel")
            .expect("channel closed")
            .expect("error in leave reply");

        assert_eq!(
            leave_reply.get_session_message_type(),
            slim_datapath::api::ProtoSessionMessageType::LeaveReply
        );
        assert_eq!(leave_reply.get_dst(), moderator_name);

        // participant removes route after processing leave request
        assert_eq!(
            rx_spy_participant.recv().await,
            Some(SubscriptionCall::RemoveRoute),
            "participant should remove route after leave request"
        );

        // send the leave reply to the moderator on message (direction north)
        let mut leave_reply_to_moderator = leave_reply.clone();
        leave_reply_to_moderator
            .get_slim_header_mut()
            .set_incoming_conn(Some(1));

        moderator
            .on_message_from_slim(leave_reply_to_moderator)
            .await
            .expect("error processing leave reply on moderator");

        // moderator removes route after processing leave reply
        assert_eq!(
            rx_spy_moderator.recv().await,
            Some(SubscriptionCall::RemoveRoute),
            "moderator should remove route after leave reply"
        );

        // check that no other messages are generated by the moderator
        let no_more_moderator_final =
            timeout(Duration::from_millis(100), rx_slim_moderator.recv()).await;

        assert!(
            no_more_moderator_final.is_err(),
            "Expected no more messages on moderator slim channel after leave"
        );

        let no_more_participant_final =
            timeout(Duration::from_millis(100), rx_slim_participant.recv()).await;
        assert!(
            no_more_participant_final.is_err(),
            "Expected no more messages on participant slim channel after leave"
        );
    }

    // ============================================================================
    // Draining Tests
    #[traced_test]
    #[tokio::test]
    async fn test_internal_draining_via_processing_state_switch() {
        use super::*;
        use tokio::sync::mpsc;
        use tracing::debug;

        // Custom handler that flips processing_state to Draining after first normal message
        struct InternalDrainHandler {
            state: ProcessingState,
            messages: Vec<SessionMessage>,
            needs_drain: Arc<AtomicBool>,
        }

        impl InternalDrainHandler {
            fn new(needs_drain: Arc<AtomicBool>) -> Self {
                Self {
                    state: ProcessingState::Active,
                    messages: vec![],
                    needs_drain,
                }
            }
        }

        impl MessageHandler for InternalDrainHandler {
            async fn init(&mut self) -> Result<(), SessionError> {
                Ok(())
            }

            async fn on_message(
                &mut self,
                message: SessionMessage,
            ) -> Result<SessionOutput, SessionError> {
                debug!(?self.state, "internal-drain-handler received message");
                self.messages.push(message);

                // when we receive 2 messages, transition to draining state
                if self.messages.len() == 2 {
                    debug!("internal-drain-handler transitioning to draining");
                    self.state = ProcessingState::Draining;
                }

                Ok(SessionOutput::new())
            }

            fn needs_drain(&self) -> bool {
                self.needs_drain.load(std::sync::atomic::Ordering::SeqCst)
            }

            fn processing_state(&self) -> ProcessingState {
                self.state
            }

            async fn on_shutdown(&mut self) -> Result<(), SessionError> {
                debug!("shutdown called on handler");
                Ok(())
            }
        }

        // Build minimal SessionSettings
        let (tx_slim, _rx_slim) = mpsc::channel(8);
        let (tx_app, _rx_app) = mpsc::unbounded_channel();
        let (tx_session, rx_session) = mpsc::channel(32);
        let (tx_session_layer, _rx_session_layer) = mpsc::channel(8);

        let subscription_manager =
            crate::subscription_manager::SubscriptionManager::new(tx_slim.clone());
        let settings = SessionSettings {
            id: 999,
            generation: 0,
            source: ProtoName::from_strings(["org", "ns", "source"]).with_id(1),
            destination: ProtoName::from_strings(["org", "ns", "dest"]).with_id(2),
            control: ProtoName::from_strings(["org", "ns", "dest"]).with_id(2),
            config: SessionConfig {
                session_type: ProtoSessionType::PointToPoint,
                max_retries: Some(3),
                interval: Some(Duration::from_millis(150)),
                mls_settings: None,
                initiator: true,
                metadata: HashMap::new(),
            },
            direction: Direction::Bidirectional,
            slim_tx: tx_slim,
            app_tx: tx_app,
            tx_session: tx_session.clone(),
            tx_to_session_layer: tx_session_layer,
            identity_provider: SharedSecret::new("src", SHARED_SECRET).unwrap(),
            identity_verifier: SharedSecret::new("src", SHARED_SECRET).unwrap(),
            graceful_shutdown_timeout: Some(Duration::from_secs(10)),
            subscription_manager,
            service_id: String::new(),
            max_seen_control_message_ids_size:
                crate::session_settings::DEFAULT_MAX_SEEN_CONTROL_MESSAGE_IDS_SIZE,
            enforce_pqc: false,
            identity_binding: slim_auth::identity_binding::IdentityBinding::Warn,
            kv_store: None,
            group_storage: None,
        };

        let needs_drain = Arc::new(AtomicBool::new(true));
        let handler = InternalDrainHandler::new(needs_drain.clone());
        let cancellation_token = CancellationToken::new();
        let cancellation_token_clone = cancellation_token.clone();

        // Spawn processing loop without unnecessary cloning
        let processing_handle = tokio::spawn(async move {
            SessionController::processing_loop(
                handler,
                rx_session,
                cancellation_token_clone,
                settings,
            )
            .await
        });

        // Send first regular message
        tx_session
            .send(create_test_message(1, b"first".to_vec()))
            .await
            .expect("failed to send first message");

        tokio::time::sleep(Duration::from_millis(100)).await;

        assert!(logs_contain("internal-drain-handler received message"));

        // Send second message; this causes internal handler move to draining (active -> draining)
        tx_session
            .send(create_test_message(2, b"second".to_vec()))
            .await
            .expect("failed to send second message");

        tokio::time::sleep(Duration::from_millis(100)).await;

        assert!(logs_contain("internal-drain-handler received message"));

        assert!(logs_contain(
            "internal-drain-handler transitioning to draining"
        ));

        // Send a third message that should not be processed, as draining is active
        tx_session
            .send(create_test_message(3, b"third".to_vec()))
            .await
            .expect("failed to send third message");

        tokio::time::sleep(Duration::from_millis(100)).await;

        assert!(logs_contain(
            "session is draining, rejecting new messages from application"
        ));

        // set needs drain to false to allow shutdown to complete
        needs_drain.store(false, std::sync::atomic::Ordering::SeqCst);

        // trigger cancellation to exit processing loop
        cancellation_token.cancel();

        tokio::time::sleep(Duration::from_millis(100)).await;

        // Send a session message to trigger the shutdown process
        tx_session
            .send(SessionMessage::StartDrain {
                grace_period: std::time::Duration::from_millis(100),
            })
            .await
            .expect("failed to send timeout message");

        // Wait for processing loop to complete
        processing_handle.await.expect("processing loop panicked");
    }
    // ============================================================================

    /// Mock handler that tracks draining behavior
    struct DrainableHandler {
        messages_received: Arc<tokio::sync::Mutex<Vec<SessionMessage>>>,
        needs_drain: Arc<AtomicBool>,
        shutdown_called: Arc<tokio::sync::Mutex<bool>>,
        drain_delay: Option<Duration>,
    }

    impl DrainableHandler {
        fn new() -> Self {
            Self {
                messages_received: Arc::new(tokio::sync::Mutex::new(Vec::new())),
                needs_drain: Arc::new(AtomicBool::new(false)),
                shutdown_called: Arc::new(tokio::sync::Mutex::new(false)),
                drain_delay: None,
            }
        }

        fn with_needs_drain(self, needs_drain: bool) -> Self {
            self.needs_drain
                .store(needs_drain, std::sync::atomic::Ordering::SeqCst);
            self
        }

        #[allow(dead_code)]
        fn with_drain_delay(mut self, delay: Duration) -> Self {
            self.drain_delay = Some(delay);
            self
        }

        #[allow(dead_code)]
        async fn get_messages_count(&self) -> usize {
            self.messages_received.lock().await.len()
        }

        #[allow(dead_code)]
        async fn was_shutdown_called(&self) -> bool {
            *self.shutdown_called.lock().await
        }
    }

    impl MessageHandler for DrainableHandler {
        async fn init(&mut self) -> Result<(), SessionError> {
            Ok(())
        }

        async fn on_message(
            &mut self,
            message: SessionMessage,
        ) -> Result<SessionOutput, SessionError> {
            self.messages_received.lock().await.push(message);
            Ok(SessionOutput::new())
        }

        fn needs_drain(&self) -> bool {
            self.needs_drain.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn on_shutdown(&mut self) -> Result<(), SessionError> {
            if let Some(delay) = self.drain_delay {
                tokio::time::sleep(delay).await;
            }
            *self.shutdown_called.lock().await = true;
            Ok(())
        }
    }

    /// A JoinRequest from `org/ns/peer` carrying `peer`'s token, its header
    /// signed with `signer`'s key (or not signed at all).
    fn join_request(peer: &SharedSecret, signer: Option<&SharedSecret>) -> Message {
        let mut msg = Message::builder()
            .source(ProtoName::from_strings(["org", "ns", "peer"]).with_id(7))
            .destination(ProtoName::from_strings(["org", "ns", "test"]).with_id(1))
            .identity(peer.get_token().unwrap())
            .forward_to(0)
            .session_type(ProtoSessionType::PointToPoint)
            .session_message_type(ProtoSessionMessageType::JoinRequest)
            .session_id(1)
            .message_id(100)
            .payload(
                CommandPayload::builder()
                    .join_request(Some(3), Some(Duration::from_secs(1)), None, None, None)
                    .as_content(),
            )
            .build_publish()
            .unwrap();
        if let Some(signer) = signer {
            sign_outbound_control_message(&mut msg, signer).unwrap();
        }
        msg
    }

    async fn check_join_request(
        msg: &Message,
        mls: bool,
    ) -> (Result<(), SessionError>, Option<PeerIdentity>) {
        let mut settings = create_test_settings(None);
        if mls {
            settings.config.mls_settings = Some(MlsSettings::default());
        }
        let mut seen = LruCache::new(NonZeroUsize::new(8).unwrap());
        let peer_identity = OnceLock::new();
        let result = SessionController::verify_and_check_replay(
            msg,
            &settings,
            &mut seen,
            &peer_identity,
            &PeerIdentities::default(),
        )
        .await;
        (result, peer_identity.get().cloned())
    }

    #[tokio::test]
    async fn an_unsigned_join_request_is_rejected_even_without_mls() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        for mls in [false, true] {
            let (result, identity) = check_join_request(&join_request(&peer, None), mls).await;
            assert!(result.is_err(), "accepted with mls={mls}");
            assert_eq!(identity, None);
        }
    }

    #[tokio::test]
    async fn a_join_request_signed_with_another_key_is_rejected() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let impostor = SharedSecret::new("impostor", SHARED_SECRET).unwrap();
        let (result, identity) =
            check_join_request(&join_request(&peer, Some(&impostor)), false).await;
        assert!(result.is_err());
        assert_eq!(identity, None);
    }

    #[tokio::test]
    async fn a_verified_join_request_records_the_peer_only_with_mls() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let msg = join_request(&peer, Some(&peer));

        let (result, identity) = check_join_request(&msg, false).await;
        assert!(result.is_ok(), "rejected: {:?}", result.err());
        assert_eq!(identity, None);

        let (result, identity) = check_join_request(&msg, true).await;
        assert!(result.is_ok(), "rejected: {:?}", result.err());
        let identity = identity.expect("peer identity not recorded");
        assert_eq!(identity.subject(), peer.get_id().unwrap());
    }

    #[tokio::test]
    async fn an_ack_may_carry_the_id_of_a_request_its_sender_made() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let from_peer =
            |message_type| signed_from(&peer, own_name(&peer), message_type, join_payload());
        let request = from_peer(ProtoSessionMessageType::RejoinRequest);
        let ack = from_peer(ProtoSessionMessageType::GroupAck);

        let mut settings = create_test_settings(None);
        settings.config.mls_settings = Some(MlsSettings::default());
        let mut seen = LruCache::new(NonZeroUsize::new(8).unwrap());
        let peer_identity = OnceLock::new();
        let peers = PeerIdentities::default();

        for msg in [&request, &ack] {
            let result = SessionController::verify_and_check_replay(
                msg,
                &settings,
                &mut seen,
                &peer_identity,
                &peers,
            )
            .await;
            assert!(result.is_ok(), "{result:?}");
        }
        for msg in [&request, &ack] {
            let result = SessionController::verify_and_check_replay(
                msg,
                &settings,
                &mut seen,
                &peer_identity,
                &peers,
            )
            .await;
            assert!(
                matches!(result, Err(SessionError::ControlMessageReplay { .. })),
                "{result:?}"
            );
        }
    }

    /// `org/ns/peer` with the id `peer`'s identity derives.
    fn own_name(peer: &SharedSecret) -> ProtoName {
        ProtoName::from_strings(["org", "ns", "peer"])
            .with_id(name_id::app_id(&peer.get_id().unwrap()))
    }

    /// A control message from `source`, carrying `peer`'s token and signed
    /// with its key.
    fn signed_from(
        peer: &SharedSecret,
        source: ProtoName,
        message_type: ProtoSessionMessageType,
        payload: Content,
    ) -> Message {
        let mut msg = Message::builder()
            .source(source)
            .destination(ProtoName::from_strings(["org", "ns", "test"]).with_id(1))
            .identity(peer.get_token().unwrap())
            .forward_to(0)
            .session_type(ProtoSessionType::PointToPoint)
            .session_message_type(message_type)
            .session_id(1)
            .message_id(100)
            .payload(payload)
            .build_publish()
            .unwrap();
        sign_outbound_control_message(&mut msg, peer).unwrap();
        msg
    }

    fn join_payload() -> Content {
        CommandPayload::builder()
            .join_request(Some(3), Some(Duration::from_secs(1)), None, None, None)
            .as_content()
    }

    /// Check `msg` with identity binding `binding`, without MLS, in a
    /// multicast session on `channel` if given.
    async fn check_with_binding(
        msg: &Message,
        binding: IdentityBinding,
        channel: Option<(ProtoName, ProtoName)>,
    ) -> Result<(), SessionError> {
        let mut settings = create_test_settings(None);
        settings.identity_binding = binding;
        if let Some((data, control)) = channel {
            settings.config.session_type = ProtoSessionType::Multicast;
            settings.destination = data;
            settings.control = control;
        }
        let mut seen = LruCache::new(NonZeroUsize::new(8).unwrap());
        SessionController::verify_and_check_replay(
            msg,
            &settings,
            &mut seen,
            &OnceLock::new(),
            &PeerIdentities::default(),
        )
        .await
    }

    #[tokio::test]
    async fn a_control_message_must_come_from_the_name_id_its_identity_derives() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let honest = signed_from(
            &peer,
            own_name(&peer),
            ProtoSessionMessageType::JoinRequest,
            join_payload(),
        );
        let other_id = signed_from(
            &peer,
            ProtoName::from_strings(["org", "ns", "peer"]).with_id(7),
            ProtoSessionMessageType::JoinRequest,
            join_payload(),
        );

        for binding in [
            IdentityBinding::Off,
            IdentityBinding::Warn,
            IdentityBinding::Enforce,
        ] {
            let result = check_with_binding(&honest, binding, None).await;
            assert!(result.is_ok(), "{binding:?}: {result:?}");
        }
        assert!(
            check_with_binding(&other_id, IdentityBinding::Off, None)
                .await
                .is_ok()
        );
        assert!(
            check_with_binding(&other_id, IdentityBinding::Warn, None)
                .await
                .is_ok()
        );
        assert!(
            check_with_binding(&other_id, IdentityBinding::Enforce, None)
                .await
                .is_err()
        );
    }

    /// A shared-secret verifier that keeps the signer's key out of the claims and hands it
    /// out through `get_public_key` only, as a verifier with a did:key-like scheme would. With
    /// `Some(key)` it returns that key instead of the signer's.
    #[derive(Clone)]
    struct KeyNotInClaims(SharedSecret, Option<Vec<u8>>);

    impl KeyNotInClaims {
        fn without_pubkey(mut claims: Value) -> Value {
            if let Some(map) = claims.as_object_mut() {
                map.remove("pubkey");
                if let Some(custom) = map.get_mut("custom_claims").and_then(Value::as_object_mut) {
                    custom.remove("pubkey");
                }
            }
            claims
        }
    }

    impl slim_auth::traits::Verifier for KeyNotInClaims {
        async fn initialize(&mut self) -> Result<(), slim_auth::errors::AuthError> {
            Ok(())
        }
        fn verify(&self, token: impl AsRef<str>) -> Result<(), slim_auth::errors::AuthError> {
            self.0.verify(token)
        }
        fn get_claims<C>(&self, token: impl AsRef<str>) -> Result<C, slim_auth::errors::AuthError>
        where
            C: serde::de::DeserializeOwned + Send,
        {
            let claims: Value = self.0.get_claims(token)?;
            Ok(serde_json::from_value(Self::without_pubkey(claims))?)
        }
        async fn get_public_key(
            &self,
            token: impl AsRef<str> + Send,
        ) -> Result<Vec<u8>, slim_auth::errors::AuthError> {
            match &self.1 {
                Some(key) => Ok(key.clone()),
                None => self.0.get_public_key(token).await,
            }
        }
        fn get_subject(
            &self,
            token: impl AsRef<str>,
        ) -> Result<String, slim_auth::errors::AuthError> {
            self.0.get_subject(token)
        }
        fn verify_key_binding(
            &self,
            token: impl AsRef<str>,
            public_key: &[u8],
        ) -> Result<(), slim_auth::errors::AuthError> {
            self.0.verify_key_binding(token, public_key)
        }
    }

    /// The signature on a control message is checked with the key the verifier returns,
    /// not with a `pubkey` claim the session layer would read itself.
    #[tokio::test]
    async fn the_signers_key_comes_from_the_verifier_not_from_a_claim() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let mut msg = join_request(&peer, None);
        sign_outbound_control_message(&mut msg, &peer).unwrap();

        let verifier = KeyNotInClaims(peer.clone(), None);
        let claims: Value = slim_auth::traits::Verifier::get_claims(
            &verifier,
            msg.get_slim_header().get_identity(),
        )
        .unwrap();
        assert!(
            claims.get("pubkey").is_none(),
            "the test verifier hides the claim"
        );

        assert!(verify_identity(&msg, &verifier, true).await.is_ok());
    }

    /// It is the key the verifier returns that counts: another key than the signer's fails
    /// the signature check, though the token itself is valid.
    #[tokio::test]
    async fn a_key_other_than_the_signers_fails_verification() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let other = SharedSecret::new("other", SHARED_SECRET).unwrap();
        let mut msg = join_request(&peer, None);
        sign_outbound_control_message(&mut msg, &peer).unwrap();

        let other_key = other.get_signature_keys().unwrap().1;
        assert_ne!(other_key, peer.get_signature_keys().unwrap().1);
        let verifier = KeyNotInClaims(peer.clone(), Some(other_key));
        assert!(verify_identity(&msg, &verifier, true).await.is_err());
    }

    #[tokio::test]
    async fn a_control_messages_payload_and_metadata_are_signed() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let signed = || {
            let mut msg = join_request(&peer, None);
            msg.insert_metadata("app-key".to_string(), "app-value".to_string());
            sign_outbound_control_message(&mut msg, &peer).unwrap();
            msg
        };
        let payload_signed = |msg: Message| {
            let peer = peer.clone();
            async move {
                verify_identity(&msg, &peer, true)
                    .await
                    .map(|verified| verified.expect("no verified claims").payload_signed)
            }
        };

        assert!(payload_signed(signed()).await.unwrap());

        // Trace context a node adds in transit isn't signed.
        let mut traced = signed();
        traced.insert_metadata("traceparent".to_string(), "00-abc-def-01".to_string());
        assert!(payload_signed(traced).await.unwrap());

        // A changed payload or signed metadata entry fails verification.
        let mut changed_payload = signed();
        changed_payload.set_payload(
            CommandPayload::builder()
                .join_request(Some(9), Some(Duration::from_secs(9)), None, None, None)
                .as_content(),
        );
        assert!(payload_signed(changed_payload).await.is_err());
        let mut changed_metadata = signed();
        changed_metadata.insert_metadata("app-key".to_string(), "changed".to_string());
        assert!(payload_signed(changed_metadata).await.is_err());

        // Without a payload signature the header still verifies, unsigned.
        let mut header_only = signed();
        header_only.remove_metadata(PAYLOAD_SIG_KEY);
        assert!(!payload_signed(header_only).await.unwrap());
    }

    #[tokio::test]
    async fn an_unsigned_payload_is_dropped_only_under_enforce() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let mut header_only = signed_from(
            &peer,
            own_name(&peer),
            ProtoSessionMessageType::JoinRequest,
            join_payload(),
        );
        header_only.remove_metadata(PAYLOAD_SIG_KEY);

        let result = check_with_binding(&header_only, IdentityBinding::Warn, None).await;
        assert!(result.is_ok(), "{result:?}");
        let result = check_with_binding(&header_only, IdentityBinding::Enforce, None).await;
        assert!(result.is_err());
    }

    #[test]
    fn a_forged_sender_identity_is_removed_from_incoming_messages() {
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let forged = || {
            let mut msg = join_request(&peer, None);
            msg.insert_metadata(PEER_SUBJECT_KEY.to_string(), "someone-else".to_string());
            msg
        };
        let reserved = |msg: &SessionMessage| match msg {
            SessionMessage::OnMessage { message, .. } => {
                message.get_metadata(PEER_SUBJECT_KEY).cloned()
            }
            _ => unreachable!(),
        };

        let mut incoming = SessionMessage::OnMessage {
            message: forged(),
            direction: MessageDirection::North,
            ack_tx: None,
        };
        strip_reserved_metadata(&mut incoming);
        assert_eq!(reserved(&incoming), None);

        // Messages from the app are left alone.
        let mut outgoing = SessionMessage::OnMessage {
            message: forged(),
            direction: MessageDirection::South,
            ack_tx: None,
        };
        strip_reserved_metadata(&mut outgoing);
        assert_eq!(reserved(&outgoing).as_deref(), Some("someone-else"));
    }

    #[tokio::test]
    async fn without_mls_every_control_message_is_checked() {
        // Before identity binding, a DiscoveryReply was verified only with MLS.
        let peer = SharedSecret::new("peer", SHARED_SECRET).unwrap();
        let reply = |source| {
            signed_from(
                &peer,
                source,
                ProtoSessionMessageType::DiscoveryReply,
                CommandPayload::builder().discovery_reply().as_content(),
            )
        };
        let other_id = reply(ProtoName::from_strings(["org", "ns", "peer"]).with_id(7));
        assert!(
            check_with_binding(&other_id, IdentityBinding::Off, None)
                .await
                .is_ok()
        );
        assert!(
            check_with_binding(&other_id, IdentityBinding::Enforce, None)
                .await
                .is_err()
        );

        let honest = reply(own_name(&peer));
        assert!(
            check_with_binding(&honest, IdentityBinding::Enforce, None)
                .await
                .is_ok()
        );

        // Unsigned: refused only under enforce.
        let mut unsigned = reply(own_name(&peer));
        unsigned.get_slim_header_mut().e2e_header_sig = None;
        assert!(
            check_with_binding(&unsigned, IdentityBinding::Warn, None)
                .await
                .is_ok()
        );
        assert!(
            check_with_binding(&unsigned, IdentityBinding::Enforce, None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn an_invite_must_be_to_a_channel_its_moderator_derives() {
        let moderator = SharedSecret::new("moderator", SHARED_SECRET).unwrap();
        let channel_of = |sub: &str| {
            let (data, control) = name_id::channel_ids(sub, "org", "ns", "rfq").unwrap();
            let name = ProtoName::from_strings(["org", "ns", "rfq"]);
            (name.clone().with_id(data), name.with_id(control))
        };
        let invite = signed_from(
            &moderator,
            own_name(&moderator),
            ProtoSessionMessageType::JoinRequest,
            join_payload(),
        );
        let own = channel_of(&moderator.get_id().unwrap());
        let other = channel_of("someone-else");

        let result = check_with_binding(&invite, IdentityBinding::Enforce, Some(own)).await;
        assert!(result.is_ok(), "{result:?}");
        let result = check_with_binding(&invite, IdentityBinding::Warn, Some(other.clone())).await;
        assert!(result.is_ok(), "{result:?}");
        let result = check_with_binding(&invite, IdentityBinding::Enforce, Some(other)).await;
        assert!(result.is_err());
    }

    /// Helper to create test SessionSettings
    fn create_test_settings(
        graceful_shutdown_timeout: Option<Duration>,
    ) -> SessionSettings<SharedSecret, SharedSecret> {
        let (tx_slim, _rx_slim) = tokio::sync::mpsc::channel(10);
        let (tx_app, _rx_app) = tokio::sync::mpsc::unbounded_channel();
        let (tx_session, _rx_session) = tokio::sync::mpsc::channel(10);
        let (tx_session_layer, _rx_session_layer) = tokio::sync::mpsc::channel(10);

        let subscription_manager =
            crate::subscription_manager::SubscriptionManager::new(tx_slim.clone());
        SessionSettings {
            id: 1,
            generation: 0,
            source: ProtoName::from_strings(["org", "ns", "test"]).with_id(1),
            destination: ProtoName::from_strings(["org", "ns", "test"]).with_id(2),
            control: ProtoName::from_strings(["org", "ns", "test"]).with_id(2),
            config: SessionConfig {
                session_type: ProtoSessionType::PointToPoint,
                max_retries: Some(5),
                interval: Some(Duration::from_millis(200)),
                mls_settings: None,
                initiator: true,
                metadata: HashMap::new(),
            },
            direction: Direction::Bidirectional,
            slim_tx: tx_slim,
            app_tx: tx_app,
            tx_session,
            tx_to_session_layer: tx_session_layer,
            identity_provider: SharedSecret::new("test", SHARED_SECRET).unwrap(),
            identity_verifier: SharedSecret::new("test", SHARED_SECRET).unwrap(),
            graceful_shutdown_timeout,
            subscription_manager,
            service_id: String::new(),
            max_seen_control_message_ids_size:
                crate::session_settings::DEFAULT_MAX_SEEN_CONTROL_MESSAGE_IDS_SIZE,
            enforce_pqc: false,
            identity_binding: slim_auth::identity_binding::IdentityBinding::Warn,
            kv_store: None,
            group_storage: None,
        }
    }

    /// Helper to create a test message
    fn create_test_message(message_id: u32, payload: Vec<u8>) -> SessionMessage {
        SessionMessage::OnMessage {
            message: Message::builder()
                .source(ProtoName::from_strings(["org", "ns", "test"]).with_id(1))
                .destination(ProtoName::from_strings(["org", "ns", "test"]).with_id(2))
                .identity(test_identity())
                .forward_to(1)
                .session_type(ProtoSessionType::PointToPoint)
                .session_message_type(ProtoSessionMessageType::Msg)
                .session_id(1)
                .message_id(message_id)
                .application_payload("test", payload)
                .build_publish()
                .unwrap(),
            direction: MessageDirection::South,
            ack_tx: None,
        }
    }

    async fn count_on_messages(messages: &Arc<tokio::sync::Mutex<Vec<SessionMessage>>>) -> usize {
        let messages = messages.lock().await;
        messages
            .iter()
            .filter(|msg| matches!(msg, SessionMessage::OnMessage { .. }))
            .count()
    }

    /// Helper to spawn a processing loop and return the task handle
    fn spawn_processing_loop(
        handler: DrainableHandler,
        rx: tokio::sync::mpsc::Receiver<SessionMessage>,
        cancellation_token: CancellationToken,
        settings: SessionSettings<SharedSecret, SharedSecret>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            SessionController::processing_loop(handler, rx, cancellation_token, settings).await;
        })
    }

    #[tokio::test]
    async fn test_draining_processes_queued_messages() {
        let handler = DrainableHandler::new();
        let messages_received = handler.messages_received.clone();
        let shutdown_called = handler.shutdown_called.clone();

        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        let settings = create_test_settings(Some(Duration::from_secs(2)));
        let processing_task = spawn_processing_loop(handler, rx, cancellation_token, settings);

        // Send multiple messages before cancellation
        tx.send(create_test_message(1, vec![1, 2, 3]))
            .await
            .unwrap();
        tx.send(create_test_message(2, vec![4, 5, 6]))
            .await
            .unwrap();
        tx.send(create_test_message(3, vec![7, 8, 9]))
            .await
            .unwrap();

        // Give some time for messages to be queued
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Trigger cancellation
        token_clone.cancel();

        // Close the channel to signal no more messages
        drop(tx);

        // Wait for processing to complete
        timeout(Duration::from_secs(3), processing_task)
            .await
            .expect("timeout waiting for processing loop")
            .expect("processing loop panicked");

        // Verify all messages were processed
        let processed_messages = count_on_messages(&messages_received).await;
        assert_eq!(
            processed_messages, 3,
            "All queued messages should be processed during draining"
        );
        assert!(
            *shutdown_called.lock().await,
            "Shutdown should have been called"
        );
    }

    #[tokio::test]
    async fn test_draining_with_needs_drain_true() {
        let handler = DrainableHandler::new().with_needs_drain(true);
        let messages_received = handler.messages_received.clone();
        let shutdown_called = handler.shutdown_called.clone();

        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        let settings = create_test_settings(Some(Duration::from_secs(2)));
        let processing_task = spawn_processing_loop(handler, rx, cancellation_token, settings);

        // Send a message
        tx.send(create_test_message(1, vec![1, 2, 3]))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Trigger cancellation and close channel
        token_clone.cancel();
        drop(tx);

        // Wait for processing to complete (should wait for drain timeout)
        timeout(Duration::from_secs(3), processing_task)
            .await
            .expect("timeout waiting for processing loop")
            .expect("processing loop panicked");

        // Verify message was processed and shutdown was called
        let processed_messages = count_on_messages(&messages_received).await;
        assert_eq!(processed_messages, 1, "Message should be processed");
        assert!(
            *shutdown_called.lock().await,
            "Shutdown should have been called after draining"
        );
    }

    #[tokio::test]
    async fn test_draining_with_needs_drain_false() {
        let handler = DrainableHandler::new().with_needs_drain(false);
        let messages_received = handler.messages_received.clone();
        let shutdown_called = handler.shutdown_called.clone();

        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        let settings = create_test_settings(Some(Duration::from_secs(2)));

        let start_time = tokio::time::Instant::now();
        let processing_task = spawn_processing_loop(handler, rx, cancellation_token, settings);

        // Send a message
        tx.send(create_test_message(1, vec![1, 2, 3]))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Trigger cancellation and close channel
        token_clone.cancel();
        drop(tx);

        // Wait for processing to complete (should exit quickly)
        timeout(Duration::from_secs(1), processing_task)
            .await
            .expect("timeout waiting for processing loop")
            .expect("processing loop panicked");

        let elapsed = start_time.elapsed();

        // Verify message was processed and shutdown was called quickly
        let processed_messages = count_on_messages(&messages_received).await;
        assert_eq!(processed_messages, 1, "Message should be processed");
        assert!(
            *shutdown_called.lock().await,
            "Shutdown should have been called"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "Should exit quickly when no draining needed"
        );
    }

    #[tokio::test]
    async fn test_draining_timeout_enforced() {
        // Test that the timeout fires when draining takes too long with needs_drain=true
        let handler = DrainableHandler::new().with_needs_drain(true);

        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        let settings = create_test_settings(Some(Duration::from_millis(500)));
        let processing_task = spawn_processing_loop(handler, rx, cancellation_token, settings);

        // Give the processing loop a moment to start
        tokio::time::sleep(Duration::from_millis(50)).await;

        let start_time = tokio::time::Instant::now();

        // Trigger cancellation - this starts draining
        token_clone.cancel();

        // Keep sending messages to prevent channel from closing
        // This simulates a scenario where messages keep arriving during drain period
        let send_task = tokio::spawn(async move {
            for i in 0..10 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if tx
                    .send(create_test_message(i, vec![i as u8]))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        // Wait for processing to complete - should timeout after 500ms
        timeout(Duration::from_secs(2), processing_task)
            .await
            .expect("timeout waiting for processing loop")
            .expect("processing loop panicked");

        let elapsed = start_time.elapsed();

        // Verify timeout was enforced (should be around 500ms)
        assert!(
            elapsed >= Duration::from_millis(400),
            "Should wait at least close to the timeout period"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "Should respect the timeout and exit, not wait forever"
        );

        // Clean up the send task
        send_task.abort();
    }

    #[tokio::test]
    async fn test_draining_no_messages_in_queue() {
        let handler = DrainableHandler::new().with_needs_drain(true);
        let messages_received = handler.messages_received.clone();
        let shutdown_called = handler.shutdown_called.clone();

        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        let settings = create_test_settings(Some(Duration::from_secs(1)));
        let processing_task = spawn_processing_loop(handler, rx, cancellation_token, settings);

        // Trigger cancellation immediately without sending messages
        token_clone.cancel();
        drop(tx);

        // Wait for processing to complete
        timeout(Duration::from_secs(2), processing_task)
            .await
            .expect("timeout waiting for processing loop")
            .expect("processing loop panicked");

        // Verify no messages were processed but shutdown was called
        let processed_messages = count_on_messages(&messages_received).await;
        assert_eq!(processed_messages, 0, "No messages should be processed");
        assert!(
            *shutdown_called.lock().await,
            "Shutdown should still be called"
        );
    }

    #[tokio::test]
    async fn test_draining_messages_after_cancellation_processed() {
        let handler = DrainableHandler::new();
        let messages_received = handler.messages_received.clone();

        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        let settings = create_test_settings(Some(Duration::from_secs(2)));

        // Send messages before cancellation
        tx.send(create_test_message(1, vec![1, 2, 3]))
            .await
            .unwrap();
        tx.send(create_test_message(2, vec![4, 5, 6]))
            .await
            .unwrap();

        // Spawn the processing loop after messages are queued
        let processing_task = spawn_processing_loop(handler, rx, cancellation_token, settings);

        // Give a moment for processing to start
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Trigger cancellation while messages are in queue
        token_clone.cancel();

        // Close channel
        drop(tx);

        // Wait for processing to complete
        timeout(Duration::from_secs(3), processing_task)
            .await
            .expect("timeout waiting for processing loop")
            .expect("processing loop panicked");

        // Verify messages in queue when cancellation happened were still processed
        let processed_messages = count_on_messages(&messages_received).await;
        assert_eq!(
            processed_messages, 2,
            "Messages in queue during cancellation should be processed"
        );
    }
}
