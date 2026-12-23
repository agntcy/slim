// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Public API commands called by the northbound gRPC handlers.
//! These are the entry points that `slimctl` and other clients invoke.

use slim_datapath::api::NameId;
use uuid::Uuid;

use crate::api::proto::controller::proto::v1::{
    ConnectionListResponse, ControlMessage, Route as ProtoRoute, RouteListResponse,
    control_message::Payload,
};
use crate::db::RouteName;
use crate::error::{Error, Result};
use crate::node_transport::ResponseKind;
use crate::types::ProtoRouteExt;
use crate::types::validate_route_nodes;

use super::ALL_NODES_ID;

impl super::RouteService {
    pub async fn add_route(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
        route: &ProtoRoute,
    ) -> Result<String> {
        validate_route_nodes(source_node_id, dest_node_id)?;

        let Some(route_name) = route.name.as_ref() else {
            return Err(Error::InvalidInput("route name is required".to_string()));
        };

        // For wildcard routes, determine whether this is the first announcer
        // for this name (creates the full SPT) or a subsequent one (installs
        // downward path from root to new announcer).
        let existing_root = if source_node_id == ALL_NODES_ID {
            let (c0, c1, c2) = route_name.str_components();
            let comp_id = if route_name.id() == NameId::NULL_COMPONENT {
                None
            } else {
                Some(route_name.string_id())
            };
            self.0
                .db
                .get_destination_node_id_for_name(c0, c1, c2, comp_id.as_deref())
                .await
                .unwrap_or(None)
        } else {
            None
        };

        // Resolve domains for route record.
        let source_domain = if source_node_id == ALL_NODES_ID {
            ALL_NODES_ID.to_string()
        } else {
            self.0
                .db
                .get_node(source_node_id)
                .await
                .ok()
                .flatten()
                .and_then(|n| n.domain_name)
                .unwrap_or_default()
        };
        let dest_domain = self
            .0
            .db
            .get_node(dest_node_id)
            .await
            .ok()
            .flatten()
            .and_then(|n| n.domain_name)
            .unwrap_or_default();

        let db_route =
            route.to_db_route(source_node_id, &source_domain, dest_node_id, &dest_domain);
        let route_id = self.add_single_route(db_route).await?;

        if source_node_id == ALL_NODES_ID {
            let all_nodes = self.0.db.list_nodes().await?;
            let all_links = self.0.db.list_all_links().await?;
            let (c0, c1, c2) = route_name.str_components();
            let comp_id = if route_name.id() == NameId::NULL_COMPONENT {
                None
            } else {
                Some(route_name.string_id())
            };

            match existing_root {
                None => {
                    // First announcer: full SPT expansion (upward routes).
                    self.expand_route_via_spt(
                        dest_node_id,
                        c0,
                        c1,
                        c2,
                        comp_id.as_deref(),
                        &all_nodes,
                        &all_links,
                    )
                    .await;
                }
                Some(ref root_node_id) => {
                    // Subsequent announcer: install downward path from root
                    // to this new announcer.
                    self.install_downward_path(
                        root_node_id,
                        dest_node_id,
                        c0,
                        c1,
                        c2,
                        comp_id.as_deref(),
                        &all_nodes,
                        &all_links,
                    )
                    .await;
                }
            }
        }

        Ok(route_id)
    }

    pub async fn delete_route(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
        route: &ProtoRoute,
    ) -> Result<()> {
        if dest_node_id.is_empty() {
            return Err(Error::EmptyDestNodeId);
        }

        let Some(route_name) = route.name.as_ref() else {
            return Err(Error::InvalidInput("route name is required".to_string()));
        };

        let (c0, c1, c2) = route_name.str_components();
        let comp_id = if route_name.id() == NameId::NULL_COMPONENT {
            None
        } else {
            Some(route_name.string_id())
        };

        let name = RouteName {
            component0: c0,
            component1: c1,
            component2: c2,
            component_id: comp_id.as_deref(),
        };

        if source_node_id == ALL_NODES_ID {
            // Mark the wildcard route as deleted.
            let db_route = self
                .0
                .db
                .get_route_for_src_dest_name(source_node_id, &name, dest_node_id, None)
                .await?
                .ok_or(Error::InvalidInput("route not found".to_string()))?;
            self.delete_single_route(ALL_NODES_ID, &db_route.id, &db_route.to_string())
                .await?;

            // Also delete all per-node expansions.
            let per_node = self
                .0
                .db
                .get_routes_for_dest_node_id_and_name(dest_node_id, c0, c1, c2, comp_id.as_deref())
                .await?;
            for r in per_node {
                self.delete_single_route(&r.source_node_id, &r.id, &r.to_string())
                    .await?;
            }
            return Ok(());
        }

        let link_id = match route.link_id.as_deref().filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => {
                let src_domain = self
                    .0
                    .db
                    .get_node(source_node_id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|n| n.domain_name)
                    .unwrap_or_default();
                let dst_domain = self
                    .0
                    .db
                    .get_node(dest_node_id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|n| n.domain_name)
                    .unwrap_or_default();
                self.find_matching_link(source_node_id, &src_domain, dest_node_id, &dst_domain)
                    .await?
            }
        };

        let db_route = self
            .0
            .db
            .get_route_for_src_dest_name(source_node_id, &name, dest_node_id, Some(&link_id))
            .await?
            .ok_or(Error::InvalidInput("route not found".to_string()))?;

        self.delete_single_route(source_node_id, &db_route.id, &db_route.to_string())
            .await
    }

    pub async fn list_node_routes(&self, node_id: &str) -> Result<RouteListResponse> {
        let message_id = Uuid::new_v4().to_string();
        let msg = ControlMessage {
            message_id: message_id.clone(),
            payload: Some(Payload::RouteListRequest(
                crate::api::proto::controller::proto::v1::RouteListRequest {},
            )),
        };
        let chunks = self
            .0
            .cmd_handler
            .send_and_wait(node_id, msg, ResponseKind::RouteListResponse)
            .await?;
        let mut entries = Vec::new();
        for chunk in chunks {
            if let Some(Payload::RouteListResponse(r)) = chunk.payload {
                entries.extend(r.entries);
            }
        }
        Ok(RouteListResponse {
            original_message_id: message_id,
            entries,
            done: true,
        })
    }

    pub async fn list_connections(&self, node_id: &str) -> Result<ConnectionListResponse> {
        let message_id = Uuid::new_v4().to_string();
        let msg = ControlMessage {
            message_id: message_id.clone(),
            payload: Some(Payload::ConnectionListRequest(
                crate::api::proto::controller::proto::v1::ConnectionListRequest {},
            )),
        };
        let chunks = self
            .0
            .cmd_handler
            .send_and_wait(node_id, msg, ResponseKind::ConnectionListResponse)
            .await?;
        let mut entries = Vec::new();
        for chunk in chunks {
            if let Some(Payload::ConnectionListResponse(r)) = chunk.payload {
                entries.extend(r.entries);
            }
        }
        Ok(ConnectionListResponse {
            original_message_id: message_id,
            entries,
            done: true,
        })
    }

    /// Called when a node reports it received an incoming connection (after the
    /// data-plane link negotiation). Claims the unclaimed link for this node, or
    /// re-claims it from another node of the same destination domain.
    ///
    /// `link_epoch` is the epoch the source node set on the negotiation of the
    /// connection (0 = unknown, from a node that does not send one). It orders
    /// the reports of the link: a re-claim by a report older than the one that
    /// claimed the link is ignored, so a report delayed in transit from a node
    /// that held the link before cannot take it back from the node that holds
    /// the live connection now.
    pub async fn connection_received(&self, node_id: &str, link_id: &str, link_epoch: u64) {
        // Determine the node's domain.
        let node_domain = match self.0.db.get_node(node_id).await {
            Ok(Some(n)) => n.domain_name.unwrap_or_default(),
            Ok(None) => {
                tracing::warn!(
                    "connection_received: node {node_id} not found, ignoring claim for {link_id}"
                );
                return;
            }
            Err(e) => {
                tracing::error!("connection_received: failed to get node {node_id}: {e}");
                return;
            }
        };

        if node_domain.is_empty() {
            tracing::warn!(
                "connection_received: node {node_id} has no domain, cannot claim link {link_id}"
            );
            return;
        }

        // Serialize with node_registered of the nodes of the domain, which
        // replaces the link records of the registering node from a snapshot: a
        // claim or re-claim between its read and its write would leave two
        // live records of the link.
        let domain_lock = {
            let mut locks = self.0.domain_locks.lock().await;
            locks
                .entry(node_domain.clone())
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _domain_guard = domain_lock.lock().await;

        match self
            .0
            .db
            .claim_link(link_id, &node_domain, node_id, link_epoch)
            .await
        {
            Ok(Some(claimed)) => {
                tracing::info!(
                    "connection_received: node {node_id} claimed link {link_id} from {}",
                    claimed.source_node_id
                );
                // Re-expand wildcard routes now that a new link is fully established.
                self.reexpand_routes_for_link(&claimed.source_node_id, node_id)
                    .await;
            }
            Ok(None) => {
                // The node reconnected over a link it already claimed: mark the
                // link Applied (it may still be Pending) and restore its routes.
                let link = self
                    .0
                    .db
                    .list_all_links()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .find(|l| {
                        l.link_id == link_id
                            && l.dest_node_id == node_id
                            && l.status != crate::db::LinkStatus::Deleted
                    });
                match link {
                    Some(mut link) => {
                        // Keep the epoch of the newest report of the link, so
                        // that an older report from another node cannot take
                        // it.
                        if crate::db::link_epoch_to_db(link_epoch) > link.link_epoch
                            && let Err(e) = self
                                .0
                                .db
                                .raise_link_epoch(link_id, node_id, link_epoch)
                                .await
                        {
                            tracing::error!(
                                "connection_received: failed to raise the epoch of link {link_id} for {node_id}: {e}"
                            );
                            return;
                        }
                        if link.status != crate::db::LinkStatus::Applied {
                            link.status = crate::db::LinkStatus::Applied;
                            link.status_msg = String::new();
                            link.last_updated = std::time::SystemTime::now();
                            if let Err(e) = self.0.db.update_link(link.clone()).await {
                                tracing::error!(
                                    "connection_received: failed to mark link {link_id} Applied for {node_id}: {e}"
                                );
                                return;
                            }
                        }
                        tracing::info!(
                            "connection_received: link {link_id} already claimed by {node_id}; re-expanding routes after reconnect"
                        );
                        self.reexpand_routes_for_link(&link.source_node_id, node_id)
                            .await;
                    }
                    None => {
                        self.reclaim_link(node_id, &node_domain, link_id, link_epoch)
                            .await
                    }
                }
            }
            Err(e) => {
                tracing::error!(
                    "connection_received: failed to claim link {link_id} for {node_id}: {e}"
                );
            }
        }
    }

    /// Move a link claimed by another node of the same destination domain to
    /// `node_id`, which now holds the live connection (for example a restored
    /// link that landed on another replica). A link is served by one
    /// connection at a time: the report with the newest epoch wins, and with
    /// no epoch on either side, the latest report.
    async fn reclaim_link(&self, node_id: &str, node_domain: &str, link_id: &str, link_epoch: u64) {
        let previous = match self
            .0
            .db
            .reclaim_link(link_id, node_domain, node_id, link_epoch)
            .await
        {
            Ok(Some(previous)) => previous,
            Ok(None) => {
                tracing::debug!(
                    "connection_received: not re-claiming link {link_id} for {node_id} (epoch {link_epoch}): \
                     not found in domain {node_domain}, or held by a newer connection"
                );
                return;
            }
            Err(e) => {
                tracing::error!(
                    "connection_received: failed to re-claim link {link_id} for {node_id}: {e}"
                );
                return;
            }
        };
        let old_dest = previous.dest_node_id.as_str();
        tracing::info!(
            "connection_received: node {node_id} re-claimed link {link_id} from {old_dest} (source {}, epoch {} -> {link_epoch})",
            previous.source_node_id,
            previous.link_epoch
        );

        // Routes the old destination sends over this link (toward the source
        // side) are now served by node_id: move them, as reassign_gateway_links
        // does for an outgoing link, so the old replica stops using a
        // connection it no longer holds. This keeps the routes added through
        // the API, which the re-expansion below does not rebuild; for the
        // routes expanded from wildcards, it is idempotent.
        match self.0.db.get_routes_by_link_id(link_id).await {
            Ok(routes) => {
                for route in routes.iter().filter(|r| r.source_node_id == old_dest) {
                    self.move_route(route, node_id).await;
                }
            }
            Err(e) => {
                tracing::warn!("connection_received: failed to get routes for link {link_id}: {e}")
            }
        }
        self.0.queue.add(old_dest.to_string());

        self.reexpand_routes_for_link(&previous.source_node_id, node_id)
            .await;
    }

    /// Move `route` to `node_id`: drop it from its source node and add it on
    /// `node_id` as Pending, so the reconciler installs it there. A soft-deleted
    /// route stays deleted.
    async fn move_route(&self, route: &crate::db::Route, node_id: &str) {
        if let Err(e) = self.0.db.delete_route(&route.id).await {
            tracing::warn!(
                "connection_received: failed to delete route {} of {}: {e}",
                route.id,
                route.source_node_id
            );
            return;
        }
        if route.status == crate::db::RouteStatus::Deleted {
            return;
        }
        let mut moved = route.clone();
        moved.source_node_id = node_id.to_string();
        moved.status = crate::db::RouteStatus::Pending;
        moved.status_msg = String::new();
        moved.last_updated = std::time::SystemTime::now();
        moved.id = moved.compute_id();
        if let Err(e) = self.add_single_route(moved).await {
            tracing::warn!(
                "connection_received: failed to move route {} to {node_id}: {e}",
                route.id
            );
        }
    }

    /// Re-expand wildcard routes (idempotent) over a now-established link and
    /// enqueue both ends for reconciliation so per-node routes are pushed.
    async fn reexpand_routes_for_link(&self, source_node_id: &str, dest_node_id: &str) {
        let all_nodes = self.0.db.list_nodes().await.unwrap_or_else(|e| {
            tracing::error!("failed to list nodes for route expansion: {e}");
            vec![]
        });
        let all_links = self.0.db.list_all_links().await.unwrap_or_else(|e| {
            tracing::error!("failed to list links for route expansion: {e}");
            vec![]
        });
        self.expand_all_wildcard_routes(&all_nodes, &all_links)
            .await;
        self.0.queue.add(source_node_id.to_string());
        self.0.queue.add(dest_node_id.to_string());
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use slim_config::client::ServerConnectionConfig;
    use slim_datapath::api::ProtoName;

    use super::super::test_utils::{make_node, make_route_service};
    use super::*;
    use crate::db::LinkStatus;
    use crate::db::inmemory::InMemoryDb;

    /// A reconnecting node's report restores its routes, even before the ACK.
    #[tokio::test]
    async fn reconnect_report_before_the_ack_restores_routes() {
        let db = InMemoryDb::shared();
        db.save_node(make_node("node-a", Some("domain-a"), vec![]))
            .await
            .unwrap();
        db.save_node(make_node("node-b", Some("domain-b"), vec![]))
            .await
            .unwrap();
        let svc = make_route_service(db.clone());
        let all_nodes = db.list_nodes().await.unwrap();
        svc.rebuild_link_graph(&all_nodes).await;

        // Still claimed by node-b after its restart, but Pending.
        db.add_link(crate::db::Link {
            link_id: "link-ab".to_string(),
            source_node_id: "node-a".to_string(),
            source_domain: String::new(),
            dest_node_id: "node-b".to_string(),
            dest_domain: String::new(),
            dest_endpoint: "node-b:8080".to_string(),
            conn_config_data: ServerConnectionConfig::default(),
            status: LinkStatus::Pending,
            status_msg: String::new(),
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
            link_epoch: 0,
        })
        .await
        .unwrap();

        // No route over a Pending link yet.
        let route = ProtoRoute {
            name: Some(ProtoName::from_strings(["org", "ns", "svc"])),
            ..Default::default()
        };
        svc.add_route(ALL_NODES_ID, "node-a", &route).await.unwrap();
        assert!(db.get_routes_for_node("node-b").await.unwrap().is_empty());

        svc.connection_received("node-b", "link-ab", 0).await;

        let link = db.get_link("link-ab", "", "").await.unwrap().unwrap();
        assert_eq!(link.status, LinkStatus::Applied);
        assert!(
            !db.get_routes_for_node("node-b").await.unwrap().is_empty(),
            "node-b should get its route to node-a back"
        );
    }

    /// node-a's unclaimed link toward domain-b, with a route announced on
    /// node-a, claimed by node-b1. node-b2 is another node of domain-b and
    /// node-c is in domain-c.
    async fn claimed_by_b1() -> (crate::db::SharedDb, crate::route_service::RouteService) {
        claimed_by_b1_in(InMemoryDb::shared(), 0).await
    }

    /// Same as [`claimed_by_b1`], in `db`, claimed by a report with
    /// `link_epoch`.
    async fn claimed_by_b1_in(
        db: crate::db::SharedDb,
        link_epoch: u64,
    ) -> (crate::db::SharedDb, crate::route_service::RouteService) {
        for (id, domain) in [
            ("node-a", "domain-a"),
            ("node-b1", "domain-b"),
            ("node-b2", "domain-b"),
            ("node-c", "domain-c"),
        ] {
            db.save_node(make_node(id, Some(domain), vec![]))
                .await
                .unwrap();
        }
        let svc = make_route_service(db.clone());
        let all_nodes = db.list_nodes().await.unwrap();
        svc.rebuild_link_graph(&all_nodes).await;

        db.add_link(crate::db::Link {
            link_id: "link-ab".to_string(),
            source_node_id: "node-a".to_string(),
            source_domain: "domain-a".to_string(),
            dest_node_id: String::new(),
            dest_domain: "domain-b".to_string(),
            dest_endpoint: "gateway-b:8080".to_string(),
            conn_config_data: ServerConnectionConfig::default(),
            status: LinkStatus::Pending,
            status_msg: String::new(),
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
            link_epoch: 0,
        })
        .await
        .unwrap();
        let route = ProtoRoute {
            name: Some(ProtoName::from_strings(["org", "ns", "svc"])),
            ..Default::default()
        };
        svc.add_route(ALL_NODES_ID, "node-a", &route).await.unwrap();

        svc.connection_received("node-b1", "link-ab", link_epoch)
            .await;
        assert_eq!(
            link_ab_holder(&db).await,
            (
                "node-b1".to_string(),
                crate::db::link_epoch_to_db(link_epoch)
            )
        );
        assert!(!active_routes(&db, "node-b1").await.is_empty());
        (db, svc)
    }

    /// The holder of the only record of link-ab and its stored epoch.
    async fn link_ab_holder(db: &crate::db::SharedDb) -> (String, i64) {
        let links: Vec<_> = db
            .list_all_links()
            .await
            .unwrap()
            .into_iter()
            .filter(|l| l.link_id == "link-ab")
            .collect();
        assert_eq!(links.len(), 1, "the link must be moved, not duplicated");
        (links[0].dest_node_id.clone(), links[0].link_epoch)
    }

    /// A report from node-b1 sent while its connection was alive but delayed
    /// past node-b2's report of the restored connection does not move the
    /// link back to node-b1: nothing would correct it afterwards, and the
    /// routes on node-b1 would point at a connection it no longer holds.
    async fn assert_stale_report_does_not_move_the_link_back(db: crate::db::SharedDb) {
        let (db, svc) = claimed_by_b1_in(db, 100).await;

        // The source restored the link and it landed on node-b2.
        svc.connection_received("node-b2", "link-ab", 200).await;
        assert_eq!(link_ab_holder(&db).await, ("node-b2".to_string(), 200));
        let b2_routes = active_routes(&db, "node-b2").await;
        assert!(!b2_routes.is_empty());

        // node-b1's report of the old connection arrives late.
        svc.connection_received("node-b1", "link-ab", 100).await;

        assert_eq!(link_ab_holder(&db).await, ("node-b2".to_string(), 200));
        assert!(
            active_routes(&db, "node-b1").await.is_empty(),
            "no route may move back to node-b1"
        );
        let after: Vec<_> = active_routes(&db, "node-b2")
            .await
            .into_iter()
            .map(|r| r.id)
            .collect();
        for route in &b2_routes {
            assert!(after.contains(&route.id), "route {route} must stay");
        }
    }

    #[tokio::test]
    async fn stale_report_does_not_move_the_link_back() {
        assert_stale_report_does_not_move_the_link_back(InMemoryDb::shared()).await;
    }

    #[tokio::test]
    async fn stale_report_does_not_move_the_link_back_sqlite() {
        let f = tempfile::NamedTempFile::new().unwrap();
        let db = crate::db::sqlite::SqliteDb::shared(f.path().to_str().unwrap())
            .await
            .unwrap();
        assert_stale_report_does_not_move_the_link_back(db).await;
    }

    /// A report with an equal or a newer epoch re-claims the link.
    #[tokio::test]
    async fn equal_or_newer_report_reclaims_the_link() {
        let (db, svc) = claimed_by_b1_in(InMemoryDb::shared(), 100).await;

        svc.connection_received("node-b2", "link-ab", 100).await;
        assert_eq!(link_ab_holder(&db).await, ("node-b2".to_string(), 100));

        svc.connection_received("node-b1", "link-ab", 300).await;
        assert_eq!(link_ab_holder(&db).await, ("node-b1".to_string(), 300));
        assert!(!active_routes(&db, "node-b1").await.is_empty());
        assert!(active_routes(&db, "node-b2").await.is_empty());
    }

    /// A report without an epoch (from a node that does not send one)
    /// re-claims the link as before, even from a claim with an epoch.
    #[tokio::test]
    async fn report_without_epoch_reclaims_the_link() {
        let (db, svc) = claimed_by_b1_in(InMemoryDb::shared(), 100).await;

        svc.connection_received("node-b2", "link-ab", 0).await;

        assert_eq!(link_ab_holder(&db).await, ("node-b2".to_string(), 100));
        assert!(active_routes(&db, "node-b1").await.is_empty());
        assert!(!active_routes(&db, "node-b2").await.is_empty());
    }

    /// A restored connection that lands on the node that already holds the
    /// link raises the stored epoch, so that a delayed report of a connection
    /// in between, from another node, does not take the link.
    #[tokio::test]
    async fn newer_report_from_the_holder_raises_the_epoch() {
        let (db, svc) = claimed_by_b1_in(InMemoryDb::shared(), 100).await;

        svc.connection_received("node-b1", "link-ab", 300).await;
        assert_eq!(link_ab_holder(&db).await, ("node-b1".to_string(), 300));
        // An older report from the holder does not lower it.
        svc.connection_received("node-b1", "link-ab", 100).await;
        assert_eq!(link_ab_holder(&db).await, ("node-b1".to_string(), 300));

        svc.connection_received("node-b2", "link-ab", 200).await;
        assert_eq!(link_ab_holder(&db).await, ("node-b1".to_string(), 300));
        assert!(active_routes(&db, "node-b2").await.is_empty());
    }

    async fn active_routes(db: &crate::db::SharedDb, node_id: &str) -> Vec<crate::db::Route> {
        db.get_routes_for_node(node_id)
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.status != crate::db::RouteStatus::Deleted)
            .collect()
    }

    /// A link reported by another node of its destination domain moves to it.
    #[tokio::test]
    async fn report_from_another_node_of_the_domain_reclaims_the_link() {
        let (db, svc) = claimed_by_b1().await;

        svc.connection_received("node-b2", "link-ab", 0).await;

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1, "the link must be moved, not duplicated");
        assert_eq!(links[0].dest_node_id, "node-b2");
        assert_eq!(links[0].dest_endpoint, "gateway-b:8080");
        assert_eq!(links[0].status, LinkStatus::Applied);
        assert!(
            db.get_links_for_node("node-b1").await.unwrap().is_empty(),
            "node-b1 must no longer be indexed as the destination"
        );
        assert_eq!(db.get_links_for_node("node-b2").await.unwrap().len(), 1);

        // Routes over the link move from node-b1 to node-b2.
        assert!(active_routes(&db, "node-b1").await.is_empty());
        let b2_routes = active_routes(&db, "node-b2").await;
        assert!(!b2_routes.is_empty());
        assert!(
            b2_routes
                .iter()
                .all(|r| r.link_id.as_deref() == Some("link-ab"))
        );
    }

    /// A node of another domain cannot take the link.
    #[tokio::test]
    async fn report_from_another_domain_does_not_move_the_link() {
        let (db, svc) = claimed_by_b1().await;

        svc.connection_received("node-c", "link-ab", 0).await;

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b1");
        assert!(!active_routes(&db, "node-b1").await.is_empty());
        assert!(active_routes(&db, "node-c").await.is_empty());
    }

    /// The old destination disconnecting after the re-claim leaves the link,
    /// also when node-b2 is connected and node-b1 has another link, so that
    /// its departure moves that link to node-b2 (reassign_gateway_links).
    #[tokio::test]
    async fn old_destination_disconnecting_keeps_the_reclaimed_link() {
        let (db, svc) = claimed_by_b1().await;
        db.add_link(crate::db::Link {
            link_id: "link-bc".to_string(),
            source_node_id: "node-b1".to_string(),
            source_domain: "domain-b".to_string(),
            dest_node_id: "node-c".to_string(),
            dest_domain: "domain-c".to_string(),
            dest_endpoint: "gateway-c:8080".to_string(),
            conn_config_data: ServerConnectionConfig::default(),
            status: LinkStatus::Applied,
            status_msg: String::new(),
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
            link_epoch: 0,
        })
        .await
        .unwrap();
        svc.connection_received("node-b2", "link-ab", 0).await;
        let b2_routes = active_routes(&db, "node-b2").await;
        assert!(!b2_routes.is_empty());
        svc.0
            .cmd_handler
            .update_connection_status("node-b2", crate::node_transport::NodeStatus::Connected)
            .await;

        svc.node_disconnected("node-b1").await;

        let link_ab = db
            .list_all_links()
            .await
            .unwrap()
            .into_iter()
            .filter(|l| l.link_id == "link-ab")
            .collect::<Vec<_>>();
        assert_eq!(link_ab.len(), 1);
        assert_eq!(link_ab[0].dest_node_id, "node-b2");
        assert_eq!(link_ab[0].status, LinkStatus::Applied);
        // node-b1's own link moved to node-b2: reassign_gateway_links ran.
        let link_bc = db
            .get_links_for_node("node-b2")
            .await
            .unwrap()
            .into_iter()
            .find(|l| l.link_id == "link-bc")
            .expect("link-bc should be reassigned to node-b2");
        assert_eq!(link_bc.source_node_id, "node-b2");
        assert!(db.get_links_for_node("node-b1").await.unwrap().is_empty());
        for route in &b2_routes {
            assert!(
                active_routes(&db, "node-b2")
                    .await
                    .iter()
                    .any(|r| r.id == route.id),
                "route {route} over the re-claimed link must stay"
            );
        }
    }

    /// The link moves back to node-b1 when node-b1 reports it again.
    #[tokio::test]
    async fn link_moves_back_to_the_first_node() {
        let (db, svc) = claimed_by_b1().await;
        let b1_routes = active_routes(&db, "node-b1").await.len();
        svc.connection_received("node-b2", "link-ab", 0).await;

        svc.connection_received("node-b1", "link-ab", 0).await;

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b1");
        assert_eq!(links[0].status, LinkStatus::Applied);
        assert!(db.get_links_for_node("node-b2").await.unwrap().is_empty());
        assert_eq!(active_routes(&db, "node-b1").await.len(), b1_routes);
        assert!(active_routes(&db, "node-b2").await.is_empty());
    }

    fn explicit_route() -> ProtoRoute {
        ProtoRoute {
            name: Some(ProtoName::from_strings(["org", "ns", "explicit"])),
            ..Default::default()
        }
    }

    fn has_explicit_route(routes: &[crate::db::Route]) -> bool {
        routes.iter().any(|r| {
            r.component2 == "explicit"
                && r.dest_node_id == "node-a"
                && r.link_id.as_deref() == Some("link-ab")
        })
    }

    /// A route added through the API on the old destination over the link
    /// moves with the link, and back.
    #[tokio::test]
    async fn reclaim_moves_routes_added_through_the_api() {
        let (db, svc) = claimed_by_b1().await;
        svc.add_route("node-b1", "node-a", &explicit_route())
            .await
            .unwrap();
        assert!(has_explicit_route(&active_routes(&db, "node-b1").await));

        svc.connection_received("node-b2", "link-ab", 0).await;

        let b2_routes = active_routes(&db, "node-b2").await;
        assert!(has_explicit_route(&b2_routes));
        let moved = b2_routes
            .iter()
            .find(|r| r.component2 == "explicit")
            .unwrap();
        assert_eq!(moved.status, crate::db::RouteStatus::Pending);
        assert_eq!(moved.id, moved.compute_id());
        assert!(!has_explicit_route(&active_routes(&db, "node-b1").await));
        assert!(db.get_route_by_id(&moved.id).await.unwrap().is_some());

        svc.connection_received("node-b1", "link-ab", 0).await;
        assert!(has_explicit_route(&active_routes(&db, "node-b1").await));
        assert!(active_routes(&db, "node-b2").await.is_empty());
    }

    /// A route of the old destination the API deleted (soft-deleted, waiting
    /// for the reconciler) is not resurrected on the new node.
    #[tokio::test]
    async fn reclaim_does_not_move_deleted_routes() {
        let (db, svc) = claimed_by_b1().await;
        svc.add_route("node-b1", "node-a", &explicit_route())
            .await
            .unwrap();
        svc.delete_route("node-b1", "node-a", &explicit_route())
            .await
            .unwrap();

        svc.connection_received("node-b2", "link-ab", 0).await;

        assert!(!has_explicit_route(
            &db.get_routes_for_node("node-b2").await.unwrap()
        ));
        assert!(!has_explicit_route(
            &db.get_routes_for_node("node-b1").await.unwrap()
        ));
    }

    /// connection_received waits for the domain lock, which node_registered
    /// of a node of the domain holds while it replaces the node's link records
    /// from a snapshot.
    #[tokio::test]
    async fn reclaim_waits_for_the_domain_lock() {
        let (db, svc) = claimed_by_b1().await;
        let domain_lock = svc
            .0
            .domain_locks
            .lock()
            .await
            .entry("domain-b".to_string())
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let guard = domain_lock.lock().await;

        let task = tokio::spawn({
            let svc = svc.clone();
            async move { svc.connection_received("node-b2", "link-ab", 0).await }
        });
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!task.is_finished());
        let links = db.list_all_links().await.unwrap();
        assert_eq!(
            links[0].dest_node_id, "node-b1",
            "must not move under the lock"
        );

        drop(guard);
        task.await.unwrap();
        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b2");
    }

    /// node-b1 registering after node-b2 re-claimed the link does not bring
    /// back a record of the link for node-b1.
    #[tokio::test]
    async fn registration_of_the_old_destination_after_the_reclaim_keeps_one_record() {
        let (db, svc) = claimed_by_b1().await;
        svc.connection_received("node-b2", "link-ab", 0).await;

        svc.node_registered("node-b1", "domain-b", true, vec![], vec![])
            .await;

        let links = db
            .list_all_links()
            .await
            .unwrap()
            .into_iter()
            .filter(|l| l.link_id == "link-ab" && l.status != LinkStatus::Deleted)
            .collect::<Vec<_>>();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b2");
    }

    /// A repeated report from the current destination changes nothing.
    #[tokio::test]
    async fn repeated_report_from_the_destination_keeps_the_link() {
        let (db, svc) = claimed_by_b1().await;
        let before = active_routes(&db, "node-b1").await.len();

        svc.connection_received("node-b1", "link-ab", 0).await;

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b1");
        assert_eq!(links[0].status, LinkStatus::Applied);
        assert_eq!(active_routes(&db, "node-b1").await.len(), before);
    }
}
