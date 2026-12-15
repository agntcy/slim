// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! A group outlives the credentials its members joined with. A verifier that
//! rejects expired tokens can still take a new member into such a group, as long
//! as the new member's own credential is current.

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use slim_auth::errors::AuthError;
use slim_auth::shared_secret::SharedSecret;
use slim_auth::traits::{TokenProvider, Verifier};
use slim_mls::mls::Mls;

const SECRET: &str = "a-shared-secret-of-at-least-32-characters-long";

/// Verifies like `SharedSecret`, except that the tokens of the members in `lapsed` are
/// expired, which `get_subject` and `verify_key_binding` refuse. With `lenient`, the
/// member variants accept them.
#[derive(Clone)]
struct Lapsing {
    inner: SharedSecret,
    lapsed: Arc<Mutex<HashSet<String>>>,
    lenient: bool,
}

impl Lapsing {
    fn current(&self, token: &str) -> Result<(), AuthError> {
        let subject = self.inner.get_subject(token)?;
        if self.lapsed.lock().contains(&subject) {
            return Err(AuthError::TokenInvalid);
        }
        Ok(())
    }
}

impl Verifier for Lapsing {
    async fn initialize(&mut self) -> Result<(), AuthError> {
        Ok(())
    }

    fn verify(&self, token: impl AsRef<str>) -> Result<(), AuthError> {
        self.current(token.as_ref())?;
        self.inner.verify(token)
    }

    fn get_claims<Claims>(&self, token: impl AsRef<str>) -> Result<Claims, AuthError>
    where
        Claims: DeserializeOwned + Send,
    {
        self.current(token.as_ref())?;
        self.inner.get_claims(token)
    }

    async fn get_public_key(&self, token: impl AsRef<str> + Send) -> Result<Vec<u8>, AuthError> {
        self.inner.get_public_key(token).await
    }

    fn get_subject(&self, token: impl AsRef<str>) -> Result<String, AuthError> {
        self.current(token.as_ref())?;
        self.inner.get_subject(token)
    }

    fn verify_key_binding(
        &self,
        token: impl AsRef<str>,
        public_key: &[u8],
    ) -> Result<(), AuthError> {
        self.current(token.as_ref())?;
        self.inner.verify_key_binding(token, public_key)
    }

    fn get_member_subject(&self, token: impl AsRef<str>) -> Result<String, AuthError> {
        if self.lenient {
            self.inner.get_subject(token)
        } else {
            self.get_subject(token)
        }
    }

    fn verify_member_key_binding(
        &self,
        token: impl AsRef<str>,
        public_key: &[u8],
    ) -> Result<(), AuthError> {
        if self.lenient {
            self.inner.verify_key_binding(token, public_key)
        } else {
            self.verify_key_binding(token, public_key)
        }
    }
}

struct Member {
    id: String,
    mls: Mls<SharedSecret, Lapsing>,
}

async fn member(name: &str, lapsed: &Arc<Mutex<HashSet<String>>>, lenient: bool) -> Member {
    let secret = SharedSecret::new(name, SECRET).unwrap();
    let verifier = Lapsing {
        inner: SharedSecret::new(name, SECRET).unwrap(),
        lapsed: lapsed.clone(),
        lenient,
    };
    let mut mls = Mls::new(secret.clone(), verifier);
    mls.initialize().await.unwrap();
    Member {
        id: secret.get_id().unwrap(),
        mls,
    }
}

/// Alice's group with Bob in it, and both of their credentials lapsed.
async fn lapsed_group(lenient: bool) -> (Member, Member, Arc<Mutex<HashSet<String>>>) {
    let lapsed = Arc::new(Mutex::new(HashSet::new()));
    let mut alice = member("alice", &lapsed, lenient).await;
    let mut bob = member("bob", &lapsed, lenient).await;
    alice.mls.create_group().unwrap();
    let added = alice
        .mls
        .add_member(&bob.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_welcome(&added.welcome_message).unwrap();
    lapsed.lock().extend([alice.id.clone(), bob.id.clone()]);
    (alice, bob, lapsed)
}

#[tokio::test]
async fn a_member_joins_a_group_whose_credentials_lapsed_when_the_verifier_allows_it() {
    let (mut alice, mut bob, lapsed) = lapsed_group(true).await;
    let mut carol = member("carol", &lapsed, true).await;

    let added = alice
        .mls
        .add_member(&carol.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_commit(&added.commit_message).unwrap();
    carol.mls.process_welcome(&added.welcome_message).unwrap();

    let sealed = alice.mls.encrypt_message(b"hello", vec![]).unwrap();
    let (opened, _) = carol.mls.decrypt_message(&sealed).unwrap();
    assert_eq!(opened, b"hello");
}

#[tokio::test]
async fn a_member_cannot_join_such_a_group_when_the_verifier_does_not_allow_it() {
    let (mut alice, _bob, lapsed) = lapsed_group(false).await;
    let carol = member("carol", &lapsed, false).await;

    let err = alice
        .mls
        .add_member(&carol.mls.generate_key_package().unwrap())
        .err()
        .expect("the member should be refused");
    assert!(err.to_string().contains("could not get subject"), "{err}");
}

#[tokio::test]
async fn a_new_member_with_a_lapsed_credential_is_still_refused() {
    let (mut alice, _bob, lapsed) = lapsed_group(true).await;
    let dave = member("dave", &lapsed, true).await;
    lapsed.lock().insert(dave.id.clone());

    assert!(
        alice
            .mls
            .add_member(&dave.mls.generate_key_package().unwrap())
            .is_err()
    );

    // The group is unaffected: a member with a current credential still joins.
    let erin = member("erin", &lapsed, true).await;
    alice
        .mls
        .add_member(&erin.mls.generate_key_package().unwrap())
        .unwrap();
}
