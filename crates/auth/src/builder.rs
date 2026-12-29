// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Builder pattern implementation for auth components.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use display_error_chain::ErrorChainExt;
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Validation};
use parking_lot::RwLock;

use crate::errors::AuthError;
use crate::file_watcher::FileWatcher;
use crate::jwt::{Key, KeyData, KeyFormat, SignerJwt, StaticTokenProvider, VerifierJwt};
use crate::metadata::MetadataMap;
use crate::resolver::KeyResolver;
use crate::traits::StandardClaims;

/// State markers for the JWT builder state machine.
///
/// This module defines empty structs that act as phantom types for the state machine pattern.
/// Each struct represents a specific state in the JWT building process, enforcing the correct
/// sequence of method calls at compile time.
///
/// The state transitions are as follows:
/// `Initial` -> `WithPrivateKey` -> `Jwt`
/// Or
/// `Initial` -> `WithPublicKey` -> `Jwt`
/// Or
/// `Initial` -> `WithToken` -> `Jwt`
pub mod state {
    /// Initial state for the JWT builder.
    ///
    /// This state allows setting either a public or a private key
    pub struct Initial;

    /// State after setting public key.
    ///
    /// This state allows configuring additional parameters like a validator.
    pub struct WithPrivateKey;

    /// State after setting private key
    pub struct WithPublicKey;

    /// State after setting a token
    pub struct WithToken;
}

/// Builder for JWT Authentication configuration.
///
/// The builder uses type state to enforce the correct sequence of method calls.
/// The state transitions are:
///
/// 1. `Initial`: The starting state with no configuration
/// 2. `WithPrivateKey`: After setting a private key
/// 3. `WithPublicKey`: After setting a public key or enabling auto-resolve
///
/// Each method transitions the builder to the appropriate state, ensuring at
/// compile time that all required information is provided.
pub struct JwtBuilder<S = state::Initial> {
    // Required fields
    issuer: Option<String>,
    audience: Option<Vec<String>>,
    subject: Option<String>,

    // Private and public keys
    private_key: Option<Key>,
    public_key: Option<Key>,
    algorithm: Algorithm,

    // Token settings
    token_duration: Duration,

    // Key resolution
    auto_resolve_keys: bool,
    allow_any_issuer: bool,

    // Required claims
    required_claims: Vec<String>,

    // Custom claims
    custom_claims: MetadataMap,

    // Token file
    token_file: Option<String>,

    // PhantomData to track state
    _state: PhantomData<S>,
}

fn resolve_key(key: &Key) -> String {
    match &key.key {
        KeyData::Data(key) => key.clone(),
        KeyData::File(path) => std::fs::read_to_string(path).expect("error reading key file"),
    }
}

impl Default for JwtBuilder<state::Initial> {
    fn default() -> Self {
        Self {
            issuer: None,
            audience: None,
            subject: None,
            private_key: None,
            public_key: None,
            algorithm: Algorithm::HS256, // Default algorithm
            token_duration: Duration::from_secs(3600), // Default 1 hour
            auto_resolve_keys: false,
            allow_any_issuer: false,
            required_claims: Vec::new(),
            custom_claims: MetadataMap::new(),
            token_file: None,
            _state: PhantomData,
        }
    }
}

// Base implementation for any state
impl<S> JwtBuilder<S> {
    fn build_validation(&self) -> Validation {
        let mut validation = Validation::new(self.algorithm);
        if let Some(audience) = &self.audience {
            tracing::info!(?audience, "Setting audience");
            validation.set_audience(audience);
        }
        if let Some(issuer) = &self.issuer {
            tracing::info!(%issuer, "Setting issuer");
            validation.set_issuer(&[issuer]);
        }

        if !self.required_claims.is_empty() {
            tracing::info!(claims = ?self.required_claims, "Setting required claims");
            validation.set_required_spec_claims(self.required_claims.as_ref());
        }

        validation
    }

    fn build_claims(&self) -> StandardClaims {
        StandardClaims {
            iss: self.issuer.clone(),
            aud: self.audience.clone(),
            sub: self.subject.clone(),
            exp: 0,    // Will be set later
            iat: None, // Will be set later
            nbf: None, // Will be set later
            jti: None, // Will be set later
            custom_claims: self.custom_claims.clone(),
        }
    }
}

// Implementation for the Initial state
impl JwtBuilder<state::Initial> {
    /// Let automatic key resolution work without an issuer: keys are then fetched from
    /// whichever issuer a token names, before the token is verified. Off by default, in
    /// which case `build` fails for `auto_resolve_keys` without an issuer.
    pub fn allow_any_issuer(mut self, allow: bool) -> Self {
        self.allow_any_issuer = allow;
        self
    }

    /// Create a new JWT builder with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the issuer for the JWT tokens.
    pub fn issuer(self, issuer: impl Into<String>) -> Self {
        Self {
            issuer: Some(issuer.into()),
            ..self
        }
    }

    /// Set the audience for the JWT tokens.
    pub fn audience(self, audience: &[impl Into<String> + Clone]) -> Self {
        Self {
            audience: Some(audience.iter().map(|a| a.clone().into()).collect()),
            ..self
        }
    }

    /// Set the subject for the JWT tokens.
    pub fn subject(self, subject: impl Into<String>) -> Self {
        Self {
            subject: Some(subject.into()),
            ..self
        }
    }

    /// Require exp (claims expiration) in the JWT.
    pub fn require_exp(self) -> Self {
        let mut required_claims = self.required_claims.clone();
        required_claims.push("exp".to_string());
        Self {
            required_claims,
            ..self
        }
    }

    /// Require nbf (not before) in the JWT.
    pub fn require_nbf(self) -> Self {
        let mut required_claims = self.required_claims.clone();
        required_claims.push("nbf".to_string());
        Self {
            required_claims,
            ..self
        }
    }

    /// Require aud (audience) in the JWT.
    pub fn require_aud(self) -> Self {
        let mut required_claims = self.required_claims.clone();
        required_claims.push("aud".to_string());
        Self {
            required_claims,
            ..self
        }
    }

    /// Require iss (issuer) in the JWT.
    pub fn require_iss(self) -> Self {
        let mut required_claims = self.required_claims.clone();
        required_claims.push("iss".to_string());
        Self {
            required_claims,
            ..self
        }
    }

    /// Require sub (subject) in the JWT.
    pub fn require_sub(self) -> Self {
        let mut required_claims = self.required_claims.clone();
        required_claims.push("sub".to_string());
        Self {
            required_claims,
            ..self
        }
    }

    /// Set the private key and transition to WithPrivateKey state.
    pub fn private_key(self, key: &Key) -> JwtBuilder<state::WithPrivateKey> {
        JwtBuilder::<state::WithPrivateKey> {
            issuer: self.issuer,
            audience: self.audience,
            subject: self.subject,
            private_key: Some(key.clone()),
            public_key: None,
            algorithm: key.algorithm,
            token_duration: self.token_duration,
            auto_resolve_keys: self.auto_resolve_keys,
            allow_any_issuer: self.allow_any_issuer,
            required_claims: self.required_claims,
            custom_claims: self.custom_claims,
            token_file: None,
            _state: PhantomData,
        }
    }

    /// Set the public key and transition to WithPublicKey state.
    pub fn public_key(self, key: &Key) -> JwtBuilder<state::WithPublicKey> {
        JwtBuilder::<state::WithPublicKey> {
            issuer: self.issuer,
            audience: self.audience,
            subject: self.subject,
            private_key: None,
            public_key: Some(key.clone()),
            algorithm: key.algorithm,
            token_duration: self.token_duration,
            auto_resolve_keys: self.auto_resolve_keys,
            allow_any_issuer: self.allow_any_issuer,
            required_claims: self.required_claims,
            custom_claims: self.custom_claims,
            token_file: None,
            _state: PhantomData,
        }
    }

    /// Enable automatic key resolution and transition to WithPublicKey state.
    pub fn auto_resolve_keys(self, enable: bool) -> JwtBuilder<state::WithPublicKey> {
        JwtBuilder::<state::WithPublicKey> {
            issuer: self.issuer,
            audience: self.audience,
            subject: self.subject,
            private_key: None,
            public_key: None,
            algorithm: self.algorithm,
            token_duration: self.token_duration,
            auto_resolve_keys: enable,
            allow_any_issuer: self.allow_any_issuer,
            required_claims: self.required_claims,
            custom_claims: self.custom_claims,
            token_file: None,
            _state: PhantomData,
        }
    }

    pub fn token_file(self, token_file: impl Into<String>) -> JwtBuilder<state::WithToken> {
        JwtBuilder::<state::WithToken> {
            issuer: self.issuer,
            audience: self.audience,
            subject: self.subject,
            private_key: self.private_key,
            public_key: self.public_key,
            algorithm: self.algorithm,
            token_duration: self.token_duration,
            auto_resolve_keys: self.auto_resolve_keys,
            allow_any_issuer: self.allow_any_issuer,
            required_claims: self.required_claims,
            custom_claims: self.custom_claims,
            token_file: Some(token_file.into()),
            _state: PhantomData,
        }
    }
}

// Implementation for the RequiredInfo state
impl JwtBuilder<state::WithPrivateKey> {
    /// Set the token duration in seconds.
    pub fn token_duration(self, duration: Duration) -> Self {
        Self {
            token_duration: duration,
            ..self
        }
    }

    /// Set custom claims
    pub fn custom_claims(self, claims: MetadataMap) -> Self {
        Self {
            custom_claims: claims,
            ..self
        }
    }

    fn build_internal(key: &Key) -> Result<EncodingKey, AuthError> {
        // JWK are not supported as encoding keys
        if key.format == KeyFormat::Jwk {
            return Err(AuthError::JwtJwkFormatNotSupportedForEncoding);
        }

        let key_str = resolve_key(key);
        match key.algorithm {
            Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512 => {
                Ok(EncodingKey::from_secret(key_str.as_bytes()))
            }
            Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512 => {
                // PEM-encoded private key
                {
                    let ek = EncodingKey::from_rsa_pem(key_str.as_bytes())?;
                    Ok(ek)
                }
            }
            Algorithm::ES256 | Algorithm::ES384 => {
                // PEM-encoded EC private key
                let ek = EncodingKey::from_ec_pem(key_str.as_bytes())?;
                Ok(ek)
            }
            Algorithm::EdDSA => {
                // PEM-encoded EdDSA private key
                let ek = EncodingKey::from_ed_pem(key_str.as_bytes())?;
                Ok(ek)
            }
        }
    }

    /// Transition to the final state after setting required information.
    pub fn build(self) -> Result<SignerJwt, AuthError> {
        // Set up validation
        let validation = self.build_validation();

        // Create encoding key, either from file or from inline PEM
        let key = Self::build_internal(self.private_key.as_ref().unwrap())?;

        // Transform it to Arc
        let encoding_key = Arc::new(RwLock::new(key));

        // Create a signer
        let signer = SignerJwt::new(self.build_claims(), self.token_duration, validation)?
            .with_encoding_key(encoding_key.clone());

        // If the private key is a file, setup also a file watcher for it
        let signer = match &self.private_key.as_ref().unwrap().key {
            KeyData::File(path) => {
                // If the key is a file, we need to set up a file watcher
                let encoding_key_clone = encoding_key.clone();
                let key_clone = self.private_key.clone().unwrap();
                let mut w = FileWatcher::create_watcher(move |_file: &str| {
                    let new_key =
                        Self::build_internal(&key_clone).expect("error processing new key");
                    *encoding_key_clone.as_ref().write() = new_key;
                });
                w.add_file(path).expect("error adding file to the watcher");

                signer.with_watcher(w)
            }
            _ => signer,
        };

        // Return the signer
        Ok(signer)
    }
}

enum DecodingKeyInternal {
    DecKey(DecodingKey),
    Jwks(JwkSet),
}

// Implementation for the WithPublicKey state
impl JwtBuilder<state::WithPublicKey> {
    fn build_internal(key: &Key) -> Result<DecodingKeyInternal, AuthError> {
        let key_str = resolve_key(key);

        match &key.format {
            KeyFormat::Pem => {
                // Use public key for verification
                match key.algorithm {
                    Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512 => Ok(
                        DecodingKeyInternal::DecKey(DecodingKey::from_secret(key_str.as_bytes())),
                    ),
                    Algorithm::RS256
                    | Algorithm::RS384
                    | Algorithm::RS512
                    | Algorithm::PS256
                    | Algorithm::PS384
                    | Algorithm::PS512 => {
                        // PEM-encoded public key
                        let ret = DecodingKey::from_rsa_pem(key_str.as_bytes())?;
                        Ok(DecodingKeyInternal::DecKey(ret))
                    }
                    Algorithm::ES256 | Algorithm::ES384 => {
                        // PEM-encoded EC public key
                        let ret = DecodingKey::from_ec_pem(key_str.as_bytes())?;
                        Ok(DecodingKeyInternal::DecKey(ret))
                    }
                    Algorithm::EdDSA => {
                        // PEM-encoded EdDSA public key
                        let ret = DecodingKey::from_ed_pem(key_str.as_bytes())?;
                        Ok(DecodingKeyInternal::DecKey(ret))
                    }
                }
            }
            KeyFormat::Jwk => {
                // JWK format
                let jwk: Jwk = serde_json::from_str(&resolve_key(key))?;
                let ret = DecodingKey::from_jwk(&jwk)?;
                Ok(DecodingKeyInternal::DecKey(ret))
            }
            KeyFormat::Jwks => {
                // JWKS format
                let jwk_set: JwkSet = serde_json::from_str(&resolve_key(key))?;

                Ok(DecodingKeyInternal::Jwks(jwk_set))
            }
        }
    }

    /// Transition to the final state after setting required information.
    pub fn build(self) -> Result<VerifierJwt, AuthError> {
        // Set up validation
        let validation = self.build_validation();

        let verifier = VerifierJwt::new(self.build_claims(), self.token_duration, validation)?;

        // Autoresolver is enabled
        if self.auto_resolve_keys {
            // Without an issuer of its own, the verifier would fetch keys from whichever
            // issuer a token names: that has to be asked for.
            if self.issuer.is_none() && !self.allow_any_issuer {
                return Err(AuthError::JwtAutoResolveNeedsIssuer);
            }
            return Ok(verifier.with_key_resolver(KeyResolver::new()));
        }

        // Create encoding key, either from file or from inline PEM
        let key = Self::build_internal(self.public_key.as_ref().unwrap())?;

        match key {
            DecodingKeyInternal::DecKey(key) => {
                // Transform it to Arc
                let decoding_key = Arc::new(RwLock::new(key));

                // Create a verifier
                let verifier = verifier.with_decoding_key(decoding_key.clone());

                // If the public key is a file, setup also a file watcher for it
                let verifier = match &self.public_key.as_ref().unwrap().key {
                    KeyData::File(path) => {
                        // If the key is a file, we need to set up a file watcher
                        let decoding_key_clone = decoding_key.clone();
                        let key_clone = self.public_key.clone().unwrap();
                        let mut w = FileWatcher::create_watcher(move |_file: &str| {
                            let new_key =
                                Self::build_internal(&key_clone).expect("error processing new key");
                            *decoding_key_clone.as_ref().write() = match new_key {
                                DecodingKeyInternal::DecKey(key) => key,
                                _ => panic!("Expected DecodingKey, got Jwks"),
                            };
                        });
                        w.add_file(path).expect("error adding file to the watcher");

                        verifier.with_watcher(w)
                    }
                    _ => verifier,
                };

                Ok(verifier)
            }
            DecodingKeyInternal::Jwks(jwk_set) => {
                // Create key resolver with the JWKS
                let resolver = KeyResolver::with_jwks(jwk_set);

                // Use JWKS for verification
                Ok(verifier.with_key_resolver(resolver))
            }
        }
    }
}

// Implementation for the WithToken state
impl JwtBuilder<state::WithToken> {
    fn read_token_file(file: &str) -> Result<String, AuthError> {
        let content = std::fs::read_to_string(file).map_err(AuthError::TokenFileRead)?;
        let token = content.trim().to_owned();
        if token.is_empty() {
            return Err(AuthError::TokenFileEmpty);
        }
        Ok(token)
    }

    /// Reload the token, keeping the current one if the file has no usable token.
    fn reload_token_file(file: &str, current: &RwLock<String>) {
        match Self::read_token_file(file) {
            Ok(token) => *current.write() = token,
            Err(e) => tracing::warn!(
                %file,
                error = %e.chain(),
                "failed to reload static JWT token, keeping the previous one"
            ),
        }
    }

    /// Transition to the final state after setting required information.
    pub fn build(self) -> Result<StaticTokenProvider, AuthError> {
        // Setup file watcher
        let token_file = self.token_file.as_ref().unwrap();
        let static_token = Arc::new(RwLock::new(Self::read_token_file(token_file)?));

        let token_clone = static_token.clone();
        let mut w = FileWatcher::create_watcher(move |file: &str| {
            Self::reload_token_file(file, &token_clone);
        });
        w.add_file(token_file)?;

        // Create new Jwt instance
        Ok(SignerJwt::new(
            self.build_claims(),               // not used
            std::time::Duration::from_secs(0), // not used
            self.build_validation(),           // not used
        )?
        .with_static_token(static_token)
        .with_watcher(w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::TokenProvider;
    use crate::traits::{Signer, Verifier};
    use serde::{Deserialize, Serialize};
    use std::env;
    use std::fs;
    use std::fs::File;
    use std::io::Write;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process;
    use std::time::SystemTime;
    use std::time::UNIX_EPOCH;

    use slim_config::tls::provider::initialize_crypto_provider;

    fn temp_file_path(prefix: &str) -> PathBuf {
        let mut path = env::temp_dir();
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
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

    fn delete_file(file_path: &Path) {
        let _ = fs::remove_file(file_path);
    }

    #[test]
    fn test_jwt_builder_basic() {
        let jwt = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("test-key".to_string()),
            })
            .build()
            .unwrap();

        let claims = jwt.create_claims();

        assert_eq!(claims.iss.unwrap(), "test-issuer");
        assert_eq!(claims.aud.unwrap(), &["test-audience"]);
        assert_eq!(claims.sub.unwrap(), "test-subject");
    }

    #[tokio::test]
    async fn test_jwt_builder_basic_key_from_file() {
        // crate file
        let file_path = temp_file_path("key_file_builder");
        create_file(&file_path, "tesk-key").expect("failed to create file");
        let file_name = file_path.to_string_lossy().to_string();

        // create jwt builder
        let jwt = JwtBuilder::new()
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

        let claims = jwt.create_claims();

        assert_eq!(claims.iss.unwrap(), "test-issuer");
        assert_eq!(claims.aud.unwrap(), &["test-audience"]);
        assert_eq!(claims.sub.unwrap(), "test-subject");

        delete_file(&file_path);
    }

    #[tokio::test]
    async fn test_jwt_builder_sign_verify() {
        // Using the explicit state machine
        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("test-key".to_string()),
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
                key: KeyData::Data("test-key".to_string()),
            })
            .build()
            .unwrap();

        let claims = signer.create_claims();
        let token = signer.sign(&claims).unwrap();
        let verified: crate::traits::StandardClaims = verifier.get_claims(&token).unwrap();

        assert_eq!(verified.iss.unwrap(), "test-issuer");
        assert_eq!(verified.aud.unwrap(), &["test-audience"]);
        assert_eq!(verified.sub.unwrap(), "test-subject");
    }

    #[tokio::test]
    async fn test_jwt_builder_custom_claims() {
        #[derive(Debug, Serialize, Deserialize, PartialEq)]
        struct CustomClaims {
            iss: String,
            aud: Vec<String>,
            sub: String,
            exp: u64,
            role: String,
        }

        let signer = JwtBuilder::new()
            .issuer("test-issuer")
            .audience(&["test-audience"])
            .subject("test-subject")
            .private_key(&Key {
                algorithm: Algorithm::HS512,
                format: KeyFormat::Pem,
                key: KeyData::Data("test-key".to_string()),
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
                key: KeyData::Data("test-key".to_string()),
            })
            .build()
            .unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let custom_claims = CustomClaims {
            iss: "test-issuer".to_string(),
            aud: vec!["test-audience".to_string()],
            sub: "test-subject".to_string(),
            exp: now + 3600,
            role: "admin".to_string(),
        };

        let token = signer.sign(&custom_claims).unwrap();
        let verified: CustomClaims = verifier.get_claims(&token).unwrap();

        assert_eq!(verified, custom_claims);
    }

    #[test]
    fn test_jwt_builder_auto_resolve_keys() {
        // Set crypto provider
        initialize_crypto_provider();

        // Using state machine with direct transition
        let jwt = JwtBuilder::new()
            .issuer("https://example.com")
            .audience(&["test-audience"])
            .subject("test-subject")
            .auto_resolve_keys(true)
            .build();
        assert!(jwt.is_ok());
    }

    #[test]
    fn test_jwt_builder_auto_resolve_keys_needs_an_issuer() {
        initialize_crypto_provider();

        let without_issuer = || {
            JwtBuilder::new()
                .audience(&["test-audience"])
                .subject("test-subject")
        };
        assert!(matches!(
            without_issuer().auto_resolve_keys(true).build(),
            Err(AuthError::JwtAutoResolveNeedsIssuer)
        ));
        assert!(
            without_issuer()
                .allow_any_issuer(true)
                .auto_resolve_keys(true)
                .build()
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_static_token_provider_trims_file_on_load_and_reload() {
        // Set crypto provider
        initialize_crypto_provider();

        let file_path = temp_file_path("token");
        create_file(&file_path, "initial-token\n").unwrap();
        let file_name = file_path.to_string_lossy().to_string();

        let provider = JwtBuilder::new()
            .issuer("https://example.com")
            .audience(&["test-audience"])
            .subject("test-subject")
            .token_file(&file_name)
            .build()
            .unwrap();

        assert_eq!(provider.get_token().unwrap(), "initial-token");

        create_file(&file_path, " \trotated-token \r\n").unwrap();
        let reload = tokio::time::timeout(Duration::from_secs(5), async {
            while provider.get_token().unwrap() != "rotated-token" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;

        drop(provider);
        delete_file(&file_path);
        reload.expect("file watcher did not load the trimmed token");
    }

    #[tokio::test]
    async fn initialize_static_token_provider() {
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
        let token = Arc::new(RwLock::new("header.payload.sig".to_string()));
        let mut static_provider: StaticTokenProvider = jwt.with_static_token(token);
        let _ = static_provider.initialize().await; // no-op
        let token = static_provider.get_token().unwrap(); // may not be a valid JWT; only presence matters here
        assert_eq!(token, "header.payload.sig");
    }

    #[test]
    fn test_reload_keeps_previous_token_on_missing_or_empty_file() {
        let path = temp_file_path("token_reload");
        let name = path.to_string_lossy().to_string();
        let token = RwLock::new("initial-token".to_string());
        let reload = || JwtBuilder::<state::WithToken>::reload_token_file(&name, &token);

        reload(); // missing file
        assert_eq!(*token.read(), "initial-token");

        for content in ["", " \r\n"] {
            create_file(&path, content).unwrap();
            reload();
            assert_eq!(*token.read(), "initial-token");
        }

        create_file(&path, "rotated-token\n").unwrap();
        reload();
        assert_eq!(*token.read(), "rotated-token");
        delete_file(&path);
    }

    #[tokio::test]
    async fn test_token_watcher_survives_failed_reloads() {
        initialize_crypto_provider();
        let path = temp_file_path("token_watcher");
        create_file(&path, "initial-token").unwrap();
        let provider = JwtBuilder::new()
            .token_file(path.to_string_lossy().to_string())
            .build()
            .unwrap();

        // Invalid UTF-8 is a read error, which used to kill the watcher task.
        for bad in [b"\xff\xfe".as_slice(), b" \n".as_slice()] {
            fs::write(&path, bad).unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(provider.get_token().unwrap(), "initial-token");
        }

        create_file(&path, "rotated-token").unwrap();
        let reload = tokio::time::timeout(Duration::from_secs(5), async {
            while provider.get_token().unwrap() != "rotated-token" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;

        drop(provider);
        delete_file(&path);
        reload.expect("watcher stopped after a failed reload");
    }
}
