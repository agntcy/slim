// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Thread-safe session list for managing active SLIM channels.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use slim_auth::auth_provider::{AuthProvider, AuthVerifier};
use slim_service::app::App;
use slim_session::context::SessionContext;
use slim_session::session_controller::{CloseMode, SessionController};
use slim_session::{AppChannelReceiver, SessionError};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

/// Per-channel state: the SLIM session handle and its event monitor task.
struct Channel {
    session: Weak<SessionController>,
    monitor: JoinHandle<()>,
}

/// Thread-safe list of active sessions (channels) managed by the channel manager.
#[derive(Default)]
pub struct SessionsList {
    channels: RwLock<HashMap<String, Channel>>,
}

impl SessionsList {
    /// Create a new empty sessions list
    pub fn new() -> Self {
        Self {
            channels: RwLock::new(HashMap::new()),
        }
    }

    /// add a session. checks existence and inserts under a single write lock.
    /// Spawns a background event monitor for the session.
    /// Returns `Ok(())` if inserted, `Err` if the channel already exists.
    pub async fn add_session(
        &self,
        channel_name: String,
        ctx: SessionContext,
    ) -> anyhow::Result<()> {
        let mut channels = self.channels.write().await;
        if channels.contains_key(&channel_name) {
            anyhow::bail!("channel {} already exists", channel_name);
        }
        let (session, rx) = ctx.into_parts();
        let monitor = spawn_session_event_monitor(channel_name.clone(), rx);
        channels.insert(channel_name, Channel { session, monitor });
        Ok(())
    }

    /// Get the session controller by channel name
    pub async fn get_session(&self, channel_name: &str) -> Option<Arc<SessionController>> {
        let channels = self.channels.read().await;
        channels.get(channel_name).and_then(|c| c.session.upgrade())
    }

    /// Remove and delete a session by channel name: aborts the monitor,
    /// deletes the SLIM session, and removes it from the map.
    pub async fn remove_session(
        &self,
        channel_name: &str,
        app: &App<AuthProvider, AuthVerifier>,
    ) -> anyhow::Result<()> {
        let session = self
            .take_channel(channel_name)
            .await
            .ok_or_else(|| anyhow::anyhow!("channel {channel_name} not found"))?;

        let s = session
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("session already closed"))?;
        let completion = app
            .delete_session(&s)
            .map_err(|e| anyhow::anyhow!("failed to delete session for {channel_name}: {e}"))?;

        match tokio::time::timeout(std::time::Duration::from_secs(5), completion).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                warn!(channel = %channel_name, "Session deletion completed with error: {e}");
                Ok(())
            }
            Err(_) => {
                warn!(channel = %channel_name, "Session deletion did not complete in time");
                Ok(())
            }
        }
    }

    /// List all channel names
    pub async fn list_channel_names(&self) -> Vec<String> {
        let channels = self.channels.read().await;
        channels.keys().cloned().collect()
    }

    /// Delete all sessions from SLIM (used on shutdown when persistence is disabled
    /// or `delete-sessions-on-shutdown` is true).
    pub async fn delete_all(&self, app: &App<AuthProvider, AuthVerifier>) {
        for name in self.list_channel_names().await {
            match self.remove_session(&name, app).await {
                Ok(()) => info!(channel = %name, "Session deleted"),
                Err(e) => warn!("{e}"),
            }
        }
    }

    /// Close all sessions gracefully (send Offline) without deleting them from
    /// the persistence store. Use this on clean shutdown when sessions should be
    /// restored on next startup (`delete-sessions-on-shutdown: false`).
    pub async fn close_all(&self) {
        for name in self.list_channel_names().await {
            let Some(weak) = self.take_channel(&name).await else {
                continue;
            };
            let Some(session) = weak.upgrade() else {
                continue;
            };
            match session.close_with_mode(CloseMode::Soft).await {
                Ok(completion) => {
                    match tokio::time::timeout(std::time::Duration::from_secs(5), completion).await
                    {
                        Ok(Ok(())) => info!(channel = %name, "Session closed gracefully"),
                        Ok(Err(e)) => {
                            warn!(channel = %name, "Session close completed with error: {e}")
                        }
                        Err(_) => {
                            warn!(channel = %name, "Timed out waiting for session close confirmation")
                        }
                    }
                }
                Err(e) => warn!(channel = %name, "Failed to close session: {e}"),
            }
        }
    }

    /// Remove a channel from the map and abort its monitor, returning the session weak ref.
    async fn take_channel(&self, channel_name: &str) -> Option<Weak<SessionController>> {
        let mut channels = self.channels.write().await;
        channels.remove(channel_name).map(|ch| {
            ch.monitor.abort();
            ch.session
        })
    }
}

/// Spawn a background task that monitors a session for events.
///
/// The task reads from the `AppChannelReceiver` in a loop, dispatching each event
/// to the appropriate handler.
fn spawn_session_event_monitor(channel_name: String, mut rx: AppChannelReceiver) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Some(Ok(_msg)) => {
                    // Application-level data message received on the channel.
                    // The channel manager does not process data messages.
                    debug!(channel = %channel_name, "Received data message (ignored)");
                }
                Some(Err(e)) => {
                    if !handle_session_error(&channel_name, &e) {
                        break;
                    }
                }
                None => {
                    // Channel closed — session was dropped
                    info!(channel = %channel_name, "Session channel closed");
                    break;
                }
            }
        }
    })
}

/// Handle a session error from the event monitor.
/// Returns `true` if the monitor should continue, `false` if it should stop.
fn handle_session_error(channel_name: &str, error: &SessionError) -> bool {
    match error {
        SessionError::ParticipantDisconnected(name) => {
            info!(
                channel = %channel_name,
                participant = %name,
                "Participant disconnected from channel"
            );
            true
        }
        SessionError::ReceiveTimeout => {
            // Timeout — continue listening
            true
        }
        // A message was dropped; the session is still open
        SessionError::DecryptionFailed { .. } => true,
        _ => {
            // Fatal session error — stop the monitor
            error!(
                channel = %channel_name,
                error = %error,
                "Session monitor stopped"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slim_datapath::api::ProtoName as DatapathName;

    // ── handle_session_error ─────────────────────────────────────────────

    #[test]
    fn test_participant_disconnected_continues() {
        let name = DatapathName::from_strings(["org", "ns", "participant"]);
        let err = SessionError::ParticipantDisconnected(name);
        assert!(handle_session_error("test/channel/1", &err));
    }

    #[test]
    fn test_receive_timeout_continues() {
        assert!(handle_session_error(
            "test/channel/1",
            &SessionError::ReceiveTimeout
        ));
    }

    #[test]
    fn test_decryption_failed_continues_and_a_closed_session_stops() {
        let err = SessionError::DecryptionFailed {
            sender: Box::new(DatapathName::from_strings(["org", "ns", "participant"]).with_id(1)),
            message_id: 1,
            suppressed: 0,
            cause: Box::new(SessionError::SessionClosed),
        };
        assert!(handle_session_error("test/channel/1", &err));
        assert!(!handle_session_error(
            "test/channel/1",
            &SessionError::SessionClosed
        ));
    }

    #[tokio::test]
    async fn the_monitor_runs_on_after_a_dropped_message() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let monitor = spawn_session_event_monitor("test/channel/1".to_string(), rx);

        tx.send(Err(SessionError::DecryptionFailed {
            sender: Box::new(DatapathName::from_strings(["org", "ns", "participant"]).with_id(1)),
            message_id: 1,
            suppressed: 0,
            cause: Box::new(SessionError::SessionClosed),
        }))
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            !monitor.is_finished(),
            "the monitor ended on a dropped message"
        );

        tx.send(Err(SessionError::SessionClosed)).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), monitor)
            .await
            .expect("a closed session stops the monitor")
            .unwrap();
    }

    // ── Helper: create a dummy SessionContext for testing ────────────────

    /// Build a `SessionContext` backed by a dead `Weak` and a real channel.
    fn dummy_session() -> SessionContext {
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        SessionContext {
            session: std::sync::Weak::new(),
            rx,
        }
    }

    #[tokio::test]
    async fn test_add_session_success() {
        let sessions = SessionsList::new();
        assert!(
            sessions
                .add_session("a/b/c".into(), dummy_session())
                .await
                .is_ok()
        );
        // get_session returns None because the Weak can't upgrade (no strong ref)
        assert!(sessions.get_session("a/b/c").await.is_none());
    }

    #[tokio::test]
    async fn test_add_session_duplicate_returns_error() {
        let sessions = SessionsList::new();
        sessions
            .add_session("a/b/c".into(), dummy_session())
            .await
            .unwrap();
        let err = sessions.add_session("a/b/c".into(), dummy_session()).await;
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("already exists"));
        // Only one channel should exist
        assert_eq!(sessions.list_channel_names().await.len(), 1);
    }

    #[tokio::test]
    async fn test_insert_multiple_channels() {
        let sessions = SessionsList::new();
        sessions
            .add_session("ch/1/a".into(), dummy_session())
            .await
            .unwrap();
        sessions
            .add_session("ch/2/b".into(), dummy_session())
            .await
            .unwrap();
        sessions
            .add_session("ch/3/c".into(), dummy_session())
            .await
            .unwrap();
        assert_eq!(sessions.list_channel_names().await.len(), 3);
    }

    #[tokio::test]
    async fn test_new_sessions_list_is_empty() {
        let sessions = SessionsList::new();
        assert!(sessions.list_channel_names().await.is_empty());
    }

    #[tokio::test]
    async fn test_default_sessions_list_is_empty() {
        let sessions = SessionsList::default();
        assert!(sessions.list_channel_names().await.is_empty());
    }

    #[tokio::test]
    async fn test_get_nonexistent_session() {
        let sessions = SessionsList::new();
        assert!(sessions.get_session("nonexistent").await.is_none());
    }
}
