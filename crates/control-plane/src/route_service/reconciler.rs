// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

use parking_lot::Mutex;

use crate::backoff;
use crate::config::ReconcilerConfig;
use crate::error::{Error, Result};

use crate::api::proto::controller::proto::v1::{
    ConfigurationCommand, Connection, ControlMessage, Route, control_message::Payload,
};
use crate::db::{LinkStatus, RouteStatus, SharedDb};
use crate::node_transport::{DefaultNodeCommandHandler, NodeStatus, ResponseKind};
use crate::workqueue::WorkQueue;
use slim_datapath::api::{NameId, ProtoName};

use super::is_connection_not_found;

#[derive(Clone)]
pub struct Reconciler {
    db: SharedDb,
    cmd_handler: DefaultNodeCommandHandler,
    queue: WorkQueue<String>,
    max_requeues: usize,
    base_retry_delay: Duration,
    requeue_counts: Arc<Mutex<HashMap<String, usize>>>,
}

impl Reconciler {
    pub fn new(
        db: SharedDb,
        cmd_handler: DefaultNodeCommandHandler,
        queue: WorkQueue<String>,
        config: ReconcilerConfig,
    ) -> Self {
        Self {
            db,
            cmd_handler,
            queue,
            max_requeues: config.max_requeues,
            base_retry_delay: config.base_retry_delay.into(),
            requeue_counts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn run(self) {
        tracing::info!("reconciler: starting");

        while let Some(node_id) = self.queue.pop().await {
            if let Err(e) = handle_request(&self.db, &self.cmd_handler, &self.queue, &node_id).await
            {
                tracing::error!("reconciler: failed for node {node_id}: {e}");

                let count = {
                    let mut counts = self.requeue_counts.lock();
                    let c = counts.entry(node_id.clone()).or_insert(0);
                    *c += 1;
                    *c
                };

                if count <= self.max_requeues {
                    let delay = backoff::backoff_delay(count, self.base_retry_delay);
                    tracing::debug!(
                        "reconciler: requeuing node {node_id} in {delay:?} (attempt {count}/{})",
                        self.max_requeues
                    );
                    self.queue.add_after(node_id.clone(), delay);
                } else {
                    tracing::warn!(
                        "reconciler: dropping node {node_id} after {} retries",
                        self.max_requeues
                    );
                    self.requeue_counts.lock().remove(&node_id);
                }
            } else {
                self.requeue_counts.lock().remove(&node_id);
            }

            self.queue.done(&node_id);
        }

        tracing::info!("reconciler: shutting down");
    }
}

// ── Main reconciliation logic ───────────────────────────────────────────────

type SubKey = (String, String, String, Option<String>, String);

async fn handle_request(
    db: &SharedDb,
    cmd_handler: &DefaultNodeCommandHandler,
    queue: &WorkQueue<String>,
    node_id: &str,
) -> Result<()> {
    if cmd_handler.get_connection_status(node_id).await != NodeStatus::Connected {
        tracing::info!("reconciler: node {node_id} not connected, skipping");
        return Ok(());
    }

    let node_domain = db
        .get_node(node_id)
        .await
        .ok()
        .flatten()
        .and_then(|n| n.domain_name)
        .unwrap_or_default();

    // Single query for all links, then filter to those relevant to this node
    // or its domain (avoids separate get_links_for_node + list_all_links calls).
    let all_links = db.list_all_links().await?;
    let mut links: Vec<_> = all_links
        .into_iter()
        .filter(|l| {
            l.source_node_id == node_id
                || l.dest_node_id == node_id
                || (!node_domain.is_empty()
                    && (l.source_domain == node_domain || l.dest_domain == node_domain))
        })
        .collect();
    let routes = db.get_routes_for_node(node_id).await?;

    let (desired_connections, desired_link_ids, deleted_links) =
        build_desired_connections(&mut links, node_id)?;
    let (desired_routes, included_routes, mut needs_requeue) =
        build_desired_routes(db, &routes, node_id, &links).await?;

    if desired_connections.is_empty() && desired_routes.is_empty() && deleted_links.is_empty() {
        if needs_requeue {
            queue.add_after(node_id.to_string(), Duration::from_secs(5));
        }
        return Ok(());
    }

    tracing::info!(
        "reconciler: sending desired state to node {node_id}: {} connections, {} routes",
        desired_connections.len(),
        desired_routes.len(),
    );

    let msg = ControlMessage {
        message_id: Uuid::new_v4().to_string(),
        payload: Some(Payload::ConfigCommand(ConfigurationCommand {
            connections_to_create: desired_connections,
            routes_to_set: desired_routes,
            routes_to_delete: vec![],
            connections_to_delete: vec![],
            reconcile: true,
            connections_received: vec![],
        })),
    };

    let responses = cmd_handler
        .send_and_wait(node_id, msg, ResponseKind::ConfigCommandAck)
        .await?;

    let ack = match responses.into_iter().next().and_then(|r| r.payload) {
        Some(Payload::ConfigCommandAck(a)) => a,
        _ => {
            return Err(Error::UnexpectedResponse(format!(
                "received unexpected response from node {node_id}"
            )));
        }
    };

    let (enqueue_nodes, links_changed) =
        process_connection_acks(db, &ack, &links, &desired_link_ids, node_id).await?;
    if links_changed {
        needs_requeue = true;
    }

    // The link may have been restored (e.g. the gateway re-registered) after
    // the snapshot was taken. Only delete a record that is still soft-deleted,
    // atomically, so a restored record is not wiped; re-queue so the next push
    // re-creates the connection.
    for link in &deleted_links {
        if db.delete_link_if_deleted(link).await? {
            tracing::info!("reconciler: deleted link record for {}", link.link_id);
        } else {
            tracing::info!(
                "reconciler: link {} is not deleted any more, keeping record",
                link.link_id
            );
            needs_requeue = true;
        }
    }

    if process_route_acks(db, &ack, &included_routes, node_id).await? {
        needs_requeue = true;
    }

    for nid in &enqueue_nodes {
        if *nid != node_id {
            tracing::debug!("reconciler: enqueuing reconciliation for node {nid}");
            queue.add(nid.clone());
        }
    }

    if needs_requeue {
        queue.add_after(node_id.to_string(), Duration::from_secs(5));
    }

    Ok(())
}

// ── Build desired connections from links ───────────────────────────────────

fn build_desired_connections(
    links: &mut [crate::db::Link],
    node_id: &str,
) -> Result<(Vec<Connection>, HashSet<String>, Vec<crate::db::Link>)> {
    let mut desired_connections: Vec<Connection> = Vec::new();
    let mut desired_link_ids: HashSet<String> = HashSet::new();
    let mut deleted_links: Vec<crate::db::Link> = Vec::new();

    for link in links {
        if link.source_node_id != node_id {
            continue;
        }
        if link.status == LinkStatus::Deleted {
            deleted_links.push(link.clone());
            continue;
        }
        if link.link_id.is_empty() {
            continue;
        }
        desired_link_ids.insert(link.link_id.clone());
        let config = &mut link.conn_config_data;
        let config_data = serde_json::to_string(config)?;
        desired_connections.push(Connection {
            link_id: link.link_id.clone(),
            config_data,
        });
    }

    Ok((desired_connections, desired_link_ids, deleted_links))
}

// ── Build desired routes ───────────────────────────────────────────────────

async fn build_desired_routes<'a>(
    db: &SharedDb,
    routes: &'a [crate::db::Route],
    _node_id: &str,
    node_links: &[crate::db::Link],
) -> Result<(Vec<Route>, HashMap<SubKey, &'a crate::db::Route>, bool)> {
    let mut desired_routes: Vec<Route> = Vec::new();
    let mut included_routes: HashMap<SubKey, &crate::db::Route> = HashMap::new();
    let mut needs_requeue = false;

    for route in routes {
        if route.status == RouteStatus::Deleted {
            continue;
        }

        let link_id = match route.link_id.as_deref() {
            Some(id) => id,
            None => {
                // No link_id yet — find a link from this node to the dest node's domain.
                let found_link = node_links.iter().find(|l| {
                    l.source_node_id == route.source_node_id
                        && l.status != LinkStatus::Deleted
                        && l.dest_domain == route.dest_domain
                });
                // Also check reverse direction (link where dest claimed by source's domain).
                let found_link = found_link.or_else(|| {
                    node_links.iter().find(|l| {
                        l.dest_node_id == route.source_node_id
                            && l.status != LinkStatus::Deleted
                            && l.source_domain == route.dest_domain
                    })
                });
                match found_link {
                    Some(l) if l.status == LinkStatus::Applied && !l.dest_node_id.is_empty() => {
                        if let Err(e) = db.update_route_link_id(&route.id, &l.link_id).await {
                            tracing::warn!(
                                "reconciler: failed to update route {} link_id: {e}",
                                route.id
                            );
                        }
                        needs_requeue = true;
                    }
                    _ => {
                        // No link available yet — defer until the link is established.
                        tracing::debug!(
                            "reconciler: no link yet for route {} ({}→{}), deferring",
                            route.id,
                            route.source_node_id,
                            route.dest_node_id
                        );
                    }
                }
                continue;
            }
        };

        // SPT routing sets link_id to the next-hop link (gateway → parent in SPT).
        // The link connects route.source_node_id to its tree parent, NOT to
        // route.dest_node_id (which is the final destination). Look up the link
        // among this node's pre-loaded links.
        let link_lookup = node_links
            .iter()
            .find(|l| l.link_id == link_id && l.status != LinkStatus::Deleted);
        if let Some(l) = link_lookup {
            if l.status == LinkStatus::Failed {
                let msg = if l.status_msg.is_empty() {
                    "link configuration failed"
                } else {
                    &l.status_msg
                };
                if let Err(e) = db.mark_route_failed(&route.id, msg).await {
                    tracing::warn!(
                        "reconciler: failed to mark route {} as failed: {e}",
                        route.id
                    );
                }
                continue;
            }
            // Only push routes over fully established links (Applied + claimed).
            if l.status != LinkStatus::Applied || l.dest_node_id.is_empty() {
                tracing::debug!(
                    "reconciler: deferring route {} — link {link_id} not yet established (status={:?})",
                    route.id,
                    l.status
                );
                needs_requeue = true;
                continue;
            }
        } else {
            tracing::warn!(
                "reconciler: skipping route {} — link {link_id} not found",
                route.id
            );
            continue;
        }

        let sub = Route {
            name: Some(
                ProtoName::from_strings([&route.component0, &route.component1, &route.component2])
                    .with_id(
                        route
                            .component_id
                            .as_deref()
                            .and_then(|s| NameId::try_from(s.to_string()).ok())
                            .map(|nid| -> u128 { nid.into() })
                            .unwrap_or(NameId::NULL_COMPONENT),
                    ),
            ),
            link_id: Some(link_id.to_string()),
            ..Default::default()
        };

        let key: SubKey = (
            route.component0.clone(),
            route.component1.clone(),
            route.component2.clone(),
            route.component_id.clone(),
            link_id.to_string(),
        );
        included_routes.insert(key, route);
        desired_routes.push(sub);
    }

    Ok((desired_routes, included_routes, needs_requeue))
}

// ── Process connection ACKs ────────────────────────────────────────────────

async fn process_connection_acks(
    db: &SharedDb,
    ack: &crate::api::proto::controller::proto::v1::ConfigurationCommandAck,
    links: &[crate::db::Link],
    desired_link_ids: &HashSet<String>,
    node_id: &str,
) -> Result<(HashSet<String>, bool)> {
    let enqueue_nodes: HashSet<String> = HashSet::new();
    let mut needs_requeue = false;

    let links_by_id: HashMap<&str, &crate::db::Link> = links
        .iter()
        .filter(|l| l.source_node_id == node_id && desired_link_ids.contains(&l.link_id))
        .map(|l| (l.link_id.as_str(), l))
        .collect();

    for conn_ack in &ack.connections_status {
        // Use the snapshot to verify this ACK is relevant.
        if !links_by_id.contains_key(conn_ack.link_id.as_str()) {
            continue;
        }

        // Re-read from DB to get the latest state (may have been claimed concurrently).
        let current_link = match db.get_link(&conn_ack.link_id, "", "").await? {
            Some(l) => l,
            None => continue,
        };

        if apply_connection_ack(db, current_link, conn_ack).await? {
            needs_requeue = true;
        }
    }

    Ok((enqueue_nodes, needs_requeue))
}

/// Record a connection ACK on `current_link`, the latest record read from the DB.
/// Returns true when the record changed under us (e.g. a concurrent re-claim
/// moved it to another key) and the node must be reconciled again.
async fn apply_connection_ack(
    db: &SharedDb,
    current_link: crate::db::Link,
    conn_ack: &crate::api::proto::controller::proto::v1::ConnectionAck,
) -> Result<bool> {
    let mut updated = current_link.clone();
    if conn_ack.success {
        if !current_link.dest_node_id.is_empty() {
            // Link already claimed — keep it Applied.
            updated.status = LinkStatus::Applied;
        } else {
            // Source confirmed the connection. Move to Connecting — the link
            // becomes Applied only when the destination claims it.
            updated.status = LinkStatus::Connecting;
        }
        updated.status_msg = String::new();
        tracing::info!(
            "reconciler: link {} ({}→dest_domain:{}) status={:?}",
            current_link.link_id,
            current_link.source_node_id,
            current_link.dest_domain,
            updated.status
        );
    } else {
        updated.status = LinkStatus::Failed;
        updated.status_msg = conn_ack.error_msg.clone();
        tracing::warn!(
            "reconciler: link {} ({}→dest_domain:{}) failed: {}",
            current_link.link_id,
            current_link.source_node_id,
            current_link.dest_domain,
            conn_ack.error_msg
        );
    }
    match db.update_link(updated).await {
        Ok(()) => Ok(false),
        Err(Error::LinkNotFound { .. }) => {
            // The record was moved or removed between the read and the update
            // (e.g. re-claimed by another node of the domain).
            tracing::debug!(
                "reconciler: link {} changed while processing its ack, requeuing",
                current_link.link_id
            );
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

// ── Process route ACKs ─────────────────────────────────────────────────────

async fn process_route_acks(
    db: &SharedDb,
    ack: &crate::api::proto::controller::proto::v1::ConfigurationCommandAck,
    included_routes: &HashMap<SubKey, &crate::db::Route>,
    node_id: &str,
) -> Result<bool> {
    let mut needs_requeue = false;

    for route_ack in &ack.routes_status {
        let sub = match &route_ack.route {
            Some(s) => s,
            None => continue,
        };

        let link_id = sub.link_id.clone().unwrap_or_default();
        let proto_name = sub.name.as_ref().unwrap();
        let (c0, c1, c2) = proto_name.str_components();
        let comp_id = if proto_name.id() == NameId::NULL_COMPONENT {
            None
        } else {
            Some(proto_name.string_id())
        };

        let key: SubKey = (
            c0.to_string(),
            c1.to_string(),
            c2.to_string(),
            comp_id.clone(),
            link_id.clone(),
        );

        let route = match included_routes.get(&key) {
            Some(r) => (*r).clone(),
            None => {
                match db
                    .get_route_for_src_dest_name(
                        node_id,
                        &crate::db::RouteName {
                            component0: c0,
                            component1: c1,
                            component2: c2,
                            component_id: comp_id.as_deref(),
                        },
                        "",
                        Some(&link_id),
                    )
                    .await?
                {
                    Some(r) => r,
                    None => {
                        tracing::warn!("reconciler: no route found for route ack: {:?}", sub);
                        continue;
                    }
                }
            }
        };

        if route_ack.success {
            match db.mark_route_applied(&route.id).await {
                Ok(()) => {
                    tracing::debug!("reconciler: marked route {} as applied", route.id);
                }
                Err(Error::RouteNotFound { .. }) => {
                    // The route was removed or moved while the node applied it
                    // (e.g. a link re-claimed by another node).
                    tracing::debug!("reconciler: route {} no longer exists, requeuing", route.id);
                    needs_requeue = true;
                }
                Err(e) => return Err(e),
            }
        } else {
            let err_msg = route_ack.error_msg.clone();

            if route.link_id.is_some() && is_connection_not_found(&err_msg) {
                tracing::warn!(
                    "reconciler: connection not found for route {} (link {:?}) — requeuing",
                    route.id,
                    route.link_id
                );
                needs_requeue = true;
                continue;
            }

            match db.mark_route_failed(&route.id, &err_msg).await {
                Ok(()) => {
                    tracing::error!("reconciler: marked route {} as failed: {err_msg}", route.id);
                }
                Err(Error::RouteNotFound { .. }) => {
                    // Same as the success case: the route went away meanwhile.
                    tracing::debug!(
                        "reconciler: failed route {} no longer exists, requeuing",
                        route.id
                    );
                    needs_requeue = true;
                }
                Err(e) => return Err(e),
            }
        }
    }

    Ok(needs_requeue)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use slim_config::client::ServerConnectionConfig;

    use super::*;
    use crate::api::proto::controller::proto::v1::ConfigurationCommandAck;
    use crate::db::Link;
    use crate::db::inmemory::InMemoryDb;

    fn link(status: LinkStatus) -> Link {
        Link {
            link_id: "link-ab".to_string(),
            source_node_id: "node-a".to_string(),
            source_domain: "domain-a".to_string(),
            dest_node_id: "node-b".to_string(),
            dest_domain: "domain-b".to_string(),
            dest_endpoint: "127.0.0.1:1000".to_string(),
            conn_config_data: ServerConnectionConfig::default(),
            status,
            status_msg: String::new(),
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
            link_epoch: 0,
        }
    }

    /// Reconcile `node-a` whose link is soft-deleted. While the node processes
    /// the removal, the destination re-registers and the link is restored.
    /// Returns the DB and the queue after the reconciliation.
    async fn reconcile_with_restore_during_ack() -> (SharedDb, WorkQueue<String>) {
        let db = InMemoryDb::shared();
        db.add_link(link(LinkStatus::Deleted)).await.unwrap();

        let handler = DefaultNodeCommandHandler::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        handler.add_stream("node-a", tx).await;

        let node_db = db.clone();
        let node_handler = handler.clone();
        let fake_node = tokio::spawn(async move {
            let msg = rx.recv().await.unwrap().unwrap();
            // Re-registration restores the link after the reconciler's snapshot.
            let mut restored = link(LinkStatus::Pending);
            restored.last_updated = SystemTime::now();
            node_db.update_link(restored).await.unwrap();
            let ack = ControlMessage {
                message_id: Uuid::new_v4().to_string(),
                payload: Some(Payload::ConfigCommandAck(ConfigurationCommandAck {
                    original_message_id: msg.message_id,
                    connections_status: vec![],
                    routes_status: vec![],
                })),
            };
            node_handler.response_received("node-a", ack).await;
        });

        let queue = WorkQueue::new();
        handle_request(&db, &handler, &queue, "node-a")
            .await
            .unwrap();
        fake_node.await.unwrap();
        (db, queue)
    }

    /// A link restored while the removal was in flight must survive the
    /// reconciliation and be pushed again, instead of being hard-deleted
    /// and leaving the node with no upstream link.
    #[tokio::test]
    async fn link_restored_during_removal_is_kept_and_requeued() {
        let (db, queue) = reconcile_with_restore_during_ack().await;

        let links = db.get_links_for_node("node-a").await.unwrap();
        assert_eq!(links.len(), 1, "restored link must not be deleted");
        assert_eq!(links[0].status, LinkStatus::Pending);
        assert_eq!(queue.len(), 0, "retry is delayed, not immediate");
        tokio::time::timeout(Duration::from_secs(10), queue.pop())
            .await
            .expect("node must be re-queued")
            .expect("queue open");
    }

    /// A link that stays deleted is still hard-deleted after the ack.
    #[tokio::test]
    async fn link_still_deleted_is_removed() {
        let db = InMemoryDb::shared();
        db.add_link(link(LinkStatus::Deleted)).await.unwrap();
        let handler = DefaultNodeCommandHandler::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        handler.add_stream("node-a", tx).await;
        let node_handler = handler.clone();
        tokio::spawn(async move {
            let msg = rx.recv().await.unwrap().unwrap();
            let ack = ControlMessage {
                message_id: Uuid::new_v4().to_string(),
                payload: Some(Payload::ConfigCommandAck(ConfigurationCommandAck {
                    original_message_id: msg.message_id,
                    connections_status: vec![],
                    routes_status: vec![],
                })),
            };
            node_handler.response_received("node-a", ack).await;
        });

        let queue = WorkQueue::new();
        handle_request(&db, &handler, &queue, "node-a")
            .await
            .unwrap();
        assert!(db.get_links_for_node("node-a").await.unwrap().is_empty());
    }

    async fn sqlite_db() -> (tempfile::NamedTempFile, SharedDb) {
        let f = tempfile::NamedTempFile::new().unwrap();
        let db = crate::db::sqlite::SqliteDb::shared(f.path().to_str().unwrap())
            .await
            .unwrap();
        (f, db)
    }

    /// Process an ack (`success` or failure) for a route that is not in the DB
    /// any more and return whether the node is requeued.
    async fn ack_missing_route(db: &SharedDb, success: bool) -> Result<bool> {
        use crate::api::proto::controller::proto::v1::{Route as ProtoRoute, RouteAck};
        use crate::db::{Route, RouteStatus};

        let route = Route {
            id: "route-gone".to_string(),
            source_node_id: "node-a".to_string(),
            source_domain: String::new(),
            dest_node_id: "node-b".to_string(),
            dest_domain: String::new(),
            link_id: Some("link-ab".to_string()),
            component0: "org".to_string(),
            component1: "ns".to_string(),
            component2: "svc".to_string(),
            component_id: None,
            status: RouteStatus::Pending,
            status_msg: String::new(),
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
        };
        let key: SubKey = (
            "org".to_string(),
            "ns".to_string(),
            "svc".to_string(),
            None,
            "link-ab".to_string(),
        );
        let included: HashMap<SubKey, &Route> = HashMap::from([(key, &route)]);
        let ack = ConfigurationCommandAck {
            original_message_id: "m".to_string(),
            connections_status: vec![],
            routes_status: vec![RouteAck {
                route: Some(ProtoRoute {
                    name: Some(slim_datapath::api::ProtoName::from_strings([
                        "org", "ns", "svc",
                    ])),
                    link_id: Some("link-ab".to_string()),
                    direction: None,
                }),
                success,
                error_msg: if success {
                    String::new()
                } else {
                    "subscription rejected".to_string()
                },
            }],
        };

        process_route_acks(db, &ack, &included, "node-a").await
    }

    /// A route removed or moved while the node applied it (for example when its
    /// link was re-claimed by another node) is not an error: the node is just
    /// reconciled again.
    #[tokio::test]
    async fn ack_of_a_route_that_no_longer_exists_requeues_the_node() {
        let db = InMemoryDb::shared();
        assert!(ack_missing_route(&db, true).await.unwrap());
    }

    #[tokio::test]
    async fn failure_ack_of_a_route_that_no_longer_exists_requeues_the_node() {
        let db = InMemoryDb::shared();
        assert!(ack_missing_route(&db, false).await.unwrap());
    }

    #[tokio::test]
    async fn ack_of_a_route_that_no_longer_exists_requeues_the_node_sqlite() {
        let (_f, db) = sqlite_db().await;
        assert!(ack_missing_route(&db, true).await.unwrap());
    }

    #[tokio::test]
    async fn failure_ack_of_a_route_that_no_longer_exists_requeues_the_node_sqlite() {
        let (_f, db) = sqlite_db().await;
        assert!(ack_missing_route(&db, false).await.unwrap());
    }

    /// A connection ack whose link record is moved by a concurrent re-claim
    /// between the read and the update requeues the node instead of failing
    /// the whole reconciliation.
    async fn connection_ack_on_reclaimed_link(db: SharedDb) {
        use crate::api::proto::controller::proto::v1::ConnectionAck;

        db.add_link(link(LinkStatus::Connecting)).await.unwrap();
        // Read by the reconciler...
        let current = db
            .get_link("link-ab", "node-a", "node-b")
            .await
            .unwrap()
            .unwrap();
        // ...then another node of the domain re-claims the link.
        db.reclaim_link("link-ab", "domain-b", "node-b2", 0)
            .await
            .unwrap()
            .expect("link should be re-claimed");

        let conn_ack = ConnectionAck {
            link_id: "link-ab".to_string(),
            success: true,
            error_msg: String::new(),
        };
        let requeue = apply_connection_ack(&db, current, &conn_ack).await.unwrap();
        assert!(requeue);

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b2");
        assert_eq!(links[0].status, LinkStatus::Applied);
    }

    #[tokio::test]
    async fn connection_ack_on_reclaimed_link_requeues_the_node() {
        connection_ack_on_reclaimed_link(InMemoryDb::shared()).await;
    }

    #[tokio::test]
    async fn connection_ack_on_reclaimed_link_requeues_the_node_sqlite() {
        let (_f, db) = sqlite_db().await;
        connection_ack_on_reclaimed_link(db).await;
    }

    /// A connection ack on a link that did not change is recorded without a requeue.
    #[tokio::test]
    async fn connection_acks_on_a_current_link_do_not_requeue() {
        use crate::api::proto::controller::proto::v1::ConnectionAck;

        let db = InMemoryDb::shared();
        db.add_link(link(LinkStatus::Pending)).await.unwrap();
        let links = db.list_all_links().await.unwrap();
        let ack = ConfigurationCommandAck {
            original_message_id: "m".to_string(),
            connections_status: vec![ConnectionAck {
                link_id: "link-ab".to_string(),
                success: true,
                error_msg: String::new(),
            }],
            routes_status: vec![],
        };
        let desired = HashSet::from(["link-ab".to_string()]);
        let (_, requeue) = process_connection_acks(&db, &ack, &links, &desired, "node-a")
            .await
            .unwrap();
        assert!(!requeue);
        assert_eq!(
            db.list_all_links().await.unwrap()[0].status,
            LinkStatus::Applied
        );
    }
}
