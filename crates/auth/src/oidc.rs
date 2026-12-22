// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use crate::errors::AuthError;
use crate::jwt::extract_sub_claim_unsafe;
use crate::resolver::JwksCache;
use crate::traits::{TokenProvider, Verifier};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use display_error_chain::ErrorChainExt;
use jsonwebtoken::jwk::{AlgorithmParameters, Jwk, JwkSet, KeyAlgorithm};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};

use crate::jwt::key_alg_to_algorithm;
use crate::key_refresh::RefreshTask;
use crate::resolver::same_origin;
use parking_lot::RwLock;
use reqwest::Client as ReqwestClient;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use url::Url;

use crate::resolver::require_https;

// Default token refresh buffer (60 seconds before expiry)
const REFRESH_BUFFER_SECONDS: u64 = 60;

/// Cache entry for OIDC access tokens
#[derive(Debug, Clone)]
struct TokenCacheEntry {
    /// The cached access token
    token: String,
    /// Expiration time in seconds since UNIX epoch
    expiry: u64,
    /// Time when the token should be refreshed (2/3 of lifetime)
    refresh_at: u64,
}

/// Cache for OIDC tokens to avoid repeated token requests
#[derive(Debug)]
struct OidcTokenCache {
    /// Map from cache key (issuer_url + client_id + scope) to token entry
    entries: RwLock<HashMap<String, TokenCacheEntry>>,
}

impl OidcTokenCache {
    /// Create a new OIDC token cache
    fn new() -> Self {
        OidcTokenCache {
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// Store a token in the cache
    fn store(
        &self,
        key: impl Into<String>,
        token: impl Into<String>,
        expiry: u64,
        refresh_at: u64,
    ) {
        let entry = TokenCacheEntry {
            token: token.into(),
            expiry,
            refresh_at,
        };
        self.entries.write().insert(key.into(), entry);
    }

    /// Retrieve a token from the cache if it exists and is still valid
    fn get(&self, key: impl Into<String>) -> Option<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_secs();

        let key = key.into();
        if let Some(entry) = self.entries.read().get(&key)
            && entry.expiry > now + REFRESH_BUFFER_SECONDS
        {
            return Some(entry.token.clone());
        }
        None
    }

    /// Expiry of the token [`Self::get`] returns for `key`, in seconds since UNIX epoch.
    fn expiry(&self, key: &str) -> Option<u64> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_secs();

        self.entries
            .read()
            .get(key)
            .filter(|entry| entry.expiry > now + REFRESH_BUFFER_SECONDS)
            .map(|entry| entry.expiry)
    }

    /// Get tokens that need to be refreshed
    fn get_tokens_needing_refresh(&self) -> Vec<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_secs();

        self.entries
            .read()
            .iter()
            .filter_map(|(key, entry)| {
                if now >= entry.refresh_at && entry.expiry > now + REFRESH_BUFFER_SECONDS {
                    Some(key.clone())
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Cache for JWKS to avoid repeated JWKS requests
#[derive(Debug)]
struct OidcJwksCache {
    /// Map from issuer URL to JWKS entry
    entries: RwLock<HashMap<String, JwksCache>>,
}

impl OidcJwksCache {
    /// Create a new JWKS cache
    fn new() -> Self {
        OidcJwksCache {
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// Store JWKS in the cache with custom TTL
    fn store_with_ttl(&self, issuer_url: impl Into<String>, jwks: JwkSet, ttl: Duration) {
        let entry = JwksCache::new(jwks, Instant::now(), ttl);
        self.entries.write().insert(issuer_url.into(), entry);
    }

    /// Retrieve JWKS from the cache if it exists and is still valid
    fn get(&self, issuer_url: impl Into<String>) -> Option<JwkSet> {
        let key = issuer_url.into();
        if let Some(entry) = self.entries.read().get(&key) {
            // Use the per-entry TTL instead of hardcoded value
            if entry.fetched_at.elapsed() <= entry.ttl {
                return Some(entry.jwks.clone());
            }
        }
        None
    }
}

#[derive(Clone)]
pub struct OidcProviderConfig {
    pub client_id: String,
    pub client_secret: String,
    pub issuer_url: String,
    pub scope: Option<String>,
    /// HTTP timeout for token requests (default: 30s)
    pub timeout: Option<Duration>,
}

/// OIDC Token Provider that implements the Client Credentials flow
#[derive(Clone)]
pub struct OidcTokenProvider {
    config: OidcProviderConfig,
    token_cache: Arc<OidcTokenCache>,
    client: ReqwestClient,
    /// Shutdown signal sender for the background refresh task
    shutdown_tx: Arc<watch::Sender<bool>>,
    /// Handle to the background refresh task
    refresh_task: Arc<parking_lot::Mutex<Option<JoinHandle<()>>>>,
}

impl OidcTokenProvider {
    /// Create a new OIDC Token Provider synchronously
    /// Note: Call `initialize()` after creation to start background tasks and fetch initial token
    pub fn new(config: OidcProviderConfig) -> Result<Self, AuthError> {
        require_https(&config.issuer_url)?;

        // Create HTTP client with timeout
        let client = ReqwestClient::builder()
            .user_agent("AGNTCY Slim Auth OAuth2")
            .timeout(config.timeout.unwrap_or(Duration::from_secs(30)))
            .build()?;

        // Create shutdown channel for background task
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let token_cache = Arc::new(OidcTokenCache::new());

        Ok(Self {
            config,
            token_cache,
            client,
            shutdown_tx: Arc::new(shutdown_tx),
            refresh_task: Arc::new(parking_lot::Mutex::new(None)),
        })
    }

    /// Initialize the provider asynchronously - starts background tasks and fetches initial token
    async fn initialize(&mut self) -> Result<(), AuthError> {
        // Check if already initialized
        if self.refresh_task.lock().is_some() {
            return Ok(());
        }

        // Create new shutdown receiver using the existing sender
        let shutdown_rx = self.shutdown_tx.subscribe();

        // Start background refresh task
        let refresh_task = self.start_refresh_task(shutdown_rx);
        *self.refresh_task.lock() = Some(refresh_task);

        // Fetch initial token to populate cache
        if let Err(e) = self.fetch_new_token().await {
            tracing::warn!(error = %e.chain(), "Warning: Failed to fetch initial token");
            // Don't fail initialization, let background task handle it
        }
        Ok(())
    }

    /// Generate cache key for token caching
    fn get_cache_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.config.issuer_url,
            self.config.client_id,
            self.config.scope.as_deref().unwrap_or("")
        )
    }

    /// Check if cached token is still valid
    #[cfg(test)]
    fn is_token_valid(&self, now: u64, expiry: u64) -> bool {
        expiry > now + REFRESH_BUFFER_SECONDS
    }

    /// Fetch a new token using client credentials flow
    async fn fetch_new_token(&self) -> Result<String, AuthError> {
        let issuer_parsed = require_https(&self.config.issuer_url)?;
        let discovery_url = format!(
            "{}/.well-known/openid-configuration",
            self.config.issuer_url
        );
        let discovery_response: serde_json::Value =
            self.client.get(&discovery_url).send().await?.json().await?;

        let token_endpoint = discovery_response
            .get("token_endpoint")
            .and_then(|v| v.as_str())
            .ok_or(AuthError::OidcDiscoveryMissingTokenEndpoint)?;

        let token_url = Url::parse(token_endpoint)?;
        if !same_origin(&issuer_parsed, &token_url) {
            return Err(AuthError::OidcDiscoveryUrlOriginMismatch {
                field: "token_endpoint",
                url: token_endpoint.to_string(),
            });
        }

        let mut params = vec![("grant_type", "client_credentials")];
        if let Some(ref scope) = self.config.scope {
            params.push(("scope", scope.as_str()));
        }

        // RFC 6749 section 2.3.1: authenticate via HTTP Basic auth, with the
        // client_id and client_secret separately percent-encoded before being
        // joined and base64-encoded (plain HTTP Basic auth does not do this,
        // but the spec requires it so that a ':' inside either value can't be
        // confused with the id:secret separator).
        let urlencoded_id: String =
            url::form_urlencoded::byte_serialize(self.config.client_id.as_bytes()).collect();
        let urlencoded_secret: String =
            url::form_urlencoded::byte_serialize(self.config.client_secret.as_bytes()).collect();
        let basic_credential =
            BASE64_STANDARD.encode(format!("{urlencoded_id}:{urlencoded_secret}"));

        let http_resp = self
            .client
            .post(token_endpoint)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Basic {basic_credential}"),
            )
            .form(&params)
            .send()
            .await?;
        let status = http_resp.status();
        let body = http_resp.text().await?;
        let token_response: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();

        if let Some(err) = token_response.get("error").and_then(|v| v.as_str()) {
            let desc = token_response
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("no description");
            return Err(AuthError::TokenEndpointError {
                status: status.as_u16(),
                body: format!("{err}: {desc}"),
            });
        }
        if !status.is_success() {
            return Err(AuthError::TokenEndpointError {
                status: status.as_u16(),
                body,
            });
        }

        let access_token = token_response
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or(AuthError::GetTokenError)?;
        let expires_in = token_response
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600); // Default to 1 hour

        // Calculate expiry timestamp
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let expiry = now + expires_in;

        // Calculate refresh time (2/3 of token lifetime) using integer math to avoid float casting
        let refresh_at = now + (expires_in * 2 / 3);

        // Cache the token using the structured cache
        let cache_key = self.get_cache_key();
        self.token_cache
            .store(cache_key, access_token, expiry, refresh_at);

        Ok(access_token.to_string())
    }

    /// Start the background refresh task
    fn start_refresh_task(&self, mut shutdown_rx: watch::Receiver<bool>) -> JoinHandle<()> {
        let provider_clone = self.clone();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30)); // Check every 30 seconds

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        // Check for tokens that need refreshing
                        let tokens_to_refresh = provider_clone.token_cache.get_tokens_needing_refresh();

                        for cache_key in tokens_to_refresh {
                            // Extract the parts from the cache key to determine which token to refresh
                            // For now, we'll just refresh the current provider's token if it matches
                            let current_cache_key = provider_clone.get_cache_key();
                            if cache_key == current_cache_key
                                && let Err(e) = provider_clone.refresh_token_background().await
                            {
                                tracing::error!(error = %e.chain(), "failed to refresh token in background");
                            }
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        })
    }

    /// Refresh token in background without blocking
    async fn refresh_token_background(&self) -> Result<(), AuthError> {
        match self.fetch_new_token().await {
            Ok(_) => Ok(()),
            Err(e) => {
                tracing::error!(error = %e.chain(), "failed to refresh token in background");
                Err(e)
            }
        }
    }

    /// Shutdown the background refresh task
    pub fn shutdown(&self) {
        if let Err(e) = self.shutdown_tx.send(true) {
            // Print the error message during drop
            tracing::debug!(error = %e.chain(), "Failed to send shutdown signal");
        }
    }
}

impl TokenProvider for OidcTokenProvider {
    async fn initialize(&mut self) -> Result<(), AuthError> {
        OidcTokenProvider::initialize(self).await
    }

    fn get_token(&self) -> Result<String, AuthError> {
        let cache_key = self.get_cache_key();
        self.token_cache
            .get(&cache_key)
            .ok_or(AuthError::GetTokenError)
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

    fn credential_expires_at(&self) -> Option<std::time::SystemTime> {
        self.token_cache
            .expiry(&self.get_cache_key())
            .map(crate::traits::unix_time)
    }
}

impl Drop for OidcTokenProvider {
    fn drop(&mut self) {
        // Signal shutdown when the provider is dropped
        if let Err(e) = self.shutdown_tx.send(true) {
            // Print the error message during drop
            tracing::debug!(error = %e.chain(), "Failed to send shutdown signal");
        }
    }
}

/// Derive the signing algorithm from a JWK — never from the untrusted token header.
/// Prefers the explicit `alg` field; falls back to inferring from key type.
/// Symmetric algorithms (HS*) are rejected: they have no place in a public JWKS.
fn alg_from_jwk(jwk: &Jwk) -> Result<Algorithm, AuthError> {
    if let Some(key_alg) = &jwk.common.key_algorithm {
        match key_alg {
            KeyAlgorithm::HS256 | KeyAlgorithm::HS384 | KeyAlgorithm::HS512 => {
                return Err(AuthError::JwtUnsupportedKeyAlgorithm(*key_alg));
            }
            _ => return key_alg_to_algorithm(key_alg),
        }
    }
    match &jwk.algorithm {
        AlgorithmParameters::RSA(_) => Ok(Algorithm::RS256),
        AlgorithmParameters::EllipticCurve(_) => Ok(Algorithm::ES256),
        AlgorithmParameters::OctetKeyPair(_) => Ok(Algorithm::EdDSA),
        AlgorithmParameters::OctetKey(_) => Err(AuthError::JwtMissingKeyAlgorithm),
    }
}

/// Fetch the JWKS of an OIDC issuer: discover it, check the discovery document, remember
/// its userinfo endpoint, and download the key set.
async fn fetch_oidc_jwks(
    http_client: &ReqwestClient,
    issuer_url: &str,
    userinfo_endpoint: &std::sync::OnceLock<String>,
) -> Result<JwkSet, AuthError> {
    let issuer_parsed = require_https(issuer_url)?;
    let discovery_url = format!("{}/.well-known/openid-configuration", issuer_url);
    let discovery_response: serde_json::Value =
        http_client.get(&discovery_url).send().await?.json().await?;

    // OIDC spec: 'issuer' in discovery doc must match the URL used to discover it.
    let doc_issuer = discovery_response
        .get("issuer")
        .and_then(|v| v.as_str())
        .ok_or(AuthError::OidcDiscoveryMissingIssuer)?;
    if doc_issuer.trim_end_matches('/') != issuer_url.trim_end_matches('/') {
        return Err(AuthError::OidcDiscoveryIssuerMismatch {
            expected: issuer_url.to_string(),
            got: doc_issuer.to_string(),
        });
    }

    let jwks_uri = discovery_response
        .get("jwks_uri")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AuthError::OidcDiscoveryMissingJwksUri)?;

    // jwks_uri must be on the same origin as the issuer.
    let jwks_url = Url::parse(jwks_uri)?;
    if !same_origin(&issuer_parsed, &jwks_url) {
        return Err(AuthError::OidcDiscoveryUrlOriginMismatch {
            field: "jwks_uri",
            url: jwks_uri.to_string(),
        });
    }

    if let Some(ep) = discovery_response
        .get("userinfo_endpoint")
        .and_then(|v| v.as_str())
    {
        let _ = userinfo_endpoint.set(ep.to_string());
    }

    let jwks: JwkSet = http_client
        .get(jwks_url.as_str())
        .send()
        .await?
        .json()
        .await?;

    Ok(jwks)
}

/// OIDC Token Verifier that validates JWTs using JWKS
#[derive(Clone)]
pub struct OidcVerifier {
    issuer_url: String,
    audience: String,
    jwks_cache: Arc<OidcJwksCache>,
    http_client: ReqwestClient,
    jwks_ttl: Duration,
    userinfo_endpoint: Arc<std::sync::OnceLock<String>>,
    // When Some, merged claims are cached for claim_cache_ttl per token.
    claim_cache: Option<Arc<RwLock<HashMap<String, (serde_json::Value, Instant)>>>>,
    claim_cache_ttl: Duration,
    /// Keeps the JWKS fresh once `initialize` started it. Shared by the clones of the
    /// verifier; it stops when the last one is dropped.
    refresh: Arc<RefreshTask>,
}

impl OidcVerifier {
    /// Create a new OIDC Token Verifier
    pub fn new(issuer_url: impl Into<String>, audience: impl Into<String>) -> Self {
        Self {
            issuer_url: issuer_url.into(),
            audience: audience.into(),
            jwks_cache: Arc::new(OidcJwksCache::new()),
            // Bounded, so a hung IdP cannot keep a background fetch waiting forever.
            http_client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("Failed to create reqwest client"),
            jwks_ttl: Duration::from_secs(3600), // Default 1 hour
            userinfo_endpoint: Arc::new(std::sync::OnceLock::new()),
            claim_cache: None,
            claim_cache_ttl: Duration::ZERO,
            refresh: Arc::new(RefreshTask::new()),
        }
    }

    /// Create a new OIDC Token Verifier with custom JWKS TTL
    pub fn with_jwks_ttl(mut self, ttl: Duration) -> Self {
        self.jwks_ttl = ttl;
        self
    }

    /// Enable claim caching with the given TTL.
    /// When enabled, merged JWT+userinfo claims are cached per token for `ttl`.
    pub fn with_claim_cache(mut self, ttl: Duration) -> Self {
        self.claim_cache_ttl = ttl;
        self.claim_cache = Some(Arc::new(RwLock::new(HashMap::new())));
        self
    }

    /// Fetch JWKS from the issuer
    #[cfg(test)]
    async fn fetch_jwks(&self) -> Result<JwkSet, AuthError> {
        fetch_oidc_jwks(&self.http_client, &self.issuer_url, &self.userinfo_endpoint).await
    }

    /// Why there are no keys to verify with: the verifier was never initialized (a
    /// mistake no retry fixes), or the keys are on their way, or expired while the issuer
    /// is unreachable (`WouldBlockOn`: the task keeps trying).
    fn no_keys(&self) -> AuthError {
        if self.refresh.is_running() {
            AuthError::WouldBlockOn
        } else {
            tracing::error!(
                issuer = %self.issuer_url,
                "OIDC verifier used before `initialize`: call it before verifying"
            );
            AuthError::OidcNotInitialized
        }
    }

    /// The cached JWKS, if it is still valid. The refresh task keeps it that way.
    fn cached_jwks(&self) -> Option<JwkSet> {
        self.jwks_cache.get(&self.issuer_url)
    }

    /// Verify a token against JWKS; returns raw JSON claims.
    fn verify_token_util(
        &self,
        token: &str,
        jwks: &JwkSet,
    ) -> Result<serde_json::Value, AuthError> {
        let header = decode_header(token)?;

        let jwk = match header.kid {
            Some(kid) => jwks
                .keys
                .iter()
                .find(|k| k.common.key_id.as_deref() == Some(&kid))
                .ok_or_else(|| {
                    // The issuer may have rotated its keys: ask for an early refresh.
                    self.refresh.request_refresh();
                    AuthError::OidcKeyNotFound(kid)
                })?,
            None => match jwks.keys.as_slice() {
                [single] => single,
                _ => return Err(AuthError::OidcMissingKidWithMultipleKeys),
            },
        };

        let decoding_key = DecodingKey::from_jwk(jwk)?;
        let mut validation = Validation::new(alg_from_jwk(jwk)?);
        validation.set_audience(&[&self.audience]);
        validation.set_issuer(&[&self.issuer_url]);

        let token_data = decode::<serde_json::Value>(token, &decoding_key, &validation)?;
        Ok(token_data.claims)
    }

    /// The merged claims of `token` from the claim cache, if they are cached and current.
    fn cached_claims(&self, token: &str) -> Option<serde_json::Value> {
        let cache = self.claim_cache.as_ref()?;
        let (claims, expiry) = cache.read().get(token)?.clone();
        (Instant::now() < expiry).then_some(claims)
    }

    /// Fetch userinfo claims; returns empty object on any error (best effort).
    async fn userinfo_claims(&self, token: &str) -> serde_json::Value {
        let Some(endpoint) = self.userinfo_endpoint.get() else {
            tracing::debug!("userinfo_endpoint not discovered yet");
            return serde_json::Value::Object(Default::default());
        };
        match self
            .http_client
            .get(endpoint)
            .bearer_auth(token)
            .send()
            .await
            .and_then(|r| r.error_for_status())
        {
            Ok(resp) => resp.json::<serde_json::Value>().await.unwrap_or_default(),
            Err(e) => {
                tracing::debug!(error=%e, "userinfo fetch failed, proceeding without");
                serde_json::Value::Object(Default::default())
            }
        }
    }
}

impl Verifier for OidcVerifier {
    /// Fetches the JWKS and keeps it fresh from then on, from a task that stops when
    /// the verifier (and its clones) is dropped. Returns once the first keys are cached,
    /// and fails if they cannot be fetched.
    ///
    /// Verification reads the cache only, so `initialize` is required: until it succeeded,
    /// verification fails with [`AuthError::OidcNotInitialized`], which no retry fixes.
    /// (`WouldBlockOn` is for keys that are on their way, after `initialize`.)
    async fn initialize(&mut self) -> Result<(), AuthError> {
        let (client, issuer, userinfo_endpoint) = (
            self.http_client.clone(),
            self.issuer_url.clone(),
            self.userinfo_endpoint.clone(),
        );
        let (cache, issuer_key, ttl) = (
            self.jwks_cache.clone(),
            self.issuer_url.clone(),
            self.jwks_ttl,
        );
        self.refresh
            .start(
                ttl,
                move || {
                    let (client, issuer, userinfo_endpoint) =
                        (client.clone(), issuer.clone(), userinfo_endpoint.clone());
                    async move { fetch_oidc_jwks(&client, &issuer, &userinfo_endpoint).await }
                },
                move |jwks| {
                    cache.store_with_ttl(&issuer_key, jwks, ttl);
                    true
                },
            )
            .await
    }

    fn verify(&self, token: impl AsRef<str>) -> Result<(), AuthError> {
        match self.cached_jwks() {
            Some(jwks) => {
                self.verify_token_util(token.as_ref(), &jwks)?;
                Ok(())
            }
            None => Err(self.no_keys()),
        }
    }

    async fn get_public_key(&self, token: impl AsRef<str> + Send) -> Result<Vec<u8>, AuthError> {
        crate::traits::public_key_from_claims(self, token).await
    }

    fn member_credential_expires_at(
        &self,
        token: impl AsRef<str>,
    ) -> Option<std::time::SystemTime> {
        crate::jwt::credential_expiry_unverified(token.as_ref())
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

    fn get_claims<Claims>(&self, token: impl AsRef<str>) -> Result<Claims, AuthError>
    where
        Claims: serde::de::DeserializeOwned + Send,
    {
        if let Some(cached_claims) = self.cached_claims(token.as_ref()) {
            return Ok(serde_json::from_value(cached_claims)?);
        }
        let Some(jwks) = self.cached_jwks() else {
            return Err(self.no_keys());
        };
        let claims = self.verify_token_util(token.as_ref(), &jwks)?;
        Ok(serde_json::from_value(claims)?)
    }

    /// `false` once the merged claims of `token` are cached: `get_claims` then returns
    /// them, and nothing is left to fetch.
    fn has_extended_claims(&self, token: impl AsRef<str>) -> bool {
        self.cached_claims(token.as_ref()).is_none()
    }

    /// The verified claims merged with the userinfo endpoint's (best effort), cached for
    /// `claim_cache_ttl` when a claim cache is set.
    async fn get_extended_claims<Claims>(
        &self,
        token: impl AsRef<str> + Send,
    ) -> Result<Claims, AuthError>
    where
        Claims: serde::de::DeserializeOwned + Send,
    {
        let token = token.as_ref();
        if let Some(cached_claims) = self.cached_claims(token) {
            return Ok(serde_json::from_value(cached_claims)?);
        }

        let Some(jwks) = self.cached_jwks() else {
            return Err(self.no_keys());
        };
        let mut claims = self.verify_token_util(token, &jwks)?;
        let extra = self.userinfo_claims(token).await;
        if let (Some(obj), Some(extra_obj)) = (claims.as_object_mut(), extra.as_object()) {
            for (k, v) in extra_obj {
                obj.entry(k).or_insert_with(|| v.clone());
            }
        }

        if let Some(cache) = &self.claim_cache {
            cache.write().insert(
                token.to_owned(),
                (claims.clone(), Instant::now() + self.claim_cache_ttl),
            );
        }

        Ok(serde_json::from_value(claims)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Use the test utilities from the testutils module
    use slim_testing::utils::{TestClaims, setup_oidc_mock_server, setup_test_jwt_resolver};

    #[tokio::test]
    async fn credential_expires_at_is_the_cached_token_expiry() {
        slim_config::tls::provider::initialize_crypto_provider();

        let (_mock_server, issuer_url, _) = setup_oidc_mock_server().await;
        let mut provider = OidcTokenProvider::new(OidcProviderConfig {
            client_id: "test-client-id".to_string(),
            client_secret: "test-client-secret".to_string(),
            issuer_url,
            scope: None,
            timeout: None,
        })
        .unwrap();
        assert_eq!(provider.credential_expires_at(), None);

        provider.initialize().await.unwrap();
        let remaining = provider
            .credential_expires_at()
            .unwrap()
            .duration_since(SystemTime::now())
            .unwrap();
        assert!(remaining > Duration::from_secs(3500) && remaining <= Duration::from_secs(3600));
    }

    #[test]
    fn a_token_about_to_lapse_has_no_expiry() {
        let cache = OidcTokenCache::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        cache.store("lapsing", "t", now + REFRESH_BUFFER_SECONDS, now);
        cache.store("fresh", "t", now + 3600, now + 2400);

        assert_eq!(cache.expiry("lapsing"), None);
        assert_eq!(cache.expiry("fresh"), Some(now + 3600));
        assert_eq!(cache.expiry("absent"), None);
    }

    #[tokio::test]
    async fn test_oidc_token_provider_client_credentials_flow() {
        // Initialize crypto provider for tests
        slim_config::tls::provider::initialize_crypto_provider();

        let (_mock_server, issuer_url, expected_token) = setup_oidc_mock_server().await;

        let config = OidcProviderConfig {
            client_id: "test-client-id".to_string(),
            client_secret: "test-client-secret".to_string(),
            issuer_url,
            scope: Some("api:read".to_string()),
            timeout: None,
        };
        let mut provider = OidcTokenProvider::new(config).unwrap();
        provider.initialize().await.unwrap();

        // Test token retrieval
        let token = provider.get_token().unwrap();
        assert_eq!(token, expected_token);
    }

    /// RFC 6749 section 2.3.1: the client_credentials grant must authenticate
    /// via HTTP Basic auth (percent-encoded id/secret, base64-joined), not by
    /// putting client_id/client_secret in the POST body. Providers that only
    /// accept client_secret_basic (many enterprise IdPs) would silently reject
    /// requests if this regressed.
    #[tokio::test]
    async fn test_oidc_token_provider_uses_http_basic_auth() {
        slim_config::tls::provider::initialize_crypto_provider();

        let mock_server = MockServer::start().await;
        let issuer_url = mock_server.uri();

        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": issuer_url,
                "authorization_endpoint": format!("{}/auth", issuer_url),
                "token_endpoint": format!("{}/token", issuer_url),
                "jwks_uri": format!("{}/jwks.json", issuer_url),
            })))
            .mount(&mock_server)
            .await;

        // client_id and client_secret each contain a ':' and a '/' to exercise
        // the percent-encoding step, per RFC 6749 section 2.3.1.
        let client_id = "cl:ent/id";
        let client_secret = "se:cret/val";
        let urlencoded_id: String =
            url::form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
        let urlencoded_secret: String =
            url::form_urlencoded::byte_serialize(client_secret.as_bytes()).collect();
        let expected_credential =
            BASE64_STANDARD.encode(format!("{urlencoded_id}:{urlencoded_secret}"));

        Mock::given(method("POST"))
            .and(path("/token"))
            .and(header(
                "Authorization",
                format!("Basic {expected_credential}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "basic-auth-token",
                "expires_in": 3600
            })))
            .mount(&mock_server)
            .await;

        let config = OidcProviderConfig {
            client_id: client_id.to_string(),
            client_secret: client_secret.to_string(),
            issuer_url,
            scope: None,
            timeout: None,
        };
        let provider = OidcTokenProvider::new(config).unwrap();

        let token = provider.fetch_new_token().await.unwrap();
        assert_eq!(token, "basic-auth-token");
    }

    #[tokio::test]
    async fn test_oidc_token_provider_caching() {
        // Initialize crypto provider for tests
        slim_config::tls::provider::initialize_crypto_provider();

        let (_mock_server, issuer_url, expected_token) = setup_oidc_mock_server().await;

        let config = OidcProviderConfig {
            client_id: "test-client-id".to_string(),
            client_secret: "test-client-secret".to_string(),
            issuer_url,
            scope: None,
            timeout: None,
        };
        let mut provider = OidcTokenProvider::new(config).unwrap();
        provider.initialize().await.unwrap();

        // First call - should fetch token
        let token1 = provider.get_token().unwrap();
        assert_eq!(token1, expected_token);

        // Second call - should use cached token
        let token2 = provider.get_token().unwrap();
        assert_eq!(token2, expected_token);
        assert_eq!(token1, token2);
    }

    #[tokio::test]
    async fn test_oidc_verifier_simple_mock() {
        // Use the existing utility to set up mock server
        let (_private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        // Create verifier and test that it can fetch JWKS
        let verifier = OidcVerifier::new(issuer_url, "test-audience");

        // Test that we can fetch JWKS successfully
        let jwks = verifier.fetch_jwks().await.unwrap();
        assert_eq!(jwks.keys.len(), 1);
        // We can't easily check the key type without additional structure info,
        // but we can verify we have a key with an ID
        assert!(jwks.keys[0].common.key_id.is_some());
    }

    #[tokio::test]
    async fn test_oidc_verifier_jwt_verification() {
        // Setup mock OIDC server with JWKS using the existing utility
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        // Create test claims
        let claims = TestClaims::new("user123", issuer_url.clone(), "test-audience");

        // Create JWT token without kid (since we have only one key)
        let header = Header::new(Algorithm::RS256);
        let encoding_key = EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap();
        let token = encode(&header, &claims, &encoding_key).unwrap();

        // Create verifier
        let mut verifier = OidcVerifier::new(issuer_url, "test-audience");

        // First test that JWKS can be fetched
        let jwks = verifier.fetch_jwks().await.unwrap();
        assert!(!jwks.keys.is_empty());
        verifier.initialize().await.unwrap();

        // Now verify the token
        let verified_claims: TestClaims = verifier.get_claims(token).unwrap();
        assert_eq!(verified_claims.sub, "user123");
        assert_eq!(verified_claims.aud, "test-audience");
    }

    #[tokio::test]
    async fn test_oidc_verifier_jwks_caching() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        let claims = TestClaims {
            sub: "user123".to_string(),
            iss: issuer_url.clone(),
            aud: "test-audience".to_string(),
            exp: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600),
            iat: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };

        let header = Header::new(Algorithm::RS256);
        let encoding_key = EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap();
        let token = encode(&header, &claims, &encoding_key).unwrap();

        let mut verifier = OidcVerifier::new(issuer_url, "test-audience");
        verifier.initialize().await.unwrap();

        // First verification - uses the JWKS fetched by `initialize`
        let result1: TestClaims = verifier.get_claims(token.clone()).unwrap();
        assert_eq!(result1.sub, "user123");

        // Second verification - should use cached JWKS
        let result2: TestClaims = verifier.get_claims(token).unwrap();
        assert_eq!(result2.sub, "user123");
    }

    #[tokio::test]
    async fn test_oidc_verifier_invalid_token() {
        let (_private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        let verifier = OidcVerifier::new(issuer_url, "test-audience");

        // Try to verify invalid token
        let result: Result<TestClaims, _> = verifier.get_claims("invalid-token");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_oidc_verifier_missing_kid_single_key_works() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        let claims = TestClaims {
            sub: "user123".to_string(),
            iss: issuer_url.clone(),
            aud: "test-audience".to_string(),
            exp: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600),
            iat: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };

        // Create token without kid in header - this should work with single key
        let mut header = Header::new(Algorithm::RS256);
        header.kid = None; // Explicitly remove kid
        let encoding_key = EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap();
        let token = encode(&header, &claims, &encoding_key).unwrap();

        let mut verifier = OidcVerifier::new(issuer_url, "test-audience");
        verifier.initialize().await.unwrap();

        // Should succeed because kid is missing but there's only one key available
        let result: Result<TestClaims, _> = verifier.get_claims(token);
        if let Err(e) = &result {
            println!("Unexpected error: {:?}", e);
        }
        assert!(
            result.is_ok(),
            "Expected success with single key and no kid, got error: {:?}",
            result.err()
        );

        let verified_claims = result.unwrap();
        assert_eq!(verified_claims.sub, "user123");
        assert_eq!(verified_claims.aud, "test-audience");
    }

    #[tokio::test]
    async fn test_oidc_verifier_unsupported_key_type() {
        let mock_server = MockServer::start().await;
        let issuer_url = mock_server.uri();

        // Mock OIDC discovery endpoint
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": issuer_url,
                "authorization_endpoint": format!("{}/auth", issuer_url),
                "token_endpoint": format!("{}/oauth2/token", issuer_url),
                "jwks_uri": format!("{}/jwks.json", issuer_url),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"]
            })))
            .mount(&mock_server)
            .await;

        // Mock JWKS with unsupported key type
        Mock::given(method("GET"))
            .and(path("/jwks.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "keys": [{
                    "kty": "oct", // Symmetric key - not supported
                    "kid": "test-key-id",
                    "k": "test-key-value"
                }]
            })))
            .mount(&mock_server)
            .await;

        // Create a token with the test key ID
        let claims = TestClaims {
            sub: "user123".to_string(),
            iss: issuer_url.clone(),
            aud: "test-audience".to_string(),
            exp: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600),
            iat: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };

        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test-key-id".to_string());

        // Use a dummy key for encoding (the test will fail at key type validation)
        // We need to use the proper algorithm for the encoding to work
        let header = Header::new(Algorithm::HS256); // Use HS256 for symmetric key
        let encoding_key = EncodingKey::from_secret("dummy-secret".as_ref());
        let token = encode(&header, &claims, &encoding_key).unwrap();

        let verifier = OidcVerifier::new(issuer_url, "test-audience");

        // Should fail because key type is not supported
        let result: Result<TestClaims, _> = verifier.get_claims(token);
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_oidc_verifier_key_not_found() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        let claims = TestClaims {
            sub: "user123".to_string(),
            iss: issuer_url.clone(),
            aud: "test-audience".to_string(),
            exp: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600),
            iat: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };

        // Create token with non-existent key ID
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("non-existent-key-id".to_string());
        let encoding_key = EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap();
        let token = encode(&header, &claims, &encoding_key).unwrap();

        let mut verifier = OidcVerifier::new(issuer_url, "test-audience");
        verifier.initialize().await.unwrap();

        // Should fail because key is not found in JWKS
        let result: Result<TestClaims, _> = verifier.get_claims(token);
        assert!(result.is_err_and(|e| matches!(e, AuthError::OidcKeyNotFound(_))));
    }

    #[tokio::test]
    async fn test_oidc_token_provider_creation() {
        // Use the existing setup function
        let (_mock_server, issuer_url, _expected_token) = setup_oidc_mock_server().await;
        let config = OidcProviderConfig {
            client_id: "client-id".to_string(),
            client_secret: "client-secret".to_string(),
            issuer_url,
            scope: Some("scope".to_string()),
            timeout: None,
        };
        let provider_result = OidcTokenProvider::new(config);

        // Test that the provider can be created successfully with proper OIDC server
        match provider_result {
            Ok(mut provider) => {
                assert_eq!(provider.config.scope, Some("scope".to_string()));
                // Test that initialization works
                provider.initialize().await.unwrap();
            }
            Err(_e) => {
                panic!("provider creation should have succeeded");
            }
        }
    }

    #[test]
    fn test_oidc_verifier_creation() {
        let verifier = OidcVerifier::new("https://example.com", "audience");

        assert_eq!(verifier.issuer_url, "https://example.com");
        assert_eq!(verifier.audience, "audience");
        assert_eq!(verifier.jwks_ttl, Duration::from_secs(3600)); // Default 1 hour
    }

    #[test]
    fn test_oidc_verifier_custom_ttl() {
        let custom_ttl = Duration::from_secs(1800); // 30 minutes
        let verifier =
            OidcVerifier::new("https://example.com", "audience").with_jwks_ttl(custom_ttl);

        assert_eq!(verifier.issuer_url, "https://example.com");
        assert_eq!(verifier.audience, "audience");
        assert_eq!(verifier.jwks_ttl, custom_ttl);
    }

    #[test]
    fn test_jwks_cache_entry_reuse() {
        // Test that we're using the shared JwksCache struct from resolver.rs
        let jwks = JwkSet { keys: vec![] };
        let entry = JwksCache::new(jwks, Instant::now(), Duration::from_secs(1800));

        // Verify the struct has the expected fields
        assert_eq!(entry.ttl, Duration::from_secs(1800));
        assert!(entry.jwks.keys.is_empty());
    }

    #[tokio::test]
    async fn test_token_validity_check() {
        let (_mock_server, issuer_url, _expected_token) = setup_oidc_mock_server().await;

        let config = OidcProviderConfig {
            client_id: "client-id".to_string(),
            client_secret: "client-secret".to_string(),
            issuer_url,
            scope: None,
            timeout: None,
        };
        let mut provider = OidcTokenProvider::new(config).unwrap();
        provider.initialize().await.unwrap();

        let now = 1000;
        let expiry_valid = now + REFRESH_BUFFER_SECONDS + 100; // Valid token
        let expiry_invalid = now + REFRESH_BUFFER_SECONDS - 100; // Invalid token

        assert!(provider.is_token_valid(now, expiry_valid));
        assert!(!provider.is_token_valid(now, expiry_invalid));
    }

    #[tokio::test]
    async fn test_oidc_token_provider_error_handling() {
        // Initialize crypto provider for tests
        slim_config::tls::provider::initialize_crypto_provider();

        let mock_server = MockServer::start().await;
        let issuer_url = mock_server.uri();

        // Mock discovery endpoint returning error (404 Not Found)
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock_server)
            .await;

        // Manually create a provider without calling the constructor
        // to avoid the hanging issue during construction
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let token_cache = Arc::new(OidcTokenCache::new());
        let http_client = reqwest::Client::new();

        let config = OidcProviderConfig {
            client_id: "test-client-id".to_string(),
            client_secret: "test-client-secret".to_string(),
            issuer_url: issuer_url.clone(),
            scope: None,
            timeout: None,
        };

        let provider = OidcTokenProvider {
            config,
            token_cache: token_cache.clone(),
            client: http_client,
            shutdown_tx: Arc::new(shutdown_tx),
            refresh_task: Arc::new(parking_lot::Mutex::new(None)),
        };

        // Test that fetch_new_token fails when discovery endpoint returns 404
        let result = provider.fetch_new_token().await;
        assert!(result.is_err());

        // Should get a ConfigError due to discovery failure
        match result {
            Err(AuthError::HttpError(_)) => {}
            other => {
                panic!(
                    "Expected ConfigError for discovery failure, but got: {:?}",
                    other
                );
            }
        }
    }

    #[tokio::test]
    async fn test_oidc_token_provider_invalid_token_response() {
        // Initialize crypto provider for tests
        slim_config::tls::provider::initialize_crypto_provider();

        let mock_server = MockServer::start().await;
        let issuer_url = mock_server.uri();

        // Mock discovery endpoint with required fields
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": issuer_url,
                "authorization_endpoint": format!("{}/auth", issuer_url),
                "token_endpoint": format!("{}/oauth2/token", issuer_url),
                "jwks_uri": format!("{}/oauth2/jwks.json", issuer_url),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
                "grant_types_supported": ["authorization_code", "client_credentials"]
            })))
            .mount(&mock_server)
            .await;

        // Mock token endpoint returning proper OAuth2 error (400 Bad Request)
        // This is how OAuth2 servers should return errors according to RFC 6749
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "error": "invalid_client",
                        "error_description": "Client authentication failed"
                    })),
            )
            .mount(&mock_server)
            .await;

        // Mock JWKS endpoint (required for discovery)
        Mock::given(method("GET"))
            .and(path("/oauth2/jwks.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "keys": []
            })))
            .mount(&mock_server)
            .await;

        // Manually create a provider without calling the constructor
        // to avoid the hanging issue during construction
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let token_cache = Arc::new(OidcTokenCache::new());

        let http_client = reqwest::Client::new();

        let config = OidcProviderConfig {
            client_id: "test-client-id".to_string(),
            client_secret: "test-client-secret".to_string(),
            issuer_url: issuer_url.clone(),
            scope: None,
            timeout: None,
        };

        let provider = OidcTokenProvider {
            config,
            token_cache: token_cache.clone(),
            client: http_client,
            shutdown_tx: Arc::new(shutdown_tx),
            refresh_task: Arc::new(parking_lot::Mutex::new(None)),
        };

        // Test that fetch_new_token fails with proper OAuth2 error
        let result = provider.fetch_new_token().await;
        assert!(result.is_err());

        // Should get a TokenEndpointError describing the OAuth2 error response
        match result {
            Err(AuthError::TokenEndpointError { status, body }) => {
                assert_eq!(status, 400);
                assert!(
                    body.contains("invalid_client")
                        && body.contains("Client authentication failed"),
                    "OAuth2 error message did not contain expected text: {}",
                    body
                );
            }
            other => {
                panic!(
                    "Expected TokenEndpointError containing OAuth2 error, but got: {:?}",
                    other
                );
            }
        }
    }

    /// A verifier that was never initialized has no keys and never will: `get_claims`
    /// says so, as `verify` does, instead of reporting keys that are on their way.
    #[test]
    fn test_oidc_verifier_get_claims_before_initialize_is_an_error() {
        slim_config::tls::provider::initialize_crypto_provider();
        let verifier = OidcVerifier::new("https://example.com", "test-audience");
        let result: Result<TestClaims, _> = verifier.get_claims("any.token.value");
        assert!(matches!(result, Err(AuthError::OidcNotInitialized)));
    }

    /// `initialize` fails when the keys cannot be fetched, so a server does not start
    /// answering requests it cannot verify.
    #[tokio::test]
    async fn test_oidc_verifier_initialize_fails_for_an_unreachable_issuer() {
        let mut verifier = OidcVerifier::new("https://127.0.0.1:1", "audience");
        assert!(verifier.initialize().await.is_err());
    }

    /// `get_claims` verifies the token alone; `get_extended_claims` adds the userinfo
    /// claims, the token's own winning on a conflict.
    #[tokio::test]
    async fn test_oidc_verifier_get_extended_claims_adds_userinfo() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();
        let token = test_token(&private_key, &issuer_url);
        Mock::given(method("GET"))
            .and(path("/userinfo"))
            .and(header("authorization", format!("Bearer {token}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "email": "user@example.com",
                "iss": "https://elsewhere.example.com",
            })))
            .mount(&mock_server)
            .await;

        let mut verifier = OidcVerifier::new(issuer_url.clone(), "test-audience");
        verifier.initialize().await.unwrap();
        verifier
            .userinfo_endpoint
            .set(format!("{issuer_url}/userinfo"))
            .unwrap();

        let plain: serde_json::Value = verifier.get_claims(&token).unwrap();
        assert!(plain.get("email").is_none());

        let extended: serde_json::Value = verifier.get_extended_claims(&token).await.unwrap();
        assert_eq!(extended["email"], "user@example.com");
        assert_eq!(extended["iss"], issuer_url);
    }

    /// `initialize` fetches the key set, so the first token is verified from the cache.
    #[tokio::test]
    async fn test_oidc_verifier_initialize_prefetches_the_jwks() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();
        let token = test_token(&private_key, &issuer_url);

        let mut verifier = OidcVerifier::new(issuer_url, "test-audience");
        verifier.initialize().await.unwrap();

        verifier.verify(&token).unwrap();
        let claims: TestClaims = verifier.get_claims(&token).unwrap();
        assert_eq!(claims.sub, "user456");
    }

    /// How many times the mock issuer was asked for its key set.
    async fn jwks_requests(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path().ends_with("jwks.json"))
            .count()
    }

    async fn eventually<F, Fut>(what: &str, mut done: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// Until `initialize` ran there is no task, so verification only reports that the
    /// keys are not there, and nothing is fetched on its behalf.
    #[tokio::test]
    async fn test_oidc_verifier_without_initialize_never_fetches() {
        slim_config::tls::provider::initialize_crypto_provider();
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();
        let token = test_token(&private_key, &issuer_url);

        let verifier = OidcVerifier::new(issuer_url, "test-audience");
        assert!(matches!(
            verifier.verify(&token),
            Err(AuthError::OidcNotInitialized)
        ));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(mock_server.received_requests().await.unwrap().is_empty());
    }

    /// The task refreshes the key set at 80% of its TTL, with no request asking for it.
    #[tokio::test]
    async fn test_oidc_verifier_refreshes_the_jwks_on_its_own() {
        slim_config::tls::provider::initialize_crypto_provider();
        let (_private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = OidcVerifier::new(mock_server.uri(), "test-audience")
            .with_jwks_ttl(Duration::from_millis(300));
        verifier.initialize().await.unwrap();
        assert_eq!(jwks_requests(&mock_server).await, 1);

        eventually("three refreshes", || async {
            jwks_requests(&mock_server).await >= 4
        })
        .await;
    }

    /// Calling `initialize` again does not start a second task.
    #[tokio::test]
    async fn test_oidc_verifier_initialize_twice_starts_one_task() {
        slim_config::tls::provider::initialize_crypto_provider();
        let (_private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = OidcVerifier::new(mock_server.uri(), "test-audience");
        verifier.initialize().await.unwrap();
        verifier.clone().initialize().await.unwrap();
        assert_eq!(jwks_requests(&mock_server).await, 1);
    }

    /// Dropping the verifier stops the task: no more fetches.
    #[tokio::test]
    async fn test_oidc_verifier_dropping_it_stops_the_refresh() {
        slim_config::tls::provider::initialize_crypto_provider();
        let (_private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = OidcVerifier::new(mock_server.uri(), "test-audience")
            .with_jwks_ttl(Duration::from_millis(250));
        verifier.initialize().await.unwrap();
        eventually("a refresh", || async {
            jwks_requests(&mock_server).await >= 2
        })
        .await;

        // A clone keeps the task alive; the last one to go stops it.
        let clone = verifier.clone();
        drop(verifier);
        let before = jwks_requests(&mock_server).await;
        eventually("the clone to keep it refreshing", || async {
            jwks_requests(&mock_server).await > before
        })
        .await;

        drop(clone);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let stopped_at = jwks_requests(&mock_server).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(jwks_requests(&mock_server).await, stopped_at);
    }

    /// A token signed by a key id the cached set lacks asks for an early refresh (the
    /// issuer may have rotated), long before the TTL.
    #[tokio::test]
    async fn test_oidc_verifier_an_unknown_kid_refreshes_early() {
        slim_config::tls::provider::initialize_crypto_provider();
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();
        let mut verifier = OidcVerifier::new(issuer_url.clone(), "test-audience");
        verifier.initialize().await.unwrap();
        assert_eq!(jwks_requests(&mock_server).await, 1);

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("rotated-in".to_string());
        let token = encode(
            &header,
            &TestClaims {
                sub: "user".to_string(),
                iss: issuer_url,
                aud: "test-audience".to_string(),
                exp: now + 3600,
                iat: now,
            },
            &EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap(),
        )
        .unwrap();

        // Too soon after the first fetch: rate-limited.
        assert!(matches!(
            verifier.verify(&token),
            Err(AuthError::OidcKeyNotFound(_))
        ));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(jwks_requests(&mock_server).await, 1);

        // Later, it is honoured.
        tokio::time::sleep(crate::key_refresh::MIN_FORCED_REFRESH).await;
        assert!(verifier.verify(&token).is_err());
        eventually("the early refresh", || async {
            jwks_requests(&mock_server).await >= 2
        })
        .await;
    }

    /// With a claim cache, a token whose merged claims are cached has nothing extended
    /// left: `get_claims` returns them, and the middleware can serve it inline.
    #[tokio::test]
    async fn test_oidc_verifier_a_cached_token_has_no_extended_claims() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();
        let token = test_token(&private_key, &issuer_url);

        let mut verifier = OidcVerifier::new(issuer_url, "test-audience")
            .with_claim_cache(Duration::from_secs(60));
        verifier.initialize().await.unwrap();

        assert!(verifier.has_extended_claims(&token));
        let extended: serde_json::Value = verifier.get_extended_claims(&token).await.unwrap();
        assert!(!verifier.has_extended_claims(&token));
        let cached: serde_json::Value = verifier.get_claims(&token).unwrap();
        assert_eq!(cached, extended);
    }

    fn test_token(private_key: &str, issuer_url: &str) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = TestClaims {
            sub: "user456".to_string(),
            iss: issuer_url.to_string(),
            aud: "test-audience".to_string(),
            exp: now + 3600,
            iat: now,
        };
        encode(
            &Header::new(Algorithm::RS256),
            &claims,
            &EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn test_oidc_verifier_verify_after_initialize() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        let claims = TestClaims {
            sub: "user456".to_string(),
            iss: issuer_url.clone(),
            aud: "test-audience".to_string(),
            exp: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600),
            iat: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };

        let header = Header::new(Algorithm::RS256);
        let encoding_key = EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap();
        let token = encode(&header, &claims, &encoding_key).unwrap();

        let mut verifier = OidcVerifier::new(issuer_url, "test-audience");
        verifier.initialize().await.unwrap();

        verifier.verify(token).unwrap();
    }

    #[tokio::test]
    async fn test_oidc_verifier_verify_with_cached_jwks() {
        let (private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let issuer_url = mock_server.uri();

        let claims = TestClaims {
            sub: "user789".to_string(),
            iss: issuer_url.clone(),
            aud: "test-audience".to_string(),
            exp: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600),
            iat: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };

        let header = Header::new(Algorithm::RS256);
        let encoding_key = EncodingKey::from_rsa_pem(private_key.as_bytes()).unwrap();
        let token = encode(&header, &claims, &encoding_key).unwrap();

        let mut verifier = OidcVerifier::new(issuer_url, "test-audience");

        // Populate JWKS cache so verify can use it synchronously
        verifier.initialize().await.unwrap();

        // Exercise Verifier::verify (sync with warm cache)
        verifier.verify(&token).unwrap();
    }

    #[test]
    fn test_oidc_verifier_verify_before_initialize_is_an_error() {
        slim_config::tls::provider::initialize_crypto_provider();
        let verifier = OidcVerifier::new("https://example.com", "audience");
        let result = verifier.verify("any.token.value");
        assert!(matches!(result, Err(AuthError::OidcNotInitialized)));
    }

    /// After `initialize`, keys that expired while the issuer is unreachable are on
    /// their way back (the task keeps trying): `WouldBlockOn`, not a misuse error.
    #[tokio::test]
    async fn test_oidc_verifier_expired_keys_during_an_outage_would_block() {
        slim_config::tls::provider::initialize_crypto_provider();
        let (_private_key, mock_server, _alg) = setup_test_jwt_resolver(Algorithm::RS256).await;
        let mut verifier = OidcVerifier::new(mock_server.uri(), "test-audience")
            .with_jwks_ttl(Duration::from_millis(200));
        verifier.initialize().await.unwrap();

        // The issuer stops answering: every mock is removed, so the refreshes get a 404.
        // (Dropping the server would hand its port back to a pool that other tests draw
        // from, and one of them could answer in its place.)
        mock_server.reset().await;
        eventually("the keys to expire", || async {
            matches!(
                verifier.verify("any.token.value"),
                Err(AuthError::WouldBlockOn)
            )
        })
        .await;
        // And the task keeps trying: it is not reported as never initialized.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(matches!(
            verifier.verify("any.token.value"),
            Err(AuthError::WouldBlockOn)
        ));
    }
}
