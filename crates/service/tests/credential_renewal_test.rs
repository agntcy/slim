// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Groups whose members' tokens expire after a few seconds.
//!
//! A shared-secret verifier accepts a token for `LIFETIME` after it was made, and the group
//! tree holds the token each member joined with. Without renewal the group stops admitting
//! members once the first leaf is older than that; with it every member replaces its
//! credential before then, so the group lasts for several lifetimes.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use slim_auth::errors::AuthError;
use slim_auth::shared_secret::SharedSecret;
use slim_auth::traits::TokenProvider;
use slim_datapath::api::{ProtoName as Name, ProtoSessionType};
use slim_service::app::App;
use slim_service::{Service, SlimHeaderFlags};
use slim_session::session_config::MlsSettings;
use slim_session::session_controller::SessionController;
use slim_session::{Notification, SessionConfig};
use slim_testing::build_client_service;
use slim_testing::common::{reserve_local_port, run_slim_node};
use slim_testing::utils::TEST_VALID_SECRET;

const LIFETIME: Duration = Duration::from_secs(12);

fn secret(id: &str) -> SharedSecret {
    SharedSecret::builder(id, TEST_VALID_SECRET)
        .validity_window(LIFETIME)
        .build()
        .unwrap()
}

/// The same tokens as a [`SharedSecret`], but it does not say when they expire, so its
/// credentials are never renewed.
#[derive(Clone)]
struct NeverRenews(SharedSecret);

impl TokenProvider for NeverRenews {
    async fn initialize(&mut self) -> Result<(), AuthError> {
        Ok(())
    }

    fn get_token(&self) -> Result<String, AuthError> {
        self.0.get_token()
    }

    fn get_id(&self) -> Result<String, AuthError> {
        self.0.get_id()
    }

    fn get_signature_keys(&self) -> Result<(Vec<u8>, Vec<u8>), AuthError> {
        self.0.get_signature_keys()
    }

    fn mls_signature_keys_installed(&self) -> Result<bool, AuthError> {
        self.0.mls_signature_keys_installed()
    }

    async fn set_signature_keys(
        &mut self,
        private_key: Vec<u8>,
        public_key: Vec<u8>,
    ) -> Result<(), AuthError> {
        self.0.set_signature_keys(private_key, public_key).await
    }
}

type Notifications = tokio::sync::mpsc::Receiver<Result<Notification, slim_session::SessionError>>;

struct Member<P: TokenProvider + Send + Sync + Clone + 'static> {
    name: Name,
    app: App<P, SharedSecret>,
    notifications: Option<Notifications>,
    conn: u64,
    _service: Service,
}

async fn start_node() -> u16 {
    let port = reserve_local_port();
    tokio::spawn(async move {
        let _ = run_slim_node(port).await;
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    port
}

async fn connect<P>(port: u16, name: &str, provider: P) -> Member<P>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
{
    let name = Name::from_strings(["org", "ns", name]);
    let service = build_client_service(port, &name);
    let (app, notifications) = service
        .create_app(&name, provider, secret(&name.str_components().2))
        .await
        .expect("failed to create app");
    service.run().await.expect("failed to run service");
    let conn = service
        .get_connection_id(&service.config().dataplane_clients()[0].endpoint)
        .expect("no connection id");
    app.subscribe(&name, Some(conn))
        .await
        .expect("failed to subscribe");
    Member {
        name,
        app,
        notifications: Some(notifications),
        conn,
        _service: service,
    }
}

/// What a member has received, and the session it can publish on.
#[derive(Clone, Default)]
struct Inbox {
    messages: Arc<Mutex<Vec<String>>>,
    session: Arc<Mutex<Option<Arc<SessionController>>>>,
}

async fn publish(session: &SessionController, channel: &Name, message: &str) {
    session
        .publish_with_flags(
            channel,
            SlimHeaderFlags::new(10, None, None, None, None),
            message.as_bytes().to_vec(),
            None,
            None,
        )
        .await
        .expect("publish failed");
}

impl Inbox {
    fn has(&self, message: &str) -> bool {
        self.messages.lock().iter().any(|m| m == message)
    }

    async fn wait_for(&self, message: &str, timeout: Duration) -> bool {
        tokio::time::timeout(timeout, async {
            while !self.has(message) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok()
    }

    async fn publish(&self, channel: &Name, message: &str) {
        let session = self.session.lock().clone().expect("no session yet");
        publish(&session, channel, message).await;
    }

    /// Take the sessions this member is invited to, and note what they deliver.
    fn listen(&self, mut notifications: Notifications) {
        let inbox = self.clone();
        tokio::spawn(async move {
            while let Some(Ok(Notification::NewSession(ctx))) = notifications.recv().await {
                *inbox.session.lock() = ctx.session_arc();
                let sink = inbox.messages.clone();
                ctx.spawn_receiver(move |mut rx, _weak| async move {
                    while let Some(received) = rx.recv().await {
                        if let Ok(msg) = received
                            && let Some(slim_datapath::api::ProtoPublishType(publish)) =
                                msg.message_type.as_ref()
                            && let Ok(payload) = publish.get_payload().as_application_payload()
                            && let Ok(text) = String::from_utf8(payload.blob.to_vec())
                        {
                            sink.lock().push(text);
                        }
                    }
                });
            }
        });
    }
}

fn session_config() -> SessionConfig {
    SessionConfig {
        session_type: ProtoSessionType::Multicast,
        max_retries: Some(4),
        interval: Some(Duration::from_millis(500)),
        mls_settings: Some(MlsSettings::default()),
        initiator: true,
        metadata: Default::default(),
    }
}

/// The group's moderator, with its session on `channel`.
async fn moderate<P>(moderator: &Member<P>, channel: &Name) -> Arc<SessionController>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
{
    let (context, done) = moderator
        .app
        .create_session(session_config(), channel.clone(), None)
        .await
        .expect("failed to create session");
    done.await.expect("session establishment failed");
    context.session_arc().expect("no session")
}

async fn invite<P>(
    session: &SessionController,
    moderator: &Member<P>,
    member: &Name,
) -> Result<(), String>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
{
    moderator
        .app
        .set_route(member, moderator.conn)
        .await
        .map_err(|e| e.to_string())?;
    let done = session
        .invite_participant(member)
        .await
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(Duration::from_secs(20), done).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("the invite did not complete".to_string()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_keeps_working_for_several_credential_lifetimes() {
    let port = start_node().await;
    let channel = Name::from_strings(["channel", "renewal", "group"]);
    let moderator = connect(port, "moderator", secret("moderator")).await;
    let mut a = connect(port, "a", secret("a")).await;
    let mut b = connect(port, "b", secret("b")).await;
    let mut c = connect(port, "c", secret("c")).await;

    let (inbox_a, inbox_b, inbox_c) = (Inbox::default(), Inbox::default(), Inbox::default());
    inbox_a.listen(a.notifications.take().unwrap());
    inbox_b.listen(b.notifications.take().unwrap());
    inbox_c.listen(c.notifications.take().unwrap());

    let session = moderate(&moderator, &channel).await;
    invite(&session, &moderator, &a.name)
        .await
        .expect("invite a");
    invite(&session, &moderator, &b.name)
        .await
        .expect("invite b");

    // The moderator publishes every two seconds for three lifetimes. A third member joins
    // after the first has passed, to a tree whose credentials were all made before it.
    let mut published = vec![];
    let mut joined_c_at = None;
    for i in 0..20 {
        let message = format!("m{i}");
        publish(&session, &channel, &message).await;
        published.push(message);
        if i == 8 {
            invite(&session, &moderator, &c.name)
                .await
                .expect("a member can join once the first credentials have lapsed");
            joined_c_at = Some(published.len());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    for message in &published {
        assert!(
            inbox_a.wait_for(message, Duration::from_secs(10)).await,
            "a missed {message}"
        );
        assert!(
            inbox_b.wait_for(message, Duration::from_secs(10)).await,
            "b missed {message}"
        );
    }
    for message in &published[joined_c_at.unwrap()..] {
        assert!(
            inbox_c.wait_for(message, Duration::from_secs(10)).await,
            "c missed {message}"
        );
    }

    // After all the renewals, every member can still send to the others.
    let inboxes = [&inbox_a, &inbox_b, &inbox_c];
    for (sender, name) in [(0, "from-a"), (1, "from-b"), (2, "from-c")] {
        inboxes[sender].publish(&channel, name).await;
        for (receiver, inbox) in inboxes.iter().enumerate() {
            if receiver != sender {
                assert!(
                    inbox.wait_for(name, Duration::from_secs(10)).await,
                    "{name} was not delivered"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moderator_on_its_own_renews_its_credential() {
    let port = start_node().await;
    let channel = Name::from_strings(["channel", "renewal", "alone"]);
    let moderator = connect(port, "moderator", secret("moderator")).await;
    let mut a = connect(port, "a", secret("a")).await;
    let mut b = connect(port, "b", secret("b")).await;
    Inbox::default().listen(a.notifications.take().unwrap());
    Inbox::default().listen(b.notifications.take().unwrap());

    // The group exists once the first member joined. Without anyone else in it, the moderator's
    // is the only credential left to lapse.
    let session = moderate(&moderator, &channel).await;
    invite(&session, &moderator, &a.name)
        .await
        .expect("invite a");
    let removed = session.remove_participant(&a.name).await.expect("remove a");
    tokio::time::timeout(Duration::from_secs(20), removed)
        .await
        .expect("the removal did not complete")
        .expect("the removal failed");
    tokio::time::sleep(LIFETIME + LIFETIME / 2).await;

    invite(&session, &moderator, &b.name)
        .await
        .expect("the moderator's credential lapsed instead of being renewed");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_renewal_a_group_cannot_admit_a_member_once_a_credential_lapsed() {
    let port = start_node().await;
    let channel = Name::from_strings(["channel", "renewal", "control"]);
    let moderator = connect(port, "moderator", NeverRenews(secret("moderator"))).await;
    let mut a = connect(port, "a", NeverRenews(secret("a"))).await;
    let mut b = connect(port, "b", NeverRenews(secret("b"))).await;
    Inbox::default().listen(a.notifications.take().unwrap());
    Inbox::default().listen(b.notifications.take().unwrap());

    let session = moderate(&moderator, &channel).await;
    invite(&session, &moderator, &a.name)
        .await
        .expect("invite a");
    tokio::time::sleep(LIFETIME + LIFETIME / 2).await;

    assert!(
        invite(&session, &moderator, &b.name).await.is_err(),
        "a lapsed credential was accepted, so this scenario does not show the failure"
    );
}
