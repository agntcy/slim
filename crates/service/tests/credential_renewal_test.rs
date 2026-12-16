// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Groups whose members' tokens expire after a few seconds.
//!
//! A shared-secret verifier accepts a token for `LIFETIME` after it was made, and the group
//! tree holds the token each member joined with. Without renewal the group stops admitting
//! members once the first leaf is older than that; with it every member replaces its
//! credential before then, so the group lasts for several lifetimes. A member that does not
//! renew is removed by the moderator before its leaf lapses, which the group could not do
//! afterwards.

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
    secret_for(id, LIFETIME)
}

fn secret_for(id: &str, lifetime: Duration) -> SharedSecret {
    SharedSecret::builder(id, TEST_VALID_SECRET)
        .validity_window(lifetime)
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
    connect_for(port, name, provider, LIFETIME).await
}

/// A member whose tokens, and those it accepts, are valid for `lifetime`.
async fn connect_for<P>(port: u16, name: &str, provider: P, lifetime: Duration) -> Member<P>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
{
    let name = Name::from_strings(["org", "ns", name]);
    let service = build_client_service(port, &name);
    let (app, notifications) = service
        .create_app(
            &name,
            provider,
            secret_for(name.str_components().2, lifetime),
        )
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
    try_publish(session, channel, message)
        .await
        .expect("publish failed");
}

async fn try_publish(
    session: &SessionController,
    channel: &Name,
    message: &str,
) -> Result<(), slim_session::SessionError> {
    session
        .publish_with_flags(
            channel,
            SlimHeaderFlags::new(10, None, None, None, None),
            message.as_bytes().to_vec(),
            None,
            None,
        )
        .await
        .map(|_| ())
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

    /// Publish `message` until every other inbox has it, if that happens within `timeout`. A
    /// message that is in flight while its sender or a receiver is rejoined can be lost.
    async fn publish_until_delivered(
        &self,
        channel: &Name,
        others: &[&Inbox],
        message: &str,
        timeout: Duration,
    ) -> bool {
        let session = self.session.lock().clone().expect("no session yet");
        tokio::time::timeout(timeout, async {
            for attempt in 0.. {
                let text = format!("{message}-{attempt}");
                let _ = try_publish(&session, channel, &text).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
                if others.iter().all(|inbox| inbox.has(&text)) {
                    return;
                }
            }
        })
        .await
        .is_ok()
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
        let others: Vec<&Inbox> = (0..inboxes.len())
            .filter(|receiver| *receiver != sender)
            .map(|receiver| inboxes[receiver])
            .collect();
        assert!(
            inboxes[sender]
                .publish_until_delivered(&channel, &others, name, Duration::from_secs(10))
                .await,
            "{name} never reached the others"
        );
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
    let mut a = connect(port, "a", secret("a")).await;
    let mut b = connect(port, "b", secret("b")).await;
    Inbox::default().listen(a.notifications.take().unwrap());
    Inbox::default().listen(b.notifications.take().unwrap());

    // As in the test of the moderator on its own: nobody is left to be removed, so the
    // moderator's own credential is the one that lapses.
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

    assert!(
        invite(&session, &moderator, &b.name).await.is_err(),
        "a lapsed credential was accepted, so this scenario does not show the failure"
    );
}

/// Seconds until `name` is no longer a participant of `session`, if it is within `timeout`.
async fn removed_after(
    session: &SessionController,
    name: &Name,
    timeout: Duration,
) -> Option<Duration> {
    let start = tokio::time::Instant::now();
    tokio::time::timeout(timeout, async {
        loop {
            let participants = session.participants_list().await.unwrap_or_default();
            if participants.iter().all(|(n, _)| !n.match_prefix(name)) {
                return start.elapsed();
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_does_not_renew_is_removed_before_its_credential_lapses() {
    // Long enough that the renewals of the member that does renew are over before the
    // other one is removed, which is a quarter of its margin before its credential lapses.
    let lifetime = Duration::from_secs(30);
    let port = start_node().await;
    let channel = Name::from_strings(["channel", "renewal", "unrenewed"]);
    let moderator = connect_for(
        port,
        "moderator",
        secret_for("moderator", lifetime),
        lifetime,
    )
    .await;
    let mut a = connect_for(port, "a", NeverRenews(secret_for("a", lifetime)), lifetime).await;
    let mut b = connect_for(port, "b", secret_for("b", lifetime), lifetime).await;
    let mut c = connect_for(port, "c", secret_for("c", lifetime), lifetime).await;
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
    let joined = tokio::time::Instant::now();

    let removed = removed_after(&session, &a.name, lifetime * 2)
        .await
        .expect("the member that does not renew was never removed");
    assert!(
        joined.elapsed() < lifetime,
        "removed after {removed:?}, when its credential had lapsed"
    );

    // The group still admits members and works, which it would not with a lapsed leaf in it.
    invite(&session, &moderator, &c.name)
        .await
        .expect("a member can join once the one that did not renew is gone");
    publish(&session, &channel, "after").await;
    assert!(inbox_b.wait_for("after", Duration::from_secs(10)).await);
    assert!(inbox_c.wait_for("after", Duration::from_secs(10)).await);
    inbox_b.publish(&channel, "from-b").await;
    assert!(inbox_c.wait_for("from-b", Duration::from_secs(10)).await);
    assert!(
        !inbox_a.has("after"),
        "the member that was removed still receives the messages of the group"
    );
}
