// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;

use std::time::Duration;

use display_error_chain::ErrorChainExt;
use slim_config::server::ServerConfig;
use slim_session::subscription_manager::SubscriptionManager;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_retry::RetryIf;
use tokio_stream::{Stream, StreamExt, wrappers::ReceiverStream};
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};
use tracing::{debug, error, info, warn};

use crate::api::proto::api::v1::control_message::Payload;
use crate::api::proto::api::v1::controller_service_server::ControllerServiceServer;
use crate::api::proto::api::v1::{
    self, AuthMethod, ConnectionDetails, ConnectionDirection, ConnectionListResponse,
    ConnectionType, RouteListResponse,
};
use crate::api::proto::api::v1::{
    ConnectionEntry, ControlMessage, RouteEntry,
    controller_service_client::ControllerServiceClient,
    controller_service_server::ControllerService as GrpcControllerService,
};
use crate::errors::ControllerError;
use prost_types::Struct;
use slim_config::client::{
    ClientConfig, RequiredAuthMethod, ServerConnectionConfig, TransportChannel,
};
use slim_config::grpc::client::AuthenticationConfig as ClientAuthenticationConfig;
use slim_config::server::AuthenticationConfig;
use slim_datapath::api::ProtoMessage as DataPlaneMessage;
use slim_datapath::api::{NameId, ProtoName};
use slim_datapath::controller_events::{DataPlaneEvent, SubscriptionChange};
use slim_datapath::message_processing::MessageProcessor;
use slim_datapath::messages::utils::SlimHeaderFlags;
use slim_datapath::tables::{ConnType, SubscriptionTable};

/// A registered control plane session must last this long to count as stable:
/// a shorter one makes the next reconnect wait for the next delay of the
/// configured backoff instead of starting over from the first, so a control
/// plane that acks and then drops us is backed off from (with an exponential
/// backoff; a fixed interval is the same delay every time).
const STABLE_SESSION: Duration = Duration::from_secs(60);

/// Clears the "retry task running" flag if the retry task is dropped without
/// clearing it itself. It is created before the task is spawned and moved into
/// it, so it also covers a task that is dropped before it ever ran.
struct QueueRetryFlag {
    controller: ControllerService,
    armed: bool,
}

impl Drop for QueueRetryFlag {
    fn drop(&mut self) {
        if self.armed {
            self.controller
                .inner
                .queue_retry_active
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Upper bound for connecting, opening the control stream and getting the
/// registration acknowledged.
const HANDSHAKE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(3)
} else {
    Duration::from_secs(30)
};

/// Lower bound for the wait after a lost session, so a backoff with a zero
/// delay cannot make the client reconnect in a tight loop.
const MIN_RECONNECT_DELAY: Duration = Duration::from_millis(100);

/// The same backoff without its limit on the number of attempts.
fn unlimited_backoff(
    backoff: &slim_config::grpc::client::BackoffConfig,
) -> slim_config::grpc::client::BackoffConfig {
    use slim_config::grpc::client::BackoffConfig;

    match backoff.clone() {
        BackoffConfig::Exponential(mut b) => {
            b.max_attempts = usize::MAX;
            BackoffConfig::Exponential(b)
        }
        BackoffConfig::FixedInterval(mut b) => {
            b.max_attempts = usize::MAX;
            BackoffConfig::FixedInterval(b)
        }
    }
}

/// Cap for the count of consecutive unstable sessions (only used to index the
/// backoff strategy).
const MAX_FLAPS: usize = 1024;

/// An acknowledged control plane session: the sender, the incoming stream and
/// the registration response.
type ControlSession = (
    mpsc::Sender<Result<ControlMessage, Status>>,
    tonic::Streaming<ControlMessage>,
    v1::RegisterNodeResponse,
);

/// Why a registration attempt did not produce a session.
enum RegisterError {
    /// Cancelled or draining.
    Shutdown,
    /// The configuration cannot work; retrying is pointless.
    Unusable(ControllerError),
    /// Connection, handshake or rejection failure; retry with backoff.
    Retry(String),
}

type TxChannel = mpsc::Sender<Result<ControlMessage, Status>>;
type TxChannels = HashMap<String, TxChannel>;

/// Maximum number of queued subscription notifications
const MAX_QUEUED_NOTIFICATIONS: usize = 1000;

/// How often delivery of queued notifications is retried while a channel is full.
const QUEUE_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Timeout for waiting on a subscription ack from the datapath.
const SUBSCRIPTION_ACK_TIMEOUT: Duration = Duration::from_secs(30);

/// Delay before the first attempt to re-create a control plane link whose
/// connection dropped. It doubles after every attempt, up to
/// `LINK_RESTORE_MAX_DELAY`.
const LINK_RESTORE_INITIAL_DELAY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(1)
};

/// Upper bound for the delay between two attempts to re-create a link.
const LINK_RESTORE_MAX_DELAY: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(30)
};

/// Connect timeout of the connections that restore a link, when the link
/// configuration sets none.
const LINK_RESTORE_CONNECT_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(10)
};

/// Time a restore attempt is given, beyond the connect timeout, to open the
/// stream of the link and negotiate it. The connect timeout only bounds the
/// transport connect: a peer (or a proxy in front of it) that accepts the
/// connection but never answers the stream would otherwise hold the restore
/// forever.
const LINK_RESTORE_HANDSHAKE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(30)
};

/// A link must stay up this long for its next drop to be restored after the
/// first delay again. A link that the remote end keeps dropping right after
/// it is created is therefore backed off from.
const LINK_RESTORE_STABLE: Duration = Duration::from_secs(30);

/// Delay before restore attempt number `attempt` (starting at 0).
fn link_restore_delay(attempt: u32) -> Duration {
    LINK_RESTORE_INITIAL_DELAY
        .saturating_mul(2u32.saturating_pow(attempt.min(16)))
        .min(LINK_RESTORE_MAX_DELAY)
}

/// A link of the desired state last applied by the control plane, with the
/// routes that use it.
#[derive(Clone)]
struct DesiredLink {
    connection: v1::Connection,
    routes: Vec<v1::Route>,
}

/// A route created by the controller on the connection of a link.
#[derive(Clone, Debug)]
struct RouteSub {
    /// Id of the subscribe, to correlate the ack of the unsubscribe.
    sub_id: u64,
    /// Link the route was set on. Connection ids are reused, so this tells
    /// the routes of a dropped link apart from those of a later connection
    /// that got the same id.
    link_id: String,
}

impl RouteSub {
    fn new(sub_id: u64, route: &v1::Route) -> Self {
        RouteSub {
            sub_id,
            link_id: route_link_id(route).to_string(),
        }
    }
}

/// Link of a route, trimmed; empty if the route has none.
fn route_link_id(route: &v1::Route) -> &str {
    route.link_id.as_deref().map(str::trim).unwrap_or_default()
}

/// Restore bookkeeping of a control plane link.
struct LinkRestoreState {
    /// Index of the next restore attempt in the backoff. It only starts over
    /// when a link that stayed up for `LINK_RESTORE_STABLE` drops.
    attempt: u32,
    /// When the current connection of the link was created.
    up_since: std::time::Instant,
    /// A restore task is scheduled or running for the link.
    restoring: bool,
}

/// Result of an attempt to re-create a dropped link.
enum LinkRestore {
    /// The link was re-created.
    Restored,
    /// The link is no longer desired, or another task already re-created it.
    NotNeeded,
    /// The attempt failed; retry later.
    Failed(String),
}

/// Owned by the task that restores a link: clears the `restoring` flag of
/// the link when the task ends, also if it panics or is aborted.
struct LinkRestoreGuard {
    controller: ControllerService,
    link_id: String,
    /// False once the flag was cleared by `finish`: a later restore task of
    /// the link may own it by then.
    armed: bool,
}

impl LinkRestoreGuard {
    /// Called when a restore of the link ends. Returns true if the link must
    /// be restored again: it is still desired but has no live connection,
    /// typically because the restored connection dropped before the restore
    /// ended, and `handle_link_down` does not schedule a restore while one is
    /// in progress. Otherwise clears the `restoring` flag.
    ///
    /// The check is made under the `link_restores` lock, under which
    /// `handle_link_down` tests the flag, and a dropped connection is removed
    /// before its `LinkDown` is sent: a drop is either seen here or schedules
    /// a new restore.
    fn finish(&mut self) -> bool {
        let inner = &self.controller.inner;
        let mut restores = inner.link_restores.lock();
        let again = !inner.link_restore_token.is_cancelled()
            && inner.desired_links.lock().contains_key(&self.link_id)
            && matches!(
                self.controller.resolve_connection_by_link_id(&self.link_id),
                Ok(None)
            );
        match restores.get_mut(&self.link_id) {
            Some(state) if again => {
                if state.up_since.elapsed() >= LINK_RESTORE_STABLE {
                    state.attempt = 0;
                }
                true
            }
            Some(state) => {
                state.restoring = false;
                self.armed = false;
                false
            }
            None => {
                self.armed = false;
                false
            }
        }
    }
}

impl Drop for LinkRestoreGuard {
    fn drop(&mut self) {
        if self.armed
            && let Some(state) = self
                .controller
                .inner
                .link_restores
                .lock()
                .get_mut(&self.link_id)
        {
            state.restoring = false;
        }
    }
}

use slim_auth::auth_provider::AuthProvider;
use slim_auth::traits::TokenProvider;

/// Settings struct for creating a ControlPlane instance
#[derive(Clone)]
pub struct ControlPlaneSettings {
    /// Node ID of this SLIM instance
    pub id: String,
    /// Optional group name
    pub domain_name: Option<String>,
    /// Server configurations
    pub servers: Vec<ServerConfig>,
    /// Client configurations
    pub clients: Vec<ClientConfig>,
    /// Client configurations for server nodes
    pub outbound_clients: Vec<ClientConfig>,
    /// Data-plane client configurations (dataplane.clients in the service config).
    /// Used as a credential fallback for CP-managed outbound links when no
    /// outbound_clients entry matches, so users don't have to duplicate credentials.
    pub dataplane_clients: Vec<ClientConfig>,
    /// Message processor instance
    pub message_processor: MessageProcessor,
    /// array of connection details used by the control
    /// plane to store the connection settings (e.g., TLS settings).
    pub connection_details: Vec<ConnectionDetails>,
    /// Optional auth provider for generating registration credentials.
    pub auth_provider: Option<AuthProvider>,
}

/// Inner structure for the controller service
/// This structure holds the internal state of the controller service,
/// including the ID, message processor, connections, and channels.
/// It is normally wrapped in an Arc to allow shared ownership across multiple threads.
struct ControllerServiceInternal {
    /// Node ID of this SLIM instance
    id: String,

    /// optional group name
    domain_name: Option<String>,

    /// underlying message processor
    message_processor: MessageProcessor,

    /// channel to send messages into the datapath
    tx_slim: mpsc::Sender<Result<DataPlaneMessage, Status>>,

    /// channels to send control messages
    tx_channels: parking_lot::RwLock<TxChannels>,

    /// cancellation token for graceful shutdown
    cancellation_tokens: parking_lot::RwLock<HashMap<String, CancellationToken>>,

    /// drain watch channel
    drain_watch: parking_lot::RwLock<Option<drain::Watch>>,

    /// queue for pending subscription notifications when connections are down
    pending_notifications: Arc<parking_lot::Mutex<VecDeque<ControlMessage>>>,

    /// True while a task is retrying delivery of notifications that were kept
    /// queued because a channel was full.
    queue_retry_active: std::sync::atomic::AtomicBool,

    /// Manages pending subscription ack tracking (id generation, registration, resolution).
    subscription_manager: SubscriptionManager,

    /// connection details used by control plane to store connection settings
    connection_details: Vec<ConnectionDetails>,

    /// Maps (subscription_name, conn_id) → the route created on that
    /// connection, for route tracking
    route_subscription_ids: parking_lot::Mutex<HashMap<(ProtoName, u64), RouteSub>>,

    /// Reverse index: link_id → conn_id for O(1) lookup.
    /// Populated lazily on first resolve and eagerly on connection create/delete.
    link_id_to_conn_id: parking_lot::RwLock<HashMap<String, u64>>,

    /// Links of the last desired state applied by a reconcile command, keyed
    /// by link_id, kept up to date by later commands that delete links or
    /// change their routes. When the connection of one of these links drops,
    /// the node re-creates it and re-applies its routes without waiting for
    /// the next push of the control plane. A link removed by the control plane
    /// is removed from here before it is disconnected, so it is not restored.
    desired_links: parking_lot::Mutex<HashMap<String, DesiredLink>>,

    /// Serializes the handling of configuration commands with the restoration
    /// of dropped links, so a link is never left with two connections. A
    /// restore holds it to check the link and to adopt its new connection,
    /// but not while connecting.
    link_ops: tokio::sync::Mutex<()>,

    /// Restore bookkeeping of the control plane links, keyed by link_id.
    link_restores: parking_lot::Mutex<HashMap<String, LinkRestoreState>>,

    /// Taken by a restore after it applied the routes of the link, before the
    /// restore task ends: a test holds it to drop the restored link then.
    #[cfg(test)]
    restore_gate: tokio::sync::Mutex<()>,

    /// Cancelled when the controller stops, to end the tasks that restore
    /// control plane links.
    link_restore_token: CancellationToken,

    /// JoinHandles for control-plane stream processing tasks, keyed by endpoint.
    stream_handles: parking_lot::Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,

    /// Endpoints whose registered session left state behind (links, routes)
    /// that must be cleared before the next session is established.
    registered_endpoints: parking_lot::Mutex<std::collections::HashSet<String>>,

    /// control plane client configurations (all of them, whichever caller
    /// triggers a delivery retry)
    clients: parking_lot::RwLock<Vec<ClientConfig>>,

    /// connection details for CP reconciled outbound data-plane connections
    outbound_clients: Vec<ClientConfig>,

    /// Data-plane client configurations (dataplane.clients in the service config).
    /// Used as a credential fallback for CP-managed outbound links when no
    /// outbound_clients entry matches, so users don't need to duplicate credentials.
    dataplane_clients: Vec<ClientConfig>,

    /// Optional auth provider for generating registration credentials.
    auth_provider: Option<AuthProvider>,
}

#[derive(Clone)]
struct ControllerService {
    /// internal service state
    inner: Arc<ControllerServiceInternal>,
}

/// The ControlPlane service is the main entry point for the controller service.
pub struct ControlPlane {
    /// servers
    servers: Vec<ServerConfig>,

    /// clients
    clients: Vec<ClientConfig>,

    /// drain signal channel
    drain_signal: parking_lot::RwLock<Option<drain::Signal>>,

    /// controller
    controller: ControllerService,

    /// channel to receive events (subscription acks included) from the
    /// datapath, to be used in listen_from_data_plane. `None` once the listener
    /// started.
    rx: Option<mpsc::Receiver<DataPlaneEvent>>,
}

/// ControllerServiceInternal implements Drop trait to cancel all running listeners and
/// clean up resources.
impl Drop for ControlPlane {
    fn drop(&mut self) {
        // cancel all running listeners
        for (_endpoint, token) in self.controller.inner.cancellation_tokens.write().drain() {
            token.cancel();
        }
    }
}

/// Canonicalize a gRPC endpoint for comparison by ensuring the scheme's default
/// port is always present. This lets "https://host" and "https://host:443"
/// match even when one form omits the explicit port.
fn canonical_endpoint(ep: &str) -> String {
    let (prefix_len, default_port) = if ep.starts_with("https://") {
        (8usize, "443")
    } else if ep.starts_with("http://") {
        (7usize, "80")
    } else {
        return ep.to_string();
    };
    let host_part = &ep[prefix_len..];
    if !host_part.contains(':') {
        format!("{}:{}", ep, default_port)
    } else {
        ep.to_string()
    }
}

pub(crate) fn from_server_config(server_config: &ServerConfig) -> ConnectionDetails {
    let mut endpoint = server_config.endpoint.clone();
    let mut external_endpoint = None;
    let mut spire_socket_path = None;
    let mut trust_domain = None;
    let mut client_config_tls_insecure: Option<bool> = None;
    let mut remaining_fields = std::collections::BTreeMap::new();

    if let Some(m) = &server_config.metadata {
        for (k, v) in &m.inner {
            match k.as_str() {
                "local_endpoint" => {
                    if let Some(s) = v.as_str()
                        && !s.is_empty()
                    {
                        endpoint = s.to_string();
                    }
                }
                "external_endpoint" => {
                    if let Some(s) = v.as_str()
                        && !s.is_empty()
                    {
                        external_endpoint = Some(s.to_string());
                    }
                }
                "spire_socket_path" => {
                    if let Some(s) = v.as_str()
                        && !s.is_empty()
                    {
                        spire_socket_path = Some(s.to_string());
                    }
                }
                "trust_domain" => {
                    if let Some(s) = v.as_str()
                        && !s.is_empty()
                    {
                        trust_domain = Some(s.to_string());
                    }
                }
                "client_config" => {
                    // When client_config is present it owns the remote TLS decision;
                    // the server-level tls.insecure only governs local (intra-cluster)
                    // connections and must not be used as a fallback.
                    // Default to insecure=true so that absence of a tls section means
                    // no TLS rather than inheriting the server-level flag.
                    if let Some(cc) = v.as_map() {
                        let insecure = cc
                            .inner
                            .get("tls")
                            .and_then(|v| v.as_map())
                            .and_then(|tls| tls.inner.get("insecure"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        client_config_tls_insecure = Some(insecure);
                    }
                    remaining_fields.insert(k.clone(), prost_types::Value::from(v));
                }
                _ => {
                    remaining_fields.insert(k.clone(), prost_types::Value::from(v));
                }
            }
        }
    }

    // tls_required is true when:
    // - client_config is present and client_config.tls.insecure is false (remote TLS config
    //   wins; absence of tls section defaults to insecure=true, i.e. no TLS)
    // - or client_config is absent and the server-level TLS is not insecure (fallback)
    // - or a SPIRE socket path is configured
    let tls_required = client_config_tls_insecure
        .map(|insecure| !insecure)
        .unwrap_or(!server_config.tls_setting.insecure)
        || spire_socket_path.is_some();
    // AuthenticationConfig::Spire is gated to non-windows in slim-config.
    #[cfg(not(target_family = "windows"))]
    let auth_is_spire = matches!(server_config.auth, AuthenticationConfig::Spire(_));
    #[cfg(target_family = "windows")]
    let auth_is_spire = false;
    let auth_method = if spire_socket_path.is_some() || trust_domain.is_some() || auth_is_spire {
        AuthMethod::Spire
    } else {
        match &server_config.auth {
            AuthenticationConfig::Basic(_) => AuthMethod::Basic,
            AuthenticationConfig::Jwt(_) => AuthMethod::Jwt,
            AuthenticationConfig::Oidc(_) => AuthMethod::Oidc,
            _ => AuthMethod::None,
        }
    } as i32;
    let metadata = if remaining_fields.is_empty() {
        None
    } else {
        Some(Struct {
            fields: remaining_fields,
        })
    };

    ConnectionDetails {
        endpoint,
        external_endpoint,
        tls_required,
        auth_method,
        spire_trust_domain: trust_domain,
        metadata,
    }
}

/// ControlPlane implements the service trait for the controller service.
impl ControlPlane {
    /// Create a new ControlPlane service instance
    /// This function initializes the ControlPlane with the given ID, servers, clients, and message processor.
    /// It also sets up the internal state, including the connections and channels.
    /// # Arguments
    /// * `id` - The ID of the SLIM instance.
    /// * `servers` - A vector of server configurations.
    /// * `clients` - A vector of client configurations.
    /// * `drain_rx` - A drain watch channel for graceful shutdown.
    /// * `message_processor` - An Arc to the message processor instance.
    /// * `pubsub_servers` - A slice of server configurations for pub/sub connections.
    /// # Returns
    /// A new instance of ControlPlane.
    /// # Errors
    /// Returns [`ControllerError::DataPlaneRegistration`] if the controller
    /// cannot be registered with the message processor, e.g. because another
    /// live controller is already registered with it.
    pub fn new(config: ControlPlaneSettings) -> Result<Self, ControllerError> {
        // connect to the message processor: send messages into the data plane
        // with tx_slim, receive its events on rx
        let (tx_slim, rx) = config
            .message_processor
            .register_controller()
            .map_err(ControllerError::DataPlaneRegistration)?;

        let (signal, watch) = drain::channel();

        Ok(ControlPlane {
            servers: config.servers,
            clients: config.clients.clone(),
            controller: ControllerService {
                inner: Arc::new(ControllerServiceInternal {
                    id: config.id,
                    domain_name: config.domain_name,
                    message_processor: config.message_processor,
                    subscription_manager: SubscriptionManager::new(tx_slim.clone()),
                    tx_slim,
                    tx_channels: parking_lot::RwLock::new(HashMap::new()),
                    cancellation_tokens: parking_lot::RwLock::new(HashMap::new()),
                    drain_watch: parking_lot::RwLock::new(Some(watch)),
                    pending_notifications: Arc::new(parking_lot::Mutex::new(VecDeque::new())),
                    queue_retry_active: std::sync::atomic::AtomicBool::new(false),
                    connection_details: config.connection_details,
                    route_subscription_ids: parking_lot::Mutex::new(HashMap::new()),
                    link_id_to_conn_id: parking_lot::RwLock::new(HashMap::new()),
                    desired_links: parking_lot::Mutex::new(HashMap::new()),
                    link_ops: tokio::sync::Mutex::new(()),
                    link_restores: parking_lot::Mutex::new(HashMap::new()),
                    #[cfg(test)]
                    restore_gate: tokio::sync::Mutex::new(()),
                    link_restore_token: CancellationToken::new(),
                    stream_handles: parking_lot::Mutex::new(HashMap::new()),
                    registered_endpoints: parking_lot::Mutex::new(std::collections::HashSet::new()),
                    clients: parking_lot::RwLock::new(config.clients),
                    outbound_clients: config.outbound_clients,
                    dataplane_clients: config.dataplane_clients,
                    auth_provider: config.auth_provider,
                }),
            },
            drain_signal: parking_lot::RwLock::new(Some(signal)),
            rx: Some(rx),
        })
    }

    /// Take an existing ControlPlane instance and return a new one with the provided clients.
    pub fn with_clients(mut self, clients: Vec<ClientConfig>) -> Self {
        *self.controller.inner.clients.write() = clients.clone();
        self.clients = clients;
        self
    }

    /// Take an existing ControlPlane instance and return a new one with the provided servers.
    pub fn with_servers(mut self, servers: Vec<ServerConfig>) -> Self {
        self.servers = servers;
        self
    }

    /// Run the clients and servers of the ControlPlane service.
    /// This function starts all the servers and clients defined in the ControlPlane.
    /// # Returns
    /// A Result indicating success or failure of the operation.
    /// # Errors
    /// Returns an error if a server cannot be started or a client configuration
    /// is invalid (empty endpoint, unknown scheme, unusable transport or TLS
    /// settings). Clients do not wait for the control plane: they connect and
    /// register in the background, retrying with the configured backoff, so an
    /// unreachable or rejecting control plane is only reported in the logs.
    pub async fn run(&mut self) -> Result<(), ControllerError> {
        let rx = self.rx.take().ok_or(ControllerError::AlreadyStarted)?;

        // Collect servers to avoid borrowing self both mutably and immutably
        let servers = self.servers.clone();
        let clients = self.clients.clone();

        // Check every client configuration before starting anything, so a bad one
        // fails `run()` cleanly instead of after other clients were started.
        let mut endpoints = std::collections::HashSet::new();
        for client in &clients {
            Self::check_client_config(client)?;
            if !endpoints.insert(canonical_endpoint(&client.endpoint)) {
                return Err(ControllerError::ClientAlreadyRunning(
                    client.endpoint.clone(),
                ));
            }
        }

        // run all servers
        for server in servers {
            self.run_server(server).await?;
        }

        // run all clients
        for client in clients {
            self.run_client(client).await?;
        }

        self.listen_from_data_plane(rx).await?;

        Ok(())
    }

    pub async fn deregister(&self) -> Result<(), ControllerError> {
        let node_id = self.controller.inner.id.clone();
        let deregister_msg = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::DeregisterNodeRequest(v1::DeregisterNodeRequest {
                node: Some(v1::Node { id: node_id }),
            })),
        };
        let channels: Vec<(String, TxChannel)> = self
            .controller
            .inner
            .tx_channels
            .read()
            .iter()
            .map(|(ep, tx)| (ep.clone(), tx.clone()))
            .collect();
        for (endpoint, tx) in channels {
            if let Err(e) = tx.send(Ok(deregister_msg.clone())).await {
                error!(%endpoint, error = %e, "failed to send deregister request");
            }
        }
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<(), ControllerError> {
        // Get signal drain
        let signal = self
            .drain_signal
            .write()
            .take()
            .ok_or(ControllerError::AlreadyStopped)?;

        // Stop restoring control plane links.
        self.controller.inner.link_restore_token.cancel();

        // Stop everything using the cancellation tokens
        self.controller
            .inner
            .cancellation_tokens
            .write()
            .drain()
            .for_each(|(endpoint, token)| {
                info!(%endpoint, "stopping");
                token.cancel();
            });

        // Drop watch channel
        self.controller.inner.drain_watch.write().take();

        // Wait for drain to complete
        signal.drain().await;

        Ok(())
    }

    async fn listen_from_data_plane(
        &mut self,
        mut rx: mpsc::Receiver<DataPlaneEvent>,
    ) -> Result<(), ControllerError> {
        let cancellation_token = CancellationToken::new();
        let cancellation_token_clone = cancellation_token.clone();

        self.controller
            .inner
            .cancellation_tokens
            .write()
            .insert("DATA_PLANE".to_string(), cancellation_token_clone);

        let clients = self.clients.clone();
        let controller = self.controller.clone();

        // Get a drain watch clone
        let watch = self.controller.drain_watch()?;

        debug!("Starting data plane listener");
        tokio::spawn(async move {
            let mut drain_fut = std::pin::pin!(watch.signaled());
            loop {
                tokio::select! {
                    event = rx.recv() => {
                        match event {
                            Some(event) => {
                                controller.handle_data_plane_event(event, &clients).await;
                            }
                            None => {
                                debug!("Data plane events channel closed.");
                                break;
                            }
                        }
                    }
                    _ = cancellation_token.cancelled() => {
                        debug!("shutting down stream on cancellation token");
                        break;
                    }
                    _ = &mut drain_fut => {
                        debug!("shutting down stream on drain");
                        break;
                    }
                }
            }
        });
        Ok(())
    }

    /// Stop the ControlPlane service.
    /// This function stops all running listeners and cancels any ongoing operations.
    /// It cleans up the internal state and ensures that all resources are released properly.
    pub fn stop(&mut self) {
        info!("stopping controller service");

        // stop restoring control plane links
        self.controller.inner.link_restore_token.cancel();

        // cancel all running listeners
        for (endpoint, token) in self.controller.inner.cancellation_tokens.write().drain() {
            info!(%endpoint, "stopping");
            token.cancel();
        }
    }

    /// Static checks of a client configuration, so a typo fails `run()` instead
    /// of being retried forever in the background. Failures that may go away
    /// (control plane down, certificates not written yet) are retried by the
    /// client task.
    fn check_client_config(client: &ClientConfig) -> Result<(), ControllerError> {
        slim_config::component::configuration::Configuration::validate(client)?;
        if client.resolved_transport() != slim_config::transport::TransportProtocol::Grpc {
            return Err(ControllerError::ConfigError(
                slim_config::errors::ConfigError::GrpcChannelUnsupportedTransport,
            ));
        }
        // `validate` lets a bare `host:port` through, but the channel can only
        // be built for these schemes, so it would be retried forever.
        if !["http://", "https://", "unix://"]
            .iter()
            .any(|scheme| client.endpoint.starts_with(scheme))
        {
            return Err(ControllerError::ConfigError(
                slim_config::errors::ConfigError::InvalidEndpointScheme,
            ));
        }
        Ok(())
    }

    /// Run a client configuration.
    /// Spawns the task that connects to the control plane and keeps a
    /// registered session (see `run_client_loop`). It does not wait for the
    /// connection. Fails if the client is already running.
    async fn run_client(&mut self, client: ClientConfig) -> Result<(), ControllerError> {
        if self
            .controller
            .inner
            .cancellation_tokens
            .read()
            .contains_key(&client.endpoint)
        {
            return Err(ControllerError::ClientAlreadyRunning(client.endpoint));
        }

        let cancellation_token = CancellationToken::new();

        // Register the token first so `stop()` can cancel a client that is still
        // connecting or retrying.
        self.controller
            .inner
            .cancellation_tokens
            .write()
            .insert(client.endpoint.clone(), cancellation_token.clone());

        // The client task connects, registers (retrying with backoff) and then
        // processes the stream; `run` does not wait for the control plane.
        let handle = match self
            .controller
            .spawn_client(client.clone(), cancellation_token)
        {
            Ok(handle) => handle,
            Err(e) => {
                self.controller
                    .inner
                    .cancellation_tokens
                    .write()
                    .remove(&client.endpoint);
                return Err(e);
            }
        };
        self.controller
            .inner
            .stream_handles
            .lock()
            .insert(client.endpoint.clone(), handle);

        Ok(())
    }

    /// Run a server configuration.
    /// This function starts a server using the provided server configuration.
    /// It checks if the server is already running and if not, it starts a new server.
    pub async fn run_server(&mut self, config: ServerConfig) -> Result<(), ControllerError> {
        // Check if the server is already running
        if self
            .controller
            .inner
            .cancellation_tokens
            .read()
            .contains_key(&config.endpoint)
        {
            error!(endpoint = config.endpoint, "server is already running",);
            return Err(ControllerError::ServerAlreadyRunning(config.endpoint));
        }

        let token = config
            .run_grpc_server(
                &[ControllerServiceServer::new(self.controller.clone())],
                self.controller.drain_watch()?,
            )
            .await?;

        // Store the cancellation token in the controller service
        self.controller
            .inner
            .cancellation_tokens
            .write()
            .insert(config.endpoint.clone(), token.clone());

        info!(%config.endpoint, "started controlplane server");

        Ok(())
    }
}

/// Removes a stream's sender from `tx_channels` on drop, but only if the entry
/// still belongs to that stream (a newer stream may have replaced it).
struct TxChannelGuard {
    controller: ControllerService,
    endpoint: String,
    tx: TxChannel,
}

impl Drop for TxChannelGuard {
    fn drop(&mut self) {
        let mut channels = self.controller.inner.tx_channels.write();
        if channels
            .get(&self.endpoint)
            .is_some_and(|tx| tx.same_channel(&self.tx))
        {
            channels.remove(&self.endpoint);
        }
    }
}

impl ControllerService {
    fn resolve_connection_by_link_id(&self, link_id: &str) -> Result<Option<u64>, String> {
        let cached = self.inner.link_id_to_conn_id.read().get(link_id).copied();
        if let Some(conn_id) = cached {
            if self
                .inner
                .message_processor
                .connection_table()
                .get(conn_id)
                .is_some_and(|conn| conn.link_id().as_deref() == Some(link_id))
            {
                return Ok(Some(conn_id));
            }
            self.inner.link_id_to_conn_id.write().remove(link_id);
        }

        let mut resolved: Option<u64> = None;
        self.inner
            .message_processor
            .connection_table()
            .for_each(|id, conn| {
                if conn.link_id().as_deref() == Some(link_id) && resolved.is_none() {
                    resolved = Some(id);
                }
            });

        if let Some(conn_id) = resolved {
            self.inner
                .link_id_to_conn_id
                .write()
                .insert(link_id.to_string(), conn_id);
        }

        Ok(resolved)
    }

    fn disconnect_connection_by_link_id(&self, link_id: &str) -> Result<(), String> {
        if link_id.trim().is_empty() {
            return Err("link_id cannot be empty".to_string());
        }

        let conn_id = match self.resolve_connection_by_link_id(link_id)? {
            Some(id) => id,
            None => {
                return Err(format!("Connection with link_id {} not found", link_id));
            }
        };

        if let Err(e) = self.inner.message_processor.disconnect(conn_id) {
            // Best-effort delete: local/control-plane connections can lack config_data.
            info!(
                link_id = %link_id,
                conn_id,
                error = %e,
                "Disconnect returned an error; continuing delete flow"
            );
        }

        self.inner.link_id_to_conn_id.write().remove(link_id);
        self.inner
            .route_subscription_ids
            .lock()
            .retain(|(_name, cid), _| *cid != conn_id);

        info!(link_id = %link_id, conn_id, "Successfully deleted connection by link_id");
        Ok(())
    }

    fn resolve_route_connection(&self, route: &v1::Route) -> Result<Option<u64>, String> {
        if let Some(link_id) = &route.link_id {
            let trimmed = link_id.trim();
            if !trimmed.is_empty() {
                return self.resolve_connection_by_link_id(trimmed);
            }
        }

        Ok(None)
    }

    async fn diff_connections(
        &self,
        desired_connections: &[v1::Connection],
    ) -> Vec<v1::ConnectionAck> {
        let mut connections_status = Vec::new();

        let desired_link_ids: std::collections::HashSet<String> = desired_connections
            .iter()
            .map(|c| c.link_id.clone())
            .collect();

        let mut live_outgoing_link_ids: Vec<String> = Vec::new();
        self.inner
            .message_processor
            .connection_table()
            .for_each(|_id, conn| {
                // Only manage Remote connections (CP-managed inter-group links).
                // Peer connections are managed by the peer sync system and must not
                // be deleted by the reconciler.
                if conn.is_outgoing()
                    && conn.connection_type() == slim_datapath::tables::ConnType::Remote
                    && let Some(lid) = conn.link_id()
                    && !lid.is_empty()
                {
                    live_outgoing_link_ids.push(lid);
                }
            });

        for link_id in &live_outgoing_link_ids {
            if desired_link_ids.contains(link_id) {
                continue;
            }
            info!(link_id = %link_id, "desired state: removing connection");
            let mut success = true;
            let mut error_msg = String::new();
            if let Err(err) = self.disconnect_connection_by_link_id(link_id) {
                success = false;
                error_msg = err;
            }
            connections_status.push(v1::ConnectionAck {
                link_id: link_id.clone(),
                success,
                error_msg,
            });
        }

        for conn in desired_connections {
            let link_id = &conn.link_id;
            if link_id.is_empty() {
                continue;
            }

            let already_exists = match self.resolve_connection_by_link_id(link_id) {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(err) => {
                    connections_status.push(v1::ConnectionAck {
                        link_id: link_id.clone(),
                        success: false,
                        error_msg: err,
                    });
                    continue;
                }
            };

            if already_exists {
                connections_status.push(v1::ConnectionAck {
                    link_id: link_id.clone(),
                    success: true,
                    error_msg: String::new(),
                });
                continue;
            }

            info!(?conn, "desired state: creating connection");
            let (success, error_msg) = match self.connect_remote_link(conn).await {
                Ok(_) => (true, String::new()),
                Err(err) => (false, err),
            };

            connections_status.push(v1::ConnectionAck {
                link_id: link_id.clone(),
                success,
                error_msg,
            });
        }

        connections_status
    }

    /// Create the outgoing data-plane connection of a control plane link and
    /// map its link_id to the new connection. Returns the connection id.
    async fn connect_remote_link(&self, conn: &v1::Connection) -> Result<u64, String> {
        let client_config = self.link_client_config(conn)?;
        let (_, conn_id) = self
            .inner
            .message_processor
            .connect(client_config, None, None)
            .await
            .map_err(|e| format!("Connection failed: {}", e))?;
        self.adopt_link_connection(&conn.link_id, conn_id);
        Ok(conn_id)
    }

    /// Client configuration of the outgoing connection of a control plane
    /// link.
    fn link_client_config(&self, conn: &v1::Connection) -> Result<ClientConfig, String> {
        let link_id = &conn.link_id;
        let server_config = serde_json::from_str::<ServerConnectionConfig>(&conn.config_data)
            .map_err(|e| format!("Failed to parse config: {}", e))?;

        let target_ep = canonical_endpoint(&server_config.endpoint);
        let mut client_config = self
            .inner
            .outbound_clients
            .iter()
            .find(|c| canonical_endpoint(&c.endpoint) == target_ep)
            .or_else(|| {
                // Fall back to the default outbound entry (empty endpoint),
                // which acts as a credential template for any CP-assigned link
                // that has no specific per-endpoint entry.
                self.inner
                    .outbound_clients
                    .iter()
                    .find(|c| c.endpoint.is_empty())
            })
            .or_else(|| {
                // Finally fall back to dataplane.clients: reuse credentials
                // the node already has for this endpoint so users don't have
                // to duplicate them under controller.outbound_clients.
                self.inner
                    .dataplane_clients
                    .iter()
                    .find(|c| canonical_endpoint(&c.endpoint) == target_ep)
            })
            .cloned()
            .unwrap_or_default();

        client_config
            .merge_server_requirements(&server_config)
            .map_err(|err| {
                format!(
                    "Failed to merge connection config to client config: {}",
                    err
                )
            })?;

        if matches!(
            server_config.auth_method,
            // Spire config is not mandatory. If not set falls back to default
            // socket path.
            RequiredAuthMethod::Basic | RequiredAuthMethod::Jwt | RequiredAuthMethod::Oidc
        ) && matches!(client_config.auth, ClientAuthenticationConfig::None)
        {
            return Err(format!(
                "no local credentials configured for {}",
                server_config.endpoint
            ));
        }

        client_config.link_id = link_id.clone();
        client_config.connection_type = ConnType::Remote;
        Ok(client_config)
    }

    /// Map `link_id` to its new connection `conn_id`.
    fn adopt_link_connection(&self, link_id: &str, conn_id: u64) {
        self.inner
            .link_id_to_conn_id
            .write()
            .insert(link_id.to_string(), conn_id);
        self.inner
            .link_restores
            .lock()
            .entry(link_id.to_string())
            .and_modify(|state| state.up_since = std::time::Instant::now())
            .or_insert_with(|| LinkRestoreState {
                attempt: 0,
                up_since: std::time::Instant::now(),
                restoring: false,
            });
        info!(link_id = %link_id, conn_id, "Successfully created connection");
    }

    /// Replace the remembered desired state with the links and routes of a
    /// reconcile command.
    fn set_desired_links(&self, connections: &[v1::Connection], routes: &[v1::Route]) {
        let mut desired: HashMap<String, DesiredLink> = connections
            .iter()
            .filter(|c| !c.link_id.is_empty())
            .map(|c| {
                (
                    c.link_id.clone(),
                    DesiredLink {
                        connection: c.clone(),
                        routes: Vec::new(),
                    },
                )
            })
            .collect();
        for route in routes {
            if let Some(link) = route
                .link_id
                .as_deref()
                .and_then(|lid| desired.get_mut(lid.trim()))
            {
                link.routes.push(route.clone());
            }
        }
        // Forget the restore bookkeeping of the links that are gone, except
        // for a restore in progress, which ends on its own.
        self.inner
            .link_restores
            .lock()
            .retain(|link_id, state| state.restoring || desired.contains_key(link_id));
        *self.inner.desired_links.lock() = desired;
    }

    /// Add (`set`) or remove a route of a remembered link, for configuration
    /// commands that change routes without carrying the full desired state.
    fn update_desired_route(&self, route: &v1::Route, set: bool) {
        let Some(link_id) = route.link_id.as_deref().map(str::trim) else {
            return;
        };
        let mut desired = self.inner.desired_links.lock();
        let Some(link) = desired.get_mut(link_id) else {
            return;
        };
        link.routes.retain(|r| r.name != route.name);
        if set {
            link.routes.push(route.clone());
        }
    }

    /// Handle the drop of the outgoing Remote connection `conn_index` of the
    /// link `link_id`, reported by the data plane: if the link is still
    /// desired, re-create it in the background with its routes.
    fn handle_link_down(&self, link_id: String, conn_index: u64) {
        // Forget the dropped connection, unless the link already maps to
        // another one.
        {
            let mut map = self.inner.link_id_to_conn_id.write();
            if map.get(&link_id) == Some(&conn_index) {
                map.remove(&link_id);
            }
        }

        if let Ok(Some(live)) = self.resolve_connection_by_link_id(&link_id) {
            debug!(%link_id, conn_index, live, "link is up on another connection, ignoring stale link down");
            return;
        }
        if !self.inner.desired_links.lock().contains_key(&link_id) {
            debug!(%link_id, conn_index, "dropped link is not desired, not restoring it");
            return;
        }
        if self.inner.link_restore_token.is_cancelled() {
            return;
        }
        let Ok(watch) = self.drain_watch() else {
            return;
        };

        {
            let mut restores = self.inner.link_restores.lock();
            let state = restores
                .entry(link_id.clone())
                .or_insert_with(|| LinkRestoreState {
                    attempt: 0,
                    up_since: std::time::Instant::now(),
                    restoring: false,
                });
            if state.restoring {
                // The restore task checks the link again under this lock
                // before it ends (`LinkRestoreGuard::finish`), so this drop is
                // not lost even if the restore is about to complete.
                debug!(%link_id, conn_index, "link restore already scheduled");
                return;
            }
            if state.up_since.elapsed() >= LINK_RESTORE_STABLE {
                state.attempt = 0;
            }
            state.restoring = true;
        }

        let this = self.clone();
        tokio::spawn(async move {
            let mut guard = LinkRestoreGuard {
                controller: this.clone(),
                link_id: link_id.clone(),
                armed: true,
            };
            while this.run_link_restore(&link_id, &watch).await && guard.finish() {
                info!(%link_id, "control plane link dropped again while it was being restored");
            }
        });
    }

    /// Re-create the dropped link `link_id`, retrying with exponential backoff
    /// until it is restored, no longer desired, or the controller stops.
    /// Returns false if it ended because the controller stops.
    async fn run_link_restore(&self, link_id: &str, watch: &drain::Watch) -> bool {
        let token = self.inner.link_restore_token.clone();
        loop {
            if !self.inner.desired_links.lock().contains_key(link_id) {
                debug!(%link_id, "dropped link is no longer desired, not restoring it");
                return true;
            }
            let delay = {
                let mut restores = self.inner.link_restores.lock();
                let Some(state) = restores.get_mut(link_id) else {
                    return true;
                };
                let delay = link_restore_delay(state.attempt);
                state.attempt = state.attempt.saturating_add(1);
                delay
            };
            info!(%link_id, ?delay, "control plane link dropped, restoring it");
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = token.cancelled() => return false,
                _ = watch.clone().signaled() => return false,
            }

            let outcome = tokio::select! {
                outcome = self.restore_link(link_id) => outcome,
                _ = token.cancelled() => return false,
                _ = watch.clone().signaled() => return false,
            };
            match outcome {
                LinkRestore::Restored | LinkRestore::NotNeeded => return true,
                LinkRestore::Failed(err) => {
                    warn!(%link_id, error = %err, "failed to restore control plane link");
                }
            }
        }
    }

    /// Re-create a dropped link of the desired state and re-apply its routes.
    ///
    /// `link_ops` is held to check the link before connecting and to adopt the
    /// new connection, but not while connecting, which can take long (up to
    /// the connect timeout plus `LINK_RESTORE_HANDSHAKE_TIMEOUT`):
    /// configuration commands are processed meanwhile. A command may then
    /// delete the link or create it again; the new connection is closed in
    /// both cases, so a link is never left with two connections nor connected
    /// once the control plane removed it.
    async fn restore_link(&self, link_id: &str) -> LinkRestore {
        let mut client_config = {
            let _ops = self.inner.link_ops.lock().await;
            let Some(desired) = self.inner.desired_links.lock().get(link_id).cloned() else {
                return LinkRestore::NotNeeded;
            };
            if let Ok(Some(_)) = self.resolve_connection_by_link_id(link_id) {
                // A configuration command re-created it already.
                return LinkRestore::NotNeeded;
            }
            // The link has no live connection, so the routes tracked for it
            // went away with its connections. Forget them, so they are
            // re-created even if the new connection gets the id of the old
            // one. The routes of other links are kept, including those of a
            // connection that already reuses the id of the dropped one.
            self.inner
                .route_subscription_ids
                .lock()
                .retain(|_, sub| sub.link_id != link_id);
            match self.link_client_config(&desired.connection) {
                Ok(config) => config,
                Err(err) => return LinkRestore::Failed(err),
            }
        };
        // One connection attempt: `run_link_restore` retries with its own
        // backoff, checking between attempts that the link is still desired.
        client_config = client_config.with_backoff(
            slim_config::grpc::client::BackoffConfig::new_fixed_interval(Duration::ZERO, 0),
        );
        if client_config.connect_timeout.is_zero() {
            client_config = client_config.with_connect_timeout(LINK_RESTORE_CONNECT_TIMEOUT);
        }
        // Bound the whole attempt. Dropping the connect on timeout closes the
        // connection it was setting up, if any (see
        // `MessageProcessor::connect`), without a `LinkDown`.
        let attempt_timeout = client_config
            .connect_timeout
            .saturating_add(LINK_RESTORE_HANDSHAKE_TIMEOUT);

        let connect = self
            .inner
            .message_processor
            .connect(client_config, None, None);
        let conn_id = match tokio::time::timeout(attempt_timeout, connect).await {
            Ok(Ok((_, conn_id))) => conn_id,
            Ok(Err(err)) => return LinkRestore::Failed(format!("Connection failed: {}", err)),
            Err(_) => {
                return LinkRestore::Failed(format!(
                    "connection not established within {attempt_timeout:?}"
                ));
            }
        };

        let outcome = {
            let _ops = self.inner.link_ops.lock().await;
            self.adopt_restored_link(link_id, conn_id).await
        };
        // Lets a test drop the restored link before the restore task ends.
        #[cfg(test)]
        drop(self.inner.restore_gate.lock().await);
        outcome
    }

    /// Keep the connection `conn_id`, created to restore `link_id`, and
    /// re-apply the routes of the link, unless a configuration command
    /// removed or re-created the link while connecting. Called under
    /// `link_ops`.
    async fn adopt_restored_link(&self, link_id: &str, conn_id: u64) -> LinkRestore {
        // The control plane removed the link (or its session was cleared,
        // which does not take `link_ops`) while connecting.
        let Some(desired) = self.inner.desired_links.lock().get(link_id).cloned() else {
            self.discard_restored_connection(link_id, conn_id, "the link is no longer desired");
            return LinkRestore::NotNeeded;
        };

        let mut alive = false;
        let mut other = None;
        self.inner
            .message_processor
            .connection_table()
            .for_each(|id, conn| {
                if conn.link_id().as_deref() == Some(link_id) {
                    if id == conn_id {
                        alive = true;
                    } else if other.is_none() {
                        other = Some(id);
                    }
                }
            });
        if let Some(other) = other {
            // A configuration command created the link again meanwhile.
            self.inner
                .link_id_to_conn_id
                .write()
                .insert(link_id.to_string(), other);
            self.discard_restored_connection(
                link_id,
                conn_id,
                "the link was created again by the control plane",
            );
            return LinkRestore::NotNeeded;
        }
        if !alive {
            return LinkRestore::Failed("the new connection dropped right away".to_string());
        }

        self.adopt_link_connection(link_id, conn_id);
        let (desired_subs, failures) = self.resolve_desired_routes(&desired.routes);
        let acks = self.create_new_subscriptions(&desired_subs).await;
        for ack in failures.iter().chain(&acks).filter(|a| !a.success) {
            warn!(%link_id, route = ?ack.route, error = %ack.error_msg, "failed to restore route");
        }
        info!(
            %link_id,
            conn_id,
            routes = desired.routes.len(),
            "restored control plane link"
        );
        LinkRestore::Restored
    }

    /// Close the connection `conn_id` created to restore `link_id`, which is
    /// not needed any more.
    fn discard_restored_connection(&self, link_id: &str, conn_id: u64, reason: &str) {
        info!(%link_id, conn_id, reason, "closing the connection created to restore a link");
        let ours = self
            .inner
            .message_processor
            .connection_table()
            .get(conn_id)
            .is_some_and(|conn| conn.link_id().as_deref() == Some(link_id));
        if ours && let Err(err) = self.inner.message_processor.disconnect(conn_id) {
            debug!(%link_id, conn_id, error = %err.chain(), "failed to disconnect a restored link");
        }
        {
            let mut map = self.inner.link_id_to_conn_id.write();
            if map.get(link_id) == Some(&conn_id) {
                map.remove(link_id);
            }
        }
        self.inner
            .route_subscription_ids
            .lock()
            .retain(|(_, cid), sub| *cid != conn_id || sub.link_id != link_id);
    }

    fn resolve_desired_routes<'a>(
        &self,
        desired_routes: &'a [v1::Route],
    ) -> (HashMap<(ProtoName, u64), &'a v1::Route>, Vec<v1::RouteAck>) {
        type SubKey = (ProtoName, u64);
        let mut desired_subs: HashMap<SubKey, &v1::Route> = HashMap::new();
        let mut failures: Vec<v1::RouteAck> = Vec::new();

        for sub in desired_routes {
            match self.resolve_route_connection(sub) {
                Ok(Some(conn_id)) => {
                    let name = sub.name.clone().unwrap();
                    desired_subs.insert((name, conn_id), sub);
                }
                Ok(None) => {
                    failures.push(v1::RouteAck {
                        route: Some(sub.clone()),
                        success: false,
                        error_msg: "connection not found".to_string(),
                    });
                }
                Err(err) => {
                    failures.push(v1::RouteAck {
                        route: Some(sub.clone()),
                        success: false,
                        error_msg: err,
                    });
                }
            }
        }

        (desired_subs, failures)
    }

    async fn delete_stale_subscriptions(
        &self,
        desired_subs: &HashMap<(ProtoName, u64), &v1::Route>,
    ) -> Vec<v1::RouteAck> {
        let active_subs: Vec<((ProtoName, u64), u64)> = self
            .inner
            .route_subscription_ids
            .lock()
            .iter()
            .map(|((name, conn_id), sub)| ((name.clone(), *conn_id), sub.sub_id))
            .collect();

        let stale: Vec<_> = active_subs
            .into_iter()
            .filter(|((name, conn_id), _)| !desired_subs.contains_key(&(name.clone(), *conn_id)))
            .collect();

        let futs = stale.iter().map(|((name, conn_id), sub_id)| {
            let name = name.clone();
            let conn_id = *conn_id;
            let sub_id = *sub_id;
            async move {
                let conn_alive = self
                    .inner
                    .message_processor
                    .connection_table()
                    .get(conn_id)
                    .is_some();

                let (success, error_msg) = if conn_alive {
                    let source = name.clone().with_id(0);
                    let unsub_msg = DataPlaneMessage::builder()
                        .source(source)
                        .destination(name.clone())
                        .identity("")
                        .flags(SlimHeaderFlags::default().with_recv_from(conn_id))
                        .build_unsubscribe()
                        .unwrap();

                    match self
                        .send_unsubscribe_message_with_ack(unsub_msg, sub_id)
                        .await
                    {
                        Ok(()) => (true, String::new()),
                        Err(err) => (false, format!("Failed to unsubscribe: {}", err)),
                    }
                } else {
                    (true, String::new())
                };

                (name, conn_id, success, error_msg)
            }
        });

        let results = futures::future::join_all(futs).await;

        let mut routes_status = Vec::with_capacity(results.len());
        for (name, conn_id, success, error_msg) in results {
            if success {
                self.inner
                    .route_subscription_ids
                    .lock()
                    .remove(&(name.clone(), conn_id));
            }

            routes_status.push(v1::RouteAck {
                route: Some(v1::Route {
                    name: Some(name.clone()),
                    link_id: None,
                    direction: None,
                }),
                success,
                error_msg,
            });
        }

        routes_status
    }

    async fn create_new_subscriptions(
        &self,
        desired_subs: &HashMap<(ProtoName, u64), &v1::Route>,
    ) -> Vec<v1::RouteAck> {
        let mut routes_status = Vec::new();

        // A route is installed if it is tracked on its connection for its
        // link: an entry of another link is left over from a dropped
        // connection whose id was reused.
        let to_create: Vec<((ProtoName, u64), v1::Route)> = desired_subs
            .iter()
            .filter(|((name, conn_id), route)| {
                !self
                    .inner
                    .route_subscription_ids
                    .lock()
                    .get(&(name.clone(), *conn_id))
                    .is_some_and(|sub| sub.link_id == route_link_id(route))
            })
            .map(|((name, conn_id), sub)| ((name.clone(), *conn_id), (*sub).clone()))
            .collect();

        // Report already-active subscriptions as success.
        for ((name, conn_id), sub) in desired_subs {
            let dominated = to_create
                .iter()
                .any(|((n, c), _)| n == name && *c == *conn_id);
            if !dominated {
                routes_status.push(v1::RouteAck {
                    route: Some((*sub).clone()),
                    success: true,
                    error_msg: String::new(),
                });
            }
        }

        let futs = to_create.iter().map(|((name, conn_id), sub)| {
            let name = name.clone();
            let conn_id = *conn_id;
            let sub = sub.clone();
            async move {
                let source = name.clone().with_id(0);
                let sub_msg = DataPlaneMessage::builder()
                    .source(source)
                    .destination(name.clone())
                    .identity("")
                    .flags(SlimHeaderFlags::default().with_recv_from(conn_id))
                    .build_subscribe()
                    .unwrap();

                let result = self.send_subscribe_message_with_ack(sub_msg).await;
                (name, conn_id, sub, result)
            }
        });

        let results = futures::future::join_all(futs).await;

        for (name, conn_id, sub, result) in results {
            let (success, error_msg) = match result {
                Ok(subscription_id) => match self.track_route(name, conn_id, subscription_id, &sub)
                {
                    Ok(()) => {
                        info!(?sub, "desired state: created route");
                        (true, String::new())
                    }
                    Err(err) => (false, err),
                },
                Err(err) => (false, format!("Failed to subscribe: {}", err)),
            };

            routes_status.push(v1::RouteAck {
                route: Some(sub),
                success,
                error_msg,
            });
        }

        routes_status
    }

    /// Track the route `route`, created on the connection `conn_id` by the
    /// subscribe `sub_id`, for its later removal. Not tracked, and an error,
    /// if the connection was closed, or its id reused by another link, while
    /// waiting for the ack of the subscribe: the route went away with the
    /// connection, and an entry would make a later connection with the same
    /// id look like it has the route already.
    ///
    /// The connection is checked under the `route_subscription_ids` lock,
    /// under which `SubscriptionsLost` removes the routes of a dropped
    /// connection, which the data plane sends once the connection is gone: if
    /// the routes were removed already, the connection is seen gone here.
    fn track_route(
        &self,
        name: ProtoName,
        conn_id: u64,
        sub_id: u64,
        route: &v1::Route,
    ) -> Result<(), String> {
        let sub = RouteSub::new(sub_id, route);
        let mut subs = self.inner.route_subscription_ids.lock();
        let live = self
            .inner
            .message_processor
            .connection_table()
            .get(conn_id)
            .is_some_and(|conn| conn.link_id().as_deref() == Some(sub.link_id.as_str()));
        if !live {
            return Err(format!(
                "connection {conn_id} of link {} closed before the route was acked",
                sub.link_id
            ));
        }
        subs.insert((name, conn_id), sub);
        Ok(())
    }

    /// Handle new control messages.
    async fn handle_new_control_message(
        &self,
        msg: ControlMessage,
        tx: &mpsc::Sender<Result<ControlMessage, Status>>,
    ) -> Result<(), ControllerError> {
        match msg.payload {
            Some(ref payload) => {
                match payload {
                    Payload::ConfigCommand(config) => {
                        let _ops = self.inner.link_ops.lock().await;
                        let (connections_status, routes_status) = if config.reconcile {
                            // Remember the new desired state before applying it, so
                            // the links it drops are not restored once disconnected.
                            self.set_desired_links(
                                &config.connections_to_create,
                                &config.routes_to_set,
                            );
                            let connections_status =
                                self.diff_connections(&config.connections_to_create).await;
                            let (desired_subs, mut routes_status) =
                                self.resolve_desired_routes(&config.routes_to_set);
                            routes_status
                                .extend(self.delete_stale_subscriptions(&desired_subs).await);
                            routes_status
                                .extend(self.create_new_subscriptions(&desired_subs).await);
                            (connections_status, routes_status)
                        } else {
                            let mut connections_status = Vec::new();
                            let mut routes_status = Vec::new();

                            // Process connections to delete by link_id.
                            for link_id in &config.connections_to_delete {
                                info!(link_id = %link_id, "received a connection to delete");
                                let mut connection_success = true;
                                let mut connection_error_msg = String::new();

                                self.inner.desired_links.lock().remove(link_id);
                                if let Err(err) = self.disconnect_connection_by_link_id(link_id) {
                                    connection_success = false;
                                    connection_error_msg = err;
                                }

                                connections_status.push(v1::ConnectionAck {
                                    link_id: link_id.clone(),
                                    success: connection_success,
                                    error_msg: connection_error_msg,
                                });
                            }

                            // Process connections to create
                            for conn in &config.connections_to_create {
                                info!(?conn, "received a connection to create");
                                let mut connection_success = true;
                                let mut connection_error_msg = String::new();

                                match serde_json::from_str::<ClientConfig>(&conn.config_data) {
                                    Err(e) => {
                                        connection_success = false;
                                        connection_error_msg =
                                            format!("Failed to parse config: {}", e);
                                    }
                                    Ok(client_config) => {
                                        let client_endpoint = &client_config.endpoint;
                                        let requested_link_id =
                                            if client_config.link_id.trim().is_empty() {
                                                String::new()
                                            } else {
                                                client_config.link_id.clone()
                                            };
                                        let mut existing_conn_for_link_id = false;

                                        if !requested_link_id.is_empty() {
                                            match self
                                                .resolve_connection_by_link_id(&requested_link_id)
                                            {
                                                Err(err) => {
                                                    connection_success = false;
                                                    connection_error_msg = err;
                                                }
                                                Ok(Some(conn_id)) => {
                                                    existing_conn_for_link_id = true;
                                                    self.inner
                                                        .link_id_to_conn_id
                                                        .write()
                                                        .insert(requested_link_id.clone(), conn_id);
                                                    info!(
                                                        link_id = %requested_link_id,
                                                        conn_id,
                                                        "Connection already exists for link_id"
                                                    );
                                                }
                                                Ok(None) => {}
                                            }
                                        }

                                        if connection_success && !existing_conn_for_link_id {
                                            match self
                                                .inner
                                                .message_processor
                                                .connect(client_config.clone(), None, None)
                                                .await
                                            {
                                                Err(e) => {
                                                    connection_success = false;
                                                    connection_error_msg =
                                                        format!("Connection failed: {}", e);
                                                }
                                                Ok(conn_id) => {
                                                    if !requested_link_id.is_empty() {
                                                        self.inner
                                                            .link_id_to_conn_id
                                                            .write()
                                                            .insert(
                                                                requested_link_id.clone(),
                                                                conn_id.1,
                                                            );
                                                    }
                                                    info!(
                                                        endpoint = %client_endpoint, "Successfully created connection",
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }

                                // Add connection status
                                connections_status.push(v1::ConnectionAck {
                                    link_id: conn.link_id.clone(),
                                    success: connection_success,
                                    error_msg: connection_error_msg,
                                });
                            }

                            // Process routes to set
                            for route in &config.routes_to_set {
                                let mut route_success = true;
                                let mut route_error_msg = String::new();

                                let conn = self.resolve_route_connection(route);

                                if let Ok(Some(conn)) = conn {
                                    let name = route.name.clone().unwrap();
                                    let source = name.clone().with_id(NameId::NULL_COMPONENT);

                                    let msg = DataPlaneMessage::builder()
                                        .source(source.clone())
                                        .destination(name.clone())
                                        .identity("")
                                        .flags(SlimHeaderFlags::default().with_recv_from(conn))
                                        .build_subscribe()
                                        .unwrap();

                                    match self.send_subscribe_message_with_ack(msg).await {
                                        Ok(subscription_id) => {
                                            // Remember it to be restored with its
                                            // link, even if the connection is gone.
                                            self.update_desired_route(route, true);
                                            // Store the subscription_id for later unsubscription
                                            match self.track_route(
                                                name.clone(),
                                                conn,
                                                subscription_id,
                                                route,
                                            ) {
                                                Ok(()) => {
                                                    info!(?route, "Successfully created route")
                                                }
                                                Err(err) => {
                                                    route_success = false;
                                                    route_error_msg = err;
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            route_success = false;
                                            route_error_msg =
                                                format!("Failed to subscribe: {}", err);
                                        }
                                    }
                                } else {
                                    route_success = false;
                                    route_error_msg = match conn {
                                        Ok(None) => {
                                            format!(
                                                "Connection with link_id {} not found",
                                                route.link_id.as_deref().unwrap_or("<none>")
                                            )
                                        }
                                        Err(err) => err,
                                        _ => "unknown connection lookup error".to_string(),
                                    };
                                }

                                // Add route status
                                routes_status.push(v1::RouteAck {
                                    route: Some(route.clone()),
                                    success: route_success,
                                    error_msg: route_error_msg,
                                });
                            }

                            // Process routes to delete
                            for route in &config.routes_to_delete {
                                let mut route_success = true;
                                let mut route_error_msg = String::new();

                                // Not to be restored with its link, even if the
                                // unsubscribe below fails.
                                self.update_desired_route(route, false);

                                let conn = self.resolve_route_connection(route);

                                if let Ok(Some(conn)) = conn {
                                    let name = route.name.clone().unwrap();
                                    let source = name.clone().with_id(NameId::NULL_COMPONENT);

                                    let msg = DataPlaneMessage::builder()
                                        .source(source.clone())
                                        .destination(name.clone())
                                        .identity("")
                                        .flags(SlimHeaderFlags::default().with_recv_from(conn))
                                        .build_unsubscribe()
                                        .unwrap();

                                    let sub_id = self
                                        .inner
                                        .route_subscription_ids
                                        .lock()
                                        .remove(&(name.clone(), conn))
                                        .map(|sub| sub.sub_id);
                                    let unsubscribe_result = match sub_id {
                                        Some(subscription_id) => {
                                            self.send_unsubscribe_message_with_ack(
                                                msg,
                                                subscription_id,
                                            )
                                            .await
                                        }
                                        None => {
                                            // No tracking ID in the map (e.g. after a CP restart
                                            // or for orphan cleanup from the reconciler).  Generate
                                            // a fresh ID — the datapath locates the subscription
                                            // by Name+connection, not by ID; the ID is only used
                                            // for ack correlation.
                                            let (ack_id, ack_rx) =
                                                self.inner.subscription_manager.register_ack();
                                            let mut fresh_msg = msg;
                                            fresh_msg.set_subscription_id(ack_id);
                                            if let Err(e) =
                                                self.send_control_message(fresh_msg).await
                                            {
                                                self.inner.subscription_manager.cancel_ack(ack_id);
                                                Err(format!("datapath send error: {}", e.chain()))
                                            } else {
                                                match tokio::time::timeout(
                                                    SUBSCRIPTION_ACK_TIMEOUT,
                                                    ack_rx,
                                                )
                                                .await
                                                {
                                                    Ok(Ok(Ok(()))) => Ok(()),
                                                    Ok(Ok(Err(err))) => Err(err.to_string()),
                                                    Ok(Err(_)) => {
                                                        Err("subscription ack channel closed"
                                                            .to_string())
                                                    }
                                                    Err(_) => {
                                                        self.inner
                                                            .subscription_manager
                                                            .cancel_ack(ack_id);
                                                        Err("subscription ack timed out"
                                                            .to_string())
                                                    }
                                                }
                                            }
                                        }
                                    };
                                    if let Err(err) = unsubscribe_result {
                                        route_success = false;
                                        route_error_msg = format!("Failed to unsubscribe: {}", err);
                                    } else {
                                        info!(?route, "Successfully deleted route");
                                    }
                                } else {
                                    route_success = false;
                                    route_error_msg = match conn {
                                        Ok(None) => {
                                            format!(
                                                "Connection with link_id {} not found",
                                                route.link_id.as_deref().unwrap_or("<none>")
                                            )
                                        }
                                        Err(err) => err,
                                        _ => "unknown connection lookup error".to_string(),
                                    };
                                }

                                // Add route status (for deletion)
                                routes_status.push(v1::RouteAck {
                                    route: Some(route.clone()),
                                    success: route_success,
                                    error_msg: route_error_msg,
                                });
                            }

                            (connections_status, routes_status)
                        };

                        let config_ack = v1::ConfigurationCommandAck {
                            original_message_id: msg.message_id.clone(),
                            connections_status,
                            routes_status,
                        };

                        let reply = ControlMessage {
                            message_id: uuid::Uuid::new_v4().to_string(),
                            payload: Some(Payload::ConfigCommandAck(config_ack)),
                        };

                        if let Err(e) = tx.send(Ok(reply)).await {
                            error!(error = %e.chain(), "failed to send ConfigurationCommandAck");
                        }

                        info!(
                            connections = %config.connections_to_create.len(),
                            connections_to_delete = %config.connections_to_delete.len(),
                            routes_to_set = %config.routes_to_set.len(),
                            routes_to_del = %config.routes_to_delete.len(),
                            "Processed ConfigurationCommand"
                        );
                    }
                    Payload::RouteListRequest(_) => {
                        const CHUNK_SIZE: usize = 100;

                        let conn_table = self.inner.message_processor.connection_table();
                        let mut entries = Vec::new();

                        self.inner.message_processor.subscription_table().for_each(
                            |name, id, local, remote, peer, edge| {
                                let mut entry = RouteEntry {
                                    name: Some(name.clone().with_id(id)),
                                    ..Default::default()
                                };

                                for &cid in local {
                                    entry.connections.push(ConnectionEntry {
                                        id: cid,
                                        connection_type: ConnectionType::Local as i32,
                                        config_data: "{}".to_string(),
                                        link_id: None,
                                        direction: ConnectionDirection::Outgoing as i32,
                                        peer_node_id: None,
                                        link_epoch: 0,
                                    });
                                }

                                let conn_slices = [
                                    (remote, ConnectionType::Remote),
                                    (peer, ConnectionType::Peer),
                                    (edge, ConnectionType::Edge),
                                ];
                                for (conns, ct) in conn_slices {
                                    for &cid in conns {
                                        if let Some(conn) = conn_table.get(cid) {
                                            entry.connections.push(ConnectionEntry {
                                                id: cid,
                                                connection_type: ct as i32,
                                                config_data: conn
                                                    .config_data()
                                                    .and_then(|d| serde_json::to_string(d).ok())
                                                    .unwrap_or_else(|| "{}".to_string()),
                                                link_id: conn.link_id(),
                                                direction: if conn.is_outgoing() {
                                                    ConnectionDirection::Outgoing as i32
                                                } else {
                                                    ConnectionDirection::Incoming as i32
                                                },
                                                peer_node_id: conn
                                                    .peer_node_id()
                                                    .map(str::to_string),
                                                link_epoch: conn.link_epoch(),
                                            });
                                        } else {
                                            error!(%cid, ?ct, "no connection entry for id");
                                        }
                                    }
                                }
                                entries.push(entry);
                            },
                        );

                        let chunks: Vec<_> = entries.chunks(CHUNK_SIZE).collect();
                        if chunks.is_empty() {
                            let resp = ControlMessage {
                                message_id: uuid::Uuid::new_v4().to_string(),
                                payload: Some(Payload::RouteListResponse(RouteListResponse {
                                    original_message_id: msg.message_id.clone(),
                                    entries: vec![],
                                    done: true,
                                })),
                            };
                            if let Err(e) = tx.send(Ok(resp)).await {
                                error!(error = %e.chain(), "failed to send route list response");
                            }
                        } else {
                            let n = chunks.len();
                            for (i, chunk) in chunks.into_iter().enumerate() {
                                let resp = ControlMessage {
                                    message_id: uuid::Uuid::new_v4().to_string(),
                                    payload: Some(Payload::RouteListResponse(RouteListResponse {
                                        original_message_id: msg.message_id.clone(),
                                        entries: chunk.to_vec(),
                                        done: i + 1 == n,
                                    })),
                                };
                                if let Err(e) = tx.send(Ok(resp)).await {
                                    error!(error = %e.chain(), "failed to send route batch");
                                    break;
                                }
                            }
                        }
                    }
                    Payload::ConnectionListRequest(_) => {
                        let mut all_entries = Vec::new();
                        self.inner
                            .message_processor
                            .connection_table()
                            .for_each(|id, conn| {
                                let ct = match conn.connection_type() {
                                    slim_datapath::tables::ConnType::Local => ConnectionType::Local,
                                    slim_datapath::tables::ConnType::Remote => {
                                        ConnectionType::Remote
                                    }
                                    slim_datapath::tables::ConnType::Peer => ConnectionType::Peer,
                                    slim_datapath::tables::ConnType::Edge => ConnectionType::Edge,
                                };
                                all_entries.push(ConnectionEntry {
                                    id,
                                    connection_type: ct as i32,
                                    config_data: conn
                                        .config_data()
                                        .and_then(|d| serde_json::to_string(d).ok())
                                        .unwrap_or_else(|| "{}".to_string()),
                                    link_id: conn.link_id(),
                                    direction: if conn.is_outgoing() {
                                        ConnectionDirection::Outgoing as i32
                                    } else {
                                        ConnectionDirection::Incoming as i32
                                    },
                                    peer_node_id: conn.peer_node_id().map(str::to_string),
                                    link_epoch: conn.link_epoch(),
                                });
                            });

                        const CHUNK_SIZE: usize = 100;
                        let chunks: Vec<_> = all_entries.chunks(CHUNK_SIZE).collect();
                        if chunks.is_empty() {
                            let resp = ControlMessage {
                                message_id: uuid::Uuid::new_v4().to_string(),
                                payload: Some(Payload::ConnectionListResponse(
                                    ConnectionListResponse {
                                        original_message_id: msg.message_id.clone(),
                                        entries: vec![],
                                        done: true,
                                    },
                                )),
                            };
                            if let Err(e) = tx.send(Ok(resp)).await {
                                error!(error = %e.chain(), "failed to send connection list response");
                            }
                        } else {
                            let n = chunks.len();
                            for (i, chunk) in chunks.into_iter().enumerate() {
                                let resp = ControlMessage {
                                    message_id: uuid::Uuid::new_v4().to_string(),
                                    payload: Some(Payload::ConnectionListResponse(
                                        ConnectionListResponse {
                                            original_message_id: msg.message_id.clone(),
                                            entries: chunk.to_vec(),
                                            done: i + 1 == n,
                                        },
                                    )),
                                };
                                if let Err(e) = tx.send(Ok(resp)).await {
                                    error!(error = %e.chain(), "failed to send connection list batch");
                                    break;
                                }
                            }
                        }
                    }
                    Payload::RegisterNodeRequest(_) => {
                        error!("received a register node request");
                    }
                    Payload::DeregisterNodeRequest(_) => {
                        error!("received a deregister node request");
                    }
                    _ => {
                        // received unsupported message type, do nothing
                        debug!("received unsupported message type from control - ignoring");
                    }
                }
            }
            None => {
                error!(
                    message_id = %msg.message_id,
                    "received control message with no payload",
                );
            }
        }

        Ok(())
    }

    /// Tell the control plane about an event of the data plane of this node.
    async fn handle_data_plane_event(&self, event: DataPlaneEvent, clients: &[ClientConfig]) {
        debug!(?event, "received event from data plane");
        match event {
            DataPlaneEvent::LocalSubscription { change, name }
            | DataPlaneEvent::RemoteSubscription { change, name, .. } => match change {
                SubscriptionChange::Added => self.handle_subscribe_message(name, clients).await,
                SubscriptionChange::Removed => self.handle_unsubscribe_message(name, clients).await,
            },
            DataPlaneEvent::SubscriptionsLost { names, .. } => {
                for name in names {
                    self.handle_unsubscribe_message(name, clients).await;
                }
            }
            DataPlaneEvent::LinkNegotiated {
                conn_index,
                link_id,
                link_epoch,
            } => {
                self.handle_link_received(conn_index, link_id, link_epoch, clients)
                    .await;
            }
            DataPlaneEvent::LinkDown {
                conn_index,
                link_id,
            } => {
                self.handle_link_down(link_id, conn_index);
            }
            DataPlaneEvent::SubscriptionAck(ack) => {
                self.inner.subscription_manager.resolve_ack(&ack);
            }
        }
    }

    async fn handle_subscribe_message(&self, dst: ProtoName, clients: &[ClientConfig]) {
        let mut sub_vec = vec![];

        let cmd = v1::Route {
            name: Some(dst),
            link_id: None,
            direction: None,
        };

        debug!(
            "handle_subscribe_message: sending route_to_set to control plane: {:?}",
            cmd
        );
        sub_vec.push(cmd);

        let ctrl = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![],
                routes_to_set: sub_vec,
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        };

        return self.send_or_queue_notification(ctrl, clients).await;
    }

    /// Called when the data plane completes a link negotiation for the remote
    /// incoming connection `conn_index`. Notifies the control-plane so it can
    /// claim the link.
    ///
    /// The entry carries `conn_index` as its `id`: if the notification is queued
    /// and the connection is gone by the time it is sent, it is dropped (see
    /// [`prune_stale_connections_received`](Self::prune_stale_connections_received)).
    /// It also carries `link_epoch`, the epoch the source node set on the
    /// negotiation, which the control plane uses to ignore a report that is
    /// older than the one it applied (for example one delayed in transit from
    /// another node of the domain that held the link before).
    async fn handle_link_received(
        &self,
        conn_index: u64,
        link_id: String,
        link_epoch: u64,
        clients: &[ClientConfig],
    ) {
        if link_id.is_empty() {
            debug!("handle_link_received: ignoring link message with empty link_id");
            return;
        }

        debug!(
            "handle_link_received: notifying control-plane of new link_id: {}",
            link_id
        );

        let ctrl = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![],
                routes_to_set: vec![],
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![v1::ConnectionEntry {
                    id: conn_index,
                    connection_type: ConnectionType::Remote as i32,
                    config_data: String::new(),
                    link_id: Some(link_id),
                    direction: ConnectionDirection::Incoming as i32,
                    peer_node_id: None,
                    link_epoch,
                }],
            })),
        };

        self.send_or_queue_notification(ctrl, clients).await;
    }

    async fn handle_unsubscribe_message(&self, dst: ProtoName, clients: &[ClientConfig]) {
        // Remove the subscription from our tracking map so the reconciler
        // knows it needs to re-install it if the route is still desired.
        // Without this, a reused conn_id would cause create_new_subscriptions
        // to skip re-creation because it thinks the subscription is still active.
        self.inner
            .route_subscription_ids
            .lock()
            .retain(|(name, _), _| *name != dst);

        let mut unsub_vec = vec![];

        let cmd = v1::Route {
            name: Some(dst),
            link_id: None,
            direction: None,
        };

        debug!(
            "handle_unsubscribe_message: sending route_to_delete to control plane: {:?}",
            cmd
        );
        unsub_vec.push(cmd);

        let ctrl = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![],
                routes_to_set: vec![],
                routes_to_delete: unsub_vec,
                reconcile: false,
                connections_received: vec![],
            })),
        };

        return self.send_or_queue_notification(ctrl, clients).await;
    }

    /// Send a subscribe message and await the ack. Returns the subscription_id.
    async fn send_subscribe_message_with_ack(
        &self,
        mut msg: DataPlaneMessage,
    ) -> Result<u64, String> {
        let (ack_id, ack_rx) = self.inner.subscription_manager.register_ack();
        msg.set_subscription_id(ack_id);

        if let Err(e) = self.send_control_message(msg).await {
            self.inner.subscription_manager.cancel_ack(ack_id);
            return Err(format!("datapath send error: {}", e.chain()));
        }

        match tokio::time::timeout(SUBSCRIPTION_ACK_TIMEOUT, ack_rx).await {
            Ok(Ok(Ok(()))) => Ok(ack_id),
            Ok(Ok(Err(err))) => Err(err.to_string()),
            Ok(Err(_)) => Err("subscription ack channel closed".to_string()),
            Err(_) => {
                self.inner.subscription_manager.cancel_ack(ack_id);
                Err("subscription ack timed out".to_string())
            }
        }
    }

    /// Send an unsubscribe message with a given subscription_id and await the ack.
    async fn send_unsubscribe_message_with_ack(
        &self,
        mut msg: DataPlaneMessage,
        subscription_id: u64,
    ) -> Result<(), String> {
        let ack_rx = self
            .inner
            .subscription_manager
            .register_ack_with_id(subscription_id);
        msg.set_subscription_id(subscription_id);

        if let Err(e) = self.send_control_message(msg).await {
            self.inner.subscription_manager.cancel_ack(subscription_id);
            return Err(format!("datapath send error: {}", e.chain()));
        }

        match tokio::time::timeout(SUBSCRIPTION_ACK_TIMEOUT, ack_rx).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(err))) => Err(err.to_string()),
            Ok(Err(_)) => Err("subscription ack channel closed".to_string()),
            Err(_) => {
                self.inner.subscription_manager.cancel_ack(subscription_id);
                Err("subscription ack timed out".to_string())
            }
        }
    }

    /// Send a control message to SLIM.
    async fn send_control_message(&self, msg: DataPlaneMessage) -> Result<(), ControllerError> {
        self.inner.tx_slim.send(Ok(msg)).await.map_err(|e| {
            error!(error = %e.chain(), "error sending message into datapath");
            ControllerError::Datapath(slim_datapath::errors::DataPathError::ConnectionError)
        })
    }

    /// Send notification to control plane or queue it if no connection is available.
    ///
    /// Every notification goes through the pending queue and the queue is
    /// drained in order under its lock, so a notification can never overtake an
    /// older one that is still waiting (e.g. because the channel was full or the
    /// connection was not yet registered).
    ///
    /// Uses `try_send` to avoid blocking the caller when the bounded channel is
    /// full (e.g. due to HTTP/2 back-pressure).  Blocking here would stall the
    /// data-plane listener task, preventing it from resolving subscription acks
    /// that the control-message handler is waiting on — a deadlock.
    async fn send_or_queue_notification(&self, ctrl_msg: ControlMessage, clients: &[ClientConfig]) {
        let mut queue = self.inner.pending_notifications.lock();
        if queue.len() >= MAX_QUEUED_NOTIFICATIONS {
            queue.pop_front();
            debug!("queue full, removed oldest notification");
        }
        queue.push_back(ctrl_msg);
        let blocked = self.drain_pending(&mut queue, clients);
        drop(queue);
        if blocked {
            self.schedule_queue_retry();
        }
    }

    /// Send queued notifications to the given (already registered) clients.
    fn flush_pending_notifications(&self, clients: &[ClientConfig]) {
        let mut queue = self.inner.pending_notifications.lock();
        let blocked = self.drain_pending(&mut queue, clients);
        drop(queue);
        if blocked {
            self.schedule_queue_retry();
        }
    }

    /// Keep retrying delivery while notifications are held back only because a
    /// channel is full. Without this, the last notification of a burst would sit
    /// in the queue until the next notification or reconnect. The task ends once
    /// the queue is empty or no channel is full any more (closed or unpublished
    /// channels are handled by the reconnect flush).
    fn schedule_queue_retry(&self) {
        use std::sync::atomic::Ordering;

        if self.inner.queue_retry_active.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = self.clone();
        let flag = QueueRetryFlag {
            controller: self.clone(),
            armed: true,
        };
        tokio::spawn(async move {
            // Capture the whole guard (not just a field of it) in the task.
            let mut flag = flag;
            loop {
                tokio::time::sleep(QUEUE_RETRY_INTERVAL).await;
                let mut queue = this.inner.pending_notifications.lock();
                // All control plane clients, not just the ones of the caller that
                // started this task: it serves every later enqueue too.
                let clients = this.inner.clients.read().clone();
                let blocked = this.drain_pending(&mut queue, &clients);
                if !blocked {
                    // Cleared under the queue lock so a concurrent enqueue either
                    // sees the flag still set or schedules a new task.
                    flag.armed = false;
                    this.inner
                        .queue_retry_active
                        .store(false, Ordering::Release);
                    return;
                }
            }
        });
    }

    /// Send queued notifications in order until one cannot be delivered to any
    /// client. Must be called with the queue lock held (`queue`).
    ///
    /// Returns true if draining stopped because a channel was full, i.e. a later
    /// retry can succeed without any other event.
    fn drain_pending(
        &self,
        queue: &mut VecDeque<ControlMessage>,
        clients: &[ClientConfig],
    ) -> bool {
        while let Some(front) = queue.front_mut() {
            if self.prune_stale_connections_received(front) {
                queue.pop_front();
                continue;
            }
            let mut sent = false;
            let mut full = false;
            for c in clients {
                let tx = match self.inner.tx_channels.read().get(&c.endpoint) {
                    Some(tx) => tx.clone(),
                    None => continue,
                };

                match tx.try_send(Ok(front.clone())) {
                    Ok(()) => {
                        sent = true;
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        full = true;
                        debug!(
                            endpoint = %c.endpoint,
                            "channel full, keeping notification queued instead of blocking"
                        );
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        debug!(
                            endpoint = %c.endpoint,
                            "channel closed, keeping notification queued"
                        );
                    }
                }
            }

            if !sent {
                return full;
            }
            queue.pop_front();
        }
        false
    }

    /// Remove from a queued notification the `connections_received` entries
    /// whose incoming connection is gone, and return true if nothing is left
    /// to send.
    ///
    /// A `connections_received` tells the control plane that this node holds
    /// the connection of a link, and the control plane moves the link to the
    /// node that reports it last. Replayed after the connection dropped (for
    /// example once the control plane stream is back), it would take the link
    /// back from the node that serves it now. An entry is alive while the
    /// connection `id` it was queued with still exists and still carries its
    /// link id.
    fn prune_stale_connections_received(&self, msg: &mut ControlMessage) -> bool {
        let Some(Payload::ConfigCommand(cmd)) = msg.payload.as_mut() else {
            return false;
        };
        if cmd.connections_received.is_empty() {
            return false;
        }
        let conn_table = self.inner.message_processor.connection_table();
        cmd.connections_received.retain(|entry| {
            let alive = conn_table
                .get(entry.id)
                .is_some_and(|conn| conn.link_id() == entry.link_id);
            if !alive {
                info!(
                    conn_index = entry.id,
                    link_id = entry.link_id.as_deref().unwrap_or_default(),
                    "dropping queued connection report: the connection is gone",
                );
            }
            alive
        });
        cmd.connections_received.is_empty()
            && cmd.connections_to_create.is_empty()
            && cmd.connections_to_delete.is_empty()
            && cmd.routes_to_set.is_empty()
            && cmd.routes_to_delete.is_empty()
            && !cmd.reconcile
    }

    /// Get a drain watch clone to pass to a task
    fn drain_watch(&self) -> Result<drain::Watch, ControllerError> {
        self.inner
            .drain_watch
            .read()
            .clone()
            .ok_or(ControllerError::AlreadyStopped)
    }

    /// Send all queued subscription notifications when connection is restored.
    async fn send_queued_notifications(
        &self,
        tx: &mpsc::Sender<Result<ControlMessage, Status>>,
        endpoint: &str,
    ) {
        let notifications = {
            let mut queue = self.inner.pending_notifications.lock();
            if queue.is_empty() {
                return;
            }
            queue.drain(..).collect::<Vec<_>>()
        };

        if notifications.is_empty() {
            return;
        }

        debug!(
            "sending {} queued subscription notifications to {}",
            notifications.len(),
            endpoint
        );

        let mut failed_notifications = Vec::new();
        for mut notification in notifications {
            if self.prune_stale_connections_received(&mut notification) {
                continue;
            }
            if let Err(e) = tx.send(Ok(notification)).await {
                error!(
                    error = %e.chain(),
                    %endpoint,
                    "failed to send queued notification to control plane",
                );

                // we can unwrap here because we know we sent a Ok(ControlMessage)
                failed_notifications.push(e.0.unwrap());
            }
        }

        // Re-queue any failed notifications
        if !failed_notifications.is_empty() {
            // Put them back at the front, in their original order, so they are
            // not overtaken by notifications queued while this flush was running.
            let mut queue = self.inner.pending_notifications.lock();
            for msg in failed_notifications.into_iter().rev() {
                queue.push_front(msg);
            }
            while queue.len() > MAX_QUEUED_NOTIFICATIONS {
                queue.pop_front();
            }
        }
    }

    /// Replay all locally-registered agent subscriptions to the control plane.
    /// Called after (re)connecting so the CP can recreate wildcard route templates.
    async fn replay_local_subscriptions(&self, clients: &[ClientConfig]) {
        let mut routes: Vec<v1::Route> = Vec::new();
        self.inner.message_processor.subscription_table().for_each(
            |name, id, local, _remote, _peer, edge| {
                if local.is_empty() && edge.is_empty() {
                    return;
                }
                routes.push(v1::Route {
                    name: Some(name.clone().with_id(id)),
                    link_id: None,
                    direction: None,
                });
            },
        );

        if routes.is_empty() {
            return;
        }

        info!(
            count = routes.len(),
            "replaying local subscriptions to control plane"
        );

        let ctrl = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![],
                routes_to_set: routes,
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        };

        self.send_or_queue_notification(ctrl, clients).await;
    }

    /// Process the control message stream of a connection accepted by the
    /// embedded server.
    fn process_control_message_stream(
        &self,
        stream: impl Stream<Item = Result<ControlMessage, Status>> + Unpin + Send + 'static,
        tx: mpsc::Sender<Result<ControlMessage, Status>>,
        cancellation_token: CancellationToken,
    ) -> Result<JoinHandle<()>, ControllerError> {
        let this = self.clone();
        let watch = self.drain_watch()?;

        Ok(tokio::spawn(async move {
            this.run_stream_loop(stream, &tx, &cancellation_token, &watch)
                .await;
        }))
    }

    /// Handle incoming control messages until the stream ends, the token is
    /// cancelled or the service drains. Returns true if the stream was lost
    /// (error or end of stream), i.e. a client should reconnect.
    async fn run_stream_loop(
        &self,
        mut stream: impl Stream<Item = Result<ControlMessage, Status>> + Unpin,
        tx: &mpsc::Sender<Result<ControlMessage, Status>>,
        cancellation_token: &CancellationToken,
        watch: &drain::Watch,
    ) -> bool {
        let mut drain_fut = std::pin::pin!(watch.clone().signaled());

        loop {
            tokio::select! {
                next = stream.next() => {
                    match next {
                        Some(Ok(msg)) => {
                            if let Err(e) = self.handle_new_control_message(msg, tx).await {
                                error!(error = %e.chain(), "error processing incoming control message");
                            }
                        }
                        Some(Err(e)) => {
                            if let Some(io_err) = Self::match_for_io_error(&e) {
                                if io_err.kind() == std::io::ErrorKind::BrokenPipe {
                                    info!("connection closed by peer");
                                } else {
                                    // Handle other IO errors (ConnectionAborted, etc.)
                                    error!(
                                        error = %e.chain(),
                                        io_error_kind = ?io_err.kind(),
                                        "IO error receiving control messages"
                                    );
                                }
                            } else {
                                // Handle non-IO errors (e.g., gRPC Canceled, Unavailable, etc.)
                                error!(error = %e.chain(), "error receiving control messages");
                            }
                            return true;
                        }
                        None => {
                            debug!("end of stream");
                            return true;
                        }
                    }
                }
                _ = cancellation_token.cancelled() => {
                    debug!("shutting down stream on cancellation token");
                    return false;
                }
                _ = &mut drain_fut => {
                    debug!("shutting down stream on drain");
                    return false;
                }
            }
        }
    }

    /// Spawn the task that keeps a registered session with the control plane:
    /// connect, register, process the stream, and start over (with backoff)
    /// whenever any of that fails or the stream is lost.
    fn spawn_client(
        &self,
        config: ClientConfig,
        cancellation_token: CancellationToken,
    ) -> Result<JoinHandle<()>, ControllerError> {
        let this = self.clone();
        let watch = self.drain_watch()?;

        Ok(tokio::spawn(async move {
            this.run_client_loop(config, cancellation_token, watch)
                .await;
        }))
    }

    async fn run_client_loop(
        &self,
        config: ClientConfig,
        cancellation_token: CancellationToken,
        watch: drain::Watch,
    ) {
        use slim_config::backoff::Strategy;

        let endpoint = config.endpoint.clone();
        // Consecutive registered sessions that ended before `STABLE_SESSION`.
        let mut flaps: usize = 0;
        // Delay before the next round; the first round starts immediately.
        let mut delay: Option<Duration> = None;

        loop {
            self.clear_previous_session(&endpoint);

            if let Some(delay) = delay.take() {
                info!(%endpoint, ?delay, "retrying connection to control plane");
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = cancellation_token.cancelled() => return,
                    _ = watch.clone().signaled() => return,
                }
            }

            // Connect and register, retrying with the backoff configured for
            // this client.
            info!(%endpoint, "connecting to control plane");
            let session = tokio::select! {
                r = RetryIf::start(
                    // Same floor as after a lost session, so a zero-delay backoff
                    // cannot hammer a control plane that keeps rejecting.
                    config
                        .backoff
                        .get_strategy()
                        .map(|d| d.max(MIN_RECONNECT_DELAY)),
                    || async {
                        let result = self
                            .open_and_register(&config, &cancellation_token, &watch)
                            .await;
                        if let Err(RegisterError::Retry(reason)) = &result {
                            warn!(%endpoint, ?reason, "registration attempt failed");
                        }
                        result
                    },
                    |e: &RegisterError| matches!(e, RegisterError::Retry(_)),
                ) => r,
                _ = cancellation_token.cancelled() => return,
                _ = watch.clone().signaled() => return,
            };

            let (tx, stream, resp) = match session {
                Ok(session) => session,
                Err(RegisterError::Shutdown) => {
                    debug!(%endpoint, "registration interrupted by shutdown");
                    return;
                }
                Err(RegisterError::Unusable(e)) => {
                    // Retrying cannot fix an unusable configuration.
                    error!(%endpoint, error = %e.chain(), "control plane endpoint cannot be used, giving up");
                    return;
                }
                Err(RegisterError::Retry(_)) => {
                    // The reason was logged by the failed attempt.
                    error!(%endpoint, "configured retry attempts exhausted, giving up");
                    return;
                }
            };

            let acked_at = std::time::Instant::now();
            // Activating can wait on the control plane (queued notifications,
            // subscription acks), so it must not delay a shutdown. Dropping it
            // also drops the guard that unpublishes the sender.
            let tx_guard = tokio::select! {
                guard = self.activate(&config, &tx, resp) => guard,
                _ = cancellation_token.cancelled() => return,
                _ = watch.clone().signaled() => return,
            };
            let lost = self
                .run_stream_loop(stream, &tx, &cancellation_token, &watch)
                .await;
            info!(%endpoint, "control plane stream closed");

            // Close the old stream now rather than holding it half-open for
            // the whole delay.
            drop(tx_guard);
            drop(tx);

            if !lost {
                return;
            }

            // Wait before reconnecting, using the configured backoff. Only a
            // session that stayed up for a while starts over from the first
            // delay; with an exponential backoff, a control plane that acks and
            // then drops us is therefore backed off from. The configured
            // attempts bound a round of failed registrations, not this wait, so
            // the delays are taken from the strategy without that limit: a lost
            // session is always reconnected, and never faster than
            // `MIN_RECONNECT_DELAY`.
            let index = if acked_at.elapsed() >= STABLE_SESSION {
                flaps = 0;
                0
            } else {
                flaps = flaps.saturating_add(1).min(MAX_FLAPS);
                flaps - 1
            };
            delay = Some(
                unlimited_backoff(&config.backoff)
                    .get_strategy()
                    .nth(index)
                    .unwrap_or(MIN_RECONNECT_DELAY)
                    .max(MIN_RECONNECT_DELAY),
            );
        }
    }

    /// Clear the state left by a previous registered session of this endpoint,
    /// if any. Attempts that never got registered left nothing behind, so
    /// retrying does not tear down anything.
    ///
    /// When it does run, it is global: all outgoing remote connections and the
    /// route maps are reset, including ones created by another control plane
    /// endpoint, as the node is re-registered and reconciled from scratch.
    fn clear_previous_session(&self, endpoint: &str) {
        if !self.inner.registered_endpoints.lock().remove(endpoint) {
            return;
        }

        // Forget the desired state first, so the links disconnected below are
        // not restored: the next session brings a new desired state.
        self.inner.desired_links.lock().clear();

        // Disconnect all outgoing remote connections: the CP will create fresh
        // links after re-registration and nodes will reconnect. This prevents
        // stale connections from causing duplicate links.
        let mut remote_conn_ids: Vec<u64> = Vec::new();
        self.inner
            .message_processor
            .connection_table()
            .for_each(|id, conn| {
                if conn.is_outgoing() && matches!(conn.connection_type(), ConnType::Remote) {
                    remote_conn_ids.push(id);
                }
            });
        for conn_id in &remote_conn_ids {
            if let Err(e) = self.inner.message_processor.disconnect(*conn_id) {
                debug!(conn_id, error = %e.chain(), "failed to disconnect remote connection");
            }
        }
        if !remote_conn_ids.is_empty() {
            info!(
                count = remote_conn_ids.len(),
                "disconnected remote connections for clean restart"
            );
        }

        // Reset connection state before establishing a new session. The CP will
        // send fresh ConfigCommands after re-registration to rebuild these maps.
        self.inner.route_subscription_ids.lock().clear();
        self.inner.link_id_to_conn_id.write().clear();
    }

    /// Build the register request from the current local state.
    fn register_request(&self, credentials: String) -> ControlMessage {
        let mut active_connections = Vec::new();
        self.inner
            .message_processor
            .connection_table()
            .for_each(|id, conn| {
                active_connections.push(v1::ConnectionEntry {
                    id,
                    connection_type: v1::ConnectionType::Remote as i32,
                    config_data: match conn.config_data() {
                        Some(data) => {
                            serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string())
                        }
                        None => "{}".to_string(),
                    },
                    link_id: conn.link_id(),
                    direction: if conn.is_outgoing() {
                        v1::ConnectionDirection::Outgoing as i32
                    } else {
                        v1::ConnectionDirection::Incoming as i32
                    },
                    peer_node_id: conn.peer_node_id().map(str::to_string),
                    link_epoch: conn.link_epoch(),
                });
            });

        let active_routes = {
            let conn_id_to_link_id: HashMap<u64, String> = self
                .inner
                .link_id_to_conn_id
                .read()
                .iter()
                .map(|(lid, cid)| (*cid, lid.clone()))
                .collect();
            self.inner
                .route_subscription_ids
                .lock()
                .iter()
                .map(|((name, conn_id), _sub_id)| v1::Route {
                    name: Some(name.clone()),
                    link_id: conn_id_to_link_id.get(conn_id).cloned(),
                    direction: None,
                })
                .collect::<Vec<_>>()
        };

        ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::RegisterNodeRequest(v1::RegisterNodeRequest {
                node_id: self.inner.id.clone(),
                domain_name: self.inner.domain_name.clone(),
                connection_details: self.inner.connection_details.clone(),
                connections: active_connections,
                routes: active_routes,
                credentials,
            })),
        }
    }

    /// Open a control stream to the control plane and register this node.
    /// Returns the stream only once the control plane acknowledged the
    /// registration; nothing is published to other tasks before that.
    ///
    /// The connection is attempted once, and the whole handshake (connect, open
    /// the stream, wait for the acknowledgement) is bounded by one timeout:
    /// retrying with the configured backoff is the job of `run_client_loop`.
    async fn open_and_register(
        &self,
        config: &ClientConfig,
        cancellation_token: &CancellationToken,
        watch: &drain::Watch,
    ) -> Result<ControlSession, RegisterError> {
        // Credentials first: a failure here must not leave a stream open
        // while the control plane's own register timeout runs.
        let credentials = match &self.inner.auth_provider {
            Some(provider) => provider.get_token().map_err(|e| {
                RegisterError::Retry(format!("failed to get auth credentials: {e}"))
            })?,
            None => String::new(),
        };

        let handshake = async {
            let single_attempt = config.clone().with_backoff(
                slim_config::grpc::client::BackoffConfig::new_fixed_interval(Duration::ZERO, 0),
            );
            let channel = match single_attempt.to_channel().await {
                Ok(TransportChannel::Grpc(c)) => c,
                Ok(TransportChannel::Websocket(_)) => {
                    return Err(RegisterError::Unusable(ControllerError::ConfigError(
                        slim_config::errors::ConfigError::GrpcChannelUnsupportedTransport,
                    )));
                }
                Err(e) => return Err(RegisterError::Retry(format!("failed to connect: {e}"))),
            };

            let mut client = ControllerServiceClient::new(channel);
            let (tx, rx) = mpsc::channel::<Result<ControlMessage, Status>>(128);
            // Queue the register request before opening the stream, so it does
            // not depend on the server sending response headers first. It is the
            // only message on `tx`: nothing is published before the ack.
            tx.send(Ok(self.register_request(credentials)))
                .await
                .map_err(|e| {
                    RegisterError::Retry(format!("failed to queue register request: {e}"))
                })?;
            let out_stream = ReceiverStream::new(rx).filter_map(|res| match res {
                Ok(msg) => Some(msg),
                Err(e) => {
                    error!(error = %e, "dropping outbound control message due to error");
                    None
                }
            });
            let mut stream = client
                .open_control_channel(Request::new(out_stream))
                .await
                .map_err(|e| RegisterError::Retry(format!("failed to open control channel: {e}")))?
                .into_inner();
            info!(endpoint = %config.endpoint, "connected to control plane");

            // Wait for RegisterNodeResponse before processing anything else.
            let resp = loop {
                tokio::select! {
                    next = stream.next() => match next {
                        Some(Ok(ControlMessage {
                            payload: Some(Payload::RegisterNodeResponse(resp)),
                            ..
                        })) => break resp,
                        Some(Ok(_)) => {}
                        Some(Err(_)) => {
                            return Err(RegisterError::Retry(
                                "stream error waiting for registration response".to_string(),
                            ));
                        }
                        None => {
                            return Err(RegisterError::Retry(
                                "stream closed before registration response".to_string(),
                            ));
                        }
                    },
                    _ = cancellation_token.cancelled() => return Err(RegisterError::Shutdown),
                    _ = watch.clone().signaled() => return Err(RegisterError::Shutdown),
                }
            };
            Ok((tx, stream, resp))
        };

        // One bound for the whole handshake: connecting, opening the stream and
        // the acknowledgement. Longer than the control plane's own register
        // timeout plus authentication, so slow-but-successful registrations
        // count.
        let (tx, stream, resp) = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake)
            .await
            .map_err(|_| RegisterError::Retry("registration handshake timed out".to_string()))??;

        if !resp.success {
            let reason = if resp.reason.is_empty() {
                String::new()
            } else {
                format!(": {}", resp.reason)
            };
            return Err(RegisterError::Retry(format!(
                "registration rejected by control plane{reason}"
            )));
        }
        info!(
            endpoint = %config.endpoint,
            connections = resp.connections.len(),
            routes = resp.routes.len(),
            "registration acknowledged by control plane"
        );
        Ok((tx, stream, resp))
    }

    /// Make an acknowledged session live: apply the control plane's initial
    /// state, send what was queued while disconnected, publish the sender (the
    /// returned guard removes it again when the session ends, so later
    /// notifications are queued instead of being sent into a dead channel),
    /// flush again, in order, for anything queued in between, and replay the
    /// local subscriptions.
    async fn activate(
        &self,
        config: &ClientConfig,
        tx: &mpsc::Sender<Result<ControlMessage, Status>>,
        resp: v1::RegisterNodeResponse,
    ) -> TxChannelGuard {
        self.inner
            .registered_endpoints
            .lock()
            .insert(config.endpoint.clone());

        // Apply initial desired state from the control plane.
        if !resp.connections.is_empty() || !resp.routes.is_empty() {
            let init_cmd = ControlMessage {
                message_id: uuid::Uuid::new_v4().to_string(),
                payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                    connections_to_create: resp.connections,
                    routes_to_set: resp.routes,
                    routes_to_delete: vec![],
                    connections_to_delete: vec![],
                    reconcile: true,
                    connections_received: vec![],
                })),
            };
            if let Err(e) = self.handle_new_control_message(init_cmd, tx).await {
                error!(error = %e.chain(), "failed to apply initial state from registration");
            }
        }

        self.send_queued_notifications(tx, &config.endpoint).await;
        self.inner
            .tx_channels
            .write()
            .insert(config.endpoint.clone(), tx.clone());
        let guard = TxChannelGuard {
            controller: self.clone(),
            endpoint: config.endpoint.clone(),
            tx: tx.clone(),
        };
        self.flush_pending_notifications(std::slice::from_ref(config));

        // Replay local agent subscriptions so the CP recreates route templates.
        self.replay_local_subscriptions(std::slice::from_ref(config))
            .await;

        guard
    }

    fn match_for_io_error(err_status: &Status) -> Option<&std::io::Error> {
        let mut err: &(dyn std::error::Error + 'static) = err_status;

        loop {
            if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
                return Some(io_err);
            }

            // h2::Error do not expose std::io::Error with `source()`
            // https://github.com/hyperium/h2/pull/462
            if let Some(h2_err) = err.downcast_ref::<h2::Error>()
                && let Some(io_err) = h2_err.get_io()
            {
                return Some(io_err);
            }

            err = err.source()?;
        }
    }
}

#[tonic::async_trait]
impl GrpcControllerService for ControllerService {
    type OpenControlChannelStream =
        Pin<Box<dyn Stream<Item = Result<ControlMessage, Status>> + Send + 'static>>;

    async fn open_control_channel(
        &self,
        request: Request<tonic::Streaming<ControlMessage>>,
    ) -> Result<Response<Self::OpenControlChannelStream>, Status> {
        // Get the remote endpoint from the request metadata
        let remote_endpoint = request
            .remote_addr()
            .map(|addr| addr.to_string())
            .unwrap_or_else(|| "unknown".to_string());

        let stream = request.into_inner();
        let (tx, rx) = mpsc::channel::<Result<ControlMessage, Status>>(128);

        let cancellation_token = CancellationToken::new();

        // Server-side connections don't initiate operations requiring acks, so no timer channel needed
        let handle = self
            .process_control_message_stream(stream, tx.clone(), cancellation_token.clone())
            .map_err(|e| {
                error!(error = %e.chain(), "error processing control message stream");
                Status::unavailable("failed to process control message stream")
            })?;
        self.inner
            .stream_handles
            .lock()
            .insert(remote_endpoint.clone(), handle);

        self.inner
            .tx_channels
            .write()
            .insert(remote_endpoint.clone(), tx);

        if let Some(old_token) = self
            .inner
            .cancellation_tokens
            .write()
            .insert(remote_endpoint.clone(), cancellation_token)
        {
            old_token.cancel();
        }

        let out_stream = ReceiverStream::new(rx);
        Ok(Response::new(
            Box::pin(out_stream) as Self::OpenControlChannelStream
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_test::traced_test;

    async fn setup_control_planes(
        server_endpoint: &str,
        server_name: &str,
        client_name: &str,
    ) -> (ControlPlane, ControlPlane, ClientConfig) {
        let server_config = ServerConfig::with_endpoint(server_endpoint)
            .with_tls_settings(slim_config::tls::server::TlsServerConfig::insecure());
        let client_config = ClientConfig::with_endpoint(&format!("http://{}", server_endpoint))
            .with_tls_setting(slim_config::tls::client::TlsClientConfig::insecure());

        let message_processor_server = MessageProcessor::new();
        let message_processor_client = MessageProcessor::new();

        let control_plane_server = ControlPlane::new(ControlPlaneSettings {
            id: server_name.to_string(),
            domain_name: None,
            servers: vec![server_config.clone()],
            clients: vec![],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: message_processor_server,
            connection_details: vec![from_server_config(&server_config)],
            auth_provider: None,
        })
        .unwrap();

        let control_plane_client = ControlPlane::new(ControlPlaneSettings {
            id: client_name.to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![client_config.clone()],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: message_processor_client,
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap();

        (control_plane_server, control_plane_client, client_config)
    }

    /// Minimal control plane: records the first message of every control
    /// stream and answers it with a registration response. The first
    /// `reject_first` streams are rejected (transient), later ones acknowledged.
    #[derive(Clone, Default)]
    struct MockControlPlane {
        streams: Arc<parking_lot::Mutex<Vec<Vec<ControlMessage>>>>,
        reject_first: usize,
        /// Reason sent with each rejection (empty, like an older control plane).
        reject_reason: String,
        /// Close the stream right after acknowledging a registration.
        close_after_ack: bool,
        /// Read registrations but never answer them.
        never_ack: bool,
        /// When each stream was opened.
        opened_at: Arc<parking_lot::Mutex<Vec<std::time::Instant>>>,
    }

    #[tonic::async_trait]
    impl GrpcControllerService for MockControlPlane {
        type OpenControlChannelStream =
            Pin<Box<dyn Stream<Item = Result<ControlMessage, Status>> + Send + 'static>>;

        async fn open_control_channel(
            &self,
            request: Request<tonic::Streaming<ControlMessage>>,
        ) -> Result<Response<Self::OpenControlChannelStream>, Status> {
            let index = {
                let mut streams = self.streams.lock();
                streams.push(vec![]);
                self.opened_at.lock().push(std::time::Instant::now());
                streams.len() - 1
            };
            let close_after_ack = self.close_after_ack;
            let never_ack = self.never_ack;
            let reject = index < self.reject_first;
            let reject_reason = self.reject_reason.clone();
            let streams = self.streams.clone();
            let mut inbound = request.into_inner();
            let (tx, rx) = mpsc::channel::<Result<ControlMessage, Status>>(16);

            tokio::spawn(async move {
                while let Some(Ok(msg)) = inbound.next().await {
                    let is_register = matches!(msg.payload, Some(Payload::RegisterNodeRequest(_)));
                    let message_id = msg.message_id.clone();
                    streams.lock()[index].push(msg);
                    if is_register && !never_ack {
                        let resp = ControlMessage {
                            message_id: uuid::Uuid::new_v4().to_string(),
                            payload: Some(Payload::RegisterNodeResponse(
                                v1::RegisterNodeResponse {
                                    original_message_id: message_id,
                                    success: !reject,
                                    reason: if reject {
                                        reject_reason.clone()
                                    } else {
                                        String::new()
                                    },
                                    ..Default::default()
                                },
                            )),
                        };
                        if tx.send(Ok(resp)).await.is_err() || (close_after_ack && !reject) {
                            return;
                        }
                    }
                }
            });

            Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
        }
    }

    /// Serve `mock` on a free port chosen by the OS and return a client config
    /// pointing at it.
    async fn serve_mock(mock: MockControlPlane) -> ClientConfig {
        serve_mock_at(mock, "127.0.0.1:0").await
    }

    /// Like `serve_mock`, on a specific address.
    async fn serve_mock_at(mock: MockControlPlane, addr: &str) -> ClientConfig {
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(ControllerServiceServer::new(mock))
                .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
                .await
                .unwrap();
        });
        ClientConfig::with_endpoint(&format!("http://{addr}"))
            .with_tls_setting(slim_config::tls::client::TlsClientConfig::insecure())
            .with_backoff(fast_backoff())
    }

    fn client_control_plane(name: &str, client_config: &ClientConfig) -> ControlPlane {
        ControlPlane::new(ControlPlaneSettings {
            id: name.to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![client_config.clone()],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: MessageProcessor::new(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap()
    }

    fn config_command_notification(i: usize) -> ControlMessage {
        ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                routes_to_set: vec![v1::Route {
                    name: Some(
                        ProtoName::from_strings(["race", "sub", &format!("name-{i}")])
                            .with_id(i as u128),
                    ),
                    link_id: None,
                    direction: None,
                }],
                ..Default::default()
            })),
        }
    }

    // Runs on the single-threaded test runtime on purpose: the notifier then runs
    // as soon as `run()` yields, before the client task has registered. That is
    // the window of the original bug, where the sender was published right after
    // connecting, before RegisterNodeRequest was sent. The sender is now only
    // published once the registration is acknowledged, so notifications queue up
    // until then and RegisterNodeRequest must stay the first message.
    #[tokio::test]
    async fn register_request_is_first_message_despite_concurrent_notifications() {
        let mock = MockControlPlane::default();
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await;
        let mut client = client_control_plane("race-client", &client_config);
        let controller = client.controller.clone();

        // Hammer the notification path while the client connects (bounded, so
        // the queue never overflows and drops messages).
        const SENT: usize = 200;
        let notifier = {
            let (controller, cfg) = (controller.clone(), client_config.clone());
            tokio::spawn(async move {
                for i in 0..SENT {
                    controller
                        .send_or_queue_notification(
                            config_command_notification(i),
                            std::slice::from_ref(&cfg),
                        )
                        .await;
                    tokio::task::yield_now().await;
                }
            })
        };

        client.run().await.unwrap();
        notifier.await.unwrap();

        // Everything is delivered once the stream is registered.
        let route_ids = |streams: &Vec<Vec<ControlMessage>>| -> Vec<u128> {
            streams
                .first()
                .map(|m| {
                    m.iter()
                        .filter_map(|m| match &m.payload {
                            Some(Payload::ConfigCommand(c)) => c
                                .routes_to_set
                                .first()
                                .and_then(|r| r.name.as_ref())
                                .map(|n| n.id()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let delivered = route_ids(&streams.lock()).len();
            if delivered == SENT {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "delivered {delivered} of {SENT} notifications"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let streams = streams.lock();
        assert_eq!(streams.len(), 1, "expected exactly one control stream");
        assert!(
            matches!(
                streams[0].first().and_then(|m| m.payload.as_ref()),
                Some(Payload::RegisterNodeRequest(_))
            ),
            "first message must be RegisterNodeRequest, got {:?}",
            streams[0]
                .first()
                .map(|m| std::mem::discriminant(m.payload.as_ref().unwrap()))
        );
        assert_eq!(
            route_ids(&streams),
            (0..SENT as u128).collect::<Vec<_>>(),
            "notifications must arrive in order"
        );
        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);
    }

    fn route_id(m: &ControlMessage) -> u128 {
        match &m.payload {
            Some(Payload::ConfigCommand(c)) => c.routes_to_set[0].name.as_ref().unwrap().id(),
            _ => panic!("unexpected payload"),
        }
    }

    #[tokio::test]
    async fn queued_notification_is_delivered_once_a_full_channel_drains() {
        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let client = client_control_plane("retry-queue-client", &client_config);
        let controller = client.controller.clone();
        let clients = std::slice::from_ref(&client_config);

        let (tx, mut rx) = mpsc::channel(1);
        controller
            .inner
            .tx_channels
            .write()
            .insert(client_config.endpoint.clone(), tx);

        // 0 fills the channel, 1 is the last notification of the burst and is queued.
        for i in 0..2 {
            controller
                .send_or_queue_notification(config_command_notification(i), clients)
                .await;
        }
        assert_eq!(controller.inner.pending_notifications.lock().len(), 1);

        // The receiver catches up; no further notification and no reconnect.
        assert_eq!(route_id(&rx.recv().await.unwrap().unwrap()), 0);
        let next = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("queued notification was never delivered")
            .unwrap()
            .unwrap();
        assert_eq!(route_id(&next), 1);
        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);
    }

    #[tokio::test]
    async fn with_clients_updates_the_clients_used_by_the_retry_task() {
        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let client = ControlPlane::new(ControlPlaneSettings {
            id: "with-clients".to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: MessageProcessor::new(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap()
        .with_clients(vec![client_config.clone()]);
        assert_eq!(
            client
                .controller
                .inner
                .clients
                .read()
                .first()
                .map(|c| c.endpoint.clone()),
            Some(client_config.endpoint)
        );
    }

    #[tokio::test]
    async fn retry_task_serves_all_configured_clients() {
        // Two control planes, both published. The retry task is started by a
        // flush on behalf of client A only (as `activate` does), and A then goes
        // away: the task must keep serving B.
        let a = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let b = ClientConfig::with_endpoint("http://127.0.0.1:2");
        let client = ControlPlane::new(ControlPlaneSettings {
            id: "two-clients".to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![a.clone(), b.clone()],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: MessageProcessor::new(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap();
        let controller = client.controller.clone();

        let (tx_a, rx_a) = mpsc::channel(1);
        let (tx_b, mut rx_b) = mpsc::channel(1);
        {
            let mut channels = controller.inner.tx_channels.write();
            channels.insert(a.endpoint.clone(), tx_a.clone());
            channels.insert(b.endpoint.clone(), tx_b.clone());
        }
        // Both channels are full.
        tx_a.try_send(Ok(config_command_notification(100))).unwrap();
        tx_b.try_send(Ok(config_command_notification(100))).unwrap();
        for i in 0..2 {
            controller
                .inner
                .pending_notifications
                .lock()
                .push_back(config_command_notification(i));
        }

        // The flush for A finds A full and starts the retry task.
        controller.flush_pending_notifications(std::slice::from_ref(&a));
        assert!(
            controller
                .inner
                .queue_retry_active
                .load(std::sync::atomic::Ordering::Acquire)
        );

        // A goes away (stream died); B drains.
        controller.inner.tx_channels.write().remove(&a.endpoint);
        drop(rx_a);
        assert_eq!(route_id(&rx_b.recv().await.unwrap().unwrap()), 100);
        let next = tokio::time::timeout(Duration::from_secs(5), rx_b.recv())
            .await
            .expect("queued notification was never delivered to the remaining client")
            .unwrap()
            .unwrap();
        assert_eq!(route_id(&next), 0);
    }

    #[test]
    fn queue_retry_flag_is_reset_when_the_task_is_dropped() {
        // The retry task runs on its own runtime, dropped below while the task
        // is still sleeping.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let controller = rt.block_on(async {
            client_control_plane("flag-client", &client_config)
                .controller
                .clone()
        });

        // A published channel that is full, so the retry task is started.
        let (tx, _rx) = mpsc::channel(1);
        tx.try_send(Ok(config_command_notification(100))).unwrap();
        controller
            .inner
            .tx_channels
            .write()
            .insert(client_config.endpoint.clone(), tx);
        controller
            .inner
            .pending_notifications
            .lock()
            .push_back(config_command_notification(0));

        // Start the task, then drop the runtime: the task is dropped without
        // finishing.
        rt.block_on(async {
            controller.flush_pending_notifications(std::slice::from_ref(&client_config));
        });
        assert!(
            controller
                .inner
                .queue_retry_active
                .load(std::sync::atomic::Ordering::Acquire)
        );
        drop(rt);

        assert!(
            !controller
                .inner
                .queue_retry_active
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    #[tokio::test]
    async fn notifications_queued_while_activating_arrive_in_order() {
        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let client = client_control_plane("activate-client", &client_config);
        let controller = client.controller.clone();

        // Notifications waiting from before the session; the channel only has
        // room for two, so the flush in `activate` blocks until we read.
        for i in 0..4 {
            controller
                .inner
                .pending_notifications
                .lock()
                .push_back(config_command_notification(i));
        }
        let (tx, mut rx) = mpsc::channel(2);
        let activating = {
            let (controller, cfg, tx) = (controller.clone(), client_config.clone(), tx.clone());
            tokio::spawn(async move {
                let _guard = controller
                    .activate(
                        &cfg,
                        &tx,
                        v1::RegisterNodeResponse {
                            success: true,
                            ..Default::default()
                        },
                    )
                    .await;
                // Keep the guard (the published sender) alive until aborted.
                std::future::pending::<()>().await;
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;

        // The sender is only published once the old batch is out.
        assert!(
            !controller
                .inner
                .tx_channels
                .read()
                .contains_key(&client_config.endpoint)
        );

        // Produced while `activate` is still sending the old batch.
        controller
            .send_or_queue_notification(
                config_command_notification(9),
                std::slice::from_ref(&client_config),
            )
            .await;

        let mut ids = vec![];
        for _ in 0..5 {
            let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("notification not delivered")
                .unwrap()
                .unwrap();
            ids.push(route_id(&msg));
        }
        activating.abort();
        assert_eq!(ids, vec![0, 1, 2, 3, 9]);
    }

    #[tokio::test]
    async fn failed_queued_notifications_go_back_in_front_of_newer_ones() {
        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let client = client_control_plane("requeue-client", &client_config);
        let controller = client.controller.clone();

        // Capacity 1: the first send succeeds, the second blocks until the
        // receiver is dropped.
        let (tx, rx) = mpsc::channel(1);
        for i in 0..3 {
            controller
                .inner
                .pending_notifications
                .lock()
                .push_back(config_command_notification(i));
        }
        let flush = {
            let controller = controller.clone();
            let endpoint = client_config.endpoint.clone();
            tokio::spawn(async move { controller.send_queued_notifications(&tx, &endpoint).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Enqueued while the flush is blocked on the full channel.
        controller
            .inner
            .pending_notifications
            .lock()
            .push_back(config_command_notification(9));
        drop(rx);
        flush.await.unwrap();

        let ids: Vec<u128> = controller
            .inner
            .pending_notifications
            .lock()
            .iter()
            .map(route_id)
            .collect();
        // 0 was delivered before the receiver went away; 1 and 2 failed.
        assert_eq!(ids, vec![1, 2, 9]);
    }

    #[tokio::test]
    async fn notifications_keep_order_when_channel_is_full() {
        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let client = client_control_plane("order-client", &client_config);
        let controller = client.controller.clone();
        let clients = std::slice::from_ref(&client_config);

        // A published sender with room for a single message.
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .inner
            .tx_channels
            .write()
            .insert(client_config.endpoint.clone(), tx);

        let id = |m: ControlMessage| match m.payload {
            Some(Payload::ConfigCommand(c)) => c.routes_to_set[0].name.as_ref().unwrap().id(),
            _ => panic!("unexpected payload"),
        };

        controller
            .send_or_queue_notification(config_command_notification(0), clients)
            .await; // delivered, channel now full
        controller
            .send_or_queue_notification(config_command_notification(1), clients)
            .await; // queued: channel full
        assert_eq!(id(rx.recv().await.unwrap().unwrap()), 0);

        // 2 must not overtake the still-queued 1.
        controller
            .send_or_queue_notification(config_command_notification(2), clients)
            .await;
        assert_eq!(id(rx.recv().await.unwrap().unwrap()), 1);
        controller.flush_pending_notifications(clients);
        assert_eq!(id(rx.recv().await.unwrap().unwrap()), 2);
        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);
    }

    #[tokio::test]
    #[traced_test]
    async fn rejection_reason_is_logged_by_the_client() {
        let mock = MockControlPlane {
            reject_first: usize::MAX,
            reject_reason: "domain_name is required".to_string(),
            ..Default::default()
        };
        let client_config = serve_mock(mock).await;
        let mut client = client_control_plane("reason-client", &client_config);
        client.run().await.unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !logs_contain("registration rejected by control plane: domain_name is required") {
            assert!(
                std::time::Instant::now() < deadline,
                "the rejection reason was never logged"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(logs_contain("registration attempt failed"));
        client.stop();
    }

    /// Backoff used by the tests: a short fixed interval, never giving up.
    fn fast_backoff() -> slim_config::grpc::client::BackoffConfig {
        slim_config::grpc::client::BackoffConfig::new_fixed_interval(
            Duration::from_millis(50),
            usize::MAX,
        )
    }

    /// An address nothing listens on (yet).
    fn unused_local_addr() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    }

    #[tokio::test]
    async fn client_registers_once_the_control_plane_comes_up() {
        let addr = unused_local_addr();
        let client_config = ClientConfig::with_endpoint(&format!("http://{addr}"))
            .with_tls_setting(slim_config::tls::client::TlsClientConfig::insecure())
            .with_backoff(fast_backoff());
        let mut client = client_control_plane("late-cp-client", &client_config);

        // `run` must not wait for a control plane that is not there.
        tokio::time::timeout(Duration::from_secs(5), client.run())
            .await
            .expect("run blocked on an unreachable control plane")
            .unwrap();

        tokio::time::sleep(Duration::from_millis(300)).await;
        let mock = MockControlPlane::default();
        let streams = mock.streams.clone();
        serve_mock_at(mock, &addr).await;

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let registered = streams.lock().first().is_some_and(|msgs| {
                matches!(
                    msgs.first().and_then(|m| m.payload.as_ref()),
                    Some(Payload::RegisterNodeRequest(_))
                )
            });
            if registered {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "client never registered after the control plane came up"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        client.stop();
    }

    #[tokio::test]
    async fn stop_cancels_a_client_that_is_still_connecting() {
        let addr = unused_local_addr();
        let client_config = ClientConfig::with_endpoint(&format!("http://{addr}"))
            .with_tls_setting(slim_config::tls::client::TlsClientConfig::insecure());
        let mut client = client_control_plane("stopped-client", &client_config);
        let controller = client.controller.clone();

        client.run().await.unwrap();
        client.stop();

        let handle = controller
            .inner
            .stream_handles
            .lock()
            .remove(&client_config.endpoint)
            .expect("client task was not tracked");
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("client task did not stop")
            .unwrap();
    }

    #[tokio::test]
    async fn client_follows_the_configured_retry_limit() {
        // Rejects every registration; the client may retry twice, then give up.
        let mock = MockControlPlane {
            reject_first: usize::MAX,
            reject_reason: "no".to_string(),
            ..Default::default()
        };
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await.with_backoff(
            slim_config::grpc::client::BackoffConfig::new_fixed_interval(
                Duration::from_millis(50),
                2,
            ),
        );
        let mut client = client_control_plane("limited-client", &client_config);
        let controller = client.controller.clone();
        client.run().await.unwrap();

        let handle = controller
            .inner
            .stream_handles
            .lock()
            .remove(&client_config.endpoint)
            .expect("client task was not tracked");
        tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .expect("client kept retrying past its configured limit")
            .unwrap();
        // The first attempt plus two retries.
        assert_eq!(streams.lock().len(), 3);
    }

    #[tokio::test]
    async fn handshake_times_out_when_the_control_plane_never_answers() {
        // Accepts the stream and reads the registration but never acks it: the
        // client must give up on that attempt and try again.
        let mock = MockControlPlane {
            never_ack: true,
            ..Default::default()
        };
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await;
        let mut client = client_control_plane("silent-cp-client", &client_config);
        client.run().await.unwrap();

        wait_until(10, "second attempt after the handshake timeout", || {
            streams.lock().len() >= 2
        })
        .await;
        client.stop();
    }

    #[tokio::test]
    async fn stop_cancels_a_client_that_waits_to_reconnect() {
        // The control plane drops the stream after the ack; the long fixed
        // backoff then keeps the client in its reconnect delay.
        let mock = MockControlPlane {
            close_after_ack: true,
            ..Default::default()
        };
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await.with_backoff(
            slim_config::grpc::client::BackoffConfig::new_fixed_interval(
                Duration::from_secs(3600),
                usize::MAX,
            ),
        );
        let mut client = client_control_plane("waiting-client", &client_config);
        let controller = client.controller.clone();
        client.run().await.unwrap();

        wait_until(10, "first registration", || !streams.lock().is_empty()).await;
        // Let the client notice the closed stream and start waiting.
        tokio::time::sleep(Duration::from_millis(300)).await;
        client.stop();

        let handle = controller
            .inner
            .stream_handles
            .lock()
            .remove(&client_config.endpoint)
            .expect("client task was not tracked");
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("client kept waiting for the reconnect delay after stop")
            .unwrap();
    }

    #[tokio::test]
    async fn run_rejects_two_clients_for_the_same_endpoint_before_starting() {
        // The second spelling is the same endpoint with the default port.
        let client_config = ClientConfig::with_endpoint("http://cp.example")
            .with_tls_setting(slim_config::tls::client::TlsClientConfig::insecure());
        let mut same_endpoint = client_config.clone();
        same_endpoint.endpoint = "http://cp.example:80".to_string();
        let mut client = client_control_plane("duplicate-client", &client_config)
            .with_clients(vec![client_config.clone(), same_endpoint]);
        let controller = client.controller.clone();

        assert!(matches!(
            client.run().await,
            Err(ControllerError::ClientAlreadyRunning(_))
        ));
        assert!(controller.inner.cancellation_tokens.read().is_empty());
        assert!(controller.inner.stream_handles.lock().is_empty());
    }

    /// Wait until `cond` holds, failing the test after `secs` seconds.
    async fn wait_until(secs: u64, what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        while !cond() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn run_fails_for_a_client_configuration_that_cannot_work() {
        // A bad client fails `run()` before any other client is started.
        let good = ClientConfig::with_endpoint("http://127.0.0.1:1")
            .with_tls_setting(slim_config::tls::client::TlsClientConfig::insecure());
        let bad = ClientConfig::with_endpoint("foo://localhost:1");
        let mut two_clients = ControlPlane::new(ControlPlaneSettings {
            id: "two-clients-bad".to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![good, bad],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: MessageProcessor::new(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap();
        assert!(two_clients.run().await.is_err());
        assert!(
            two_clients
                .controller
                .inner
                .stream_handles
                .lock()
                .is_empty()
        );
        assert!(
            two_clients
                .controller
                .inner
                .cancellation_tokens
                .read()
                .is_empty()
        );

        for endpoint in ["foo://localhost:1", "ws://localhost:1", "localhost:1", ""] {
            let client_config = ClientConfig::with_endpoint(endpoint)
                .with_tls_setting(slim_config::tls::client::TlsClientConfig::insecure());
            let mut client = client_control_plane("bad-config-client", &client_config);
            assert!(
                client.run().await.is_err(),
                "run() accepted the endpoint {endpoint:?}"
            );
        }
    }

    /// A message processor has a single live controller. Once a controller is
    /// dropped, for example after `run()` failed, a new one can be built on the
    /// same message processor, as when `Service::run` is retried.
    #[tokio::test]
    async fn control_plane_can_be_rebuilt_after_previous_dropped() {
        let message_processor = MessageProcessor::new();
        let settings = |clients: Vec<ClientConfig>| ControlPlaneSettings {
            id: "rebuilt".to_string(),
            domain_name: None,
            servers: vec![],
            clients,
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: message_processor.clone(),
            connection_details: vec![],
            auth_provider: None,
        };

        let bad = ClientConfig::with_endpoint("foo://localhost:1");
        let mut first = ControlPlane::new(settings(vec![bad])).unwrap();

        // A second controller cannot register while the first is alive.
        assert!(matches!(
            ControlPlane::new(settings(vec![])),
            Err(ControllerError::DataPlaneRegistration(
                slim_datapath::errors::DataPathError::ControllerAlreadyRegistered
            ))
        ));

        assert!(first.run().await.is_err());
        drop(first);

        let mut second = ControlPlane::new(settings(vec![])).unwrap();
        second.run().await.unwrap();
        assert!(matches!(
            ControlPlane::new(settings(vec![])),
            Err(ControllerError::DataPlaneRegistration(
                slim_datapath::errors::DataPathError::ControllerAlreadyRegistered
            ))
        ));
        second.shutdown().await.unwrap();
    }

    #[tokio::test]
    #[traced_test]
    async fn rejection_without_reason_is_logged_plainly() {
        // Like a control plane that predates the reason field.
        let mock = MockControlPlane {
            reject_first: usize::MAX,
            ..Default::default()
        };
        let client_config = serve_mock(mock).await;
        let mut client = client_control_plane("no-reason-client", &client_config);
        client.run().await.unwrap();

        wait_until(5, "rejection log", || {
            logs_contain("registration rejected by control plane")
        })
        .await;
        assert!(!logs_contain("registration rejected by control plane:"));
        client.stop();
    }

    #[tokio::test]
    async fn unstable_sessions_wait_for_the_next_backoff_delay() {
        // The control plane acknowledges and drops every session at once, so each
        // session is unstable and the reconnect delays must grow
        // (100ms, 200ms, 400ms, ...).
        let mock = MockControlPlane {
            close_after_ack: true,
            ..Default::default()
        };
        let opened_at = mock.opened_at.clone();
        let client_config = serve_mock(mock).await.with_backoff(
            slim_config::grpc::client::BackoffConfig::new_exponential(
                2,
                50,
                Duration::from_secs(5),
                usize::MAX,
                false,
            ),
        );
        let mut client = client_control_plane("flapping-client", &client_config);
        client.run().await.unwrap();

        wait_until(10, "four sessions", || opened_at.lock().len() >= 4).await;
        client.stop();

        let opened = opened_at.lock().clone();
        let gap = |i: usize| opened[i + 1] - opened[i];
        assert!(gap(0) >= Duration::from_millis(90), "{:?}", gap(0));
        assert!(gap(1) >= Duration::from_millis(190), "{:?}", gap(1));
        assert!(gap(2) >= Duration::from_millis(380), "{:?}", gap(2));
    }

    #[tokio::test]
    async fn client_reconnects_after_a_lost_session_without_retry_attempts() {
        // `max_attempts` bounds the retries of one registration round, not the
        // number of times a lost session is re-established, and the wait after a
        // lost session still comes from the configured interval.
        let mock = MockControlPlane {
            close_after_ack: true,
            ..Default::default()
        };
        let opened_at = mock.opened_at.clone();
        let client_config = serve_mock(mock).await.with_backoff(
            slim_config::grpc::client::BackoffConfig::new_fixed_interval(
                Duration::from_millis(300),
                0,
            ),
        );
        let mut client = client_control_plane("zero-attempts-client", &client_config);
        client.run().await.unwrap();

        wait_until(10, "three sessions", || opened_at.lock().len() >= 3).await;
        client.stop();

        let opened = opened_at.lock().clone();
        assert!(opened[1] - opened[0] >= Duration::from_millis(290));
        assert!(opened[2] - opened[1] >= Duration::from_millis(290));
    }

    #[tokio::test]
    async fn reconnect_never_waits_less_than_the_minimum_delay() {
        // A zero-delay backoff must not turn into a tight reconnect loop.
        let mock = MockControlPlane {
            close_after_ack: true,
            ..Default::default()
        };
        let opened_at = mock.opened_at.clone();
        let client_config = serve_mock(mock).await.with_backoff(
            slim_config::grpc::client::BackoffConfig::new_fixed_interval(
                Duration::from_millis(0),
                usize::MAX,
            ),
        );
        let mut client = client_control_plane("zero-delay-client", &client_config);
        client.run().await.unwrap();

        wait_until(10, "three sessions", || opened_at.lock().len() >= 3).await;
        client.stop();

        let opened = opened_at.lock().clone();
        assert!(opened[1] - opened[0] >= Duration::from_millis(90));
        assert!(opened[2] - opened[1] >= Duration::from_millis(90));
    }

    #[tokio::test]
    async fn rejected_registrations_never_retry_faster_than_the_minimum_delay() {
        let mock = MockControlPlane {
            reject_first: usize::MAX,
            ..Default::default()
        };
        let opened_at = mock.opened_at.clone();
        let client_config = serve_mock(mock).await.with_backoff(
            slim_config::grpc::client::BackoffConfig::new_fixed_interval(
                Duration::from_millis(0),
                usize::MAX,
            ),
        );
        let mut client = client_control_plane("zero-delay-reject-client", &client_config);
        client.run().await.unwrap();

        wait_until(10, "three attempts", || opened_at.lock().len() >= 3).await;
        client.stop();

        let opened = opened_at.lock().clone();
        assert!(opened[1] - opened[0] >= Duration::from_millis(90));
        assert!(opened[2] - opened[1] >= Duration::from_millis(90));
    }

    #[tokio::test]
    async fn rejected_attempts_keep_the_state_of_the_previous_session() {
        let mock = MockControlPlane {
            reject_first: usize::MAX,
            ..Default::default()
        };
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await;
        let mut client = client_control_plane("keep-state-client", &client_config);
        let controller = client.controller.clone();
        controller
            .inner
            .link_id_to_conn_id
            .write()
            .insert("link-1".to_string(), 1);
        client.run().await.unwrap();

        wait_until(10, "three rejected attempts", || streams.lock().len() >= 3).await;
        client.stop();
        // Nothing was registered, so nothing was torn down.
        assert_eq!(controller.inner.link_id_to_conn_id.read().len(), 1);
    }

    #[tokio::test]
    async fn state_is_cleared_after_a_registered_session_ends() {
        let mock = MockControlPlane {
            close_after_ack: true,
            ..Default::default()
        };
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await;
        let mut client = client_control_plane("clear-state-client", &client_config);
        let controller = client.controller.clone();
        controller
            .inner
            .link_id_to_conn_id
            .write()
            .insert("link-1".to_string(), 1);
        client.run().await.unwrap();

        // The first session is registered and then lost; the next round clears
        // the state it left.
        wait_until(10, "a second session", || streams.lock().len() >= 2).await;
        client.stop();
        assert!(controller.inner.link_id_to_conn_id.read().is_empty());
    }

    #[test]
    fn register_response_from_an_older_peer_has_no_reason() {
        use prost::Message;

        // Wire encoding of a response with only the original fields
        // (original_message_id = "m", success = true): no reason field.
        let old_wire = [0x0a, 0x01, b'm', 0x10, 0x01];
        let resp = v1::RegisterNodeResponse::decode(&old_wire[..]).unwrap();
        assert!(resp.success);
        assert_eq!(resp.original_message_id, "m");
        assert!(resp.reason.is_empty());

        // A newer peer's reason is ignored by decoders that do not know it, and
        // round-trips here.
        let with_reason = v1::RegisterNodeResponse {
            success: false,
            reason: "domain_name is required".to_string(),
            ..Default::default()
        };
        let decoded = v1::RegisterNodeResponse::decode(&with_reason.encode_to_vec()[..]).unwrap();
        assert_eq!(decoded.reason, "domain_name is required");
    }

    #[tokio::test]
    async fn registration_is_retried_after_rejection_and_keeps_queued_notifications() {
        let mock = MockControlPlane {
            reject_first: 2,
            ..Default::default()
        };
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await;
        let mut client = client_control_plane("retry-client", &client_config);
        let controller = client.controller.clone();

        // Queued while disconnected; must survive the rejected attempts.
        const N: usize = 3;
        for i in 0..N {
            controller
                .send_or_queue_notification(
                    config_command_notification(i),
                    std::slice::from_ref(&client_config),
                )
                .await;
        }

        client.run().await.unwrap();

        // Two rejections, then an acknowledged third stream (two backoff intervals),
        // which receives the queued notifications.
        let config_commands = |msgs: &Vec<ControlMessage>| {
            msgs.iter()
                .filter(|m| matches!(m.payload, Some(Payload::ConfigCommand(_))))
                .count()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let done = {
                let streams = streams.lock();
                streams.len() >= 3 && config_commands(&streams[2]) == N
            };
            if done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "client did not re-register, streams opened: {}",
                streams.lock().len()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Give a spurious fourth attempt (50ms apart) a chance to show up.
        tokio::time::sleep(Duration::from_millis(300)).await;

        let streams = streams.lock();
        assert_eq!(streams.len(), 3, "no further attempts after the ack");
        for (i, msgs) in streams.iter().enumerate() {
            assert!(
                matches!(
                    msgs.first().and_then(|m| m.payload.as_ref()),
                    Some(Payload::RegisterNodeRequest(_))
                ),
                "stream {i} must start with RegisterNodeRequest"
            );
        }
        // Rejected attempts must not consume the queue.
        assert_eq!(config_commands(&streams[0]), 0);
        assert_eq!(config_commands(&streams[1]), 0);
        assert_eq!(config_commands(&streams[2]), N);
        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_end_to_end() {
        // The embedded server deliberately does not acknowledge register requests
        // (only a control plane does), so the client's registration never
        // completes here; the test only checks that the request arrives.
        let (mut control_plane_server, mut control_plane_client, _client_cfg) =
            setup_control_planes(
                &unused_local_addr(),
                "test-server-instance",
                "test-client-instance",
            )
            .await;

        control_plane_server.run().await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        control_plane_client.run().await.unwrap();

        // The client connects in the background.
        wait_until(10, "the register request", || {
            logs_contain("received a register node request")
        })
        .await;
        control_plane_client.stop();
    }

    #[tokio::test]
    async fn tx_channel_guard_only_removes_its_own_sender() {
        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let client = client_control_plane("tx-guard-client", &client_config);
        let controller = client.controller.clone();
        let endpoint = client_config.endpoint.clone();

        let (old_tx, _old_rx) = mpsc::channel(1);
        let (new_tx, _new_rx) = mpsc::channel(1);
        let guard = |tx: &TxChannel| TxChannelGuard {
            controller: controller.clone(),
            endpoint: endpoint.clone(),
            tx: tx.clone(),
        };

        // A newer stream replaced the entry: the old stream's guard must not remove it.
        controller
            .inner
            .tx_channels
            .write()
            .insert(endpoint.clone(), new_tx.clone());
        drop(guard(&old_tx));
        assert!(controller.inner.tx_channels.read().contains_key(&endpoint));

        // The owning stream's guard removes it.
        drop(guard(&new_tx));
        assert!(!controller.inner.tx_channels.read().contains_key(&endpoint));
    }

    #[tokio::test]
    #[traced_test]
    async fn test_subscription_notification_queue_drain() {
        let mock = MockControlPlane::default();
        let streams = mock.streams.clone();
        let client_config = serve_mock(mock).await;
        let mut control_plane_client = client_control_plane("queue-drain-client", &client_config);
        let controller = control_plane_client.controller.clone();
        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);

        const N: usize = 5;
        for i in 0..N {
            controller
                .send_or_queue_notification(
                    config_command_notification(i),
                    std::slice::from_ref(&client_config),
                )
                .await;
        }
        assert_eq!(controller.inner.pending_notifications.lock().len(), N);

        control_plane_client.run().await.expect("client run failed");

        let ids = |msgs: &Vec<ControlMessage>| -> Vec<u128> {
            msgs.iter()
                .filter_map(|m| match &m.payload {
                    Some(Payload::ConfigCommand(c)) => c
                        .routes_to_set
                        .first()
                        .and_then(|r| r.name.as_ref())
                        .map(|n| n.id()),
                    _ => None,
                })
                .collect()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while streams.lock().first().map(|m| ids(m).len()).unwrap_or(0) < N {
            assert!(
                std::time::Instant::now() < deadline,
                "queued notifications not delivered"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let streams = streams.lock();
        assert!(matches!(
            streams[0].first().and_then(|m| m.payload.as_ref()),
            Some(Payload::RegisterNodeRequest(_))
        ));
        assert_eq!(ids(&streams[0]), (0..N as u128).collect::<Vec<_>>());
        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);
        assert!(
            logs_contain(&format!("sending {} queued subscription notifications", N)),
            "Expected log about sending queued subscription notifications"
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_delete_connection_by_link_id_success_ack() {
        let (mut control_plane_server, mut control_plane_client, _client_cfg) =
            setup_control_planes(
                &unused_local_addr(),
                "delete-linkid-server",
                "delete-linkid-client",
            )
            .await;

        control_plane_server.run().await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        control_plane_client.run().await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        let controller = control_plane_client.controller.clone();
        let link_id = "test-delete-link-id".to_string();

        // Insert a pre-negotiated remote connection with a known link_id for testing.
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let conn = slim_datapath::connection::Connection::new(
            slim_datapath::tables::ConnType::Remote,
            slim_datapath::connection::Channel::Server(tx),
        )
        .with_negotiation(&link_id, "1.0.0");
        controller
            .inner
            .message_processor
            .forwarder()
            .on_connection_established(conn, None)
            .unwrap();

        let ctrl_msg = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![link_id.clone()],
                routes_to_set: vec![],
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        };
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(ctrl_msg, &tx)
            .await
            .expect("config command must be handled");

        let ack_msg = rx
            .recv()
            .await
            .expect("expected ack message")
            .expect("ack should be ok");
        let ack = match ack_msg.payload {
            Some(Payload::ConfigCommandAck(ack)) => ack,
            _ => panic!("expected ConfigCommandAck payload"),
        };
        assert_eq!(ack.connections_status.len(), 1);
        assert_eq!(ack.connections_status[0].link_id, link_id);
        assert!(ack.connections_status[0].success);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_delete_connection_by_link_id_unknown_fails_ack() {
        let (control_plane_server, control_plane_client, _client_cfg) = setup_control_planes(
            &unused_local_addr(),
            "delete-linkid-server-unknown",
            "delete-linkid-client-unknown",
        )
        .await;

        let controller = control_plane_client.controller.clone();
        let ctrl_msg = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec!["unknown-link-id".to_string()],
                routes_to_set: vec![],
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        };
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(ctrl_msg, &tx)
            .await
            .expect("config command must be handled");

        let ack_msg = rx
            .recv()
            .await
            .expect("expected ack message")
            .expect("ack should be ok");
        let ack = match ack_msg.payload {
            Some(Payload::ConfigCommandAck(ack)) => ack,
            _ => panic!("expected ConfigCommandAck payload"),
        };
        assert_eq!(ack.connections_status.len(), 1);
        assert_eq!(ack.connections_status[0].link_id, "unknown-link-id");
        assert!(!ack.connections_status[0].success);
        assert!(ack.connections_status[0].error_msg.contains("not found"));

        drop(control_plane_server);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_create_connection_with_existing_link_id_reuses_connection_ack() {
        let (mut control_plane_server, mut control_plane_client, _client_cfg) =
            setup_control_planes(
                &unused_local_addr(),
                "create-linkid-server",
                "create-linkid-client",
            )
            .await;

        control_plane_server.run().await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        control_plane_client.run().await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        let controller = control_plane_client.controller.clone();
        let link_id = "test-create-link-id".to_string();

        // Insert a pre-negotiated remote connection with a known link_id for testing.
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let conn = slim_datapath::connection::Connection::new(
            slim_datapath::tables::ConnType::Remote,
            slim_datapath::connection::Channel::Server(tx),
        )
        .with_negotiation(&link_id, "1.0.0");
        controller
            .inner
            .message_processor
            .forwarder()
            .on_connection_established(conn, None)
            .unwrap();

        let endpoint = "http://127.0.0.1:59999";
        let connection_config = serde_json::json!({
            "endpoint": endpoint,
            "link_id": link_id
        })
        .to_string();

        let ctrl_msg = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![v1::Connection {
                    link_id: "reuse-existing-link".to_string(),
                    config_data: connection_config,
                }],
                connections_to_delete: vec![],
                routes_to_set: vec![],
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        };

        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(ctrl_msg, &tx)
            .await
            .expect("config command must be handled");

        let ack_msg = rx
            .recv()
            .await
            .expect("expected ack message")
            .expect("ack should be ok");
        let ack = match ack_msg.payload {
            Some(Payload::ConfigCommandAck(ack)) => ack,
            _ => panic!("expected ConfigCommandAck payload"),
        };
        assert_eq!(ack.connections_status.len(), 1);
        assert_eq!(ack.connections_status[0].link_id, "reuse-existing-link");
        assert!(ack.connections_status[0].success);

        assert!(
            controller
                .inner
                .link_id_to_conn_id
                .read()
                .contains_key(&link_id),
            "expected link_id to be mapped to reused connection id"
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_subscription_set_unknown_link_id_fails_ack() {
        let (control_plane_server, control_plane_client, _client_cfg) = setup_control_planes(
            &unused_local_addr(),
            "sub-linkid-server-unknown",
            "sub-linkid-client-unknown",
        )
        .await;

        let controller = control_plane_client.controller.clone();
        let ctrl_msg = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![],
                routes_to_set: vec![v1::Route {
                    name: Some(ProtoName::from_strings(["org", "ns", "agent"]).with_id(1u128)),
                    link_id: Some("missing-link-id".to_string()),
                    direction: None,
                }],
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        };
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(ctrl_msg, &tx)
            .await
            .expect("config command must be handled");

        let ack_msg = rx
            .recv()
            .await
            .expect("expected ack message")
            .expect("ack should be ok");
        let ack = match ack_msg.payload {
            Some(Payload::ConfigCommandAck(ack)) => ack,
            _ => panic!("expected ConfigCommandAck payload"),
        };

        assert_eq!(ack.routes_status.len(), 1);
        assert!(!ack.routes_status[0].success);
        assert!(
            ack.routes_status[0]
                .error_msg
                .contains("Connection with link_id missing-link-id not found")
        );

        drop(control_plane_server);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_create_connection_invalid_config_fails_ack() {
        let (_control_plane_server, control_plane_client, _client_cfg) = setup_control_planes(
            &unused_local_addr(),
            "create-invalid-config-server",
            "create-invalid-config-client",
        )
        .await;

        let controller = control_plane_client.controller.clone();
        let ctrl_msg = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![v1::Connection {
                    link_id: "invalid-config-conn".to_string(),
                    config_data: "{invalid-json".to_string(),
                }],
                connections_to_delete: vec![],
                routes_to_set: vec![],
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        };
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(ctrl_msg, &tx)
            .await
            .expect("config command must be handled");

        let ack_msg = rx
            .recv()
            .await
            .expect("expected ack message")
            .expect("ack should be ok");
        let ack = match ack_msg.payload {
            Some(Payload::ConfigCommandAck(ack)) => ack,
            _ => panic!("expected ConfigCommandAck payload"),
        };
        assert_eq!(ack.connections_status.len(), 1);
        assert!(!ack.connections_status[0].success);
        assert!(
            ack.connections_status[0]
                .error_msg
                .contains("Failed to parse config")
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_subscription_delete_unknown_link_id_fails_ack() {
        let (control_plane_server, control_plane_client, _client_cfg) = setup_control_planes(
            &unused_local_addr(),
            "sub-del-linkid-server-unknown",
            "sub-del-linkid-client-unknown",
        )
        .await;

        let controller = control_plane_client.controller.clone();
        let ctrl_msg = ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![],
                routes_to_set: vec![],
                routes_to_delete: vec![v1::Route {
                    name: Some(ProtoName::from_strings(["org", "ns", "agent"]).with_id(1u128)),
                    link_id: Some("missing-link-id-delete".to_string()),
                    direction: None,
                }],
                reconcile: false,
                connections_received: vec![],
            })),
        };
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(ctrl_msg, &tx)
            .await
            .expect("config command must be handled");

        let ack_msg = rx
            .recv()
            .await
            .expect("expected ack message")
            .expect("ack should be ok");
        let ack = match ack_msg.payload {
            Some(Payload::ConfigCommandAck(ack)) => ack,
            _ => panic!("expected ConfigCommandAck payload"),
        };

        assert_eq!(ack.routes_status.len(), 1);
        assert!(!ack.routes_status[0].success);
        assert!(
            ack.routes_status[0]
                .error_msg
                .contains("Connection with link_id missing-link-id-delete not found")
        );

        drop(control_plane_server);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_shutdown_drains_resources() {
        // Use a unique port to avoid conflicts with other tests.
        let (mut control_plane_server, mut control_plane_client, _client_cfg) =
            setup_control_planes(
                &unused_local_addr(),
                "shutdown-server-instance",
                "shutdown-client-instance",
            )
            .await;

        // Run both ends to populate cancellation tokens.
        control_plane_server
            .run()
            .await
            .expect("server should start");
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        control_plane_client
            .run()
            .await
            .expect("client should start");
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        // Ensure we have at least one cancellation token (server or client side tasks).
        let server_tokens_before = control_plane_server
            .controller
            .inner
            .cancellation_tokens
            .read()
            .len();
        assert!(
            server_tokens_before > 0,
            "expected server to have active cancellation tokens before shutdown"
        );

        let client_tokens_before = control_plane_client
            .controller
            .inner
            .cancellation_tokens
            .read()
            .len();
        assert!(
            client_tokens_before > 0,
            "expected client to have active cancellation tokens before shutdown"
        );

        // Perform shutdown on both.
        control_plane_client
            .shutdown()
            .await
            .expect("client shutdown ok");
        control_plane_server
            .shutdown()
            .await
            .expect("server shutdown ok");

        // After shutdown, all cancellation tokens should be drained.
        let server_tokens_after = control_plane_server
            .controller
            .inner
            .cancellation_tokens
            .read()
            .len();
        assert_eq!(
            server_tokens_after, 0,
            "expected server cancellation tokens to be drained after shutdown"
        );

        let client_tokens_after = control_plane_client
            .controller
            .inner
            .cancellation_tokens
            .read()
            .len();
        assert_eq!(
            client_tokens_after, 0,
            "expected client cancellation tokens to be drained after shutdown"
        );

        // Second shutdown should error because drain_signal has been taken.
        assert!(
            control_plane_server.shutdown().await.is_err(),
            "second shutdown on server should return an error"
        );
        assert!(
            control_plane_client.shutdown().await.is_err(),
            "second shutdown on client should return an error"
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_shutdown_without_run() {
        // Build a control plane but do NOT call run()
        let (control_plane_server, mut _control_plane_client, _client_cfg) = setup_control_planes(
            &unused_local_addr(),
            "shutdown-no-run-server",
            "shutdown-no-run-client",
        )
        .await;

        // No tasks should be registered yet
        assert_eq!(
            control_plane_server
                .controller
                .inner
                .cancellation_tokens
                .read()
                .len(),
            0,
            "expected zero cancellation tokens before shutdown when not run"
        );

        // Shutdown should still succeed gracefully.
        control_plane_server
            .shutdown()
            .await
            .expect("shutdown without prior run should succeed");

        // Tokens remain zero.
        assert_eq!(
            control_plane_server
                .controller
                .inner
                .cancellation_tokens
                .read()
                .len(),
            0,
            "expected zero cancellation tokens after shutdown when not run"
        );

        // Second shutdown should fail.
        assert!(
            control_plane_server.shutdown().await.is_err(),
            "second shutdown should error due to missing drain signal"
        );
    }

    fn make_reconcile_msg(link_id: &str, server_config: &ServerConnectionConfig) -> ControlMessage {
        ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![v1::Connection {
                    link_id: link_id.to_string(),
                    config_data: serde_json::to_string(server_config).unwrap(),
                }],
                connections_to_delete: vec![],
                routes_to_set: vec![],
                routes_to_delete: vec![],
                reconcile: true,
                connections_received: vec![],
            })),
        }
    }

    fn make_controller(outbound_clients: Vec<ClientConfig>) -> ControllerService {
        ControlPlane::new(ControlPlaneSettings {
            id: "test-node".to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![],
            outbound_clients,
            dataplane_clients: vec![],
            message_processor: MessageProcessor::new(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap()
        .controller
        .clone()
    }

    #[tokio::test]
    async fn test_reconcile_basic_auth_missing_credentials_fails_ack() {
        let controller = make_controller(vec![]);
        let server_config = ServerConnectionConfig {
            endpoint: "http://target:8080".to_string(),
            tls_required: false,
            auth_method: RequiredAuthMethod::Basic,
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(make_reconcile_msg("link-1", &server_config), &tx)
            .await
            .unwrap();
        let ack = match rx.recv().await.unwrap().unwrap().payload {
            Some(Payload::ConfigCommandAck(a)) => a,
            _ => panic!("expected ConfigCommandAck"),
        };
        assert!(!ack.connections_status[0].success);
        assert!(ack.connections_status[0].error_msg.contains("target:8080"));
    }

    #[tokio::test]
    async fn test_reconcile_jwt_auth_missing_credentials_fails_ack() {
        let controller = make_controller(vec![]);
        let server_config = ServerConnectionConfig {
            endpoint: "http://target:9090".to_string(),
            tls_required: false,
            auth_method: RequiredAuthMethod::Jwt,
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(make_reconcile_msg("link-2", &server_config), &tx)
            .await
            .unwrap();
        let ack = match rx.recv().await.unwrap().unwrap().payload {
            Some(Payload::ConfigCommandAck(a)) => a,
            _ => panic!("expected ConfigCommandAck"),
        };
        assert!(!ack.connections_status[0].success);
        assert!(ack.connections_status[0].error_msg.contains("target:9090"));
    }

    // ── data plane events ─────────────────────────────────────────────────────

    /// The queued notifications, as (routes_to_set, routes_to_delete,
    /// connections_received link ids).
    type QueuedCommand = (Vec<ProtoName>, Vec<ProtoName>, Vec<String>);

    fn queued_commands(controller: &ControllerService) -> Vec<QueuedCommand> {
        let names = |routes: &[v1::Route]| -> Vec<ProtoName> {
            routes.iter().map(|r| r.name.clone().unwrap()).collect()
        };
        controller
            .inner
            .pending_notifications
            .lock()
            .iter()
            .map(|m| match &m.payload {
                Some(Payload::ConfigCommand(c)) => {
                    assert!(c.connections_to_create.is_empty());
                    assert!(c.connections_to_delete.is_empty());
                    assert!(!c.reconcile);
                    (
                        names(&c.routes_to_set),
                        names(&c.routes_to_delete),
                        c.connections_received
                            .iter()
                            .map(|e| {
                                assert_eq!(e.connection_type, ConnectionType::Remote as i32);
                                assert_eq!(e.direction, ConnectionDirection::Incoming as i32);
                                e.link_id.clone().unwrap()
                            })
                            .collect(),
                    )
                }
                other => panic!("unexpected payload {other:?}"),
            })
            .collect()
    }

    fn event_name(name: &str) -> ProtoName {
        ProtoName::from_strings(["org", "ns", name]).with_id(1)
    }

    #[tokio::test]
    async fn test_local_subscription_events_notify_control_plane() {
        let controller = make_controller(vec![]);
        let name = event_name("local");
        controller
            .handle_data_plane_event(
                DataPlaneEvent::LocalSubscription {
                    change: SubscriptionChange::Added,
                    name: name.clone(),
                },
                &[],
            )
            .await;
        controller
            .handle_data_plane_event(
                DataPlaneEvent::LocalSubscription {
                    change: SubscriptionChange::Removed,
                    name: name.clone(),
                },
                &[],
            )
            .await;
        assert_eq!(
            queued_commands(&controller),
            vec![
                (vec![name.clone()], vec![], vec![]),
                (vec![], vec![name], vec![]),
            ]
        );
    }

    #[tokio::test]
    async fn test_remote_subscription_events_notify_control_plane() {
        let controller = make_controller(vec![]);
        let name = event_name("remote");
        for change in [SubscriptionChange::Added, SubscriptionChange::Removed] {
            controller
                .handle_data_plane_event(
                    DataPlaneEvent::RemoteSubscription {
                        change,
                        conn_index: 3,
                        source: event_name("remote-app"),
                        name: name.clone(),
                    },
                    &[],
                )
                .await;
        }
        assert_eq!(
            queued_commands(&controller),
            vec![
                (vec![name.clone()], vec![], vec![]),
                (vec![], vec![name], vec![]),
            ]
        );
    }

    #[tokio::test]
    async fn test_subscriptions_lost_event_notifies_control_plane_per_name() {
        let controller = make_controller(vec![]);
        let (a, b) = (event_name("lost-a"), event_name("lost-b"));
        controller.inner.route_subscription_ids.lock().insert(
            (a.clone(), 3),
            RouteSub {
                sub_id: 11,
                link_id: "lost-link".to_string(),
            },
        );
        controller
            .handle_data_plane_event(
                DataPlaneEvent::SubscriptionsLost {
                    conn_index: 3,
                    names: vec![a.clone(), b.clone()],
                },
                &[],
            )
            .await;
        assert_eq!(
            queued_commands(&controller),
            vec![(vec![], vec![a], vec![]), (vec![], vec![b], vec![])]
        );
        assert!(controller.inner.route_subscription_ids.lock().is_empty());
    }

    /// Add an incoming Remote connection negotiated for `link_id` to the data
    /// plane of `controller`, and return its index.
    fn add_incoming_link_connection(controller: &ControllerService, link_id: &str) -> u64 {
        let (tx, _rx) = mpsc::channel(16);
        let conn = slim_datapath::connection::Connection::new(
            ConnType::Remote,
            slim_datapath::connection::Channel::Server(tx),
        )
        .with_negotiation(link_id, "1.0.0");
        controller
            .inner
            .message_processor
            .forwarder()
            .on_connection_established(conn, None)
            .unwrap()
    }

    /// The link ids and connection ids of the `connections_received` of a
    /// notification.
    fn connections_received(msg: &ControlMessage) -> Vec<(String, u64)> {
        match &msg.payload {
            Some(Payload::ConfigCommand(c)) => c
                .connections_received
                .iter()
                .map(|e| (e.link_id.clone().unwrap(), e.id))
                .collect(),
            other => panic!("unexpected payload {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_link_negotiated_event_notifies_control_plane() {
        let controller = make_controller(vec![]);
        let conn_index = add_incoming_link_connection(&controller, "link-42");
        controller
            .handle_data_plane_event(
                DataPlaneEvent::LinkNegotiated {
                    conn_index,
                    link_id: "link-42".to_string(),
                    link_epoch: 7,
                },
                &[],
            )
            .await;
        // An empty link id is ignored.
        controller
            .handle_data_plane_event(
                DataPlaneEvent::LinkNegotiated {
                    conn_index: 5,
                    link_id: String::new(),
                    link_epoch: 0,
                },
                &[],
            )
            .await;
        assert_eq!(
            queued_commands(&controller),
            vec![(vec![], vec![], vec!["link-42".to_string()])]
        );
        let pending = controller.inner.pending_notifications.lock();
        assert_eq!(
            connections_received(&pending[0]),
            vec![("link-42".to_string(), conn_index)]
        );
        // The report carries the epoch the source set on the negotiation.
        match &pending[0].payload {
            Some(Payload::ConfigCommand(c)) => assert_eq!(c.connections_received[0].link_epoch, 7),
            other => panic!("unexpected payload {other:?}"),
        }
    }

    /// Queue a report for `link-live` and one for `link-gone` while the control
    /// plane stream is down, then drop the connection of `link-gone`.
    async fn queue_link_reports_and_drop_one(controller: &ControllerService) -> u64 {
        let live = add_incoming_link_connection(controller, "link-live");
        let gone = add_incoming_link_connection(controller, "link-gone");
        for (conn_index, link_id) in [(gone, "link-gone"), (live, "link-live")] {
            controller
                .handle_data_plane_event(
                    DataPlaneEvent::LinkNegotiated {
                        conn_index,
                        link_id: link_id.to_string(),
                        link_epoch: 0,
                    },
                    &[],
                )
                .await;
        }
        assert_eq!(controller.inner.pending_notifications.lock().len(), 2);
        assert!(
            controller
                .inner
                .message_processor
                .connection_table()
                .remove(gone)
        );
        live
    }

    /// A report of an incoming link queued while the control plane stream was
    /// down is not sent on reconnect once its connection is gone: the control
    /// plane would move the link back to this node from the node that holds it
    /// now.
    #[tokio::test]
    async fn test_queued_report_of_a_dropped_link_connection_is_not_replayed() {
        let controller = make_controller(vec![]);
        let live = queue_link_reports_and_drop_one(&controller).await;

        let (tx, mut rx) = mpsc::channel(8);
        controller
            .send_queued_notifications(&tx, "http://127.0.0.1:1")
            .await;

        let sent = rx.try_recv().unwrap().unwrap();
        assert_eq!(
            connections_received(&sent),
            vec![("link-live".to_string(), live)]
        );
        assert!(rx.try_recv().is_err(), "the stale report must be dropped");
        assert!(controller.inner.pending_notifications.lock().is_empty());
    }

    /// Same as above, for a flush of the queue to a registered channel.
    #[tokio::test]
    async fn test_flushed_report_of_a_dropped_link_connection_is_not_sent() {
        let controller = make_controller(vec![]);
        let live = queue_link_reports_and_drop_one(&controller).await;

        let client = ClientConfig::with_endpoint("http://127.0.0.1:1");
        let (tx, mut rx) = mpsc::channel(8);
        controller
            .inner
            .tx_channels
            .write()
            .insert(client.endpoint.clone(), tx);
        controller.flush_pending_notifications(std::slice::from_ref(&client));

        let sent = rx.try_recv().unwrap().unwrap();
        assert_eq!(
            connections_received(&sent),
            vec![("link-live".to_string(), live)]
        );
        assert!(rx.try_recv().is_err(), "the stale report must be dropped");
        assert!(controller.inner.pending_notifications.lock().is_empty());
    }

    /// A report whose connection slot now holds a connection of another link
    /// is stale too.
    #[tokio::test]
    async fn test_report_of_a_reused_connection_slot_is_not_sent() {
        let controller = make_controller(vec![]);
        let (tx, _rx) = mpsc::channel(16);
        let other = slim_datapath::connection::Connection::new(
            ConnType::Remote,
            slim_datapath::connection::Channel::Server(tx),
        )
        .with_negotiation("link-other", "1.0.0");
        let gone = add_incoming_link_connection(&controller, "link-gone");
        controller
            .handle_data_plane_event(
                DataPlaneEvent::LinkNegotiated {
                    conn_index: gone,
                    link_id: "link-gone".to_string(),
                    link_epoch: 0,
                },
                &[],
            )
            .await;
        let table = controller.inner.message_processor.connection_table();
        assert!(table.remove(gone));
        table.insert_at(other, gone);

        let (tx, mut rx) = mpsc::channel(8);
        controller
            .send_queued_notifications(&tx, "http://127.0.0.1:1")
            .await;
        assert!(rx.try_recv().is_err());
    }

    /// A subscription of a local application reaches the controller through
    /// the data plane events channel once the controller runs.
    #[tokio::test]
    async fn test_controller_receives_data_plane_events() {
        let message_processor = MessageProcessor::new();
        let mut control_plane = ControlPlane::new(ControlPlaneSettings {
            id: "events-node".to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: message_processor.clone(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap();
        // A second controller on the same data plane gets no events.
        assert!(message_processor.register_controller_events().is_none());
        control_plane.run().await.unwrap();
        let controller = control_plane.controller.clone();

        let (conn, tx_app, _rx_app) = message_processor.register_local_connection(false).unwrap();
        let name = event_name("app-service");
        let sub = DataPlaneMessage::builder()
            .source(event_name("app"))
            .destination(name.clone())
            .incoming_conn(conn)
            .build_subscribe()
            .unwrap();
        tx_app.send(Ok(sub)).await.unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while controller.inner.pending_notifications.lock().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "event not delivered to the controller"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            queued_commands(&controller),
            vec![(vec![name], vec![], vec![])]
        );

        control_plane.shutdown().await.unwrap();
    }

    /// The ack of a subscription the controller sends reaches the
    /// SubscriptionManager through the data plane events channel.
    #[tokio::test]
    async fn test_controller_receives_subscription_acks() {
        let message_processor = MessageProcessor::new();
        let mut control_plane = ControlPlane::new(ControlPlaneSettings {
            id: "acks-node".to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: message_processor.clone(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap();
        control_plane.run().await.unwrap();
        let controller = control_plane.controller.clone();

        let (conn, _tx_app, _rx_app) = message_processor.register_local_connection(false).unwrap();
        let name = event_name("acked-service");
        let sub = DataPlaneMessage::builder()
            .source(name.clone().with_id(NameId::NULL_COMPONENT))
            .destination(name)
            .identity("")
            .flags(SlimHeaderFlags::default().with_recv_from(conn))
            .build_subscribe()
            .unwrap();

        let result = tokio::time::timeout(
            Duration::from_secs(5),
            controller.send_subscribe_message_with_ack(sub),
        )
        .await
        .expect("subscription ack not delivered to the controller");
        assert!(result.is_ok(), "subscription failed: {result:?}");

        control_plane.shutdown().await.unwrap();
    }

    /// A data-plane server standing in for the remote end of control plane
    /// links.
    struct RemoteNode {
        processor: Arc<MessageProcessor>,
        handle: JoinHandle<()>,
    }

    impl RemoteNode {
        async fn start(addr: &str) -> Self {
            Self::start_with(addr, Arc::new(MessageProcessor::new())).await
        }

        /// Serve `processor` on `addr`.
        async fn start_with(addr: &str, processor: Arc<MessageProcessor>) -> Self {
            use slim_datapath::api::DataPlaneServiceServer;

            let config = ServerConfig::with_endpoint(addr)
                .with_tls_settings(slim_config::tls::server::TlsServerConfig::insecure());
            let server = config
                .to_server_future(&[DataPlaneServiceServer::from_arc(processor.clone())])
                .await
                .unwrap();
            let handle = tokio::spawn(async move {
                let _ = server.await;
            });
            wait_until(5, "remote node listening", || {
                std::net::TcpStream::connect(addr).is_ok()
            })
            .await;
            RemoteNode { processor, handle }
        }

        /// Stop the node, which drops the streams of all links to it.
        async fn stop(self) {
            self.processor.shutdown().await.ok();
            self.handle.abort();
            let _ = self.handle.await;
        }
    }

    /// Id of the connection of `link_id` in `processor`, if any.
    fn link_conn(processor: &MessageProcessor, link_id: &str) -> Option<u64> {
        let mut found = None;
        processor.connection_table().for_each(|id, conn| {
            if conn.link_id().as_deref() == Some(link_id) {
                found = Some(id);
            }
        });
        found
    }

    /// True if `name` is routed to connection `conn_id` in `processor`.
    fn has_route(processor: &MessageProcessor, name: &ProtoName, conn_id: u64) -> bool {
        let mut found = false;
        processor
            .subscription_table()
            .for_each(|n, id, _local, remote, _peer, _edge| {
                if n.clone().with_id(id) == *name && remote.contains(&conn_id) {
                    found = true;
                }
            });
        found
    }

    /// A running controller (its data plane listener resolves the
    /// subscription acks) without control plane clients.
    async fn running_control_plane() -> ControlPlane {
        let mut cp = ControlPlane::new(ControlPlaneSettings {
            id: "self-heal-node".to_string(),
            domain_name: None,
            servers: vec![],
            clients: vec![],
            outbound_clients: vec![],
            dataplane_clients: vec![],
            message_processor: MessageProcessor::new(),
            connection_details: vec![],
            auth_provider: None,
        })
        .unwrap();
        cp.run().await.unwrap();
        cp
    }

    /// A control plane link to the node listening on `addr`.
    fn link_connection(link_id: &str, addr: &str) -> v1::Connection {
        v1::Connection {
            link_id: link_id.to_string(),
            config_data: serde_json::to_string(&ServerConnectionConfig {
                endpoint: format!("http://{addr}"),
                tls_required: false,
                auth_method: RequiredAuthMethod::None,
                ..Default::default()
            })
            .unwrap(),
        }
    }

    fn desired_state_msg(links: &[(&str, &str)], routes: Vec<v1::Route>) -> ControlMessage {
        ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: links
                    .iter()
                    .map(|(link_id, addr)| link_connection(link_id, addr))
                    .collect(),
                connections_to_delete: vec![],
                routes_to_set: routes,
                routes_to_delete: vec![],
                reconcile: true,
                connections_received: vec![],
            })),
        }
    }

    async fn apply(
        controller: &ControllerService,
        msg: ControlMessage,
    ) -> v1::ConfigurationCommandAck {
        let (tx, mut rx) = mpsc::channel(1);
        controller
            .handle_new_control_message(msg, &tx)
            .await
            .unwrap();
        match rx.recv().await.unwrap().unwrap().payload {
            Some(Payload::ConfigCommandAck(a)) => a,
            _ => panic!("expected ConfigCommandAck"),
        }
    }

    fn route_name() -> ProtoName {
        ProtoName::from_strings(["org", "ns", "agent"]).with_id(1u128)
    }

    /// Apply a desired state with one link to a remote node and one route
    /// over it, and return the connection id of the link.
    async fn apply_link_with_route(
        controller: &ControllerService,
        link_id: &str,
        addr: &str,
    ) -> u64 {
        let route = v1::Route {
            name: Some(route_name()),
            link_id: Some(link_id.to_string()),
            direction: None,
        };
        let ack = apply(
            controller,
            desired_state_msg(&[(link_id, addr)], vec![route]),
        )
        .await;
        assert!(ack.connections_status.iter().all(|a| a.success), "{ack:?}");
        assert!(ack.routes_status.iter().all(|a| a.success), "{ack:?}");
        let mp = &controller.inner.message_processor;
        let conn_id = link_conn(mp, link_id).expect("link must be connected");
        assert!(has_route(mp, &route_name(), conn_id));
        conn_id
    }

    #[tokio::test]
    #[traced_test]
    async fn dropped_link_is_restored_with_its_routes_without_a_new_push() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let mp = controller.inner.message_processor.clone();
        let link_id = "self-heal-link";

        let old_conn = apply_link_with_route(&controller, link_id, &addr).await;

        // The remote node goes away: the stream drops and the datapath removes
        // the connection and its routes.
        remote.stop().await;
        wait_until(5, "link dropped", || link_conn(&mp, link_id).is_none()).await;
        wait_until(5, "restore scheduled", || {
            logs_contain("control plane link dropped, restoring it")
        })
        .await;

        // A second link down for the same link does not schedule a second
        // restore.
        controller
            .handle_data_plane_event(
                DataPlaneEvent::LinkDown {
                    conn_index: old_conn,
                    link_id: link_id.to_string(),
                },
                &[],
            )
            .await;
        assert!(logs_contain("link restore already scheduled"));

        // The remote node comes back. No configuration command is sent: the
        // node restores the link on its own, with the same link_id.
        let remote = RemoteNode::start(&addr).await;
        wait_until(10, "link restored", || link_conn(&mp, link_id).is_some()).await;
        let new_conn = link_conn(&mp, link_id).unwrap();
        wait_until(5, "route restored", || {
            has_route(&mp, &route_name(), new_conn)
        })
        .await;

        assert!(
            link_conn(&remote.processor, link_id).is_some(),
            "the remote node must see the restored link"
        );
        assert_eq!(
            controller.inner.link_id_to_conn_id.read().get(link_id),
            Some(&new_conn)
        );
        let route_conns: Vec<u64> = controller
            .inner
            .route_subscription_ids
            .lock()
            .keys()
            .map(|(_, cid)| *cid)
            .collect();
        assert_eq!(route_conns, vec![new_conn], "only the new route is tracked");
        assert!(logs_contain("restored control plane link"));

        drop(cp);
        remote.stop().await;
    }

    /// The `(link_id, link_epoch)` of the incoming links `controller` reported
    /// (queued, as it has no control plane client).
    fn reported_link_epochs(controller: &ControllerService) -> Vec<(String, u64)> {
        controller
            .inner
            .pending_notifications
            .lock()
            .iter()
            .filter_map(|msg| match &msg.payload {
                Some(Payload::ConfigCommand(c)) => Some(c.connections_received.clone()),
                _ => None,
            })
            .flatten()
            .map(|e| (e.link_id.unwrap_or_default(), e.link_epoch))
            .collect()
    }

    /// End to end on the data plane and the controllers: the source node sets
    /// an epoch on the negotiation of a link, the gateway's controller reports
    /// it to the control plane, and a restore of the link after it dropped
    /// carries a newer one, so the control plane can order the reports.
    #[tokio::test]
    async fn restored_link_is_reported_by_the_gateway_with_a_newer_epoch() {
        let addr = unused_local_addr();
        let gateway_cp = running_control_plane().await;
        let gateway = gateway_cp.controller.clone();
        let gateway_mp = gateway.inner.message_processor.clone();
        let server = RemoteNode::start_with(&addr, Arc::new(gateway_mp.clone())).await;

        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let mp = controller.inner.message_processor.clone();
        let link_id = "epoch-link";

        let first_conn = apply_link_with_route(&controller, link_id, &addr).await;
        let first_epoch = mp
            .connection_table()
            .get(first_conn)
            .map(|c| c.link_epoch())
            .unwrap();
        assert_ne!(first_epoch, 0, "the source sets an epoch");
        wait_until(5, "gateway reports the link", || {
            reported_link_epochs(&gateway).len() == 1
        })
        .await;
        assert_eq!(
            reported_link_epochs(&gateway),
            vec![(link_id.to_string(), first_epoch)]
        );

        // The gateway drops its side of the link (removing it from its table
        // closes the stream toward the source): the link drops on the source,
        // which restores it on its own.
        let gateway_conn = link_conn(&gateway_mp, link_id).expect("gateway side of the link");
        assert!(gateway_mp.connection_table().remove(gateway_conn));
        wait_until(10, "gateway reports the restored link", || {
            reported_link_epochs(&gateway).len() == 2
        })
        .await;
        wait_until(5, "link restored", || {
            link_conn(&mp, link_id).is_some_and(|c| {
                mp.connection_table()
                    .get(c)
                    .is_some_and(|conn| conn.link_epoch() != first_epoch)
            })
        })
        .await;
        let restored_epoch = mp
            .connection_table()
            .get(link_conn(&mp, link_id).unwrap())
            .map(|c| c.link_epoch())
            .unwrap();
        assert!(restored_epoch > first_epoch);
        assert_eq!(
            reported_link_epochs(&gateway)[1],
            (link_id.to_string(), restored_epoch)
        );

        drop(cp);
        server.stop().await;
        drop(gateway_cp);
    }

    /// Stop the remote node so the link drops and a restore is scheduled,
    /// leaving the link down.
    async fn drop_link(controller: &ControllerService, remote: RemoteNode, link_id: &str) {
        let mp = &controller.inner.message_processor;
        remote.stop().await;
        wait_until(5, "link dropped", || link_conn(mp, link_id).is_none()).await;
        wait_until(5, "restore scheduled", || {
            controller
                .inner
                .link_restores
                .lock()
                .get(link_id)
                .is_some_and(|s| s.restoring)
        })
        .await;
    }

    /// A command of the control plane that deletes `link_id`.
    fn delete_link_msg(link_id: &str) -> ControlMessage {
        ControlMessage {
            message_id: uuid::Uuid::new_v4().to_string(),
            payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                connections_to_create: vec![],
                connections_to_delete: vec![link_id.to_string()],
                routes_to_set: vec![],
                routes_to_delete: vec![],
                reconcile: false,
                connections_received: vec![],
            })),
        }
    }

    /// Bring the remote node back, then check that the link is not re-created.
    async fn assert_link_not_restored(controller: &ControllerService, addr: &str, link_id: &str) {
        let mp = &controller.inner.message_processor;
        let remote = RemoteNode::start(addr).await;
        // Several restore delays.
        tokio::time::sleep(LINK_RESTORE_MAX_DELAY * 4).await;
        assert!(
            link_conn(mp, link_id).is_none(),
            "link must not be restored"
        );
        assert!(link_conn(&remote.processor, link_id).is_none());
        remote.stop().await;
    }

    #[tokio::test]
    #[traced_test]
    async fn link_removed_by_a_new_desired_state_is_not_restored() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let link_id = "removed-by-reconcile";

        apply_link_with_route(&controller, link_id, &addr).await;
        drop_link(&controller, remote, link_id).await;

        // While the link is down, a newer desired state leaves it out.
        apply(&controller, desired_state_msg(&[], vec![])).await;
        assert!(controller.inner.desired_links.lock().is_empty());

        assert_link_not_restored(&controller, &addr, link_id).await;
        assert!(!logs_contain("restored control plane link"));
        drop(cp);
    }

    #[tokio::test]
    #[traced_test]
    async fn link_deleted_by_the_control_plane_is_not_restored() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let link_id = "deleted-by-command";

        apply_link_with_route(&controller, link_id, &addr).await;
        drop_link(&controller, remote, link_id).await;

        // While the link is down, the control plane deletes it.
        apply(&controller, delete_link_msg(link_id)).await;
        assert!(!controller.inner.desired_links.lock().contains_key(link_id));

        assert_link_not_restored(&controller, &addr, link_id).await;
        assert!(!logs_contain("restored control plane link"));
        drop(cp);
    }

    #[tokio::test]
    #[traced_test]
    async fn links_of_a_cleared_session_are_not_restored() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let link_id = "cleared-session";

        apply_link_with_route(&controller, link_id, &addr).await;
        drop_link(&controller, remote, link_id).await;

        // While the link is down, the control plane session ends; the next
        // one starts from scratch.
        let endpoint = "http://control-plane:50052";
        controller
            .inner
            .registered_endpoints
            .lock()
            .insert(endpoint.to_string());
        controller.clear_previous_session(endpoint);

        assert_link_not_restored(&controller, &addr, link_id).await;
        assert!(!logs_contain("restored control plane link"));
        drop(cp);
    }

    #[tokio::test]
    #[traced_test]
    async fn dropped_link_is_not_restored_after_stop() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let mut cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let link_id = "stopped-controller";

        apply_link_with_route(&controller, link_id, &addr).await;
        drop_link(&controller, remote, link_id).await;

        cp.stop();
        assert_link_not_restored(&controller, &addr, link_id).await;
        assert!(!logs_contain("restored control plane link"));
        drop(cp);
    }

    #[tokio::test]
    #[traced_test]
    async fn stale_link_down_is_ignored() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let link_id = "stale-link-down";

        let conn = apply_link_with_route(&controller, link_id, &addr).await;

        // A link down for an older connection of a link that is up.
        controller
            .handle_data_plane_event(
                DataPlaneEvent::LinkDown {
                    conn_index: conn + 1000,
                    link_id: link_id.to_string(),
                },
                &[],
            )
            .await;

        assert!(logs_contain("ignoring stale link down"));
        assert!(!logs_contain("control plane link dropped, restoring it"));
        assert!(
            !controller
                .inner
                .link_restores
                .lock()
                .get(link_id)
                .is_some_and(|s| s.restoring)
        );
        assert_eq!(
            controller.inner.link_id_to_conn_id.read().get(link_id),
            Some(&conn)
        );
        let mp = &controller.inner.message_processor;
        assert_eq!(link_conn(mp, link_id), Some(conn));
        assert!(has_route(mp, &route_name(), conn));

        drop(cp);
        remote.stop().await;
    }

    #[tokio::test]
    #[traced_test]
    async fn link_down_for_a_link_not_desired_is_ignored() {
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();

        controller
            .handle_data_plane_event(
                DataPlaneEvent::LinkDown {
                    conn_index: 7,
                    link_id: "unknown-link".to_string(),
                },
                &[],
            )
            .await;

        assert!(logs_contain(
            "dropped link is not desired, not restoring it"
        ));
        assert!(controller.inner.link_restores.lock().is_empty());
        drop(cp);
    }

    #[tokio::test]
    #[traced_test]
    async fn link_dropped_while_its_restore_ends_is_restored_again() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let mp = controller.inner.message_processor.clone();
        let link_id = "dropped-while-restored";

        apply_link_with_route(&controller, link_id, &addr).await;

        // Hold the restore once it re-created the link and its routes, before
        // its task ends.
        let gate = controller.inner.restore_gate.lock().await;
        drop_link(&controller, remote, link_id).await;
        let remote = RemoteNode::start(&addr).await;
        wait_until(10, "link restored", || link_conn(&mp, link_id).is_some()).await;
        let conn = link_conn(&mp, link_id).unwrap();
        wait_until(5, "route restored", || has_route(&mp, &route_name(), conn)).await;
        wait_until(5, "restore done", || {
            logs_contain("restored control plane link")
        })
        .await;

        // The restored link drops before the restore task ends: its link down
        // finds the restore still in progress.
        remote.stop().await;
        wait_until(5, "link dropped again", || {
            link_conn(&mp, link_id).is_none()
        })
        .await;
        wait_until(5, "second link down handled", || {
            logs_contain("link restore already scheduled")
        })
        .await;
        drop(gate);

        // The link is restored again, without a new push.
        let remote = RemoteNode::start(&addr).await;
        wait_until(10, "link restored again", || {
            link_conn(&mp, link_id).is_some()
        })
        .await;
        let conn = link_conn(&mp, link_id).unwrap();
        wait_until(5, "route restored again", || {
            has_route(&mp, &route_name(), conn)
        })
        .await;
        assert!(link_conn(&remote.processor, link_id).is_some());
        assert!(logs_contain(
            "control plane link dropped again while it was being restored"
        ));
        // The restore of the link that dropped right after it was restored is
        // backed off from: the attempt counter did not start over.
        let attempt = controller
            .inner
            .link_restores
            .lock()
            .get(link_id)
            .map(|s| s.attempt)
            .unwrap();
        assert!(attempt >= 2, "attempt = {attempt}");

        wait_until(5, "restore ended", || {
            !controller
                .inner
                .link_restores
                .lock()
                .get(link_id)
                .is_some_and(|s| s.restoring)
        })
        .await;
        drop(cp);
        remote.stop().await;
    }

    /// Listens on `addr` and accepts connections, but forwards them to
    /// `target` only once released: until then, their handshake stalls.
    struct StalledProxy {
        accepted: Arc<std::sync::atomic::AtomicUsize>,
        release: tokio::sync::watch::Sender<bool>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl StalledProxy {
        async fn start(addr: &str, target: &str) -> Self {
            let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
            let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (release, released) = tokio::sync::watch::channel(false);
            let counter = accepted.clone();
            let target = target.to_string();
            let handle = tokio::spawn(async move {
                let mut forwards = tokio::task::JoinSet::new();
                while let Ok((mut inbound, _)) = listener.accept().await {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let mut released = released.clone();
                    let target = target.clone();
                    forwards.spawn(async move {
                        if released.wait_for(|r| *r).await.is_err() {
                            return;
                        }
                        if let Ok(mut outbound) = tokio::net::TcpStream::connect(&target).await {
                            let _ =
                                tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                }
            });
            StalledProxy {
                accepted,
                release,
                handle,
            }
        }

        fn accepted(&self) -> usize {
            self.accepted.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn release(&self) {
            self.release.send_replace(true);
        }

        async fn stop(self) {
            self.handle.abort();
            let _ = self.handle.await;
        }
    }

    /// Drop the link and make its restore stall while connecting: the address
    /// of the link now accepts connections but forwards them to a live node
    /// only once the returned proxy is released.
    async fn stall_link_restore(
        controller: &ControllerService,
        remote: RemoteNode,
        addr: &str,
        link_id: &str,
    ) -> (StalledProxy, RemoteNode) {
        drop_link(controller, remote, link_id).await;
        let target_addr = unused_local_addr();
        let target = RemoteNode::start(&target_addr).await;
        let proxy = StalledProxy::start(addr, &target_addr).await;
        wait_until(10, "restore connecting", || proxy.accepted() > 0).await;
        (proxy, target)
    }

    #[tokio::test]
    #[traced_test]
    async fn link_deleted_while_its_restore_is_connecting_is_not_restored() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let mp = controller.inner.message_processor.clone();
        let link_id = "deleted-while-connecting";

        apply_link_with_route(&controller, link_id, &addr).await;
        let (proxy, target) = stall_link_restore(&controller, remote, &addr, link_id).await;

        // The control plane deletes the link while the restore is connecting:
        // the command is not blocked by the restore.
        tokio::time::timeout(
            Duration::from_secs(5),
            apply(&controller, delete_link_msg(link_id)),
        )
        .await
        .expect("the command must not wait for the restore to connect");
        assert!(!controller.inner.desired_links.lock().contains_key(link_id));

        // The connection of the restore completes after the delete: it is
        // closed, not kept.
        proxy.release();
        wait_until(10, "restored connection closed", || {
            logs_contain("the link is no longer desired")
        })
        .await;
        wait_until(5, "link closed", || {
            link_conn(&mp, link_id).is_none() && link_conn(&target.processor, link_id).is_none()
        })
        .await;

        // Several restore delays later, the link is still down.
        tokio::time::sleep(LINK_RESTORE_MAX_DELAY * 4).await;
        assert!(link_conn(&mp, link_id).is_none());
        assert!(link_conn(&target.processor, link_id).is_none());
        assert!(!logs_contain("restored control plane link"));
        assert!(controller.inner.route_subscription_ids.lock().is_empty());

        drop(cp);
        proxy.stop().await;
        target.stop().await;
    }

    #[tokio::test]
    #[traced_test]
    async fn link_created_again_while_its_restore_is_connecting_keeps_one_connection() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let mp = controller.inner.message_processor.clone();
        let link_id = "created-again-while-connecting";

        apply_link_with_route(&controller, link_id, &addr).await;
        let (proxy, target) = stall_link_restore(&controller, remote, &addr, link_id).await;

        // While the restore is connecting, a new desired state moves the link
        // to another node, which creates it again at once.
        let other_addr = unused_local_addr();
        let other = RemoteNode::start(&other_addr).await;
        let route = v1::Route {
            name: Some(route_name()),
            link_id: Some(link_id.to_string()),
            direction: None,
        };
        let ack = tokio::time::timeout(
            Duration::from_secs(5),
            apply(
                &controller,
                desired_state_msg(&[(link_id, &other_addr)], vec![route]),
            ),
        )
        .await
        .expect("the command must not wait for the restore to connect");
        assert!(ack.connections_status.iter().all(|a| a.success), "{ack:?}");
        assert!(ack.routes_status.iter().all(|a| a.success), "{ack:?}");
        let conn = link_conn(&mp, link_id).unwrap();
        assert!(link_conn(&other.processor, link_id).is_some());

        // The connection of the restore completes afterwards: it is closed,
        // and the link keeps the connection of the command.
        proxy.release();
        wait_until(10, "restored connection closed", || {
            logs_contain("the link was created again by the control plane")
        })
        .await;
        wait_until(5, "restored connection gone", || {
            link_conn(&target.processor, link_id).is_none()
        })
        .await;
        let mut link_conns = Vec::new();
        mp.connection_table().for_each(|id, c| {
            if c.link_id().as_deref() == Some(link_id) {
                link_conns.push(id);
            }
        });
        assert_eq!(link_conns, vec![conn]);
        assert!(has_route(&mp, &route_name(), conn));
        assert_eq!(
            controller.inner.link_id_to_conn_id.read().get(link_id),
            Some(&conn)
        );
        let route_conns: Vec<u64> = controller
            .inner
            .route_subscription_ids
            .lock()
            .keys()
            .map(|(_, cid)| *cid)
            .collect();
        assert_eq!(route_conns, vec![conn]);
        assert!(!logs_contain("restored control plane link"));

        drop(cp);
        proxy.stop().await;
        target.stop().await;
        other.stop().await;
    }

    /// Data plane service that, while `stall` is set, accepts the stream of a
    /// link and never answers it. Otherwise it serves the link with
    /// `processor`.
    #[derive(Clone)]
    struct StallingService {
        processor: Arc<MessageProcessor>,
        stall: Arc<std::sync::atomic::AtomicBool>,
        opened: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[tonic::async_trait]
    impl slim_datapath::api::proto::dataplane::v1::data_plane_service_server::DataPlaneService
        for StallingService
    {
        type OpenChannelStream = <MessageProcessor as slim_datapath::api::proto::dataplane::v1::data_plane_service_server::DataPlaneService>::OpenChannelStream;

        async fn open_channel(
            &self,
            request: tonic::Request<tonic::Streaming<slim_datapath::api::ProtoMessage>>,
        ) -> Result<tonic::Response<Self::OpenChannelStream>, Status> {
            self.opened
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.stall.load(std::sync::atomic::Ordering::SeqCst) {
                futures::future::pending::<()>().await;
            }
            self.processor.open_channel(request).await
        }
    }

    /// A node on `addr` whose data plane server completes the HTTP/2
    /// handshake but, while stalled, never answers the stream of a link.
    struct StallingNode {
        service: StallingService,
        handle: JoinHandle<()>,
    }

    impl StallingNode {
        async fn start(addr: &str) -> Self {
            use slim_datapath::api::proto::dataplane::v1::data_plane_service_server::DataPlaneServiceServer;

            let service = StallingService {
                processor: Arc::new(MessageProcessor::new()),
                stall: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                opened: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            };
            let config = ServerConfig::with_endpoint(addr)
                .with_tls_settings(slim_config::tls::server::TlsServerConfig::insecure());
            let server = config
                .to_server_future(&[DataPlaneServiceServer::new(service.clone())])
                .await
                .unwrap();
            let handle = tokio::spawn(async move {
                let _ = server.await;
            });
            wait_until(5, "stalling node listening", || {
                std::net::TcpStream::connect(addr).is_ok()
            })
            .await;
            StallingNode { service, handle }
        }

        fn opened(&self) -> usize {
            self.service
                .opened
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn answer(&self) {
            self.service
                .stall
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }

        async fn stop(self) {
            self.service.processor.shutdown().await.ok();
            self.handle.abort();
            let _ = self.handle.await;
        }
    }

    #[tokio::test]
    #[traced_test]
    async fn restore_attempt_stalled_on_an_unanswered_stream_times_out() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let mp = controller.inner.message_processor.clone();
        let link_id = "unanswered-stream";
        let restored = |mp: &MessageProcessor| {
            link_conn(mp, link_id).is_some_and(|conn| has_route(mp, &route_name(), conn))
        };

        apply_link_with_route(&controller, link_id, &addr).await;
        drop_link(&controller, remote, link_id).await;

        // The address of the link now accepts connections and completes the
        // HTTP/2 handshake, but never answers the stream of the link.
        let node = StallingNode::start(&addr).await;
        wait_until(10, "restore attempt opened the stream", || {
            node.opened() > 0
        })
        .await;

        // The attempt fails once its time is up, and is retried.
        wait_until(10, "restore attempt timed out", || {
            logs_contain("connection not established within")
        })
        .await;
        assert!(link_conn(&mp, link_id).is_none(), "no connection is left");
        wait_until(10, "restore retried", || node.opened() > 1).await;
        assert!(restoring(&controller, link_id));

        // Once the node answers, a later attempt restores the link.
        node.answer();
        wait_until(15, "link restored", || restored(&mp)).await;
        wait_until(5, "restore finished", || !restoring(&controller, link_id)).await;
        let mut link_conns = 0;
        mp.connection_table().for_each(|_, c| {
            if c.link_id().as_deref() == Some(link_id) {
                link_conns += 1;
            }
        });
        assert_eq!(link_conns, 1, "the timed out attempts left no connection");
        assert!(link_conn(&node.service.processor, link_id).is_some());

        // A later drop of the link is restored as well.
        node.stop().await;
        wait_until(5, "link dropped again", || {
            link_conn(&mp, link_id).is_none()
        })
        .await;
        let remote = RemoteNode::start(&addr).await;
        wait_until(15, "link restored again", || restored(&mp)).await;
        assert!(link_conn(&remote.processor, link_id).is_some());

        drop(cp);
        remote.stop().await;
    }

    #[tokio::test]
    async fn route_tracked_for_another_link_on_the_same_connection_is_installed() {
        let addr = unused_local_addr();
        let remote = RemoteNode::start(&addr).await;
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let mp = controller.inner.message_processor.clone();
        let link_id = "route-of-another-link";

        let ack = apply(&controller, desired_state_msg(&[(link_id, &addr)], vec![])).await;
        assert!(ack.connections_status.iter().all(|a| a.success), "{ack:?}");
        let conn = link_conn(&mp, link_id).expect("link must be connected");

        // The route is tracked on the connection id, but for another link: a
        // leftover of a dropped connection whose id was reused.
        controller.inner.route_subscription_ids.lock().insert(
            (route_name(), conn),
            RouteSub {
                sub_id: 1,
                link_id: "other-link".to_string(),
            },
        );

        let route = v1::Route {
            name: Some(route_name()),
            link_id: Some(link_id.to_string()),
            direction: None,
        };
        let ack = apply(
            &controller,
            desired_state_msg(&[(link_id, &addr)], vec![route]),
        )
        .await;
        assert!(ack.routes_status.iter().all(|a| a.success), "{ack:?}");
        assert!(
            has_route(&mp, &route_name(), conn),
            "the route is installed"
        );
        let sub = controller
            .inner
            .route_subscription_ids
            .lock()
            .get(&(route_name(), conn))
            .cloned()
            .expect("route tracked");
        assert_eq!(sub.link_id, link_id);
        assert_ne!(sub.sub_id, 1);

        drop(cp);
        remote.stop().await;
    }

    #[tokio::test]
    async fn route_acked_after_its_connection_is_gone_is_not_tracked() {
        let controller = make_controller(vec![]);
        let route = v1::Route {
            name: Some(route_name()),
            link_id: Some("gone-link".to_string()),
            direction: None,
        };

        // The connection was removed while waiting for the ack.
        assert!(
            controller
                .track_route(route_name(), 4242, 7, &route)
                .is_err()
        );
        // The id now belongs to a connection without that link.
        let (conn, _tx, _rx) = controller
            .inner
            .message_processor
            .register_local_connection(false)
            .unwrap();
        assert!(
            controller
                .track_route(route_name(), conn, 7, &route)
                .is_err()
        );
        assert!(controller.inner.route_subscription_ids.lock().is_empty());
    }

    #[tokio::test]
    async fn restore_forgets_only_the_routes_of_the_restored_link() {
        let cp = running_control_plane().await;
        let controller = cp.controller.clone();
        let link_id = "forgotten-routes";
        // Nothing listens there: the restore fails after forgetting the routes.
        let addr = unused_local_addr();
        controller.set_desired_links(&[link_connection(link_id, &addr)], &[]);

        // Connection 5 was the dropped connection of the link, and its id was
        // reused by a connection of another link that has a route of its own.
        let other_name = ProtoName::from_strings(["org", "ns", "other"]).with_id(2u128);
        {
            let mut subs = controller.inner.route_subscription_ids.lock();
            subs.insert(
                (route_name(), 5),
                RouteSub {
                    sub_id: 1,
                    link_id: link_id.to_string(),
                },
            );
            subs.insert(
                (other_name.clone(), 5),
                RouteSub {
                    sub_id: 2,
                    link_id: "other-link".to_string(),
                },
            );
        }

        assert!(matches!(
            controller.restore_link(link_id).await,
            LinkRestore::Failed(_)
        ));
        let subs = controller.inner.route_subscription_ids.lock();
        assert!(!subs.contains_key(&(route_name(), 5)));
        assert_eq!(subs.get(&(other_name, 5)).map(|s| s.sub_id), Some(2));
        drop(subs);
        drop(cp);
    }

    fn restoring(controller: &ControllerService, link_id: &str) -> bool {
        controller
            .inner
            .link_restores
            .lock()
            .get(link_id)
            .is_some_and(|s| s.restoring)
    }

    fn set_restoring(controller: &ControllerService, link_id: &str) {
        controller.inner.link_restores.lock().insert(
            link_id.to_string(),
            LinkRestoreState {
                attempt: 0,
                up_since: std::time::Instant::now(),
                restoring: true,
            },
        );
    }

    #[tokio::test]
    async fn restoring_flag_is_cleared_when_the_restore_task_panics() {
        let controller = make_controller(vec![]);
        let link_id = "panicking-restore";
        set_restoring(&controller, link_id);

        let guard = LinkRestoreGuard {
            controller: controller.clone(),
            link_id: link_id.to_string(),
            armed: true,
        };
        let result = tokio::spawn(async move {
            let _guard = guard;
            panic!("restore task panicked");
        })
        .await;
        assert!(result.unwrap_err().is_panic());
        assert!(!restoring(&controller, link_id));
    }

    #[tokio::test]
    async fn finished_restore_does_not_clear_the_flag_of_a_later_one() {
        let controller = make_controller(vec![]);
        let link_id = "finished-restore";
        set_restoring(&controller, link_id);

        let mut guard = LinkRestoreGuard {
            controller: controller.clone(),
            link_id: link_id.to_string(),
            armed: true,
        };
        // The link is not desired: the restore ends and clears the flag.
        assert!(!guard.finish());
        assert!(!restoring(&controller, link_id));

        // A later restore of the link sets it again; the first guard must not
        // clear it when dropped.
        set_restoring(&controller, link_id);
        drop(guard);
        assert!(restoring(&controller, link_id));
    }
}
