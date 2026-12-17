// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! A group outlives the credentials its members joined with. A verifier that
//! rejects expired tokens can still take a new member into such a group and
//! process the commits of a member whose credential expired, as long as every
//! credential that enters the group is current.
//!
//! One that does not accept a lapsed credential of a member cannot take the leaf out of the
//! group once it lapsed: nobody can be added or rejoined while it is in the tree, and the
//! members cannot process its removal. The leaf has to be removed before it lapses.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use slim_auth::errors::AuthError;
use slim_auth::shared_secret::SharedSecret;
use slim_auth::traits::{TokenProvider, Verifier};
use slim_mls::mls::Mls;

const SECRET: &str = "a-shared-secret-of-at-least-32-characters-long";

/// The tokens minted so far, and which of them have expired. A token minted after
/// [`Clock::lapse`] is current.
#[derive(Clone, Default)]
struct Clock {
    minted: Arc<Mutex<Vec<String>>>,
    lapsed: Arc<Mutex<HashSet<String>>>,
}

impl Clock {
    fn lapse(&self) {
        let minted = self.minted.lock().clone();
        self.lapsed.lock().extend(minted);
    }

    /// Lapse the tokens minted so far for the member `id`.
    fn lapse_member(&self, id: &str) {
        let prefix = format!("{id}:");
        let minted = self.minted.lock().clone();
        self.lapsed
            .lock()
            .extend(minted.into_iter().filter(|t| t.starts_with(&prefix)));
    }
}

/// Mints like `SharedSecret` and records every token for the [`Clock`]. While `stale`
/// is set, it hands out that token instead of a new one.
#[derive(Clone)]
struct Minting {
    inner: SharedSecret,
    clock: Clock,
    stale: Arc<Mutex<Option<String>>>,
}

impl TokenProvider for Minting {
    async fn initialize(&mut self) -> Result<(), AuthError> {
        Ok(())
    }

    fn get_token(&self) -> Result<String, AuthError> {
        if let Some(token) = self.stale.lock().clone() {
            return Ok(token);
        }
        let token = self.inner.get_token()?;
        self.clock.minted.lock().push(token.clone());
        Ok(token)
    }

    fn get_id(&self) -> Result<String, AuthError> {
        self.inner.get_id()
    }

    fn get_signature_keys(&self) -> Result<(Vec<u8>, Vec<u8>), AuthError> {
        self.inner.get_signature_keys()
    }

    fn mls_signature_keys_installed(&self) -> Result<bool, AuthError> {
        self.inner.mls_signature_keys_installed()
    }

    async fn set_signature_keys(
        &mut self,
        private_key: Vec<u8>,
        public_key: Vec<u8>,
    ) -> Result<(), AuthError> {
        self.inner.set_signature_keys(private_key, public_key).await
    }
}

/// Verifies like `SharedSecret`, except that the tokens the [`Clock`] has lapsed are
/// expired, which `get_subject` and `verify_key_binding` refuse. With `lenient`, the
/// member variants accept them.
#[derive(Clone)]
struct Lapsing {
    inner: SharedSecret,
    clock: Clock,
    lenient: bool,
}

impl Lapsing {
    fn current(&self, token: &str) -> Result<(), AuthError> {
        if self.clock.lapsed.lock().contains(token) {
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

    fn member_credential_expires_at(&self, token: impl AsRef<str>) -> Option<SystemTime> {
        self.inner.member_credential_expires_at(token)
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
    mls: Mls<Minting, Lapsing>,
}

async fn member(name: &str, clock: &Clock, lenient: bool) -> Member {
    let secret = SharedSecret::new(name, SECRET).unwrap();
    let provider = Minting {
        inner: secret.clone(),
        clock: clock.clone(),
        stale: Arc::default(),
    };
    let verifier = Lapsing {
        inner: SharedSecret::new(name, SECRET).unwrap(),
        clock: clock.clone(),
        lenient,
    };
    let mut mls = Mls::new(provider, verifier);
    mls.initialize().await.unwrap();
    Member {
        id: secret.get_id().unwrap(),
        mls,
    }
}

/// Alice's group with Bob in it, and both of their credentials lapsed.
async fn lapsed_group(lenient: bool) -> (Member, Member, Clock) {
    let clock = Clock::default();
    let mut alice = member("alice", &clock, lenient).await;
    let mut bob = member("bob", &clock, lenient).await;
    alice.mls.create_group().unwrap();
    let added = alice
        .mls
        .add_member(&bob.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_welcome(&added.welcome_message).unwrap();
    clock.lapse();
    (alice, bob, clock)
}

/// Alice's group with Bob and Carol in it. Their credentials lapse if `lapse`.
async fn trio(lenient: bool, lapse: bool) -> (Member, Member, Member, Clock) {
    let clock = Clock::default();
    let mut alice = member("alice", &clock, lenient).await;
    let mut bob = member("bob", &clock, lenient).await;
    let mut carol = member("carol", &clock, lenient).await;
    alice.mls.create_group().unwrap();
    let added = alice
        .mls
        .add_member(&bob.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_welcome(&added.welcome_message).unwrap();
    let added = alice
        .mls
        .add_member(&carol.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_commit(&added.commit_message).unwrap();
    carol.mls.process_welcome(&added.welcome_message).unwrap();
    if lapse {
        clock.lapse();
    }
    (alice, bob, carol, clock)
}

fn assert_same_epoch(a: &Member, b: &Member) {
    assert_eq!(a.mls.get_epoch(), b.mls.get_epoch());
}

#[tokio::test]
async fn a_member_joins_a_group_whose_credentials_lapsed_when_the_verifier_allows_it() {
    let (mut alice, mut bob, clock) = lapsed_group(true).await;
    let mut carol = member("carol", &clock, true).await;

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
    let (mut alice, _bob, clock) = lapsed_group(false).await;
    let carol = member("carol", &clock, false).await;

    let err = alice
        .mls
        .add_member(&carol.mls.generate_key_package().unwrap())
        .err()
        .expect("the member should be refused");
    assert!(err.to_string().contains("could not get subject"), "{err}");
}

#[tokio::test]
async fn a_new_member_with_a_lapsed_credential_is_still_refused() {
    let (mut alice, _bob, clock) = lapsed_group(true).await;
    let dave = member("dave", &clock, true).await;
    let key_package = dave.mls.generate_key_package().unwrap();
    clock.lapse();

    let err = alice
        .mls
        .add_member(&key_package)
        .err()
        .expect("the member should be refused");
    assert!(
        format!("{err:?}").contains("could not verify token"),
        "{err:?}"
    );

    // The group is unaffected: a member with a current credential still joins.
    let erin = member("erin", &clock, true).await;
    alice
        .mls
        .add_member(&erin.mls.generate_key_package().unwrap())
        .unwrap();
}

#[tokio::test]
async fn a_member_is_removed_by_a_committer_whose_credential_lapsed() {
    let (mut alice, bob, mut carol, _clock) = trio(true, true).await;

    let removed = alice.mls.remove_member(bob.id.as_bytes()).unwrap();
    carol.mls.process_commit(&removed).unwrap();

    assert_same_epoch(&alice, &carol);
    let sealed = alice.mls.encrypt_message(b"after", vec![]).unwrap();
    let (opened, _) = carol.mls.decrypt_message(&sealed).unwrap();
    assert_eq!(opened, b"after");
}

#[tokio::test]
async fn a_member_is_removed_the_same_way_when_nothing_lapsed() {
    let (mut alice, bob, mut carol, _clock) = trio(true, false).await;

    let removed = alice.mls.remove_member(bob.id.as_bytes()).unwrap();
    carol.mls.process_commit(&removed).unwrap();

    assert_same_epoch(&alice, &carol);
}

#[tokio::test]
async fn a_member_cannot_be_removed_from_a_lapsed_group_when_the_verifier_does_not_allow_it() {
    let (mut alice, bob, _carol, _clock) = trio(false, true).await;

    let err = alice
        .mls
        .remove_member(bob.id.as_bytes())
        .expect_err("the commit should be refused");
    assert!(
        format!("{err:?}").contains("could not get subject"),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_member_rejoins_through_a_committer_whose_credential_lapsed() {
    let (mut alice, bob, mut carol, clock) = trio(true, true).await;
    let mut bob_again = member("bob", &clock, true).await;

    let rejoined = alice
        .mls
        .rejoin_member(
            bob.id.as_bytes(),
            &bob_again.mls.generate_key_package().unwrap(),
        )
        .unwrap();
    carol.mls.process_commit(&rejoined.commit_message).unwrap();
    bob_again
        .mls
        .process_welcome(&rejoined.welcome_message)
        .unwrap();

    assert_same_epoch(&alice, &carol);
    assert_same_epoch(&alice, &bob_again);
}

#[tokio::test]
async fn a_credential_update_replaces_a_lapsed_one() {
    let (mut alice, mut bob, mut carol, _clock) = trio(true, true).await;

    // Bob's new credential is minted after the lapse, so it is current.
    bob.mls.rotate_identity_key().await.unwrap();
    let proposal = bob.mls.create_update_proposal().await.unwrap();
    carol.mls.process_proposal(&proposal, false).unwrap();
    let commit = alice.mls.process_proposal(&proposal, true).unwrap();
    bob.mls.process_commit(&commit).unwrap();
    carol.mls.process_commit(&commit).unwrap();

    assert_same_epoch(&alice, &bob);
    assert_same_epoch(&alice, &carol);
}

#[tokio::test]
async fn a_key_package_carries_a_credential_minted_when_it_is_made() {
    let clock = Clock::default();
    let mut dave = member("dave", &clock, false).await;
    clock.lapse();
    let mut alice = member("alice", &clock, false).await;
    alice.mls.create_group().unwrap();

    let added = alice
        .mls
        .add_member(&dave.mls.generate_key_package().unwrap())
        .unwrap();
    dave.mls.process_welcome(&added.welcome_message).unwrap();

    assert_same_epoch(&alice, &dave);
}

#[tokio::test]
async fn a_group_is_created_with_a_credential_minted_when_it_is_created() {
    let clock = Clock::default();
    let mut alice = member("alice", &clock, false).await;
    clock.lapse();
    let mut bob = member("bob", &clock, false).await;
    alice.mls.create_group().unwrap();

    let added = alice
        .mls
        .add_member(&bob.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_welcome(&added.welcome_message).unwrap();

    assert_same_epoch(&alice, &bob);
}

/// A moderator whose provider key was rotated, but not adopted by the group yet, as
/// when one app key serves several groups and only some have taken the update.
async fn unadopted_rotation(lapse: bool) -> (Member, Member, Member, Clock) {
    let (mut alice, bob, carol, clock) = trio(true, lapse).await;
    alice.mls.rotate_identity_key().await.unwrap();
    (alice, bob, carol, clock)
}

fn assert_talk(a: &mut Member, b: &mut Member) {
    let sealed = a.mls.encrypt_message(b"ping", vec![]).unwrap();
    assert_eq!(b.mls.decrypt_message(&sealed).unwrap().0, b"ping");
    let sealed = b.mls.encrypt_message(b"pong", vec![]).unwrap();
    assert_eq!(a.mls.decrypt_message(&sealed).unwrap().0, b"pong");
}

#[tokio::test]
async fn a_member_is_added_while_the_group_has_not_adopted_the_providers_key() {
    for lapse in [false, true] {
        let (mut alice, mut bob, mut carol, clock) = unadopted_rotation(lapse).await;
        let mut dave = member("dave", &clock, true).await;

        let added = alice
            .mls
            .add_member(&dave.mls.generate_key_package().unwrap())
            .unwrap();
        bob.mls.process_commit(&added.commit_message).unwrap();
        carol.mls.process_commit(&added.commit_message).unwrap();
        dave.mls.process_welcome(&added.welcome_message).unwrap();

        assert_same_epoch(&alice, &dave);
        assert_talk(&mut alice, &mut bob);
        assert_talk(&mut alice, &mut dave);

        // The committer keeps working, with the same signer, commit after commit.
        let mut erin = member("erin", &clock, true).await;
        let added = alice
            .mls
            .add_member(&erin.mls.generate_key_package().unwrap())
            .unwrap();
        bob.mls.process_commit(&added.commit_message).unwrap();
        erin.mls.process_welcome(&added.welcome_message).unwrap();
        assert_talk(&mut alice, &mut erin);
    }
}

#[tokio::test]
async fn a_member_is_removed_while_the_group_has_not_adopted_the_providers_key() {
    let (mut alice, bob, mut carol, _clock) = unadopted_rotation(true).await;

    let removed = alice.mls.remove_member(bob.id.as_bytes()).unwrap();
    carol.mls.process_commit(&removed).unwrap();

    assert_same_epoch(&alice, &carol);
    assert_talk(&mut alice, &mut carol);
}

#[tokio::test]
async fn a_committer_adopts_its_own_rotation_from_the_pending_proposal() {
    let (mut alice, mut bob, mut carol, _clock) = unadopted_rotation(true).await;

    let proposal = alice.mls.create_update_proposal().await.unwrap();
    bob.mls.process_proposal(&proposal, false).unwrap();
    carol.mls.process_proposal(&proposal, false).unwrap();
    let commit = alice.mls.process_local_pending_proposal().unwrap();
    bob.mls.process_commit(&commit).unwrap();
    carol.mls.process_commit(&commit).unwrap();

    assert_same_epoch(&alice, &bob);
    assert_talk(&mut alice, &mut bob);
    assert_talk(&mut alice, &mut carol);
}

#[tokio::test]
async fn a_pending_update_is_committed_while_the_group_has_not_adopted_the_providers_key() {
    let (mut alice, mut bob, mut carol, _clock) = unadopted_rotation(true).await;

    bob.mls.rotate_identity_key().await.unwrap();
    let proposal = bob.mls.create_update_proposal().await.unwrap();
    carol.mls.process_proposal(&proposal, false).unwrap();
    let commit = alice.mls.process_proposal(&proposal, true).unwrap();
    bob.mls.process_commit(&commit).unwrap();
    carol.mls.process_commit(&commit).unwrap();

    assert_same_epoch(&alice, &bob);
    assert_talk(&mut alice, &mut bob);
    assert_talk(&mut carol, &mut bob);
}

#[tokio::test]
async fn a_lapsed_committer_commits_a_pending_proposal_with_a_fresh_credential() {
    let (mut alice, mut bob, mut carol, _clock) = trio(true, true).await;

    bob.mls.rotate_identity_key().await.unwrap();
    let proposal = bob.mls.create_update_proposal().await.unwrap();
    carol.mls.process_proposal(&proposal, false).unwrap();
    alice.mls.process_proposal(&proposal, false).unwrap();
    let commit = alice.mls.process_local_pending_proposal().unwrap();
    bob.mls.process_commit(&commit).unwrap();
    carol.mls.process_commit(&commit).unwrap();

    assert_same_epoch(&alice, &carol);
    assert_talk(&mut alice, &mut bob);
}

#[tokio::test]
async fn a_stale_credential_from_the_provider_fails_the_commit_and_leaves_the_group_alone() {
    let (mut alice, bob, mut carol, clock) = trio(true, true).await;
    let epoch = alice.mls.get_epoch();
    let lapsed = clock.minted.lock()[0].clone();
    *alice.mls.identity_provider().stale.lock() = Some(lapsed);
    let bob_again = member("bob", &clock, true)
        .await
        .mls
        .generate_key_package()
        .unwrap();

    for result in [
        alice.mls.remove_member(bob.id.as_bytes()).map(|_| ()),
        alice
            .mls
            .rejoin_member(bob.id.as_bytes(), &bob_again)
            .map(|_| ()),
    ] {
        let err = result.expect_err("a stale credential should be refused");
        assert!(
            format!("{err:?}").contains("could not verify token"),
            "{err:?}"
        );
        assert_eq!(alice.mls.get_epoch(), epoch);
    }

    // Nothing is pending, so the next commit goes through once the provider recovers.
    *alice.mls.identity_provider().stale.lock() = None;
    let removed = alice.mls.remove_member(bob.id.as_bytes()).unwrap();
    carol.mls.process_commit(&removed).unwrap();
    assert_same_epoch(&alice, &carol);
}

#[tokio::test]
async fn a_member_renews_its_credential_with_a_commit_of_its_own() {
    let (mut alice, mut bob, mut carol, clock) = trio(false, false).await;
    let minted = clock.minted.lock().len();

    let commit = bob.mls.renew_credential().unwrap();
    alice.mls.process_commit(&commit).unwrap();
    carol.mls.process_commit(&commit).unwrap();

    assert!(clock.minted.lock().len() > minted);
    assert_same_epoch(&alice, &bob);
    assert_same_epoch(&alice, &carol);
    let sealed = bob.mls.encrypt_message(b"renewed", vec![]).unwrap();
    let (opened, _) = carol.mls.decrypt_message(&sealed).unwrap();
    assert_eq!(opened, b"renewed");
}

#[tokio::test]
async fn a_member_whose_credential_lapsed_renews_it() {
    let (mut alice, mut bob, mut carol, _clock) = trio(true, true).await;

    let commit = bob.mls.renew_credential().unwrap();
    alice.mls.process_commit(&commit).unwrap();
    carol.mls.process_commit(&commit).unwrap();

    assert_same_epoch(&alice, &bob);
    assert_same_epoch(&alice, &carol);
}

/// Alice's group with Bob and Carol, in which only Bob's credential has lapsed. Everybody
/// verifies strictly, except Alice if `lenient_moderator`.
async fn group_with_a_lapsed_member(lenient_moderator: bool) -> (Member, Member, Member, Clock) {
    let clock = Clock::default();
    let mut alice = member("alice", &clock, lenient_moderator).await;
    let mut bob = member("bob", &clock, false).await;
    let mut carol = member("carol", &clock, false).await;
    alice.mls.create_group().unwrap();
    let added = alice
        .mls
        .add_member(&bob.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_welcome(&added.welcome_message).unwrap();
    let added = alice
        .mls
        .add_member(&carol.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_commit(&added.commit_message).unwrap();
    carol.mls.process_welcome(&added.welcome_message).unwrap();
    clock.lapse_member(&bob.id);
    (alice, bob, carol, clock)
}

#[tokio::test]
async fn a_strict_group_admits_nobody_while_a_leaf_has_lapsed() {
    let (mut alice, _bob, _carol, clock) = group_with_a_lapsed_member(false).await;
    let dave = member("dave", &clock, false).await;

    let err = alice
        .mls
        .add_member(&dave.mls.generate_key_package().unwrap())
        .err()
        .expect("the member should be refused");
    assert!(
        format!("{err:?}").contains("could not get subject"),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_strict_group_cannot_remove_or_rejoin_the_member_whose_leaf_lapsed() {
    let (mut alice, bob, _carol, clock) = group_with_a_lapsed_member(false).await;
    let bob_again = member("bob", &clock, false).await;

    assert!(alice.mls.remove_member(bob.id.as_bytes()).is_err());
    assert!(
        alice
            .mls
            .rejoin_member(
                bob.id.as_bytes(),
                &bob_again.mls.generate_key_package().unwrap()
            )
            .is_err()
    );
}

#[tokio::test]
async fn a_strict_group_removes_another_member_while_a_leaf_has_lapsed() {
    let (mut alice, mut bob, carol, _clock) = group_with_a_lapsed_member(false).await;

    let removed = alice.mls.remove_member(carol.id.as_bytes()).unwrap();
    bob.mls.process_commit(&removed).unwrap();
    assert_same_epoch(&alice, &bob);
}

#[tokio::test]
async fn members_with_a_strict_verifier_cannot_process_the_removal_of_a_lapsed_leaf() {
    // Whoever commits the removal, the others look the removed leaf up too.
    let (mut alice, bob, mut carol, _clock) = group_with_a_lapsed_member(true).await;
    let epoch = alice.mls.get_epoch();

    let removed = alice.mls.remove_member(bob.id.as_bytes()).unwrap();
    assert_ne!(alice.mls.get_epoch(), epoch);

    assert!(carol.mls.process_commit(&removed).is_err());
}

#[tokio::test]
async fn a_member_with_a_strict_verifier_cannot_join_a_group_with_a_lapsed_leaf() {
    let (mut alice, _bob, mut carol, clock) = group_with_a_lapsed_member(true).await;
    let mut dave = member("dave", &clock, false).await;

    let added = alice
        .mls
        .add_member(&dave.mls.generate_key_package().unwrap())
        .unwrap();
    carol.mls.process_commit(&added.commit_message).unwrap();
    assert!(dave.mls.process_welcome(&added.welcome_message).is_err());
}

#[tokio::test]
async fn members_with_a_strict_verifier_cannot_process_the_rejoin_of_a_lapsed_leaf() {
    let (mut alice, bob, mut carol, clock) = group_with_a_lapsed_member(true).await;
    let mut bob_again = member("bob", &clock, false).await;

    let rejoined = alice
        .mls
        .rejoin_member(
            bob.id.as_bytes(),
            &bob_again.mls.generate_key_package().unwrap(),
        )
        .unwrap();
    bob_again
        .mls
        .process_welcome(&rejoined.welcome_message)
        .unwrap();
    assert!(carol.mls.process_commit(&rejoined.commit_message).is_err());
}

#[tokio::test]
async fn a_strict_group_keeps_working_when_a_member_is_removed_before_its_leaf_lapses() {
    let clock = Clock::default();
    let mut alice = member("alice", &clock, false).await;
    let mut bob = member("bob", &clock, false).await;
    let mut carol = member("carol", &clock, false).await;
    alice.mls.create_group().unwrap();
    let added = alice
        .mls
        .add_member(&bob.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_welcome(&added.welcome_message).unwrap();
    let added = alice
        .mls
        .add_member(&carol.mls.generate_key_package().unwrap())
        .unwrap();
    bob.mls.process_commit(&added.commit_message).unwrap();
    carol.mls.process_welcome(&added.welcome_message).unwrap();

    let removed = alice.mls.remove_member(bob.id.as_bytes()).unwrap();
    carol.mls.process_commit(&removed).unwrap();
    clock.lapse_member(&bob.id);

    let mut dave = member("dave", &clock, false).await;
    let added = alice
        .mls
        .add_member(&dave.mls.generate_key_package().unwrap())
        .unwrap();
    carol.mls.process_commit(&added.commit_message).unwrap();
    dave.mls.process_welcome(&added.welcome_message).unwrap();
    assert_same_epoch(&alice, &dave);
}

#[tokio::test]
async fn a_key_package_reports_when_its_credential_expires() {
    let clock = Clock::default();
    let alice = member("alice", &clock, false).await;
    let bob = member("bob", &clock, false).await;

    let before = SystemTime::now();
    let key_package = bob.mls.generate_key_package().unwrap();
    let expiry = alice
        .mls
        .key_package_credential_expires_at(&key_package)
        .unwrap()
        .expect("the shared secret verifier knows");

    // Tokens of a shared secret are valid for an hour, in whole seconds.
    let window = Duration::from_secs(3600);
    assert!(expiry >= before + window - Duration::from_secs(1));
    assert!(expiry <= SystemTime::now() + window);
    assert!(
        alice
            .mls
            .key_package_credential_expires_at(b"junk")
            .is_err()
    );
}

#[tokio::test]
async fn the_roster_reports_when_each_credential_expires() {
    let (alice, bob, carol, clock) = trio(false, false).await;

    let expiries = alice.mls.member_credential_expiries();
    let mut ids: Vec<_> = expiries.iter().map(|(id, _)| id.clone()).collect();
    ids.sort();
    let mut all = vec![
        alice.id.clone().into_bytes(),
        bob.id.clone().into_bytes(),
        carol.id.clone().into_bytes(),
    ];
    all.sort();
    assert_eq!(ids, all);
    assert!(expiries.iter().all(|(_, at)| *at > SystemTime::now()));

    // A leaf a strict verifier refuses has no identity to report it under.
    clock.lapse_member(&bob.id);
    let ids: Vec<_> = alice
        .mls
        .member_credential_expiries()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(!ids.contains(&bob.id.clone().into_bytes()));
}
