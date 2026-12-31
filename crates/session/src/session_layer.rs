// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

// Standard library imports
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use display_error_chain::ErrorChainExt;
// Third-party crates
use parking_lot::{Mutex as SyncMutex, RwLock as SyncRwLock};
use rand::RngExt;

use tokio::sync::mpsc::Sender;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::{Instrument, debug, error, info, warn};

use slim_auth::identity_binding::IdentityBinding;
#[cfg(not(target_arch = "wasm32"))]
use slim_auth::traits::ExportedIdentity;
use slim_auth::traits::{TokenProvider, Verifier};
use slim_datapath::api::{
    EncodedName, NameId, ParticipantSettings, ProtoMessage as Message, ProtoName,
    ProtoSessionMessageType, ProtoSessionType,
};

use crate::common::SessionMessage;
use crate::completion_handle::CompletionHandle;
use crate::identity_check::binding_mismatch;
use crate::name_id;
use crate::notification::Notification;
use crate::peer_identity::PeerIdentity;
use crate::session_config::SessionConfig;
use crate::session_controller::{SessionController, VerifiedControl};
use crate::subscription_manager::SubscriptionManager;
use slim_persistence::{PersistenceConfig, SlimGroupStateStorage, SlimKvStore};
// Durable persistence is native-only; on wasm32 there is no restorable store.
#[cfg(not(target_arch = "wasm32"))]
use slim_persistence::PersistentStore;

// Local crate
use super::context::SessionContext;

use super::{SESSION_RANGE, SlimChannelSender};
use super::{SessionError, session_controller::handle_channel_discovery_message};

/// Default time a session built from a JoinRequest waits for its GroupWelcome.
///
/// Long enough for a moderator on the default timers to retry both the
/// JoinRequest and the GroupWelcome.
pub const DEFAULT_WELCOME_TIMEOUT: Duration = Duration::from_secs(60);

/// Direction enum for session creation
/// Indicates whether the session can send, receive, both, or neither data messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Send,          // Can only send data messages (shutdown_send: false, shutdown_receive: true)
    Recv,          // Can only receive data messages (shutdown_send: true, shutdown_receive: false)
    Bidirectional, // Can send and receive data messages (shutdown_send: false, shutdown_receive: false)
    None, // Neither send nor receive data messages (shutdown_send: true, shutdown_receive: true)
}

impl Direction {
    pub fn to_flags(self) -> (bool, bool) {
        match self {
            Direction::Send => (false, true),
            Direction::Recv => (true, false),
            Direction::Bidirectional => (false, false),
            Direction::None => (true, true),
        }
    }

    pub fn to_participant_settings(self) -> ParticipantSettings {
        match self {
            // None (absent) means true, so only set fields explicitly when false
            Direction::Send => ParticipantSettings {
                sends_data: true,
                receives_data: false,
            },
            Direction::Recv => ParticipantSettings {
                sends_data: false,
                receives_data: true,
            },
            Direction::Bidirectional => ParticipantSettings {
                sends_data: true,
                receives_data: true,
            },
            Direction::None => ParticipantSettings {
                sends_data: false,
                receives_data: false,
            },
        }
    }
}

/// SessionLayer manages sessions and their lifecycle
pub struct SessionLayer<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// Session pool
    pool: Arc<SyncRwLock<HashMap<u32, Arc<SessionController>>>>,

    /// Session ids being built. A session is built (and initialized) before it is
    /// inserted into the pool; the id is held here meanwhile, so that two builds
    /// for the same id cannot both run, and the one that loses never touches the
    /// persisted state or the pool entry of the one that wins.
    reserved_ids: Arc<SyncMutex<HashSet<u32>>>,

    /// Default name of the local app
    app_id: u128,

    /// Names registered by local app, keyed by encoded name (null id) → subscription_id
    app_names: SyncRwLock<HashMap<EncodedName, u64>>,

    /// Identity provider for the local app
    identity_provider: P,

    /// Identity verifier
    identity_verifier: V,

    /// ID of the local connection
    conn_id: u64,

    /// Tx channels
    tx_slim: SlimChannelSender,
    tx_app: Sender<Result<Notification, SessionError>>,

    /// Channel to clone on session creation
    tx_session: tokio::sync::mpsc::Sender<Result<SessionMessage, SessionError>>,

    /// map from session id to session context
    /// once a new session is created on reception of a join request, store it temporarily
    /// in this map waiting for the welcome message before notifying it to the application
    to_notify: Arc<SyncRwLock<HashMap<u32, SessionContext>>>,

    /// How long a session may wait in `to_notify` before it is closed.
    welcome_timeout: Duration,

    /// direction to use for the new sessions
    direction: Direction,

    /// Shared subscription manager — used by both this layer and all sessions it creates
    subscription_manager: SubscriptionManager,

    /// Service ID propagated into every session span
    service_id: String,

    /// Canonical PQC policy for MLS in every session created by this layer.
    enforce_pqc: bool,

    /// How strictly a sender's name is held to its verified identity, for the
    /// requests the layer checks before a session exists.
    identity_binding: IdentityBinding,

    /// Bounds concurrent identity verifications of DiscoveryRequests without a
    /// session. Caps the blast radius of an unknown-session flood with slow
    /// verifications.
    discovery_verify_slots: Arc<Semaphore>,

    /// Bounds concurrent session builds for JoinRequests without a session. Kept
    /// apart from the discovery slots, so a flood of one cannot starve the other,
    /// and smaller, since a build (MLS key generation) costs more.
    join_build_slots: Arc<Semaphore>,

    /// Encrypted session-record store, opened once at construction and shared
    /// (cloned) into every persistent session; also used by `restore_sessions`.
    kv_store: Option<SlimKvStore>,

    /// Shared MLS group-state store over the same encrypted DB file as
    /// `kv_store`, cloned into every persistent session.
    group_storage: Option<SlimGroupStateStorage>,
}

/// Reserve `id`, or `None` if a session with that id is in `pool` or being built.
fn reserve(
    pool: &SyncRwLock<HashMap<u32, Arc<SessionController>>>,
    reserved_ids: &Arc<SyncMutex<HashSet<u32>>>,
    id: u32,
) -> Option<IdReservation> {
    let pool = pool.read();
    let mut reserved = reserved_ids.lock();
    if pool.contains_key(&id) || !reserved.insert(id) {
        return None;
    }
    Some(IdReservation {
        reserved: reserved_ids.clone(),
        id,
    })
}

/// Holds a session id in [`SessionLayer::reserved_ids`] until dropped.
struct IdReservation {
    reserved: Arc<SyncMutex<HashSet<u32>>>,
    id: u32,
}

impl Drop for IdReservation {
    fn drop(&mut self) {
        self.reserved.lock().remove(&self.id);
    }
}

impl<P, V> SessionLayer<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    const DISCOVERY_VERIFY_SLOTS: usize = 128;
    const JOIN_BUILD_SLOTS: usize = 32;

    /// Create a new SessionLayer
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app_name: ProtoName,
        identity_provider: P,
        identity_verifier: V,
        conn_id: u64,
        tx_slim: SlimChannelSender,
        tx_app: Sender<Result<Notification, SessionError>>,
        direction: Direction,
        service_id: String,
        enforce_pqc: bool,
    ) -> Self {
        Self::new_with_persistence(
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
        )
    }

    /// Create a new SessionLayer with optional MLS/session persistence.
    ///
    /// When `persistence` is set, the encrypted session store is opened up front
    /// (keyed by the app identity) so both new sessions and `restore_sessions`
    /// share it. Opening failures are logged and degrade to no persistence
    /// rather than preventing the layer from starting.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_persistence(
        app_name: ProtoName,
        identity_provider: P,
        identity_verifier: V,
        conn_id: u64,
        tx_slim: SlimChannelSender,
        tx_app: Sender<Result<Notification, SessionError>>,
        direction: Direction,
        service_id: String,
        persistence: Option<PersistenceConfig>,
        enforce_pqc: bool,
    ) -> Self {
        // Open the store (restoring/persisting the app identity through it) and
        // build the layer from the resulting handles.
        let (identity_provider, group_storage, kv_store) =
            Self::open_persistent_store(&app_name, identity_provider, persistence.as_ref());
        Self::new_with_storage(
            app_name,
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
    }

    /// Build a session layer from already-opened persistence handles (or `None`
    /// for no persistence).
    ///
    /// This is the single-open seam: a caller (e.g. `App`) can open the store
    /// once via [`Self::open_persistent_store`], restore the app identity and
    /// derive the app id from it, then hand the handles in here — avoiding a
    /// second open of the same database.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_storage(
        app_name: ProtoName,
        identity_provider: P,
        identity_verifier: V,
        conn_id: u64,
        tx_slim: SlimChannelSender,
        tx_app: Sender<Result<Notification, SessionError>>,
        direction: Direction,
        service_id: String,
        group_storage: Option<SlimGroupStateStorage>,
        kv_store: Option<SlimKvStore>,
        enforce_pqc: bool,
    ) -> Self {
        let (tx_session, rx_session) = tokio::sync::mpsc::channel(16);

        let subscription_manager = SubscriptionManager::new(tx_slim.clone());

        let initial_key = Self::name_to_key(&app_name);
        let sl = SessionLayer {
            pool: Arc::new(SyncRwLock::new(HashMap::new())),
            reserved_ids: Arc::new(SyncMutex::new(HashSet::new())),
            app_id: app_name.id(),
            app_names: SyncRwLock::new(HashMap::from([(initial_key, 0)])),
            identity_provider,
            identity_verifier,
            conn_id,
            tx_slim,
            tx_app,
            tx_session,
            to_notify: Arc::new(SyncRwLock::new(HashMap::new())),
            welcome_timeout: DEFAULT_WELCOME_TIMEOUT,
            direction,
            subscription_manager,
            service_id,
            enforce_pqc,
            identity_binding: IdentityBinding::from_env(),
            discovery_verify_slots: Arc::new(Semaphore::new(Self::DISCOVERY_VERIFY_SLOTS)),
            join_build_slots: Arc::new(Semaphore::new(Self::JOIN_BUILD_SLOTS)),
            kv_store,
            group_storage,
        };

        sl.listen_from_sessions(rx_session);

        sl
    }

    /// Set how long a session built from a JoinRequest waits for its GroupWelcome
    /// before it is closed. Defaults to [`DEFAULT_WELCOME_TIMEOUT`].
    pub fn with_welcome_timeout(mut self, timeout: Duration) -> Self {
        self.welcome_timeout = timeout;
        self
    }

    pub fn tx_slim(&self) -> SlimChannelSender {
        self.tx_slim.clone()
    }

    pub fn subscription_manager(&self) -> SubscriptionManager {
        self.subscription_manager.clone()
    }

    pub fn tx_app(&self) -> Sender<Result<Notification, SessionError>> {
        self.tx_app.clone()
    }

    #[allow(dead_code)]
    pub fn conn_id(&self) -> u64 {
        self.conn_id
    }

    pub fn app_id(&self) -> u128 {
        self.app_id
    }

    /// Open the app's persistent store (keyed by the stable, id-less app name)
    /// and adopt or persist the app identity through it. Returns the (possibly
    /// restored) identity provider plus the group-state and session-record
    /// handles. Degrades to no persistence (provider unchanged) on failure, when
    /// persistence is disabled, or when the provider rejects the stored identity
    /// (the old store is then neither restored nor overwritten); on wasm32 it is
    /// always a no-op.
    ///
    /// Public so a caller (`App`) can open **once**, derive the app id from the
    /// restored identity, then hand the handles to [`Self::new_with_storage`] —
    /// avoiding a second open of the same database.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_persistent_store(
        app_name: &ProtoName,
        identity_provider: P,
        persistence: Option<&PersistenceConfig>,
    ) -> (P, Option<SlimGroupStateStorage>, Option<SlimKvStore>) {
        let Some(p) = persistence else {
            return (identity_provider, None, None);
        };
        // Only matters without an encryption key. If the provider cannot say, assume
        // the key is long-term: the safe answer.
        if p.encryption_key.is_none() {
            match identity_provider.holds_long_term_signing_key() {
                Ok(false) => {}
                Ok(true) => {
                    error!(
                        "a long-term signing key requires an encryption_key for persistence; persistence disabled"
                    );
                    return (identity_provider, None, None);
                }
                Err(e) => {
                    error!(
                        error = %e,
                        "cannot tell whether the signing key is long-term, so an encryption_key is required for persistence; persistence disabled"
                    );
                    return (identity_provider, None, None);
                }
            }
        }
        let store_key = Self::app_store_key(app_name);
        match PersistentStore::open(&p.path, &store_key, p.encryption_key.clone()) {
            Ok((group, kv)) => match Self::restore_app_identity(identity_provider, &kv) {
                Ok(p) => (p, Some(group), Some(kv)),
                Err(p) => (p, None, None),
            },
            Err(e) => {
                error!(error = %e, "failed to open persistence store; persistence disabled");
                (identity_provider, None, None)
            }
        }
    }

    /// wasm32: persistence is unsupported (a reload discards memory), so this is
    /// a no-op that returns the provider unchanged and no handles.
    #[cfg(target_arch = "wasm32")]
    pub fn open_persistent_store(
        app_name: &ProtoName,
        identity_provider: P,
        persistence: Option<&PersistenceConfig>,
    ) -> (P, Option<SlimGroupStateStorage>, Option<SlimKvStore>) {
        let _ = app_name;
        if persistence.is_some() {
            tracing::warn!(
                "session persistence is not supported on wasm32 (state is lost on reload); ignoring"
            );
        }
        (identity_provider, None, None)
    }

    /// Stable per-app store key derived from the app name (org/ns/type),
    /// ignoring the per-instance id, so a restarted app reopens the same store.
    #[cfg(not(target_arch = "wasm32"))]
    fn app_store_key(app_name: &ProtoName) -> String {
        let k = Self::name_to_key(app_name);
        format!(
            "{:016x}{:016x}{:016x}",
            k.component_0, k.component_1, k.component_2
        )
    }

    /// Adopt the persisted app identity into `identity_provider`, if one is
    /// stored. The identity is *saved* later — alongside session state, once the
    /// MLS layer has installed its ciphersuite-correct keypair (see
    /// `persist_app_identity`) — so we never persist the provider's initial
    /// placeholder keys here. Providers without a persistable identity, or a
    /// missing/corrupt record, leave the provider unchanged. `Err` carries the
    /// provider back when it rejects the stored identity as a different did:key.
    #[cfg(not(target_arch = "wasm32"))]
    fn restore_app_identity(identity_provider: P, kv: &SlimKvStore) -> Result<P, P> {
        match kv.get(crate::persistence::APP_IDENTITY_KEY) {
            Ok(Some(bytes)) => match serde_json::from_slice::<ExportedIdentity>(&bytes) {
                Ok(identity) => {
                    // `with_restored_identity` consumes the provider; keep a
                    // clone to fall back to if restore fails.
                    let fallback = identity_provider.clone();
                    match identity_provider.with_restored_identity(identity) {
                        Ok(restored) => {
                            debug!("restored persisted app identity");
                            Ok(restored)
                        }
                        // A custom provider that cannot restore keeps its fresh identity, and
                        // MLS would install a new key pair over the one the persisted groups
                        // were created with. Same outcome as a rejected identity.
                        Err(
                            e @ (slim_auth::errors::AuthError::IdentityMismatch(_)
                            | slim_auth::errors::AuthError::Custom(_)),
                        ) => {
                            error!(error = %e, "persisted app identity rejected; persistence disabled");
                            Err(fallback)
                        }
                        Err(e) => {
                            error!(error = %e, "failed to restore app identity; keeping current");
                            Ok(fallback)
                        }
                    }
                }
                Err(e) => {
                    error!(error = %e, "failed to decode app identity; keeping current");
                    Ok(identity_provider)
                }
            },
            Ok(None) => Ok(identity_provider),
            Err(e) => {
                error!(error = %e, "failed to read app identity; keeping current");
                Ok(identity_provider)
            }
        }
    }

    /// Build the HashMap key (EncodedName with null component_3) from a ProtoName.
    fn name_to_key(name: &ProtoName) -> EncodedName {
        let enc = name.name.as_ref().unwrap();
        EncodedName {
            component_0: enc.component_0,
            component_1: enc.component_1,
            component_2: enc.component_2,
            name_id: Some(NameId::from(NameId::NULL_COMPONENT)),
        }
    }

    pub fn add_app_name(&self, name: ProtoName, subscription_id: u64) {
        let key = Self::name_to_key(&name);
        self.app_names.write().insert(key, subscription_id);
    }

    pub fn remove_app_name(&self, name: &ProtoName) -> Option<u64> {
        let key = Self::name_to_key(name);
        let removed = self.app_names.write().remove(&key);
        if removed.is_none() {
            warn!(%name, "tried to remove unknown app name");
        }
        removed
    }

    fn get_local_name_for_session(&self, dst: ProtoName) -> Result<ProtoName, SessionError> {
        let key = Self::name_to_key(&dst);
        if self.app_names.read().contains_key(&key) {
            Ok(dst.with_id(self.app_id))
        } else {
            Err(SessionError::SubscriptionNotFound(Box::new(dst)))
        }
    }

    /// Get identity token from the identity provider
    pub fn get_identity_token(&self) -> Result<String, SessionError> {
        let token = self.identity_provider.get_token()?;
        Ok(token)
    }

    /// Public interface to create a new session
    #[tracing::instrument(skip_all, fields(service_id = %self.service_id))]
    pub async fn create_session(
        &self,
        session_config: SessionConfig,
        local_name: ProtoName,
        destination: ProtoName,
        id: Option<u32>,
    ) -> Result<(SessionContext, CompletionHandle), SessionError> {
        self.create_session_with_pin(session_config, local_name, destination, None, id)
            .await
    }

    /// [`Self::create_session`] for a point-to-point session that admits its
    /// peer only if it is verified as `expected_subject` (its DID, for a
    /// `did:key` identity). For a multicast session, pin each member with
    /// `SessionController::invite_participant_pinned` instead; a multicast
    /// config here is an error.
    #[tracing::instrument(skip_all, fields(service_id = %self.service_id))]
    pub async fn create_session_pinned(
        &self,
        session_config: SessionConfig,
        local_name: ProtoName,
        destination: ProtoName,
        expected_subject: impl Into<String>,
        id: Option<u32>,
    ) -> Result<(SessionContext, CompletionHandle), SessionError> {
        if session_config.session_type != ProtoSessionType::PointToPoint {
            return Err(SessionError::SessionTypeUnknown(
                session_config.session_type,
            ));
        }
        let pin = Some(expected_subject.into());
        self.create_session_with_pin(session_config, local_name, destination, pin, id)
            .await
    }

    async fn create_session_with_pin(
        &self,
        mut session_config: SessionConfig,
        local_name: ProtoName,
        destination: ProtoName,
        pin: Option<String>,
        id: Option<u32>,
    ) -> Result<(SessionContext, CompletionHandle), SessionError> {
        // Sanity check
        session_config.initiator = true;

        // Store values before they are moved
        let is_p2p = session_config.session_type == ProtoSessionType::PointToPoint;
        let destination_proto = destination.clone();

        let (dest_with_id, control_with_id) =
            if session_config.session_type == ProtoSessionType::Multicast {
                let token_id = self.identity_provider.get_id()?;

                let (c0, c1, c2) = destination.str_components();
                let (data_id, ctrl_id) = crate::name_id::channel_ids(&token_id, c0, c1, c2)
                    .ok_or(SessionError::SessionBuilderIncomplete)?;

                (
                    destination.clone().with_id(data_id),
                    destination.clone().with_id(ctrl_id),
                )
            } else {
                (destination.clone(), destination.clone())
            };

        let session = self
            .create_session_internal(
                session_config,
                local_name,
                dest_with_id,
                control_with_id,
                id,
            )
            .await?;

        // If session is p2p, initiate the discovery request now and return the ack
        // Otherwise, return an immediately resolved future
        let init_ack = if is_p2p {
            let controller = session
                .session()
                .upgrade()
                .ok_or(SessionError::SessionNotFound(u32::MAX))?;
            if let Some(subject) = pin {
                controller.pin_peer(&destination_proto, subject);
            }
            controller
                .invite_participant_internal(&destination_proto)
                .await
                .inspect_err(|_| {
                    // If invite_participant_internal fails, remove the session from the pool
                    let _ = self.remove_session(session.session_id());
                })?
        } else {
            // For non-P2P sessions, return an immediately resolved future
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = tx.send(Ok(()));
            CompletionHandle::from_oneshot_receiver(rx)
        };

        // return the session info and initialization ack
        Ok((session, init_ack))
    }

    /// Reserve `id` for a session that is about to be built, or `None` if a session
    /// with that id is in the pool or being built. The reservation is released on drop.
    fn reserve_id(&self, id: u32) -> Option<IdReservation> {
        reserve(&self.pool, &self.reserved_ids, id)
    }

    /// Create a new session and add it to the pool
    async fn create_session_internal(
        &self,
        session_config: SessionConfig,
        local_name: ProtoName,
        destination: ProtoName,
        control: ProtoName,
        id: Option<u32>,
    ) -> Result<SessionContext, SessionError> {
        // Pick the id and reserve it, so that nothing else builds a session with it
        // until this one is in the pool (or has failed).
        let reservation = match id {
            Some(id) => {
                // make sure provided id is in range
                if !SESSION_RANGE.contains(&id) {
                    return Err(SessionError::InvalidSessionId(id));
                }
                self.reserve_id(id)
                    .ok_or(SessionError::SessionIdAlreadyUsed(id))?
            }
            None => loop {
                // generate a new session ID in the SESSION_RANGE
                let candidate = rand::rng().random_range(SESSION_RANGE);
                if let Some(reservation) = self.reserve_id(candidate) {
                    break reservation;
                }
            },
        };

        self.build_session(
            session_config,
            local_name,
            destination,
            control,
            reservation,
        )
        .await
    }

    /// Builds a session under the reservation of its id and adds it to the pool.
    /// The reservation is released once the session is in the pool, or the build
    /// has failed.
    async fn build_session(
        &self,
        session_config: SessionConfig,
        local_name: ProtoName,
        destination: ProtoName,
        control: ProtoName,
        reservation: IdReservation,
    ) -> Result<SessionContext, SessionError> {
        let session_id = reservation.id;
        let _reservation = reservation;

        // Create app channel for this session
        let (app_tx, app_rx) = tokio::sync::mpsc::unbounded_channel();

        // Build the session controller with pre-computed destination and control names.
        // The builder forces DATA_CHANNEL_ID for multicast destinations. Async build,
        // so no locks are held.
        let mut builder = SessionController::builder()
            .with_id(session_id)
            .with_source(local_name.clone())
            .with_destination(destination.clone())
            .with_control(control.clone())
            .with_config(session_config.clone())
            .with_identity_provider(self.identity_provider.clone())
            .with_identity_verifier(self.identity_verifier.clone())
            .with_slim_tx(self.tx_slim.clone())
            .with_app_tx(app_tx)
            .with_tx_to_session_layer(self.tx_session.clone())
            .with_direction(self.direction)
            .with_subscription_manager(self.subscription_manager.clone())
            .with_service_id(self.service_id.clone())
            .with_enforce_pqc(self.enforce_pqc);

        // Share the persistence handles so the session can save its state.
        // Persistence is native-only; SlimKvStore is uninhabited on wasm32.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(store) = &self.kv_store {
            builder = builder.with_kv_store(store.clone());
        }
        if let Some(group) = &self.group_storage {
            builder = builder.with_group_storage(group.clone());
        }

        let builder = builder.ready()?;

        // Perform the async build operation without holding any lock
        let session_controller = Arc::new(builder.build().await?);

        // Reacquire lock to insert the session
        let mut pool = self.pool.write();

        // The reservation makes this impossible: every insert into the pool holds one.
        // Do not retry with another id. The controller built above would be dropped and
        // its loop would delete the session that owns this id.
        debug_assert!(
            !pool.contains_key(&session_id),
            "session id {session_id} was in the pool"
        );
        if pool.contains_key(&session_id) {
            error!(
                %session_id,
                "session ID was taken during insertion: this should not happen",
            );
            return Err(SessionError::SessionIdAlreadyUsed(session_id));
        }
        pool.insert(session_id, session_controller.clone());

        Ok(SessionContext::new(session_controller, app_rx))
    }

    /// Restore all persisted sessions from the encrypted store.
    ///
    /// Rebuilds each session's controller with its loaded MLS group and roster,
    /// re-establishes routing over `conn_id` — which must be the **live upstream
    /// connection** to the node (e.g. `Service::get_connection_id`), not the
    /// app's local connection — and inserts it into the pool, returning the
    /// restored session contexts. No-op (empty) when persistence is disabled.
    /// Individual failures are logged and skipped so one bad record does not
    /// block the rest.
    pub async fn restore_sessions(
        &self,
        conn_id: u64,
    ) -> Result<Vec<SessionContext>, SessionError> {
        let Some(kv) = self.kv_store.as_ref() else {
            return Ok(Vec::new());
        };

        let records = kv.list_prefix(crate::persistence::SESSION_KEY_PREFIX)?;
        let mut restored = Vec::with_capacity(records.len());

        for (key, bytes) in records {
            let record = match crate::persistence::PersistedSession::from_bytes(&bytes) {
                Ok(r) => r,
                Err(e) => {
                    error!(%key, error = %e.chain(), "skipping unreadable session record");
                    continue;
                }
            };
            let session_id = record.session_id;
            match self.restore_one(record, conn_id).await {
                Ok(ctx) => restored.push(ctx),
                Err(e) => error!(%session_id, error = %e.chain(), "failed to restore session"),
            }
        }

        Ok(restored)
    }

    /// Rebuild and register a single session from its persisted record,
    /// re-establishing routing over the live upstream connection `conn_id`.
    async fn restore_one(
        &self,
        record: crate::persistence::PersistedSession,
        conn_id: u64,
    ) -> Result<SessionContext, SessionError> {
        use crate::persistence::{decode_direction, decode_name};

        let session_id = record.session_id;
        let _reservation = self
            .reserve_id(session_id)
            .ok_or(SessionError::SessionIdAlreadyUsed(session_id))?;
        let source = decode_name(&record.source)?;
        let destination = decode_name(&record.destination)?;
        let control = decode_name(&record.control)?;
        let direction = decode_direction(record.direction);
        let config = record.config.clone().into_config();

        // App channel for this restored session.
        let (app_tx, app_rx) = tokio::sync::mpsc::unbounded_channel();

        let mut builder = SessionController::builder()
            .with_id(session_id)
            .with_source(source)
            .with_destination(destination)
            .with_control(control)
            .with_config(config)
            .with_identity_provider(self.identity_provider.clone())
            .with_identity_verifier(self.identity_verifier.clone())
            .with_slim_tx(self.tx_slim.clone())
            .with_app_tx(app_tx)
            .with_tx_to_session_layer(self.tx_session.clone())
            .with_direction(direction)
            .with_subscription_manager(self.subscription_manager.clone())
            .with_service_id(self.service_id.clone());
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(store) = &self.kv_store {
            builder = builder.with_kv_store(store.clone());
        }
        if let Some(group) = &self.group_storage {
            builder = builder.with_group_storage(group.clone());
        }
        let builder = builder.ready()?;

        let controller = Arc::new(builder.build_restored(&record, conn_id).await?);

        {
            let mut pool = self.pool.write();
            if pool.contains_key(&session_id) {
                return Err(SessionError::SessionIdAlreadyUsed(session_id));
            }
            pool.insert(session_id, controller.clone());
        }
        // Pool insertion must precede the rejoin: the online announcement's
        // acks/NACKs are routed back to the controller through the pool.

        // Announce that we are back online, but do NOT block restore on the
        // group's acknowledgement. While we were down the group may have
        // heartbeat-marked us offline and stopped including us, so we re-announce
        // (with our epoch) to be brought back in. Both roles do this: a
        // participant is re-included by the moderator, and a moderator's online
        // announcement brings participants' view of it back live.
        //
        // We fire the announcement and return: the restored session is already
        // usable (it defaults to online and its routes were re-registered above),
        // so there is nothing to wait for. Awaiting the ack here would stall
        // restore for the full rejoin retry budget (max_retries × interval,
        // e.g. 10 s) whenever the group is momentarily unresponsive or down.
        // Correctness is preserved asynchronously: `rejoin()` records the pending
        // status update before returning, so a later GroupAck confirms us and a
        // GroupNack (the group's membership/epoch advanced while we were gone)
        // drives the participant's rekey-based rejoin — and the heartbeat
        // re-announces us if this single send is lost. P2P sessions have no
        // rejoin. Only a failure to *send* is fatal to the restore.
        match controller.rejoin().await {
            Ok(_handle) => {}
            Err(SessionError::CannotRejoinP2P) => {}
            Err(e) => {
                warn!(%session_id, error = %e.chain(), "failed to send rejoin after restore; dropping session");
                // Route removal through DeleteSession (the single pool-removal
                // path) by terminating the just-restored controller.
                let _ = controller.terminate();
                return Err(e);
            }
        }

        Ok(SessionContext::new(controller, app_rx))
    }

    pub fn listen_from_sessions(
        &self,
        mut rx_session: tokio::sync::mpsc::Receiver<Result<SessionMessage, SessionError>>,
    ) {
        let pool_clone = self.pool.clone();
        let reserved_ids = self.reserved_ids.clone();
        let to_notify = self.to_notify.clone();
        // Cloned so a session teardown can also drop its persisted footprint.
        let kv_store = self.kv_store.clone();
        let group_storage = self.group_storage.clone();
        let sessions_span = tracing::info_span!(parent: None, "listen_from_sessions", service_id = %self.service_id);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    next = rx_session.recv() => {
                        match next {
                            Some(Ok(SessionMessage::DeleteSession { session_id, generation })) => {
                                debug!(%session_id, generation, "received closing signal, cancel session from the pool");
                                // Whoever owns the id now is the only one that may delete
                                // its footprint. A controller sends this twice on a
                                // participant leave (as soon as the leave is accepted, and
                                // when its loop ends), so the second can arrive after the
                                // id was reused.
                                let owner = pool_clone
                                    .read()
                                    .get(&session_id)
                                    .map(|controller| controller.generation());
                                // Held while the footprint of an id that is not in the pool
                                // is deleted, so that no session can be built on the id
                                // meanwhile.
                                let _reservation;
                                match owner {
                                    Some(owner) if owner != generation => {
                                        debug!(%session_id, "id belongs to a newer session, ignoring");
                                        continue;
                                    }
                                    Some(_) => {}
                                    None => match reserve(&pool_clone, &reserved_ids, session_id) {
                                        Some(reservation) => _reservation = reservation,
                                        None => {
                                            debug!(%session_id, "id is being reused, ignoring");
                                            continue;
                                        }
                                    },
                                }
                                // A DeleteSession is only sent on a permanent
                                // teardown (hard close or group leave), never on
                                // a graceful shutdown, so it is safe to drop the
                                // session's whole persistent footprint here — its
                                // MLS group state and its session record — so it
                                // is not restored on the next start.
                                if let Some(kv) = &kv_store {
                                    let key = crate::persistence::session_key(session_id);
                                    // Delete the MLS group state first: the group
                                    // id lives in the session record we are about
                                    // to remove, so read it before deleting.
                                    if let Some(gs) = &group_storage
                                        && let Ok(Some(bytes)) = kv.get(&key)
                                        && let Ok(record) =
                                            crate::persistence::PersistedSession::from_bytes(&bytes)
                                        && let Some(group_id) = record.group_id
                                        && let Err(e) = gs.delete_group(&group_id)
                                    {
                                        warn!(%session_id, error = %e.chain(), "failed to delete MLS group state");
                                    }
                                    if let Err(e) = kv.delete(&key) {
                                        warn!(%session_id, error = %e.chain(), "failed to delete persisted session record");
                                    }
                                }
                                // Only now free the id (if it is in the pool): until then no
                                // session can reserve it.
                                if owner.is_some() {
                                    to_notify.write().remove(&session_id);
                                    pool_clone.write().remove(&session_id);
                                }
                            }
                            Some(Ok(m)) => {
                                error!(?m, "received unexpected message");
                            }
                            Some(Err(e)) => {
                                warn!(error = %e.chain(), "error from session");
                            }
                            None => {
                                // All senders dropped; exit loop.
                                break;
                            }
                        }
                    }
                }
            }
        }.instrument(sessions_span));
    }

    /// Remove a session from the pool and return a handle to optionally wait on
    #[tracing::instrument(skip_all, fields(service_id = %self.service_id, session_id = id))]
    pub fn remove_session(&self, id: u32) -> Result<CompletionHandle, SessionError> {
        debug!(%id, "try to remove session");
        // get the read lock
        let binding = self.pool.read();
        let session = binding.get(&id).ok_or(SessionError::SessionNotFound(id))?;

        // hard close: cancel the processing loop and return a handle to wait on
        session.terminate()
    }

    /// Clear all sessions and return completion handles to await on
    pub fn clear_all_sessions(&self) -> HashMap<u32, Result<CompletionHandle, SessionError>> {
        // Terminate each session. Terminating cancels the processing loop, which
        // emits `DeleteSession` — the single path that removes a session from the
        // pool (and deletes its persisted footprint); we do not touch the pool
        // directly here. `terminate` is synchronous and never re-enters the pool
        // lock, so iterating under the read lock is safe.
        self.pool
            .read()
            .iter()
            .map(|(id, session)| (*id, session.terminate()))
            .collect()
    }

    /// Handle an error coming from SLIM. Forward it to the corresponding session.
    #[tracing::instrument(skip_all, fields(service_id = %self.service_id))]
    pub async fn handle_error_from_slim(&self, error: SessionError) -> Result<(), SessionError> {
        // Extract context and session ID from the error
        let Some(session_ctx) = error.session_context() else {
            debug!(
                error = %error.chain(),
                "received error without session context in handle_error_from_slim",
            );
            return Ok(());
        };

        let session_id = session_ctx.session_id;
        let session_controller = self.pool.read().get(&session_id).cloned();

        if let Some(controller) = session_controller {
            debug!(
                error = %error.chain(),
                session_id = %session_id,
                "received error from SLIM for session id",
            );

            // pass the error to the session
            return controller.on_error_message_from_slim(error).await;
        }

        debug!(
            error = %error.chain(),
            "received error from SLIM for unknown session id",
        );

        Ok(())
    }

    /// Handle a message from the message processor, and pass it to the
    /// corresponding session
    #[tracing::instrument(skip_all, fields(service_id = %self.service_id))]
    pub async fn handle_message_from_slim(
        self: &Arc<Self>,
        message: Message,
    ) -> Result<(), SessionError> {
        tracing::trace!(
            msg_type = %message.get_session_message_type().as_str_name(),
            session_id = %message.get_id(),
            "received message from SLIM",
        );

        let (id, session_type, session_message_type) = {
            let header = message.get_session_header();
            (
                header.session_id,
                header.session_type(),
                header.session_message_type(),
            )
        };

        // Fast path: known session — route to its controller. The controller's
        // processing loop verifies identity in its own task, so sessions don't
        // serialize behind each other.
        let session_controller = self.pool.read().get(&id).cloned();
        if let Some(controller) = session_controller {
            controller.on_message_from_slim(message).await?;

            if session_message_type == ProtoSessionMessageType::GroupWelcome {
                let new_session = self
                    .to_notify
                    .write()
                    .remove(&id)
                    .ok_or(SessionError::NewSessionSendFailed)?;
                return self
                    .tx_app
                    .send(Ok(Notification::NewSession(new_session)))
                    .await
                    .map_err(|_e| SessionError::NewSessionSendFailed);
            }

            return Ok(());
        }

        // Slow path: no session yet. JoinRequest builds the session off-task (its
        // MLS setup must not stall this loop), once its sender is verified there;
        // the new controller verifies it again and owns replay protection.
        // Stateless DiscoveryRequest is verified off-task before replying.
        // Everything else is dropped.
        match session_message_type {
            ProtoSessionMessageType::JoinRequest => {
                self.handle_join_request(message, id, session_type)
            }
            ProtoSessionMessageType::DiscoveryRequest => {
                self.handle_discovery_request(message, id, session_type)
            }
            _ => {
                tracing::debug!(?message, "received channel message with unknown session id");
                Ok(())
            }
        }
    }

    /// Counts a message dropped before its session exists, by type and reason.
    fn count_dropped_pre_session_message(msg_type: ProtoSessionMessageType, reason: &'static str) {
        info!(
            telemetry = true,
            monotonic_counter.num_dropped_pre_session_messages = 1,
            msg_type = msg_type.as_str_name(),
            reason
        );
    }

    /// Takes a slot without waiting, so a flood of messages from unverified senders
    /// cannot queue tasks. `None` means the message is to be dropped; the drop is
    /// counted.
    fn try_take_pre_session_slot(
        slots: &Arc<Semaphore>,
        id: u32,
        msg_type: ProtoSessionMessageType,
    ) -> Option<OwnedSemaphorePermit> {
        match slots.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(error) => {
                let name = msg_type.as_str_name();
                debug!(%id, %error, msg_type = %name, "dropping pre-session message: no slot available");
                Self::count_dropped_pre_session_message(msg_type, "no_slot");
                None
            }
        }
    }

    /// Verifies the sender and replies on its own task. A full slot pool drops the
    /// request before spawning; the moderator retransmits it up to `max_retries`
    /// times.
    fn handle_discovery_request(
        self: &Arc<Self>,
        message: Message,
        id: u32,
        session_type: ProtoSessionType,
    ) -> Result<(), SessionError> {
        let Some(permit) = Self::try_take_pre_session_slot(
            &self.discovery_verify_slots,
            id,
            ProtoSessionMessageType::DiscoveryRequest,
        ) else {
            return Ok(());
        };

        let layer = self.clone();
        tokio::spawn(async move {
            let _permit = permit;

            // For Discovery messages header validation is always turned on because at this
            // point there is no Session to collect the MlsSettings from.
            let claims = match crate::session_controller::verify_identity(
                &message,
                &layer.identity_verifier,
                true,
            )
            .await
            {
                Ok(claims) => claims,
                Err(e) => {
                    debug!(
                        %id,
                        error = %e.chain(),
                        "dropping discovery request: identity verification failed",
                    );
                    Self::count_dropped_pre_session_message(
                        ProtoSessionMessageType::DiscoveryRequest,
                        "verification_failed",
                    );
                    return;
                }
            };

            // The inviter's name id must be the one its identity derives, and
            // its payload signed.
            let mode = layer.identity_binding;
            if let Some(verified) = &claims
                && let Some(identity) = PeerIdentity::from_claims(&verified.claims)
            {
                let sub = identity.subject();
                if message.get_source().id() != name_id::app_id(sub)
                    && binding_mismatch(
                        mode,
                        "discovery request from a name id its verified identity doesn't derive",
                        &message,
                        Some(sub),
                    )
                {
                    Self::count_dropped_pre_session_message(
                        ProtoSessionMessageType::DiscoveryRequest,
                        "identity_binding",
                    );
                    return;
                }
                if !verified.payload_signed
                    && binding_mismatch(
                        mode,
                        "discovery request whose payload isn't signed",
                        &message,
                        Some(sub),
                    )
                {
                    Self::count_dropped_pre_session_message(
                        ProtoSessionMessageType::DiscoveryRequest,
                        "identity_binding",
                    );
                    return;
                }
            }

            if let Err(e) = layer
                .process_discovery_request(message, id, session_type)
                .await
            {
                let err = e.chain();
                debug!(error = %err, "error handling discovery request");
            }
        });

        Ok(())
    }

    async fn process_discovery_request(
        &self,
        message: Message,
        id: u32,
        session_type: ProtoSessionType,
    ) -> Result<(), SessionError> {
        let local_name = self.get_local_name_for_session(message.get_slim_header().get_dst())?;
        let mut reply = handle_channel_discovery_message(&message, &local_name, id, session_type)?;
        let identity = self.identity_provider.get_token()?;
        reply.get_slim_header_mut().set_identity(identity);
        crate::session_controller::sign_outbound_control_message(
            &mut reply,
            &self.identity_provider,
        )?;
        if let Err(e) = self.tx_slim.send(Ok(reply)).await {
            debug!(error = %e.chain(), "error sending discovery reply");
        }
        Ok(())
    }

    /// Builds the session on its own task, so the receive loop is not held while its
    /// MLS state is created (key generation and a foreign provider's callbacks, on
    /// first use). The sender is verified on that task before the build. The checks
    /// that cost nothing come first: the id must be in range and not taken, and it
    /// is reserved from then on, so a repeated JoinRequest meanwhile is dropped. The
    /// number of concurrent verifications and builds is bounded by the join build
    /// slots. A full slot pool drops the request before spawning, rather than
    /// queuing an unverified message; the moderator retransmits it up to
    /// `max_retries` times.
    fn handle_join_request(
        self: &Arc<Self>,
        message: Message,
        id: u32,
        session_type: ProtoSessionType,
    ) -> Result<(), SessionError> {
        // Cheap, and an error here (a name this app does not serve) is filtered by the
        // receive loop, so it is checked before a slot is taken.
        let local_name = self.get_local_name_for_session(message.get_slim_header().get_dst())?;

        if !SESSION_RANGE.contains(&id) {
            debug!(%id, "dropping join request: session id out of range");
            return Ok(());
        }
        // A JoinRequest repeated while its session is being built.
        let Some(reservation) = self.reserve_id(id) else {
            debug!(%id, "join request for a session that already exists");
            return Ok(());
        };

        let Some(permit) = Self::try_take_pre_session_slot(
            &self.join_build_slots,
            id,
            ProtoSessionMessageType::JoinRequest,
        ) else {
            return Ok(());
        };

        let layer = self.clone();
        tokio::spawn(
            async move {
                let _permit = permit;
                if let Err(e) = layer
                    .process_join_request(message, id, session_type, local_name, reservation)
                    .await
                {
                    error!(%id, error = %e.chain(), "error handling join request");
                }
            }
            .instrument(tracing::Span::current()),
        );

        Ok(())
    }

    /// Whether a JoinRequest, whose sender verified as `verified`, is to be dropped
    /// for a name its identity does not bind, before a session is built for it.
    /// These are the controller's own checks, run only when enforced: in `warn`
    /// the controller reports a mismatch and accepts the request, so reporting it
    /// here too would log it twice. `channel` is the channel and control names of
    /// a multicast session.
    fn violates_identity_binding(
        &self,
        message: &Message,
        verified: Option<&VerifiedControl>,
        channel: Option<(&ProtoName, &ProtoName)>,
    ) -> bool {
        let mode = self.identity_binding;
        let Some(verified) = verified.filter(|_| mode == IdentityBinding::Enforce) else {
            return false;
        };
        let identity = PeerIdentity::from_claims(&verified.claims);
        let sub = identity.as_ref().map(PeerIdentity::subject);

        let violated = (!verified.payload_signed
            && binding_mismatch(
                mode,
                "control message whose payload isn't signed",
                message,
                sub,
            ))
            || sub.is_some_and(|sub| {
                (message.get_source().id() != name_id::app_id(sub)
                    && binding_mismatch(
                        mode,
                        "control message from a name id its verified identity doesn't derive",
                        message,
                        Some(sub),
                    )) || channel.is_some_and(|(channel, control)| {
                    !name_id::is_channel_of(sub, channel, control)
                        && binding_mismatch(
                            mode,
                            "invite to a channel its moderator's verified identity doesn't derive",
                            message,
                            Some(sub),
                        )
                })
            });
        if violated {
            Self::count_dropped_pre_session_message(
                ProtoSessionMessageType::JoinRequest,
                "identity_binding",
            );
        }
        violated
    }

    async fn process_join_request(
        &self,
        message: Message,
        id: u32,
        session_type: ProtoSessionType,
        local_name: ProtoName,
        reservation: IdReservation,
    ) -> Result<(), SessionError> {
        // The new controller always verifies the JoinRequest and drops it when the
        // check fails, so a sender that cannot pass it would only make the layer
        // build a session (MLS state, key generation) that then sits in the pool.
        // Verify first. The controller verifies again, against signing keys the
        // verifier has cached, and owns replay protection.
        let verified = match crate::session_controller::verify_identity(
            &message,
            &self.identity_verifier,
            true,
        )
        .await
        {
            Ok(verified) => verified,
            Err(e) => {
                debug!(%id, error = %e.chain(), "dropping join request: identity verification failed");
                Self::count_dropped_pre_session_message(
                    ProtoSessionMessageType::JoinRequest,
                    "verification_failed",
                );
                return Ok(());
            }
        };

        let new_session = match session_type {
            ProtoSessionType::PointToPoint => {
                if self.violates_identity_binding(&message, verified.as_ref(), None) {
                    return Ok(());
                }
                let conf = crate::SessionConfig::from_join_request(
                    ProtoSessionType::PointToPoint,
                    message.extract_command_payload()?,
                    message.get_metadata_map(),
                    false,
                )?;
                let dest = message.get_source();
                self.build_session(conf, local_name, dest.clone(), dest, reservation)
                    .await?
            }
            ProtoSessionType::Multicast => {
                let payload = message.extract_join_request()?;
                let channel = payload
                    .channel
                    .clone()
                    .ok_or(SessionError::MissingChannelName)?;
                let control = payload
                    .control
                    .clone()
                    .ok_or(SessionError::MissingChannelName)?;
                if self.violates_identity_binding(
                    &message,
                    verified.as_ref(),
                    Some((&channel, &control)),
                ) {
                    return Ok(());
                }
                let conf = crate::SessionConfig::from_join_request(
                    ProtoSessionType::Multicast,
                    message.extract_command_payload()?,
                    message.get_metadata_map(),
                    false,
                )?;
                self.build_session(conf, local_name, channel, control, reservation)
                    .await?
            }
            _ => {
                warn!(
                    session_type = %session_type.as_str_name(),
                    "received channel join request with unknown session type",
                );
                return Err(SessionError::SessionTypeUnknown(session_type));
            }
        };

        let session_controller = new_session
            .session()
            .upgrade()
            .ok_or(SessionError::SessionClosed)?;

        // Register for the notification before the controller sees the request: the
        // GroupWelcome that follows its reply is routed on the receive loop meanwhile.
        let session_id = new_session.session_id();
        self.to_notify.write().insert(session_id, new_session);
        self.expire_without_welcome(&session_controller);

        if let Err(e) = session_controller.on_message_from_slim(message).await {
            self.to_notify.write().remove(&session_id);
            let _ = session_controller.terminate();
            return Err(e);
        }

        Ok(())
    }

    /// Close the session of `controller` if it is still waiting for its
    /// GroupWelcome after `welcome_timeout`.
    ///
    /// Runs in its own task, since the caller holds a join build slot.
    fn expire_without_welcome(&self, controller: &Arc<SessionController>) {
        let timeout = self.welcome_timeout;
        let (id, generation) = (controller.id(), controller.generation());
        let closed = controller.cancellation_token.clone();
        // Weak, so that a pending timer keeps neither the session nor the layer alive.
        let controller = Arc::downgrade(controller);
        let to_notify = Arc::downgrade(&self.to_notify);

        tokio::spawn(
            async move {
                tokio::select! {
                    _ = closed.cancelled() => return,
                    _ = tokio::time::sleep(timeout) => {}
                }
                let (Some(controller), Some(to_notify)) =
                    (controller.upgrade(), to_notify.upgrade())
                else {
                    return;
                };

                // A GroupWelcome takes the entry too, so only one of the two gets it.
                // Take it before terminating: the session drains for a while, and a
                // late GroupWelcome must not hand a closing session to the app. The
                // generation tells a newer session that reused the id apart.
                let expired = {
                    let mut pending = to_notify.write();
                    let ours = pending
                        .get(&id)
                        .and_then(SessionContext::session_arc)
                        .is_some_and(|session| session.generation() == generation);
                    if ours { pending.remove(&id) } else { None }
                };

                if expired.is_some() {
                    warn!(session_id = %id, ?timeout, "no GroupWelcome received, closing the session");
                    let _ = controller.terminate();
                }
            }
            .in_current_span(),
        );
    }

    /// Check if the session pool is empty (for testing purposes)
    pub fn is_pool_empty(&self) -> bool {
        self.pool.read().is_empty()
    }

    /// Get the number of sessions in the pool (for testing purposes)
    pub fn pool_size(&self) -> usize {
        self.pool.read().len()
    }

    /// Get a session from the pool (for testing purposes)
    pub fn get_session(&self, id: u32) -> Option<Arc<SessionController>> {
        self.pool.read().get(&id).cloned()
    }

    /// The MLS group ids currently held in the group store (for testing /
    /// introspection). Empty when persistence/MLS storage is disabled.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn stored_mls_group_ids(&self) -> Vec<Vec<u8>> {
        self.group_storage
            .as_ref()
            .and_then(|g| g.stored_groups().ok())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{MockTokenProvider, MockVerifier};
    use slim_auth::shared_secret::SharedSecret;
    use slim_datapath::Status;
    use slim_datapath::api::{
        CommandPayload, NameId, ProtoName, ProtoSessionMessageType, ProtoSessionType,
    };
    use tokio::sync::mpsc;

    // --- Test Mocks -----------------------------------------------------------------------

    fn make_name(parts: &[&str; 3]) -> ProtoName {
        ProtoName::from_strings([parts[0], parts[1], parts[2]]).with_id(0)
    }

    type TestSessionLayer = Arc<SessionLayer<MockTokenProvider, MockVerifier>>;
    type SlimReceiver = mpsc::Receiver<Result<Message, Status>>;
    type AppReceiver = mpsc::Receiver<Result<Notification, SessionError>>;

    fn setup_session_layer() -> (TestSessionLayer, SlimReceiver, AppReceiver) {
        let app_name = make_name(&["test", "app", "v1"]);
        let identity_provider = MockTokenProvider;
        let identity_verifier = MockVerifier;
        let conn_id = 12345u64;

        let (tx_slim, rx_slim) = mpsc::channel(16);
        let (tx_app, rx_app) = mpsc::channel(16);

        let session_layer = Arc::new(SessionLayer::new(
            app_name,
            identity_provider,
            identity_verifier,
            conn_id,
            tx_slim,
            tx_app,
            Direction::Bidirectional,
            "test-service".to_string(),
            false,
        ));

        (session_layer, rx_slim, rx_app)
    }

    #[tokio::test]
    async fn test_new_session_layer() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        assert_eq!(session_layer.app_id(), 0);
        assert_eq!(session_layer.conn_id(), 12345);
        assert!(session_layer.is_pool_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[derive(Clone, Default)]
    struct LongTermKeyProvider(MockTokenProvider);

    #[cfg(not(target_arch = "wasm32"))]
    impl TokenProvider for LongTermKeyProvider {
        async fn initialize(&mut self) -> Result<(), slim_auth::errors::AuthError> {
            Ok(())
        }
        fn get_token(&self) -> Result<String, slim_auth::errors::AuthError> {
            self.0.get_token()
        }
        fn get_id(&self) -> Result<String, slim_auth::errors::AuthError> {
            self.0.get_id()
        }
        async fn set_signature_keys(
            &mut self,
            _private_key: Vec<u8>,
            _public_key: Vec<u8>,
        ) -> Result<(), slim_auth::errors::AuthError> {
            Ok(())
        }
        fn holds_long_term_signing_key(&self) -> Result<bool, slim_auth::errors::AuthError> {
            Ok(true)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn test_long_term_key_provider_needs_encryption_key_for_persistence() {
        use slim_persistence::MlsEncryptionKey;

        let name = make_name(&["test", "app", "v1"]);
        let open = |cfg: &PersistenceConfig| {
            SessionLayer::<LongTermKeyProvider, MockVerifier>::open_persistent_store(
                &name,
                LongTermKeyProvider::default(),
                Some(cfg),
            )
        };

        let dir = tempfile::tempdir().unwrap();
        let (_, group, kv) = open(&PersistenceConfig::new(dir.path()));
        assert!(group.is_none() && kv.is_none());

        let keyed = PersistenceConfig::with_key(dir.path(), MlsEncryptionKey::RawKey([7; 32]));
        let (_, group, kv) = open(&keyed);
        assert!(group.is_some() && kv.is_some());
    }

    /// A provider that rejects any stored identity: as belonging to another one, or, when
    /// the flag is set, with the error of a foreign implementation that failed.
    #[cfg(not(target_arch = "wasm32"))]
    #[derive(Clone, Default)]
    struct MismatchingProvider(MockTokenProvider, bool);

    #[cfg(not(target_arch = "wasm32"))]
    impl TokenProvider for MismatchingProvider {
        async fn initialize(&mut self) -> Result<(), slim_auth::errors::AuthError> {
            Ok(())
        }
        fn get_token(&self) -> Result<String, slim_auth::errors::AuthError> {
            self.0.get_token()
        }
        fn get_id(&self) -> Result<String, slim_auth::errors::AuthError> {
            self.0.get_id()
        }
        async fn set_signature_keys(
            &mut self,
            _private_key: Vec<u8>,
            _public_key: Vec<u8>,
        ) -> Result<(), slim_auth::errors::AuthError> {
            Ok(())
        }
        fn with_restored_identity(
            self,
            _identity: ExportedIdentity,
        ) -> Result<Self, slim_auth::errors::AuthError> {
            Err(if self.1 {
                slim_auth::errors::AuthError::Custom("restore failed".into())
            } else {
                slim_auth::errors::AuthError::IdentityMismatch(
                    "stored identity belongs to another provider".into(),
                )
            })
        }
    }

    /// An identity the provider rejects, as a mismatch or by failing to restore it, turns
    /// persistence off, as a did:key of another key does, and leaves what is stored alone.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn test_restore_with_an_identity_mismatch_disables_persistence() {
        for custom in [false, true] {
            use slim_persistence::MlsEncryptionKey;

            let name = make_name(&["test", "app", "v1"]);
            let dir = tempfile::tempdir().unwrap();
            let cfg = PersistenceConfig::with_key(dir.path(), MlsEncryptionKey::RawKey([7; 32]));
            let open = |provider: MismatchingProvider| {
                SessionLayer::<MismatchingProvider, MockVerifier>::open_persistent_store(
                    &name,
                    provider,
                    Some(&cfg),
                )
            };

            // Nothing stored yet, so there is nothing to mismatch: persistence is on.
            let stored =
            br#"{"id":"a","credential":[],"signature_secret_key":[],"signature_public_key":[]}"#;
            let (_, group, kv) = open(MismatchingProvider(MockTokenProvider, custom));
            {
                let kv = kv.expect("persistence is enabled while no identity is stored");
                assert!(group.is_some());
                drop(group);
                kv.put(crate::persistence::APP_IDENTITY_KEY, stored)
                    .unwrap();
            }

            let (_, group, kv) = open(MismatchingProvider(MockTokenProvider, custom));
            assert!(group.is_none() && kv.is_none());

            let (_, kv) = PersistentStore::open(
                dir.path(),
                &SessionLayer::<MismatchingProvider, MockVerifier>::app_store_key(&name),
                cfg.encryption_key.clone(),
            )
            .unwrap();
            assert_eq!(
                kv.get(crate::persistence::APP_IDENTITY_KEY)
                    .unwrap()
                    .as_deref(),
                Some(&stored[..])
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_restore_sessions_from_store() {
        use crate::persistence::{PersistedRole, PersistedSession, new_record, session_key};
        use slim_persistence::PersistenceConfig;

        let dir = tempfile::tempdir().unwrap();
        let (tx_slim, _rx_slim) = mpsc::channel(16);
        let (tx_app, _rx_app) = mpsc::channel(16);

        let layer = Arc::new(SessionLayer::new_with_persistence(
            make_name(&["test", "app", "v1"]),
            MockTokenProvider,
            MockVerifier,
            999,
            tx_slim,
            tx_app,
            Direction::Bidirectional,
            "test".to_string(),
            Some(PersistenceConfig::new(dir.path())),
            false,
        ));

        // A P2P participant record (no MLS, no subscriptions on restore).
        let source = make_name(&["bob", "app", "v1"]).with_id(5);
        let dest = make_name(&["alice", "app", "v1"]).with_id(6);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            initiator: false,
            ..Default::default()
        };
        let record = new_record(
            4242,
            &source,
            &dest,
            &dest,
            Direction::Bidirectional,
            &config,
            None,
            0,
            Some(7),
            PersistedRole::Participant {
                moderator_name: None,
                group_list: vec![],
            },
        );

        layer
            .kv_store
            .as_ref()
            .unwrap()
            .put(&session_key(4242), &record.to_bytes().unwrap())
            .unwrap();

        // A fresh handle over the same store must reload the record; the bytes
        // round-trip too.
        let restored = layer.restore_sessions(layer.conn_id()).await.unwrap();
        assert_eq!(restored.len(), 1);
        assert!(layer.pool.read().contains_key(&4242));

        let raw = layer
            .kv_store
            .as_ref()
            .unwrap()
            .get(&session_key(4242))
            .unwrap()
            .unwrap();
        assert_eq!(PersistedSession::from_bytes(&raw).unwrap().session_id, 4242);
    }

    #[tokio::test]
    async fn test_add_and_remove_app_name() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let name1 = make_name(&["service", "v1", "api"]);
        let name2 = make_name(&["service", "v2", "api"]);

        session_layer.add_app_name(name1.clone(), 0);
        session_layer.add_app_name(name2.clone(), 0);

        // Verify names are added
        assert_eq!(session_layer.app_names.read().len(), 3); // initial + 2 added

        session_layer.remove_app_name(&name1);
        assert_eq!(session_layer.app_names.read().len(), 2);

        session_layer.remove_app_name(&name2);
        assert_eq!(session_layer.app_names.read().len(), 1);
    }

    #[tokio::test]
    async fn test_get_identity_token() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let token = session_layer.get_identity_token();
        assert!(token.is_ok());
        assert_eq!(token.unwrap(), "");
    }

    #[tokio::test]
    async fn test_create_session_with_auto_id() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        let destination = make_name(&["remote", "app", "v1"]);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: None,
            initiator: true,
            metadata: Default::default(),
        };

        let result = session_layer
            .create_session_internal(config, local_name, destination.clone(), destination, None)
            .await;

        assert!(result.is_ok());
        assert_eq!(session_layer.pool_size(), 1);
    }

    #[tokio::test]
    async fn test_create_session_with_specific_id() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        let destination = make_name(&["remote", "app", "v1"]);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: None,
            initiator: true,
            metadata: Default::default(),
        };

        let session_id = 100u32;
        let result = session_layer
            .create_session_internal(
                config,
                local_name,
                destination.clone(),
                destination.clone(),
                Some(session_id),
            )
            .await;

        assert!(result.is_ok());
        assert_eq!(session_layer.pool_size(), 1);

        let session = session_layer.get_session(session_id);
        assert!(session.is_some());
    }

    #[tokio::test]
    async fn test_create_session_with_invalid_id() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        let destination = make_name(&["remote", "app", "v1"]);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: None,
            initiator: true,
            metadata: Default::default(),
        };

        // Use an ID outside the SESSION_RANGE (SESSION_RANGE is 0..u32::MAX-1000)
        let invalid_id = u32::MAX - 500; // This is outside SESSION_RANGE
        let result = session_layer
            .create_session_internal(
                config,
                local_name,
                destination.clone(),
                destination.clone(),
                Some(invalid_id),
            )
            .await;

        assert!(result.is_err());
        match result {
            Err(SessionError::InvalidSessionId(_)) => {}
            _ => panic!("Expected InvalidSessionId error"),
        }
    }

    #[tokio::test]
    async fn test_create_session_with_duplicate_id() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        let destination = make_name(&["remote", "app", "v1"]);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: None,
            initiator: true,
            metadata: Default::default(),
        };

        let session_id = 100u32;

        // Create first session
        let result1 = session_layer
            .create_session_internal(
                config.clone(),
                local_name.clone(),
                destination.clone(),
                destination.clone(),
                Some(session_id),
            )
            .await;
        assert!(result1.is_ok());

        // Try to create second session with same ID
        let result2 = session_layer
            .create_session_internal(
                config,
                local_name,
                destination.clone(),
                destination,
                Some(session_id),
            )
            .await;

        assert!(result2.is_err());
        match result2 {
            Err(SessionError::SessionIdAlreadyUsed(_)) => {}
            _ => panic!("Expected SessionIdAlreadyUsed error"),
        }
    }

    /// The `DeleteSession` of a controller that no longer owns the id is ignored, and so is
    /// one for an id being built: a leaving participant sends it twice, and the second can
    /// arrive after the id was reused. The persisted record of the session that owns the id
    /// stays; the owner's own `DeleteSession` removes it.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_stale_delete_session_is_ignored() {
        use crate::persistence::session_key;
        use slim_persistence::PersistenceConfig;

        let dir = tempfile::tempdir().unwrap();
        let (tx_slim, _rx_slim) = mpsc::channel(16);
        let (tx_app, _rx_app) = mpsc::channel(16);
        let layer = Arc::new(SessionLayer::new_with_persistence(
            make_name(&["test", "app", "v1"]),
            MockTokenProvider,
            MockVerifier,
            999,
            tx_slim,
            tx_app,
            Direction::Bidirectional,
            "test".to_string(),
            Some(PersistenceConfig::new(dir.path())),
            false,
        ));
        let kv = layer.kv_store.clone().expect("persistence is enabled");

        // Send a `DeleteSession`, then one for an id nobody owns, whose record the layer
        // deletes: the layer handles them in order, so once that record is gone, the first
        // message has been handled.
        let delete = |session_id: u32, generation: u64| {
            let tx = layer.tx_session.clone();
            let kv = kv.clone();
            async move {
                tx.send(Ok(SessionMessage::DeleteSession {
                    session_id,
                    generation,
                }))
                .await
                .unwrap();
                kv.put(&session_key(9999), b"marker").unwrap();
                tx.send(Ok(SessionMessage::DeleteSession {
                    session_id: 9999,
                    generation: 0,
                }))
                .await
                .unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    while kv.get(&session_key(9999)).unwrap().is_some() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the layer must handle the message");
            }
        };
        let create = || {
            let name = make_name(&["local", "app", "v1"]);
            layer.create_session_internal(
                SessionConfig {
                    session_type: ProtoSessionType::PointToPoint,
                    max_retries: Some(3),
                    interval: Some(std::time::Duration::from_secs(1)),
                    mls_settings: None,
                    initiator: true,
                    metadata: Default::default(),
                },
                name.clone(),
                name.clone(),
                name,
                Some(100),
            )
        };

        // An id being built: no controller yet, and the id is held by the build.
        kv.put(&session_key(300), b"record").unwrap();
        let building = layer.reserve_id(300).unwrap();
        delete(300, 1).await;
        assert!(kv.get(&session_key(300)).unwrap().is_some());
        drop(building);

        let first = create().await.unwrap();
        let first_generation = first.session_arc().unwrap().generation();
        delete(100, first_generation).await;
        assert!(layer.is_pool_empty());

        // The id is reused. A late `DeleteSession` of the first controller must not touch it.
        let second = create().await.unwrap();
        let second_generation = second.session_arc().unwrap().generation();
        assert_ne!(first_generation, second_generation);
        kv.put(&session_key(100), b"record").unwrap();

        delete(100, first_generation).await;
        assert_eq!(layer.pool_size(), 1);
        assert!(kv.get(&session_key(100)).unwrap().is_some());

        delete(100, second_generation).await;
        assert!(layer.is_pool_empty());
        assert!(kv.get(&session_key(100)).unwrap().is_none());
    }

    /// An id being built is refused to every other build, so the loser of a race never
    /// initializes (and persists) a session the winner owns, nor drops a controller whose
    /// loop would delete the winner's session. The reservation is released on drop.
    #[tokio::test]
    async fn test_an_id_being_built_is_reserved() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let first = session_layer.reserve_id(100).expect("id is free");
        assert!(session_layer.reserve_id(100).is_none());
        assert!(session_layer.reserve_id(101).is_some());

        drop(first);
        assert!(session_layer.reserve_id(100).is_some());

        // While one build holds the id, a second create with it is refused up front.
        let _held = session_layer.reserve_id(200).unwrap();
        let name = make_name(&["local", "app", "v1"]);
        let result = session_layer
            .create_session_internal(
                SessionConfig {
                    session_type: ProtoSessionType::PointToPoint,
                    max_retries: Some(3),
                    interval: Some(std::time::Duration::from_secs(1)),
                    mls_settings: None,
                    initiator: true,
                    metadata: Default::default(),
                },
                name.clone(),
                name.clone(),
                name,
                Some(200),
            )
            .await;
        assert!(matches!(
            result,
            Err(SessionError::SessionIdAlreadyUsed(200))
        ));
        assert_eq!(session_layer.pool_size(), 0);
    }

    /// Installing the MLS signature keys waits until it is released, which keeps a session
    /// build in progress.
    #[derive(Clone, Default)]
    struct GatedProvider {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        keys: Arc<SyncMutex<Option<(Vec<u8>, Vec<u8>)>>>,
    }

    impl TokenProvider for GatedProvider {
        async fn initialize(&mut self) -> Result<(), slim_auth::errors::AuthError> {
            Ok(())
        }
        fn get_token(&self) -> Result<String, slim_auth::errors::AuthError> {
            Ok(String::new())
        }
        fn get_id(&self) -> Result<String, slim_auth::errors::AuthError> {
            Ok("gated".into())
        }
        fn get_signature_keys(&self) -> Result<(Vec<u8>, Vec<u8>), slim_auth::errors::AuthError> {
            self.keys
                .lock()
                .clone()
                .ok_or(slim_auth::errors::AuthError::TokenInvalid)
        }
        fn mls_signature_keys_installed(&self) -> Result<bool, slim_auth::errors::AuthError> {
            Ok(self.keys.lock().is_some())
        }
        async fn set_signature_keys(
            &mut self,
            private_key: Vec<u8>,
            public_key: Vec<u8>,
        ) -> Result<(), slim_auth::errors::AuthError> {
            self.entered.notify_one();
            self.release.notified().await;
            *self.keys.lock() = Some((private_key, public_key));
            Ok(())
        }
    }

    /// The reservation of an id spans the whole build, not only the check at the start:
    /// while a build is stuck in `init`, another create with the id is refused and a
    /// `DeleteSession` for it is ignored. The id is in the pool once the build ends.
    #[tokio::test]
    async fn test_an_id_is_reserved_until_its_build_ends() {
        let provider = GatedProvider::default();
        let (entered, release) = (provider.entered.clone(), provider.release.clone());
        let (tx_slim, _rx_slim) = mpsc::channel(16);
        let (tx_app, _rx_app) = mpsc::channel(16);
        let layer = Arc::new(SessionLayer::new(
            make_name(&["test", "app", "v1"]),
            provider,
            MockVerifier,
            999,
            tx_slim,
            tx_app,
            Direction::Bidirectional,
            "test".to_string(),
            false,
        ));
        let name = make_name(&["local", "app", "v1"]);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: Some(crate::session_config::MlsSettings {
                header_integrity_validation_percent: 100,
                max_seen_control_message_ids_size: None,
            }),
            initiator: true,
            metadata: Default::default(),
        };
        let create = |layer: Arc<SessionLayer<GatedProvider, MockVerifier>>| {
            let (name, config) = (name.clone(), config.clone());
            async move {
                layer
                    .create_session_internal(config, name.clone(), name.clone(), name, Some(100))
                    .await
            }
        };

        let building = tokio::spawn(create(layer.clone()));
        // The build is now inside `init`.
        entered.notified().await;
        assert_eq!(layer.pool_size(), 0);

        // Refused up front: were the id free, this build would wait on the gate too.
        let refused =
            tokio::time::timeout(std::time::Duration::from_secs(5), create(layer.clone()))
                .await
                .expect("a second build of the id must be refused, not started");
        assert!(matches!(
            refused,
            Err(SessionError::SessionIdAlreadyUsed(100))
        ));

        // A stale `DeleteSession` for the id is ignored: it is being built.
        layer
            .tx_session
            .send(Ok(SessionMessage::DeleteSession {
                session_id: 100,
                generation: 0,
            }))
            .await
            .unwrap();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(layer.reserve_id(100).is_none());

        release.notify_one();
        building.await.unwrap().expect("the build must succeed");
        assert_eq!(layer.pool_size(), 1);
    }

    #[tokio::test]
    async fn test_remove_session() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        let destination = make_name(&["remote", "app", "v1"]);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: None,
            initiator: true,
            metadata: Default::default(),
        };

        let session_id = 100u32;
        let _context = session_layer
            .create_session_internal(
                config,
                local_name,
                destination.clone(),
                destination,
                Some(session_id),
            )
            .await
            .unwrap();

        assert_eq!(session_layer.pool_size(), 1);

        let removed = session_layer
            .remove_session(session_id)
            .expect("error removing connection");
        // await for the handler
        removed.await.expect("error awaiting the handler");
        assert!(session_layer.is_pool_empty());

        // Try to remove non-existent session
        let removed_again = session_layer.remove_session(session_id);
        assert!(removed_again.is_err());
    }

    #[tokio::test]
    async fn test_get_local_name_for_session() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let name = make_name(&["service", "api", "v1"]);
        session_layer.add_app_name(name.clone(), 0);

        let dst = name.with_id(123);
        let result = session_layer.get_local_name_for_session(dst);

        assert!(result.is_ok());
        let local_name = result.unwrap();
        assert_eq!(local_name.id(), session_layer.app_id());
    }

    #[tokio::test]
    async fn test_get_local_name_for_session_not_found() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let unknown_name = make_name(&["unknown", "service", "v1"]);
        let result = session_layer.get_local_name_for_session(unknown_name);

        assert!(result.is_err());
        match result {
            Err(SessionError::SubscriptionNotFound(_)) => {}
            _ => panic!("Expected SubscriptionNotFound error"),
        }
    }

    #[tokio::test]
    async fn test_tx_slim_and_tx_app_cloning() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let tx_slim = session_layer.tx_slim();
        let tx_app = session_layer.tx_app();

        // Just verify that we can clone these channels
        let _tx_slim2 = tx_slim.clone();
        let _tx_app2 = tx_app.clone();
    }

    #[tokio::test]
    async fn test_handle_discovery_request_without_session() {
        const TEST_SECRET: &str = "abcdefghijklmnopqrstuvwxyz012345";

        let app_name = make_name(&["test", "app", "v1"]);
        let remote_auth = SharedSecret::new("remote", TEST_SECRET).unwrap();
        let local_provider = SharedSecret::new("local", TEST_SECRET).unwrap();
        let local_verifier = SharedSecret::new("local", TEST_SECRET).unwrap();
        let (tx_slim, mut rx_slim) = mpsc::channel(16);
        let (tx_app, _rx_app) = mpsc::channel(16);
        let session_layer = Arc::new(SessionLayer::new(
            app_name,
            local_provider,
            local_verifier,
            12345u64,
            tx_slim,
            tx_app,
            Direction::Bidirectional,
            "test-service".to_string(),
            false,
        ));

        let local_name = make_name(&["local", "app", "v1"]);
        session_layer.add_app_name(local_name.clone(), 0);

        let source = make_name(&["remote", "app", "v1"]);
        let mut message = Message::builder()
            .source(source.clone())
            .destination(local_name.clone().with_id(session_layer.app_id()))
            .identity("")
            .forward_to(0)
            .incoming_conn(12345)
            .session_type(ProtoSessionType::PointToPoint)
            .session_message_type(ProtoSessionMessageType::DiscoveryRequest)
            .session_id(100)
            .message_id(1)
            .application_payload("", vec![])
            .build_publish()
            .unwrap();
        let identity = remote_auth.get_token().unwrap();
        message.get_slim_header_mut().set_identity(identity);
        crate::session_controller::sign_outbound_control_message(&mut message, &remote_auth)
            .unwrap();

        session_layer
            .handle_message_from_slim(message)
            .await
            .unwrap();

        let sent = tokio::time::timeout(std::time::Duration::from_secs(1), rx_slim.recv())
            .await
            .expect("expected a discovery reply")
            .expect("slim channel closed")
            .expect("slim delivered an error");

        assert_eq!(
            sent.get_session_header().session_message_type(),
            ProtoSessionMessageType::DiscoveryReply
        );
    }

    #[tokio::test]
    async fn test_handle_discovery_request_without_e2e_sig_is_dropped() {
        let (session_layer, mut rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        session_layer.add_app_name(local_name.clone(), 0);

        let source = make_name(&["remote", "app", "v1"]);
        let message = Message::builder()
            .source(source.clone())
            .destination(local_name.clone().with_id(session_layer.app_id()))
            .identity("")
            .forward_to(0)
            .incoming_conn(12345)
            .session_type(ProtoSessionType::PointToPoint)
            .session_message_type(ProtoSessionMessageType::DiscoveryRequest)
            .session_id(100)
            .message_id(0)
            .application_payload("", vec![])
            .build_publish()
            .unwrap();

        session_layer
            .handle_message_from_slim(message)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(rx_slim.try_recv().is_err());
    }

    #[tokio::test]
    async fn test_pre_session_unknown_message_is_dropped() {
        let (session_layer, mut rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        session_layer.add_app_name(local_name.clone(), 0);

        let source = make_name(&["remote", "app", "v1"]);
        let mut message = Message::builder()
            .source(source.clone())
            .destination(local_name.clone().with_id(session_layer.app_id()))
            .application_payload("application/octet-stream", vec![])
            .build_publish()
            .unwrap();
        let header = message.get_session_header_mut();
        header.set_session_type(ProtoSessionType::PointToPoint);
        header.set_session_message_type(ProtoSessionMessageType::Msg);
        header.session_id = 100;

        session_layer
            .handle_message_from_slim(message)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(rx_slim.try_recv().is_err());
    }

    #[tokio::test]
    async fn test_join_request_does_not_queue_without_a_pre_session_slot() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();
        let message = pre_session_request(&session_layer, ProtoSessionMessageType::JoinRequest);
        let _all = take_all(&session_layer.join_build_slots);

        let owners_before = Arc::strong_count(&session_layer);
        session_layer
            .handle_join_request(message, 42, ProtoSessionType::PointToPoint)
            .unwrap();
        assert_eq!(
            Arc::strong_count(&session_layer),
            owners_before,
            "a saturated join request must not retain a task and its message"
        );
    }

    fn pre_session_request(
        session_layer: &TestSessionLayer,
        msg_type: ProtoSessionMessageType,
    ) -> Message {
        let local_name = make_name(&["local", "app", "v1"]);
        session_layer.add_app_name(local_name.clone(), 0);
        Message::builder()
            .source(make_name(&["remote", "app", "v1"]))
            .destination(local_name.with_id(session_layer.app_id()))
            .session_type(ProtoSessionType::PointToPoint)
            .session_message_type(msg_type)
            .session_id(42)
            .message_id(1)
            .application_payload("", vec![])
            .build_publish()
            .unwrap()
    }

    fn take_all(slots: &Arc<Semaphore>) -> OwnedSemaphorePermit {
        let available = u32::try_from(slots.available_permits()).unwrap();
        slots.clone().try_acquire_many_owned(available).unwrap()
    }

    #[tokio::test]
    async fn test_discovery_request_does_not_queue_without_a_slot() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();
        let message =
            pre_session_request(&session_layer, ProtoSessionMessageType::DiscoveryRequest);
        let _all = take_all(&session_layer.discovery_verify_slots);

        let owners_before = Arc::strong_count(&session_layer);
        session_layer
            .handle_discovery_request(message, 42, ProtoSessionType::PointToPoint)
            .unwrap();
        assert_eq!(
            Arc::strong_count(&session_layer),
            owners_before,
            "a saturated discovery request must not retain a task and its message"
        );
    }

    #[tokio::test]
    async fn test_full_discovery_slots_do_not_block_join_requests() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();
        let message = pre_session_request(&session_layer, ProtoSessionMessageType::JoinRequest);
        let _all = take_all(&session_layer.discovery_verify_slots);

        // The test runtime is single-threaded: the spawned build has not run yet
        // and still holds its slot.
        session_layer
            .handle_join_request(message, 42, ProtoSessionType::PointToPoint)
            .unwrap();
        assert_eq!(
            session_layer.join_build_slots.available_permits(),
            SessionLayer::<MockTokenProvider, MockVerifier>::JOIN_BUILD_SLOTS - 1
        );
    }

    #[tokio::test]
    async fn test_multiple_sessions_in_pool() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        let config = SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: None,
            initiator: true,
            metadata: Default::default(),
        };

        // Create multiple sessions
        for i in 0..5 {
            let destination = make_name(&["remote", &format!("app{}", i), "v1"]);
            let result = session_layer
                .create_session_internal(
                    config.clone(),
                    local_name.clone(),
                    destination.clone(),
                    destination,
                    None,
                )
                .await;
            assert!(result.is_ok());
        }

        assert_eq!(session_layer.pool_size(), 5);
    }

    #[test]
    fn test_direction_to_participant_settings() {
        let s = Direction::Send.to_participant_settings();
        assert!(s.sends_data);
        assert!(!s.receives_data);

        let s = Direction::Recv.to_participant_settings();
        assert!(!s.sends_data);
        assert!(s.receives_data);

        let s = Direction::Bidirectional.to_participant_settings();
        assert!(s.sends_data);
        assert!(s.receives_data);

        let s = Direction::None.to_participant_settings();
        assert!(!s.sends_data);
        assert!(!s.receives_data);
    }

    #[tokio::test]
    async fn test_remove_app_name_with_null_component() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let name = make_name(&["service", "v1", "api"]).with_id(123);
        session_layer.add_app_name(name.clone(), 0);

        // Remove with specific ID (should normalize to NULL_COMPONENT)
        session_layer.remove_app_name(&name);

        // The name with NULL_COMPONENT should be removed
        let name_null = name.with_id(NameId::NULL_COMPONENT);
        assert!(
            !session_layer
                .app_names
                .read()
                .contains_key(
                    &SessionLayer::<MockTokenProvider, MockVerifier>::name_to_key(&name_null)
                )
        );
    }

    const JOIN_TEST_SECRET: &str = "abcdefghijklmnopqrstuvwxyz012345";

    type SecretSessionLayer = Arc<SessionLayer<SharedSecret, SharedSecret>>;

    /// A layer that verifies with a shared secret, unlike the mocks, which accept
    /// any identity.
    fn setup_secret_session_layer() -> (SecretSessionLayer, SlimReceiver, AppReceiver) {
        setup_secret_session_layer_with(IdentityBinding::Warn)
    }

    fn setup_secret_session_layer_with(
        identity_binding: IdentityBinding,
    ) -> (SecretSessionLayer, SlimReceiver, AppReceiver) {
        let (tx_slim, rx_slim) = mpsc::channel(16);
        let (tx_app, rx_app) = mpsc::channel(16);
        let mut session_layer = SessionLayer::new(
            make_name(&["test", "app", "v1"]),
            SharedSecret::new("local", JOIN_TEST_SECRET).unwrap(),
            SharedSecret::new("local", JOIN_TEST_SECRET).unwrap(),
            12345u64,
            tx_slim,
            tx_app,
            Direction::Bidirectional,
            "test-service".to_string(),
            false,
        );
        session_layer.identity_binding = identity_binding;
        (Arc::new(session_layer), rx_slim, rx_app)
    }

    /// Waits for the join task to finish: it gives its slot back.
    async fn wait_for_join_task(session_layer: &SecretSessionLayer) {
        let slots = &session_layer.join_build_slots;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while slots.available_permits()
                < SessionLayer::<SharedSecret, SharedSecret>::JOIN_BUILD_SLOTS
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the join task must finish");
    }

    fn multicast_join_request(session_layer: &SecretSessionLayer) -> Message {
        multicast_join_request_from(session_layer, 1, 10, 11)
    }

    /// A join request from a source with the given name id, to a channel with the
    /// given data and control ids.
    fn multicast_join_request_from(
        session_layer: &SecretSessionLayer,
        source_id: u128,
        channel_id: u128,
        control_id: u128,
    ) -> Message {
        let local_name = make_name(&["local", "app", "v1"]);
        session_layer.add_app_name(local_name.clone(), 0);

        // channel and control must share the same name prefix but have distinct non-null IDs
        let channel = make_name(&["ch", "data", "v1"]).with_id(channel_id);
        let control = make_name(&["ch", "data", "v1"]).with_id(control_id);

        Message::builder()
            .source(make_name(&["remote", "app", "v1"]).with_id(source_id))
            .destination(local_name.with_id(session_layer.app_id()))
            .identity("")
            .forward_to(0)
            .incoming_conn(0)
            .session_type(ProtoSessionType::Multicast)
            .session_message_type(ProtoSessionMessageType::JoinRequest)
            .session_id(42)
            .message_id(1)
            .payload(
                CommandPayload::builder()
                    .join_request(
                        None, // max_retries=None → unreliable
                        None, // timer_duration=None → timer_settings will be None
                        Some(channel),
                        Some(control),
                        None,
                    )
                    .as_content(),
            )
            .build_publish()
            .unwrap()
    }

    fn sign_as(message: &mut Message, auth: &SharedSecret) {
        message
            .get_slim_header_mut()
            .set_identity(auth.get_token().unwrap());
        crate::session_controller::sign_outbound_control_message(message, auth).unwrap();
    }

    // Regression test for: multicast join fails in default unreliable mode.
    // timer_settings=None is valid (means fire-and-forget); the subscriber must
    // not reject it with "missing payload: timer options".
    #[tokio::test]
    async fn test_multicast_join_request_unreliable_mode_is_accepted() {
        let (session_layer, _rx_slim, _rx_app) = setup_secret_session_layer();
        let mut message = multicast_join_request(&session_layer);
        sign_as(
            &mut message,
            &SharedSecret::new("remote", JOIN_TEST_SECRET).unwrap(),
        );

        let result = session_layer.handle_message_from_slim(message).await;
        assert!(
            result.is_ok(),
            "unreliable multicast join must be accepted: {result:?}"
        );

        // The session is built off the receive loop.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while session_layer.pool_size() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the session must be built");
        assert_eq!(session_layer.pool_size(), 1);
    }

    #[tokio::test]
    async fn test_unverified_join_request_builds_no_session() {
        enum Sender {
            Anonymous,
            OtherSecret,
            TokenWithoutSignature,
        }
        let remote = SharedSecret::new("remote", JOIN_TEST_SECRET).unwrap();
        let other_secret = SharedSecret::new("remote", "zyxwvutsrqponmlkjihgfedcba543210").unwrap();

        for (what, sender) in [
            ("no identity", Sender::Anonymous),
            ("a token of another secret", Sender::OtherSecret),
            (
                "a valid token without the header signature",
                Sender::TokenWithoutSignature,
            ),
        ] {
            let (session_layer, _rx_slim, _rx_app) = setup_secret_session_layer();
            let mut message = multicast_join_request(&session_layer);
            match sender {
                Sender::Anonymous => {}
                Sender::OtherSecret => sign_as(&mut message, &other_secret),
                Sender::TokenWithoutSignature => message
                    .get_slim_header_mut()
                    .set_identity(remote.get_token().unwrap()),
            }

            session_layer
                .handle_message_from_slim(message)
                .await
                .unwrap();

            // The test runtime is single-threaded: the join task has not run yet and
            // holds its slot, so the request got as far as the verification.
            assert_eq!(
                session_layer.join_build_slots.available_permits(),
                SessionLayer::<SharedSecret, SharedSecret>::JOIN_BUILD_SLOTS - 1,
                "{what}: the request must reach the join task"
            );

            wait_for_join_task(&session_layer).await;
            assert_eq!(
                session_layer.pool_size(),
                0,
                "{what}: a join request that fails verification must not build a session"
            );
            assert!(session_layer.to_notify.read().is_empty());
            assert!(
                session_layer.reserve_id(42).is_some(),
                "{what}: the session id must be released"
            );
        }
    }

    #[tokio::test]
    async fn test_enforced_identity_binding_applies_to_join_requests_before_the_build() {
        let remote = SharedSecret::new("remote", JOIN_TEST_SECRET).unwrap();
        // The subject of a shared-secret token is its id, randomized per instance.
        let claims: serde_json::Value = remote.get_claims(remote.get_token().unwrap()).unwrap();
        let sub = claims["sub"].as_str().unwrap();
        let (channel_id, control_id) = name_id::channel_ids(sub, "ch", "data", "v1").unwrap();
        let source_id = name_id::app_id(sub);

        for (what, source, channel, control, built) in [
            (
                "a name id and channels its identity derives",
                source_id,
                channel_id,
                control_id,
                true,
            ),
            (
                "a name id its identity doesn't derive",
                1,
                channel_id,
                control_id,
                false,
            ),
            (
                "channels its identity doesn't derive",
                source_id,
                10,
                11,
                false,
            ),
        ] {
            let (session_layer, _rx_slim, _rx_app) =
                setup_secret_session_layer_with(IdentityBinding::Enforce);
            let mut message = multicast_join_request_from(&session_layer, source, channel, control);
            sign_as(&mut message, &remote);

            session_layer
                .handle_message_from_slim(message)
                .await
                .unwrap();
            wait_for_join_task(&session_layer).await;

            assert_eq!(session_layer.pool_size(), usize::from(built), "{what}");
            assert_eq!(
                session_layer.to_notify.read().len(),
                usize::from(built),
                "{what}"
            );
        }
    }

    #[tokio::test]
    async fn test_join_request_for_an_id_being_built_takes_no_slot() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();
        let message = pre_session_request(&session_layer, ProtoSessionMessageType::JoinRequest);
        let _building = session_layer.reserve_id(42).unwrap();

        let owners_before = Arc::strong_count(&session_layer);
        session_layer
            .handle_join_request(message, 42, ProtoSessionType::PointToPoint)
            .unwrap();
        assert_eq!(
            Arc::strong_count(&session_layer),
            owners_before,
            "a join request for an id being built must not spawn a task"
        );
        assert_eq!(
            session_layer.join_build_slots.available_permits(),
            SessionLayer::<MockTokenProvider, MockVerifier>::JOIN_BUILD_SLOTS
        );
    }

    #[tokio::test]
    async fn test_join_request_with_an_out_of_range_id_takes_no_slot() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();
        let message = pre_session_request(&session_layer, ProtoSessionMessageType::JoinRequest);

        let owners_before = Arc::strong_count(&session_layer);
        session_layer
            .handle_join_request(message, u32::MAX, ProtoSessionType::PointToPoint)
            .unwrap();
        assert_eq!(
            Arc::strong_count(&session_layer),
            owners_before,
            "a join request with an out-of-range id must not spawn a task"
        );
        assert!(session_layer.reserved_ids.lock().is_empty());
    }

    #[tokio::test]
    async fn test_deleted_session_leaves_no_pending_notification() {
        let (session_layer, _rx_slim, _rx_app) = setup_secret_session_layer();
        let mut message = multicast_join_request(&session_layer);
        sign_as(
            &mut message,
            &SharedSecret::new("remote", JOIN_TEST_SECRET).unwrap(),
        );

        session_layer
            .handle_message_from_slim(message)
            .await
            .unwrap();
        wait_for_join_task(&session_layer).await;
        assert_eq!(session_layer.to_notify.read().len(), 1);

        session_layer.remove_session(42).unwrap().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !session_layer.is_pool_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the session must leave the pool");

        assert!(
            session_layer.to_notify.read().is_empty(),
            "a deleted session must not stay pending a GroupWelcome"
        );
    }

    /// A layer with a short welcome timeout, and the session (id 42) it built for a
    /// join request. No GroupWelcome is sent.
    async fn join_with_short_welcome_timeout() -> (
        SecretSessionLayer,
        Arc<SessionController>,
        SlimReceiver,
        AppReceiver,
    ) {
        let (mut session_layer, rx_slim, rx_app) = setup_secret_session_layer();
        Arc::get_mut(&mut session_layer).unwrap().welcome_timeout = Duration::from_millis(300);

        let mut message = multicast_join_request(&session_layer);
        sign_as(
            &mut message,
            &SharedSecret::new("remote", JOIN_TEST_SECRET).unwrap(),
        );
        session_layer
            .handle_message_from_slim(message)
            .await
            .unwrap();
        wait_for_join_task(&session_layer).await;

        assert_eq!(session_layer.to_notify.read().len(), 1);
        let controller = session_layer.pool.read().get(&42).cloned().unwrap();
        (session_layer, controller, rx_slim, rx_app)
    }

    #[tokio::test]
    async fn test_session_without_welcome_is_closed() {
        let (session_layer, controller, _rx_slim, _rx_app) =
            join_with_short_welcome_timeout().await;

        tokio::time::timeout(
            Duration::from_secs(5),
            controller.cancellation_token.cancelled(),
        )
        .await
        .expect("a session without a GroupWelcome must be closed");
        assert!(session_layer.to_notify.read().is_empty());

        // The pool entry goes once the session has drained.
        drop(controller);
        tokio::time::timeout(Duration::from_secs(60), async {
            while !session_layer.is_pool_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the session must leave the pool");
        assert!(
            session_layer.reserve_id(42).is_some(),
            "the session id must be released"
        );
    }

    #[tokio::test]
    async fn test_welcomed_session_outlives_the_welcome_timeout() {
        let (session_layer, controller, _rx_slim, _rx_app) =
            join_with_short_welcome_timeout().await;

        // As a GroupWelcome does.
        let _context = session_layer.to_notify.write().remove(&42).unwrap();

        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(!controller.cancellation_token.is_cancelled());
        assert_eq!(session_layer.pool_size(), 1);
    }

    #[tokio::test]
    async fn test_welcome_timeout_ignores_a_newer_session_with_the_same_id() {
        let (session_layer, controller, _rx_slim, _rx_app) =
            join_with_short_welcome_timeout().await;

        // Another session takes the place of the first under its id.
        let name = make_name(&["local", "app", "v1"]);
        let newer = session_layer
            .create_session_internal(
                SessionConfig {
                    session_type: ProtoSessionType::PointToPoint,
                    max_retries: Some(3),
                    interval: Some(Duration::from_secs(1)),
                    mls_settings: None,
                    initiator: true,
                    metadata: Default::default(),
                },
                name.clone(),
                name.clone(),
                name,
                Some(100),
            )
            .await
            .unwrap();
        let newer_controller = newer.session_arc().unwrap();
        assert_ne!(newer_controller.generation(), controller.generation());
        let _first = session_layer.to_notify.write().insert(42, newer).unwrap();

        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(session_layer.to_notify.read().contains_key(&42));
        assert!(!newer_controller.cancellation_token.is_cancelled());
    }
}
