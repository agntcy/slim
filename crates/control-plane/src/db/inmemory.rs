// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use parking_lot::RwLock;
use uuid::Uuid;

use async_trait::async_trait;

use super::model::{
    ALL_NODES_ID, Link, LinkStatus, Node, Route, RouteName, RouteStatus, TopologySegment,
    TopologySegmentLink, has_connection_details_changed, link_epoch_to_db,
};
use super::{DataAccess, SharedDb};
use crate::error::{Error, Result};

// ── Route store ────────────────────────────────────────────────────────────────

struct RouteStore {
    /// Primary map: route id → Route.
    primary: HashMap<String, Route>,
    /// Secondary index: source_node_id → set of route IDs.
    by_src: HashMap<String, HashSet<String>>,
    /// Secondary index: dest_node_id → set of route IDs.
    by_dest: HashMap<String, HashSet<String>>,
    /// Secondary index: link_id → set of route IDs (only for non-empty link_ids).
    by_link: HashMap<String, HashSet<String>>,
}

impl RouteStore {
    fn new() -> Self {
        Self {
            primary: HashMap::new(),
            by_src: HashMap::new(),
            by_dest: HashMap::new(),
            by_link: HashMap::new(),
        }
    }

    fn index_add(&mut self, route: &Route) {
        self.by_src
            .entry(route.source_node_id.clone())
            .or_default()
            .insert(route.id.clone());
        self.by_dest
            .entry(route.dest_node_id.clone())
            .or_default()
            .insert(route.id.clone());
        if let Some(ref lid) = route.link_id {
            self.by_link
                .entry(lid.clone())
                .or_default()
                .insert(route.id.clone());
        }
    }

    fn index_remove(&mut self, route: &Route) {
        if let Some(set) = self.by_src.get_mut(&route.source_node_id) {
            set.remove(&route.id);
            if set.is_empty() {
                self.by_src.remove(&route.source_node_id);
            }
        }
        if let Some(set) = self.by_dest.get_mut(&route.dest_node_id) {
            set.remove(&route.id);
            if set.is_empty() {
                self.by_dest.remove(&route.dest_node_id);
            }
        }
        if let Some(ref lid) = route.link_id
            && let Some(set) = self.by_link.get_mut(lid)
        {
            set.remove(&route.id);
            if set.is_empty() {
                self.by_link.remove(lid);
            }
        }
    }
}

// ── Link store ─────────────────────────────────────────────────────────────────

struct LinkStore {
    /// Primary map: Link::storage_key() → Link.
    primary: HashMap<String, Link>,
    /// Secondary index: source_node_id → set of storage keys.
    by_src: HashMap<String, HashSet<String>>,
    /// Secondary index: dest_node_id → set of storage keys.
    by_dest: HashMap<String, HashSet<String>>,
    /// Secondary index: link_id → set of storage keys.
    by_link_id: HashMap<String, HashSet<String>>,
}

impl LinkStore {
    fn new() -> Self {
        Self {
            primary: HashMap::new(),
            by_src: HashMap::new(),
            by_dest: HashMap::new(),
            by_link_id: HashMap::new(),
        }
    }

    fn index_add(&mut self, link: &Link) {
        let key = link.storage_key();
        self.by_src
            .entry(link.source_node_id.clone())
            .or_default()
            .insert(key.clone());
        self.by_dest
            .entry(link.dest_node_id.clone())
            .or_default()
            .insert(key.clone());
        self.by_link_id
            .entry(link.link_id.clone())
            .or_default()
            .insert(key);
    }

    fn index_remove(&mut self, link: &Link) {
        let key = link.storage_key();
        if let Some(set) = self.by_src.get_mut(&link.source_node_id) {
            set.remove(&key);
            if set.is_empty() {
                self.by_src.remove(&link.source_node_id);
            }
        }
        if let Some(set) = self.by_dest.get_mut(&link.dest_node_id) {
            set.remove(&key);
            if set.is_empty() {
                self.by_dest.remove(&link.dest_node_id);
            }
        }
        if let Some(set) = self.by_link_id.get_mut(&link.link_id) {
            set.remove(&key);
            if set.is_empty() {
                self.by_link_id.remove(&link.link_id);
            }
        }
    }
}

// ── InMemoryDb ─────────────────────────────────────────────────────────────────

pub struct InMemoryDb {
    nodes: RwLock<HashMap<String, Node>>,
    routes: RwLock<RouteStore>,
    links: RwLock<LinkStore>,
    topology_segments: RwLock<HashMap<String, TopologySegment>>,
    topology_segment_links: RwLock<Vec<TopologySegmentLink>>,
    registration_secrets: RwLock<HashMap<String, String>>,
}

impl InMemoryDb {
    pub fn new() -> Self {
        Self {
            nodes: RwLock::new(HashMap::new()),
            routes: RwLock::new(RouteStore::new()),
            links: RwLock::new(LinkStore::new()),
            topology_segments: RwLock::new(HashMap::new()),
            topology_segment_links: RwLock::new(Vec::new()),
            registration_secrets: RwLock::new(HashMap::new()),
        }
    }

    /// Set a route's status (and message) unless it has already been soft-deleted.
    fn set_route_status(&self, route_id: &str, status: RouteStatus, msg: &str) -> Result<()> {
        let mut store = self.routes.write();
        let route = store
            .primary
            .get_mut(route_id)
            .ok_or_else(|| Error::RouteNotFound {
                id: route_id.to_string(),
            })?;
        if route.status == RouteStatus::Deleted {
            return Ok(());
        }
        route.status = status;
        route.status_msg = msg.to_string();
        route.last_updated = SystemTime::now();
        Ok(())
    }

    /// Find a non-deleted link between two nodes (either direction) in the store.
    fn find_link_in_store(
        store: &LinkStore,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Option<Link> {
        let mut latest: Option<&Link> = None;
        // Forward: source_node_id → dest_node_id.
        for key in store.by_src.get(source_node_id).into_iter().flatten() {
            if let Some(link) = store.primary.get(key)
                && link.status != LinkStatus::Deleted
                && link.dest_node_id == dest_node_id
            {
                match latest {
                    None => latest = Some(link),
                    Some(prev) if link.last_updated > prev.last_updated => latest = Some(link),
                    _ => {}
                }
            }
        }
        // Reverse: dest_node_id → source_node_id.
        for key in store.by_src.get(dest_node_id).into_iter().flatten() {
            if let Some(link) = store.primary.get(key)
                && link.status != LinkStatus::Deleted
                && link.dest_node_id == source_node_id
            {
                match latest {
                    None => latest = Some(link),
                    Some(prev) if link.last_updated > prev.last_updated => latest = Some(link),
                    _ => {}
                }
            }
        }
        latest.cloned()
    }

    /// Find an unclaimed link (dest_node_id empty) from source to a given dest_domain.
    fn find_unclaimed_link_in_store(
        store: &LinkStore,
        source_node_id: &str,
        dest_domain: &str,
    ) -> Option<Link> {
        store
            .by_src
            .get(source_node_id)
            .into_iter()
            .flatten()
            .filter_map(|key| store.primary.get(key))
            .find(|link| {
                link.status != LinkStatus::Deleted
                    && link.dest_node_id.is_empty()
                    && link.dest_domain == dest_domain
            })
            .cloned()
    }

    pub fn shared() -> SharedDb {
        std::sync::Arc::new(Self::new())
    }
}

impl Default for InMemoryDb {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DataAccess for InMemoryDb {
    // ── Nodes ──────────────────────────────────────────────────────────────

    async fn list_nodes(&self) -> Result<Vec<Node>> {
        Ok(self.nodes.read().values().cloned().collect())
    }

    async fn get_node(&self, id: &str) -> Result<Option<Node>> {
        Ok(self.nodes.read().get(id).cloned())
    }

    async fn save_node(&self, mut node: Node) -> Result<(String, bool)> {
        let mut nodes = self.nodes.write();
        let conn_details_changed;
        if node.id.is_empty() {
            node.id = Uuid::new_v4().to_string();
            node.created_at = SystemTime::now();
            conn_details_changed = false;
        } else if let Some(existing) = nodes.get(&node.id) {
            conn_details_changed =
                has_connection_details_changed(&existing.conn_details, &node.conn_details);
            node.created_at = existing.created_at;
        } else {
            node.created_at = SystemTime::now();
            conn_details_changed = false;
        }
        node.last_updated = SystemTime::now();
        let id = node.id.clone();
        nodes.insert(id.clone(), node);
        Ok((id, conn_details_changed))
    }

    async fn delete_node(&self, id: &str) -> Result<()> {
        let mut nodes = self.nodes.write();
        if nodes.remove(id).is_none() {
            return Err(Error::NodeNotFound { id: id.to_string() });
        }
        Ok(())
    }

    // ── Routes ─────────────────────────────────────────────────────────────

    async fn add_route(&self, mut route: Route) -> Result<Route> {
        let route_id = route.compute_id();
        let mut store = self.routes.write();
        if store.primary.contains_key(&route_id) {
            return Err(Error::RouteAlreadyExists {
                id: route.to_string(),
            });
        }
        route.id = route_id.clone();
        route.created_at = SystemTime::now();
        route.last_updated = SystemTime::now();
        store.index_add(&route);
        store.primary.insert(route_id, route.clone());
        Ok(route)
    }

    async fn get_route_by_id(&self, route_id: &str) -> Result<Option<Route>> {
        Ok(self.routes.read().primary.get(route_id).cloned())
    }

    async fn get_routes_for_node(&self, node_id: &str) -> Result<Vec<Route>> {
        let store = self.routes.read();
        Ok(store
            .by_src
            .get(node_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| store.primary.get(id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn get_routes_for_dest_node_id(&self, node_id: &str) -> Result<Vec<Route>> {
        let store = self.routes.read();
        Ok(store
            .by_dest
            .get(node_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| store.primary.get(id))
                    .filter(|r| r.source_node_id != ALL_NODES_ID)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn get_routes_for_dest_node_id_and_name(
        &self,
        node_id: &str,
        component0: &str,
        component1: &str,
        component2: &str,
        component_id: Option<&str>,
    ) -> Result<Vec<Route>> {
        let store = self.routes.read();
        Ok(store
            .by_dest
            .get(node_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| store.primary.get(id))
                    .filter(|r| {
                        r.component0 == component0
                            && r.component1 == component1
                            && r.component2 == component2
                            && r.component_id.as_deref() == component_id
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn get_route_for_src_dest_name(
        &self,
        src_node_id: &str,
        name: &RouteName<'_>,
        dest_node_id: &str,
        link_id: Option<&str>,
    ) -> Result<Option<Route>> {
        let store = self.routes.read();
        Ok(store.by_src.get(src_node_id).and_then(|ids| {
            ids.iter()
                .filter_map(|id| store.primary.get(id))
                .find(|r| {
                    (dest_node_id.is_empty() || r.dest_node_id == dest_node_id)
                        && (link_id.is_none() || r.link_id.as_deref() == link_id)
                        && r.component0 == name.component0
                        && r.component1 == name.component1
                        && r.component2 == name.component2
                        && r.component_id.as_deref() == name.component_id
                })
                .cloned()
        }))
    }

    async fn filter_routes_by_src_dest(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Vec<Route>> {
        let store = self.routes.read();
        Ok(match (source_node_id.is_empty(), dest_node_id.is_empty()) {
            (true, true) => store.primary.values().cloned().collect(),
            (false, true) => store
                .by_src
                .get(source_node_id)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| store.primary.get(id))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            (true, false) => store
                .by_dest
                .get(dest_node_id)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| store.primary.get(id))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            (false, false) => {
                let src_ids = store.by_src.get(source_node_id);
                let dest_ids = store.by_dest.get(dest_node_id);
                match (src_ids, dest_ids) {
                    (Some(src_ids), Some(dest_ids)) => {
                        if src_ids.len() <= dest_ids.len() {
                            src_ids
                                .iter()
                                .filter_map(|id| store.primary.get(id))
                                .filter(|r| r.dest_node_id == dest_node_id)
                                .cloned()
                                .collect()
                        } else {
                            dest_ids
                                .iter()
                                .filter_map(|id| store.primary.get(id))
                                .filter(|r| r.source_node_id == source_node_id)
                                .cloned()
                                .collect()
                        }
                    }
                    _ => vec![],
                }
            }
        })
    }

    async fn get_destination_node_id_for_name(
        &self,
        component0: &str,
        component1: &str,
        component2: &str,
        component_id: Option<&str>,
    ) -> Result<Option<String>> {
        let store = self.routes.read();
        Ok(store.by_src.get(ALL_NODES_ID).and_then(|ids| {
            ids.iter()
                .filter_map(|id| store.primary.get(id))
                .filter(|r| {
                    r.status != RouteStatus::Deleted
                        && r.component0 == component0
                        && r.component1 == component1
                        && r.component2 == component2
                        && r.component_id.as_deref() == component_id
                })
                .min_by_key(|r| r.created_at)
                .map(|r| r.dest_node_id.clone())
        }))
    }

    async fn get_routes_by_link_id(&self, link_id: &str) -> Result<Vec<Route>> {
        let store = self.routes.read();
        Ok(store
            .by_link
            .get(link_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| store.primary.get(id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn delete_route(&self, route_id: &str) -> Result<()> {
        let mut store = self.routes.write();
        let route = store
            .primary
            .remove(route_id)
            .ok_or_else(|| Error::RouteNotFound {
                id: route_id.to_string(),
            })?;
        store.index_remove(&route);
        Ok(())
    }

    async fn mark_route_deleted(&self, route_id: &str) -> Result<()> {
        let mut store = self.routes.write();
        let route = store
            .primary
            .get_mut(route_id)
            .ok_or_else(|| Error::RouteNotFound {
                id: route_id.to_string(),
            })?;
        route.status = RouteStatus::Deleted;
        route.last_updated = SystemTime::now();
        Ok(())
    }

    async fn mark_route_applied(&self, route_id: &str) -> Result<()> {
        self.set_route_status(route_id, RouteStatus::Applied, "")
    }

    async fn mark_route_failed(&self, route_id: &str, msg: &str) -> Result<()> {
        self.set_route_status(route_id, RouteStatus::Failed, msg)
    }

    async fn update_route_link_id(&self, route_id: &str, link_id: &str) -> Result<()> {
        let mut store = self.routes.write();
        let route = store
            .primary
            .get(route_id)
            .ok_or_else(|| Error::RouteNotFound {
                id: route_id.to_string(),
            })?;
        let old_snapshot = route.clone();
        store.index_remove(&old_snapshot);
        let route = store.primary.get_mut(route_id).unwrap();
        route.link_id = Some(link_id.to_string());
        route.status = RouteStatus::Pending;
        route.last_updated = SystemTime::now();
        let updated = route.clone();
        store.index_add(&updated);
        Ok(())
    }

    // ── Links ──────────────────────────────────────────────────────────────

    async fn add_link(&self, mut link: Link) -> Result<Link> {
        if link.link_id.is_empty()
            || link.source_node_id.is_empty()
            || link.dest_endpoint.is_empty()
        {
            return Err(Error::LinkMissingFields);
        }
        let mut store = self.links.write();
        let key = link.storage_key();
        if !store.primary.contains_key(&key) {
            link.created_at = SystemTime::now();
            store.index_add(&link);
        }
        link.last_updated = SystemTime::now();
        store.primary.insert(key, link.clone());
        Ok(link)
    }

    async fn update_link(&self, mut link: Link) -> Result<()> {
        if link.link_id.is_empty()
            || link.source_node_id.is_empty()
            || link.dest_endpoint.is_empty()
        {
            return Err(Error::LinkMissingFields);
        }
        let mut store = self.links.write();
        let key = link.storage_key();
        if !store.primary.contains_key(&key) {
            return Err(Error::LinkNotFound {
                id: link.link_id.clone(),
            });
        }
        // The key fields (link_id, source, dest, endpoint) are immutable in an
        // update — only status/deleted/etc. change — so no index update needed.
        // The epoch is kept, as in SQLite (see DataAccess::update_link).
        link.link_epoch = store.primary[&key].link_epoch;
        link.last_updated = SystemTime::now();
        store.primary.insert(key, link);
        Ok(())
    }

    async fn delete_link(&self, link: &Link) -> Result<()> {
        let mut store = self.links.write();
        let key = link.storage_key();
        let removed = store
            .primary
            .remove(&key)
            .ok_or_else(|| Error::LinkNotFound {
                id: link.link_id.clone(),
            })?;
        store.index_remove(&removed);
        Ok(())
    }

    async fn delete_link_if_deleted(&self, link: &Link) -> Result<bool> {
        let mut store = self.links.write();
        let key = link.storage_key();
        if !store
            .primary
            .get(&key)
            .is_some_and(|stored| stored.status == LinkStatus::Deleted)
        {
            return Ok(false);
        }
        let removed = store.primary.remove(&key).unwrap();
        store.index_remove(&removed);
        Ok(true)
    }

    async fn get_link(
        &self,
        link_id: &str,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Option<Link>> {
        let store = self.links.read();
        let keys = match store.by_link_id.get(link_id) {
            Some(k) => k,
            None => return Ok(None),
        };
        let mut latest: Option<&Link> = None;
        for key in keys {
            if let Some(link) = store.primary.get(key) {
                if link.status == LinkStatus::Deleted {
                    continue;
                }
                if !source_node_id.is_empty() && !dest_node_id.is_empty() {
                    let direct =
                        link.source_node_id == source_node_id && link.dest_node_id == dest_node_id;
                    let reverse =
                        link.source_node_id == dest_node_id && link.dest_node_id == source_node_id;
                    if !direct && !reverse {
                        continue;
                    }
                }
                match latest {
                    None => latest = Some(link),
                    Some(prev) if link.last_updated > prev.last_updated => latest = Some(link),
                    _ => {}
                }
            }
        }
        Ok(latest.cloned())
    }

    async fn find_link_between_nodes(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Option<Link>> {
        let store = self.links.read();
        Ok(Self::find_link_in_store(
            &store,
            source_node_id,
            dest_node_id,
        ))
    }

    async fn find_link_between_domains(
        &self,
        domain_a: &str,
        domain_b: &str,
    ) -> Result<Option<Link>> {
        let store = self.links.read();
        Ok(store
            .primary
            .values()
            .find(|l| {
                l.status != LinkStatus::Deleted
                    && ((l.source_domain == domain_a && l.dest_domain == domain_b)
                        || (l.source_domain == domain_b && l.dest_domain == domain_a))
            })
            .cloned())
    }

    async fn find_or_create_link(&self, mut link: Link) -> Result<(Link, bool)> {
        if link.link_id.is_empty()
            || link.source_node_id.is_empty()
            || link.dest_endpoint.is_empty()
        {
            return Err(Error::LinkMissingFields);
        }
        let mut store = self.links.write();

        // Uniqueness depends on whether the link has a known destination node.
        // Unclaimed (dest_node_id empty): unique by (source_node_id, dest_domain)
        // Claimed (dest_node_id set): unique by node pair (bidirectional)
        let existing = if link.dest_node_id.is_empty() {
            Self::find_unclaimed_link_in_store(&store, &link.source_node_id, &link.dest_domain)
        } else {
            Self::find_link_in_store(&store, &link.source_node_id, &link.dest_node_id)
        };
        if let Some(existing) = existing {
            return Ok((existing, false));
        }

        // No existing link — insert.
        link.last_updated = SystemTime::now();
        let key = link.storage_key();
        if !store.primary.contains_key(&key) {
            store.index_add(&link);
        }
        store.primary.insert(key, link.clone());
        Ok((link, true))
    }

    async fn get_link_for_source_and_endpoint(
        &self,
        source_node_id: &str,
        dest_endpoint: &str,
    ) -> Result<Option<Link>> {
        let store = self.links.read();
        let keys = match store.by_src.get(source_node_id) {
            Some(k) => k,
            None => return Ok(None),
        };
        let mut latest: Option<&Link> = None;
        for key in keys {
            if let Some(link) = store.primary.get(key)
                && link.status != LinkStatus::Deleted
                && link.dest_endpoint == dest_endpoint
            {
                match latest {
                    None => latest = Some(link),
                    Some(prev) if link.last_updated > prev.last_updated => latest = Some(link),
                    _ => {}
                }
            }
        }
        Ok(latest.cloned())
    }

    async fn get_links_for_node(&self, node_id: &str) -> Result<Vec<Link>> {
        let store = self.links.read();
        let mut keys: HashSet<String> = HashSet::new();
        if let Some(src_keys) = store.by_src.get(node_id) {
            keys.extend(src_keys.iter().cloned());
        }
        if let Some(dst_keys) = store.by_dest.get(node_id) {
            keys.extend(dst_keys.iter().cloned());
        }
        Ok(keys
            .iter()
            .filter_map(|k| store.primary.get(k))
            .cloned()
            .collect())
    }

    async fn filter_links_by_src_dest(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Vec<Link>> {
        let store = self.links.read();
        Ok(match (source_node_id.is_empty(), dest_node_id.is_empty()) {
            (true, true) => store.primary.values().cloned().collect(),
            (false, true) => store
                .by_src
                .get(source_node_id)
                .map(|keys| {
                    keys.iter()
                        .filter_map(|k| store.primary.get(k))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            (true, false) => store
                .by_dest
                .get(dest_node_id)
                .map(|keys| {
                    keys.iter()
                        .filter_map(|k| store.primary.get(k))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            (false, false) => store
                .by_src
                .get(source_node_id)
                .map(|keys| {
                    keys.iter()
                        .filter_map(|k| store.primary.get(k))
                        .filter(|l| l.dest_node_id == dest_node_id)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    async fn list_all_links(&self) -> Result<Vec<Link>> {
        Ok(self.links.read().primary.values().cloned().collect())
    }

    async fn claim_link(
        &self,
        link_id: &str,
        dest_domain: &str,
        claimant_node_id: &str,
        link_epoch: u64,
    ) -> Result<Option<Link>> {
        let mut store = self.links.write();

        // Find an unclaimed link with matching link_id and dest_domain.
        let old_key = {
            let keys = match store.by_link_id.get(link_id) {
                Some(keys) => keys,
                None => return Ok(None),
            };
            let mut found = None;
            for key in keys {
                if let Some(link) = store.primary.get(key)
                    && link.dest_node_id.is_empty()
                    && link.dest_domain == dest_domain
                    && link.status != LinkStatus::Deleted
                {
                    found = Some(key.clone());
                    break;
                }
            }
            match found {
                Some(k) => k,
                None => return Ok(None),
            }
        };

        // Remove from indexes under old key.
        let mut link = store.primary.remove(&old_key).unwrap();
        if let Some(set) = store.by_src.get_mut(&link.source_node_id) {
            set.remove(&old_key);
        }
        // old dest_node_id is "" — remove from by_dest[""]
        if let Some(set) = store.by_dest.get_mut("") {
            set.remove(&old_key);
        }
        if let Some(set) = store.by_link_id.get_mut(link_id) {
            set.remove(&old_key);
        }

        // Update the link.
        link.dest_node_id = claimant_node_id.to_string();
        link.status = LinkStatus::Applied;
        link.link_epoch = link_epoch_to_db(link_epoch);
        link.last_updated = SystemTime::now();

        // Re-insert with new storage key.
        let new_key = link.storage_key();
        store
            .by_src
            .entry(link.source_node_id.clone())
            .or_default()
            .insert(new_key.clone());
        store
            .by_dest
            .entry(link.dest_node_id.clone())
            .or_default()
            .insert(new_key.clone());
        store
            .by_link_id
            .entry(link.link_id.clone())
            .or_default()
            .insert(new_key.clone());
        store.primary.insert(new_key, link.clone());

        Ok(Some(link))
    }

    async fn reclaim_link(
        &self,
        link_id: &str,
        dest_domain: &str,
        claimant_node_id: &str,
        link_epoch: u64,
    ) -> Result<Option<Link>> {
        let mut store = self.links.write();
        let link_epoch = link_epoch_to_db(link_epoch);

        // Find a link claimed by another node of the same destination domain
        // by a report that is not newer than this one.
        let old_key = store.by_link_id.get(link_id).and_then(|keys| {
            keys.iter()
                .filter_map(|key| store.primary.get(key).map(|link| (key, link)))
                .filter(|(_, link)| {
                    !link.dest_node_id.is_empty()
                        && link.dest_node_id != claimant_node_id
                        && link.dest_domain == dest_domain
                        && link.status != LinkStatus::Deleted
                        && (link_epoch == 0 || link.link_epoch <= link_epoch)
                })
                .max_by_key(|(_, link)| link.last_updated)
                .map(|(key, _)| key.clone())
        });
        let Some(old_key) = old_key else {
            return Ok(None);
        };

        let mut link = store.primary[&old_key].clone();
        link.dest_node_id = claimant_node_id.to_string();
        link.status = LinkStatus::Applied;
        link.status_msg = String::new();
        link.link_epoch = link.link_epoch.max(link_epoch);
        link.last_updated = SystemTime::now();

        // A soft-deleted record from an earlier claim by this node may hold the
        // new key; the moved link replaces it. A live one is a conflict, as the
        // primary key is in SQLite: leave the store unchanged.
        let new_key = link.storage_key();
        match store.primary.get(&new_key) {
            Some(existing) if existing.status != LinkStatus::Deleted => {
                return Err(Error::DbError {
                    context: "reclaim_link",
                    msg: format!("a live link record already has the key {new_key}"),
                });
            }
            Some(_) => {
                let stale = store.primary.remove(&new_key).unwrap();
                store.index_remove(&stale);
            }
            None => {}
        }

        let previous = store.primary.remove(&old_key).unwrap();
        store.index_remove(&previous);
        store.index_add(&link);
        store.primary.insert(new_key, link);

        Ok(Some(previous))
    }

    async fn raise_link_epoch(
        &self,
        link_id: &str,
        dest_node_id: &str,
        link_epoch: u64,
    ) -> Result<()> {
        let link_epoch = link_epoch_to_db(link_epoch);
        let mut store = self.links.write();
        let keys: Vec<String> = store
            .by_link_id
            .get(link_id)
            .map(|keys| keys.iter().cloned().collect())
            .unwrap_or_default();
        for key in keys {
            if let Some(link) = store.primary.get_mut(&key)
                && link.dest_node_id == dest_node_id
                && link.status != LinkStatus::Deleted
                && link.link_epoch < link_epoch
            {
                link.link_epoch = link_epoch;
            }
        }
        Ok(())
    }

    // ── Topology (API-managed mode) ───────────────────────────────────────

    async fn create_segment(&self, name: &str) -> Result<TopologySegment> {
        let mut segments = self.topology_segments.write();
        if let Some(existing) = segments.values().find(|s| s.name == name) {
            return Ok(existing.clone());
        }

        let segment = TopologySegment {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            created_at: SystemTime::now(),
        };
        segments.insert(segment.id.clone(), segment.clone());
        Ok(segment)
    }

    async fn delete_segment(&self, id: &str) -> Result<()> {
        self.topology_segments.write().remove(id);
        self.topology_segment_links
            .write()
            .retain(|link| link.segment_id != id);
        Ok(())
    }

    async fn get_segment_by_name(&self, name: &str) -> Result<Option<TopologySegment>> {
        Ok(self
            .topology_segments
            .read()
            .values()
            .find(|segment| segment.name == name)
            .cloned())
    }

    async fn list_topology_segments(&self) -> Result<Vec<TopologySegment>> {
        Ok(self.topology_segments.read().values().cloned().collect())
    }

    async fn add_link_to_segment(
        &self,
        segment_id: &str,
        source_domain: &str,
        dest_domain: &str,
    ) -> Result<()> {
        let mut links = self.topology_segment_links.write();
        if !links.iter().any(|link| {
            link.segment_id == segment_id
                && link.source_domain == source_domain
                && link.dest_domain == dest_domain
        }) {
            links.push(TopologySegmentLink {
                segment_id: segment_id.to_string(),
                source_domain: source_domain.to_string(),
                dest_domain: dest_domain.to_string(),
            });
        }
        Ok(())
    }

    async fn delete_link_from_segment(
        &self,
        segment_id: &str,
        source_domain: &str,
        dest_domain: &str,
    ) -> Result<()> {
        self.topology_segment_links.write().retain(|link| {
            !(link.segment_id == segment_id
                && ((link.source_domain == source_domain && link.dest_domain == dest_domain)
                    || (link.source_domain == dest_domain && link.dest_domain == source_domain)))
        });
        Ok(())
    }

    async fn get_links_for_segment(&self, segment_id: &str) -> Result<Vec<(String, String)>> {
        Ok(self
            .topology_segment_links
            .read()
            .iter()
            .filter(|link| link.segment_id == segment_id)
            .map(|link| (link.source_domain.clone(), link.dest_domain.clone()))
            .collect())
    }

    async fn clear_runtime_state(&self) -> Result<()> {
        self.nodes.write().clear();
        *self.routes.write() = RouteStore::new();
        *self.links.write() = LinkStore::new();
        Ok(())
    }

    async fn clear_all_state(&self) -> Result<()> {
        self.clear_runtime_state().await?;
        self.topology_segment_links.write().clear();
        self.topology_segments.write().clear();
        self.registration_secrets.write().clear();
        Ok(())
    }

    // ── Registration Secrets ───────────────────────────────────────────────

    async fn list_registration_secret_domains(&self) -> Result<Vec<String>> {
        Ok(self.registration_secrets.read().keys().cloned().collect())
    }

    async fn get_registration_secret(&self, domain_name: &str) -> Result<Option<String>> {
        Ok(self.registration_secrets.read().get(domain_name).cloned())
    }

    async fn upsert_registration_secret(&self, domain_name: &str, secret: &str) -> Result<()> {
        self.registration_secrets
            .write()
            .insert(domain_name.to_string(), secret.to_string());
        Ok(())
    }

    async fn delete_registration_secret(&self, domain_name: &str) -> Result<()> {
        self.registration_secrets.write().remove(domain_name);
        Ok(())
    }

    async fn delete_all_registration_secrets(&self) -> Result<()> {
        self.registration_secrets.write().clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{ConnectionDetails, LinkStatus, RouteName, RouteStatus};
    use std::time::SystemTime;

    fn db() -> InMemoryDb {
        InMemoryDb::new()
    }

    fn make_node(id: &str, domain: Option<&str>) -> Node {
        Node {
            id: id.to_string(),
            domain_name: domain.map(|s| s.to_string()),
            conn_details: vec![ConnectionDetails {
                endpoint: format!("{id}:8080"),
                ..Default::default()
            }],
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
        }
    }

    fn make_route(src: &str, dst: &str, link: &str) -> Route {
        Route {
            id: String::new(),
            source_node_id: src.to_string(),
            source_domain: String::new(),
            dest_node_id: dst.to_string(),
            dest_domain: String::new(),
            link_id: Some(link.to_string()),
            component0: "org".to_string(),
            component1: "ns".to_string(),
            component2: "svc".to_string(),
            component_id: Some("00000000-0000-0000-0000-000000000001".to_string()),
            status: RouteStatus::Pending,
            status_msg: String::new(),
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
        }
    }

    fn make_link(src: &str, dst: &str, ep: &str, lid: &str) -> Link {
        Link {
            link_id: lid.to_string(),
            source_node_id: src.to_string(),
            source_domain: String::new(),
            dest_node_id: dst.to_string(),
            dest_domain: String::new(),
            dest_endpoint: ep.to_string(),
            conn_config_data: slim_config::client::ServerConnectionConfig::default(),
            status: LinkStatus::Pending,
            status_msg: String::new(),
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
            link_epoch: 0,
        }
    }

    // ── Node CRUD ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn save_and_get_node() {
        let db = db();
        let node = make_node("n1", Some("grp"));
        let (id, changed) = db.save_node(node).await.unwrap();
        assert_eq!(id, "n1");
        assert!(!changed);
        let got = db.get_node("n1").await.unwrap().unwrap();
        assert_eq!(got.id, "n1");
        assert_eq!(got.domain_name.as_deref(), Some("grp"));
    }

    #[tokio::test]
    async fn save_node_without_id_generates_uuid() {
        let db = db();
        let node = Node {
            id: String::new(),
            domain_name: None,
            conn_details: vec![],
            created_at: SystemTime::now(),
            last_updated: SystemTime::now(),
        };
        let (id, _) = db.save_node(node).await.unwrap();
        assert!(!id.is_empty());
    }

    #[tokio::test]
    async fn save_node_conn_details_changed() {
        let db = db();
        let node = make_node("n1", None);
        db.save_node(node).await.unwrap();
        // Update with different connection details.
        let mut updated = make_node("n1", None);
        updated.conn_details[0].endpoint = "n1:9999".to_string();
        let (_, changed) = db.save_node(updated).await.unwrap();
        assert!(changed);
    }

    #[tokio::test]
    async fn list_nodes_returns_all() {
        let db = db();
        db.save_node(make_node("n1", None)).await.unwrap();
        db.save_node(make_node("n2", None)).await.unwrap();
        let nodes = db.list_nodes().await.unwrap();
        assert_eq!(nodes.len(), 2);
    }

    #[tokio::test]
    async fn delete_node_removes_it() {
        let db = db();
        db.save_node(make_node("n1", None)).await.unwrap();
        db.delete_node("n1").await.unwrap();
        assert!(db.get_node("n1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_node_not_found_returns_error() {
        let db = db();
        assert!(db.delete_node("missing").await.is_err());
    }

    // ── Route CRUD ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn add_and_get_route() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        assert!(!r.id.is_empty());
        let got = db.get_route_by_id(&r.id).await.unwrap().unwrap();
        assert_eq!(got.source_node_id, "src");
    }

    #[tokio::test]
    async fn add_duplicate_route_returns_error() {
        let db = db();
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        assert!(db.add_route(make_route("src", "dst", "lnk")).await.is_err());
    }

    #[tokio::test]
    async fn get_routes_for_node_id() {
        let db = db();
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.add_route(make_route("other", "dst", "lnk2"))
            .await
            .unwrap();
        let routes = db.get_routes_for_node("src").await.unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].source_node_id, "src");
    }

    #[tokio::test]
    async fn get_routes_for_dest_node_id() {
        let db = db();
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        // Wildcard source should be excluded.
        let mut wildcard = make_route(ALL_NODES_ID, "dst", "lnk2");
        wildcard.component1 = "ns2".to_string();
        db.add_route(wildcard).await.unwrap();
        let routes = db.get_routes_for_dest_node_id("dst").await.unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].source_node_id, "src");
    }

    #[tokio::test]
    async fn get_routes_for_dest_node_id_and_name() {
        let db = db();
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        let found = db
            .get_routes_for_dest_node_id_and_name(
                "dst",
                "org",
                "ns",
                "svc",
                Some("00000000-0000-0000-0000-000000000001"),
            )
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        let not_found = db
            .get_routes_for_dest_node_id_and_name("dst", "org", "ns", "svc", None)
            .await
            .unwrap();
        assert!(not_found.is_empty());
    }

    #[tokio::test]
    async fn get_route_for_src_dest_name() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        let name = RouteName {
            component0: "org",
            component1: "ns",
            component2: "svc",
            component_id: Some("00000000-0000-0000-0000-000000000001"),
        };
        let found = db
            .get_route_for_src_dest_name("src", &name, "dst", Some("lnk"))
            .await
            .unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, r.id);
    }

    #[tokio::test]
    async fn get_route_for_src_dest_name_empty_filters() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        let name = RouteName {
            component0: "org",
            component1: "ns",
            component2: "svc",
            component_id: Some("00000000-0000-0000-0000-000000000001"),
        };
        let found = db
            .get_route_for_src_dest_name("src", &name, "", None)
            .await
            .unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, r.id);
    }

    #[tokio::test]
    async fn filter_routes_by_src_dest() {
        let db = db();
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        let all = db.filter_routes_by_src_dest("", "").await.unwrap();
        assert_eq!(all.len(), 1);
        let by_src = db.filter_routes_by_src_dest("src", "").await.unwrap();
        assert_eq!(by_src.len(), 1);
        let by_dest = db.filter_routes_by_src_dest("", "dst").await.unwrap();
        assert_eq!(by_dest.len(), 1);
        let mismatch = db.filter_routes_by_src_dest("other", "").await.unwrap();
        assert!(mismatch.is_empty());
    }

    #[tokio::test]
    async fn get_destination_node_id_for_name() {
        let db = db();
        let r = make_route(ALL_NODES_ID, "dst_node", "lnk");
        db.add_route(r).await.unwrap();
        let result = db
            .get_destination_node_id_for_name(
                "org",
                "ns",
                "svc",
                Some("00000000-0000-0000-0000-000000000001"),
            )
            .await
            .unwrap();
        assert_eq!(result.as_deref(), Some("dst_node"));
    }

    #[tokio::test]
    async fn get_routes_by_link_id() {
        let db = db();
        db.add_route(make_route("src", "dst", "link-abc"))
            .await
            .unwrap();
        let routes = db.get_routes_by_link_id("link-abc").await.unwrap();
        assert_eq!(routes.len(), 1);
        let none = db.get_routes_by_link_id("link-xyz").await.unwrap();
        assert!(none.is_empty());
    }

    #[tokio::test]
    async fn delete_route() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.delete_route(&r.id).await.unwrap();
        assert!(db.get_route_by_id(&r.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_route_not_found() {
        let db = db();
        assert!(db.delete_route("nonexistent").await.is_err());
    }

    #[tokio::test]
    async fn mark_route_deleted() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_deleted(&r.id).await.unwrap();
        assert_eq!(
            db.get_route_by_id(&r.id).await.unwrap().unwrap().status,
            RouteStatus::Deleted
        );
    }

    #[tokio::test]
    async fn mark_route_applied() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_applied(&r.id).await.unwrap();
        let got = db.get_route_by_id(&r.id).await.unwrap().unwrap();
        assert_eq!(got.status, RouteStatus::Applied);
        assert!(got.status_msg.is_empty());
    }

    #[tokio::test]
    async fn mark_route_failed() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_failed(&r.id, "oops").await.unwrap();
        let got = db.get_route_by_id(&r.id).await.unwrap().unwrap();
        assert_eq!(got.status, RouteStatus::Failed);
        assert_eq!(got.status_msg, "oops");
    }

    #[tokio::test]
    async fn mark_route_status_missing_route_is_not_found() {
        let db = db();
        assert!(matches!(
            db.mark_route_applied("nonexistent").await,
            Err(Error::RouteNotFound { .. })
        ));
        assert!(matches!(
            db.mark_route_failed("nonexistent", "oops").await,
            Err(Error::RouteNotFound { .. })
        ));
    }

    #[tokio::test]
    async fn mark_route_status_keeps_soft_deleted_route() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_deleted(&r.id).await.unwrap();
        db.mark_route_applied(&r.id).await.unwrap();
        db.mark_route_failed(&r.id, "oops").await.unwrap();
        let got = db.get_route_by_id(&r.id).await.unwrap().unwrap();
        assert_eq!(got.status, RouteStatus::Deleted);
        assert!(got.status_msg.is_empty());
    }

    // ── Link CRUD ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn add_and_get_link() {
        let db = db();
        let l = db
            .add_link(make_link("src", "dst", "ep:8080", "lid1"))
            .await
            .unwrap();
        assert_eq!(l.link_id, "lid1");
        let found = db.get_link("lid1", "src", "dst").await.unwrap();
        assert!(found.is_some());
    }

    #[tokio::test]
    async fn add_link_missing_fields_returns_error() {
        let db = db();
        let mut l = make_link("src", "dst", "ep:8080", "lid");
        l.source_node_id = String::new();
        assert!(db.add_link(l).await.is_err());
    }

    #[tokio::test]
    async fn add_link_empty_link_id_returns_error() {
        // Callers must supply a non-empty link_id; auto-generation is not permitted.
        let db = db();
        let l = make_link("src", "dst", "ep:8080", "");
        assert!(matches!(
            db.add_link(l).await,
            Err(Error::LinkMissingFields)
        ));
    }

    #[tokio::test]
    async fn update_link() {
        let db = db();
        db.add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        let mut updated = make_link("src", "dst", "ep:8080", "lid");
        updated.status = LinkStatus::Applied;
        db.update_link(updated).await.unwrap();
        let got = db.get_link("lid", "src", "dst").await.unwrap().unwrap();
        assert_eq!(got.status, LinkStatus::Applied);
    }

    #[tokio::test]
    async fn update_link_missing_fields_returns_error() {
        let db = db();
        let l = make_link("src", "dst", "ep:8080", "");
        assert!(db.update_link(l).await.is_err());
    }

    #[tokio::test]
    async fn delete_link() {
        let db = db();
        let l = db
            .add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        db.delete_link(&l).await.unwrap();
        assert!(db.get_link("lid", "src", "dst").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_link_not_found_returns_error() {
        let db = db();
        let l = make_link("src", "dst", "ep:8080", "lid");
        assert!(db.delete_link(&l).await.is_err());
    }

    #[tokio::test]
    async fn get_link_reverse_lookup() {
        let db = db();
        db.add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        // Should find link even when src/dst are swapped.
        let found = db.get_link("lid", "dst", "src").await.unwrap();
        assert!(found.is_some());
    }

    #[tokio::test]
    async fn get_link_ignores_deleted() {
        let db = db();
        let l = db
            .add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        let mut deleted = l.clone();
        deleted.status = LinkStatus::Deleted;
        db.update_link(deleted).await.unwrap();
        assert!(db.get_link("lid", "src", "dst").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn find_link_between_nodes() {
        let db = db();
        db.add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        assert!(
            db.find_link_between_nodes("src", "dst")
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.find_link_between_nodes("dst", "src")
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.find_link_between_nodes("a", "b")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn get_link_for_source_and_endpoint() {
        let db = db();
        db.add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        assert!(
            db.get_link_for_source_and_endpoint("src", "ep:8080")
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.get_link_for_source_and_endpoint("src", "other")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn get_links_for_node() {
        let db = db();
        db.add_link(make_link("src", "dst", "ep:8080", "lid1"))
            .await
            .unwrap();
        let l2 = make_link("other", "src", "ep:9090", "lid2");
        db.add_link(l2).await.unwrap();
        let links = db.get_links_for_node("src").await.unwrap();
        assert_eq!(links.len(), 2);
    }

    // ── Index consistency tests ────────────────────────────────────────────

    #[tokio::test]
    async fn delete_route_removes_from_index() {
        let db = db();
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.delete_route(&r.id).await.unwrap();
        // Index should no longer return this route.
        assert!(db.get_routes_for_node("src").await.unwrap().is_empty());
        assert!(
            db.get_routes_for_dest_node_id("dst")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(db.get_routes_by_link_id("lnk").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_link_removes_from_index() {
        let db = db();
        let l = db
            .add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        db.delete_link(&l).await.unwrap();
        assert!(db.get_links_for_node("src").await.unwrap().is_empty());
        assert!(db.get_links_for_node("dst").await.unwrap().is_empty());
        assert!(db.get_link("lid", "src", "dst").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn filter_routes_both_src_and_dest() {
        let db = db();
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        // Different dest, same src.
        let mut r2 = make_route("src", "other", "lnk2");
        r2.component1 = "ns2".to_string();
        db.add_route(r2).await.unwrap();

        let found = db.filter_routes_by_src_dest("src", "dst").await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].dest_node_id, "dst");
    }

    // ── Topology tests ────────────────────────────────────────────────────

    #[tokio::test]
    async fn create_and_list_segments() {
        let db = db();
        let seg = db.create_segment("seg-1").await.unwrap();
        assert_eq!(seg.name, "seg-1");
        assert!(!seg.id.is_empty());

        let segs = db.list_topology_segments().await.unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].name, "seg-1");
    }

    #[tokio::test]
    async fn get_segment_by_name() {
        let db = db();
        db.create_segment("alpha").await.unwrap();
        let found = db.get_segment_by_name("alpha").await.unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "alpha");

        let missing = db.get_segment_by_name("nope").await.unwrap();
        assert!(missing.is_none());
    }

    #[tokio::test]
    async fn delete_segment_cascades() {
        let db = db();
        let seg = db.create_segment("seg-1").await.unwrap();
        db.add_link_to_segment(&seg.id, "domain-a", "domain-b")
            .await
            .unwrap();

        db.delete_segment(&seg.id).await.unwrap();

        assert!(db.list_topology_segments().await.unwrap().is_empty());
        assert!(db.get_links_for_segment(&seg.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn add_and_delete_link_from_segment() {
        let db = db();
        let seg = db.create_segment("seg-1").await.unwrap();

        db.add_link_to_segment(&seg.id, "domain-a", "domain-b")
            .await
            .unwrap();
        db.add_link_to_segment(&seg.id, "domain-b", "domain-c")
            .await
            .unwrap();

        let links = db.get_links_for_segment(&seg.id).await.unwrap();
        assert_eq!(links.len(), 2);

        db.delete_link_from_segment(&seg.id, "domain-a", "domain-b")
            .await
            .unwrap();
        let links = db.get_links_for_segment(&seg.id).await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0], ("domain-b".to_string(), "domain-c".to_string()));
    }

    #[tokio::test]
    async fn clear_all_state_wipes_everything() {
        let db = db();
        let seg1 = db.create_segment("seg-1").await.unwrap();
        let seg2 = db.create_segment("seg-2").await.unwrap();
        db.add_link_to_segment(&seg2.id, "domain-x", "domain-y")
            .await
            .unwrap();

        // Add a physical link and route so we can verify they are cleared too.
        let link = make_link("node-a", "node-b", "http://127.0.0.1:9000", "link-1");
        db.add_link(link).await.unwrap();
        assert_eq!(db.list_all_links().await.unwrap().len(), 1);

        db.clear_all_state().await.unwrap();

        assert!(db.list_topology_segments().await.unwrap().is_empty());
        assert!(db.get_links_for_segment(&seg1.id).await.unwrap().is_empty());
        assert!(db.get_links_for_segment(&seg2.id).await.unwrap().is_empty());
        assert!(db.list_all_links().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn clear_runtime_state_keeps_topology() {
        let db = db();
        let seg = db.create_segment("seg-1").await.unwrap();
        db.add_link_to_segment(&seg.id, "domain-a", "domain-b")
            .await
            .unwrap();

        let link = make_link("node-a", "node-b", "http://127.0.0.1:9000", "link-1");
        db.add_link(link).await.unwrap();

        db.clear_runtime_state().await.unwrap();

        // Runtime state cleared
        assert!(db.list_all_links().await.unwrap().is_empty());
        // Topology config preserved
        assert_eq!(db.list_topology_segments().await.unwrap().len(), 1);
        assert_eq!(db.get_links_for_segment(&seg.id).await.unwrap().len(), 1);
    }

    // ── link_epoch ─────────────────────────────────────────────────────────

    /// The holder and the stored epoch of the only link.
    async fn link_holder(db: &InMemoryDb) -> (String, i64) {
        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        (links[0].dest_node_id.clone(), links[0].link_epoch)
    }

    #[tokio::test]
    async fn link_epoch_orders_the_claims() {
        let db = db();
        db.add_link(claimed_link("", LinkStatus::Pending))
            .await
            .unwrap();

        // The claim stores the epoch of its report.
        let claimed = db
            .claim_link("link-ab", "domain-b", "node-b1", 100)
            .await
            .unwrap()
            .expect("link should be claimed");
        assert_eq!(claimed.link_epoch, 100);
        assert_eq!(link_holder(&db).await, ("node-b1".to_string(), 100));

        // An older report does not move the link.
        assert!(
            db.reclaim_link("link-ab", "domain-b", "node-b2", 99)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(link_holder(&db).await, ("node-b1".to_string(), 100));

        // An equal or newer one does, and the stored epoch follows it.
        db.reclaim_link("link-ab", "domain-b", "node-b2", 100)
            .await
            .unwrap()
            .expect("an equal epoch re-claims");
        assert_eq!(link_holder(&db).await, ("node-b2".to_string(), 100));
        db.reclaim_link("link-ab", "domain-b", "node-b1", 200)
            .await
            .unwrap()
            .expect("a newer epoch re-claims");
        assert_eq!(link_holder(&db).await, ("node-b1".to_string(), 200));

        // A report without an epoch re-claims as before and keeps the epoch.
        db.reclaim_link("link-ab", "domain-b", "node-b2", 0)
            .await
            .unwrap()
            .expect("a report without epoch re-claims");
        assert_eq!(link_holder(&db).await, ("node-b2".to_string(), 200));
    }

    #[tokio::test]
    async fn raise_link_epoch_only_raises_the_epoch_of_the_holder() {
        let db = db();
        db.add_link(claimed_link("", LinkStatus::Pending))
            .await
            .unwrap();
        db.claim_link("link-ab", "domain-b", "node-b1", 200)
            .await
            .unwrap()
            .unwrap();

        db.raise_link_epoch("link-ab", "node-b2", 500)
            .await
            .unwrap();
        assert_eq!(link_holder(&db).await, ("node-b1".to_string(), 200));
        db.raise_link_epoch("link-ab", "node-b1", 150)
            .await
            .unwrap();
        assert_eq!(link_holder(&db).await, ("node-b1".to_string(), 200));
        db.raise_link_epoch("link-ab", "node-b1", 300)
            .await
            .unwrap();
        assert_eq!(link_holder(&db).await, ("node-b1".to_string(), 300));

        // An update from a snapshot keeps the stored epoch.
        let mut snapshot = db.list_all_links().await.unwrap().remove(0);
        snapshot.link_epoch = 0;
        snapshot.status = LinkStatus::Failed;
        db.update_link(snapshot).await.unwrap();
        let link = db.list_all_links().await.unwrap().remove(0);
        assert_eq!(link.status, LinkStatus::Failed);
        assert_eq!(link.link_epoch, 300);
    }

    // ── reclaim_link ───────────────────────────────────────────────────────

    fn claimed_link(dest: &str, status: LinkStatus) -> Link {
        let mut link = make_link("node-a", dest, "gateway-b:8080", "link-ab");
        link.dest_domain = "domain-b".to_string();
        link.status = status;
        link
    }

    #[tokio::test]
    async fn reclaim_link_moves_the_claim() {
        let db = db();
        db.add_link(claimed_link("node-b1", LinkStatus::Failed))
            .await
            .unwrap();

        let previous = db
            .reclaim_link("link-ab", "domain-b", "node-b2", 0)
            .await
            .unwrap()
            .expect("link should be re-claimed");
        assert_eq!(previous.dest_node_id, "node-b1");

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b2");
        assert_eq!(links[0].dest_endpoint, "gateway-b:8080");
        assert_eq!(links[0].status, LinkStatus::Applied);
        assert!(db.get_links_for_node("node-b1").await.unwrap().is_empty());
        assert_eq!(db.get_links_for_node("node-b2").await.unwrap().len(), 1);
        assert!(
            db.get_link("link-ab", "node-a", "node-b2")
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn reclaim_link_requires_a_claim_by_another_node_of_the_domain() {
        let db = db();
        db.add_link(claimed_link("node-b1", LinkStatus::Applied))
            .await
            .unwrap();

        // Another domain, the current destination, an unknown link.
        assert!(
            db.reclaim_link("link-ab", "domain-c", "node-c", 0)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.reclaim_link("link-ab", "domain-b", "node-b1", 0)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.reclaim_link("link-xx", "domain-b", "node-b2", 0)
                .await
                .unwrap()
                .is_none()
        );
        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b1");
    }

    #[tokio::test]
    async fn reclaim_link_ignores_unclaimed_and_deleted_links() {
        let db = db();
        db.add_link(claimed_link("", LinkStatus::Pending))
            .await
            .unwrap();
        assert!(
            db.reclaim_link("link-ab", "domain-b", "node-b2", 0)
                .await
                .unwrap()
                .is_none()
        );

        let db = InMemoryDb::new();
        db.add_link(claimed_link("node-b1", LinkStatus::Deleted))
            .await
            .unwrap();
        assert!(
            db.reclaim_link("link-ab", "domain-b", "node-b2", 0)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn reclaim_link_replaces_a_deleted_record_of_the_claimant() {
        let db = db();
        db.add_link(claimed_link("node-b2", LinkStatus::Deleted))
            .await
            .unwrap();
        db.add_link(claimed_link("node-b1", LinkStatus::Applied))
            .await
            .unwrap();

        db.reclaim_link("link-ab", "domain-b", "node-b2", 0)
            .await
            .unwrap()
            .expect("link should be re-claimed");

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dest_node_id, "node-b2");
        assert_eq!(links[0].status, LinkStatus::Applied);
    }

    #[tokio::test]
    async fn reclaim_link_does_not_replace_a_live_record_of_the_claimant() {
        let db = db();
        let mut live = claimed_link("node-b2", LinkStatus::Pending);
        live.last_updated = SystemTime::UNIX_EPOCH;
        db.add_link(live).await.unwrap();
        db.add_link(claimed_link("node-b1", LinkStatus::Applied))
            .await
            .unwrap();

        // node-b1's record is the one the re-claim would move; node-b2's live
        // record holds its new key.
        assert!(
            db.reclaim_link("link-ab", "domain-b", "node-b2", 0)
                .await
                .is_err()
        );

        let mut links = db.list_all_links().await.unwrap();
        links.sort_by(|a, b| a.dest_node_id.cmp(&b.dest_node_id));
        assert_eq!(links.len(), 2, "the store must be unchanged");
        assert_eq!(links[0].dest_node_id, "node-b1");
        assert_eq!(links[0].status, LinkStatus::Applied);
        assert_eq!(links[1].dest_node_id, "node-b2");
        assert_eq!(links[1].status, LinkStatus::Pending);
        assert_eq!(db.get_links_for_node("node-b1").await.unwrap().len(), 1);
    }

    // ── delete_link_if_deleted ─────────────────────────────────────────────

    #[tokio::test]
    async fn delete_link_if_deleted_removes_only_a_deleted_record() {
        let db = db();
        let deleted = claimed_link("node-b1", LinkStatus::Deleted);
        db.add_link(deleted.clone()).await.unwrap();
        assert!(db.delete_link_if_deleted(&deleted).await.unwrap());
        assert!(db.list_all_links().await.unwrap().is_empty());
        assert!(db.get_links_for_node("node-b1").await.unwrap().is_empty());
        // Nothing left under the key.
        assert!(!db.delete_link_if_deleted(&deleted).await.unwrap());
    }

    #[tokio::test]
    async fn delete_link_if_deleted_keeps_a_live_record() {
        let db = db();
        // A snapshot of the soft-deleted record, whose key now holds a live
        // record (e.g. re-claimed by node-b1 meanwhile).
        let snapshot = claimed_link("node-b1", LinkStatus::Deleted);
        db.add_link(claimed_link("node-b1", LinkStatus::Applied))
            .await
            .unwrap();
        assert!(!db.delete_link_if_deleted(&snapshot).await.unwrap());
        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].status, LinkStatus::Applied);
    }
}
