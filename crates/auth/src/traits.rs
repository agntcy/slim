// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Common traits for authentication mechanisms.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::errors::AuthError;
use crate::identity_claims::IdentityClaims;
use crate::metadata::MetadataMap;

/// Standard JWT Claims structure that includes the registered claims
/// as specified in RFC 7519.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct StandardClaims {
    /// Issuer (who issued the JWT)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,

    /// Subject (whom the JWT is about)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,

    /// Audience (who the JWT is intended for)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<Vec<String>>,

    /// Expiration time (when the JWT expires)
    pub exp: u64,

    /// Issued at (when the JWT was issued)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<u64>,

    /// JWT ID (unique identifier for this JWT)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,

    /// Not before (when the JWT starts being valid)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<u64>,

    // Additional custom claims can be added by the user
    #[serde(flatten)]
    pub custom_claims: MetadataMap,
}

impl StandardClaims {
    /// Creates a new instance of `StandardClaims` with the required fields.
    pub fn new(exp: u64) -> Self {
        Self {
            iss: None,
            sub: None,
            aud: None,
            exp,
            iat: None,
            jti: None,
            nbf: None,
            custom_claims: MetadataMap::new(),
        }
    }
}

/// Trait for verifying JWT tokens
#[trait_variant::make(Send)]
pub trait Verifier {
    /// Initializes the verifier asynchronously.
    async fn initialize(&mut self) -> Result<(), AuthError>;

    /// Verifies the token against the keys the verifier already holds.
    ///
    /// This never waits for the network. A verifier that gets its keys from a remote
    /// source fetches them in `initialize` and keeps them current in the background;
    /// until the keys for the token are there, it returns [`AuthError::WouldBlockOn`],
    /// and the caller may retry.
    fn verify(&self, token: impl AsRef<str>) -> Result<(), AuthError>;

    /// Gets the claims from the token after verifying it, as [`Verifier::verify`] does:
    /// against the keys already held, returning [`AuthError::WouldBlockOn`] while they are
    /// not there yet.
    ///
    /// These are the claims of the token. A verifier that completes claims in
    /// [`Verifier::get_extended_claims`] and caches the result may return those completed
    /// claims here for a token it has already seen; it never fetches anything itself.
    fn get_claims<Claims>(&self, token: impl AsRef<str>) -> Result<Claims, AuthError>
    where
        Claims: DeserializeOwned + Send;

    /// Gets the claims from the token after verifying it, and may complete them with
    /// data that needs the network (for OIDC, the userinfo endpoint).
    ///
    /// This is the method a server middleware calls for each request, because it is the
    /// only one that may wait. The default returns [`Verifier::get_claims`], which is
    /// right for every verifier whose claims are all in the token.
    ///
    /// # Performance
    ///
    /// The middleware calls it for every incoming request, on the hot path. An override
    /// that does network I/O should cache what it fetched (per token, with an expiry that
    /// does not outlive the token) and serve repeated requests from the cache, as
    /// `OidcVerifier` does with its claim cache. Without a cache, each request waits for
    /// a round trip and loads the remote service.
    ///
    /// # Implementing it
    ///
    /// A verifier that completes the claims overrides this method and
    /// [`Verifier::has_extended_claims`] together, returning `true` from the latter:
    ///
    /// - Verify the token first, as `get_claims` does, and never return claims of a token
    ///   that failed verification. Completing the claims must not weaken the check.
    /// - Return [`AuthError::WouldBlockOn`] in the same cases as `get_claims` (signing
    ///   keys not cached yet). The middleware retries for a short time, then answers
    ///   `503`.
    /// - Treat the extra data as best effort when the token alone is enough to
    ///   authenticate: a failed lookup returns the token's claims.
    /// - Keep the token's claims when they conflict with the extra data.
    ///
    /// `get_claims`, `verify` and the other synchronous methods never call it. They do
    /// not fetch extra data, though `get_claims` may return what an earlier call to this
    /// method cached.
    async fn get_extended_claims<Claims>(
        &self,
        token: impl AsRef<str> + Send,
    ) -> Result<Claims, AuthError>
    where
        Claims: DeserializeOwned + Send,
    {
        let claims = self.get_claims(token);
        async move { claims }
    }

    /// Whether [`Verifier::get_extended_claims`] returns more than
    /// [`Verifier::get_claims`] does for `token`.
    ///
    /// A server middleware that sees `false` verifies with the synchronous `get_claims`,
    /// inline, and skips the asynchronous path (it still waits for signing keys that are
    /// not cached yet). A verifier that sees `true` goes through `get_extended_claims`.
    /// The answer is per token, so a verifier that caches its extended claims can say
    /// `false` for a token whose claims it already holds, and `get_claims` then returns
    /// them.
    ///
    /// The default is `false`. A verifier that overrides `get_extended_claims` must
    /// return `true` while it has something to add: otherwise the middleware never calls
    /// the override.
    fn has_extended_claims(&self, _token: impl AsRef<str>) -> bool {
        false
    }

    /// Verifies the token and returns the subject it identifies.
    ///
    /// Required rather than defaulted, so a verifier that wraps another (or binds
    /// keys differently, e.g. DPoP) cannot silently lose an override. Verifiers
    /// whose tokens carry the subject as a plain claim can call
    /// [`subject_from_claims`].
    fn get_subject(&self, token: impl AsRef<str>) -> Result<String, AuthError>;

    /// Verifies the token and checks that it is bound to `public_key` (e.g. the
    /// MLS signature public key). Fails with
    /// [`AuthError::PublicKeyMismatch`] if the token is bound to a different key.
    ///
    /// Required for the same reason as [`Verifier::get_subject`]. Verifiers
    /// whose tokens carry the base64-encoded key in a `pubkey` claim can call
    /// [`verify_pubkey_claim_binding`]; others (e.g. DPoP `cnf`/`jkt`
    /// confirmation) check their own binding.
    ///
    /// Only MLS calls this method. A verifier for a scheme that has no MLS support returns
    /// [`AuthError::MlsNotSupported`] from it.
    fn verify_key_binding(
        &self,
        token: impl AsRef<str>,
        public_key: &[u8],
    ) -> Result<(), AuthError>;

    /// [`Verifier::get_subject`] for a credential a group admitted earlier and still holds
    /// as a leaf of its tree.
    ///
    /// MLS asks for the identity of every leaf when a member is added, when a message
    /// is decrypted and when a member joins, for as long as the group lives, and a group
    /// outlives the token its members joined with. A verifier that rejects expired tokens
    /// may accept an expired one here, as long as the token is otherwise valid (signature,
    /// issuer). The credential was checked with [`Verifier::verify_key_binding`] when the
    /// member was admitted.
    ///
    /// Only for an identity that outlives its tokens: a `did:key` is one, so the verifier
    /// of its tokens ([`VerifierJwt::with_lapsed_members`](crate::jwt::VerifierJwt))
    /// takes them. The JWT, OIDC, SPIRE and shared secret verifiers do not override this
    /// method, so they keep rejecting expired tokens, as does any other verifier that does
    /// not implement it.
    ///
    /// The members of one group have to agree on this. A member whose verifier refuses
    /// an expired token drops the messages of a member whose credential expired, never
    /// acknowledges the commits that follow, and so the moderator's removal of a member
    /// fails.
    ///
    /// With the default, a leaf that lapsed stays in the group: it cannot be removed, nobody
    /// can be added or rejoined while it is there (a joiner checks every leaf, and
    /// [`Verifier::verify_member_key_binding`] is as strict), and the members cannot process
    /// the removal. The moderator has to remove a member before its credential lapses, which it
    /// does from [`Verifier::member_credential_expires_at`].
    ///
    /// The default is [`Verifier::get_subject`], which keeps expiry enforced.
    fn get_member_subject(&self, token: impl AsRef<str>) -> Result<String, AuthError> {
        self.get_subject(token)
    }

    /// [`Verifier::verify_key_binding`] for a credential that is in the tree of a group
    /// a member joins, which the joiner checks leaf by leaf, and for the member's own
    /// credential when it creates a group or joins one. A verifier may accept an expired
    /// token here, as it may in [`Verifier::get_member_subject`], and the members of a
    /// group have to agree on this in the same way.
    ///
    /// The tree includes the leaf of the member that created the group or signed the
    /// invitation, whom no other member admitted. For those leaves an expired token is
    /// accepted as well, so the freshness of the inviter rests on the verification of
    /// the control messages that carry the invitation.
    ///
    /// The credential that a member puts in a commit it makes is not covered: receivers
    /// check it with [`Verifier::verify_key_binding`], against their own clocks, so
    /// a verifier that rejects a token issued ahead of time (as the shared secret one
    /// does, beyond five seconds) needs the members' clocks to agree.
    ///
    /// The default is [`Verifier::verify_key_binding`], which keeps expiry enforced.
    fn verify_member_key_binding(
        &self,
        token: impl AsRef<str>,
        public_key: &[u8],
    ) -> Result<(), AuthError> {
        self.verify_key_binding(token, public_key)
    }

    /// When the token of a credential a group admitted earlier stops being accepted, or `None`
    /// if the verifier does not know or the credential does not lapse.
    ///
    /// The moderator of a group asks this to remove a member that has not renewed its
    /// credential, before the token lapses: a verifier that rejects expired tokens (see
    /// [`Verifier::get_member_subject`]) can neither take the leaf of that member out of the
    /// group afterwards nor admit anyone to it, and the members cannot process the removal.
    ///
    /// The token is read, not verified: the group verified it when it admitted it. Verifiers
    /// of tokens with an `exp` claim return it, except a verifier that takes lapsed
    /// credentials for members ([`VerifierJwt::with_lapsed_members`](crate::jwt::VerifierJwt)),
    /// whose credentials do not lapse. The default is `None`, which leaves such a member in
    /// the group.
    fn member_credential_expires_at(&self, _token: impl AsRef<str>) -> Option<SystemTime> {
        None
    }

    /// Verifies the token and returns the public key its holder signs control messages
    /// with, as raw bytes in the encoding of the MLS signature keys. The session layer
    /// checks the signature of a control message with this key.
    ///
    /// Required for the same reason as [`Verifier::get_subject`]. Verifiers whose
    /// tokens carry the base64-encoded key in a `pubkey` claim can call
    /// [`public_key_from_claims`]; others take the key from wherever their scheme
    /// puts it, as long as it can be recovered from the token alone (a did:key
    /// identifier holds the key, for instance; a thumbprint such as a DPoP `jkt` does
    /// not, since it is a hash of the key).
    ///
    /// The encoding picks the signature algorithm: 32 bytes for Ed25519, 33 or 65 bytes
    /// for a SEC1-encoded P-256 key.
    ///
    /// Unlike [`Verifier::verify_key_binding`], this is not specific to MLS: the session
    /// layer checks the signature of the discovery and join requests that open every
    /// session, MLS or not. A verifier that cannot return a key therefore cannot be used
    /// for sessions.
    async fn get_public_key(&self, token: impl AsRef<str> + Send) -> Result<Vec<u8>, AuthError>;
}

/// The subject of a verified token whose subject is a plain claim: `sub`, falling
/// back to `id` when `sub` is missing (for `SharedSecret` compatibility).
pub fn subject_from_claims<V: Verifier + ?Sized>(
    verifier: &V,
    token: impl AsRef<str>,
) -> Result<String, AuthError> {
    let claims: serde_json::Value = verifier.get_claims(token)?;
    IdentityClaims::subject_from_json(&claims)
}

/// The public key of a verified token that carries it, base64-encoded, in its `pubkey`
/// claim (top level or under `custom_claims`).
pub async fn public_key_from_claims<V: Verifier + Sync + ?Sized>(
    verifier: &V,
    token: impl AsRef<str> + Send,
) -> Result<Vec<u8>, AuthError> {
    use base64::Engine as _;

    let claims: serde_json::Value = verifier.get_claims(token)?;
    let encoded = IdentityClaims::public_key_from_json(&claims)?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| AuthError::TokenMalformed)
}

/// Check that a verified token carries `public_key`, base64-encoded, in its
/// `pubkey` claim (top level or under `custom_claims`).
pub fn verify_pubkey_claim_binding<V: Verifier + ?Sized>(
    verifier: &V,
    token: impl AsRef<str>,
    public_key: &[u8],
) -> Result<(), AuthError> {
    let claims: serde_json::Value = verifier.get_claims(token)?;
    check_pubkey_claim(&claims, public_key)
}

/// [`verify_pubkey_claim_binding`] for claims that are verified already.
pub(crate) fn check_pubkey_claim(
    claims: &serde_json::Value,
    public_key: &[u8],
) -> Result<(), AuthError> {
    let subject = IdentityClaims::subject_from_json(claims)?;
    let found = IdentityClaims::public_key_from_json(claims)?;
    let expected = IdentityClaims::encode_public_key(public_key);
    if found != expected {
        return Err(AuthError::PublicKeyMismatch {
            subject,
            expected,
            found,
        });
    }
    Ok(())
}

/// Trait for signing JWT claims
pub trait Signer {
    /// Signs the claims and returns a JWT token.
    ///
    /// The `Claims` type parameter represents the structure of the JWT claims to be signed.
    fn sign<Claims>(&self, claims: &Claims) -> Result<String, AuthError>
    where
        Claims: Serialize;

    /// Sign standard claims and return a JWT token.
    fn sign_standard_claims(&self) -> Result<String, AuthError>;
}

/// A provider's persistable identity, captured so an app can be restored
/// verbatim across a restart.
///
/// Providers that support full-identity persistence return this from
/// [`TokenProvider::export_identity`] and accept it in
/// [`TokenProvider::with_restored_identity`]. `credential` is opaque,
/// provider-specific material (for `SharedSecret`, the shared secret bytes) and
/// is sensitive — persist it only in an encrypted store.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExportedIdentity {
    /// Stable identity string (e.g. `SharedSecret`'s `<base_id>_<suffix>`).
    pub id: String,
    /// Provider credential material (e.g. the shared secret). Sensitive.
    pub credential: Vec<u8>,
    /// MLS signature secret key bytes.
    pub signature_secret_key: Vec<u8>,
    /// MLS signature public key bytes.
    pub signature_public_key: Vec<u8>,
}

/// The instant `secs` seconds after the Unix epoch, which is how tokens state their expiry.
pub(crate) fn unix_time(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

/// Trait for providing JWT claims
#[trait_variant::make(Send)]
pub trait TokenProvider {
    /// Initializes the token provider asynchronously.
    /// Usage notes:
    /// - For most lightweight providers (SharedSecret, SignerJwt, StaticTokenProvider) this is a
    ///   no-op and can be safely skipped.
    /// - For providers that manage background tasks or external resources (e.g. `SpireIdentityManager`
    ///   and `OidcTokenProvider`), call their inherent `initialize` method (e.g.
    ///   `spire_identity_manager.initialize().await`) immediately after construction. The trait-level
    ///   `initialize` is currently a no-op placeholder to satisfy generic constraints.
    /// - Framework code that receives a generic `P: TokenProvider` MAY call `initialize` for
    ///   uniformity; implementations that need real setup should rely on an inherent method.
    async fn initialize(&mut self) -> Result<(), AuthError>;

    /// Try to get a token
    fn get_token(&self) -> Result<String, AuthError>;

    /// Get ID from the identity provider, e.g. the sub claim in JWT
    fn get_id(&self) -> Result<String, AuthError>;

    /// Get the MLS signature key pair as `(secret_key_bytes, public_key_bytes)`.
    ///
    /// Returned as a single pair so callers can never observe a torn
    /// (secret, public) combination from a concurrent [`set_signature_keys`]
    /// rotation — header signing selects its algorithm from the public-key
    /// length, so a mismatched pair would make signing fail. Returns
    /// `Err(AuthError::MlsNotSupported)` by default.
    fn get_signature_keys(&self) -> Result<(Vec<u8>, Vec<u8>), AuthError> {
        Err(AuthError::MlsNotSupported)
    }

    /// Whether MLS-ciphersuite-correct signature keys have been installed via
    /// [`set_signature_keys`].
    ///
    /// Providers may pre-populate placeholder keys at construction that are not
    /// valid for the MLS ciphersuite in use (which is configurable and may
    /// differ from the provider's default). The MLS layer uses this to decide
    /// whether to generate a fresh key pair via its own crypto provider (first
    /// use) or reuse the already-installed one — the latter lets an app and all
    /// sessions cloned from it share a single signing identity. Defaults to
    /// `Ok(false)`.
    ///
    /// An error is reported and never read as "not installed", which would replace the keys
    /// every session shares.
    fn mls_signature_keys_installed(&self) -> Result<bool, AuthError> {
        Ok(false)
    }

    /// Replace the MLS signature key pair with externally-generated keys.
    ///
    /// The MLS layer always generates ciphersuite-correct keys via its crypto
    /// provider and pushes them here so the identity provider can embed the
    /// public key in tokens. Implementations should treat this as marking
    /// [`mls_signature_keys_installed`] true.
    async fn set_signature_keys(
        &mut self,
        private_key: Vec<u8>,
        public_key: Vec<u8>,
    ) -> Result<(), AuthError>;

    /// Export the provider's persistable identity (stable id, credential, MLS
    /// keypair), or `None` if this provider does not support full-identity
    /// persistence. Used to save an app's identity so it can be restored
    /// verbatim after a restart. `Err` means the identity could not be read: session state
    /// that depends on it must not be saved either.
    fn export_identity(&self) -> Result<Option<ExportedIdentity>, AuthError> {
        Ok(None)
    }

    /// Whether the MLS signing key is a long-term key that persisted group state would expose.
    /// An error is reported, not read as either answer: opening a persistent store then
    /// assumes `true`, and restoring a persisted MLS group fails.
    fn holds_long_term_signing_key(&self) -> Result<bool, AuthError> {
        Ok(false)
    }

    /// Rebuild this provider from a previously [`export_identity`]-ed identity,
    /// so it presents the same id and MLS keys as before a restart. The default
    /// returns `self` unchanged (providers without persistable identity). MLS
    /// keys installed this way count as installed
    /// ([`mls_signature_keys_installed`] becomes true).
    fn with_restored_identity(self, identity: ExportedIdentity) -> Result<Self, AuthError>
    where
        Self: Sized,
    {
        let _ = identity;
        Ok(self)
    }

    /// When the token [`TokenProvider::get_token`] returns now stops being accepted, or `None`
    /// if the provider does not know or its tokens do not lapse.
    ///
    /// A session asks this to renew the credential of a group member before the token it
    /// carries lapses: a verifier that checks expiry rejects the member afterwards. The
    /// default is `None`, which leaves the credential as it is, as for a long-lived
    /// self-certifying identity such as a `did:key`.
    fn credential_expires_at(&self) -> Option<SystemTime> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Verifier whose "verified" claims are fixed, to exercise the default
    /// subject and key-binding methods.
    struct FixedClaims(serde_json::Value);

    impl Verifier for FixedClaims {
        async fn initialize(&mut self) -> Result<(), AuthError> {
            Ok(())
        }

        fn verify(&self, _token: impl AsRef<str>) -> Result<(), AuthError> {
            Ok(())
        }

        fn get_claims<Claims>(&self, _token: impl AsRef<str>) -> Result<Claims, AuthError>
        where
            Claims: DeserializeOwned + Send,
        {
            Ok(serde_json::from_value(self.0.clone())?)
        }

        async fn get_public_key(
            &self,
            token: impl AsRef<str> + Send,
        ) -> Result<Vec<u8>, AuthError> {
            public_key_from_claims(self, token).await
        }

        fn get_subject(&self, token: impl AsRef<str>) -> Result<String, AuthError> {
            subject_from_claims(self, token)
        }

        fn verify_key_binding(
            &self,
            token: impl AsRef<str>,
            public_key: &[u8],
        ) -> Result<(), AuthError> {
            verify_pubkey_claim_binding(self, token, public_key)
        }
    }

    /// Verifier that binds keys its own way, ignoring the `pubkey` claim.
    struct CnfBound;

    impl Verifier for CnfBound {
        async fn initialize(&mut self) -> Result<(), AuthError> {
            Ok(())
        }

        fn verify(&self, _token: impl AsRef<str>) -> Result<(), AuthError> {
            Ok(())
        }

        fn get_claims<Claims>(&self, _token: impl AsRef<str>) -> Result<Claims, AuthError>
        where
            Claims: DeserializeOwned + Send,
        {
            Err(AuthError::TokenInvalid)
        }

        async fn get_public_key(
            &self,
            _token: impl AsRef<str> + Send,
        ) -> Result<Vec<u8>, AuthError> {
            // The key is not in a claim: this scheme knows it from the `cnf` binding.
            Ok(b"bound".to_vec())
        }

        fn get_subject(&self, _token: impl AsRef<str>) -> Result<String, AuthError> {
            Ok("dpop-sub".to_string())
        }

        fn verify_key_binding(
            &self,
            _token: impl AsRef<str>,
            public_key: &[u8],
        ) -> Result<(), AuthError> {
            if public_key == b"bound" {
                Ok(())
            } else {
                Err(AuthError::TokenInvalid)
            }
        }
    }

    #[tokio::test]
    async fn public_key_from_claims_decodes_the_pubkey_claim() {
        let key = b"the-key";
        let top = FixedClaims(json!({ "pubkey": IdentityClaims::encode_public_key(key) }));
        assert_eq!(public_key_from_claims(&top, "t").await.unwrap(), key);

        let nested = FixedClaims(json!({
            "custom_claims": { "pubkey": IdentityClaims::encode_public_key(key) },
        }));
        assert_eq!(public_key_from_claims(&nested, "t").await.unwrap(), key);
    }

    #[tokio::test]
    async fn public_key_from_claims_rejects_a_missing_or_malformed_key() {
        let missing = FixedClaims(json!({ "sub": "alice" }));
        assert!(matches!(
            public_key_from_claims(&missing, "t").await,
            Err(AuthError::PublicKeyNotFound)
        ));

        let malformed = FixedClaims(json!({ "pubkey": "not base64!" }));
        assert!(matches!(
            public_key_from_claims(&malformed, "t").await,
            Err(AuthError::TokenMalformed)
        ));
    }

    /// A verifier does not have to keep the key in a claim.
    #[tokio::test]
    async fn a_verifier_can_supply_the_key_without_a_claim() {
        assert_eq!(CnfBound.get_public_key("t").await.unwrap(), b"bound");
    }

    #[test]
    fn pubkey_claim_binding_accepts_the_matching_pubkey_claim() {
        let key = b"the-key";
        let v = FixedClaims(json!({
            "sub": "alice",
            "pubkey": IdentityClaims::encode_public_key(key),
        }));
        assert!(v.verify_key_binding("t", key).is_ok());
    }

    #[test]
    fn pubkey_claim_binding_reads_pubkey_from_custom_claims() {
        let key = b"the-key";
        let v = FixedClaims(json!({
            "sub": "alice",
            "custom_claims": { "pubkey": IdentityClaims::encode_public_key(key) },
        }));
        assert!(v.verify_key_binding("t", key).is_ok());
    }

    #[test]
    fn pubkey_claim_binding_rejects_a_different_key_and_names_the_subject() {
        let v = FixedClaims(json!({
            "sub": "alice",
            "pubkey": IdentityClaims::encode_public_key(b"the-key"),
        }));
        match v.verify_key_binding("t", b"other-key") {
            Err(AuthError::PublicKeyMismatch { subject, .. }) => assert_eq!(subject, "alice"),
            other => panic!("expected PublicKeyMismatch, got {other:?}"),
        }
    }

    #[test]
    fn pubkey_claim_binding_rejects_a_token_without_pubkey() {
        let v = FixedClaims(json!({ "sub": "alice" }));
        assert!(matches!(
            v.verify_key_binding("t", b"k"),
            Err(AuthError::PublicKeyNotFound)
        ));
    }

    #[test]
    fn claims_subject_reads_sub_and_falls_back_to_id() {
        let v = FixedClaims(json!({ "sub": "alice", "id": "other" }));
        assert_eq!(v.get_subject("t").unwrap(), "alice");

        let v = FixedClaims(json!({ "id": "legacy-id" }));
        assert_eq!(v.get_subject("t").unwrap(), "legacy-id");

        let v = FixedClaims(json!({}));
        assert!(matches!(
            v.get_subject("t"),
            Err(AuthError::SubjectNotFound)
        ));
    }

    #[test]
    fn claims_subject_does_not_need_a_pubkey_claim() {
        let v = FixedClaims(json!({ "sub": "alice" }));
        assert_eq!(v.get_subject("t").unwrap(), "alice");
    }

    #[test]
    fn verifiers_can_override_subject_and_key_binding() {
        let v = CnfBound;
        assert_eq!(v.get_subject("t").unwrap(), "dpop-sub");
        assert!(v.verify_key_binding("t", b"bound").is_ok());
        assert!(v.verify_key_binding("t", b"other").is_err());
    }

    /// Minimal provider that implements only the required methods, leaving the
    /// MLS signature-key methods to their default `MlsNotSupported` impls.
    struct MinimalProvider;

    impl TokenProvider for MinimalProvider {
        async fn initialize(&mut self) -> Result<(), AuthError> {
            Ok(())
        }

        fn get_token(&self) -> Result<String, AuthError> {
            Ok("token".to_string())
        }

        fn get_id(&self) -> Result<String, AuthError> {
            Ok("id".to_string())
        }

        async fn set_signature_keys(
            &mut self,
            _private_key: Vec<u8>,
            _public_key: Vec<u8>,
        ) -> Result<(), AuthError> {
            Err(AuthError::MlsNotSupported)
        }
    }

    #[test]
    fn a_verifier_does_not_know_when_a_members_credential_expires_by_default() {
        let verifier = FixedClaims(json!({"sub": "alice"}));
        assert_eq!(verifier.member_credential_expires_at("token"), None);
    }

    #[test]
    fn a_provider_has_no_credential_expiry_by_default() {
        assert_eq!(MinimalProvider.credential_expires_at(), None);
    }

    #[tokio::test]
    async fn default_mls_methods_return_not_supported() {
        let mut p = MinimalProvider;
        assert!(matches!(
            p.get_signature_keys(),
            Err(AuthError::MlsNotSupported)
        ));
        assert!(matches!(
            p.set_signature_keys(vec![1, 2, 3], vec![4, 5, 6]).await,
            Err(AuthError::MlsNotSupported)
        ));

        // The required methods remain usable on the same minimal provider.
        assert_eq!(p.get_token().unwrap(), "token");
        assert_eq!(p.get_id().unwrap(), "id");
    }

    #[tokio::test]
    async fn default_initialize_is_a_noop() {
        let mut p = MinimalProvider;
        assert!(p.initialize().await.is_ok());
    }
}
