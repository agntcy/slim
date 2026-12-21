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
use tokio_stream::{Stream, StreamExt, wrappers::ReceiverStream};
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};
use tracing::{debug, error, info};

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
use slim_datapath::api::{
    MessageType::Link as LinkMessageType, MessageType::Subscribe,
    MessageType::SubscriptionAck as SubscriptionAckType, MessageType::Unsubscribe,
    ProtoMessage as DataPlaneMessage,
};
use slim_datapath::api::{NameId, ProtoName};
use slim_datapath::message_processing::MessageProcessor;
use slim_datapath::messages::utils::SlimHeaderFlags;
use slim_datapath::tables::{ConnType, SubscriptionTable};

/// Marker error for a registration wait interrupted by cancellation or drain.
const SHUTTING_DOWN: &str = "shutting down";

/// A registered control plane session must last this long before the reconnect
/// backoff is reset, so a control plane that acks and then drops us does not
/// cause a tight reconnect loop.
const STABLE_SESSION: Duration = Duration::from_secs(60);

type TxChannel = mpsc::Sender<Result<ControlMessage, Status>>;
type TxChannels = HashMap<String, TxChannel>;

/// Maximum number of queued subscription notifications
const MAX_QUEUED_NOTIFICATIONS: usize = 1000;

/// How often delivery of queued notifications is retried while a channel is full.
const QUEUE_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Timeout for waiting on a subscription ack from the datapath.
const SUBSCRIPTION_ACK_TIMEOUT: Duration = Duration::from_secs(30);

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

    /// Maps (subscription_name, link_id) → subscription_id for route tracking
    route_subscription_ids: parking_lot::Mutex<HashMap<(ProtoName, u64), u64>>,

    /// Reverse index: link_id → conn_id for O(1) lookup.
    /// Populated lazily on first resolve and eagerly on connection create/delete.
    link_id_to_conn_id: parking_lot::RwLock<HashMap<String, u64>>,

    /// JoinHandles for control-plane stream processing tasks, keyed by endpoint.
    stream_handles: parking_lot::Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,

    /// Consecutive failed attempts to (re)establish a registered control plane
    /// session, per endpoint. Drives the reconnect backoff; reset once a
    /// registered session has been stable for `STABLE_SESSION`.
    reconnect_failures: parking_lot::Mutex<HashMap<String, u32>>,

    /// Endpoints whose registered session left state behind (links, routes)
    /// that must be cleared before the next session is established.
    registered_endpoints: parking_lot::Mutex<std::collections::HashSet<String>>,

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

    /// channel to receive message from the datapath
    /// to be used in listen_from_data_plane
    rx_slim_option: Option<mpsc::Receiver<Result<DataPlaneMessage, Status>>>,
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
    pub fn new(config: ControlPlaneSettings) -> Self {
        // create local connection with the message processor
        let (_, tx_slim, rx_slim) = config
            .message_processor
            .register_local_connection(true)
            .unwrap();

        let (signal, watch) = drain::channel();

        ControlPlane {
            servers: config.servers,
            clients: config.clients,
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
                    stream_handles: parking_lot::Mutex::new(HashMap::new()),
                    reconnect_failures: parking_lot::Mutex::new(HashMap::new()),
                    registered_endpoints: parking_lot::Mutex::new(std::collections::HashSet::new()),
                    outbound_clients: config.outbound_clients,
                    dataplane_clients: config.dataplane_clients,
                    auth_provider: config.auth_provider,
                }),
            },
            drain_signal: parking_lot::RwLock::new(Some(signal)),
            rx_slim_option: Some(rx_slim),
        }
    }

    /// Take an existing ControlPlane instance and return a new one with the provided clients.
    pub fn with_clients(mut self, clients: Vec<ClientConfig>) -> Self {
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
    /// If there is an error starting any of the servers or clients, it will return a ControllerError.
    pub async fn run(&mut self) -> Result<(), ControllerError> {
        let rx = self
            .rx_slim_option
            .take()
            .ok_or(ControllerError::AlreadyStarted)?;

        // Collect servers to avoid borrowing self both mutably and immutably
        let servers = self.servers.clone();
        let clients = self.clients.clone();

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
        mut rx: mpsc::Receiver<Result<DataPlaneMessage, Status>>,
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
                    next = rx.recv() => {
                        match next {
                            Some(res) => {
                                match res {
                                    Ok(msg) => {
                                        debug!("Received message {:?} from data plane, forwarding to control plane", msg);
                                        match msg.get_type() {
                                            Subscribe(_) => {
                                                controller.handle_subscribe_message(msg.get_dst(), &clients).await;
                                            }
                                            Unsubscribe(_) => {
                                                controller.handle_unsubscribe_message(msg.get_dst(), &clients).await;
                                            }
                                            SubscriptionAckType(_) => {
                                                controller.inner.subscription_manager.resolve_ack(msg.get_subscription_ack());
                                            }
                                            LinkMessageType(link) => {
                                                controller.handle_link_received(link, &clients).await;
                                            }
                                            _ => {
                                                debug!("Ignoring unexpected message type from dataplane: {:?}", msg.get_type());
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        error!(error = %e.chain(), "received error from the data plane");
                                        continue;
                                    }
                                }
                            }
                            None => {
                                debug!("Data plane receiver channel closed.");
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

        // cancel all running listeners
        for (endpoint, token) in self.controller.inner.cancellation_tokens.write().drain() {
            info!(%endpoint, "stopping");
            token.cancel();
        }
    }

    /// Run a client configuration.
    /// This function connects to the control plane using the provided client configuration.
    /// It checks if the client is already running and if not, it starts a new connection.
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

        // The stream task publishes its sender in `tx_channels` itself, once the
        // control plane acknowledged the registration and the notifications
        // queued before it were sent, so nothing can precede RegisterNodeRequest.
        self.controller
            .connect(client.clone(), cancellation_token.clone())
            .await?;

        // Store the cancellation token in the controller service
        self.controller
            .inner
            .cancellation_tokens
            .write()
            .insert(client.endpoint.clone(), cancellation_token);

        // return the sender for control messages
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
            let mut success = true;
            let mut error_msg = String::new();

            match serde_json::from_str::<ServerConnectionConfig>(&conn.config_data) {
                Err(e) => {
                    success = false;
                    error_msg = format!("Failed to parse config: {}", e);
                }
                Ok(server_config) => {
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
                    match client_config.merge_server_requirements(&server_config) {
                        Err(err) => {
                            success = false;
                            error_msg = format!(
                                "Failed to merge connection config to client config: {}",
                                err
                            );
                        }
                        Ok(()) => {
                            if matches!(
                                server_config.auth_method,
                                // Spire config is not mandatory. If not set falls back to default
                                // socket path.
                                RequiredAuthMethod::Basic
                                    | RequiredAuthMethod::Jwt
                                    | RequiredAuthMethod::Oidc
                            ) && matches!(client_config.auth, ClientAuthenticationConfig::None)
                            {
                                success = false;
                                error_msg = format!(
                                    "no local credentials configured for {}",
                                    server_config.endpoint
                                );
                            }
                            if success {
                                client_config.link_id = link_id.clone();
                                client_config.connection_type = ConnType::Remote;
                                match self
                                    .inner
                                    .message_processor
                                    .connect(client_config, None, None)
                                    .await
                                {
                                    Err(e) => {
                                        success = false;
                                        error_msg = format!("Connection failed: {}", e);
                                    }
                                    Ok(conn_id) => {
                                        self.inner
                                            .link_id_to_conn_id
                                            .write()
                                            .insert(link_id.clone(), conn_id.1);
                                        info!(
                                            link_id = %link_id,
                                            "Successfully created connection"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }

            connections_status.push(v1::ConnectionAck {
                link_id: link_id.clone(),
                success,
                error_msg,
            });
        }

        connections_status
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
            .map(|((name, conn_id), sub_id)| ((name.clone(), *conn_id), *sub_id))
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

        let to_create: Vec<((ProtoName, u64), v1::Route)> = desired_subs
            .iter()
            .filter(|((name, conn_id), _)| {
                !self
                    .inner
                    .route_subscription_ids
                    .lock()
                    .contains_key(&(name.clone(), *conn_id))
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
                Ok(subscription_id) => {
                    self.inner
                        .route_subscription_ids
                        .lock()
                        .insert((name, conn_id), subscription_id);
                    info!(?sub, "desired state: created route");
                    (true, String::new())
                }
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
                        let (connections_status, routes_status) = if config.reconcile {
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
                                            // Store the subscription_id for later unsubscription
                                            self.inner
                                                .route_subscription_ids
                                                .lock()
                                                .insert((name.clone(), conn), subscription_id);
                                            info!(?route, "Successfully created route");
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
                                        .remove(&(name.clone(), conn));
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

                        // Acknowledge, so clients waiting for the registration
                        // response can proceed.
                        let resp = ControlMessage {
                            message_id: uuid::Uuid::new_v4().to_string(),
                            payload: Some(Payload::RegisterNodeResponse(
                                v1::RegisterNodeResponse {
                                    original_message_id: msg.message_id.clone(),
                                    success: true,
                                    ..Default::default()
                                },
                            )),
                        };
                        if let Err(e) = tx.send(Ok(resp)).await {
                            error!(error = %e.chain(), "failed to send register node response");
                        }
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

    /// Called when the data plane completes a link negotiation for a remote
    /// incoming connection. Notifies the control-plane so it can claim the link.
    async fn handle_link_received(
        &self,
        link: &slim_datapath::api::ProtoLink,
        clients: &[ClientConfig],
    ) {
        use slim_datapath::api::ProtoLinkType;

        let link_id = match &link.link_type {
            Some(ProtoLinkType::LinkNegotiation(payload)) => &payload.link_id,
            _ => {
                debug!("handle_link_received: ignoring link message without negotiation payload");
                return;
            }
        };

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
                    id: 0,
                    connection_type: ConnectionType::Remote as i32,
                    config_data: String::new(),
                    link_id: Some(link_id.clone()),
                    direction: ConnectionDirection::Incoming as i32,
                    peer_node_id: None,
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
            self.schedule_queue_retry(clients);
        }
    }

    /// Send queued notifications to the given (already registered) clients.
    fn flush_pending_notifications(&self, clients: &[ClientConfig]) {
        let mut queue = self.inner.pending_notifications.lock();
        let blocked = self.drain_pending(&mut queue, clients);
        drop(queue);
        if blocked {
            self.schedule_queue_retry(clients);
        }
    }

    /// Keep retrying delivery while notifications are held back only because a
    /// channel is full. Without this, the last notification of a burst would sit
    /// in the queue until the next notification or reconnect. The task ends once
    /// the queue is empty or no channel is full any more (closed or unpublished
    /// channels are handled by the reconnect flush).
    fn schedule_queue_retry(&self, clients: &[ClientConfig]) {
        use std::sync::atomic::Ordering;

        if self.inner.queue_retry_active.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = self.clone();
        let clients = clients.to_vec();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(QUEUE_RETRY_INTERVAL).await;
                let mut queue = this.inner.pending_notifications.lock();
                let blocked = this.drain_pending(&mut queue, &clients);
                if !blocked {
                    // Cleared under the queue lock so a concurrent enqueue either
                    // sees the flag still set or schedules a new task.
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
        while let Some(front) = queue.front() {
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
        for notification in notifications {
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

    /// Process the control message stream.
    fn process_control_message_stream(
        &self,
        config: Option<ClientConfig>,
        mut stream: impl Stream<Item = Result<ControlMessage, Status>> + Unpin + Send + 'static,
        tx: mpsc::Sender<Result<ControlMessage, Status>>,
        cancellation_token: CancellationToken,
    ) -> Result<JoinHandle<()>, ControllerError> {
        let this = self.clone();
        let watch = self.drain_watch()?;

        let handle = tokio::spawn(async move {
            // Send a register message to the control plane
            let endpoint = config
                .as_ref()
                .map(|c| c.endpoint.clone())
                .unwrap_or_else(|| "unknown".to_string());
            info!(%endpoint, "connected to control plane");

            let mut retry_connect = false;
            let mut registration_permanent = false;
            let mut acked_at: Option<std::time::Instant> = None;

            let mut active_connections = Vec::new();
            this.inner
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
                    });
                });

            let active_routes = {
                let conn_id_to_link_id: HashMap<u64, String> = this
                    .inner
                    .link_id_to_conn_id
                    .read()
                    .iter()
                    .map(|(lid, cid)| (*cid, lid.clone()))
                    .collect();
                this.inner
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

            'session: {
                let max_attempts = 10;
                let mut credentials = None;
                let mut i = 0;
                while i < max_attempts && credentials.is_none() {
                    credentials = match &this.inner.auth_provider {
                        Some(provider) => match provider.get_token() {
                            Ok(token) => Some(token),
                            Err(e) => {
                                info!(error = %e, attempt = i + 1, max_attempts, "failed to get auth credentials, will retry");
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                                    _ = cancellation_token.cancelled() => break 'session,
                                    _ = watch.clone().signaled() => break 'session,
                                }
                                None
                            }
                        },
                        None => Some(String::new()),
                    };
                    i += 1;
                }

                if credentials.is_none() {
                    error!(
                        attempts = max_attempts,
                        "failed to obtain auth credentials, will retry"
                    );
                    retry_connect = true;
                    registration_permanent = false;
                    break 'session;
                }

                let register_request = ControlMessage {
                    message_id: uuid::Uuid::new_v4().to_string(),
                    payload: Some(Payload::RegisterNodeRequest(v1::RegisterNodeRequest {
                        node_id: this.inner.id.clone(),
                        domain_name: this.inner.domain_name.clone(),
                        connection_details: this.inner.connection_details.clone(),
                        connections: active_connections,
                        routes: active_routes,
                        credentials: credentials.unwrap(),
                    })),
                };

                // send register request if client
                if config.is_some()
                    && let Err(e) = tx.send(Ok(register_request)).await
                {
                    error!(error = %e.chain(), "failed to send register request");
                    retry_connect = true;
                    break 'session;
                }

                // Wait for RegisterNodeResponse from control plane before processing commands.
                if config.is_some() {
                    let registration_result = tokio::time::timeout(
                    // Longer than the control plane's own register timeout plus
                    // authentication, so slow-but-successful registrations count.
                    Duration::from_secs(30),
                    async {
                        loop {
                            tokio::select! {
                                next = stream.next() => {
                                    match next {
                                        Some(Ok(msg)) => {
                                            if let Some(Payload::RegisterNodeResponse(resp)) = msg.payload {
                                                if resp.success {
                                                    info!(
                                                        connections = resp.connections.len(),
                                                        routes = resp.routes.len(),
                                                        "registration acknowledged by control plane"
                                                    );
                                                    return Ok(resp);
                                                } else {
                                                    let reason = if resp.reason.is_empty() {
                                                        String::new()
                                                    } else {
                                                        format!(": {}", resp.reason)
                                                    };
                                                    return Err((
                                                        format!("registration rejected by control plane{reason}"),
                                                        resp.permanent,
                                                    ));
                                                }
                                            }
                                        }
                                        Some(Err(_)) => return Err(("stream error waiting for registration response".to_string(), false)),
                                        None => return Err(("stream closed before registration response".to_string(), false)),
                                    }
                                }
                                _ = cancellation_token.cancelled() => {
                                    return Err((SHUTTING_DOWN.to_string(), false));
                                }
                                _ = watch.clone().signaled() => {
                                    return Err((SHUTTING_DOWN.to_string(), false));
                                }
                            }
                        }
                    }
                ).await;

                    match registration_result {
                        Ok(Ok(resp)) => {
                            acked_at = Some(std::time::Instant::now());
                            this.inner
                                .registered_endpoints
                                .lock()
                                .insert(endpoint.clone());
                            // Apply initial desired state from the control plane.
                            if !resp.connections.is_empty() || !resp.routes.is_empty() {
                                let init_cmd = ControlMessage {
                                    message_id: uuid::Uuid::new_v4().to_string(),
                                    payload: Some(Payload::ConfigCommand(
                                        v1::ConfigurationCommand {
                                            connections_to_create: resp.connections,
                                            routes_to_set: resp.routes,
                                            routes_to_delete: vec![],
                                            connections_to_delete: vec![],
                                            reconcile: true,
                                            connections_received: vec![],
                                        },
                                    )),
                                };
                                if let Err(e) = this.handle_new_control_message(init_cmd, &tx).await
                                {
                                    error!(error = %e.chain(), "failed to apply initial state from registration");
                                }
                            }
                        }
                        Ok(Err((e, _))) if e == SHUTTING_DOWN => {
                            debug!("registration interrupted by shutdown");
                            break 'session;
                        }
                        Ok(Err((e, permanent))) => {
                            error!(%e, permanent, "registration handshake failed, will retry");
                            retry_connect = true;
                            registration_permanent = permanent;
                            break 'session;
                        }
                        Err(_) => {
                            error!("registration handshake timed out, will retry");
                            retry_connect = true;
                            break 'session;
                        }
                    }
                }

                // Registered: now flush what was queued while disconnected, publish
                // the sender (the guard removes it again when this stream is gone,
                // so later notifications are queued instead of being sent into a
                // dead channel), and flush again, in order, for anything queued in
                // between.
                this.send_queued_notifications(&tx, &endpoint).await;
                let _tx_guard = config.as_ref().map(|cfg| {
                    this.inner
                        .tx_channels
                        .write()
                        .insert(cfg.endpoint.clone(), tx.clone());
                    TxChannelGuard {
                        controller: this.clone(),
                        endpoint: cfg.endpoint.clone(),
                        tx: tx.clone(),
                    }
                });
                if let Some(cfg) = config.as_ref() {
                    this.flush_pending_notifications(std::slice::from_ref(cfg));
                }

                // Replay local agent subscriptions so the CP recreates route templates.
                if let Some(ref cfg) = config {
                    this.replay_local_subscriptions(std::slice::from_ref(cfg))
                        .await;
                }

                let mut drain_fut = std::pin::pin!(watch.clone().signaled());

                loop {
                    tokio::select! {
                        next = stream.next() => {
                            match next {
                                Some(Ok(msg)) => {
                                    if let Err(e) = this.handle_new_control_message(msg, &tx).await {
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

                                    retry_connect = true;
                                    break;
                                }
                                None => {
                                    debug!("end of stream");
                                    retry_connect = true;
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
            } // 'session

            if let (Some(acked_at), Some(cfg)) = (acked_at, config.as_ref())
                && acked_at.elapsed() >= STABLE_SESSION
            {
                this.inner.reconnect_failures.lock().remove(&cfg.endpoint);
            }

            info!(%endpoint, "control plane stream closed");

            if retry_connect && let Some(config) = config {
                // Close the old stream now rather than holding it half-open
                // for the whole backoff.
                drop(stream);
                drop(tx);
                this.reconnect_with_backoff(config, cancellation_token, registration_permanent)
                    .await;
            }
        });

        Ok(handle)
    }

    /// Backoff ceiling after `failures` consecutive failures: exponential from
    /// 1s, capped at 30s (5min for permanent rejections, which are unlikely to
    /// clear on their own).
    fn backoff_ceiling(failures: u32, permanent: bool) -> Duration {
        let cap = if permanent { 300 } else { 30 };
        Duration::from_secs((1u64 << failures.min(10)).min(cap))
    }

    /// Reconnect delay: "equal jitter" over the backoff ceiling, so nodes that
    /// lost the control plane at the same moment do not reconnect in lockstep.
    fn reconnect_delay(failures: u32, permanent: bool) -> Duration {
        let ceiling = Self::backoff_ceiling(failures, permanent);
        let half = ceiling / 2;
        let fraction = (uuid::Uuid::new_v4().as_u128() % 1000) as u32;
        half + half * fraction / 1000
    }

    /// Reconnect to the control plane, retrying with backoff until it succeeds,
    /// the service is cancelled, or it is draining. A successful `connect` only
    /// means the stream is open; a registration rejection is retried by the
    /// stream task itself, which calls back into this function.
    async fn reconnect_with_backoff(
        &self,
        config: ClientConfig,
        cancellation_token: CancellationToken,
        mut permanent: bool,
    ) {
        let Ok(watch) = self.drain_watch() else {
            return;
        };
        loop {
            let failures = {
                let mut map = self.inner.reconnect_failures.lock();
                let count = map.entry(config.endpoint.clone()).or_insert(0);
                let current = *count;
                *count = count.saturating_add(1);
                current
            };
            let delay = Self::reconnect_delay(failures, permanent);
            info!(%config.endpoint, ?delay, "retrying connection to control plane");
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = cancellation_token.cancelled() => return,
                _ = watch.clone().signaled() => return,
            }

            match self
                .connect(config.clone(), cancellation_token.clone())
                .await
            {
                Ok(_) => {
                    // The stream task registers and publishes the sender itself.
                    info!(%config.endpoint, "reconnected to control plane");
                    return;
                }
                Err(ControllerError::Canceled) => return,
                Err(
                    e @ ControllerError::ConfigError(
                        slim_config::errors::ConfigError::GrpcChannelUnsupportedTransport,
                    ),
                ) => {
                    // Retrying cannot fix an unusable configuration.
                    error!(error = %e.chain(), "control plane endpoint cannot be used, giving up");
                    return;
                }
                Err(e) => {
                    error!(error = %e.chain(), "failed to reconnect to control plane");
                    permanent = false;
                }
            }
        }
    }

    /// Connect to the control plane using the provided client configuration.
    /// This function attempts to establish a connection to the control plane and returns a sender for control messages.
    /// It retries the connection a specified number of times if it fails.
    async fn connect(
        &self,
        config: ClientConfig,
        cancellation_token: CancellationToken,
    ) -> Result<(), ControllerError> {
        info!(%config.endpoint, "connecting to control plane");

        // Clear the state left by a previous registered session of this
        // endpoint, if any. Attempts that never got registered left nothing
        // behind, so retrying must not tear down links (possibly set up by
        // another control plane endpoint).
        let had_session = self
            .inner
            .registered_endpoints
            .lock()
            .remove(&config.endpoint);

        // Disconnect all outgoing remote connections — the CP will create
        // fresh links after re-registration and nodes will reconnect.
        // This prevents stale connections from causing duplicate links.
        let mut remote_conn_ids: Vec<u64> = Vec::new();
        if had_session {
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

            // Reset connection state before establishing a new session. The CP
            // will send fresh ConfigCommands after re-registration to rebuild
            // these maps.
            self.inner.route_subscription_ids.lock().clear();
            self.inner.link_id_to_conn_id.write().clear();
        }

        // Obtain drain watch to handle graceful shutdown during connection
        let watch = self.drain_watch()?;

        let connect_fut = async {
            let channel = match config.to_channel().await? {
                TransportChannel::Grpc(c) => c,
                TransportChannel::Websocket(_) => {
                    return Err(ControllerError::ConfigError(
                        slim_config::errors::ConfigError::GrpcChannelUnsupportedTransport,
                    ));
                }
            };

            let mut client = ControllerServiceClient::new(channel.clone());
            let (tx, rx) = mpsc::channel::<Result<ControlMessage, Status>>(128);
            let out_stream = ReceiverStream::new(rx).filter_map(|res| match res {
                Ok(msg) => Some(msg),
                Err(e) => {
                    error!(error = %e, "dropping outbound control message due to error");
                    None
                }
            });
            let stream = client
                .open_control_channel(Request::new(out_stream))
                .await?;
            Ok((tx, stream))
        };

        let (tx, stream) = tokio::select! {
            result = connect_fut => { result? }
            _ = cancellation_token.cancelled() => {
                debug!("connection cancelled during setup");
                return Err(ControllerError::Canceled);
            }
            _ = watch.signaled() => {
                debug!("drain signal received during connection setup");
                return Err(ControllerError::Canceled);
            }
        };

        // start processing the incoming stream
        let endpoint_key = config.endpoint.clone();
        let handle = self.process_control_message_stream(
            Some(config),
            stream.into_inner(),
            tx.clone(),
            cancellation_token.clone(),
        )?;
        self.inner
            .stream_handles
            .lock()
            .insert(endpoint_key, handle);

        Ok(())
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
            .process_control_message_stream(None, stream, tx.clone(), cancellation_token.clone())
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

    #[test]
    fn reconnect_backoff_grows_caps_and_jitters() {
        let c = |f, p| ControllerService::backoff_ceiling(f, p).as_secs();
        assert_eq!(c(0, false), 1);
        assert_eq!(c(3, false), 8);
        assert_eq!(c(10, false), 30);
        assert_eq!(c(u32::MAX, false), 30);
        assert_eq!(c(5, true), 32);
        assert_eq!(c(10, true), 300);

        for f in 0..12 {
            let ceiling = ControllerService::backoff_ceiling(f, false);
            for _ in 0..50 {
                let d = ControllerService::reconnect_delay(f, false);
                assert!(d >= ceiling / 2 && d <= ceiling, "{d:?} vs {ceiling:?}");
            }
        }
    }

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
        });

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
        });

        (control_plane_server, control_plane_client, client_config)
    }

    /// Minimal control plane: records the first message of every control
    /// stream and answers it with a registration response. The first
    /// `reject_first` streams are rejected (transient), later ones acknowledged.
    #[derive(Clone, Default)]
    struct MockControlPlane {
        streams: Arc<parking_lot::Mutex<Vec<Vec<ControlMessage>>>>,
        reject_first: usize,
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
                streams.len() - 1
            };
            let reject = index < self.reject_first;
            let streams = self.streams.clone();
            let mut inbound = request.into_inner();
            let (tx, rx) = mpsc::channel::<Result<ControlMessage, Status>>(16);

            tokio::spawn(async move {
                while let Some(Ok(msg)) = inbound.next().await {
                    let is_register = matches!(msg.payload, Some(Payload::RegisterNodeRequest(_)));
                    let message_id = msg.message_id.clone();
                    streams.lock()[index].push(msg);
                    if is_register {
                        let resp = ControlMessage {
                            message_id: uuid::Uuid::new_v4().to_string(),
                            payload: Some(Payload::RegisterNodeResponse(
                                v1::RegisterNodeResponse {
                                    original_message_id: message_id,
                                    success: !reject,
                                    ..Default::default()
                                },
                            )),
                        };
                        if tx.send(Ok(resp)).await.is_err() {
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
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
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

        // Two rejections, then an acknowledged third stream (backoff ~1s + ~2s),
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
        // A further attempt would be delayed by at most the next backoff step
        // (4s); wait longer than that to make sure none is made after the ack.
        tokio::time::sleep(Duration::from_millis(4500)).await;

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
        let (mut control_plane_server, mut control_plane_client, _client_cfg) =
            setup_control_planes(
                "127.0.0.1:50051",
                "test-server-instance",
                "test-client-instance",
            )
            .await;

        control_plane_server.run().await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        control_plane_client.run().await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        assert!(logs_contain("received a register node request"));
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
        // Reuse common setup with a different port to avoid clash with other tests.
        let (mut control_plane_server, mut control_plane_client, client_config) =
            setup_control_planes(
                "127.0.0.1:50061",
                "queue-drain-server",
                "queue-drain-client",
            )
            .await;

        let controller = control_plane_client.controller.clone();
        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);

        const N: usize = 5;
        for i in 0..N {
            let ctrl_msg = ControlMessage {
                message_id: uuid::Uuid::new_v4().to_string(),
                payload: Some(Payload::ConfigCommand(v1::ConfigurationCommand {
                    connections_to_create: vec![],
                    connections_to_delete: vec![],
                    routes_to_set: vec![v1::Route {
                        name: Some(
                            ProtoName::from_strings(["queued", "sub", &format!("name-{i}")])
                                .with_id(i as u128),
                        ),
                        link_id: None,
                        direction: None,
                    }],
                    routes_to_delete: vec![],
                    reconcile: false,
                    connections_received: vec![],
                })),
            };
            controller
                .send_or_queue_notification(ctrl_msg, std::slice::from_ref(&client_config))
                .await;
        }
        assert_eq!(controller.inner.pending_notifications.lock().len(), N);

        control_plane_server.run().await.expect("server run failed");
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        control_plane_client.run().await.expect("client run failed");
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

        assert_eq!(controller.inner.pending_notifications.lock().len(), 0);
        assert!(
            logs_contain(&format!("sending {} queued subscription notifications", N)),
            "Expected log about sending queued subscription notifications"
        );

        drop(controller);
        drop(control_plane_server);
        drop(control_plane_client);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_delete_connection_by_link_id_success_ack() {
        let (mut control_plane_server, mut control_plane_client, _client_cfg) =
            setup_control_planes(
                "127.0.0.1:50081",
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
            "127.0.0.1:50082",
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
                "127.0.0.1:50083",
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
            "127.0.0.1:50084",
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
            "127.0.0.1:50085",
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
            "127.0.0.1:50086",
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
                "127.0.0.1:50071",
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
            "127.0.0.1:50072",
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
}
