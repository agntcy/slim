// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! A `did:key` identity is its key, and its tokens are proofs that expire: a group
//! outlives the token each member joined with. Here the tokens last a few seconds, so
//! the credentials in the group's tree lapse while the session runs, and the members
//! keep working: a lapsed member sends, a new member joins and the moderator removes a
//! member while its own credential is lapsed.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::Serialize;
use slim_auth::auth_provider::{AuthProvider, AuthVerifier};
use slim_auth::errors::AuthError;
use slim_auth::identity_binding::IdentityBinding;
use slim_auth::identity_claims::IdentityClaims;
use slim_auth::jwt::{KeyData, SignerJwt};
use slim_auth::traits::{ExportedIdentity, Signer, TokenProvider};
use slim_config::auth::app_auth::AuthConfig;
use slim_config::auth::identity::{IdentityProviderConfig, IdentityVerifierConfig};
use slim_config::auth::jwt::{Claims, Config as JwtConfig};
use slim_datapath::api::ProtoName as Name;
use slim_service::{Service, SlimHeaderFlags};
use slim_session::session_config::MlsSettings;
use slim_session::{Notification, SessionConfig, SessionError};
use slim_testing::build_client_service;
use slim_testing::common::{reserve_local_port, run_slim_node};
use slim_testing::keys::{ed25519_jwk_x_of, ed25519_jwks_of, ed25519_pem_of_seed};

/// How long a token is valid, past the 60 s leeway the verifier allows for `exp`.
const TOKEN_LIFE: Duration = Duration::from_secs(5);
const LEEWAY: u64 = 60;

/// The tokens of a `did:key` signer, each good for [`TOKEN_LIFE`] and then expired: the
/// signer's own would last an hour.
#[derive(Clone)]
struct ShortLived(SignerJwt);

#[derive(Serialize)]
struct TokenClaims {
    iss: String,
    sub: String,
    iat: u64,
    exp: u64,
    pubkey: String,
}

impl TokenProvider for ShortLived {
    async fn initialize(&mut self) -> Result<(), AuthError> {
        TokenProvider::initialize(&mut self.0).await
    }

    fn get_token(&self) -> Result<String, AuthError> {
        let did_key = self.0.get_id()?;
        let (_, public_key) = self.0.get_signature_keys()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        self.0.sign(&TokenClaims {
            iss: did_key.clone(),
            sub: did_key,
            iat: now,
            exp: now + TOKEN_LIFE.as_secs() - LEEWAY,
            pubkey: IdentityClaims::encode_public_key(&public_key),
        })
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

    async fn set_signature_keys(&mut self, sk: Vec<u8>, pk: Vec<u8>) -> Result<(), AuthError> {
        self.0.set_signature_keys(sk, pk).await
    }

    fn export_identity(&self) -> Result<Option<ExportedIdentity>, AuthError> {
        self.0.export_identity()
    }

    fn holds_long_term_signing_key(&self) -> Result<bool, AuthError> {
        self.0.holds_long_term_signing_key()
    }

    fn with_restored_identity(self, identity: ExportedIdentity) -> Result<Self, AuthError> {
        Ok(Self(self.0.with_restored_identity(identity)?))
    }
}

/// A `did:key` identity from the PEM of its key, trusting the keys of `jwks`. The
/// verifier is the one `create_app_with_did_key` builds, or with `strict` the same
/// without the allowance for expired credentials of group members.
fn did_key_identity(
    name: &Name,
    pem: &str,
    jwks: &str,
    strict: bool,
) -> (AuthProvider, AuthVerifier) {
    let (provider, verifier) = AuthConfig::Jwt {
        private_key: KeyData::Data(pem.to_string()),
        trusted_keys: KeyData::Data(jwks.to_string()),
    }
    .to_validated_identity_configs(&name.to_string())
    .unwrap();
    let (IdentityProviderConfig::Jwt(provider), IdentityVerifierConfig::Jwt(verifier)) =
        (provider, verifier)
    else {
        panic!("a did:key identity is a JWT one");
    };
    let verifier = if strict {
        JwtConfig::new(Claims::default(), TOKEN_LIFE, verifier.key().clone())
            .with_subject_binding(IdentityBinding::from_env())
    } else {
        verifier
    };
    (
        AuthProvider::custom(ShortLived(provider.get_provider().unwrap())),
        IdentityVerifierConfig::Jwt(verifier)
            .build_auth_verifier()
            .unwrap(),
    )
}

/// What the receivers of an app collected: the payloads, and why messages could not be
/// decrypted.
#[derive(Clone, Default)]
struct Inbox {
    messages: Arc<Mutex<Vec<String>>>,
    dropped: Arc<Mutex<Vec<String>>>,
}

impl Inbox {
    fn collect(&self, ctx: slim_session::context::SessionContext) {
        let this = self.clone();
        ctx.spawn_receiver(move |mut rx, _session| async move {
            while let Some(received) = rx.recv().await {
                match received {
                    Ok(msg) => {
                        if let Some(slim_datapath::api::ProtoPublishType(publish)) =
                            msg.message_type.as_ref()
                            && let Ok(payload) = publish.get_payload().as_application_payload()
                            && let Ok(text) = String::from_utf8(payload.blob.to_vec())
                        {
                            this.messages.lock().push(text);
                        }
                    }
                    Err(e @ SessionError::DecryptionFailed { .. }) => {
                        this.dropped
                            .lock()
                            .push(display_error_chain::DisplayErrorChain::new(&e).to_string());
                    }
                    Err(_) => {}
                }
            }
        });
    }

    async fn gets(&self, expected: &str) {
        let poll = async {
            while !self.messages.lock().iter().any(|m| m == expected) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(10), poll)
            .await
            .is_err()
        {
            panic!("no {expected:?}; got {:?}", self.messages.lock());
        }
    }

    fn has(&self, message: &str) -> bool {
        self.messages.lock().iter().any(|m| m == message)
    }
}

struct Peer {
    name: Name,
    app: slim_service::app::App<AuthProvider, AuthVerifier>,
    conn: u64,
    inbox: Inbox,
    session:
        Arc<Mutex<Option<std::sync::Weak<slim_session::session_controller::SessionController>>>>,
    _service: Service,
}

impl Peer {
    async fn start(port: u16, name: &str, pem: &str, jwks: &str, strict: bool) -> Peer {
        let name = Name::from_strings(["org", "ns", name]);
        let (provider, verifier) = did_key_identity(&name, pem, jwks, strict);
        let service = build_client_service(port, &name);
        let (app, mut rx) = service
            .create_app(&name, provider, verifier)
            .await
            .expect("failed to create app");
        service.run().await.expect("failed to run service");
        let conn = service
            .get_connection_id(&service.config().dataplane_clients()[0].endpoint)
            .expect("no connection id");
        app.subscribe(&name, Some(conn))
            .await
            .expect("failed to subscribe");

        let inbox = Inbox::default();
        let session = Arc::new(Mutex::new(None));
        let (sink, handle) = (inbox.clone(), session.clone());
        tokio::spawn(async move {
            while let Some(Ok(Notification::NewSession(ctx))) = rx.recv().await {
                *handle.lock() = Some(ctx.session().clone());
                sink.collect(ctx);
            }
        });
        Peer {
            name,
            app,
            conn,
            inbox,
            session,
            _service: service,
        }
    }

    fn session(&self) -> Arc<slim_session::session_controller::SessionController> {
        self.session
            .lock()
            .as_ref()
            .and_then(|s| s.upgrade())
            .expect("the peer has no session")
    }

    /// Publish `message` and wait for it to be acknowledged.
    async fn says(&self, channel: &Name, message: &str) -> Result<(), SessionError> {
        self.session()
            .publish_with_flags(
                channel,
                SlimHeaderFlags::new(10, None, None, None, None),
                message.as_bytes().to_vec(),
                None,
                None,
            )
            .await?
            .await
    }
}

/// A node, and the keys of the four peers that can be started on it.
struct Network {
    port: u16,
    pems: Vec<String>,
    jwks: String,
}

impl Network {
    async fn start() -> Network {
        slim_config::tls::provider::initialize_crypto_provider();
        let port = reserve_local_port();
        tokio::spawn(async move {
            let _ = run_slim_node(port).await;
        });
        tokio::time::sleep(Duration::from_millis(500)).await;

        let pems: Vec<String> = ["01", "02", "03", "04"]
            .iter()
            .map(|seed| ed25519_pem_of_seed(&seed.repeat(32)))
            .collect();
        let xs: Vec<String> = pems.iter().map(|pem| ed25519_jwk_x_of(pem)).collect();
        let jwks = ed25519_jwks_of(&xs.iter().map(String::as_str).collect::<Vec<_>>());
        Network { port, pems, jwks }
    }

    async fn peer(&self, name: &str, key: usize, strict: bool) -> Peer {
        Peer::start(self.port, name, &self.pems[key], &self.jwks, strict).await
    }
}

/// A moderator's multicast session with MLS, and the `members` it invited.
async fn group(
    moderator: &Peer,
    channel: &Name,
    members: &[&Peer],
    max_retries: u32,
) -> Arc<slim_session::session_controller::SessionController> {
    let (session_ctx, completion) = moderator
        .app
        .create_session(
            SessionConfig {
                session_type: slim_datapath::api::ProtoSessionType::Multicast,
                max_retries: Some(max_retries),
                interval: Some(Duration::from_millis(500)),
                mls_settings: Some(MlsSettings::default()),
                initiator: true,
                metadata: Default::default(),
            },
            channel.clone(),
            None,
        )
        .await
        .expect("failed to create session");
    completion.await.expect("session establishment failed");
    let session = session_ctx.session_arc().expect("no session arc");
    *moderator.session.lock() = Some(session_ctx.session().clone());
    moderator.inbox.collect(session_ctx);

    for member in members {
        invite(moderator, &session, member).await;
    }
    session
}

async fn invite(
    moderator: &Peer,
    session: &slim_session::session_controller::SessionController,
    member: &Peer,
) {
    moderator
        .app
        .set_route(&member.name, moderator.conn)
        .await
        .expect("failed to set route");
    session
        .invite_participant(&member.name)
        .await
        .expect("invite failed")
        .await
        .expect("the member could not be invited");
}

/// Every credential in a group's tree is expired after this.
async fn let_the_credentials_lapse() {
    tokio::time::sleep(TOKEN_LIFE + Duration::from_secs(1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_works_after_the_credentials_of_its_members_lapsed() {
    let network = Network::start().await;
    let channel = Name::from_strings(["channel", "did", "key"]);
    let moderator = network.peer("moderator", 0, false).await;
    let alice = network.peer("alice", 1, false).await;
    let bob = network.peer("bob", 2, false).await;
    let session = group(&moderator, &channel, &[&alice, &bob], 10).await;

    moderator.says(&channel, "before").await.unwrap();
    alice.inbox.gets("before").await;
    bob.inbox.gets("before").await;

    let_the_credentials_lapse().await;

    // A member whose credential lapsed sends, and the others decrypt.
    alice.says(&channel, "from a lapsed member").await.unwrap();
    moderator.inbox.gets("from a lapsed member").await;
    bob.inbox.gets("from a lapsed member").await;

    // A member joins a group whose members all lapsed, through a moderator that lapsed.
    let carol = network.peer("carol", 3, false).await;
    invite(&moderator, &session, &carol).await;
    moderator.says(&channel, "to a new member").await.unwrap();
    carol.inbox.gets("to a new member").await;
    carol.says(&channel, "from the new member").await.unwrap();
    alice.inbox.gets("from the new member").await;

    // The moderator removes a member with a credential that has lapsed, and the commit
    // is accepted by the members that are left.
    session
        .remove_participant(&bob.name)
        .await
        .expect("remove failed")
        .await
        .expect("a member could not be removed by a lapsed moderator");
    moderator.says(&channel, "after the removal").await.unwrap();
    alice.inbox.gets("after the removal").await;
    carol.inbox.gets("after the removal").await;
    assert!(!bob.inbox.has("after the removal"));

    for peer in [&moderator, &alice, &carol] {
        assert_eq!(
            *peer.inbox.dropped.lock(),
            Vec::<String>::new(),
            "a message was not decrypted"
        );
    }
}

/// A member whose verifier refuses expired credentials cannot read a lapsed member, and
/// its application is told why. The sender is not: its publish completes, though that
/// member never acknowledged the message.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_refuses_lapsed_credentials_says_why_it_drops_a_message() {
    let network = Network::start().await;
    let channel = Name::from_strings(["channel", "did", "strict"]);
    let moderator = network.peer("moderator", 0, false).await;
    let alice = network.peer("alice", 1, false).await;
    let strict = network.peer("strict", 2, true).await;
    group(&moderator, &channel, &[&alice, &strict], 2).await;

    moderator.says(&channel, "before").await.unwrap();
    strict.inbox.gets("before").await;

    let_the_credentials_lapse().await;

    let sent = alice.says(&channel, "from a lapsed member").await;
    moderator.inbox.gets("from a lapsed member").await;

    let poll = async {
        while strict.inbox.dropped.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), poll)
        .await
        .expect("the member that refuses lapsed credentials was not told");
    let reasons = strict.inbox.dropped.lock().clone();
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("could not get subject from token")),
        "{reasons:?}"
    );
    assert!(!strict.inbox.has("from a lapsed member"));
    assert!(sent.is_ok(), "{sent:?}");
}
