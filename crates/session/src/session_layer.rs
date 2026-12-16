// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

// Standard library imports
use std::collections::HashMap;
use std::sync::Arc;

use display_error_chain::ErrorChainExt;
// Third-party crates
use parking_lot::{Mutex as SyncMutex, RwLock as SyncRwLock};
use rand::RngExt;

use tokio::sync::Semaphore;
use tokio::sync::mpsc::Sender;
use tokio::sync::watch;
use tracing::{Instrument, debug, error, warn};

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
use crate::session_controller::SessionController;
use crate::subscription_manager::SubscriptionManager;
use slim_persistence::{PersistenceConfig, SlimGroupStateStorage, SlimKvStore};
// Durable persistence is native-only; on wasm32 there is no restorable store.
#[cfg(not(target_arch = "wasm32"))]
use slim_persistence::PersistentStore;

// Local crate
use super::context::SessionContext;

use super::{SESSION_RANGE, SlimChannelSender};
use super::{SessionError, session_controller::handle_channel_discovery_message};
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

    /// Session ids being built, or whose persisted state is being deleted. A session
    /// is built (and initialized) before it is inserted into the pool; the id is held
    /// here meanwhile, so that two builds for the same id cannot both run, and the one
    /// that loses never touches the persisted state or the pool entry of the one that
    /// wins. A closed session leaves the pool before its persisted state is deleted;
    /// the id is held here meanwhile, so that no session is built on it until then.
    /// An id is never both in the pool and here.
    reserved_ids: ReservedIds,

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
    to_notify: SyncRwLock<HashMap<u32, SessionContext>>,

    /// direction to use for the new sessions
    direction: Direction,

    /// Shared subscription manager — used by both this layer and all sessions it creates
    subscription_manager: SubscriptionManager,

    /// Service ID propagated into every session span
    service_id: String,

    /// Canonical PQC policy for MLS in every session created by this layer.
    enforce_pqc: bool,

    /// Bounds concurrent identity verifications for messages without a session.
    /// Caps the blast radius of an unknown-session flood with slow verifications.
    pre_session_verify_slots: Arc<Semaphore>,

    /// Encrypted session-record store, opened once at construction and shared
    /// (cloned) into every persistent session; also used by `restore_sessions`.
    kv_store: Option<SlimKvStore>,

    /// Shared MLS group-state store over the same encrypted DB file as
    /// `kv_store`, cloned into every persistent session.
    group_storage: Option<SlimGroupStateStorage>,
}

type ReservedIds = Arc<SyncMutex<HashMap<u32, Reserved>>>;

/// What a session id is reserved for.
enum Reserved {
    /// A session is being built on the id.
    Build,
    /// The persisted state of the session that had the id is being deleted. The
    /// receiver is closed when the deletion ends.
    Delete(watch::Receiver<()>),
}

/// Why an id cannot be reserved.
enum Busy {
    /// A session with the id is in the pool or being built.
    Taken,
    /// The persisted state of the session that had the id is being deleted. The
    /// receiver is closed when the deletion ends and the id can be reserved again.
    Deleting(watch::Receiver<()>),
}

/// Reserve `id` in `reserved_ids`, unless a session with that id is in `pool` or the
/// id is already reserved. The caller holds the pool lock, so that the check and the
/// reservation are one step with respect to pool updates.
fn reserve_in(
    pool: &HashMap<u32, Arc<SessionController>>,
    reserved_ids: &ReservedIds,
    id: u32,
    for_delete: bool,
) -> Result<IdReservation, Busy> {
    let mut reserved = reserved_ids.lock();
    if pool.contains_key(&id) {
        return Err(Busy::Taken);
    }
    match reserved.get(&id) {
        Some(Reserved::Build) => return Err(Busy::Taken),
        Some(Reserved::Delete(done)) => return Err(Busy::Deleting(done.clone())),
        None => {}
    }
    let done = if for_delete {
        let (tx, rx) = watch::channel(());
        reserved.insert(id, Reserved::Delete(rx));
        Some(tx)
    } else {
        reserved.insert(id, Reserved::Build);
        None
    };
    Ok(IdReservation {
        reserved: reserved_ids.clone(),
        id,
        _done: done,
    })
}

/// Reserve `id` to build a session on it. See [`reserve_in`].
fn reserve(
    pool: &SyncRwLock<HashMap<u32, Arc<SessionController>>>,
    reserved_ids: &ReservedIds,
    id: u32,
) -> Result<IdReservation, Busy> {
    reserve_in(&pool.read(), reserved_ids, id, false)
}

/// Take the session `id` of `generation` out of `pool`, and reserve the id so that the
/// persisted state of the session can be deleted. Both happen under the pool lock, so
/// no message is routed to the closed session meanwhile and no session is built on the
/// id until the reservation is dropped. Returns the removed controller, if the session
/// was in the pool, so that it is dropped outside the lock.
///
/// `None` if the id now belongs to another session (in the pool, being built, or being
/// deleted): its persisted state is not this session's to delete.
fn take_for_delete(
    pool: &SyncRwLock<HashMap<u32, Arc<SessionController>>>,
    reserved_ids: &ReservedIds,
    id: u32,
    generation: u64,
) -> Option<(Option<Arc<SessionController>>, IdReservation)> {
    let mut pool = pool.write();
    let removed = match pool.get(&id).map(|controller| controller.generation()) {
        Some(owner) if owner != generation => return None,
        Some(_) => pool.remove(&id),
        None => None,
    };
    let reservation = reserve_in(&pool, reserved_ids, id, true).ok()?;
    Some((removed, reservation))
}

/// Holds a session id in [`SessionLayer::reserved_ids`] until dropped.
struct IdReservation {
    reserved: ReservedIds,
    id: u32,
    /// Dropped after the id is released, which wakes whoever waits for a deletion.
    _done: Option<watch::Sender<()>>,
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
    const PRE_SESSION_VERIFY_SLOTS: usize = 128;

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
            reserved_ids: Arc::new(SyncMutex::new(HashMap::new())),
            app_id: app_name.id(),
            app_names: SyncRwLock::new(HashMap::from([(initial_key, 0)])),
            identity_provider,
            identity_verifier,
            conn_id,
            tx_slim,
            tx_app,
            tx_session,
            to_notify: SyncRwLock::new(HashMap::new()),
            direction,
            subscription_manager,
            service_id,
            enforce_pqc,
            pre_session_verify_slots: Arc::new(Semaphore::new(Self::PRE_SESSION_VERIFY_SLOTS)),
            kv_store,
            group_storage,
        };

        sl.listen_from_sessions(rx_session);

        sl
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
    /// with that id is in the pool, being built, or being deleted. The reservation is
    /// released on drop.
    fn reserve_id(&self, id: u32) -> Option<IdReservation> {
        reserve(&self.pool, &self.reserved_ids, id).ok()
    }

    /// Like [`Self::reserve_id`], but if the persisted state of a closed session with
    /// that id is being deleted, wait for the deletion to end instead of failing.
    async fn reserve_id_after_delete(&self, id: u32) -> Option<IdReservation> {
        loop {
            match reserve(&self.pool, &self.reserved_ids, id) {
                Ok(reservation) => return Some(reservation),
                Err(Busy::Taken) => return None,
                Err(Busy::Deleting(mut done)) => {
                    debug!(%id, "waiting for the previous session with this id to be deleted");
                    // Never sent on: resolves when the deletion drops its sender.
                    let _ = done.changed().await;
                }
            }
        }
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
        let (session_id, reservation) = match id {
            Some(id) => {
                // make sure provided id is in range
                if !SESSION_RANGE.contains(&id) {
                    return Err(SessionError::InvalidSessionId(id));
                }
                let reservation = self
                    .reserve_id_after_delete(id)
                    .await
                    .ok_or(SessionError::SessionIdAlreadyUsed(id))?;
                (id, reservation)
            }
            None => loop {
                // generate a new session ID in the SESSION_RANGE
                let candidate = rand::rng().random_range(SESSION_RANGE);
                if let Some(reservation) = self.reserve_id(candidate) {
                    break (candidate, reservation);
                }
            },
        };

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
        // Released under the pool lock: an id is never both in the pool and reserved.
        drop(reservation);
        drop(pool);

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
        let reservation = self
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
            drop(reservation);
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
                                // id was reused. A JoinRequest for the id that arrives
                                // while the footprint is deleted waits for the reservation,
                                // then builds a new session.
                                let Some((_removed, _reservation)) =
                                    take_for_delete(&pool_clone, &reserved_ids, session_id, generation)
                                else {
                                    debug!(%session_id, "id belongs to another session, ignoring");
                                    continue;
                                };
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
        // MLS setup must not stall this loop); the identity is verified by the new
        // controller's processing loop (single verify, no replay collision).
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

    fn handle_discovery_request(
        self: &Arc<Self>,
        message: Message,
        id: u32,
        session_type: ProtoSessionType,
    ) -> Result<(), SessionError> {
        let layer = self.clone();
        tokio::spawn(async move {
            let _permit = match layer.pre_session_verify_slots.clone().acquire_owned().await {
                Ok(p) => p,
                Err(_) => return,
            };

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
                    let err = e.chain();
                    error!(
                        error = %err,
                        msg_type = %ProtoSessionMessageType::DiscoveryRequest.as_str_name(),
                        "dropping pre-session message: identity verification failed",
                    );
                    return;
                }
            };

            // The inviter's name id must be the one its identity derives, and
            // its payload signed.
            let mode = IdentityBinding::from_env();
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
    /// first use). The id is reserved for the duration, so a repeated JoinRequest
    /// meanwhile is dropped, and the number of concurrent builds is bounded by the
    /// same slots as pre-session verification, since the sender is not yet verified.
    /// If a closed session with the same id is still being deleted, the build waits
    /// for the deletion to end.
    fn handle_join_request(
        self: &Arc<Self>,
        message: Message,
        id: u32,
        session_type: ProtoSessionType,
    ) -> Result<(), SessionError> {
        // Cheap, and an error here (a name this app does not serve) is filtered by the
        // receive loop, so it is checked before a slot is taken.
        let local_name = self.get_local_name_for_session(message.get_slim_header().get_dst())?;

        let layer = self.clone();
        tokio::spawn(
            async move {
                let _permit = match layer.pre_session_verify_slots.clone().acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => return,
                };
                match layer
                    .process_join_request(message, id, session_type, local_name)
                    .await
                {
                    // A JoinRequest repeated while its session is being built.
                    Err(SessionError::SessionIdAlreadyUsed(_)) => {
                        debug!(%id, "join request for a session that already exists")
                    }
                    Err(e) => error!(%id, error = %e.chain(), "error handling join request"),
                    Ok(()) => {}
                }
            }
            .instrument(tracing::Span::current()),
        );

        Ok(())
    }

    async fn process_join_request(
        &self,
        message: Message,
        id: u32,
        session_type: ProtoSessionType,
        local_name: ProtoName,
    ) -> Result<(), SessionError> {
        let new_session = match session_type {
            ProtoSessionType::PointToPoint => {
                let conf = crate::SessionConfig::from_join_request(
                    ProtoSessionType::PointToPoint,
                    message.extract_command_payload()?,
                    message.get_metadata_map(),
                    false,
                )?;
                let dest = message.get_source();
                self.create_session_internal(conf, local_name, dest.clone(), dest, Some(id))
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
                let conf = crate::SessionConfig::from_join_request(
                    ProtoSessionType::Multicast,
                    message.extract_command_payload()?,
                    message.get_metadata_map(),
                    false,
                )?;
                self.create_session_internal(conf, local_name, channel, control, Some(id))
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

        if let Err(e) = session_controller.on_message_from_slim(message).await {
            self.to_notify.write().remove(&session_id);
            let _ = session_controller.terminate();
            return Err(e);
        }

        Ok(())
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

    fn p2p_config() -> SessionConfig {
        SessionConfig {
            session_type: ProtoSessionType::PointToPoint,
            max_retries: Some(3),
            interval: Some(std::time::Duration::from_secs(1)),
            mls_settings: None,
            initiator: true,
            metadata: Default::default(),
        }
    }

    /// A multicast JoinRequest for session `id`, addressed to `local_name`.
    fn multicast_join_request(
        layer: &SessionLayer<MockTokenProvider, MockVerifier>,
        local_name: &ProtoName,
        id: u32,
        message_id: u32,
    ) -> Message {
        Message::builder()
            .source(make_name(&["remote", "app", "v1"]).with_id(1))
            .destination(local_name.clone().with_id(layer.app_id()))
            .identity("")
            .forward_to(0)
            .incoming_conn(0)
            .session_type(ProtoSessionType::Multicast)
            .session_message_type(ProtoSessionMessageType::JoinRequest)
            .session_id(id)
            .message_id(message_id)
            .payload(
                CommandPayload::builder()
                    .join_request(
                        None,
                        None,
                        Some(make_name(&["ch", "data", "v1"]).with_id(10)),
                        Some(make_name(&["ch", "data", "v1"]).with_id(11)),
                        None,
                    )
                    .as_content(),
            )
            .build_publish()
            .unwrap()
    }

    /// Wait until `cond` holds, failing after a few seconds.
    async fn wait_until(what: &str, cond: impl Fn() -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !cond() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// The owner of an id leaves the pool and the id is reserved in the same step. A
    /// `DeleteSession` of an older session, or for an id that is being built or already
    /// being deleted, takes nothing.
    #[tokio::test]
    async fn test_take_for_delete() {
        let (layer, _rx_slim, _rx_app) = setup_session_layer();
        let name = make_name(&["local", "app", "v1"]);
        let session = layer
            .create_session_internal(p2p_config(), name.clone(), name.clone(), name, Some(100))
            .await
            .unwrap();
        let generation = session.session_arc().unwrap().generation();

        // An older generation does not own the id.
        assert!(take_for_delete(&layer.pool, &layer.reserved_ids, 100, generation + 1).is_none());
        assert_eq!(layer.pool_size(), 1);

        // The owner leaves the pool, and the id stays reserved until the deletion ends.
        let (removed, deleting) =
            take_for_delete(&layer.pool, &layer.reserved_ids, 100, generation).unwrap();
        assert_eq!(removed.unwrap().generation(), generation);
        assert!(layer.is_pool_empty());
        assert!(layer.reserve_id(100).is_none());

        // A second `DeleteSession` while the first is deleting takes nothing.
        assert!(take_for_delete(&layer.pool, &layer.reserved_ids, 100, generation).is_none());

        drop(deleting);
        assert!(layer.reserve_id(100).is_some());

        // An id that is not in the pool is reserved for the deletion.
        let (removed, _deleting) =
            take_for_delete(&layer.pool, &layer.reserved_ids, 200, 0).unwrap();
        assert!(removed.is_none());

        // An id being built belongs to the build.
        let _building = layer.reserve_id(300).unwrap();
        assert!(take_for_delete(&layer.pool, &layer.reserved_ids, 300, 0).is_none());
    }

    /// A build with an explicit id waits while the persisted state of a closed session
    /// with that id is deleted, instead of failing, and builds once the deletion ends.
    #[tokio::test]
    async fn test_a_build_waits_for_the_deletion_of_its_id() {
        let (layer, _rx_slim, _rx_app) = setup_session_layer();
        let deleting = take_for_delete(&layer.pool, &layer.reserved_ids, 100, 0)
            .unwrap()
            .1;

        let name = make_name(&["local", "app", "v1"]);
        let mut building = {
            let layer = layer.clone();
            tokio::spawn(async move {
                layer
                    .create_session_internal(
                        p2p_config(),
                        name.clone(),
                        name.clone(),
                        name,
                        Some(100),
                    )
                    .await
            })
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut building)
                .await
                .is_err(),
            "the build must wait for the deletion"
        );
        assert!(layer.is_pool_empty());

        drop(deleting);
        let session = tokio::time::timeout(std::time::Duration::from_secs(5), building)
            .await
            .expect("the build must resume when the deletion ends")
            .unwrap()
            .expect("the build must succeed");
        assert_eq!(session.session_arc().unwrap().id(), 100);
        assert_eq!(layer.pool_size(), 1);
        // The id is in the pool and no longer reserved.
        assert!(layer.reserved_ids.lock().is_empty());
    }

    /// A participant leaves and is added again with the same id (agntcy/slim#2403). The
    /// JoinRequest for the new session arrives while the old one's persisted state is
    /// deleted: it is neither routed to the closed session nor dropped, but builds a new
    /// session once the deletion ends.
    #[tokio::test]
    async fn test_join_request_during_delete_builds_a_new_session() {
        let (layer, _rx_slim, _rx_app) = setup_session_layer();
        let local_name = make_name(&["local", "app", "v1"]);
        layer.add_app_name(local_name.clone(), 0);

        layer
            .handle_message_from_slim(multicast_join_request(&layer, &local_name, 42, 1))
            .await
            .unwrap();
        wait_until("the first session", || layer.pool_size() == 1).await;
        let old = layer.pool.read().get(&42).cloned().unwrap();

        // The old session closes: it leaves the pool, and its state is being deleted.
        let (removed, deleting) =
            take_for_delete(&layer.pool, &layer.reserved_ids, 42, old.generation()).unwrap();
        assert!(Arc::ptr_eq(&removed.unwrap(), &old));

        // The moderator adds the participant again.
        layer
            .handle_message_from_slim(multicast_join_request(&layer, &local_name, 42, 2))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            layer.is_pool_empty(),
            "no session is built on the id while it is deleted"
        );

        drop(deleting);
        wait_until("the new session", || layer.pool_size() == 1).await;
        let new = layer.pool.read().get(&42).cloned().unwrap();
        assert!(!Arc::ptr_eq(&new, &old));
        assert_ne!(new.generation(), old.generation());
    }

    /// End to end through the layer's `DeleteSession` handler, with persistence: the
    /// session leaves the pool, its record is deleted, and the id can be built again.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_delete_session_frees_the_id_for_a_new_join() {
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
        let local_name = make_name(&["local", "app", "v1"]);
        layer.add_app_name(local_name.clone(), 0);

        layer
            .handle_message_from_slim(multicast_join_request(&layer, &local_name, 42, 1))
            .await
            .unwrap();
        wait_until("the first session", || layer.pool_size() == 1).await;
        let old_generation = layer.pool.read().get(&42).unwrap().generation();
        kv.put(&session_key(42), b"record").unwrap();

        layer
            .tx_session
            .send(Ok(SessionMessage::DeleteSession {
                session_id: 42,
                generation: old_generation,
            }))
            .await
            .unwrap();
        // The id is released only after the record is gone.
        wait_until("the deletion", || {
            layer.is_pool_empty()
                && layer.reserved_ids.lock().is_empty()
                && kv.get(&session_key(42)).unwrap().is_none()
        })
        .await;

        layer
            .handle_message_from_slim(multicast_join_request(&layer, &local_name, 42, 2))
            .await
            .unwrap();
        wait_until("the new session", || layer.pool_size() == 1).await;
        assert_ne!(
            layer.pool.read().get(&42).unwrap().generation(),
            old_generation
        );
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

    // Regression test for: multicast join fails in default unreliable mode.
    // timer_settings=None is valid (means fire-and-forget); the subscriber must
    // not reject it with "missing payload: timer options".
    #[tokio::test]
    async fn test_multicast_join_request_unreliable_mode_is_accepted() {
        let (session_layer, _rx_slim, _rx_app) = setup_session_layer();

        let local_name = make_name(&["local", "app", "v1"]);
        session_layer.add_app_name(local_name.clone(), 0);

        let source = make_name(&["remote", "app", "v1"]).with_id(1);
        // channel and control must share the same name prefix but have distinct non-null IDs
        let channel = make_name(&["ch", "data", "v1"]).with_id(10);
        let control = make_name(&["ch", "data", "v1"]).with_id(11);

        let message = Message::builder()
            .source(source)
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
            .unwrap();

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
}
