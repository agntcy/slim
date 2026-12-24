// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use diesel::OptionalExtension;
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::serialize::{self, IsNull, Output, ToSql};
use diesel::sql_types::{Integer, Text};
use diesel::sqlite::Sqlite;
use diesel::sqlite::SqliteConnection;
use diesel_async::AsyncConnection;
use diesel_async::RunQueryDsl;
use diesel_async::SimpleAsyncConnection;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::pooled_connection::{AsyncDieselConnectionManager, ManagerConfig};
use diesel_async::sync_connection_wrapper::SyncConnectionWrapper;
use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};

use super::model::{
    ALL_NODES_ID, ConnDetailsJson, DbServerConnectionConfig, DbTimestamp, JsonStrings, Link,
    LinkStatus, Node, Route, RouteName, RouteStatus, TopologySegment, TopologySegmentLink,
    has_connection_details_changed, link_epoch_to_db,
};
use super::schema::{
    links, nodes, registration_secrets, routes, topology_segment_links, topology_segments,
};
use super::{DataAccess, SharedDb};
use crate::error::{Error, Result};

// ─── Embedded migrations ──────────────────────────────────────────────────────

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("src/db/sqlite/migrations");

// ─── Connection type alias ────────────────────────────────────────────────────

type AsyncSqliteConn = SyncConnectionWrapper<SqliteConnection>;
type PooledConn = diesel_async::pooled_connection::deadpool::Object<AsyncSqliteConn>;

// ─── Transactions ─────────────────────────────────────────────────────────────

/// A pooled connection inside a `BEGIN IMMEDIATE` transaction, which takes the
/// write lock before the first read so that a read-then-write cannot interleave
/// with another writer.
///
/// Dropped before [`finish`](Self::finish) ended the transaction, for example
/// because the caller's future was cancelled, it takes the connection out of
/// the pool: closing it rolls the transaction back, where returning it would
/// hand a connection with an open transaction, and the write lock, to the next
/// user of the pool.
struct ImmediateTransaction {
    conn: Option<PooledConn>,
}

impl ImmediateTransaction {
    async fn begin(pool: &Pool<AsyncSqliteConn>, context: &'static str) -> Result<Self> {
        let conn = pool.get().await.map_err(|e| Error::DbError {
            context,
            msg: format!("pool: {e}"),
        })?;
        let mut tx = Self { conn: Some(conn) };
        if let Err(e) = tx.conn().batch_execute("BEGIN IMMEDIATE").await {
            // No transaction was opened: the connection can go back to the pool.
            drop(tx.conn.take());
            return Err(Error::DbError {
                context,
                msg: format!("begin: {e}"),
            });
        }
        Ok(tx)
    }

    fn conn(&mut self) -> &mut AsyncSqliteConn {
        self.conn
            .as_mut()
            .expect("the connection is only taken when the transaction ends")
    }

    /// Commit if `result` is `Ok`, roll back otherwise, and return `result`
    /// (or the error of the commit).
    async fn finish<T>(mut self, result: Result<T>, context: &'static str) -> Result<T> {
        let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
        match self.conn().batch_execute(end).await {
            Ok(()) => {
                drop(self.conn.take());
                result
            }
            // The connection may still be in the transaction: it is dropped
            // with `self` instead of going back to the pool.
            Err(e) => result.and(Err(Error::DbError {
                context,
                msg: format!("{end}: {e}"),
            })),
        }
    }
}

impl Drop for ImmediateTransaction {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            drop(PooledConn::take(conn));
        }
    }
}

// ─── SQLite-specific ToSql impls ──────────────────────────────────────────────

impl ToSql<Integer, Sqlite> for RouteStatus {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
        let v: i32 = match self {
            RouteStatus::Pending => 0,
            RouteStatus::Applied => 1,
            RouteStatus::Failed => 2,
            RouteStatus::Deleted => 3,
        };
        out.set_value(v);
        Ok(IsNull::No)
    }
}

impl ToSql<Integer, Sqlite> for LinkStatus {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
        let v: i32 = match self {
            LinkStatus::Pending => 0,
            LinkStatus::Connecting => 1,
            LinkStatus::Applied => 2,
            LinkStatus::Failed => 3,
            LinkStatus::Deleted => 4,
        };
        out.set_value(v);
        Ok(IsNull::No)
    }
}

impl ToSql<Text, Sqlite> for ConnDetailsJson {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
        let s = serde_json::to_string(&self.0).map_err(|e| format!("{e}"))?;
        out.set_value(s);
        Ok(IsNull::No)
    }
}

impl ToSql<Text, Sqlite> for JsonStrings {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
        let s = serde_json::to_string(&self.0).map_err(|e| format!("{e}"))?;
        out.set_value(s);
        Ok(IsNull::No)
    }
}

impl ToSql<Text, Sqlite> for DbServerConnectionConfig {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Sqlite>) -> serialize::Result {
        let s = serde_json::to_string(&self.0).map_err(|e| format!("{e}"))?;
        out.set_value(s);
        Ok(IsNull::No)
    }
}

// ─── SqliteDb ─────────────────────────────────────────────────────────────────

pub struct SqliteDb {
    pool: Pool<AsyncSqliteConn>,
}

impl SqliteDb {
    pub async fn shared(path: &str) -> Result<SharedDb, String> {
        Ok(Arc::new(Self::open(path).await?))
    }

    async fn open(path: &str) -> Result<Self, String> {
        // Run embedded migrations on a dedicated sync connection via spawn_blocking.
        // AsyncMigrationHarness::block_in_place requires the multi-threaded runtime,
        // which we cannot guarantee in tests; spawn_blocking works on any runtime.
        let path_owned = path.to_string();
        tokio::task::spawn_blocking(move || {
            SqliteConnection::establish(&path_owned)
                .map_err(|e| format!("failed to open db: {e}"))
                .and_then(|mut conn| {
                    // Match pool connections: WAL + long busy wait so migrations do not fight
                    // concurrent pool opens during tests (avoids "database is locked").
                    conn.batch_execute(
                        "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=30000; PRAGMA synchronous=NORMAL;",
                    )
                    .map_err(|e| format!("pragma setup failed: {e}"))?;
                    conn.run_pending_migrations(MIGRATIONS)
                        .map(|_| ())
                        .map_err(|e| format!("migration failed: {e}"))
                })
        })
        .await
        .map_err(|e| format!("migration task panicked: {e}"))??;

        // Build async pool.
        // Each connection enables WAL mode (one writer + concurrent readers) and a
        // long busy timeout so concurrent writers (southbound + reconciler under test)
        // retry instead of returning "database is locked".
        let mut manager_config = ManagerConfig::<AsyncSqliteConn>::default();
        manager_config.custom_setup = Box::new(|url| {
            let url = url.to_string();
            Box::pin(async move {
                let mut conn: AsyncSqliteConn = AsyncSqliteConn::establish(&url).await?;
                conn.batch_execute(
                    "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=30000; PRAGMA synchronous=NORMAL;",
                )
                    .await
                    .map_err(|e| diesel::ConnectionError::BadConnection(e.to_string()))?;
                Ok(conn)
            })
        });
        let manager =
            AsyncDieselConnectionManager::<AsyncSqliteConn>::new_with_config(path, manager_config);
        let pool = Pool::builder(manager)
            .max_size(16)
            .build()
            .map_err(|e| format!("failed to build connection pool: {e}"))?;

        Ok(Self { pool })
    }

    /// Set a route's status (and message) unless it has already been soft-deleted.
    /// A soft-deleted route is left untouched and Ok(()) is returned; a route that
    /// no longer exists returns `Error::RouteNotFound` (same as the in-memory backend).
    async fn set_route_status(&self, route_id: &str, status: RouteStatus, msg: &str) -> Result<()> {
        let ts = DbTimestamp::from(SystemTime::now());
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "set_route_status pool",
            msg: e.to_string(),
        })?;
        let n = diesel::update(
            routes::table
                .find(route_id)
                .filter(routes::status.ne(RouteStatus::Deleted)),
        )
        .set((
            routes::status.eq(status),
            routes::status_msg.eq(msg),
            routes::last_updated.eq(ts),
        ))
        .execute(&mut conn)
        .await
        .map_err(|e| Error::DbError {
            context: "set_route_status",
            msg: e.to_string(),
        })?;
        if n == 0 {
            // Nothing updated: either the route is soft-deleted (left as is) or gone.
            let exists: i64 = routes::table
                .find(route_id)
                .count()
                .get_result(&mut conn)
                .await
                .map_err(|e| Error::DbError {
                    context: "set_route_status exists",
                    msg: e.to_string(),
                })?;
            if exists == 0 {
                return Err(Error::RouteNotFound {
                    id: route_id.to_string(),
                });
            }
        }
        Ok(())
    }
}

// ─── DataAccess impl ──────────────────────────────────────────────────────────

#[async_trait]
impl DataAccess for SqliteDb {
    // ── Nodes ──────────────────────────────────────────────────────────────

    async fn list_nodes(&self) -> Result<Vec<Node>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "list_nodes pool",
            msg: e.to_string(),
        })?;
        nodes::table
            .load::<Node>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "list_nodes",
                msg: e.to_string(),
            })
    }

    async fn get_node(&self, id: &str) -> Result<Option<Node>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_node pool",
            msg: e.to_string(),
        })?;
        nodes::table
            .find(id)
            .first::<Node>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_node",
                msg: e.to_string(),
            })
    }

    async fn save_node(&self, node: Node) -> Result<(String, bool)> {
        let existing = self.get_node(&node.id).await?;
        let conn_details_changed = existing
            .as_ref()
            .map(|e| has_connection_details_changed(&e.conn_details, &node.conn_details))
            .unwrap_or(false);

        let node_id = node.id.clone();
        let domain_name = node.domain_name.clone();
        let conn_json = ConnDetailsJson(node.conn_details.clone());
        let ts = DbTimestamp::from(SystemTime::now());

        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "save_node pool",
            msg: e.to_string(),
        })?;
        diesel::insert_into(nodes::table)
            .values(node)
            .on_conflict(nodes::id)
            .do_update()
            .set((
                nodes::domain_name.eq(domain_name),
                nodes::conn_details.eq(conn_json),
                nodes::last_updated.eq(ts),
            ))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "save_node",
                msg: e.to_string(),
            })?;

        Ok((node_id, conn_details_changed))
    }

    async fn delete_node(&self, id: &str) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_node pool",
            msg: e.to_string(),
        })?;
        let n = diesel::delete(nodes::table.find(id))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "delete_node",
                msg: e.to_string(),
            })?;
        if n == 0 {
            return Err(Error::NodeNotFound { id: id.to_string() });
        }
        Ok(())
    }

    // ── Routes ─────────────────────────────────────────────────────────────

    async fn add_route(&self, mut route: Route) -> Result<Route> {
        route.id = route.compute_id();
        route.last_updated = SystemTime::now();
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "add_route pool",
            msg: e.to_string(),
        })?;
        diesel::insert_into(routes::table)
            .values(route.clone())
            .execute(&mut conn)
            .await
            .map_err(|e| match e {
                diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::UniqueViolation,
                    _,
                ) => Error::RouteAlreadyExists {
                    id: route.to_string(),
                },
                other => Error::DbError {
                    context: "add_route",
                    msg: other.to_string(),
                },
            })?;
        Ok(route)
    }

    async fn get_route_by_id(&self, route_id: &str) -> Result<Option<Route>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_route_by_id pool",
            msg: e.to_string(),
        })?;
        routes::table
            .find(route_id)
            .first::<Route>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_route_by_id",
                msg: e.to_string(),
            })
    }

    async fn get_routes_for_node(&self, node_id: &str) -> Result<Vec<Route>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_routes_for_node pool",
            msg: e.to_string(),
        })?;
        routes::table
            .filter(routes::source_node_id.eq(node_id))
            .load::<Route>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "get_routes_for_node",
                msg: e.to_string(),
            })
    }

    async fn get_routes_for_dest_node_id(&self, node_id: &str) -> Result<Vec<Route>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_routes_for_dest_node_id pool",
            msg: e.to_string(),
        })?;
        routes::table
            .filter(routes::dest_node_id.eq(node_id))
            .filter(routes::source_node_id.ne(ALL_NODES_ID))
            .load::<Route>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "get_routes_for_dest_node_id",
                msg: e.to_string(),
            })
    }

    async fn get_routes_for_dest_node_id_and_name(
        &self,
        node_id: &str,
        component0: &str,
        component1: &str,
        component2: &str,
        component_id: Option<&str>,
    ) -> Result<Vec<Route>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_routes_for_dest_node_id_and_name pool",
            msg: e.to_string(),
        })?;
        let mut q = routes::table
            .filter(routes::dest_node_id.eq(node_id))
            .filter(routes::component0.eq(component0))
            .filter(routes::component1.eq(component1))
            .filter(routes::component2.eq(component2))
            .into_boxed();
        if let Some(id) = component_id {
            q = q.filter(routes::component_id.eq(id));
        } else {
            q = q.filter(routes::component_id.is_null());
        }
        q.load::<Route>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "get_routes_for_dest_node_id_and_name",
                msg: e.to_string(),
            })
    }

    async fn get_route_for_src_dest_name(
        &self,
        src_node_id: &str,
        name: &RouteName<'_>,
        dest_node_id: &str,
        link_id: Option<&str>,
    ) -> Result<Option<Route>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_route_for_src_dest_name pool",
            msg: e.to_string(),
        })?;
        let mut q = routes::table
            .filter(routes::source_node_id.eq(src_node_id))
            .filter(routes::component0.eq(name.component0))
            .filter(routes::component1.eq(name.component1))
            .filter(routes::component2.eq(name.component2))
            .into_boxed();
        if !dest_node_id.is_empty() {
            q = q.filter(routes::dest_node_id.eq(dest_node_id));
        }
        if let Some(lid) = link_id {
            q = q.filter(routes::link_id.eq(lid));
        }
        if let Some(id) = name.component_id {
            q = q.filter(routes::component_id.eq(id));
        } else {
            q = q.filter(routes::component_id.is_null());
        }
        q.limit(1)
            .first::<Route>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_route_for_src_dest_name",
                msg: e.to_string(),
            })
    }

    async fn filter_routes_by_src_dest(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Vec<Route>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "filter_routes_by_src_dest pool",
            msg: e.to_string(),
        })?;
        let mut q = routes::table.into_boxed();
        if !source_node_id.is_empty() {
            q = q.filter(routes::source_node_id.eq(source_node_id));
        }
        if !dest_node_id.is_empty() {
            q = q.filter(routes::dest_node_id.eq(dest_node_id));
        }
        q.load::<Route>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "filter_routes_by_src_dest",
                msg: e.to_string(),
            })
    }

    async fn get_destination_node_id_for_name(
        &self,
        component0: &str,
        component1: &str,
        component2: &str,
        component_id: Option<&str>,
    ) -> Result<Option<String>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_destination_node_id_for_name pool",
            msg: e.to_string(),
        })?;
        let mut q = routes::table
            .filter(routes::source_node_id.eq(ALL_NODES_ID))
            .filter(routes::status.ne(RouteStatus::Deleted))
            .filter(routes::component0.eq(component0))
            .filter(routes::component1.eq(component1))
            .filter(routes::component2.eq(component2))
            .order(routes::created_at.asc())
            .select(routes::dest_node_id)
            .into_boxed();
        if let Some(id) = component_id {
            q = q.filter(routes::component_id.eq(id));
        } else {
            q = q.filter(routes::component_id.is_null());
        }
        q.first::<String>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_destination_node_id_for_name",
                msg: e.to_string(),
            })
    }

    async fn get_routes_by_link_id(&self, link_id: &str) -> Result<Vec<Route>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_routes_by_link_id pool",
            msg: e.to_string(),
        })?;
        routes::table
            .filter(routes::link_id.eq(link_id))
            .load::<Route>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "get_routes_by_link_id",
                msg: e.to_string(),
            })
    }

    async fn delete_route(&self, route_id: &str) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_route pool",
            msg: e.to_string(),
        })?;
        let n = diesel::delete(routes::table.find(route_id))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "delete_route",
                msg: e.to_string(),
            })?;
        if n == 0 {
            return Err(Error::RouteNotFound {
                id: route_id.to_string(),
            });
        }
        Ok(())
    }

    async fn mark_route_deleted(&self, route_id: &str) -> Result<()> {
        let ts = DbTimestamp::from(SystemTime::now());
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "mark_route_deleted pool",
            msg: e.to_string(),
        })?;
        let n = diesel::update(routes::table.find(route_id))
            .set((
                routes::status.eq(RouteStatus::Deleted),
                routes::last_updated.eq(ts),
            ))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "mark_route_deleted",
                msg: e.to_string(),
            })?;
        if n == 0 {
            return Err(Error::RouteNotFound {
                id: route_id.to_string(),
            });
        }
        Ok(())
    }

    async fn mark_route_applied(&self, route_id: &str) -> Result<()> {
        self.set_route_status(route_id, RouteStatus::Applied, "")
            .await
    }

    async fn mark_route_failed(&self, route_id: &str, msg: &str) -> Result<()> {
        self.set_route_status(route_id, RouteStatus::Failed, msg)
            .await
    }

    async fn update_route_link_id(&self, route_id: &str, link_id: &str) -> Result<()> {
        let ts = DbTimestamp::from(SystemTime::now());
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "update_route_link_id pool",
            msg: e.to_string(),
        })?;
        let n = diesel::update(routes::table.find(route_id))
            .set((
                routes::link_id.eq(Some(link_id)),
                routes::status.eq(RouteStatus::Pending),
                routes::last_updated.eq(ts),
            ))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "update_route_link_id",
                msg: e.to_string(),
            })?;
        if n == 0 {
            return Err(Error::RouteNotFound {
                id: route_id.to_string(),
            });
        }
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
        link.last_updated = SystemTime::now();
        let ts = DbTimestamp::from(link.last_updated);
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "add_link pool",
            msg: e.to_string(),
        })?;
        diesel::insert_into(links::table)
            .values(link.clone())
            .on_conflict((
                links::link_id,
                links::source_node_id,
                links::dest_node_id,
                links::dest_endpoint,
            ))
            .do_update()
            .set((
                links::conn_config_data.eq(DbServerConnectionConfig::from(
                    link.conn_config_data.clone(),
                )),
                links::status.eq(link.status),
                links::status_msg.eq(&link.status_msg),
                links::last_updated.eq(ts),
            ))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "add_link",
                msg: e.to_string(),
            })?;
        Ok(link)
    }

    async fn update_link(&self, mut link: Link) -> Result<()> {
        if link.link_id.is_empty()
            || link.source_node_id.is_empty()
            || link.dest_endpoint.is_empty()
        {
            return Err(Error::LinkMissingFields);
        }
        link.last_updated = SystemTime::now();
        let ts = DbTimestamp::from(link.last_updated);
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "update_link pool",
            msg: e.to_string(),
        })?;
        let n = diesel::update(
            links::table
                .filter(links::link_id.eq(&link.link_id))
                .filter(links::source_node_id.eq(&link.source_node_id))
                .filter(links::dest_node_id.eq(&link.dest_node_id))
                .filter(links::dest_endpoint.eq(&link.dest_endpoint)),
        )
        .set((
            links::conn_config_data.eq(DbServerConnectionConfig::from(
                link.conn_config_data.clone(),
            )),
            links::status.eq(link.status),
            links::status_msg.eq(&link.status_msg),
            links::last_updated.eq(ts),
        ))
        .execute(&mut conn)
        .await
        .map_err(|e| Error::DbError {
            context: "update_link",
            msg: e.to_string(),
        })?;
        if n == 0 {
            return Err(Error::LinkNotFound {
                id: link.link_id.clone(),
            });
        }
        Ok(())
    }

    async fn delete_link(&self, link: &Link) -> Result<()> {
        if link.link_id.is_empty()
            || link.source_node_id.is_empty()
            || link.dest_endpoint.is_empty()
        {
            return Err(Error::LinkMissingFields);
        }
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_link pool",
            msg: e.to_string(),
        })?;
        let n = diesel::delete(
            links::table
                .filter(links::link_id.eq(&link.link_id))
                .filter(links::source_node_id.eq(&link.source_node_id))
                .filter(links::dest_node_id.eq(&link.dest_node_id))
                .filter(links::dest_endpoint.eq(&link.dest_endpoint)),
        )
        .execute(&mut conn)
        .await
        .map_err(|e| Error::DbError {
            context: "delete_link",
            msg: e.to_string(),
        })?;
        if n == 0 {
            return Err(Error::LinkNotFound {
                id: link.link_id.clone(),
            });
        }
        Ok(())
    }

    async fn delete_link_if_deleted(&self, link: &Link) -> Result<bool> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_link_if_deleted pool",
            msg: e.to_string(),
        })?;
        let n = diesel::delete(
            links::table
                .filter(links::link_id.eq(&link.link_id))
                .filter(links::source_node_id.eq(&link.source_node_id))
                .filter(links::dest_node_id.eq(&link.dest_node_id))
                .filter(links::dest_endpoint.eq(&link.dest_endpoint))
                .filter(links::status.eq(LinkStatus::Deleted)),
        )
        .execute(&mut conn)
        .await
        .map_err(|e| Error::DbError {
            context: "delete_link_if_deleted",
            msg: e.to_string(),
        })?;
        Ok(n > 0)
    }

    async fn get_link(
        &self,
        link_id: &str,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Option<Link>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_link pool",
            msg: e.to_string(),
        })?;
        links::table
            .filter(links::link_id.eq(link_id))
            .filter(links::status.ne(LinkStatus::Deleted))
            .filter(
                links::source_node_id
                    .eq(source_node_id)
                    .and(links::dest_node_id.eq(dest_node_id))
                    .or(links::source_node_id
                        .eq(dest_node_id)
                        .and(links::dest_node_id.eq(source_node_id))),
            )
            .order(links::last_updated.desc())
            .first::<Link>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_link",
                msg: e.to_string(),
            })
    }

    async fn find_link_between_nodes(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Option<Link>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "find_link_between_nodes pool",
            msg: e.to_string(),
        })?;
        links::table
            .filter(links::status.ne(LinkStatus::Deleted))
            .filter(
                links::source_node_id
                    .eq(source_node_id)
                    .and(links::dest_node_id.eq(dest_node_id))
                    .or(links::source_node_id
                        .eq(dest_node_id)
                        .and(links::dest_node_id.eq(source_node_id))),
            )
            .order(links::last_updated.desc())
            .first::<Link>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "find_link_between_nodes",
                msg: e.to_string(),
            })
    }

    async fn find_link_between_domains(
        &self,
        domain_a: &str,
        domain_b: &str,
    ) -> Result<Option<Link>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "find_link_between_domains pool",
            msg: e.to_string(),
        })?;
        links::table
            .filter(links::status.ne(LinkStatus::Deleted))
            .filter(
                links::source_domain
                    .eq(domain_a)
                    .and(links::dest_domain.eq(domain_b))
                    .or(links::source_domain
                        .eq(domain_b)
                        .and(links::dest_domain.eq(domain_a))),
            )
            .order(links::last_updated.desc())
            .first::<Link>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "find_link_between_domains",
                msg: e.to_string(),
            })
    }

    async fn find_or_create_link(&self, mut link: Link) -> Result<(Link, bool)> {
        if link.link_id.is_empty()
            || link.source_node_id.is_empty()
            || link.dest_endpoint.is_empty()
        {
            return Err(Error::LinkMissingFields);
        }
        link.last_updated = SystemTime::now();
        let ts = DbTimestamp::from(link.last_updated);
        // BEGIN IMMEDIATE acquires the write lock before the SELECT,
        // preventing TOCTOU races between multiple CP instances.
        let mut tx = ImmediateTransaction::begin(&self.pool, "find_or_create_link").await?;
        let conn = tx.conn();
        let result = async {
            // Uniqueness depends on whether the link has a known destination node.
            // Unclaimed (dest_node_id empty): unique by (source_node_id, dest_domain)
            // Claimed (dest_node_id set): unique by node pair (bidirectional)
            let existing = if link.dest_node_id.is_empty() {
                links::table
                    .filter(links::status.ne(LinkStatus::Deleted))
                    .filter(links::source_node_id.eq(&link.source_node_id))
                    .filter(links::dest_domain.eq(&link.dest_domain))
                    .order(links::last_updated.desc())
                    .first::<Link>(&mut *conn)
                    .await
                    .optional()
                    .map_err(|e| Error::DbError {
                        context: "find_or_create_link select",
                        msg: e.to_string(),
                    })?
            } else {
                links::table
                    .filter(links::status.ne(LinkStatus::Deleted))
                    .filter(
                        links::source_node_id
                            .eq(&link.source_node_id)
                            .and(links::dest_node_id.eq(&link.dest_node_id))
                            .or(links::source_node_id
                                .eq(&link.dest_node_id)
                                .and(links::dest_node_id.eq(&link.source_node_id))),
                    )
                    .order(links::last_updated.desc())
                    .first::<Link>(&mut *conn)
                    .await
                    .optional()
                    .map_err(|e| Error::DbError {
                        context: "find_or_create_link select",
                        msg: e.to_string(),
                    })?
            };

            if let Some(existing) = existing {
                return Ok((existing, false));
            }

            diesel::insert_into(links::table)
                .values(link.clone())
                .on_conflict((
                    links::link_id,
                    links::source_node_id,
                    links::dest_node_id,
                    links::dest_endpoint,
                ))
                .do_update()
                .set((
                    links::conn_config_data.eq(DbServerConnectionConfig::from(
                        link.conn_config_data.clone(),
                    )),
                    links::status.eq(link.status),
                    links::status_msg.eq(&link.status_msg),
                    links::last_updated.eq(ts),
                ))
                .execute(&mut *conn)
                .await
                .map_err(|e| Error::DbError {
                    context: "find_or_create_link insert",
                    msg: e.to_string(),
                })?;

            Ok((link, true))
        }
        .await;
        tx.finish(result, "find_or_create_link").await
    }

    async fn get_link_for_source_and_endpoint(
        &self,
        source_node_id: &str,
        dest_endpoint: &str,
    ) -> Result<Option<Link>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_link_for_source_and_endpoint pool",
            msg: e.to_string(),
        })?;
        links::table
            .filter(links::source_node_id.eq(source_node_id))
            .filter(links::dest_endpoint.eq(dest_endpoint))
            .filter(links::status.ne(LinkStatus::Deleted))
            .order(links::last_updated.desc())
            .first::<Link>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_link_for_source_and_endpoint",
                msg: e.to_string(),
            })
    }

    async fn get_links_for_node(&self, node_id: &str) -> Result<Vec<Link>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_links_for_node pool",
            msg: e.to_string(),
        })?;
        links::table
            .filter(
                links::source_node_id
                    .eq(node_id)
                    .or(links::dest_node_id.eq(node_id)),
            )
            .load::<Link>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "get_links_for_node",
                msg: e.to_string(),
            })
    }

    async fn filter_links_by_src_dest(
        &self,
        source_node_id: &str,
        dest_node_id: &str,
    ) -> Result<Vec<Link>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "filter_links_by_src_dest pool",
            msg: e.to_string(),
        })?;
        let order = (
            links::source_node_id.asc(),
            links::dest_node_id.asc(),
            links::link_id.asc(),
        );
        let result = match (source_node_id.is_empty(), dest_node_id.is_empty()) {
            (true, true) => links::table.order(order).load::<Link>(&mut conn).await,
            (false, true) => {
                links::table
                    .filter(links::source_node_id.eq(source_node_id))
                    .order(order)
                    .load::<Link>(&mut conn)
                    .await
            }
            (true, false) => {
                links::table
                    .filter(links::dest_node_id.eq(dest_node_id))
                    .order(order)
                    .load::<Link>(&mut conn)
                    .await
            }
            (false, false) => {
                links::table
                    .filter(links::source_node_id.eq(source_node_id))
                    .filter(links::dest_node_id.eq(dest_node_id))
                    .order(order)
                    .load::<Link>(&mut conn)
                    .await
            }
        };
        result.map_err(|e| Error::DbError {
            context: "filter_links_by_src_dest",
            msg: e.to_string(),
        })
    }

    async fn list_all_links(&self) -> Result<Vec<Link>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "list_all_links pool",
            msg: e.to_string(),
        })?;
        links::table
            .load::<Link>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "list_all_links",
                msg: e.to_string(),
            })
    }

    async fn claim_link(
        &self,
        link_id: &str,
        dest_domain: &str,
        claimant_node_id: &str,
        link_epoch: u64,
    ) -> Result<Option<Link>> {
        let now = SystemTime::now();
        let ts = DbTimestamp::from(now);
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "claim_link pool",
            msg: e.to_string(),
        })?;

        // Atomic CAS: only update if dest_node_id is empty and dest_domain matches.
        let updated = diesel::update(
            links::table
                .filter(links::link_id.eq(link_id))
                .filter(links::dest_node_id.eq(""))
                .filter(links::dest_domain.eq(dest_domain))
                .filter(links::status.ne(LinkStatus::Deleted)),
        )
        .set((
            links::dest_node_id.eq(claimant_node_id),
            links::status.eq(LinkStatus::Applied),
            links::link_epoch.eq(link_epoch_to_db(link_epoch)),
            links::last_updated.eq(ts),
        ))
        .execute(&mut conn)
        .await
        .map_err(|e| Error::DbError {
            context: "claim_link update",
            msg: e.to_string(),
        })?;

        if updated == 0 {
            return Ok(None);
        }

        // Fetch the updated link.
        let link = links::table
            .filter(links::link_id.eq(link_id))
            .filter(links::dest_node_id.eq(claimant_node_id))
            .first::<Link>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "claim_link fetch",
                msg: e.to_string(),
            })?;

        Ok(link)
    }

    async fn reclaim_link(
        &self,
        link_id: &str,
        dest_domain: &str,
        claimant_node_id: &str,
        link_epoch: u64,
    ) -> Result<Option<Link>> {
        let ts = DbTimestamp::from(SystemTime::now());
        let link_epoch = link_epoch_to_db(link_epoch);
        // BEGIN IMMEDIATE takes the write lock before the SELECT so a
        // concurrent claim or re-claim cannot interleave.
        let mut tx = ImmediateTransaction::begin(&self.pool, "reclaim_link").await?;
        let conn = tx.conn();
        let result = async {
            let mut query = links::table
                .filter(links::link_id.eq(link_id))
                .filter(links::dest_domain.eq(dest_domain))
                .filter(links::dest_node_id.ne(""))
                .filter(links::dest_node_id.ne(claimant_node_id))
                .filter(links::status.ne(LinkStatus::Deleted))
                .into_boxed();
            // A report with an epoch does not take the link from a newer one.
            if link_epoch != 0 {
                query = query.filter(links::link_epoch.le(link_epoch));
            }
            let previous = query
                .order(links::last_updated.desc())
                .first::<Link>(&mut *conn)
                .await
                .optional()
                .map_err(|e| Error::DbError {
                    context: "reclaim_link select",
                    msg: e.to_string(),
                })?;
            let Some(previous) = previous else {
                return Ok(None);
            };

            // A soft-deleted record from an earlier claim by this node may hold
            // the primary key the moved link needs; drop it.
            diesel::delete(
                links::table
                    .filter(links::link_id.eq(link_id))
                    .filter(links::source_node_id.eq(&previous.source_node_id))
                    .filter(links::dest_node_id.eq(claimant_node_id))
                    .filter(links::dest_endpoint.eq(&previous.dest_endpoint))
                    .filter(links::status.eq(LinkStatus::Deleted)),
            )
            .execute(&mut *conn)
            .await
            .map_err(|e| Error::DbError {
                context: "reclaim_link delete stale",
                msg: e.to_string(),
            })?;

            diesel::update(
                links::table
                    .filter(links::link_id.eq(link_id))
                    .filter(links::source_node_id.eq(&previous.source_node_id))
                    .filter(links::dest_node_id.eq(&previous.dest_node_id))
                    .filter(links::dest_endpoint.eq(&previous.dest_endpoint)),
            )
            .set((
                links::dest_node_id.eq(claimant_node_id),
                links::status.eq(LinkStatus::Applied),
                links::status_msg.eq(""),
                links::link_epoch.eq(previous.link_epoch.max(link_epoch)),
                links::last_updated.eq(ts),
            ))
            .execute(&mut *conn)
            .await
            .map_err(|e| Error::DbError {
                context: "reclaim_link update",
                msg: e.to_string(),
            })?;

            Ok(Some(previous))
        }
        .await;
        tx.finish(result, "reclaim_link").await
    }

    async fn raise_link_epoch(
        &self,
        link_id: &str,
        dest_node_id: &str,
        link_epoch: u64,
    ) -> Result<()> {
        let link_epoch = link_epoch_to_db(link_epoch);
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "raise_link_epoch pool",
            msg: e.to_string(),
        })?;
        diesel::update(
            links::table
                .filter(links::link_id.eq(link_id))
                .filter(links::dest_node_id.eq(dest_node_id))
                .filter(links::status.ne(LinkStatus::Deleted))
                .filter(links::link_epoch.lt(link_epoch)),
        )
        .set(links::link_epoch.eq(link_epoch))
        .execute(&mut conn)
        .await
        .map_err(|e| Error::DbError {
            context: "raise_link_epoch",
            msg: e.to_string(),
        })?;
        Ok(())
    }

    // ── Topology (API-managed mode) ───────────────────────────────────────

    async fn create_segment(&self, name: &str) -> Result<TopologySegment> {
        let segment = TopologySegment {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            created_at: SystemTime::now(),
        };
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "create_segment pool",
            msg: e.to_string(),
        })?;
        diesel::insert_into(topology_segments::table)
            .values(segment)
            .on_conflict_do_nothing()
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "create_segment",
                msg: e.to_string(),
            })?;
        // Always re-fetch to return the authoritative row (handles both
        // fresh inserts and races where another writer won).
        self.get_segment_by_name(name)
            .await?
            .ok_or_else(|| Error::DbError {
                context: "create_segment",
                msg: "row vanished after insert".to_string(),
            })
    }

    async fn delete_segment(&self, id: &str) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_segment pool",
            msg: e.to_string(),
        })?;
        diesel::delete(topology_segments::table.find(id))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "delete_segment",
                msg: e.to_string(),
            })?;
        Ok(())
    }

    async fn get_segment_by_name(&self, name: &str) -> Result<Option<TopologySegment>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_segment_by_name pool",
            msg: e.to_string(),
        })?;
        topology_segments::table
            .filter(topology_segments::name.eq(name))
            .first::<TopologySegment>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_segment_by_name",
                msg: e.to_string(),
            })
    }

    async fn list_topology_segments(&self) -> Result<Vec<TopologySegment>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "list_topology_segments pool",
            msg: e.to_string(),
        })?;
        topology_segments::table
            .load::<TopologySegment>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "list_topology_segments",
                msg: e.to_string(),
            })
    }

    async fn add_link_to_segment(
        &self,
        segment_id: &str,
        source_domain: &str,
        dest_domain: &str,
    ) -> Result<()> {
        let link = TopologySegmentLink {
            segment_id: segment_id.to_string(),
            source_domain: source_domain.to_string(),
            dest_domain: dest_domain.to_string(),
        };
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "add_link_to_segment pool",
            msg: e.to_string(),
        })?;
        diesel::insert_into(topology_segment_links::table)
            .values(link)
            .on_conflict_do_nothing()
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "add_link_to_segment",
                msg: e.to_string(),
            })?;
        Ok(())
    }

    async fn delete_link_from_segment(
        &self,
        segment_id: &str,
        source_domain: &str,
        dest_domain: &str,
    ) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_link_from_segment pool",
            msg: e.to_string(),
        })?;
        let seg_id = segment_id.to_string();
        let src = source_domain.to_string();
        let dst = dest_domain.to_string();
        diesel::delete(
            topology_segment_links::table
                .filter(topology_segment_links::segment_id.eq(&seg_id))
                .filter(
                    topology_segment_links::source_domain
                        .eq(&src)
                        .and(topology_segment_links::dest_domain.eq(&dst))
                        .or(topology_segment_links::source_domain
                            .eq(&dst)
                            .and(topology_segment_links::dest_domain.eq(&src))),
                ),
        )
        .execute(&mut conn)
        .await
        .map_err(|e| Error::DbError {
            context: "delete_link_from_segment",
            msg: e.to_string(),
        })?;
        Ok(())
    }

    async fn get_links_for_segment(&self, segment_id: &str) -> Result<Vec<(String, String)>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_links_for_segment pool",
            msg: e.to_string(),
        })?;
        topology_segment_links::table
            .filter(topology_segment_links::segment_id.eq(segment_id))
            .select((
                topology_segment_links::source_domain,
                topology_segment_links::dest_domain,
            ))
            .load::<(String, String)>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "get_links_for_segment",
                msg: e.to_string(),
            })
    }

    async fn clear_runtime_state(&self) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "clear_runtime_state pool",
            msg: e.to_string(),
        })?;
        // Delete in dependency order: routes → links → nodes (foreign key constraints)
        diesel::delete(routes::table)
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "clear_runtime_state routes",
                msg: e.to_string(),
            })?;
        diesel::delete(links::table)
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "clear_runtime_state links",
                msg: e.to_string(),
            })?;
        diesel::delete(nodes::table)
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "clear_runtime_state nodes",
                msg: e.to_string(),
            })?;
        Ok(())
    }

    async fn clear_all_state(&self) -> Result<()> {
        self.clear_runtime_state().await?;
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "clear_all_state pool",
            msg: e.to_string(),
        })?;
        diesel::delete(topology_segment_links::table)
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "clear_all_state segment_links",
                msg: e.to_string(),
            })?;
        diesel::delete(topology_segments::table)
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "clear_all_state segments",
                msg: e.to_string(),
            })?;
        diesel::delete(registration_secrets::table)
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "clear_all_state registration_secrets",
                msg: e.to_string(),
            })?;
        Ok(())
    }

    // ── Registration Secrets ───────────────────────────────────────────────

    async fn list_registration_secret_domains(&self) -> Result<Vec<String>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "list_registration_secret_domains pool",
            msg: e.to_string(),
        })?;
        registration_secrets::table
            .select(registration_secrets::domain_name)
            .load::<String>(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "list_registration_secret_domains",
                msg: e.to_string(),
            })
    }

    async fn get_registration_secret(&self, domain_name: &str) -> Result<Option<String>> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "get_registration_secret pool",
            msg: e.to_string(),
        })?;
        registration_secrets::table
            .find(domain_name)
            .select(registration_secrets::secret)
            .first::<String>(&mut conn)
            .await
            .optional()
            .map_err(|e| Error::DbError {
                context: "get_registration_secret",
                msg: e.to_string(),
            })
    }

    async fn upsert_registration_secret(&self, domain_name: &str, secret: &str) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "upsert_registration_secret pool",
            msg: e.to_string(),
        })?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        diesel::insert_into(registration_secrets::table)
            .values((
                registration_secrets::domain_name.eq(domain_name),
                registration_secrets::secret.eq(secret),
                registration_secrets::created_at.eq(now),
            ))
            .on_conflict(registration_secrets::domain_name)
            .do_update()
            .set(registration_secrets::secret.eq(secret))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "upsert_registration_secret",
                msg: e.to_string(),
            })?;
        Ok(())
    }

    async fn delete_registration_secret(&self, domain_name: &str) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_registration_secret pool",
            msg: e.to_string(),
        })?;
        diesel::delete(registration_secrets::table.find(domain_name))
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "delete_registration_secret",
                msg: e.to_string(),
            })?;
        Ok(())
    }

    async fn delete_all_registration_secrets(&self) -> Result<()> {
        let mut conn = self.pool.get().await.map_err(|e| Error::DbError {
            context: "delete_all_registration_secrets pool",
            msg: e.to_string(),
        })?;
        diesel::delete(registration_secrets::table)
            .execute(&mut conn)
            .await
            .map_err(|e| Error::DbError {
                context: "delete_all_registration_secrets",
                msg: e.to_string(),
            })?;
        Ok(())
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{ConnectionDetails, DataAccess};
    use std::time::SystemTime;
    use tempfile::NamedTempFile;

    async fn tmp_db() -> (NamedTempFile, Arc<dyn DataAccess>) {
        let f = NamedTempFile::new().unwrap();
        let db = SqliteDb::shared(f.path().to_str().unwrap()).await.unwrap();
        (f, db)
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
        let (_f, db) = tmp_db().await;
        let node = make_node("n1", Some("grp"));
        let (id, changed) = db.save_node(node).await.unwrap();
        assert_eq!(id, "n1");
        assert!(!changed);
        let got = db.get_node("n1").await.unwrap().unwrap();
        assert_eq!(got.id, "n1");
        assert_eq!(got.domain_name.as_deref(), Some("grp"));
    }

    #[tokio::test]
    async fn list_nodes_returns_all() {
        let (_f, db) = tmp_db().await;
        db.save_node(make_node("n1", None)).await.unwrap();
        db.save_node(make_node("n2", None)).await.unwrap();
        assert_eq!(db.list_nodes().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn delete_node() {
        let (_f, db) = tmp_db().await;
        db.save_node(make_node("n1", None)).await.unwrap();
        db.delete_node("n1").await.unwrap();
        assert!(db.get_node("n1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_node_not_found() {
        let (_f, db) = tmp_db().await;
        assert!(db.delete_node("missing").await.is_err());
    }

    #[tokio::test]
    async fn save_node_detects_conn_details_change() {
        let (_f, db) = tmp_db().await;
        db.save_node(make_node("n1", None)).await.unwrap();
        let mut updated = make_node("n1", None);
        updated.conn_details[0].endpoint = "n1:9999".to_string();
        let (_, changed) = db.save_node(updated).await.unwrap();
        assert!(changed);
    }

    // ── Route CRUD ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn add_and_get_route() {
        let (_f, db) = tmp_db().await;
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        assert!(!r.id.is_empty());
        let got = db.get_route_by_id(&r.id).await.unwrap().unwrap();
        assert_eq!(got.source_node_id, "src");
    }

    #[tokio::test]
    async fn add_duplicate_route_returns_error() {
        let (_f, db) = tmp_db().await;
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        assert!(db.add_route(make_route("src", "dst", "lnk")).await.is_err());
    }

    #[tokio::test]
    async fn get_routes_for_node_id() {
        let (_f, db) = tmp_db().await;
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.add_route(make_route("other", "dst", "lnk2"))
            .await
            .unwrap();
        let routes = db.get_routes_for_node("src").await.unwrap();
        assert_eq!(routes.len(), 1);
    }

    #[tokio::test]
    async fn get_routes_for_dest_node_id_excludes_wildcard() {
        let (_f, db) = tmp_db().await;
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        let mut wc = make_route(ALL_NODES_ID, "dst", "lnk2");
        wc.component1 = "ns2".to_string();
        db.add_route(wc).await.unwrap();
        let routes = db.get_routes_for_dest_node_id("dst").await.unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].source_node_id, "src");
    }

    #[tokio::test]
    async fn mark_route_applied() {
        let (_f, db) = tmp_db().await;
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_applied(&r.id).await.unwrap();
        assert_eq!(
            db.get_route_by_id(&r.id).await.unwrap().unwrap().status,
            RouteStatus::Applied
        );
    }

    #[tokio::test]
    async fn mark_route_failed() {
        let (_f, db) = tmp_db().await;
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_failed(&r.id, "oops").await.unwrap();
        let got = db.get_route_by_id(&r.id).await.unwrap().unwrap();
        assert_eq!(got.status, RouteStatus::Failed);
        assert_eq!(got.status_msg, "oops");
    }

    #[tokio::test]
    async fn mark_route_status_missing_route_is_not_found() {
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_deleted(&r.id).await.unwrap();
        db.mark_route_applied(&r.id).await.unwrap();
        db.mark_route_failed(&r.id, "oops").await.unwrap();
        let got = db.get_route_by_id(&r.id).await.unwrap().unwrap();
        assert_eq!(got.status, RouteStatus::Deleted);
        assert!(got.status_msg.is_empty());
    }

    #[tokio::test]
    async fn mark_route_deleted_and_delete() {
        let (_f, db) = tmp_db().await;
        let r = db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        db.mark_route_deleted(&r.id).await.unwrap();
        assert_eq!(
            db.get_route_by_id(&r.id).await.unwrap().unwrap().status,
            RouteStatus::Deleted
        );
        db.delete_route(&r.id).await.unwrap();
        assert!(db.get_route_by_id(&r.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_route_not_found() {
        let (_f, db) = tmp_db().await;
        assert!(db.delete_route("nonexistent").await.is_err());
    }

    #[tokio::test]
    async fn get_route_for_src_dest_name() {
        let (_f, db) = tmp_db().await;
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
    async fn filter_routes_by_src_dest() {
        let (_f, db) = tmp_db().await;
        db.add_route(make_route("src", "dst", "lnk")).await.unwrap();
        assert_eq!(db.filter_routes_by_src_dest("", "").await.unwrap().len(), 1);
        assert_eq!(
            db.filter_routes_by_src_dest("src", "").await.unwrap().len(),
            1
        );
        assert_eq!(
            db.filter_routes_by_src_dest("", "dst").await.unwrap().len(),
            1
        );
        assert_eq!(
            db.filter_routes_by_src_dest("src", "dst")
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            db.filter_routes_by_src_dest("other", "")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn get_destination_node_id_for_name() {
        let (_f, db) = tmp_db().await;
        db.add_route(make_route(ALL_NODES_ID, "dst_node", "lnk"))
            .await
            .unwrap();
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
        let (_f, db) = tmp_db().await;
        db.add_route(make_route("src", "dst", "link-abc"))
            .await
            .unwrap();
        assert_eq!(db.get_routes_by_link_id("link-abc").await.unwrap().len(), 1);
        assert!(
            db.get_routes_by_link_id("link-xyz")
                .await
                .unwrap()
                .is_empty()
        );
    }

    // ── Link CRUD ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn add_and_get_link() {
        let (_f, db) = tmp_db().await;
        db.add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        assert!(db.get_link("lid", "src", "dst").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn add_link_missing_fields_returns_error() {
        let (_f, db) = tmp_db().await;
        let mut l = make_link("src", "dst", "ep:8080", "lid");
        l.source_node_id = String::new();
        assert!(db.add_link(l).await.is_err());
    }

    #[tokio::test]
    async fn update_link_status() {
        let (_f, db) = tmp_db().await;
        db.add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        let mut updated = make_link("src", "dst", "ep:8080", "lid");
        updated.status = LinkStatus::Applied;
        db.update_link(updated).await.unwrap();
        assert_eq!(
            db.get_link("lid", "src", "dst")
                .await
                .unwrap()
                .unwrap()
                .status,
            LinkStatus::Applied
        );
    }

    #[tokio::test]
    async fn delete_link() {
        let (_f, db) = tmp_db().await;
        let l = db
            .add_link(make_link("src", "dst", "ep:8080", "lid"))
            .await
            .unwrap();
        db.delete_link(&l).await.unwrap();
        assert!(db.get_link("lid", "src", "dst").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn find_link_between_nodes() {
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
        db.add_link(make_link("src", "dst", "ep:8080", "lid1"))
            .await
            .unwrap();
        db.add_link(make_link("other", "src", "ep:9090", "lid2"))
            .await
            .unwrap();
        assert_eq!(db.get_links_for_node("src").await.unwrap().len(), 2);
    }

    // ── Topology tests ────────────────────────────────────────────────────

    #[tokio::test]
    async fn topology_create_and_list_segments() {
        let (_f, db) = tmp_db().await;
        let seg = db.create_segment("seg-1").await.unwrap();
        assert_eq!(seg.name, "seg-1");
        assert!(!seg.id.is_empty());

        let segs = db.list_topology_segments().await.unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].name, "seg-1");
    }

    #[tokio::test]
    async fn topology_get_segment_by_name() {
        let (_f, db) = tmp_db().await;
        db.create_segment("alpha").await.unwrap();

        let found = db.get_segment_by_name("alpha").await.unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "alpha");

        let missing = db.get_segment_by_name("nope").await.unwrap();
        assert!(missing.is_none());
    }

    #[tokio::test]
    async fn topology_delete_segment_cascades() {
        let (_f, db) = tmp_db().await;
        let seg = db.create_segment("seg-1").await.unwrap();
        db.add_link_to_segment(&seg.id, "domain-a", "domain-b")
            .await
            .unwrap();

        db.delete_segment(&seg.id).await.unwrap();

        assert!(db.list_topology_segments().await.unwrap().is_empty());
        assert!(db.get_links_for_segment(&seg.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn topology_add_and_delete_link() {
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
        let _seg1 = db.create_segment("seg-1").await.unwrap();
        let seg2 = db.create_segment("seg-2").await.unwrap();
        db.add_link_to_segment(&seg2.id, "domain-x", "domain-y")
            .await
            .unwrap();

        db.clear_all_state().await.unwrap();

        assert!(db.list_topology_segments().await.unwrap().is_empty());
        assert!(db.get_links_for_segment(&seg2.id).await.unwrap().is_empty());
    }

    // ── link_epoch ─────────────────────────────────────────────────────────

    /// The holder and the stored epoch of the only link.
    async fn link_holder(db: &Arc<dyn DataAccess>) -> (String, i64) {
        let links = db.list_all_links().await.unwrap();
        assert_eq!(links.len(), 1);
        (links[0].dest_node_id.clone(), links[0].link_epoch)
    }

    /// A database created before the link epoch gets the column, with 0
    /// (unknown) for the links it holds.
    #[tokio::test]
    async fn link_epoch_migration_upgrades_an_existing_database() {
        let f = NamedTempFile::new().unwrap();
        let path = f.path().to_str().unwrap().to_string();
        let config = serde_json::to_string(&make_link("a", "b", "c", "d").conn_config_data)
            .unwrap()
            .replace('\'', "''");
        tokio::task::spawn_blocking({
            let path = path.clone();
            move || {
                let mut conn = SqliteConnection::establish(&path).unwrap();
                // Only the initial migration, as in a release without epochs.
                conn.run_next_migration(MIGRATIONS).unwrap();
                conn.batch_execute(&format!(
                    "INSERT INTO links (link_id, source_node_id, source_domain, dest_node_id, \
                     dest_domain, dest_endpoint, conn_config_data, status, status_msg, \
                     created_at, last_updated) \
                     VALUES ('link-ab', 'node-a', 'domain-a', 'node-b1', 'domain-b', \
                     'gateway-b:8080', '{config}', 2, '', 0, 0);"
                ))
                .unwrap();
            }
        })
        .await
        .unwrap();

        let db = SqliteDb::shared(&path).await.unwrap();
        assert_eq!(link_holder(&db).await, ("node-b1".to_string(), 0));
        // A report with an epoch re-claims a link claimed without one.
        db.reclaim_link("link-ab", "domain-b", "node-b2", 100)
            .await
            .unwrap()
            .expect("re-claim of a link without epoch");
        assert_eq!(link_holder(&db).await, ("node-b2".to_string(), 100));
    }

    #[tokio::test]
    async fn link_epoch_orders_the_claims() {
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
        db.add_link(claimed_link("", LinkStatus::Pending))
            .await
            .unwrap();
        assert!(
            db.reclaim_link("link-ab", "domain-b", "node-b2", 0)
                .await
                .unwrap()
                .is_none()
        );

        let (_f2, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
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
        let (_f, db) = tmp_db().await;
        db.add_link(claimed_link("node-b2", LinkStatus::Pending))
            .await
            .unwrap();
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

        // The rolled back transaction left the connection usable.
        assert_eq!(db.get_links_for_node("node-b1").await.unwrap().len(), 1);
    }

    /// A transaction dropped before it ended (its future was cancelled) is
    /// rolled back and does not leave a pooled connection holding the write
    /// lock.
    #[tokio::test]
    async fn dropped_transaction_is_rolled_back_and_releases_the_lock() {
        let f = NamedTempFile::new().unwrap();
        let db = SqliteDb::open(f.path().to_str().unwrap()).await.unwrap();
        db.add_link(claimed_link("node-b1", LinkStatus::Applied))
            .await
            .unwrap();

        let mut tx = ImmediateTransaction::begin(&db.pool, "test").await.unwrap();
        diesel::update(links::table)
            .set(links::status.eq(LinkStatus::Failed))
            .execute(tx.conn())
            .await
            .unwrap();
        drop(tx);

        // A new transaction gets the lock: neither "cannot start a transaction
        // within a transaction" on the same connection nor a wait for the lock
        // on another one (busy_timeout is 30 s).
        let tx = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            ImmediateTransaction::begin(&db.pool, "test"),
        )
        .await
        .expect("the write lock must be free")
        .unwrap();
        tx.finish(Ok(()), "test").await.unwrap();

        let links = db.list_all_links().await.unwrap();
        assert_eq!(links[0].status, LinkStatus::Applied, "rolled back");
    }

    // ── delete_link_if_deleted ─────────────────────────────────────────────

    #[tokio::test]
    async fn delete_link_if_deleted_removes_only_a_deleted_record() {
        let (_f, db) = tmp_db().await;
        let deleted = claimed_link("node-b1", LinkStatus::Deleted);
        db.add_link(deleted.clone()).await.unwrap();
        assert!(db.delete_link_if_deleted(&deleted).await.unwrap());
        assert!(db.list_all_links().await.unwrap().is_empty());
        assert!(!db.delete_link_if_deleted(&deleted).await.unwrap());
    }

    #[tokio::test]
    async fn delete_link_if_deleted_keeps_a_live_record() {
        let (_f, db) = tmp_db().await;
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
