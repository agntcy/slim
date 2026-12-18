// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use parking_lot::Mutex;
use slim_datapath::api::{NameId, ProtoName};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::{Request, Response, Status, Streaming};
use uuid::Uuid;

use crate::api::proto::controller::proto::v1::{
    AuthMethod as ProtoAuthMethod, Connection, ControlMessage, RegisterNodeResponse,
    Route as ProtoRoute, control_message::Payload, controller_service_server::ControllerService,
};

use crate::auth::DomainAuthenticator;
use crate::db::{ConnectionDetails, LinkStatus, Node, RouteStatus, SharedDb, model::AuthMethod};
use crate::error::{Error, Result};
use crate::node_transport::{DefaultNodeCommandHandler, NodeStatus};
use crate::route_service::{ALL_NODES_ID, RouteService};

const REGISTER_TIMEOUT_SECS: u64 = 15;

pub type SharedDrain = Arc<Mutex<Option<drain::Watch>>>;

/// Cloned once per configured listener; every field is a handle to
/// shared state, so all listeners serve the same control plane.
#[derive(Clone)]
pub struct SouthboundApiService {
    db: SharedDb,
    cmd_handler: DefaultNodeCommandHandler,
    route_service: RouteService,
    authenticator: DomainAuthenticator,
    drain: SharedDrain,
    node_connection_params: crate::config::NodeConnectionParams,
}

impl SouthboundApiService {
    pub fn new(
        db: SharedDb,
        cmd_handler: DefaultNodeCommandHandler,
        route_service: RouteService,
        authenticator: DomainAuthenticator,
        drain: SharedDrain,
        node_connection_params: crate::config::NodeConnectionParams,
    ) -> Self {
        Self {
            db,
            cmd_handler,
            route_service,
            authenticator,
            drain,
            node_connection_params,
        }
    }
}

#[tonic::async_trait]
impl ControllerService for SouthboundApiService {
    type OpenControlChannelStream = UnboundedReceiverStream<Result<ControlMessage, Status>>;

    async fn open_control_channel(
        &self,
        request: Request<Streaming<ControlMessage>>,
    ) -> Result<Response<Self::OpenControlChannelStream>, Status> {
        let peer_addr = request
            .remote_addr()
            .map(|a| a.ip().to_string())
            .unwrap_or_default();

        let mut stream = request.into_inner();

        let (tx, rx) = mpsc::unbounded_channel::<Result<ControlMessage, Status>>();

        let db = self.db.clone();
        let cmd_handler = self.cmd_handler.clone();
        let route_service = self.route_service.clone();
        let authenticator = self.authenticator.clone();
        let drain = self.drain.lock().clone();
        let node_connection_params = self.node_connection_params.clone();

        tokio::spawn(async move {
            let (registered_node_id, stream_epoch) = match receive_register(
                &mut stream,
                &peer_addr,
                &db,
                &cmd_handler,
                &route_service,
                &tx,
                &authenticator,
                &node_connection_params,
            )
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!(
                        permanent = e.permanent,
                        "southbound: registration failed: {}",
                        e.error
                    );
                    // Send an explicit rejection. `permanent` tells the node whether
                    // retrying the same request can ever succeed.
                    let rejection = ControlMessage {
                        message_id: Uuid::new_v4().to_string(),
                        payload: Some(Payload::RegisterNodeResponse(RegisterNodeResponse {
                            original_message_id: String::new(),
                            success: false,
                            connections: vec![],
                            routes: vec![],
                            reason: e.reason.to_string(),
                            permanent: e.permanent,
                        })),
                    };
                    let _ = tx.send(Ok(rejection));
                    return;
                }
            };

            if registered_node_id.is_empty() {
                tracing::info!("southbound: no register request received, closing stream");
                return;
            }

            handle_node_messages(
                stream,
                &registered_node_id,
                stream_epoch,
                &cmd_handler,
                &route_service,
                drain,
            )
            .await;
        });

        Ok(Response::new(UnboundedReceiverStream::new(rx)))
    }
}

/// Why a registration attempt was rejected.
struct RegisterFailure {
    /// Detailed error, logged on the control plane only.
    error: Error,
    /// Generic reason sent to the node. The node is not authenticated yet, so
    /// internal error details must not leak to it.
    reason: &'static str,
    /// True when retrying the same request cannot succeed (a malformed
    /// request). Everything else, including authentication failures that may
    /// be fixed by a fresh token or a recovered identity provider, is assumed
    /// transient.
    permanent: bool,
}

impl RegisterFailure {
    fn new(error: Error, reason: &'static str, permanent: bool) -> Self {
        Self {
            error,
            reason,
            permanent,
        }
    }
}

impl From<Error> for RegisterFailure {
    fn from(error: Error) -> Self {
        Self::new(error, "registration failed, retry later", false)
    }
}

/// Wait for the RegisterNodeRequest with a timeout, save the node, register
/// the stream, and return the (node ID, stream epoch). Returns empty string
/// and epoch 0 if no register message arrived.
#[allow(clippy::too_many_arguments)]
async fn receive_register(
    stream: &mut Streaming<ControlMessage>,
    peer_host: &str,
    db: &SharedDb,
    cmd_handler: &DefaultNodeCommandHandler,
    route_service: &RouteService,
    tx: &mpsc::UnboundedSender<Result<ControlMessage, Status>>,
    authenticator: &DomainAuthenticator,
    node_connection_params: &crate::config::NodeConnectionParams,
) -> std::result::Result<(String, u64), RegisterFailure> {
    let msg = tokio::time::timeout(Duration::from_secs(REGISTER_TIMEOUT_SECS), stream.message())
        .await
        .map_err(|e| {
            Error::InvalidInput(format!("timeout waiting for register node request: {e}"))
        })?
        .map_err(|e| Error::InvalidInput(format!("stream error: {e}")))?;

    let msg = match msg {
        Some(m) => m,
        None => return Ok((String::new(), 0)),
    };

    let request_message_id = msg.message_id.clone();

    let reg_req = match msg.payload {
        Some(Payload::RegisterNodeRequest(r)) => r,
        other => {
            // Not marked permanent: a retry opens a fresh stream whose first
            // message may well be the register request.
            return Err(RegisterFailure::new(
                Error::InvalidInput(format!(
                    "expected RegisterNodeRequest, got {:?}",
                    other.as_ref().map(std::mem::discriminant)
                )),
                "expected RegisterNodeRequest as the first message",
                false,
            ));
        }
    };

    // Verify domain membership before proceeding with registration.
    let claimed_domain = reg_req.domain_name.as_deref().unwrap_or("");
    if claimed_domain.is_empty() && !matches!(authenticator, DomainAuthenticator::Noop) {
        return Err(RegisterFailure::new(
            Error::InvalidInput(format!(
                "node '{}' must specify a domain_name when auth is required",
                reg_req.node_id,
            )),
            "domain_name is required",
            true,
        ));
    }
    authenticator
        .verify_domain_membership(&reg_req.credentials, claimed_domain, &reg_req.node_id)
        .await
        .map_err(|status| {
            RegisterFailure::new(
                Error::InvalidInput(format!(
                    "domain auth failed for node '{}' claiming domain '{}': {}",
                    reg_req.node_id,
                    claimed_domain,
                    status.message()
                )),
                "domain authentication failed",
                false,
            )
        })?;

    let mut node_id = reg_req.node_id.clone();
    if let Some(ref domain) = reg_req.domain_name
        && !domain.is_empty()
    {
        node_id = format!("{domain}/{node_id}");
    }
    tracing::info!("southbound: registering node {node_id}");

    let conn_details: Vec<ConnectionDetails> = reg_req
        .connection_details
        .iter()
        .map(|d| {
            let mut cd = parse_conn_details(peer_host, d);
            cd.backoff = node_connection_params.backoff;
            cd.timeout = node_connection_params.timeout;
            cd.keepalive = node_connection_params.keepalive.clone();
            cd
        })
        .collect();

    let (_, conn_details_updated) = db
        .save_node(Node {
            id: node_id.clone(),
            domain_name: reg_req.domain_name.clone(),
            conn_details,
            created_at: std::time::SystemTime::now(),
            last_updated: std::time::SystemTime::now(),
        })
        .await?;

    let stream_epoch = cmd_handler.add_stream(&node_id, tx.clone()).await;

    // Build the current desired state (links + routes) for this node from
    // what is already in the DB. Send the response BEFORE calling
    // node_registered so the DP exits its registration wait loop before
    // the reconciler can send follow-up commands.
    let connections = build_node_connections(db, route_service, &node_id).await;
    let routes = build_node_routes(db, &node_id).await;

    let response = ControlMessage {
        message_id: Uuid::new_v4().to_string(),
        payload: Some(Payload::RegisterNodeResponse(RegisterNodeResponse {
            original_message_id: request_message_id,
            success: true,
            connections,
            routes,
            reason: String::new(),
            permanent: false,
        })),
    };
    tx.send(Ok(response)).ok();

    // Now trigger link/route reconciliation. The DP has already received the
    // response and entered its event loop, so reconciler messages will be
    // handled correctly.
    route_service
        .node_registered(
            &node_id,
            reg_req.domain_name.as_deref().unwrap_or(""),
            conn_details_updated,
            reg_req.connections,
            reg_req.routes,
        )
        .await;

    Ok((node_id, stream_epoch))
}

/// Build desired connections for a node (outgoing links from this node).
/// Uses the destination node's current endpoint rather than the potentially
/// stale value stored in the link record.
async fn build_node_connections(
    db: &SharedDb,
    route_service: &RouteService,
    node_id: &str,
) -> Vec<Connection> {
    let mut connections = Vec::new();
    let links = match db.get_links_for_node(node_id).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("build_node_connections: {e}");
            return connections;
        }
    };
    for link in links {
        if link.source_node_id != node_id || link.status == LinkStatus::Deleted {
            continue;
        }
        if link.link_id.is_empty() {
            continue;
        }
        let server_config = match route_service
            .get_client_config(&link.source_node_id, &link.dest_node_id)
            .await
        {
            Ok((_endpoint, cfg)) => cfg,
            Err(_) => continue,
        };
        let config_data = match serde_json::to_string(&server_config) {
            Ok(d) => d,
            Err(_) => continue,
        };
        connections.push(Connection {
            link_id: link.link_id.clone(),
            config_data,
        });
    }
    connections
}

/// Build desired routes for a node (routes sourced from this node).
async fn build_node_routes(db: &SharedDb, node_id: &str) -> Vec<ProtoRoute> {
    let mut routes = Vec::new();
    let db_routes = match db.get_routes_for_node(node_id).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("build_node_routes: {e}");
            return routes;
        }
    };
    for route in db_routes {
        if route.status == RouteStatus::Deleted || route.link_id.is_none() {
            continue;
        }
        let name =
            ProtoName::from_strings([&route.component0, &route.component1, &route.component2])
                .with_id(
                    route
                        .component_id
                        .as_deref()
                        .map(|s| {
                            NameId::try_from(s.to_string())
                                .map(u128::from)
                                .unwrap_or(NameId::NULL_COMPONENT)
                        })
                        .unwrap_or(NameId::NULL_COMPONENT),
                );
        routes.push(ProtoRoute {
            name: Some(name),
            link_id: route.link_id.clone(),
            ..Default::default()
        });
    }
    routes
}

/// Main message loop after the node has been registered.
async fn handle_node_messages(
    mut stream: Streaming<ControlMessage>,
    node_id: &str,
    stream_epoch: u64,
    cmd_handler: &DefaultNodeCommandHandler,
    route_service: &RouteService,
    drain: Option<drain::Watch>,
) {
    let shutdown = drain.map(|d| d.signaled());
    tokio::pin!(shutdown);

    loop {
        let msg = tokio::select! {
            result = stream.message() => {
                match result {
                    Ok(Some(m)) => m,
                    Ok(None) => break,
                    Err(e) => {
                        tracing::error!("southbound: stream error for node {node_id}: {e}");
                        break;
                    }
                }
            }
            _ = async { match shutdown.as_mut().as_pin_mut() {
                Some(fut) => fut.await,
                None => std::future::pending().await,
            }} => {
                tracing::info!("southbound: drain signaled, closing stream for node {node_id}");
                break;
            }
        };

        match msg.payload {
            Some(Payload::ConfigCommand(cc)) => {
                tracing::info!(
                    "southbound: received ConfigCommand from {node_id}: routes_to_set={}, routes_to_delete={}, connections_received={}",
                    cc.routes_to_set.len(),
                    cc.routes_to_delete.len(),
                    cc.connections_received.len()
                );
                for sub in &cc.routes_to_set {
                    if sub.link_id.is_none()
                        && let Err(e) = route_service.add_route(ALL_NODES_ID, node_id, sub).await
                    {
                        tracing::debug!("southbound: error adding route: {e}");
                    }
                }
                for sub in &cc.routes_to_delete {
                    if let Err(e) = route_service.delete_route(ALL_NODES_ID, node_id, sub).await {
                        tracing::debug!("southbound: error deleting route: {e}");
                    }
                }
                for entry in &cc.connections_received {
                    if let Some(link_id) = entry.link_id.as_deref().filter(|id| !id.is_empty()) {
                        route_service.connection_received(node_id, link_id).await;
                    }
                }
            }
            Some(Payload::DeregisterNodeRequest(_)) => {
                // Always use the authenticated node_id from registration,
                // never the ID from the message payload.
                let resp = ControlMessage {
                    message_id: Uuid::new_v4().to_string(),
                    payload: Some(Payload::DeregisterNodeResponse(
                        crate::api::proto::controller::proto::v1::DeregisterNodeResponse {
                            success: true,
                            original_message_id: msg.message_id.clone(),
                        },
                    )),
                };
                if let Err(e) = cmd_handler.send_message(node_id, resp).await {
                    tracing::error!("southbound: error sending DeregisterNodeResponse: {e}");
                }
                cmd_handler
                    .update_connection_status(node_id, NodeStatus::NotConnected)
                    .await;
                let _ = cmd_handler.remove_stream(node_id, stream_epoch).await;
                route_service.node_deregistered(node_id).await;
                return;
            }
            Some(Payload::Ack(_))
            | Some(Payload::ConfigCommandAck(_))
            | Some(Payload::RouteListResponse(_))
            | Some(Payload::ConnectionListResponse(_)) => {
                cmd_handler.response_received(node_id, msg).await;
            }
            _ => {
                tracing::debug!(
                    "southbound: unexpected payload from node {node_id}: {:?}",
                    msg.message_id
                );
            }
        }
    }

    // Stream ended or errored — clean up only if our epoch is still current.
    let _ = cmd_handler.remove_stream(node_id, stream_epoch).await;
    // If status is Unknown, the stream was actually removed (epoch matched).
    // If still Connected, a newer stream replaced it (rapid reconnect) — skip cleanup.
    if cmd_handler.get_connection_status(node_id).await == NodeStatus::Unknown {
        route_service.node_disconnected(node_id).await;
    }
}

/// Parse proto `ConnectionDetails` into the DB model.
fn parse_conn_details(
    peer_host: &str,
    detail: &crate::api::proto::controller::proto::v1::ConnectionDetails,
) -> ConnectionDetails {
    // Derive the effective endpoint: if the proto endpoint contains a wildcard
    // address (0.0.0.0 or [::]), substitute the peer host.
    let mut endpoint = detail.endpoint.clone();
    if let Some((host, port)) = endpoint.rsplit_once(':') {
        let host_trimmed = host.trim_start_matches('[').trim_end_matches(']');
        if host_trimmed == "0.0.0.0" || host_trimmed == "::" || host_trimmed.is_empty() {
            endpoint = format!("{peer_host}:{port}");
        }
    }

    ConnectionDetails {
        endpoint,
        external_endpoint: detail.external_endpoint.clone(),
        tls_required: detail.tls_required,
        auth_method: match ProtoAuthMethod::try_from(detail.auth_method).unwrap_or_default() {
            ProtoAuthMethod::Spire => AuthMethod::Spire,
            ProtoAuthMethod::Basic => AuthMethod::Basic,
            ProtoAuthMethod::Jwt => AuthMethod::Jwt,
            ProtoAuthMethod::None => AuthMethod::None,
            ProtoAuthMethod::Oidc => AuthMethod::Oidc,
        },
        spire_trust_domain: detail.spire_trust_domain.clone(),
        ..Default::default()
    }
}
