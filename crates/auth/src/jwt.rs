// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as STANDARD_BASE64;
use jsonwebtoken::jwk::KeyAlgorithm;
pub use jsonwebtoken::{Algorithm, Validation};
use jsonwebtoken::{
    DecodingKey, EncodingKey, Header as JwtHeader, TokenData, decode, encode, jwk::Jwk,
};

use parking_lot::RwLock;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::did_key::is_did_key;
use crate::errors::AuthError;
use crate::file_watcher::FileWatcher;
use crate::identity_binding::IdentityBinding;
use crate::metadata::MetadataMap;
use crate::resolver::{Candidate, KeyOwner, KeyResolver};
use crate::traits::{ExportedIdentity, Signer, StandardClaims, TokenProvider, Verifier, unix_time};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KeyFormat {
    Pem,
    Jwk,
    Jwks,
}

/// Enum representing key data types
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KeyData {
    /// String with encoded key(s)
    Data(String),
    /// File path to the key(s)
    File(String),
}

/// Represents a key
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
pub struct Key {
    /// Algorithm used for signing the JWT
    #[schemars(with = "AlgorithmRepr")]
    pub algorithm: Algorithm,

    /// Key format - PEM, JWK or JWKS
    pub format: KeyFormat,

    /// Encoded key or file path
    pub key: KeyData,
}

/// Local enum used only for JSON Schema generation of the `algorithm` field.
/// Remote schema representation of jsonwebtoken::Algorithm
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
pub enum AlgorithmRepr {
    HS256,
    HS384,
    HS512,
    ES256,
    ES384,
    RS256,
    RS384,
    RS512,
    PS256,
    PS384,
    PS512,
    EdDSA,
}

pub(crate) fn key_alg_to_algorithm(key: &KeyAlgorithm) -> Result<Algorithm, AuthError> {
    match key {
        KeyAlgorithm::ES256 => Ok(Algorithm::ES256),
        KeyAlgorithm::ES384 => Ok(Algorithm::ES384),
        KeyAlgorithm::HS256 => Ok(Algorithm::HS256),
        KeyAlgorithm::HS384 => Ok(Algorithm::HS384),
        KeyAlgorithm::HS512 => Ok(Algorithm::HS512),
        KeyAlgorithm::RS256 => Ok(Algorithm::RS256),
        KeyAlgorithm::RS384 => Ok(Algorithm::RS384),
        KeyAlgorithm::RS512 => Ok(Algorithm::RS512),
        KeyAlgorithm::PS256 => Ok(Algorithm::PS256),
        KeyAlgorithm::PS384 => Ok(Algorithm::PS384),
        KeyAlgorithm::PS512 => Ok(Algorithm::PS512),
        KeyAlgorithm::EdDSA => Ok(Algorithm::EdDSA),
        _ => Err(AuthError::JwtUnsupportedKeyAlgorithm(*key)),
    }
}

pub fn algorithm_from_jwk(jwk: &str) -> Result<Algorithm, AuthError> {
    let jwk: Jwk = serde_json::from_str(jwk)?;
    let alg = jwk
        .common
        .key_algorithm
        .ok_or(AuthError::JwtMissingKeyAlgorithm)?;

    key_alg_to_algorithm(&alg)
}

/// Cache entry for validated tokens
#[derive(Debug, Clone)]
struct TokenCacheEntry {
    /// Expiration time in seconds since UNIX epoch
    expiry: u64,
}

/// Cache for validated tokens to avoid repeated signature verification
#[derive(Debug)]
struct TokenCache {
    /// Map from token string to cache entry
    entries: RwLock<HashMap<String, TokenCacheEntry>>,
}

impl TokenCache {
    /// Create a new token cache
    fn new() -> Self {
        TokenCache {
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// Store a token and its claims in the cache
    fn store(&self, token: impl Into<String>, expiry: u64) {
        let entry = TokenCacheEntry { expiry };
        self.entries.write().insert(token.into(), entry);
    }

    /// Retrieve a token's claims from the cache if it exists and is still valid
    fn get(&self, token: impl Into<String>) -> Option<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_secs();

        let token = token.into();
        if let Some(entry) = self.entries.read().get(&token)
            && entry.expiry > now
        {
            // Decode the claims part of the token
            let parts: Vec<&str> = token.split('.').collect();
            if parts.len() == 3 {
                return Some(parts[1].to_string());
            }
        }

        None
    }
}

pub type SignerJwt = Jwt<S>;
pub type VerifierJwt = Jwt<V>;
pub type StaticTokenProvider = Jwt<P>;

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ExpClaim {
    /// Expiration time in seconds since UNIX epoch
    exp: u64,
}

#[derive(serde::Deserialize)]
struct ExpIatClaim {
    exp: u64,
    iat: u64,
}

/// JWT implementation that uses the jsonwebtoken crate.
#[derive(Clone)]
pub struct Jwt<T> {
    claims: StandardClaims,
    token_duration: Duration,
    validation: Validation,
    encoding_key: Option<Arc<RwLock<EncodingKey>>>,
    decoding_key: Option<Arc<RwLock<DecodingKey>>>,
    key_resolver: Option<Arc<KeyResolver>>,
    /// How to hold a token's `sub` to the trust-list key that signed it, or
    /// `None` when the keys aren't peer keys (e.g. an identity provider's).
    subject_binding: Option<IdentityBinding>,
    /// Whether a verifier takes an expired token as the credential of a member of a group;
    /// see [`Jwt::with_lapsed_members`].
    lapsed_members: bool,
    token_cache: std::sync::Arc<TokenCache>,
    watchers: Arc<Vec<FileWatcher>>,

    /// Static token from file
    static_token: Option<Arc<RwLock<String>>>,

    /// MLS signature key pair: (secret_key_bytes, public_key_bytes).
    /// Each instance (and clone) holds its own independent copy of the keys.
    signature_keys: (Vec<u8>, Vec<u8>),

    _phantom: std::marker::PhantomData<T>,
}

impl<T> Jwt<T> {
    /// Internal constructor used by the builder.
    ///
    /// This should not be called directly. Use the builder pattern instead:
    /// ```
    /// use slim_auth::builder::JwtBuilder;
    /// use slim_auth::jwt::{Algorithm, Key, KeyData, KeyFormat};
    ///
    /// let jwt = JwtBuilder::new()
    ///     .issuer("my-issuer")
    ///     .audience(&["my-audience"])
    ///     .subject("user-123")
    ///     .private_key(&Key {
    ///         algorithm: Algorithm::HS256,
    ///         format: KeyFormat::Pem,
    ///         key: KeyData::Data("secret-key".into()),
    ///     })
    ///     .build()?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(
        claims: StandardClaims,
        token_duration: Duration,
        validation: Validation,
    ) -> Result<Self, AuthError> {
        Ok(Self {
            claims,
            token_duration,
            validation,
            encoding_key: None,
            decoding_key: None,
            key_resolver: None,
            subject_binding: None,
            lapsed_members: false,
            watchers: Arc::new(Vec::new()),
            static_token: None,
            token_cache: std::sync::Arc::new(TokenCache::new()),
            // Generate an MLS signature key pair up front, for the ciphersuite
            // MLS uses, so MLS adopts it instead of rotating the signing
            // identity mid-handshake (which races with concurrent
            // control-message signing). Mirrors `SharedSecret`.
            signature_keys: crate::utils::generate_mls_signature_keys()?,
            _phantom: std::marker::PhantomData,
        })
    }

    /// Hold each token's `sub` to the key that signed it, for keys from a
    /// static trust list (a JWKS where each key is one peer's): `sub` must be
    /// the key's `kid` or, for an Ed25519 key, its `did:key`.
    pub fn with_subject_binding(mut self, mode: IdentityBinding) -> Self {
        self.subject_binding = Some(mode);
        self
    }

    /// Let the verifier take an expired token as the credential of a member that a group
    /// admitted earlier ([`Verifier::get_member_subject`],
    /// [`Verifier::verify_member_key_binding`]); the signature, issuer, audience and
    /// subject binding are still checked.
    ///
    /// For an identity that outlives its tokens, such as a `did:key` whose tokens last an
    /// hour: its key stays the same, the token is a proof that is reissued. Not for a
    /// verifier of tokens that carry the authority themselves (OIDC, SPIRE).
    pub fn with_lapsed_members(mut self) -> Self {
        self.lapsed_members = true;
        self
    }

    pub fn with_watcher(mut self, w: FileWatcher) -> Self {
        // Clone the Arc, get a mutable reference to the Vec, and push to it
        let watchers =
            Arc::get_mut(&mut self.watchers).expect("Failed to get mutable reference to watchers");
        watchers.push(w);

        Self { ..self }
    }

    pub fn with_encoding_key(self, encoding_key: Arc<RwLock<EncodingKey>>) -> SignerJwt {
        SignerJwt {
            claims: self.claims,
            token_duration: self.token_duration,
            validation: self.validation,
            encoding_key: Some(encoding_key),
            decoding_key: None,
            key_resolver: None,
            subject_binding: self.subject_binding,
            lapsed_members: self.lapsed_members,
            watchers: Arc::new(Vec::new()),
            static_token: None,
            token_cache: self.token_cache,
            signature_keys: self.signature_keys,
            _phantom: std::marker::PhantomData,
        }
    }

    pub fn with_decoding_key(self, decoding_key: Arc<RwLock<DecodingKey>>) -> VerifierJwt {
        VerifierJwt {
            claims: self.claims,
            token_duration: self.token_duration,
            validation: self.validation,
            encoding_key: None,
            decoding_key: Some(decoding_key),
            key_resolver: None,
            subject_binding: self.subject_binding,
            lapsed_members: self.lapsed_members,
            watchers: Arc::new(Vec::new()),
            static_token: None,
            token_cache: self.token_cache,
            signature_keys: self.signature_keys,
            _phantom: std::marker::PhantomData,
        }
    }

    pub fn with_key_resolver(self, key_resolver: KeyResolver) -> VerifierJwt {
        VerifierJwt {
            claims: self.claims,
            token_duration: self.token_duration,
            validation: self.validation,
            encoding_key: None,
            decoding_key: None,
            key_resolver: Some(Arc::new(key_resolver)),
            subject_binding: self.subject_binding,
            lapsed_members: self.lapsed_members,
            watchers: Arc::new(Vec::new()),
            static_token: None,
            token_cache: self.token_cache,
            signature_keys: self.signature_keys,
            _phantom: std::marker::PhantomData,
        }
    }

    pub fn with_static_token(self, token: Arc<RwLock<String>>) -> StaticTokenProvider {
        StaticTokenProvider {
            claims: self.claims,
            token_duration: self.token_duration,
            validation: self.validation,
            encoding_key: None,
            decoding_key: None,
            key_resolver: None,
            subject_binding: self.subject_binding,
            lapsed_members: self.lapsed_members,
            watchers: self.watchers,
            static_token: Some(token),
            token_cache: self.token_cache,
            signature_keys: self.signature_keys,
            _phantom: std::marker::PhantomData,
        }
    }
}

#[derive(Clone)]
pub struct S {}

impl<S> Jwt<S> {
    /// Creates a StandardClaims object with the default values.
    pub fn create_claims(&self) -> StandardClaims {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_secs();

        let expiration = now + self.token_duration.as_secs();

        StandardClaims {
            exp: expiration,
            iat: Some(now),
            nbf: Some(now),
            ..self.claims.clone()
        }
    }

    /// Creates a StandardClaims object with custom claims merged in.
    pub fn create_claims_with_custom(&self, custom_claims: MetadataMap) -> StandardClaims {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_secs();

        let expiration = now + self.token_duration.as_secs();

        let mut merged_claims = self.claims.custom_claims.clone();
        merged_claims.extend(custom_claims);

        StandardClaims {
            exp: expiration,
            iat: Some(now),
            nbf: Some(now),
            custom_claims: merged_claims,
            ..self.claims.clone()
        }
    }

    fn sign_claims<Claims: Serialize>(&self, claims: &Claims) -> Result<String, AuthError> {
        // Ensure we have an encoding key for signing
        let encoding_key = self
            .encoding_key
            .as_ref()
            .ok_or(AuthError::JwtMissingPrivateKey)?;

        // Create the JWT header, stamping `kid = sub` so verifiers can select the
        // right key in O(1) from a multi-key JWKS instead of trying each. `sub` is
        // this identity's stable id (its DID in a did:key mesh); the matching JWKS
        // entry is expected to carry the same `kid`.
        let mut header = JwtHeader::new(self.validation.algorithms[0]);
        header.kid = self.claims.sub.clone();

        // Encode the claims into a JWT token (use #[from] JwtError for propagation)
        let token = encode(&header, claims, &encoding_key.read())?;
        Ok(token)
    }

    fn sign_internal_claims(&self) -> Result<String, AuthError> {
        let claims = self.create_claims();
        self.sign_claims(&claims)
    }

    fn sign_internal_claims_with_custom(
        &self,
        custom_claims: MetadataMap,
    ) -> Result<String, AuthError> {
        let claims = self.create_claims_with_custom(custom_claims);
        self.sign_claims(&claims)
    }
}

#[derive(Clone)]
pub struct P {}
impl<P> Jwt<P> {
    /// Get token
    fn get_token(&self) -> Result<String, AuthError> {
        Ok(self
            .static_token
            .as_ref()
            .ok_or(AuthError::GetTokenError)?
            .read()
            .clone())
    }
}

#[derive(Clone)]
pub struct V {}

/// True if `err` is specifically a signature-verification failure, i.e. the token
/// was checked against the wrong key. Used to decide whether to try the next
/// candidate key in a multi-key JWKS; any other error is terminal.
fn is_signature_error(err: &AuthError) -> bool {
    matches!(
        err,
        AuthError::JwtTokenInvalid(e)
            if matches!(e.kind(), jsonwebtoken::errors::ErrorKind::InvalidSignature)
    )
}

impl<V> Jwt<V> {
    fn verify_claims<Claims: serde::de::DeserializeOwned>(
        &self,
        token: impl AsRef<str>,
    ) -> Result<Claims, AuthError> {
        self.verify_claims_with(token.as_ref(), &self.validation)
    }

    /// [`Self::verify_claims`] without checking `exp` and `nbf`.
    fn verify_claims_ignoring_expiry<Claims: serde::de::DeserializeOwned>(
        &self,
        token: &str,
    ) -> Result<Claims, AuthError> {
        let mut validation = self.validation.clone();
        validation.validate_exp = false;
        validation.validate_nbf = false;
        self.verify_claims_with(token, &validation)
    }

    fn verify_claims_with<Claims: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        validation: &Validation,
    ) -> Result<Claims, AuthError> {
        // Check if the token is in the cache first for cacheable claim types
        if let Some(cached_claims) = self.get_cached_claims::<Claims>(token) {
            return Ok(cached_claims);
        }

        // Collect candidate keys from the cache first; if resolution would require
        // async, return WouldBlockOn. Try each until the signature verifies.
        let decoding_keys = self.decoding_keys(token)?;

        self.verify_with_keys::<Claims>(token, decoding_keys, validation)
    }

    /// Verify `token` against each candidate key, returning the claims from the
    /// first key that validates.
    ///
    /// Only a signature mismatch advances to the next key; any other validation
    /// failure (expiry, audience, issuer, ...) is returned immediately so the real
    /// reason surfaces instead of a misleading "invalid signature" produced by an
    /// unrelated key. This is what lets a multi-key JWKS allow-list work when tokens
    /// carry no `kid`: the correct key cannot be chosen from the header, so the
    /// signature check itself selects it.
    fn verify_with_keys<Claims: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        keys: Vec<Candidate>,
        validation: &Validation,
    ) -> Result<Claims, AuthError> {
        let mut last_err = AuthError::JwksNoSuitableKey;
        for Candidate {
            key,
            algorithm,
            owner,
        } in keys
        {
            // Build a per-key validation so the algorithm family check in jsonwebtoken
            // sees only the single algorithm this key actually uses.
            let mut validation = validation.clone();
            validation.algorithms = vec![algorithm];
            match self.verify_internal::<Claims>(token, key, validation, owner.as_ref()) {
                Ok(claims) => return Ok(claims),
                Err(e) if is_signature_error(&e) => {
                    last_err = e;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err)
    }

    fn verify_internal<Claims: serde::de::DeserializeOwned>(
        &self,
        token: impl AsRef<str>,
        decoding_key: DecodingKey,
        validation: Validation,
        owner: Option<&KeyOwner>,
    ) -> Result<Claims, AuthError> {
        let token = token.as_ref();

        // Decode and verify the token using the per-key algorithm — never trust the
        // algorithm claimed in the token header.
        let token_data: TokenData<Claims> = decode(token, &decoding_key, &validation)?;

        // Before caching it: a token that fails the binding must be checked again.
        self.check_subject_binding(token, owner)?;

        // Get the exp to cache the token - do not verify token again
        let token_exp_data: TokenData<ExpClaim> = jsonwebtoken::dangerous::insecure_decode(token)?;

        // Cache the token with its expiry
        self.cache(token.to_owned(), token_exp_data.claims.exp);

        // Parse the token to extract the expiry claim
        Ok(token_data.claims)
    }

    /// Hold the token's `sub` to the trust-list key that verified it, so a
    /// peer can only use its own identity. Not checked for keys that aren't
    /// peer keys, or when the verifier has no binding set.
    fn check_subject_binding(
        &self,
        token: &str,
        owner: Option<&KeyOwner>,
    ) -> Result<(), AuthError> {
        let (Some(mode), Some(owner)) = (self.subject_binding, owner) else {
            return Ok(());
        };
        if mode == IdentityBinding::Off {
            return Ok(());
        }
        // The signature has just been verified.
        let sub = jsonwebtoken::dangerous::insecure_decode::<StandardClaims>(token)?
            .claims
            .sub;
        if sub.as_deref().is_some_and(|sub| owner.owns(sub)) {
            return Ok(());
        }
        let enforced = mode == IdentityBinding::Enforce;
        tracing::warn!(
            sub = ?sub,
            kid = ?owner.kid(),
            enforced,
            "token subject does not belong to the trusted key that signed it"
        );
        if enforced {
            Err(AuthError::TokenInvalid)
        } else {
            Ok(())
        }
    }

    /// Get cached token from the cache
    fn get_cached_claims<Claims: serde::de::DeserializeOwned>(
        &self,
        token: &str,
    ) -> Option<Claims> {
        // Check if the token is in the cache first for cacheable claim types
        if let Some(_cached_claims) = self.token_cache.get(token) {
            // Tokens in the cache are already verified - skip the signature verification
            let token_data: TokenData<Claims> =
                jsonwebtoken::dangerous::insecure_decode(token).ok()?;

            // Return the claims from the cached token
            return Some(token_data.claims);
        }

        None
    }

    fn cache(&self, token: impl Into<String>, expiry: u64) {
        // Store the token in the cache with its expiry
        self.token_cache.store(token, expiry);
    }

    /// A key configured directly: one trusted signer, not a list of peer keys.
    fn configured_key(&self, key: &RwLock<DecodingKey>) -> Candidate {
        Candidate {
            key: key.read().clone(),
            algorithm: self.validation.algorithms[0],
            owner: None,
        }
    }

    /// Get decoding key for verification
    fn decoding_keys(&self, token: &str) -> Result<Vec<Candidate>, AuthError> {
        // If a decoding key is configured directly, use it.
        {
            if let Some(key) = &self.decoding_key {
                return Ok(vec![self.configured_key(key)]);
            }
        }

        // Try to get cached decoding keys
        if let Some(resolver) = &self.key_resolver {
            // Get issuer from claims
            let token_data: TokenData<StandardClaims> =
                jsonwebtoken::dangerous::insecure_decode(token)?;

            let issuer = token_data
                .claims
                .iss
                .as_ref()
                .ok_or(AuthError::JwtMissingIssuer)?;

            // The issuer comes from the token, which is not verified yet: when the
            // verifier has an issuer of its own, a token naming another one is rejected
            // here, so it cannot start a fetch from a URL of its choosing.
            if let Some(allowed) = &self.validation.iss
                && !allowed.contains(issuer)
            {
                return Err(AuthError::JwtTokenInvalid(
                    jsonwebtoken::errors::ErrorKind::InvalidIssuer.into(),
                ));
            }

            // The task of a followed issuer keeps its keys fresh; for any other issuer
            // this fetches on a miss and at 80% of the TTL.
            resolver.ensure_fresh(issuer);

            match resolver.cached_candidates(issuer, &token_data.header) {
                Ok(k) => {
                    // A key id the cached keys lack: the issuer may have rotated them.
                    if let Some(kid) = &token_data.header.kid
                        && !resolver.has_kid(issuer, kid)
                    {
                        resolver.request_key_refresh(issuer);
                    }
                    return Ok(k);
                }
                // Not cached yet (or expired). The keys are being fetched, so reject this
                // token for now; verification is synchronous, a retry succeeds once they
                // land.
                Err(AuthError::JwksCacheMiss { .. } | AuthError::JwksCacheExpired { .. }) => {
                    return Err(AuthError::WouldBlockOn);
                }
                // No cached key fits the token: the issuer may have rotated its keys.
                // Fetching from an unknown issuer would not change that, so only a
                // followed one is refreshed.
                Err(e) => {
                    if matches!(e, AuthError::JwksNoSuitableKey) {
                        resolver.request_key_refresh(issuer);
                    }
                    return Err(e);
                }
            }
        }

        // If we don't have a decoder
        Err(AuthError::JwtNoKeyResolver)
    }
}

impl Signer for SignerJwt {
    fn sign<Claims>(&self, claims: &Claims) -> Result<String, AuthError>
    where
        Claims: Serialize,
    {
        self.sign_claims(claims)
    }

    fn sign_standard_claims(&self) -> Result<String, AuthError> {
        self.sign_internal_claims()
    }
}

impl TokenProvider for SignerJwt {
    async fn initialize(&mut self) -> Result<(), AuthError> {
        // SignerJwt has no asynchronous initialization requirements.
        Ok(())
    }

    fn get_token(&self) -> Result<String, AuthError> {
        let pub_key_b64 = STANDARD_BASE64.encode(&self.signature_keys.1);
        let mut claims_map = MetadataMap::new();
        claims_map.insert("pubkey".to_string(), pub_key_b64);
        self.sign_internal_claims_with_custom(claims_map)
    }

    fn get_id(&self) -> Result<String, AuthError> {
        self.claims
            .sub
            .clone()
            .ok_or(AuthError::TokenInvalidMissingSub)
    }

    fn get_signature_keys(&self) -> Result<(Vec<u8>, Vec<u8>), AuthError> {
        Ok(self.signature_keys.clone())
    }

    fn mls_signature_keys_installed(&self) -> Result<bool, AuthError> {
        // Keys are generated at construction for the MLS ciphersuite, so they are
        // always present; rotations replace them via `set_signature_keys`.
        Ok(!self.signature_keys.0.is_empty())
    }

    async fn set_signature_keys(
        &mut self,
        private_key: Vec<u8>,
        public_key: Vec<u8>,
    ) -> Result<(), AuthError> {
        self.signature_keys = (private_key, public_key);
        Ok(())
    }

    fn export_identity(&self) -> Result<Option<ExportedIdentity>, AuthError> {
        // The JWT signing key is supplied by app config and re-established at
        // construction, so it is not persisted; only the MLS keypair is (always
        // present, since keys are generated at construction).
        Ok(Some(ExportedIdentity {
            // Informational: the subject/id comes from the app config, not the
            // snapshot; it is not adopted on restore.
            id: self.get_id().unwrap_or_default(),
            credential: Vec::new(),
            signature_secret_key: self.signature_keys.0.clone(),
            signature_public_key: self.signature_keys.1.clone(),
        }))
    }

    fn with_restored_identity(mut self, identity: ExportedIdentity) -> Result<Self, AuthError> {
        // Reinstall the persisted MLS keypair so the restored MLS group's signer
        // matches. The JWT signing key comes from the app config at
        // construction; `get_token` reads the MLS pubkey live, so no refresh is
        // needed.
        self.signature_keys = (identity.signature_secret_key, identity.signature_public_key);
        Ok(self)
    }

    fn credential_expires_at(&self) -> Option<SystemTime> {
        if self.claims.sub.as_deref().is_some_and(is_did_key) {
            return None;
        }
        Some(unix_time(self.create_claims().exp))
    }
}

impl TokenProvider for StaticTokenProvider {
    async fn initialize(&mut self) -> Result<(), AuthError> {
        // StaticTokenProvider exposes a statically loaded token; nothing async to perform.
        Ok(())
    }

    fn get_token(&self) -> Result<String, AuthError> {
        self.static_token
            .as_ref()
            .ok_or_else(|| AuthError::JwtNoStaticTokenConfigured)
            .map(|token| token.read().clone())
    }

    fn get_id(&self) -> Result<String, AuthError> {
        let token = self.get_token()?;
        extract_sub_claim_unsafe(&token)
    }

    async fn set_signature_keys(
        &mut self,
        _private_key: Vec<u8>,
        _public_key: Vec<u8>,
    ) -> Result<(), AuthError> {
        Err(AuthError::MlsNotSupported)
    }

    fn credential_expires_at(&self) -> Option<SystemTime> {
        let token = self.get_token().ok()?;
        credential_expiry_unverified(&token)
    }
}

impl Verifier for VerifierJwt {
    /// Fetches the signing keys of the configured issuer, if there is one and keys are
    /// resolved from it, so the first token is verified from the cache, and fails if it
    /// cannot. Without a configured issuer the keys are fetched in the background when a
    /// token first names one.
    async fn initialize(&mut self) -> Result<(), AuthError> {
        if let (Some(resolver), Some(issuer)) = (&self.key_resolver, &self.claims.iss) {
            resolver.follow(issuer).await?;
        }
        Ok(())
    }

    fn verify(&self, token: impl AsRef<str>) -> Result<(), AuthError> {
        // Just verify the token is valid, don't extract claims
        self.verify_claims::<StandardClaims>(token).map(|_| ())
    }

    async fn get_public_key(&self, token: impl AsRef<str> + Send) -> Result<Vec<u8>, AuthError> {
        crate::traits::public_key_from_claims(self, token).await
    }

    fn get_subject(&self, token: impl AsRef<str>) -> Result<String, AuthError> {
        crate::traits::subject_from_claims(self, token)
    }

    fn verify_key_binding(
        &self,
        token: impl AsRef<str>,
        public_key: &[u8],
    ) -> Result<(), AuthError> {
        crate::traits::verify_pubkey_claim_binding(self, token, public_key)
    }

    fn get_member_subject(&self, token: impl AsRef<str>) -> Result<String, AuthError> {
        if !self.lapsed_members {
            return self.get_subject(token);
        }
        let claims: serde_json::Value = self.verify_claims_ignoring_expiry(token.as_ref())?;
        crate::identity_claims::IdentityClaims::subject_from_json(&claims)
    }

    fn verify_member_key_binding(
        &self,
        token: impl AsRef<str>,
        public_key: &[u8],
    ) -> Result<(), AuthError> {
        if !self.lapsed_members {
            return self.verify_key_binding(token, public_key);
        }
        let claims: serde_json::Value = self.verify_claims_ignoring_expiry(token.as_ref())?;
        crate::traits::check_pubkey_claim(&claims, public_key)
    }

    fn member_credential_expires_at(&self, token: impl AsRef<str>) -> Option<SystemTime> {
        if self.lapsed_members {
            return None;
        }
        credential_expiry_unverified(token.as_ref())
    }

    fn get_claims<Claims>(&self, token: impl AsRef<str>) -> Result<Claims, AuthError>
    where
        Claims: serde::de::DeserializeOwned + Send,
    {
        self.verify_claims(token)
    }
}

/// When a JWT stops being valid, read without verifying it; `None` for the token of a
/// `did:key`, which does not lapse, and for one without an `exp` claim.
pub(crate) fn credential_expiry_unverified(token: &str) -> Option<SystemTime> {
    if extract_sub_claim_unsafe(token).is_ok_and(|sub| is_did_key(&sub)) {
        return None;
    }
    extract_exp_claim_unsafe(token).ok().map(unix_time)
}

/// Extract the `exp` claim from a JWT without signature verification.
pub(crate) fn extract_exp_claim_unsafe(token: &str) -> Result<u64, AuthError> {
    let data = jsonwebtoken::dangerous::insecure_decode::<ExpClaim>(token)?;
    Ok(data.claims.exp)
}

/// Extract `exp` and `iat` from a JWT without signature verification.
pub(crate) fn extract_exp_iat_claims_unsafe(token: &str) -> Result<(u64, u64), AuthError> {
    let data = jsonwebtoken::dangerous::insecure_decode::<ExpIatClaim>(token)?;
    Ok((data.claims.exp, data.claims.iat))
}

/// Helper function to extract the 'sub' claim from a JWT token without signature validation
pub(crate) fn extract_sub_claim_unsafe(token: &str) -> Result<String, AuthError> {
    // Decode the token without signature validation
    let token_data = jsonwebtoken::dangerous::insecure_decode::<serde_json::Value>(token)?;

    // Extract the 'sub' claim
    token_data
        .claims
        .get("sub")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or(AuthError::TokenInvalidMissingSub)
}

#[cfg(test)]
mod tests {
    use std::fs::{File, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;
    use std::path::PathBuf;
    use std::process;
    use std::{env, fs, vec};

    use super::*;

    /// Retry `f` while it reports `WouldBlockOn`: verification is synchronous and signing
    /// keys are fetched in the background, so a cold cache succeeds a moment later.
    async fn eventually<T>(mut f: impl FnMut() -> Result<T, AuthError>) -> T {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match f() {
                    Ok(value) => return value,
                    Err(AuthError::WouldBlockOn) => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(e) => panic!("verification failed: {e:?}"),
                }
            }
        })
        .await
        .expect("the signing keys should be cached by now")
    }
    use jsonwebtoken::{Algorithm, Header};
    use tokio::time;
    use tracing_test::traced_test;

    use slim_config::tls::provider::initialize_crypto_provider;

    use crate::builder::JwtBuilder;
    use slim_testing::utils::setup_test_jwt_resolver;

    fn temp_file_path(prefix: &str) -> PathBuf {
        let mut path = env::temp_dir();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time went backwards")
            .as_nanos();
        path.push(format!("{prefix}_{}_{}.txt", process::id(), unique));
        path
    }

    fn create_file(file_path: &Path, content: &str) -> std::io::Result<()> {
        let mut file = File::create(file_path)?;
        file.write_all(content.as_bytes())?;
        Ok(())
    }

    fn modify_file(file_path: &Path, new_content: &str) -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).open(file_path)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(new_content.as_bytes())?;
        Ok(())
    }

    fn delete_file(file_path: &Path) {
        let _ = fs::remove_file(file_path);
    }

    #[tokio::test]
    #[traced_test]
    async fn test_jwt_singer_update_key_from_file() {
        // crate file
        let file_path = temp_file_path("key_file_signer");
        let file_name = file_path.to_string_lossy().to_string();
        let first_key = "test-key";
        create_file(&file_path, first_key).expect("failed to create file");

        // create jwt builder
        let mut jwt = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::File(file_name.to_string()),
            })
            .build()
            .unwrap();

        let _ = jwt.initialize().await;
        let claims = jwt.create_claims();

        assert_eq!(claims.iss.unwrap(), "test-issuer");
        assert_eq!(claims.aud.unwrap(), ["test-audience"]);
        assert_eq!(claims.sub.unwrap(), "test-subject");

        assert!(jwt.decoding_key.is_none());
        {
            let expected = EncodingKey::from_secret(first_key.as_bytes());
            assert!(jwt.encoding_key.is_some());
            let k = jwt.encoding_key.as_ref().unwrap();

            #[derive(Debug, Serialize, Deserialize)]
            struct Claims {
                sub: String,
                company: String,
            }

            let my_claims = Claims {
                sub: "b@b.com".to_owned(),
                company: "ACME".to_owned(),
            };

            let token_1 = encode(&Header::default(), &my_claims, &expected).unwrap();
            let token_2 = encode(&Header::default(), &my_claims, &k.read()).unwrap();
            assert_eq!(token_1, token_2);
        }

        let second_key = "another-test-key";
        modify_file(&file_path, second_key).expect("failed to create file");
        time::sleep(Duration::from_millis(100)).await;

        assert!(jwt.decoding_key.is_none());
        {
            let expected = EncodingKey::from_secret(second_key.as_bytes());
            assert!(jwt.encoding_key.is_some());
            let k = jwt.encoding_key.as_ref().unwrap();

            #[derive(Debug, Serialize, Deserialize)]
            struct Claims {
                sub: String,
                company: String,
            }

            let my_claims = Claims {
                sub: "b@b.com".to_owned(),
                company: "ACME".to_owned(),
            };

            let token_1 = encode(&Header::default(), &my_claims, &expected).unwrap();
            let token_2 = encode(&Header::default(), &my_claims, &k.read()).unwrap();
            assert_eq!(token_1, token_2);
        }

        delete_file(&file_path);
    }

    #[test]
    fn test_jwt_verify_would_block_on_missing_cached_key_valid_token() {
        // Build verifier with auto_resolve (no cached key yet)
        let verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap();
        // Use test utility to generate a syntactically valid unsigned token
        let token = slim_testing::utils::generate_test_token(
            "test-issuer",
            "test-audience",
            "test-subject",
        );

        let res = verifier.verify(&token);
        assert!(
            matches!(res, Err(AuthError::WouldBlockOn)),
            "Expected WouldBlockOn, got {:?}",
            res
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_jwt_verifier_update_key_from_file() {
        // crate file
        let file_path = temp_file_path("key_file_verifier");
        let file_name = file_path.to_string_lossy().to_string();
        let first_key = "test-key";
        create_file(&file_path, first_key).expect("failed to create file");

        // create jwt builder
        let jwt = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .public_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::File(file_name.to_string()),
            })
            .build()
            .unwrap();

        assert!(jwt.decoding_key.is_some());
        assert!(jwt.encoding_key.is_none());

        // test the verifier with the first key
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data(String::from(first_key)),
            })
            .build()
            .unwrap();

        let claims = signer.create_claims();
        let token = signer.sign(&claims).unwrap();

        let verified_claims: StandardClaims = jwt.get_claims(token.clone()).unwrap();

        assert_eq!(verified_claims.iss.unwrap(), "test-issuer");
        assert_eq!(verified_claims.aud.unwrap(), &["test-audience"]);
        assert_eq!(verified_claims.sub.unwrap(), "test-subject");

        let second_key = "another-test-key";
        modify_file(&file_path, second_key).expect("failed to create file");
        time::sleep(Duration::from_millis(100)).await;

        assert!(jwt.decoding_key.is_some());
        assert!(jwt.encoding_key.is_none());

        // test the verifier with the second key
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data(String::from(second_key)),
            })
            .build()
            .unwrap();

        let claims = signer.create_claims();
        let token = signer.sign(&claims).unwrap();

        let verified_claims: StandardClaims = jwt.get_claims(token.clone()).unwrap();

        assert_eq!(verified_claims.iss.unwrap(), "test-issuer");
        assert_eq!(verified_claims.aud.unwrap(), &["test-audience"]);
        assert_eq!(verified_claims.sub.unwrap(), "test-subject");

        delete_file(&file_path);
    }

    #[tokio::test]
    async fn test_jwt_sign_and_verify() {
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .public_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let claims = signer.create_claims();
        let token = signer.sign_claims(&claims).unwrap();

        let verified_claims: StandardClaims = verifier.get_claims(token.clone()).unwrap();

        assert_eq!(verified_claims.iss.unwrap(), "test-issuer");
        assert_eq!(verified_claims.aud.unwrap(), ["test-audience"]);
        assert_eq!(verified_claims.sub.unwrap(), "test-subject");

        // Try to verify with an invalid token
        let invalid_token = "invalid.token.string";
        let result: Result<StandardClaims, AuthError> = verifier.get_claims(invalid_token);
        assert!(
            result.is_err(),
            "Expected verification to fail for invalid token"
        );

        // Create a verifier with the wrong key
        let wrong_verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .public_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("wrong-secret-key".to_string()),
            })
            .build()
            .unwrap();
        let wrong_result: Result<StandardClaims, AuthError> = wrong_verifier.get_claims(token);
        assert!(
            wrong_result.is_err(),
            "Expected verification to fail with wrong key"
        );
    }

    #[tokio::test]
    async fn test_jwt_sign_and_verify_custom_claims() {
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .public_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let mut custom_claims = MetadataMap::new();
        custom_claims.insert("role".to_string(), "admin".to_string());
        custom_claims.insert(
            "permissions".to_string(),
            vec!["read".to_string(), "write".to_string()],
        );

        let mut claims = signer.create_claims();
        claims.custom_claims = custom_claims;
        let token = signer.sign_claims(&claims).unwrap();

        let verified_claims: StandardClaims = verifier.get_claims(token).unwrap();

        let role: String = verified_claims
            .custom_claims
            .get("role")
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(&role, "admin");

        let permissions: Vec<String> = verified_claims
            .custom_claims
            .get("permissions")
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|v| v.try_into().unwrap())
            .collect();
        assert_eq!(
            permissions,
            vec![
                serde_json::Value::String("read".to_string()),
                serde_json::Value::String("write".to_string())
            ]
        );
    }

    #[tokio::test]
    async fn test_validate_jwt_with_provided_key() {}

    /// With an issuer configured, `initialize` fetches its keys, so the first token is
    /// verified at once, with no `WouldBlockOn` in between.
    #[tokio::test]
    async fn test_jwt_initialize_prefetches_the_configured_issuer() {
        initialize_crypto_provider();

        let (test_key, mock_server, _alg_str) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let signer = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::RS256,
                format: KeyFormat::Pem,
                key: KeyData::Data(test_key),
            })
            .build()
            .unwrap();
        let mut verifier = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap();
        verifier.initialize().await.unwrap();

        let token = signer.sign_claims(&signer.create_claims()).unwrap();
        let claims: StandardClaims = verifier.get_claims(&token).unwrap();
        assert_eq!(claims.sub.unwrap(), "test-subject");
    }

    /// Keys that do not fit the token are not a cache miss: the token is rejected at once,
    /// and nothing is fetched from the issuer the token names.
    #[tokio::test]
    async fn test_a_key_that_does_not_fit_is_not_reported_as_would_block() {
        initialize_crypto_provider();

        let (test_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let signer = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::RS256,
                format: KeyFormat::Pem,
                key: KeyData::Data(test_key),
            })
            .build()
            .unwrap();
        let mut verifier = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap();
        verifier.initialize().await.unwrap();
        let requests_after_initialize = mock_server.received_requests().await.unwrap().len();

        // The cached set holds an RS256 key; this token asks for HS256.
        let mut header = jsonwebtoken::Header::new(Algorithm::HS256);
        header.kid = None;
        let token = jsonwebtoken::encode(
            &header,
            &signer.create_claims(),
            &jsonwebtoken::EncodingKey::from_secret(b"secret"),
        )
        .unwrap();

        let result: Result<StandardClaims, _> = verifier.get_claims(&token);
        assert!(
            !matches!(result, Err(AuthError::WouldBlockOn)),
            "got {result:?}"
        );
        assert!(result.is_err());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            mock_server.received_requests().await.unwrap().len(),
            requests_after_initialize,
            "no fetch for a key that does not fit"
        );
    }

    /// How many times the mock issuer was asked for its key set.
    async fn jwks_requests(server: &wiremock::MockServer) -> usize {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path().ends_with("jwks.json"))
            .count()
    }

    async fn wait_until<F, Fut>(what: &str, mut done: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        time::timeout(Duration::from_secs(10), async {
            while !done().await {
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// A verifier for the issuer of `mock_server` whose keys live for `ttl`.
    fn verifier_for(mock_server: &wiremock::MockServer, ttl: Duration) -> VerifierJwt {
        JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap()
            .with_key_resolver(KeyResolver::new().with_jwks_ttl(ttl))
    }

    /// The task refreshes the keys of the configured issuer at 80% of their TTL, with no
    /// request asking for it.
    #[tokio::test]
    async fn test_jwt_keys_of_the_issuer_are_refreshed_on_their_own() {
        initialize_crypto_provider();
        let (_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = verifier_for(&mock_server, Duration::from_millis(300));
        verifier.initialize().await.unwrap();
        assert_eq!(jwks_requests(&mock_server).await, 1);

        wait_until("three refreshes", || async {
            jwks_requests(&mock_server).await >= 4
        })
        .await;
    }

    /// For a followed issuer the task does the fetching: neither a hit nor a miss starts
    /// a fetch from the request path.
    #[tokio::test]
    async fn test_jwt_requests_do_not_fetch_for_a_followed_issuer() {
        initialize_crypto_provider();
        let (key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = verifier_for(&mock_server, Duration::from_secs(3600));
        verifier.initialize().await.unwrap();
        let signer = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::RS256,
                format: KeyFormat::Pem,
                key: KeyData::Data(key),
            })
            .build()
            .unwrap();
        let token = signer.sign_claims(&signer.create_claims()).unwrap();

        for _ in 0..5 {
            let claims: StandardClaims = verifier.get_claims(&token).unwrap();
            assert_eq!(claims.sub.unwrap(), "test-subject");
        }
        time::sleep(Duration::from_millis(200)).await;
        assert_eq!(jwks_requests(&mock_server).await, 1);
    }

    /// Without a configured issuer (`allow_any_issuer`) there is no task: the keys of the
    /// issuer a token names are fetched when that token misses, and the token succeeds on
    /// a retry.
    #[tokio::test]
    async fn test_jwt_without_an_issuer_fetches_on_a_miss() {
        initialize_crypto_provider();
        let (key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let signer = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::RS256,
                format: KeyFormat::Pem,
                key: KeyData::Data(key),
            })
            .build()
            .unwrap();
        let mut verifier = JwtBuilder::new()
            .allow_any_issuer(true)
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap();
        verifier.initialize().await.unwrap();
        assert!(mock_server.received_requests().await.unwrap().is_empty());

        let token = signer.sign_claims(&signer.create_claims()).unwrap();
        assert!(matches!(
            verifier.get_claims::<StandardClaims>(&token),
            Err(AuthError::WouldBlockOn)
        ));
        let claims: StandardClaims = eventually(|| verifier.get_claims(&token)).await;
        assert_eq!(claims.sub.unwrap(), "test-subject");
    }

    /// Calling `initialize` again does not start a second task.
    #[tokio::test]
    async fn test_jwt_initialize_twice_fetches_once() {
        initialize_crypto_provider();
        let (_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = verifier_for(&mock_server, Duration::from_secs(3600));
        verifier.initialize().await.unwrap();
        verifier.clone().initialize().await.unwrap();
        assert_eq!(jwks_requests(&mock_server).await, 1);
    }

    /// Dropping the verifier stops the task: no more fetches.
    #[tokio::test]
    async fn test_jwt_dropping_the_verifier_stops_the_refresh() {
        initialize_crypto_provider();
        let (_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = verifier_for(&mock_server, Duration::from_millis(250));
        verifier.initialize().await.unwrap();
        wait_until("a refresh", || async {
            jwks_requests(&mock_server).await >= 2
        })
        .await;

        // A clone keeps the task alive; the last one to go stops it.
        let clone = verifier.clone();
        drop(verifier);
        let before = jwks_requests(&mock_server).await;
        wait_until("the clone to keep it refreshing", || async {
            jwks_requests(&mock_server).await > before
        })
        .await;

        drop(clone);
        time::sleep(Duration::from_millis(100)).await;
        let stopped_at = jwks_requests(&mock_server).await;
        time::sleep(Duration::from_millis(800)).await;
        assert_eq!(jwks_requests(&mock_server).await, stopped_at);
    }

    /// A token with a key id the cached keys lack asks for an early refresh (the issuer may
    /// have rotated its keys), long before the TTL, and not more often than every
    /// MIN_FORCED_REFRESH.
    #[tokio::test]
    async fn test_jwt_an_unknown_kid_refreshes_early() {
        initialize_crypto_provider();
        let (key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = verifier_for(&mock_server, Duration::from_secs(3600));
        verifier.initialize().await.unwrap();

        let signer = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::RS256,
                format: KeyFormat::Pem,
                key: KeyData::Data(key.clone()),
            })
            .build()
            .unwrap();
        // A token the verifier has seen is served from its token cache, never reaching
        // the keys: each ask needs a token of its own.
        let token_with_kid = |kid: &str| {
            let mut header = jsonwebtoken::Header::new(Algorithm::RS256);
            header.kid = Some(kid.to_string());
            jsonwebtoken::encode(
                &header,
                &signer.create_claims(),
                &jsonwebtoken::EncodingKey::from_rsa_pem(key.as_bytes()).unwrap(),
            )
            .unwrap()
        };

        // Too soon after the first fetch: rate-limited.
        let _ = verifier.get_claims::<StandardClaims>(&token_with_kid("rotated-in"));
        time::sleep(Duration::from_millis(150)).await;
        assert_eq!(jwks_requests(&mock_server).await, 1);

        // Later, it is honoured.
        time::sleep(crate::key_refresh::MIN_FORCED_REFRESH).await;
        let _ = verifier.get_claims::<StandardClaims>(&token_with_kid("rotated-in-later"));
        wait_until("the early refresh", || async {
            jwks_requests(&mock_server).await >= 2
        })
        .await;
    }

    /// A token that names an issuer other than the configured one is rejected before any
    /// key is fetched, so it cannot make the node fetch from a URL it picked.
    #[tokio::test]
    async fn test_a_token_from_another_issuer_is_rejected_without_a_fetch() {
        initialize_crypto_provider();

        let (test_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let foreign_signer = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::RS256,
                format: KeyFormat::Pem,
                key: KeyData::Data(test_key),
            })
            .build()
            .unwrap();
        let verifier = JwtBuilder::new()
            .issuer("https://configured.example.com")
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap();
        let token = foreign_signer
            .sign_claims(&foreign_signer.create_claims())
            .unwrap();

        let result: Result<StandardClaims, _> = verifier.get_claims(&token);
        assert!(
            matches!(
                &result,
                Err(AuthError::JwtTokenInvalid(e))
                    if matches!(e.kind(), jsonwebtoken::errors::ErrorKind::InvalidIssuer)
            ),
            "got {result:?}"
        );
        // A fetch would be a detached task: give it time to reach the server.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            mock_server.received_requests().await.unwrap().is_empty(),
            "the issuer named by the token must not be contacted"
        );
    }

    /// `initialize` fails when the configured issuer's keys cannot be fetched.
    #[tokio::test]
    async fn test_jwt_initialize_fails_when_the_issuer_is_unreachable() {
        initialize_crypto_provider();

        let mut verifier = JwtBuilder::new()
            .issuer("http://127.0.0.1:1")
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap();
        assert!(verifier.initialize().await.is_err());
    }

    async fn test_jwt_resolve_with_algorithm(algorithm: Algorithm) {
        initialize_crypto_provider();

        let (test_key, mock_server, _alg_str) = setup_test_jwt_resolver(algorithm).await;

        // Build the JWT with auto key resolution
        let signer = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm,
                format: KeyFormat::Pem,
                key: KeyData::Data(test_key),
            })
            .build()
            .unwrap();

        let verifier = JwtBuilder::new()
            .issuer(mock_server.uri())
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build()
            .unwrap();

        // Sign and verify the token
        let token = signer.sign_claims(&signer.create_claims()).unwrap();
        // The keys are fetched in the background: the first calls report WouldBlockOn.
        let claims: StandardClaims = eventually(|| verifier.get_claims(&token)).await;

        // Validate the claims
        assert_eq!(claims.iss.unwrap(), mock_server.uri());
        assert_eq!(claims.aud.unwrap(), vec!["test-audience"]);
        assert_eq!(claims.sub.unwrap(), "test-subject");
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_rs256() {
        test_jwt_resolve_with_algorithm(Algorithm::RS256).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_rs384() {
        test_jwt_resolve_with_algorithm(Algorithm::RS384).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_rs512() {
        test_jwt_resolve_with_algorithm(Algorithm::RS512).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_ps256() {
        // Set aws-lc as default crypto provider
        test_jwt_resolve_with_algorithm(Algorithm::PS256).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_ps384() {
        test_jwt_resolve_with_algorithm(Algorithm::PS384).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_ps512() {
        test_jwt_resolve_with_algorithm(Algorithm::PS512).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_es256() {
        test_jwt_resolve_with_algorithm(Algorithm::ES256).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_es384() {
        test_jwt_resolve_with_algorithm(Algorithm::ES384).await;
    }

    #[tokio::test]
    async fn test_jwt_resolve_decoding_key_eddsa() {
        test_jwt_resolve_with_algorithm(Algorithm::EdDSA).await;
    }

    /// A fresh Ed25519 trust-list member: its PKCS#8 PEM, its `did:key`, and
    /// its public JWK, with `kid` set to `kid` or without one.
    fn ed25519_member(kid: Option<&str>) -> (String, String, serde_json::Value) {
        use aws_lc_rs::rand::SystemRandom;
        use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;

        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let public = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
            .unwrap()
            .public_key()
            .as_ref()
            .to_vec();
        let pem = crate::utils::bytes_to_pem(
            pkcs8.as_ref(),
            "-----BEGIN PRIVATE KEY-----\n",
            "\n-----END PRIVATE KEY-----\n",
        );
        let mut jwk = serde_json::json!({
            "kty": "OKP", "alg": "EdDSA", "use": "sig", "crv": "Ed25519",
            "x": URL_SAFE_NO_PAD.encode(&public),
        });
        if let Some(kid) = kid {
            jwk["kid"] = serde_json::Value::String(kid.to_string());
        }
        (pem, crate::did_key::ed25519_did_key(&public), jwk)
    }

    /// A verifier trusting the static JWKS `keys`, with `binding` if any.
    fn trust_list_verifier(
        keys: Vec<serde_json::Value>,
        binding: Option<IdentityBinding>,
    ) -> VerifierJwt {
        let jwks = serde_json::from_value(serde_json::json!({ "keys": keys })).unwrap();
        let verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .auto_resolve_keys(true)
            .build()
            .unwrap()
            .with_key_resolver(KeyResolver::with_jwks(jwks));
        match binding {
            Some(mode) => verifier.with_subject_binding(mode),
            None => verifier,
        }
    }

    /// A token signed with `pem`, claiming `sub`, with `kid` in its header.
    fn token_signed_by(pem: &str, kid: Option<&str>, sub: &str) -> String {
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 600;
        let claims = serde_json::json!({
            "iss": "test-issuer", "aud": ["test-audience"], "sub": sub, "exp": exp,
        });
        let mut header = JwtHeader::new(Algorithm::EdDSA);
        header.kid = kid.map(str::to_string);
        encode(
            &header,
            &claims,
            &EncodingKey::from_ed_pem(pem.as_bytes()).unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_trust_list_holds_each_sub_to_the_key_that_signed_it() {
        initialize_crypto_provider();
        let (_, _, jwk_a) = ed25519_member(Some("member-a"));
        let (pem_b, _, jwk_b) = ed25519_member(Some("member-b"));
        let verifier = trust_list_verifier(vec![jwk_a, jwk_b], Some(IdentityBinding::Enforce));

        // member-b's own sub, with its kid or with none.
        for token in [
            token_signed_by(&pem_b, Some("member-b"), "member-b"),
            token_signed_by(&pem_b, None, "member-b"),
        ] {
            let claims: StandardClaims = verifier.get_claims(token).unwrap();
            assert_eq!(claims.sub.as_deref(), Some("member-b"));
        }

        // member-b claiming member-a's sub: the kid names member-b's own key, or
        // there is none, and either way member-b's key verifies the signature.
        for token in [
            token_signed_by(&pem_b, Some("member-b"), "member-a"),
            token_signed_by(&pem_b, None, "member-a"),
        ] {
            let result: Result<StandardClaims, _> = verifier.get_claims(token.clone());
            assert!(matches!(result, Err(AuthError::TokenInvalid)), "{result:?}");
            let result: Result<StandardClaims, _> = verifier.get_claims(token);
            assert!(matches!(result, Err(AuthError::TokenInvalid)), "{result:?}");
        }
    }

    #[tokio::test]
    #[traced_test]
    async fn warn_accepts_another_members_sub_but_logs_it() {
        initialize_crypto_provider();
        let (_, _, jwk_a) = ed25519_member(Some("member-a"));
        let (pem_b, _, jwk_b) = ed25519_member(Some("member-b"));
        let verifier = trust_list_verifier(vec![jwk_a, jwk_b], Some(IdentityBinding::Warn));

        let token = token_signed_by(&pem_b, Some("member-b"), "member-a");
        let claims: StandardClaims = verifier.get_claims(token).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("member-a"));
        assert!(logs_contain(
            "token subject does not belong to the trusted key that signed it"
        ));
    }

    #[tokio::test]
    async fn a_key_without_a_kid_is_bound_to_its_did_key() {
        initialize_crypto_provider();
        let (pem_a, did_a, jwk_a) = ed25519_member(None);
        let (_, did_b, jwk_b) = ed25519_member(None);
        let verifier = trust_list_verifier(vec![jwk_a, jwk_b], Some(IdentityBinding::Enforce));

        let claims: StandardClaims = verifier
            .get_claims(token_signed_by(&pem_a, None, &did_a))
            .unwrap();
        assert_eq!(claims.sub.as_deref(), Some(did_a.as_str()));

        let result: Result<StandardClaims, _> =
            verifier.get_claims(token_signed_by(&pem_a, None, &did_b));
        assert!(matches!(result, Err(AuthError::TokenInvalid)), "{result:?}");
    }

    #[tokio::test]
    async fn without_a_binding_a_trusted_key_may_sign_any_sub() {
        // Unchanged for keys that aren't peer keys, e.g. an identity provider's.
        initialize_crypto_provider();
        let (_, _, jwk_a) = ed25519_member(Some("member-a"));
        let (pem_b, _, jwk_b) = ed25519_member(Some("member-b"));
        let verifier = trust_list_verifier(vec![jwk_a, jwk_b], None);

        let token = token_signed_by(&pem_b, Some("member-b"), "member-a");
        let claims: StandardClaims = verifier.get_claims(token).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("member-a"));
    }

    #[tokio::test]
    async fn test_multi_key_jwks_verifies_token_from_non_first_key() {
        // Regression for the multi-member allow-list bug: a static JWKS holding more
        // than one EdDSA key. slim's signer emits no `kid`, so verification must try
        // every candidate key. Before the fix only the *first* key was tried, so a
        // token signed by any member other than keys[0] failed with InvalidSignature.
        use aws_lc_rs::rand::SystemRandom;
        use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
        use base64::Engine;
        use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
        use jsonwebtoken::jwk::JwkSet;

        initialize_crypto_provider();

        // Generate a fresh Ed25519 key; return (pkcs8 PEM, JWK json carrying `kid`).
        fn make_key(kid: &str) -> (String, serde_json::Value) {
            let rng = SystemRandom::new();
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
            let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
            let x = URL_SAFE_NO_PAD.encode(kp.public_key().as_ref());

            let b64 = STANDARD.encode(pkcs8.as_ref());
            let mut body = String::new();
            for chunk in b64.as_bytes().chunks(64) {
                body.push_str(std::str::from_utf8(chunk).unwrap());
                body.push('\n');
            }
            let pem = format!("-----BEGIN PRIVATE KEY-----\n{body}-----END PRIVATE KEY-----\n");

            let jwk = serde_json::json!({
                "kty": "OKP", "alg": "EdDSA", "use": "sig",
                "kid": kid, "crv": "Ed25519", "x": x,
            });
            (pem, jwk)
        }

        let signer_pem = |pem: &str, sub: &str| {
            JwtBuilder::new()
                .issuer("test-issuer")
                .audience(&["test-audience"])
                .subject(sub)
                .private_key(&Key {
                    algorithm: Algorithm::EdDSA,
                    format: KeyFormat::Pem,
                    key: KeyData::Data(pem.to_string()),
                })
                .build()
                .unwrap()
        };

        let (_, jwk_a) = make_key("member-a");
        let (pem_b, jwk_b) = make_key("member-b");

        // Two-member allow-list; member-a is first (keys[0]).
        let jwks: JwkSet =
            serde_json::from_value(serde_json::json!({ "keys": [jwk_a, jwk_b] })).unwrap();

        // Verifier trusting the whole allow-list via a static multi-key JWKS.
        let verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .auto_resolve_keys(true)
            .build()
            .unwrap()
            .with_key_resolver(KeyResolver::with_jwks(jwks));

        // Fast path: member-b is the *second* key. The signer stamps kid=sub, so the
        // verifier resolves member-b's key in O(1). Before the fix, a token from any
        // member other than keys[0] failed with InvalidSignature.
        let signer_b = signer_pem(&pem_b, "member-b");
        let token = signer_b.sign_claims(&signer_b.create_claims()).unwrap();
        let claims: StandardClaims = verifier.get_claims(token).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("member-b"));

        // Fallback: a legacy kid-less token from member-b must still verify by trying
        // every candidate key.
        let mut header = JwtHeader::new(Algorithm::EdDSA);
        header.kid = None;
        let enc = EncodingKey::from_ed_pem(pem_b.as_bytes()).unwrap();
        let kidless = encode(&header, &signer_b.create_claims(), &enc).unwrap();
        let claims: StandardClaims = verifier.get_claims(kidless).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("member-b"));

        // A token from a key that is NOT in the allow-list must still be rejected.
        let (pem_x, _) = make_key("outsider");
        let signer_x = signer_pem(&pem_x, "outsider");
        let bad = signer_x.sign_claims(&signer_x.create_claims()).unwrap();
        let res: Result<StandardClaims, _> = verifier.get_claims(bad);
        assert!(
            res.is_err(),
            "a token signed by a non-member key must not verify against the allow-list"
        );
    }

    #[tokio::test]
    async fn test_jwt_verify_caching() {
        // Create test JWT objects
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let mut verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .public_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let claims = signer.create_claims();
        let token = signer.sign_claims(&claims).unwrap();

        // First verification
        let first_result: StandardClaims = verifier.get_claims(token.clone()).unwrap();

        // Alter the decoding_key to simulate a situation where signature verification would fail
        // if attempted again. Since we're using the cache, it should still work.
        verifier.decoding_key = None;

        // Second verification with the same token - should use the cache
        let second_result: StandardClaims = verifier.get_claims(token.clone()).unwrap();

        // Both results should be the same
        assert_eq!(first_result.iss, second_result.iss);
        assert_eq!(first_result.aud, second_result.aud);
        assert_eq!(first_result.sub, second_result.sub);
        assert_eq!(first_result.exp, second_result.exp);

        // Now create a different token
        let mut custom_claims = MetadataMap::new();
        custom_claims.insert("role", "admin");

        let mut claims2 = signer.create_claims();
        claims2.custom_claims = custom_claims;

        let token2 = signer.sign_claims(&claims2).unwrap();

        // Verify the new token - should fail because we removed the decoding_key
        let result = verifier.get_claims::<StandardClaims>(token2);
        assert!(
            result.is_err(),
            "Should have failed due to missing decoding key"
        );
    }

    #[tokio::test]
    async fn test_signer_jwt_get_id() {
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-user-123")
            .private_key(&Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret".to_string()),
            })
            .build()
            .unwrap();

        let id = signer.get_id().unwrap();
        assert_eq!(id, "test-user-123");
    }

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn static_provider_with(claims: serde_json::Value) -> StaticTokenProvider {
        let token = encode(
            &JwtHeader::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"secret"),
        )
        .unwrap();
        Jwt::<P>::new(
            StandardClaims::new(unix_now() + 3600),
            Duration::from_secs(3600),
            Validation::default(),
        )
        .unwrap()
        .with_static_token(Arc::new(RwLock::new(token)))
    }

    #[tokio::test]
    async fn signer_credential_expires_at_follows_the_token_duration() {
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-user-123")
            .private_key(&Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret".to_string()),
            })
            .token_duration(Duration::from_secs(90))
            .build()
            .unwrap();

        let before = unix_now();
        let expires = signer
            .credential_expires_at()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let after = unix_now();
        assert!((before + 90..=after + 90).contains(&expires));

        let token = TokenProvider::get_token(&signer).unwrap();
        let minted = extract_exp_claim_unsafe(&token).unwrap();
        assert!(minted.abs_diff(expires) <= 1);
    }

    #[test]
    fn static_token_credential_expires_at_is_the_exp_claim() {
        let exp = unix_now() + 1200;
        let provider = static_provider_with(serde_json::json!({ "sub": "static", "exp": exp }));
        assert_eq!(
            provider.credential_expires_at(),
            Some(UNIX_EPOCH + Duration::from_secs(exp))
        );
    }

    #[test]
    fn static_token_without_a_readable_exp_has_no_expiry() {
        let provider = static_provider_with(serde_json::json!({ "sub": "static" }));
        assert_eq!(provider.credential_expires_at(), None);

        let unset: StaticTokenProvider = Jwt::<P>::new(
            StandardClaims::new(unix_now() + 3600),
            Duration::from_secs(3600),
            Validation::default(),
        )
        .unwrap();
        assert_eq!(unset.credential_expires_at(), None);
    }

    #[tokio::test]
    async fn a_did_key_credential_has_no_expiry() {
        let (pem, did_key, _) = ed25519_member(None);
        let signer = JwtBuilder::new()
            .issuer(&did_key)
            .subject(&did_key)
            .private_key(&Key {
                algorithm: Algorithm::EdDSA,
                format: KeyFormat::Pem,
                key: KeyData::Data(pem),
            })
            .token_duration(Duration::from_secs(90))
            .build()
            .unwrap();
        assert_eq!(signer.credential_expires_at(), None);

        let exp = unix_now() + 1200;
        let token = static_provider_with(serde_json::json!({ "sub": did_key, "exp": exp }));
        assert_eq!(token.credential_expires_at(), None);
    }

    #[tokio::test]
    async fn test_signer_jwt_get_id_missing_sub() {
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            // No subject set
            .private_key(&Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret".to_string()),
            })
            .build()
            .unwrap();

        let result = signer.get_id();
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("missing subject claim")
        );
    }

    #[tokio::test]
    async fn test_static_token_provider_get_id() {
        // Create a valid JWT token with sub claim
        let header = JwtHeader::new(Algorithm::HS256);
        let claims = serde_json::json!({
            "sub": "static-user-456",
            "exp": (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 3600)
        });
        let key = EncodingKey::from_secret(b"secret");
        let token = encode(&header, &claims, &key).unwrap();

        let provider: StaticTokenProvider = Jwt::<P>::new(
            StandardClaims::new(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 3600,
            ),
            Duration::from_secs(3600),
            Validation::default(),
        )
        .unwrap()
        .with_static_token(Arc::new(RwLock::new(token)));

        let id = provider.get_id().unwrap();
        assert_eq!(id, "static-user-456");
    }

    #[tokio::test]
    async fn test_static_token_provider_get_id_invalid_token() {
        let provider: StaticTokenProvider = Jwt::<P>::new(
            StandardClaims::new(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 3600,
            ),
            Duration::from_secs(3600),
            Validation::default(),
        )
        .unwrap()
        .with_static_token(Arc::new(RwLock::new("invalid.token.here".to_string())));

        let result = provider.get_id();
        assert!(result.is_err_and(|e| matches!(e, AuthError::JwtTokenInvalid(_))));
    }

    #[tokio::test]
    async fn test_static_token_provider_get_id_missing_sub() {
        // Create a JWT token without sub claim
        let header = JwtHeader::new(Algorithm::HS256);
        let claims = serde_json::json!({
            "exp": (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 3600)
        });
        let key = EncodingKey::from_secret(b"secret");
        let token = encode(&header, &claims, &key).unwrap();

        let provider: StaticTokenProvider = Jwt::<P>::new(
            StandardClaims::new(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 3600,
            ),
            Duration::from_secs(3600),
            Validation::default(),
        )
        .unwrap()
        .with_static_token(Arc::new(RwLock::new(token)));

        let result = provider.get_id();
        assert!(result.is_err_and(|e| matches!(e, AuthError::TokenInvalidMissingSub)));
    }

    #[tokio::test]
    async fn test_initialize_jwt_signer() {
        let jwt = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["aud"])
            .subject("sub")
            .private_key(&Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".into()),
            })
            .build()
            .unwrap();
        let mut signer: SignerJwt = jwt;
        let _ = signer.initialize().await; // no-op
        // Verify the signer is properly configured
        assert!(signer.encoding_key.is_some());
        assert!(signer.decoding_key.is_none());

        // Produce a token explicitly to verify signer works after initialize.
        let claims = signer.create_claims();
        assert_eq!(claims.iss.as_ref().unwrap(), "test-issuer");
        assert_eq!(claims.aud.as_ref().unwrap(), &["aud"]);
        assert_eq!(claims.sub.as_ref().unwrap(), "sub");
        assert!(claims.exp > 0);
        assert!(claims.iat.is_some());
        assert!(claims.nbf.is_some());
        let token = signer.sign(&claims).unwrap();
        assert!(!token.is_empty());
        assert_eq!(token.split('.').count(), 3); // JWT should have 3 parts
    }

    #[tokio::test]
    async fn test_verifier_jwt_verify() {
        use crate::traits::Verifier;

        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let verifier = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .public_key(&Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-key".to_string()),
            })
            .build()
            .unwrap();

        let claims = signer.create_claims();
        let token = signer.sign_claims(&claims).unwrap();

        // Exercise Verifier::verify — the one patch line that was uncovered
        verifier.verify(token).unwrap();
    }

    /// A token signed with `pem` whose claims are `sub` and a `pubkey`, with `iss`, `aud`
    /// and `exp` as given: `lapsed_by` seconds ago.
    fn member_token(pem: &str, sub: &str, pubkey: &[u8], iss: &str, lapsed_by: u64) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = serde_json::json!({
            "iss": iss, "aud": ["test-audience"], "sub": sub, "exp": now - lapsed_by,
            "pubkey": crate::identity_claims::IdentityClaims::encode_public_key(pubkey),
        });
        encode(
            &JwtHeader::new(Algorithm::EdDSA),
            &claims,
            &EncodingKey::from_ed_pem(pem.as_bytes()).unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_members_credential_expiry_is_the_exp_claim_unless_it_does_not_lapse() {
        initialize_crypto_provider();
        let (pem, did, jwk) = ed25519_member(None);
        let strict = trust_list_verifier(vec![jwk.clone()], Some(IdentityBinding::Enforce));
        let lenient =
            trust_list_verifier(vec![jwk], Some(IdentityBinding::Enforce)).with_lapsed_members();

        let token = member_token(&pem, "alice", b"mls-key", "test-issuer", 0);
        let exp = extract_exp_claim_unsafe(&token).unwrap();
        assert_eq!(
            strict.member_credential_expires_at(&token),
            Some(unix_time(exp))
        );
        // Read, not verified: the token of a member that is gone still has its expiry.
        let lapsed = member_token(&pem, "alice", b"mls-key", "test-issuer", 3600);
        assert!(strict.member_credential_expires_at(&lapsed).is_some());
        assert_eq!(strict.member_credential_expires_at("not-a-jwt"), None);

        // Credentials that a verifier takes lapsed, and those of a did:key, do not lapse.
        assert_eq!(lenient.member_credential_expires_at(&token), None);
        let did_token = member_token(&pem, &did, b"mls-key", "test-issuer", 0);
        assert_eq!(strict.member_credential_expires_at(&did_token), None);
    }

    #[tokio::test]
    async fn a_lapsed_token_is_taken_as_a_members_credential_and_nothing_else() {
        initialize_crypto_provider();
        let (pem, did, jwk) = ed25519_member(None);
        let (other_pem, other_did, _) = ed25519_member(None);
        let lenient = trust_list_verifier(vec![jwk.clone()], Some(IdentityBinding::Enforce))
            .with_lapsed_members();
        let strict = trust_list_verifier(vec![jwk], Some(IdentityBinding::Enforce));

        // An hour past `exp`, beyond any leeway.
        let lapsed = member_token(&pem, &did, b"mls-key", "test-issuer", 3600);
        for verifier in [&lenient, &strict] {
            assert!(verifier.get_subject(&lapsed).is_err());
            assert!(verifier.verify_key_binding(&lapsed, b"mls-key").is_err());
        }
        assert_eq!(lenient.get_member_subject(&lapsed).unwrap(), did);
        lenient
            .verify_member_key_binding(&lapsed, b"mls-key")
            .unwrap();
        // Still bound to the key it names.
        assert!(matches!(
            lenient.verify_member_key_binding(&lapsed, b"another-key"),
            Err(AuthError::PublicKeyMismatch { .. })
        ));
        // Taking it as a member's credential did not make it a current token.
        assert!(lenient.get_subject(&lapsed).is_err());
        // Without the option the member methods are as strict as the others.
        assert!(strict.get_member_subject(&lapsed).is_err());
        assert!(
            strict
                .verify_member_key_binding(&lapsed, b"mls-key")
                .is_err()
        );

        // Signature, issuer and subject binding are checked as for any token.
        let forged = member_token(&other_pem, &did, b"mls-key", "test-issuer", 3600);
        let wrong_issuer = member_token(&pem, &did, b"mls-key", "someone-else", 3600);
        let wrong_subject = member_token(&pem, &other_did, b"mls-key", "test-issuer", 3600);
        for token in [forged, wrong_issuer, wrong_subject] {
            assert!(lenient.get_member_subject(&token).is_err(), "{token}");
            assert!(
                lenient
                    .verify_member_key_binding(&token, b"mls-key")
                    .is_err()
            );
        }

        // A current token passes the same way.
        let current = member_token(&pem, &did, b"mls-key", "test-issuer", 0);
        assert_eq!(lenient.get_member_subject(&current).unwrap(), did);
        assert_eq!(strict.get_member_subject(&current).unwrap(), did);
    }
}
