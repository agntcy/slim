// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use crate::crypto::CryptoProviderImpl;
use mls_rs::IdentityProvider;
use mls_rs::{
    CipherSuite, Client, CryptoProvider, ExtensionList, Group, KeyPackageRef, MlsMessage,
    crypto::{SignaturePublicKey, SignatureSecretKey},
    group::ReceivedMessage,
    identity::{SigningIdentity, basic::BasicCredential},
    storage_provider::in_memory::InMemoryKeyPackageStorage,
    time::MlsTime,
};
use parking_lot::{Mutex, MutexGuard};
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, SystemTime};
use tracing::debug;

/// Clock skew tolerated between the member that makes a key package and the
/// group members that validate it.
///
/// A key package is valid from its `not_before`, which `mls-rs` sets from the
/// maker's clock in whole seconds, and every member that adds it or processes
/// the add checks it against its own clock. With no slack, even well
/// synchronized clocks a few milliseconds apart fail now and then across a
/// second boundary (agntcy/slim#2325). The same leeway as for JWTs absorbs
/// that; a member whose clock is further off can't join, and the error says
/// why (see `explain_key_package_error`).
const KEY_PACKAGE_CLOCK_SKEW: Duration = Duration::from_secs(60);

/// `not_before` for a new key package: now, minus the tolerated skew.
fn key_package_not_before() -> MlsTime {
    MlsTime::now() - KEY_PACKAGE_CLOCK_SKEW
}

/// Time to validate key packages against when adding them: now, plus the
/// tolerated skew, so key packages from members that don't back-date
/// `not_before` yet get the same leeway.
fn add_commit_time() -> MlsTime {
    MlsTime::now() + KEY_PACKAGE_CLOCK_SKEW
}

/// Turn a rejected key package lifetime into an error that names the clock
/// offset, so whoever invited the member learns why it couldn't join.
fn explain_key_package_error(error: mls_rs::error::MlsError) -> MlsError {
    match error {
        mls_rs::error::MlsError::InvalidLifetime {
            not_before,
            not_after,
            ..
        } => {
            let now = MlsTime::now().seconds_since_epoch();
            if not_before.seconds_since_epoch() > now {
                MlsError::KeyPackageNotYetValid {
                    seconds: not_before.seconds_since_epoch() - now,
                }
            } else {
                MlsError::KeyPackageExpired {
                    seconds: now.saturating_sub(not_after.seconds_since_epoch()),
                }
            }
        }
        other => MlsError::from(other),
    }
}

use slim_auth::traits::{TokenProvider, Verifier};

use crate::errors::MlsError;
use crate::identity_provider::SlimIdentityProvider;
use slim_persistence::SlimGroupStateStorage;

/// Concrete `mls-rs` client configuration used by [`Mls`].
///
/// It layers, on top of `mls-rs`' [`BaseConfig`](mls_rs::client_builder::BaseConfig)
/// (in-memory key-package/PSK stores and default MLS rules), our SLIM identity
/// provider, the per-target crypto provider, and a [`SlimGroupStateStorage`] so
/// the MLS group can be mirrored to disk and reloaded via [`Mls::load`].
type SlimClientConfig<V> = mls_rs::client_builder::WithGroupStateStorage<
    SlimGroupStateStorage,
    mls_rs::client_builder::WithIdentityProvider<
        SlimIdentityProvider<V>,
        mls_rs::client_builder::WithCryptoProvider<
            CryptoProviderImpl,
            mls_rs::client_builder::BaseConfig,
        >,
    >,
>;

// Default cipher suite is P256_AES128 (NIST P-256 + ECDSA-P256 + AES-128-GCM)
// so that native and WASM peers can interoperate in the same MLS group:
// browser WebCrypto (used by the `wasm` backend) does not support
// Curve25519, but it does support P-256.
pub type CommitMsg = Vec<u8>;
pub type WelcomeMsg = Vec<u8>;
pub type ProposalMsg = Vec<u8>;
pub type KeyPackageMsg = Vec<u8>;
pub type MlsIdentity = Vec<u8>;
pub struct MlsAddMemberResult {
    pub welcome_message: WelcomeMsg,
    pub commit_message: CommitMsg,
    pub member_identity: MlsIdentity,
}

/// Key packages kept for a Welcome that may still arrive. A member makes one per join or
/// renewal, and one that is never answered would otherwise stay for good.
const MAX_PENDING_KEY_PACKAGES: usize = 16;

/// The signer of the leaf a key package carries, which the member joins with.
#[derive(Clone)]
struct PendingKeyPackage {
    reference: KeyPackageRef,
    signer: SignatureSecretKey,
    signing_identity: SigningIdentity,
}

#[derive(Clone, Debug)]
struct InMemoryIdentity {
    #[allow(dead_code)]
    identifier: String,
    public_key_bytes: Vec<u8>,
    private_key_bytes: Vec<u8>,
    last_credential: Option<String>,
    credential_version: u64,
}

pub struct Mls<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    identity: Option<String>,
    stored_identity: Option<InMemoryIdentity>,
    client: Option<Client<SlimClientConfig<V>>>,
    group: Option<Group<SlimClientConfig<V>>>,
    /// Group state storage. In-memory by default; disk-backed when constructed
    /// with [`Mls::with_group_state_storage`] so the group survives a restart.
    storage: SlimGroupStateStorage,
    /// Shared by every client this instance builds, so a key package is found by the client
    /// that joins the group with it, whichever client generated it.
    key_packages: InMemoryKeyPackageStorage,
    /// The signer behind each key package in `key_packages` that no Welcome has answered,
    /// oldest first. Held in memory only, like `key_packages`.
    pending_key_packages: Mutex<VecDeque<PendingKeyPackage>>,
    identity_provider: P,
    identity_verifier: V,
    enforce_pqc: bool,
}

impl<P, V> std::fmt::Debug for Mls<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug_struct = f.debug_struct("mls");
        debug_struct
            .field("identity", &self.identity)
            .field("has_client", &self.client.is_some())
            .field("has_group", &self.group.is_some());

        if let Some(group) = &self.group {
            debug_struct
                .field("group_id", &hex::encode(group.group_id()))
                .field("epoch", &group.current_epoch());
        }

        debug_struct.finish()
    }
}

fn ciphersuite_for(enforce_pqc: bool) -> Result<CipherSuite, MlsError> {
    #[cfg(target_arch = "wasm32")]
    if enforce_pqc {
        return Err(MlsError::CryptoProviderError(
            "enforce_pqc MLS is not supported on wasm32".into(),
        ));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if enforce_pqc {
        return Ok(CipherSuite::ML_KEM_768_X25519);
    }
    #[cfg(not(target_arch = "wasm32"))]
    return Ok(slim_auth::utils::MLS_CIPHERSUITE);
    #[cfg(target_arch = "wasm32")]
    return Ok(CipherSuite::P256_AES128);
}

impl<P, V> Mls<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    pub fn new(identity_provider: P, identity_verifier: V) -> Self {
        Self {
            identity: None,
            stored_identity: None,
            client: None,
            group: None,
            storage: SlimGroupStateStorage::in_memory(),
            key_packages: InMemoryKeyPackageStorage::default(),
            pending_key_packages: Mutex::default(),
            identity_provider,
            identity_verifier,
            enforce_pqc: false,
        }
    }

    pub fn with_enforce_pqc(mut self, enforce_pqc: bool) -> Self {
        self.enforce_pqc = enforce_pqc;
        self
    }

    /// Use `storage` for group state instead of the default in-memory store.
    ///
    /// Must be called before [`Self::initialize`] / [`Self::load`], since the
    /// storage is baked into the `mls-rs` client at build time. Pass a
    /// disk-backed [`SlimGroupStateStorage::open`] handle to enable persistence.
    pub fn with_group_state_storage(mut self, storage: SlimGroupStateStorage) -> Self {
        self.storage = storage;
        self
    }

    /// The group state storage backing this instance.
    pub fn group_state_storage(&self) -> &SlimGroupStateStorage {
        &self.storage
    }

    /// Identity provider whose MLS signature keys were installed during
    /// [`Self::initialize`]. Distinct from session-level clones when `P` stores
    /// keys per clone (e.g. [`SharedSecret`]).
    pub fn identity_provider(&self) -> &P {
        &self.identity_provider
    }

    /// Creates a signing identity from the keys stored in the identity provider.
    /// The provider must have had its MLS keys set via `set_signature_keys`.
    fn create_signing_identity(
        &mut self,
        is_rotation: bool,
    ) -> Result<(SignatureSecretKey, SigningIdentity), MlsError> {
        let token = self.identity_provider.get_token()?;
        let (priv_key_bytes, pub_key_bytes) = self.identity_provider.get_signature_keys()?;

        let public_key = SignaturePublicKey::new(pub_key_bytes.clone());
        let private_key = SignatureSecretKey::new(priv_key_bytes.clone());

        let basic_cred = BasicCredential::new(token.as_bytes().to_vec());
        let signing_identity = SigningIdentity::new(basic_cred.into_credential(), public_key);

        // Update in-memory identity
        if let Some(stored) = self.stored_identity.as_mut() {
            stored.last_credential = Some(token);
            stored.public_key_bytes = pub_key_bytes;
            stored.private_key_bytes = priv_key_bytes;

            if is_rotation {
                stored.credential_version = stored.credential_version.saturating_add(1);
            }
        }

        Ok((private_key, signing_identity))
    }

    /// A signing identity carrying a token the provider mints now, over its MLS keys.
    fn mint_signing_identity(&self) -> Result<(SignatureSecretKey, SigningIdentity), MlsError> {
        let token = self.identity_provider.get_token()?;
        let (priv_key_bytes, pub_key_bytes) = self.identity_provider.get_signature_keys()?;

        let public_key = SignaturePublicKey::new(pub_key_bytes);
        let private_key = SignatureSecretKey::new(priv_key_bytes);

        let basic_cred = BasicCredential::new(token.into_bytes());
        let signing_identity = SigningIdentity::new(basic_cred.into_credential(), public_key);
        Ok((private_key, signing_identity))
    }

    /// A client whose signing identity carries a token minted now. The client built at
    /// initialization signs with the token of that moment, which a verifier stops accepting
    /// once it lapses, so what a member publishes later, a key package or a new group, is made
    /// by this one.
    fn fresh_client(&self) -> Result<Client<SlimClientConfig<V>>, MlsError> {
        let (private_key, signing_identity) = self.fresh_signer()?;
        self.make_client(private_key, signing_identity)
    }

    fn fresh_signer(&self) -> Result<(SignatureSecretKey, SigningIdentity), MlsError> {
        if self.client.is_none() {
            return Err(MlsError::ClientNotInitialized);
        }
        self.mint_signing_identity()
    }

    fn pending_key_packages(&self) -> MutexGuard<'_, VecDeque<PendingKeyPackage>> {
        self.pending_key_packages.lock()
    }

    /// Keeps `pending` for the Welcome that will answer its key package. Past the limit the
    /// oldest goes, key package included, so a Welcome for it fails instead of joining with
    /// a signer that is not its own.
    fn keep_pending_key_package(&self, pending: PendingKeyPackage) {
        let evicted = {
            let mut kept = self.pending_key_packages();
            kept.push_back(pending);
            if kept.len() > MAX_PENDING_KEY_PACKAGES {
                kept.pop_front()
            } else {
                None
            }
        };
        if let Some(evicted) = evicted {
            self.key_packages.delete(&evicted.reference);
        }
    }

    /// `mls-rs` drops a used key package from the store when the group is first written to
    /// storage, which an instance without persistence never does.
    fn forget_pending_key_package(&self, reference: &KeyPackageRef) {
        self.pending_key_packages()
            .retain(|p| &p.reference != reference);
        self.key_packages.delete(reference);
    }

    fn pending_key_package_for(&self, welcome: &MlsMessage) -> Option<PendingKeyPackage> {
        let answered = welcome.welcome_key_package_references();
        self.pending_key_packages()
            .iter()
            .find(|p| answered.contains(&&p.reference))
            .cloned()
    }

    fn make_client(
        &self,
        private_key: SignatureSecretKey,
        signing_identity: SigningIdentity,
    ) -> Result<Client<SlimClientConfig<V>>, MlsError> {
        Ok(Client::builder()
            .identity_provider(SlimIdentityProvider::new(self.identity_verifier.clone()))
            .crypto_provider(crate::crypto::default_crypto_provider())
            .group_state_storage(self.storage.clone())
            .key_package_repo(self.key_packages.clone())
            .signing_identity(
                signing_identity,
                private_key,
                ciphersuite_for(self.enforce_pqc)?,
            )
            .build())
    }

    /// The signer and identity for the path leaf of a commit, with a token minted now:
    /// the credential in the group's leaf may have lapsed, and receivers check a path
    /// leaf as a fresh credential. The token is checked here, before the group is
    /// touched, so a provider that hands out a stale one fails the call and nothing
    /// else. Receivers verify it with their own clocks, which have to agree with the
    /// provider's within what the verifier tolerates.
    ///
    /// Only for a commit that carries a path. One without ignores the identity but still
    /// signs its Welcome with the new signer, which the joiner checks against the
    /// committer's leaf, so a provider key that is not the leaf's breaks it.
    fn commit_identity(&mut self) -> Result<(SignatureSecretKey, SigningIdentity), MlsError> {
        if self.group.is_none() {
            return Err(MlsError::GroupNotExists);
        }
        let (signer, signing_identity) = self.create_signing_identity(false)?;
        SlimIdentityProvider::new(self.identity_verifier.clone())
            .verify_key_binding(&signing_identity)?;
        Ok((signer, signing_identity))
    }

    /// Runs `serialize` on a commit just built. A pending commit that is left set
    /// refuses every later commit, so it is dropped if serializing fails.
    fn or_clear_pending<T>(
        group: &mut Group<SlimClientConfig<V>>,
        serialize: impl FnOnce() -> Result<T, MlsError>,
    ) -> Result<T, MlsError> {
        let serialized = serialize();
        if serialized.is_err() {
            group.clear_pending_commit();
        }
        serialized
    }

    pub fn get_group_id(&self) -> Option<Vec<u8>> {
        self.group.as_ref().map(|g| g.group_id().to_vec())
    }

    pub fn get_epoch(&self) -> Option<u64> {
        self.group.as_ref().map(|g| g.current_epoch())
    }

    /// Get a token from the identity provider
    pub fn get_token(&self) -> Result<String, MlsError> {
        let ret = self.identity_provider.get_token()?;

        Ok(ret)
    }

    /// When the credential in a key package stops being accepted, if the verifier knows.
    /// The key package is read, not verified.
    pub fn key_package_credential_expires_at(
        &self,
        key_package_bytes: &[u8],
    ) -> Result<Option<SystemTime>, MlsError> {
        let key_package = MlsMessage::from_bytes(key_package_bytes)?
            .into_key_package()
            .ok_or(MlsError::UnknownPayloadType)?;
        Ok(SlimIdentityProvider::new(self.identity_verifier.clone())
            .credential_expires_at(key_package.signing_identity()))
    }
}

/// Async MLS operations (sync on native via `is_sync`, async on wasm32).
#[maybe_async::maybe_async]
impl<P, V> Mls<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// Generate a fresh signature key pair for the active MLS ciphersuite.
    ///
    /// Always defers to the MLS crypto provider so the produced bytes are
    /// guaranteed to be valid for the negotiated ciphersuite (P-256 by
    /// default, or Curve25519 when the `curve25519` feature is enabled).
    pub async fn generate_key_pair() -> Result<(SignatureSecretKey, SignaturePublicKey), MlsError> {
        // Single source of truth with the identity layer: `agntcy-slim-auth`
        // generates signature keys for the same ciphersuite on every target (MLS
        // takes its ciphersuite from `slim_auth::utils::MLS_CIPHERSUITE`), so keys an
        // identity ships and keys MLS generates always share the same ciphersuite
        // and byte format.
        let (secret, public) = slim_auth::utils::generate_mls_signature_keys()?;
        Ok((
            SignatureSecretKey::new(secret),
            SignaturePublicKey::new(public),
        ))
    }

    pub async fn create_group(&mut self) -> Result<Vec<u8>, MlsError> {
        tracing::debug!("Creating new MLS group");
        let client = self.fresh_client()?;

        tracing::debug!("calling mls-rs client.create_group");
        let group = client
            .create_group(ExtensionList::default(), Default::default(), None)
            .await?;

        let group_id = group.group_id().to_vec();
        self.group = Some(group);
        tracing::debug!(
            id = ?hex::encode(&group_id),
            "MLS group created successfully",
        );

        self.persist_if_enabled().await?;

        Ok(group_id)
    }

    /// Mirror the current group snapshot to storage when persistence is enabled.
    ///
    /// `mls-rs` never writes to storage on its own — it only does so on an
    /// explicit `write_to_storage()`. Calling this after every state-advancing
    /// operation keeps the on-disk snapshot in step with the in-memory group so
    /// it can be reloaded with [`Self::load`]. It is a cheap no-op when the
    /// store is in-memory.
    async fn persist_if_enabled(&mut self) -> Result<(), MlsError> {
        if self.storage.is_persistent() {
            self.write_to_storage().await?;
        }
        Ok(())
    }

    pub async fn generate_key_package(&self) -> Result<KeyPackageMsg, MlsError> {
        debug!("Generating key package");
        let (private_key, signing_identity) = self.fresh_signer()?;
        let client = self.make_client(private_key.clone(), signing_identity.clone())?;

        let key_package = client
            .generate_key_package_message(
                Default::default(),
                Default::default(),
                Some(key_package_not_before()),
            )
            .await?;

        let cipher_suite = crate::crypto::default_crypto_provider()
            .cipher_suite_provider(ciphersuite_for(self.enforce_pqc)?)
            .ok_or_else(|| MlsError::CryptoProviderError("cipher suite not supported".into()))?;
        let reference = key_package
            .key_package_reference(&cipher_suite)
            .await?
            .ok_or(MlsError::UnknownPayloadType)?;
        let ret = key_package.to_bytes()?;

        self.keep_pending_key_package(PendingKeyPackage {
            reference,
            signer: private_key,
            signing_identity,
        });

        Ok(ret)
    }

    /// The verified identity (`sub`) of a key package, read without adding it
    /// to the group, so a caller can check whom it is about to add.
    pub async fn key_package_identity(
        &self,
        key_package_bytes: &[u8],
    ) -> Result<MlsIdentity, MlsError> {
        let key_package = MlsMessage::from_bytes(key_package_bytes)?
            .into_key_package()
            .ok_or(MlsError::UnknownPayloadType)?;
        let identity_provider = SlimIdentityProvider::new(self.identity_verifier.clone());
        // The token must be bound to the key package's signature key, so a token
        // stolen from another member does not read as that member's identity.
        identity_provider.verify_key_binding(key_package.signing_identity())?;
        identity_provider
            .identity(key_package.signing_identity(), &ExtensionList::default())
            .await
    }

    /// When the credential of each member stops being accepted, by identity, for the members
    /// whose expiry the verifier knows. A member whose identity cannot be resolved, as one whose
    /// credential a strict verifier refuses, is left out.
    pub async fn member_credential_expiries(&self) -> Vec<(MlsIdentity, SystemTime)> {
        let Some(group) = self.group.as_ref() else {
            return vec![];
        };
        let identity_provider = SlimIdentityProvider::new(self.identity_verifier.clone());
        let mut expiries = vec![];
        for m in group.roster().members() {
            let Some(expiry) = identity_provider.credential_expires_at(&m.signing_identity) else {
                continue;
            };
            if let Ok(identity) = identity_provider
                .identity(&m.signing_identity, &m.extensions)
                .await
            {
                expiries.push((identity, expiry));
            }
        }
        expiries
    }

    /// Add the member of a key package and commit it.
    ///
    /// Refused while a leaf of the group holds a credential the verifier no longer accepts
    /// for a member, because the member that joins checks every leaf with it and could not
    /// join. See [`Verifier::get_member_subject`].
    pub async fn add_member(
        &mut self,
        key_package_bytes: &[u8],
    ) -> Result<MlsAddMemberResult, MlsError> {
        debug!("Adding member to the MLS group");
        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;
        let key_package = MlsMessage::from_bytes(key_package_bytes)?;

        let identity_provider = SlimIdentityProvider::new(self.identity_verifier.clone());

        // create a set of the current identifiers in the group
        // to detect the new one after the insertion
        let old_roster = group.roster().members();
        let mut ids = HashSet::new();
        for m in old_roster {
            let identifier = identity_provider
                .identity(&m.signing_identity, &m.extensions)
                .await?;
            ids.insert(identifier);
        }

        // No path, so no new credential: see `commit_identity`.
        let commit = group
            .commit_builder()
            .commit_time(add_commit_time())
            .add_member(key_package)
            .map_err(explain_key_package_error)?;
        let commit = commit.build().await.map_err(explain_key_package_error)?;

        let (commit_msg, welcome) = Self::or_clear_pending(group, || {
            // create the commit message to broadcast in the group
            let commit_msg = commit.commit_message.to_bytes()?;
            // extract and serialize the first welcome message
            let welcome = commit
                .welcome_messages
                .first()
                .ok_or(MlsError::NoWelcomeMessage)?
                .to_bytes()?;
            Ok((commit_msg, welcome))
        })?;

        // apply the commit locally
        group.apply_pending_commit().await?;

        let new_roster = group.roster().members();
        let mut new_id = vec![];
        for m in new_roster {
            let identifier = identity_provider
                .identity(&m.signing_identity, &m.extensions)
                .await?;
            if !ids.contains(&identifier) {
                new_id = identifier;
                break;
            }
        }

        let ret = MlsAddMemberResult {
            welcome_message: welcome,
            commit_message: commit_msg,
            member_identity: new_id,
        };

        self.persist_if_enabled().await?;

        Ok(ret)
    }

    pub async fn remove_member(&mut self, identity: &[u8]) -> Result<CommitMsg, MlsError> {
        debug!("Removing member from the MLS group");
        let (signer, signing_identity) = self.commit_identity()?;
        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;

        let m = group.member_with_identity(identity).await?;

        let commit = group
            .commit_builder()
            .set_new_signing_identity(signer, signing_identity)
            .remove_member(m.index)?;
        let commit = commit.build().await?;

        let commit_msg = Self::or_clear_pending(group, || Ok(commit.commit_message.to_bytes()?))?;

        group.apply_pending_commit().await?;

        self.persist_if_enabled().await?;

        Ok(commit_msg)
    }

    /// Remove a member and re-add them with a fresh key package in a single commit.
    /// Used when a participant rejoins with a stale MLS epoch.
    /// Returns the commit message (to broadcast) and a welcome message (for the rejoining participant).
    pub async fn rejoin_member(
        &mut self,
        identity: &[u8],
        key_package_bytes: &[u8],
    ) -> Result<MlsAddMemberResult, MlsError> {
        debug!("Rejoining member in the MLS group (remove + re-add)");
        let (signer, signing_identity) = self.commit_identity()?;
        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;

        // Find the member to remove
        let m = group.member_with_identity(identity).await?;

        // Parse the new key package
        let key_package = MlsMessage::from_bytes(key_package_bytes)?;

        // Build a single commit that removes and re-adds the member
        let commit = group
            .commit_builder()
            .set_new_signing_identity(signer, signing_identity)
            .commit_time(add_commit_time())
            .remove_member(m.index)?
            .add_member(key_package)
            .map_err(explain_key_package_error)?
            .build()
            .await
            .map_err(explain_key_package_error)?;

        let (commit_msg, welcome) = Self::or_clear_pending(group, || {
            let commit_msg = commit.commit_message.to_bytes()?;
            // The Welcome is for the rejoining participant
            let welcome = commit
                .welcome_messages
                .first()
                .ok_or(MlsError::NoWelcomeMessage)?
                .to_bytes()?;
            Ok((commit_msg, welcome))
        })?;

        // Apply the commit locally
        group.apply_pending_commit().await?;

        // Identity stays the same — no roster diff needed
        let ret = MlsAddMemberResult {
            welcome_message: welcome,
            commit_message: commit_msg,
            member_identity: identity.to_vec(),
        };

        self.persist_if_enabled().await?;

        Ok(ret)
    }

    pub async fn process_commit(&mut self, commit_message: &[u8]) -> Result<(), MlsError> {
        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;
        let commit = MlsMessage::from_bytes(commit_message)?;

        // process an incoming commit message
        group.process_incoming_message(commit).await?;

        self.persist_if_enabled().await?;

        Ok(())
    }

    pub async fn process_welcome(&mut self, welcome_message: &[u8]) -> Result<Vec<u8>, MlsError> {
        debug!("Processing welcome message and joining MLS group");
        let initial_client = self.client.as_ref().ok_or(MlsError::ClientNotInitialized)?;

        // process the welcome message and connect to the group
        let welcome = MlsMessage::from_bytes(welcome_message)?;

        // The member signs with the key of the leaf it joins with, which is the one its
        // key package was made with, not whatever the provider holds by now.
        let pending = self.pending_key_package_for(&welcome);
        let joiner;
        let client = match &pending {
            Some(p) => {
                joiner = self.make_client(p.signer.clone(), p.signing_identity.clone())?;
                &joiner
            }
            None => initial_client,
        };
        let (group, _) = client.join_group(None, &welcome, None).await?;
        if let Some(p) = &pending {
            self.forget_pending_key_package(&p.reference);
        }

        let group_id = group.group_id().to_vec();
        self.group = Some(group);
        debug!(
            id = %hex::encode(&group_id),
            "Successfully joined MLS group",
        );

        self.persist_if_enabled().await?;

        Ok(group_id)
    }

    pub async fn process_proposal(
        &mut self,
        proposal_message: &[u8],
        create_commit: bool,
    ) -> Result<CommitMsg, MlsError> {
        let proposal = MlsMessage::from_bytes(proposal_message)?;

        // Before the proposal is absorbed, so a failure leaves the group as it was.
        let identity = if create_commit {
            Some(self.commit_identity()?)
        } else {
            None
        };

        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;
        group.process_incoming_message(proposal).await?;

        let Some(identity) = identity else {
            debug!("process proposal but do not create commit. return empty commit");
            return Ok(vec![]);
        };
        self.commit_pending(identity).await
    }

    pub async fn process_local_pending_proposal(&mut self) -> Result<CommitMsg, MlsError> {
        let identity = self.commit_identity()?;
        self.commit_pending(identity).await
    }

    /// Commit the proposals pending in the group. Whether the commit carries a path
    /// depends on them, so `identity` is used only if it does.
    async fn commit_pending(
        &mut self,
        (signer, signing_identity): (SignatureSecretKey, SigningIdentity),
    ) -> Result<CommitMsg, MlsError> {
        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;

        let adopts_a_new_key = signing_identity.signature_key.as_bytes()
            != group
                .current_member_signing_identity()?
                .signature_key
                .as_bytes();

        // create commit message from proposal
        let mut commit = group
            .commit_builder()
            .set_new_signing_identity(signer, signing_identity)
            .build()
            .await?;
        if adopts_a_new_key && !commit.contains_update_path {
            // The new signer would sign a Welcome that does not match the leaf.
            group.clear_pending_commit();
            commit = group.commit_builder().build().await?;
        }

        let commit_msg = Self::or_clear_pending(group, || Ok(commit.commit_message.to_bytes()?))?;

        // apply the commit locally
        group.apply_pending_commit().await?;

        self.persist_if_enabled().await?;

        Ok(commit_msg)
    }

    /// Commits nothing but a new credential for this member, minted now.
    ///
    /// An empty commit always carries a path, and with it the new leaf: the other
    /// members take it as this member's credential from then on.
    pub async fn renew_credential(&mut self) -> Result<CommitMsg, MlsError> {
        let identity = self.commit_identity()?;
        self.commit_pending(identity).await
    }

    pub async fn encrypt_message(
        &mut self,
        message: &[u8],
        aad: Vec<u8>,
    ) -> Result<Vec<u8>, MlsError> {
        debug!("Encrypting MLS message");

        let msg = {
            let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;
            let encrypted_msg = group.encrypt_application_message(message, aad).await?;
            encrypted_msg.to_bytes()?
        };

        // Encrypting advanced this sender's message-key ratchet (its
        // *generation*) inside the current epoch — the epoch itself is
        // unchanged. Persist the snapshot so that after a restart the sender
        // resumes at the correct generation instead of regressing to the
        // epoch's generation 0 and reusing keys the receivers have already
        // ratcheted past (which fails to decrypt as "key not available").
        self.persist_if_enabled().await?;

        Ok(msg)
    }

    pub async fn decrypt_message(
        &mut self,
        encrypted_message: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), MlsError> {
        debug!("Decrypting MLS message");

        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;

        let message = MlsMessage::from_bytes(encrypted_message)?;

        match group.process_incoming_message(message).await? {
            ReceivedMessage::ApplicationMessage(app_msg) => {
                Ok((app_msg.data().to_vec(), app_msg.authenticated_data.to_vec()))
            }
            _ => Err(MlsError::verification_failed(
                "Message was not an application message",
            )),
        }
    }

    /// [`Self::decrypt_message`], also returning the verified identity (`sub`)
    /// of the group member that sent the message.
    pub async fn decrypt_message_from_sender(
        &mut self,
        encrypted_message: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>, MlsIdentity), MlsError> {
        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;
        let message = MlsMessage::from_bytes(encrypted_message)?;
        let ReceivedMessage::ApplicationMessage(app_msg) =
            group.process_incoming_message(message).await?
        else {
            return Err(MlsError::verification_failed(
                "Message was not an application message",
            ));
        };
        let sender = group.member_at_index(app_msg.sender_index).ok_or_else(|| {
            MlsError::IdentifierNotFound(format!("sender leaf {}", app_msg.sender_index))
        })?;
        let identity = SlimIdentityProvider::new(self.identity_verifier.clone())
            .identity(&sender.signing_identity, &sender.extensions)
            .await?;
        Ok((
            app_msg.data().to_vec(),
            app_msg.authenticated_data.to_vec(),
            identity,
        ))
    }

    pub async fn write_to_storage(&mut self) -> Result<(), MlsError> {
        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;
        group.write_to_storage().await?;
        Ok(())
    }
}

/// Always-async methods that interact with the `TokenProvider` trait (which is
/// always-async via `trait_variant`). These cannot live inside `#[maybe_async]`
/// because `is_sync` would strip `.await` on native while the trait methods
/// always return futures.
impl<P, V> Mls<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// Generate a fresh ciphersuite-correct key pair via the MLS crypto
    /// provider and push it into the (shared) identity provider via
    /// `set_signature_keys`, so `get_token()` embeds the matching public key.
    ///
    /// This does NOT build a `SigningIdentity` or touch any group's credential
    /// version — it only rotates the app-scoped key material. Because the
    /// provider is shared across an app and its sessions, the new key becomes
    /// visible to every clone at once.
    async fn install_new_signature_keys(&mut self) -> Result<(), MlsError> {
        #[cfg(not(target_arch = "wasm32"))]
        let (priv_key, pub_key) = Self::generate_key_pair()?;
        #[cfg(target_arch = "wasm32")]
        let (priv_key, pub_key) = Self::generate_key_pair().await?;

        self.identity_provider
            .set_signature_keys(priv_key.as_bytes().to_vec(), pub_key.as_bytes().to_vec())
            .await?;
        Ok(())
    }

    /// Generate a fresh key pair, install it into the identity provider, and
    /// assemble the corresponding `SigningIdentity`.
    async fn generate_and_install_signing_identity(
        &mut self,
        is_rotation: bool,
    ) -> Result<(SignatureSecretKey, SigningIdentity), MlsError> {
        self.install_new_signature_keys().await?;
        self.create_signing_identity(is_rotation)
    }

    /// Rotate the app-scoped signing key: generate a fresh key pair and install
    /// it into the shared identity provider, WITHOUT proposing any group update.
    ///
    /// For an app with several MLS groups, call this **once** and then
    /// [`Self::create_update_proposal`] on each group, so every group adopts the
    /// same new key. [`Self::create_rotation_proposal`] bundles both for the
    /// single-group case.
    pub async fn rotate_identity_key(&mut self) -> Result<(), MlsError> {
        self.install_new_signature_keys().await
    }

    /// Propose an MLS credential update for THIS group that adopts the identity
    /// provider's currently-installed signature key. Does not generate a key, so
    /// combined with a single prior [`Self::rotate_identity_key`] it lets every
    /// group in an app rotate to the same key.
    pub async fn create_update_proposal(&mut self) -> Result<ProposalMsg, MlsError> {
        let (private_key, signing_identity) = self.create_signing_identity(true)?;

        let group = self.group.as_mut().ok_or(MlsError::GroupNotExists)?;

        #[cfg(not(target_arch = "wasm32"))]
        let update_proposal =
            group.propose_update_with_identity(private_key, signing_identity, vec![])?;
        #[cfg(target_arch = "wasm32")]
        let update_proposal = group
            .propose_update_with_identity(private_key, signing_identity, vec![])
            .await?;

        debug!("Created credential update proposal for the installed identity key");

        Ok(update_proposal.to_bytes()?)
    }

    /// Establish the local identity and build the `mls-rs` client that backs
    /// all group operations, wiring in the configured [`SlimGroupStateStorage`].
    ///
    /// Shared by [`Self::initialize`] (fresh session) and [`Self::load`]
    /// (restore). The client always needs a signing identity to be built; for
    /// a loaded group the actual signer is taken from the persisted snapshot,
    /// so the freshly generated keys installed here only serve as the client's
    /// default for any new group it might create.
    async fn build_client(&mut self) -> Result<Client<SlimClientConfig<V>>, MlsError> {
        self.identity = Some(self.identity_provider.get_id()?);

        let stored_identity = InMemoryIdentity {
            identifier: self
                .identity
                .clone()
                .map(|id| id.to_string())
                .expect("MLS identity could not be determined from identity provider"),
            public_key_bytes: vec![],
            private_key_bytes: vec![],
            last_credential: None,
            credential_version: 1,
        };

        self.stored_identity = Some(stored_identity);

        // Reuse the identity provider's signature keys once the MLS layer has
        // installed ciphersuite-correct ones, so an app and every session cloned
        // from it share a single signing identity (and a restored app keeps its
        // persisted one). On first use the provider only holds placeholder keys
        // (possibly of the wrong ciphersuite), so generate a fresh pair via our
        // own crypto provider and install it.
        let (private_key, signing_identity) =
            if self.identity_provider.mls_signature_keys_installed()? {
                self.create_signing_identity(false)?
            } else {
                self.generate_and_install_signing_identity(false).await?
            };

        self.make_client(private_key, signing_identity)
    }

    pub async fn initialize(&mut self) -> Result<(), MlsError> {
        debug!("Initializing MLS");

        let client = self.build_client().await?;

        self.client = Some(client);
        debug!("MLS client initialization completed successfully");
        Ok(())
    }

    /// Restore a previously persisted MLS group from the configured storage.
    ///
    /// Rebuilds the client (like [`Self::initialize`]) and then loads the group
    /// identified by `group_id` from the [`SlimGroupStateStorage`], skipping the
    /// invite/welcome handshake entirely. The reloaded group carries its own
    /// signer, ratchet tree and epoch secrets from the snapshot, so it is ready
    /// to encrypt/decrypt immediately.
    ///
    /// Requires a persistent storage handle configured via
    /// [`Self::with_group_state_storage`]; loading from the default in-memory
    /// store only succeeds within the same process lifetime.
    pub async fn load(&mut self, group_id: &[u8]) -> Result<(), MlsError> {
        debug!(group = %hex::encode(group_id), "Restoring MLS group from storage");

        let client = self.build_client().await?;

        #[cfg(not(target_arch = "wasm32"))]
        let group = client.load_group(group_id)?;
        #[cfg(target_arch = "wasm32")]
        let group = client.load_group(group_id).await?;

        // Scoped to long-term keys: other providers hold per-clone keys but share
        // one app-identity record, so they can legitimately differ after a
        // rotation. A long-term key cannot rotate.
        if self.identity_provider.holds_long_term_signing_key()? {
            let (_, current_key) = self.identity_provider.get_signature_keys()?;
            if group
                .current_member_signing_identity()?
                .signature_key
                .as_bytes()
                != current_key.as_slice()
            {
                return Err(MlsError::SigningKeyMismatch);
            }
        }

        self.group = Some(group);
        self.client = Some(client);
        debug!("MLS group restored successfully");
        Ok(())
    }

    /// Rotate the signing identity for a single-group app: generate and install
    /// a fresh key, then propose the credential update for this group.
    ///
    /// For an app spanning multiple MLS groups, prefer [`Self::rotate_identity_key`]
    /// once followed by [`Self::create_update_proposal`] per group — calling this
    /// per group would generate a different key each time, so the groups would
    /// diverge from the shared identity.
    pub async fn create_rotation_proposal(&mut self) -> Result<ProposalMsg, MlsError> {
        self.rotate_identity_key().await?;
        self.create_update_proposal().await
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use mls_rs_core::identity::MemberValidationContext;

    use crate::errors::MlsError;
    use slim_auth::identity_claims::IdentityClaims;

    use super::*;
    #[cfg(not(target_arch = "wasm32"))]
    use slim_auth::errors::AuthError;
    use slim_auth::shared_secret::SharedSecret;
    use std::thread;
    use std::time::Duration;

    const SHARED_SECRET: &str = "kjandjansdiasb8udaijdniasdaindasndasndasndasndasndasndasndas";

    /// A key package as made by a member whose clock is `offset` ahead.
    fn key_package_from_a_clock_ahead(
        member: &Mls<SharedSecret, SharedSecret>,
        offset: Duration,
    ) -> Vec<u8> {
        member
            .client
            .as_ref()
            .unwrap()
            .generate_key_package_message(
                Default::default(),
                Default::default(),
                Some(MlsTime::now() + offset),
            )
            .unwrap()
            .to_bytes()
            .unwrap()
    }

    async fn new_member(name: &str) -> Mls<SharedSecret, SharedSecret> {
        let mut mls = Mls::new(
            SharedSecret::new(name, SHARED_SECRET).unwrap(),
            SharedSecret::new(name, SHARED_SECRET).unwrap(),
        );
        mls.initialize().await.unwrap();
        mls
    }

    /// agntcy/slim#2325: a key package is valid from its maker's clock, so
    /// with no slack a member whose clock ran even slightly ahead of the
    /// moderator's could not be added, intermittently. A skew within
    /// `KEY_PACKAGE_CLOCK_SKEW` is tolerated.
    #[tokio::test]
    async fn a_member_within_the_clock_tolerance_can_be_added() {
        let mut moderator = new_member("moderator").await;
        moderator.create_group().unwrap();
        let mut member = new_member("member").await;

        let key_package = key_package_from_a_clock_ahead(&member, Duration::from_secs(30));
        let add = moderator.add_member(&key_package).unwrap();
        member.process_welcome(&add.welcome_message).unwrap();
    }

    /// A member whose clock runs further ahead can't join, and the error says
    /// it's the clock and by how much, so the caller can act on it.
    #[tokio::test]
    async fn a_member_whose_clock_runs_too_far_ahead_gets_a_clock_error() {
        let mut moderator = new_member("moderator").await;
        moderator.create_group().unwrap();
        let member = new_member("member").await;

        let key_package = key_package_from_a_clock_ahead(&member, Duration::from_secs(120));
        let Err(error) = moderator.add_member(&key_package) else {
            panic!("a key package 120s ahead was added");
        };
        assert!(error.to_string().contains("clock"), "{error}");
        match error {
            MlsError::KeyPackageNotYetValid { seconds } => {
                assert!((119..=121).contains(&seconds), "offset {seconds}s");
            }
            other => panic!("expected a clock error, got {other:?}"),
        }
    }

    /// Key packages are valid from before the moment they are made, so the
    /// members already in the group accept them when they process the commit
    /// even if their clocks run behind the new member's.
    #[tokio::test]
    async fn existing_members_accept_a_new_member_added_in_the_same_second() {
        let mut moderator = new_member("moderator").await;
        moderator.create_group().unwrap();
        let mut first = new_member("first").await;
        let add = moderator
            .add_member(&first.generate_key_package().unwrap())
            .unwrap();
        first.process_welcome(&add.welcome_message).unwrap();

        let mut second = new_member("second").await;
        let add = moderator
            .add_member(&second.generate_key_package().unwrap())
            .unwrap();
        first.process_commit(&add.commit_message).unwrap();
        second.process_welcome(&add.welcome_message).unwrap();
    }

    /// A moderator with disk-backed storage must be able to restart, reload its
    /// MLS group from disk via `load`, and keep talking to a member that joined
    /// before the restart — without any re-invite.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_persist_and_restore_group() -> Result<(), Box<dyn std::error::Error>> {
        use slim_persistence::SlimGroupStateStorage;

        let dir = tempfile::tempdir().unwrap();

        // Alice is the group creator, backed by an encrypted SQLite store.
        let storage = SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None)?;
        let mut alice = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        )
        .with_group_state_storage(storage);
        alice.initialize().await?;
        let group_id = alice.create_group()?;

        // Bob joins the group (in-memory is fine for the peer).
        let mut bob = Mls::new(
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
        );
        bob.initialize().await?;
        let bob_kp = bob.generate_key_package()?;
        let add = alice.add_member(&bob_kp)?;
        let bob_group_id = bob.process_welcome(&add.welcome_message)?;
        assert_eq!(group_id, bob_group_id);

        // The group state (post-add) is now on disk. Simulate a restart: drop
        // Alice and rebuild her purely from the persisted snapshot.
        let identity = alice
            .identity_provider()
            .export_identity()
            .unwrap()
            .unwrap();
        drop(alice);

        let reopened = SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None)?;
        assert_eq!(reopened.stored_groups()?, vec![group_id.clone()]);

        let mut alice_restored = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET)
                .unwrap()
                .with_restored_identity(identity)
                .unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        )
        .with_group_state_storage(reopened);
        alice_restored.load(&group_id).await?;
        assert_eq!(alice_restored.get_group_id().unwrap(), group_id);

        // The restored moderator can encrypt and Bob (original) can decrypt.
        let msg = b"hello after restart";
        let encrypted = alice_restored.encrypt_message(msg, vec![])?;
        let (decrypted, _) = bob.decrypt_message(&encrypted)?;
        assert_eq!(decrypted, msg);

        Ok(())
    }

    /// Regression: application messages sent BEFORE a restart advance the
    /// sender's per-sender message-key ratchet (its *generation*) inside the
    /// current epoch — the epoch itself does NOT change. If that ratchet
    /// position is not persisted, a restored sender reloads the last snapshot
    /// (taken at the epoch boundary, generation 0) and re-encrypts at a
    /// generation the receiver already ratcheted past and discarded, producing
    /// "key not available, invalid generation N" on decrypt.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_persist_and_restore_group_after_sending() -> Result<(), Box<dyn std::error::Error>>
    {
        use slim_persistence::SlimGroupStateStorage;

        let dir = tempfile::tempdir().unwrap();

        let storage = SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None)?;
        let mut alice = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        )
        .with_group_state_storage(storage);
        alice.initialize().await?;
        let group_id = alice.create_group()?;

        let mut bob = Mls::new(
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
        );
        bob.initialize().await?;
        let bob_kp = bob.generate_key_package()?;
        let add = alice.add_member(&bob_kp)?;
        bob.process_welcome(&add.welcome_message)?;

        // Alice sends several messages BEFORE restarting: her send ratchet
        // advances and Bob ratchets forward to match (deleting past keys).
        for i in 0..3u8 {
            let m = [b'm', i];
            let ct = alice.encrypt_message(&m, vec![])?;
            let (pt, _) = bob.decrypt_message(&ct)?;
            assert_eq!(pt, m);
        }

        // Restart Alice from the persisted snapshot.
        let identity = alice
            .identity_provider()
            .export_identity()
            .unwrap()
            .unwrap();
        drop(alice);
        let reopened = SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None)?;
        let mut alice_restored = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET)
                .unwrap()
                .with_restored_identity(identity)
                .unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        )
        .with_group_state_storage(reopened);
        alice_restored.load(&group_id).await?;

        // Alice must resume at her advanced generation, not regress to 0, so
        // Bob (already ratcheted forward) can still decrypt.
        let msg = b"hello after sending then restart";
        let encrypted = alice_restored.encrypt_message(msg, vec![])?;
        let (decrypted, _) = bob.decrypt_message(&encrypted)?;
        assert_eq!(decrypted, msg);

        Ok(())
    }

    /// `SharedSecret` that claims a long-term signing key.
    #[cfg(not(target_arch = "wasm32"))]
    #[derive(Clone)]
    struct LongTermKey(SharedSecret);

    #[cfg(not(target_arch = "wasm32"))]
    impl TokenProvider for LongTermKey {
        async fn initialize(&mut self) -> Result<(), AuthError> {
            TokenProvider::initialize(&mut self.0).await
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
        async fn set_signature_keys(&mut self, sk: Vec<u8>, pk: Vec<u8>) -> Result<(), AuthError> {
            self.0.set_signature_keys(sk, pk).await
        }
        fn holds_long_term_signing_key(&self) -> Result<bool, AuthError> {
            Ok(true)
        }
    }

    /// A long-term-key provider's restored group must be bound to the signing
    /// key it was saved under; other providers keep the snapshot signer.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_load_requires_matching_signing_key() -> Result<(), Box<dyn std::error::Error>> {
        use slim_persistence::SlimGroupStateStorage;

        let secret = || SharedSecret::new("alice", SHARED_SECRET).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let storage = SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None)?;
        let mut alice = Mls::new(LongTermKey(secret()), secret()).with_group_state_storage(storage);
        alice.initialize().await?;
        let group_id = alice.create_group()?;
        let same_keys = alice.identity_provider().clone();
        drop(alice);

        let reopen = || SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None);

        let mut other =
            Mls::new(LongTermKey(secret()), secret()).with_group_state_storage(reopen()?);
        let err = other.load(&group_id).await.unwrap_err();
        assert!(matches!(err, MlsError::SigningKeyMismatch), "{err:?}");
        assert!(other.get_group_id().is_none());

        let mut same = Mls::new(same_keys, secret()).with_group_state_storage(reopen()?);
        same.load(&group_id).await?;
        assert_eq!(same.get_group_id().unwrap(), group_id);

        let mut plain = Mls::new(secret(), secret()).with_group_state_storage(reopen()?);
        plain.load(&group_id).await?;
        assert_eq!(plain.get_group_id().unwrap(), group_id);
        Ok(())
    }

    /// Loading a group that was never persisted (default in-memory storage)
    /// must fail rather than silently returning an empty group.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_load_missing_group_fails() {
        let mut mls = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        );
        let err = mls.load(b"does-not-exist").await;
        assert!(err.is_err(), "loading an unknown group must fail");
    }

    /// `curve25519` on this crate must still switch MLS to CURVE25519_AES128,
    /// which is incompatible with browser WebCrypto; wasm always uses P256_AES128.
    /// The P-256 default is pinned in auth's `utils.rs`: asserting it here would
    /// fail whenever unification enables auth's feature alone.
    #[test]
    fn test_default_ciphersuite_matches_auth_ciphersuite() {
        #[cfg(all(not(target_arch = "wasm32"), feature = "curve25519"))]
        assert_eq!(
            ciphersuite_for(false).unwrap(),
            CipherSuite::CURVE25519_AES128
        );

        #[cfg(target_arch = "wasm32")]
        assert_eq!(ciphersuite_for(false).unwrap(), CipherSuite::P256_AES128);
    }

    /// `generate_key_pair` must yield bytes that decode back into the
    /// active ciphersuite's public-key format. In particular this catches
    /// the case where the cipher constant and the key-generation provider
    /// drift apart.
    #[test]
    fn test_generate_key_pair_matches_active_ciphersuite() {
        let (priv_key, pub_key) =
            Mls::<SharedSecret, SharedSecret>::generate_key_pair().expect("key gen");

        assert!(
            !priv_key.as_bytes().is_empty(),
            "private key must not be empty"
        );
        assert!(
            !pub_key.as_bytes().is_empty(),
            "public key must not be empty"
        );

        // Sanity bound on key sizes:
        // - P-256 SEC1 uncompressed pubkey is 65 bytes, secret is 32 bytes
        // - X25519/Ed25519 pubkeys/secrets are 32 bytes
        // We don't pin to an exact size to stay resilient to representation
        // changes in `mls-rs`, but the keys must fit within reasonable bounds.
        assert!(
            pub_key.as_bytes().len() <= 128,
            "public key length {} unexpectedly large",
            pub_key.as_bytes().len()
        );
        assert!(
            priv_key.as_bytes().len() <= 128,
            "private key length {} unexpectedly large",
            priv_key.as_bytes().len()
        );
    }

    #[tokio::test]
    async fn test_mls_creation() -> Result<(), Box<dyn std::error::Error>> {
        let mut mls = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        );

        mls.initialize().await?;
        assert!(mls.client.is_some());
        assert!(mls.group.is_none());
        Ok(())
    }

    // One app identity provider cloned into two sessions (as `SessionLayer`
    // does) must yield a single shared signing identity, and one rotation must
    // update that identity for every session/clone at once.
    #[tokio::test]
    async fn test_app_scoped_signing_identity_shared_and_rotates_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use slim_auth::traits::TokenProvider;

        let provider = SharedSecret::new("app", SHARED_SECRET).unwrap();
        let verifier = SharedSecret::new("app", SHARED_SECRET).unwrap();

        let mut session_a = Mls::new(provider.clone(), verifier.clone());
        let mut session_b = Mls::new(provider.clone(), verifier.clone());

        // The app key is generated at identity construction, so both inits
        // reuse the same installed key rather than generating a fresh one.
        session_a.initialize().await?;
        session_b.initialize().await?;

        let key_a = session_a.identity_provider().get_signature_keys()?.1;
        let key_b = session_b.identity_provider().get_signature_keys()?.1;
        assert!(!key_a.is_empty(), "an MLS key must be installed");
        assert_eq!(
            key_a, key_b,
            "all sessions of one app must share a single signing identity"
        );

        // Rotating the app key once is visible to every session/clone.
        session_a.rotate_identity_key().await?;
        let rotated_a = session_a.identity_provider().get_signature_keys()?.1;
        let rotated_b = session_b.identity_provider().get_signature_keys()?.1;
        assert_ne!(rotated_a, key_a, "rotation must install a new key");
        assert_eq!(
            rotated_a, rotated_b,
            "a single rotation must update the identity for all sessions/clones"
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_group_creation() -> Result<(), Box<dyn std::error::Error>> {
        let mut mls = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        );

        mls.initialize().await?;
        let _group_id = mls.create_group()?;
        assert!(mls.client.is_some());
        assert!(mls.group.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_key_package_generation() -> Result<(), Box<dyn std::error::Error>> {
        let mut mls = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        );

        mls.initialize().await?;
        let key_package = mls.generate_key_package()?;
        assert!(!key_package.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn test_messaging() -> Result<(), Box<dyn std::error::Error>> {
        // alice will work as moderator
        let mut alice = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        );
        let mut bob = Mls::new(
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
        );
        let mut charlie = Mls::new(
            SharedSecret::new("charlie", SHARED_SECRET).unwrap(),
            SharedSecret::new("charlie", SHARED_SECRET).unwrap(),
        );
        let mut daniel = Mls::new(
            SharedSecret::new("daniel", SHARED_SECRET).unwrap(),
            SharedSecret::new("daniel", SHARED_SECRET).unwrap(),
        );

        alice.initialize().await?;
        bob.initialize().await?;
        charlie.initialize().await?;
        daniel.initialize().await?;

        let group_id = alice.create_group()?;

        // add bob to the group
        let bob_key_package = bob.generate_key_package()?;
        let bob_add_res = alice.add_member(&bob_key_package)?;

        let bob_group_id = bob.process_welcome(&bob_add_res.welcome_message)?;
        assert_eq!(group_id, bob_group_id);

        // test encrypt decrypt
        let original_message = b"Hello from Alice 1!";
        let encrypted = alice.encrypt_message(original_message, vec![])?;
        let (decrypted, _) = bob.decrypt_message(&encrypted)?;

        assert_eq!(original_message, decrypted.as_slice());
        assert_ne!(original_message.to_vec(), encrypted);

        assert_eq!(alice.get_epoch().unwrap(), bob.get_epoch().unwrap());
        assert_eq!(alice.get_group_id().unwrap(), bob.get_group_id().unwrap());

        thread::sleep(Duration::from_millis(1000));

        // add charlie
        let charlie_key_package = charlie.generate_key_package()?;
        let charlie_add_res = alice.add_member(&charlie_key_package)?;

        bob.process_commit(&charlie_add_res.commit_message)?;

        let charlie_group_id = charlie.process_welcome(&charlie_add_res.welcome_message)?;
        assert_eq!(group_id, charlie_group_id);

        assert_eq!(alice.get_epoch().unwrap(), bob.get_epoch().unwrap());
        assert_eq!(alice.get_epoch().unwrap(), charlie.get_epoch().unwrap());
        assert_eq!(alice.get_group_id().unwrap(), bob.get_group_id().unwrap());
        assert_eq!(
            alice.get_group_id().unwrap(),
            charlie.get_group_id().unwrap()
        );

        // test encrypt decrypt
        let original_message = b"Hello from Alice 1!";
        let encrypted = alice.encrypt_message(original_message, vec![])?;
        let (decrypted_1, _) = bob.decrypt_message(&encrypted)?;
        let (decrypted_2, _) = charlie.decrypt_message(&encrypted)?;
        assert_eq!(original_message, decrypted_1.as_slice());
        assert_eq!(original_message, decrypted_2.as_slice());

        let original_message = b"Hello from Charlie!";
        let encrypted = charlie.encrypt_message(original_message, vec![])?;
        let (decrypted_1, _) = bob.decrypt_message(&encrypted)?;
        let (decrypted_2, _) = alice.decrypt_message(&encrypted)?;
        assert_eq!(original_message, decrypted_1.as_slice());
        assert_eq!(original_message, decrypted_2.as_slice());

        // remove bob
        let remove_msg = alice.remove_member(&bob_add_res.member_identity)?;
        charlie.process_commit(&remove_msg)?;
        bob.process_commit(&remove_msg)?;
        assert_eq!(alice.get_epoch().unwrap(), charlie.get_epoch().unwrap());
        assert_eq!(
            alice.get_group_id().unwrap(),
            charlie.get_group_id().unwrap()
        );

        // test encrypt decrypt
        let original_message = b"Hello from Alice 1!";
        let encrypted = alice.encrypt_message(original_message, vec![])?;
        let (decrypted, _) = charlie.decrypt_message(&encrypted)?;
        assert_eq!(original_message, decrypted.as_slice());

        let original_message = b"Hello from Charlie!";
        let encrypted = charlie.encrypt_message(original_message, vec![])?;
        let (decrypted, _) = alice.decrypt_message(&encrypted)?;
        assert_eq!(original_message, decrypted.as_slice());

        // add daniel and remove charlie
        let daniel_key_package = daniel.generate_key_package()?;
        let daniel_add_res = alice.add_member(&daniel_key_package)?;

        charlie.process_commit(&daniel_add_res.commit_message)?;

        let daniel_group_id = daniel.process_welcome(&daniel_add_res.welcome_message)?;
        assert_eq!(group_id, daniel_group_id);
        assert_eq!(alice.get_epoch().unwrap(), charlie.get_epoch().unwrap());
        assert_eq!(alice.get_epoch().unwrap(), daniel.get_epoch().unwrap());
        assert_eq!(
            alice.get_group_id().unwrap(),
            daniel.get_group_id().unwrap()
        );
        assert_eq!(
            alice.get_group_id().unwrap(),
            charlie.get_group_id().unwrap()
        );

        let commit = alice.remove_member(&charlie_add_res.member_identity)?;

        daniel.process_commit(&commit)?;
        assert_eq!(alice.get_epoch().unwrap(), daniel.get_epoch().unwrap());
        assert_eq!(
            alice.get_group_id().unwrap(),
            daniel.get_group_id().unwrap()
        );

        // test encrypt decrypt
        let original_message = b"Hello from Alice 1!";
        let encrypted = alice.encrypt_message(original_message, vec![])?;
        let (decrypted, _) = daniel.decrypt_message(&encrypted)?;
        assert_eq!(original_message, decrypted.as_slice());

        Ok(())
    }

    #[tokio::test]
    async fn test_decrypt_message() -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        );
        let mut bob = Mls::new(
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
        );

        alice.initialize().await?;
        bob.initialize().await?;
        let _group_id = alice.create_group()?;

        let bob_key_package = bob.generate_key_package()?;
        let res = alice.add_member(&bob_key_package)?;
        let _bob_group_id = bob.process_welcome(&res.welcome_message)?;

        let message = b"Test message";
        let encrypted = alice.encrypt_message(message, vec![])?;

        let (decrypted, _) = bob.decrypt_message(&encrypted)?;
        assert_eq!(decrypted, message);

        Ok(())
    }

    #[tokio::test]
    async fn test_shared_secret_rotation_same_identity() -> Result<(), Box<dyn std::error::Error>> {
        let identity_a = SharedSecret::new("alice", SHARED_SECRET).unwrap();

        // make sure the token provider is rotating the tokens
        let token_a = identity_a.get_token().unwrap();
        let token_b = identity_a.get_token().unwrap();
        assert!(token_a != token_b);

        let mut alice = Mls::new(identity_a.clone(), identity_a.clone());

        let identity_b = SharedSecret::new("bob", SHARED_SECRET).unwrap();
        let mut bob = Mls::new(identity_b.clone(), identity_b.clone());

        alice.initialize().await?;
        bob.initialize().await?;
        let _group_id = alice.create_group()?;

        let bob_key_package = bob.generate_key_package()?;
        let result = alice.add_member(&bob_key_package)?;
        let welcome_message = result.welcome_message;
        let _bob_group_id = bob.process_welcome(&welcome_message)?;

        let message1 = b"Message with secret_v1";
        let encrypted1 = alice.encrypt_message(message1, vec![])?;
        let (decrypted1, _) = bob.decrypt_message(&encrypted1)?;
        assert_eq!(decrypted1, message1);

        let mut alice_rotated_secret = Mls::new(
            SharedSecret::new(
                "alice",
                "kjandjansdiasb8udaijdniasdaindasndasndasndasndasndasndasndas123",
            )
            .unwrap(),
            SharedSecret::new(
                "alice",
                "kjandjansdiasb8udaijdniasdaindasndasndasndasndasndasndasndas123",
            )
            .unwrap(),
        );
        alice_rotated_secret.initialize().await?;

        let message2 = b"Message with rotated secret";
        let encrypted2_result = alice_rotated_secret.encrypt_message(message2, vec![]);
        assert!(encrypted2_result.is_err());

        let message3 = b"Message from original alice after secret rotation";
        let encrypted3 = alice.encrypt_message(message3, vec![])?;
        let (decrypted3, _) = bob.decrypt_message(&encrypted3)?;
        assert_eq!(decrypted3, message3);

        Ok(())
    }

    #[tokio::test]
    async fn test_full_credential_rotation_flow() -> Result<(), Box<dyn std::error::Error>> {
        let secret_m = SharedSecret::new("moderator", SHARED_SECRET).unwrap();
        let mut moderator = Mls::new(secret_m.clone(), secret_m.clone());
        moderator.initialize().await?;
        let _group_id = moderator.create_group()?;

        let secret_a = SharedSecret::new("alice", SHARED_SECRET).unwrap();
        let mut alice = Mls::new(secret_a.clone(), secret_a.clone());
        alice.initialize().await?;

        let secret_b = SharedSecret::new("bob", SHARED_SECRET).unwrap();
        let mut bob = Mls::new(secret_b.clone(), secret_b.clone());
        bob.initialize().await?;

        // Moderator adds Alice to the group
        let alice_key_package = alice.generate_key_package()?;
        let result = moderator.add_member(&alice_key_package)?;
        let welcome_alice = result.welcome_message;
        let _alice_group_id = alice.process_welcome(&welcome_alice)?;

        // Moderator adds Bob to the group
        let bob_key_package = bob.generate_key_package()?;
        let result = moderator.add_member(&bob_key_package)?;
        let commit_bob = result.commit_message;
        let welcome_bob = result.welcome_message;
        let _bob_group_id = bob.process_welcome(&welcome_bob)?;

        // Only Alice needs to process Bob's addition (Bob wasn't in the group when Alice was added)
        alice.process_commit(&commit_bob)?;

        let message1 = b"Message before rotation";
        let encrypted1 = alice.encrypt_message(message1, vec![])?;
        let (decrypted1, _) = bob.decrypt_message(&encrypted1)?;
        assert_eq!(decrypted1, message1);

        // Alice create a proposal
        let rotation_proposal = alice.create_rotation_proposal().await?;

        // send proposal to the moderator
        let commit = moderator.process_proposal(&rotation_proposal, true)?;
        // send proposal also to bob
        bob.process_proposal(&rotation_proposal, false)?;

        // broadcast the commit message
        alice.process_commit(&commit)?;
        bob.process_commit(&commit)?;

        // Test messaging after rotation
        // Bob can decrypt Alice's encrypted message
        let message2 = b"Message after rotation from alice";
        let encrypted2 = alice.encrypt_message(message2, vec![])?;
        let (decrypted2, _) = bob.decrypt_message(&encrypted2)?;
        assert_eq!(decrypted2, message2);

        // ... and Alice can decrypt Bob's encrypted message
        let message3 = b"Message after rotation from bob";
        let encrypted3 = bob.encrypt_message(message3, vec![])?;
        let (decrypted3, _) = alice.decrypt_message(&encrypted3)?;
        assert_eq!(decrypted3, message3);

        // Verify epochs are synchronized
        assert_eq!(
            alice.get_epoch(),
            bob.get_epoch(),
            "Alice and Bob epochs should match after rotation"
        );
        assert_eq!(
            alice.get_epoch(),
            moderator.get_epoch(),
            "Alice and Moderator epochs should match after rotation"
        );

        // The end.
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Test Helpers
    // -------------------------------------------------------------------------
    async fn init_identity(
        name: &str,
        _path: &str,
    ) -> Result<Mls<SharedSecret, SharedSecret>, Box<dyn std::error::Error>> {
        let mut mls = Mls::new(
            SharedSecret::new(name, SHARED_SECRET).unwrap(),
            SharedSecret::new(name, SHARED_SECRET).unwrap(),
        );
        mls.initialize().await?;
        Ok(mls)
    }

    fn extract_token_and_pubkey(mls: &Mls<SharedSecret, SharedSecret>) -> (&String, Vec<u8>) {
        let stored = mls
            .stored_identity
            .as_ref()
            .expect("stored identity exists");
        let token = stored
            .last_credential
            .as_ref()
            .expect("stored credential exists");
        (token, stored.public_key_bytes.clone())
    }

    fn build_fake_identity_with_other_key(
        stolen_token: &str,
    ) -> (SigningIdentity, SignaturePublicKey) {
        let (_priv, attacker_pub) =
            Mls::<SharedSecret, SharedSecret>::generate_key_pair().expect("key gen");
        let stolen_cred = BasicCredential::new(stolen_token.as_bytes().to_vec());
        let signing_id = SigningIdentity::new(stolen_cred.into_credential(), attacker_pub.clone());
        (signing_id, attacker_pub)
    }

    fn verify_token_embeds_pubkey(token: &str, expected_pubkey_bytes: &[u8]) {
        let verifier = SharedSecret::new("alice", SHARED_SECRET).unwrap();
        let claims_json: serde_json::Value = verifier.get_claims(token).expect("claims");
        let claims = IdentityClaims::from_json(&claims_json).expect("identity claims");
        assert_eq!(
            claims.public_key,
            BASE64.encode(expected_pubkey_bytes),
            "Token must embed expected public key"
        );
    }

    // -------------------------------------------------------------------------
    // TEST: Token-only theft with different attacker key triggers PublicKeyMismatch
    // -------------------------------------------------------------------------
    #[tokio::test]
    async fn test_security_identity_theft_attack() -> Result<(), Box<dyn std::error::Error>> {
        // Threat model: attacker steals Alice's token, NOT her private key.

        let mut alice = init_identity("alice", "/tmp/mls_test_security_alice").await?;
        let mut charlie = init_identity("charlie", "/tmp/mls_test_security_charlie").await?;

        // Group setup
        let _group_id = alice.create_group()?;
        let charlie_key_package = charlie.generate_key_package()?;
        let charlie_add_res = alice.add_member(&charlie_key_package)?;
        charlie.process_welcome(&charlie_add_res.welcome_message)?;

        // Sanity application message
        let msg = b"Hello from the real Alice!";
        let encrypted = alice.encrypt_message(msg, vec![])?;
        let (decrypted, _) = charlie.decrypt_message(&encrypted)?;
        assert_eq!(decrypted, msg);

        // Extract stolen artifacts
        let (alice_token, alice_pub_bytes) = extract_token_and_pubkey(&alice);

        // Build fake identity with a different key
        let (fake_identity, attacker_pub) = build_fake_identity_with_other_key(alice_token);

        let alice_pub_b64 = BASE64.encode(&alice_pub_bytes);
        let attacker_pub_b64 = BASE64.encode(attacker_pub.as_ref());
        assert_ne!(
            alice_pub_b64, attacker_pub_b64,
            "Precondition: attacker key must differ"
        );

        // Validate
        let verifier = SharedSecret::new("alice", SHARED_SECRET).unwrap();
        let provider = SlimIdentityProvider::new(verifier.clone());
        let validation_res =
            provider.validate_member(&fake_identity, None, MemberValidationContext::None);

        assert!(
            matches!(validation_res, Err(MlsError::PublicKeyMismatch { .. })),
            "Expected PublicKeyMismatch for stolen token + different key"
        );

        // Show claims mismatch
        let claims_json: serde_json::Value = verifier
            .get_claims(alice_token.as_str())
            .expect("claims parse");
        let claims = IdentityClaims::from_json(&claims_json).expect("claims map");
        assert_ne!(
            claims.public_key, attacker_pub_b64,
            "Token-bound key must differ from attacker key"
        );

        Ok(())
    }

    // -------------------------------------------------------------------------
    // TEST: Token + correct public key but wrong private key => MLS signature failure
    // -------------------------------------------------------------------------
    #[tokio::test]
    async fn test_signature_mismatch_stolen_token_wrong_private_key()
    -> Result<(), Box<dyn std::error::Error>> {
        // Attacker has Alice's token + public key, but not her private key.

        let alice = init_identity("alice", "/tmp/mls_test_sig_mismatch_alice").await?;
        let (alice_token, alice_pub_bytes) = extract_token_and_pubkey(&alice);

        // Verify token correctness
        verify_token_embeds_pubkey(alice_token, &alice_pub_bytes);

        // Attacker key pair
        let (attacker_priv, _attacker_pub) =
            Mls::<SharedSecret, SharedSecret>::generate_key_pair()?;

        // Build signing identity using Alice's token + Alice's public key (public part matches)
        let alice_pub = SignaturePublicKey::new(alice_pub_bytes.clone());
        let stolen_cred = BasicCredential::new(alice_token.as_bytes().to_vec());
        let fake_identity = SigningIdentity::new(stolen_cred.into_credential(), alice_pub.clone());

        // Build MLS client with mismatched private key
        let verifier = SharedSecret::new("alice", SHARED_SECRET).unwrap();
        let crypto_provider = crate::crypto::default_crypto_provider();
        let identity_provider = SlimIdentityProvider::new(verifier.clone());
        let client = Client::builder()
            .identity_provider(identity_provider)
            .crypto_provider(crypto_provider)
            .signing_identity(
                fake_identity,
                attacker_priv.clone(),
                ciphersuite_for(false).unwrap(),
            )
            .build();

        // Operations expected to fail
        let group_res = client.create_group(ExtensionList::default(), Default::default(), None);

        let keypkg_res =
            client.generate_key_package_message(Default::default(), Default::default(), None);

        assert!(
            group_res.is_err() || keypkg_res.is_err(),
            "Expected at least one MLS operation failure (signature mismatch)"
        );

        Ok(())
    }

    // A key package carrying another member's token but signed with a different
    // key must not read as that member's identity.
    #[tokio::test]
    async fn test_key_package_identity_rejects_a_stolen_token()
    -> Result<(), Box<dyn std::error::Error>> {
        use mls_rs::identity::basic::BasicIdentityProvider;

        let alice = init_identity("alice", "").await?;
        let verifier = init_identity("bob", "").await?;
        let (alice_token, _) = extract_token_and_pubkey(&alice);

        // The attacker signs with its own key; its client does not validate
        // identities, so it can build a key package around Alice's token.
        let (attacker_priv, attacker_pub) = Mls::<SharedSecret, SharedSecret>::generate_key_pair()?;
        let stolen_identity = SigningIdentity::new(
            BasicCredential::new(alice_token.as_bytes().to_vec()).into_credential(),
            attacker_pub,
        );
        let attacker = Client::builder()
            .identity_provider(BasicIdentityProvider::new())
            .crypto_provider(crate::crypto::default_crypto_provider())
            .signing_identity(
                stolen_identity,
                attacker_priv,
                ciphersuite_for(false).unwrap(),
            )
            .build();
        let stolen_key_package = attacker
            .generate_key_package_message(Default::default(), Default::default(), None)?
            .to_bytes()?;

        let result = verifier.key_package_identity(&stolen_key_package);
        assert!(
            matches!(result, Err(MlsError::PublicKeyMismatch { .. })),
            "{result:?}"
        );

        // Alice's own key package still reads as her identity.
        let genuine = alice.generate_key_package()?;
        assert_eq!(
            verifier.key_package_identity(&genuine)?,
            alice.identity.clone().unwrap().into_bytes()
        );
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Direct IdentityProvider coverage (paths not exercised by the group flows).
    // -------------------------------------------------------------------------

    /// Build a genuine `SigningIdentity` whose embedded token matches its
    /// public key, plus a provider that can verify it.
    async fn genuine_identity(
        name: &str,
    ) -> Result<(SlimIdentityProvider<SharedSecret>, SigningIdentity), Box<dyn std::error::Error>>
    {
        let mls = init_identity(name, "").await?;
        let (token, pub_bytes) = extract_token_and_pubkey(&mls);
        let pubkey = SignaturePublicKey::new(pub_bytes.clone());
        let cred = BasicCredential::new(token.as_bytes().to_vec());
        let signing_identity = SigningIdentity::new(cred.into_credential(), pubkey);
        let provider = SlimIdentityProvider::new(SharedSecret::new(name, SHARED_SECRET).unwrap());
        Ok((provider, signing_identity))
    }

    #[tokio::test]
    async fn test_identity_provider_validate_member_ok() -> Result<(), Box<dyn std::error::Error>> {
        let (provider, signing_identity) = genuine_identity("alice").await?;
        let res = provider.validate_member(&signing_identity, None, MemberValidationContext::None);
        assert!(res.is_ok(), "genuine identity must validate: {:?}", res);
        Ok(())
    }

    #[tokio::test]
    async fn test_identity_provider_identity_returns_subject()
    -> Result<(), Box<dyn std::error::Error>> {
        let (provider, signing_identity) = genuine_identity("alice").await?;
        let identity = provider.identity(&signing_identity, &ExtensionList::default())?;
        let subject = String::from_utf8(identity)?;
        assert!(
            subject.starts_with("alice"),
            "subject should be the identity id, got {subject}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_identity_provider_external_sender_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let (provider, signing_identity) = genuine_identity("alice").await?;
        let res = provider.validate_external_sender(&signing_identity, None, None);
        assert!(
            matches!(res, Err(MlsError::ExternalCommitNotSupported)),
            "external senders must be rejected, got {:?}",
            res
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_identity_provider_valid_successor_same_subject()
    -> Result<(), Box<dyn std::error::Error>> {
        let (provider, signing_identity) = genuine_identity("alice").await?;
        // Same identity => same subject => valid succession.
        let ok = provider.valid_successor(
            &signing_identity,
            &signing_identity,
            &ExtensionList::default(),
        )?;
        assert!(ok, "same-subject succession must be valid");
        Ok(())
    }

    #[tokio::test]
    async fn test_identity_provider_valid_successor_different_subject()
    -> Result<(), Box<dyn std::error::Error>> {
        // The provider verifies tokens via the shared secret, so a "bob" token
        // signed with the same secret verifies but resolves to a different
        // subject, which must be rejected as a successor for "alice".
        let (provider, alice_identity) = genuine_identity("alice").await?;
        let (_bob_provider, bob_identity) = genuine_identity("bob").await?;
        let ok =
            provider.valid_successor(&alice_identity, &bob_identity, &ExtensionList::default())?;
        assert!(!ok, "different-subject succession must be rejected");
        Ok(())
    }

    #[tokio::test]
    async fn test_identity_provider_supported_types_is_basic()
    -> Result<(), Box<dyn std::error::Error>> {
        let (provider, _id) = genuine_identity("alice").await?;
        assert_eq!(
            provider.supported_types(),
            vec![mls_rs::identity::CredentialType::BASIC]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_rejoin_member() -> Result<(), Box<dyn std::error::Error>> {
        // Setup: alice (moderator), bob, charlie in a group
        let mut alice = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        );
        let mut bob = Mls::new(
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
            SharedSecret::new("bob", SHARED_SECRET).unwrap(),
        );
        let mut charlie = Mls::new(
            SharedSecret::new("charlie", SHARED_SECRET).unwrap(),
            SharedSecret::new("charlie", SHARED_SECRET).unwrap(),
        );

        alice.initialize().await?;
        bob.initialize().await?;
        charlie.initialize().await?;

        alice.create_group()?;

        // Add bob
        let bob_key_package = bob.generate_key_package()?;
        let bob_add_res = alice.add_member(&bob_key_package)?;
        bob.process_welcome(&bob_add_res.welcome_message)?;

        // Add charlie
        let charlie_key_package = charlie.generate_key_package()?;
        let charlie_add_res = alice.add_member(&charlie_key_package)?;
        bob.process_commit(&charlie_add_res.commit_message)?;
        charlie.process_welcome(&charlie_add_res.welcome_message)?;

        // All three at the same epoch
        assert_eq!(alice.get_epoch().unwrap(), bob.get_epoch().unwrap());
        assert_eq!(alice.get_epoch().unwrap(), charlie.get_epoch().unwrap());

        // Bob goes offline. Simulate epoch advancing without bob:
        // Remove charlie and re-add charlie (bob doesn't process these commits)
        let _remove_charlie_commit = alice.remove_member(&charlie_add_res.member_identity)?;
        // charlie processes its own removal (optional, but keeps charlie in sync for re-add)
        // bob does NOT process this — he's offline

        let charlie_rejoin_kp = charlie.generate_key_package()?;
        let charlie_readd_res = alice.add_member(&charlie_rejoin_kp)?;
        charlie.process_welcome(&charlie_readd_res.welcome_message)?;
        // bob still doesn't process — his epoch is now stale

        let epoch_before_rejoin = alice.get_epoch().unwrap();
        assert_ne!(epoch_before_rejoin, bob.get_epoch().unwrap()); // bob is stale

        // Bob wants to rejoin — generate a fresh key package
        let bob_rejoin_kp = bob.generate_key_package()?;

        // Alice performs the rejoin: remove old bob + re-add with new key package
        let rejoin_res = alice.rejoin_member(&bob_add_res.member_identity, &bob_rejoin_kp)?;

        // Charlie processes the commit
        charlie.process_commit(&rejoin_res.commit_message)?;

        // Bob processes the welcome to get back in sync
        let bob_group_id = bob.process_welcome(&rejoin_res.welcome_message)?;
        assert_eq!(bob_group_id, alice.get_group_id().unwrap());

        // All three should be at the same epoch (advanced by 1 from the rejoin)
        let epoch_after_rejoin = alice.get_epoch().unwrap();
        assert_eq!(epoch_after_rejoin, epoch_before_rejoin + 1);
        assert_eq!(alice.get_epoch().unwrap(), bob.get_epoch().unwrap());
        assert_eq!(alice.get_epoch().unwrap(), charlie.get_epoch().unwrap());

        // Verify messaging still works after rejoin
        let original = b"Hello after rejoin!";
        let encrypted = alice.encrypt_message(original, vec![])?;
        let (decrypted_bob, _) = bob.decrypt_message(&encrypted)?;
        let (decrypted_charlie, _) = charlie.decrypt_message(&encrypted)?;
        assert_eq!(original, decrypted_bob.as_slice());
        assert_eq!(original, decrypted_charlie.as_slice());

        // Bob can also send messages
        let bob_msg = b"Bob is back!";
        let encrypted = bob.encrypt_message(bob_msg, vec![])?;
        let (decrypted_alice, _) = alice.decrypt_message(&encrypted)?;
        let (decrypted_charlie, _) = charlie.decrypt_message(&encrypted)?;
        assert_eq!(bob_msg, decrypted_alice.as_slice());
        assert_eq!(bob_msg, decrypted_charlie.as_slice());

        Ok(())
    }

    /// A commit of pending proposals that carry no path (here an add) has to keep the
    /// signer of the group even when the provider holds a key the group has not
    /// adopted: the committer's later messages are checked against its leaf.
    #[tokio::test]
    async fn pending_proposals_without_a_path_keep_the_signer()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = init_identity("alice", "").await?;
        let mut bob = init_identity("bob", "").await?;
        let carol = init_identity("carol", "").await?;
        alice.create_group()?;
        let added = alice.add_member(&bob.generate_key_package()?)?;
        bob.process_welcome(&added.welcome_message)?;

        alice.rotate_identity_key().await?;

        let proposal = bob.group.as_mut().unwrap().propose_add(
            MlsMessage::from_bytes(&carol.generate_key_package()?)?,
            vec![],
        )?;
        let commit = alice.process_proposal(&proposal.to_bytes()?, true)?;
        bob.process_commit(&commit)?;

        let sealed = alice.encrypt_message(b"after", vec![])?;
        assert_eq!(bob.decrypt_message(&sealed)?.0, b"after");
        Ok(())
    }

    fn assert_talk(
        a: &mut Mls<SharedSecret, SharedSecret>,
        b: &mut Mls<SharedSecret, SharedSecret>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sealed = a.encrypt_message(b"ping", vec![])?;
        assert_eq!(b.decrypt_message(&sealed)?.0, b"ping");
        let sealed = b.encrypt_message(b"pong", vec![])?;
        assert_eq!(a.decrypt_message(&sealed)?.0, b"pong");
        Ok(())
    }

    /// The joiner signs with the key its key package carries, so a provider key that
    /// changed since `initialize` does not make its messages fail.
    #[tokio::test]
    async fn a_member_signs_with_the_key_of_the_key_package_it_joined_with()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = init_identity("alice", "").await?;
        let mut bob = init_identity("bob", "").await?;
        alice.create_group()?;

        bob.rotate_identity_key().await?;
        let added = alice.add_member(&bob.generate_key_package()?)?;
        bob.process_welcome(&added.welcome_message)?;

        assert_talk(&mut alice, &mut bob)
    }

    /// A rotation between the key package and its Welcome must not move the signer
    /// to the provider's new key either.
    #[tokio::test]
    async fn a_rotation_between_a_key_package_and_its_welcome_keeps_the_signer()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = init_identity("alice", "").await?;
        let mut bob = init_identity("bob", "").await?;
        alice.create_group()?;

        bob.rotate_identity_key().await?;
        let key_package = bob.generate_key_package()?;
        bob.rotate_identity_key().await?;
        let added = alice.add_member(&key_package)?;
        bob.process_welcome(&added.welcome_message)?;

        assert_talk(&mut alice, &mut bob)
    }

    /// With several key packages out, a Welcome joins with the signer of the one it answers,
    /// not of the newest.
    #[tokio::test]
    async fn a_welcome_for_an_older_key_package_joins_with_its_own_signer()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = init_identity("alice", "").await?;
        let mut bob = init_identity("bob", "").await?;
        alice.create_group()?;

        bob.rotate_identity_key().await?;
        let older = bob.generate_key_package()?;
        bob.rotate_identity_key().await?;
        let _newer = bob.generate_key_package()?;
        let added = alice.add_member(&older)?;
        bob.process_welcome(&added.welcome_message)?;

        assert_talk(&mut alice, &mut bob)?;
        assert_eq!(bob.pending_key_packages().len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_key_package_is_forgotten_once_its_welcome_is_used()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = init_identity("alice", "").await?;
        let mut bob = init_identity("bob", "").await?;
        alice.create_group()?;

        let key_package = bob.generate_key_package()?;
        assert_eq!(bob.pending_key_packages().len(), 1);
        let added = alice.add_member(&key_package)?;
        bob.process_welcome(&added.welcome_message)?;

        assert!(bob.pending_key_packages().is_empty());
        assert!(bob.key_packages.key_packages().is_empty());
        Ok(())
    }

    /// Key packages that no Welcome answers do not pile up: past the limit the oldest goes,
    /// and a Welcome for it fails rather than joining with another key.
    #[tokio::test]
    async fn unanswered_key_packages_are_capped() -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = init_identity("alice", "").await?;
        let mut carol = init_identity("carol", "").await?;
        let mut bob = init_identity("bob", "").await?;
        alice.create_group()?;
        carol.create_group()?;

        let oldest = bob.generate_key_package()?;
        let mut newest = oldest.clone();
        for _ in 0..MAX_PENDING_KEY_PACKAGES {
            newest = bob.generate_key_package()?;
        }
        assert_eq!(bob.pending_key_packages().len(), MAX_PENDING_KEY_PACKAGES);
        assert_eq!(
            bob.key_packages.key_packages().len(),
            MAX_PENDING_KEY_PACKAGES
        );

        let evicted = alice.add_member(&oldest)?;
        assert!(bob.process_welcome(&evicted.welcome_message).is_err());
        assert!(bob.group.is_none());

        let added = carol.add_member(&newest)?;
        bob.process_welcome(&added.welcome_message)?;
        assert_talk(&mut carol, &mut bob)
    }

    /// A pending commit that is left set refuses every later commit.
    #[tokio::test]
    async fn a_commit_that_cannot_be_serialized_is_not_left_pending()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut alice = init_identity("alice", "").await?;
        let mut bob = init_identity("bob", "").await?;
        alice.create_group()?;
        let added = alice.add_member(&bob.generate_key_package()?)?;
        bob.process_welcome(&added.welcome_message)?;

        let group = alice.group.as_mut().unwrap();
        let removal = group.commit_builder().remove_member(1)?.build()?;
        assert!(group.has_pending_commit());

        // A removal has no Welcome to serialize.
        let err = Mls::<SharedSecret, SharedSecret>::or_clear_pending(group, || {
            removal
                .welcome_messages
                .first()
                .ok_or(MlsError::NoWelcomeMessage)
                .map(|_| ())
        })
        .unwrap_err();
        assert!(matches!(err, MlsError::NoWelcomeMessage), "{err:?}");
        assert!(!group.has_pending_commit());

        alice.remove_member(&added.member_identity)?;
        Ok(())
    }

    /// `rejoin_member` advances the epoch, so it has to be persisted like the other commits.
    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn test_rejoin_member_is_persisted() -> Result<(), Box<dyn std::error::Error>> {
        use slim_persistence::SlimGroupStateStorage;

        let dir = tempfile::tempdir().unwrap();
        let storage = SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None)?;
        let mut alice = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        )
        .with_group_state_storage(storage);
        alice.initialize().await?;
        let group_id = alice.create_group()?;

        let mut bob = init_identity("bob", "").await?;
        let added = alice.add_member(&bob.generate_key_package()?)?;
        bob.process_welcome(&added.welcome_message)?;

        let bob_again = init_identity("bob", "").await?;
        alice.rejoin_member(&added.member_identity, &bob_again.generate_key_package()?)?;
        let epoch = alice.get_epoch().unwrap();

        let identity = alice
            .identity_provider()
            .export_identity()
            .unwrap()
            .unwrap();
        drop(alice);
        let reopened = SlimGroupStateStorage::open_sqlite(dir.path(), "alice", None)?;
        let mut restored = Mls::new(
            SharedSecret::new("alice", SHARED_SECRET)
                .unwrap()
                .with_restored_identity(identity)
                .unwrap(),
            SharedSecret::new("alice", SHARED_SECRET).unwrap(),
        )
        .with_group_state_storage(reopened);
        restored.load(&group_id).await?;
        assert_eq!(restored.get_epoch(), Some(epoch));
        Ok(())
    }
}
