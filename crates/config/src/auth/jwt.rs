// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use duration_string::DurationString;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use slim_auth::builder::JwtBuilder;

use std::path::PathBuf;

use crate::auth::ConfigAuthError;
use slim_auth::errors::AuthError;
use slim_auth::identity_binding::IdentityBinding;

use super::{ClientAuthenticator, PolicyConfig, ServerAuthenticator};
use slim_auth::jwt::{Key, SignerJwt, VerifierJwt};
use slim_auth::jwt_middleware::{AddJwtLayer, PolicyCheckLayer, ValidateJwtLayer};
use slim_auth::metadata::MetadataMap;
use tower_layer::Stack;

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
pub struct Claims {
    /// JWT audience
    #[serde(alias = "aud", alias = "audiences")]
    audience: Option<Vec<String>>,

    /// JWT Issuer
    #[serde(alias = "iss")]
    issuer: Option<String>,

    /// JWT Subject
    #[serde(alias = "sub")]
    subject: Option<String>,

    // Other claims
    #[serde(default)]
    custom_claims: Option<MetadataMap>,
}

impl Claims {
    /// Create a new Claims
    pub fn new(
        audience: Option<Vec<String>>,
        issuer: Option<String>,
        subject: Option<String>,
        custom_claims: Option<MetadataMap>,
    ) -> Self {
        Claims {
            audience,
            issuer,
            subject,
            custom_claims,
        }
    }

    pub fn with_audience(self, audience: &[impl Into<String> + Clone]) -> Self {
        Claims {
            audience: Some(audience.iter().map(|a| a.clone().into()).collect()),
            ..self
        }
    }

    pub fn with_issuer(self, issuer: impl Into<String>) -> Self {
        Claims {
            issuer: Some(issuer.into()),
            ..self
        }
    }

    pub fn with_subject(self, subject: impl Into<String>) -> Self {
        Claims {
            subject: Some(subject.into()),
            ..self
        }
    }

    pub fn with_custom_claims(self, custom_claims: MetadataMap) -> Self {
        Claims {
            custom_claims: Some(custom_claims),
            ..self
        }
    }

    /// Get the audience
    pub fn audience(&self) -> &Option<Vec<String>> {
        &self.audience
    }

    /// Get the issuer
    pub fn issuer(&self) -> &Option<String> {
        &self.issuer
    }

    /// Get the subject
    pub fn subject(&self) -> &Option<String> {
        &self.subject
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
#[serde(rename_all = "lowercase", tag = "type")]
pub enum JwtKey {
    Encoding(Key),
    Decoding(Key),
    Autoresolve,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, JsonSchema)]
pub struct Config {
    /// Claims
    #[serde(default)]
    claims: Claims,

    /// JWT Duration (will become exp: now() + duration)
    #[serde(default = "default_duration")]
    #[schemars(with = "String")]
    duration: DurationString,

    /// One of: `encoding`, `decoding`, or `autoresolve`
    /// Encoding key is used for signing JWTs (client-side).
    /// Decoding key is used for verifying JWTs (server-side).
    /// Autoresolve fetches the keys of the issuer (`claims.issuer`) from its JWKS
    /// endpoint, and needs that issuer to be set unless `allow_any_issuer` is.
    key: JwtKey,

    /// For `autoresolve` without `claims.issuer`: fetch keys from whichever issuer a
    /// token names, before the token is verified. Any sender can then make the node
    /// send a request to a URL of its choosing. Defaults to `false`, in which case a
    /// verifier with `autoresolve` and no issuer is an error.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_any_issuer: bool,

    /// Optional policy evaluated against JWT claims on every authenticated request.
    /// Absent means all authenticated requests are allowed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<PolicyConfig>,

    /// For a decoding key that is a list of peer keys (a JWKS where each key is
    /// one peer's): whether a token's `sub` must be the `kid`, or the `did:key`,
    /// of the key that signed it. `off`, `warn` or `enforce`; absent means not
    /// checked, as for an identity provider's keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject_binding: Option<IdentityBinding>,

    /// Not a setting of the file format: only the identities whose members outlive their
    /// tokens set it. See [`Config::with_lapsed_members`].
    #[serde(skip)]
    #[schemars(skip)]
    lapsed_members: bool,
}

fn default_duration() -> DurationString {
    Duration::from_secs(3600).into()
}

impl Config {
    /// Create a new Config
    pub fn new(claims: Claims, duration: Duration, key: JwtKey) -> Self {
        Config {
            claims,
            duration: duration.into(),
            key,
            policy: None,
            subject_binding: None,
            lapsed_members: false,
            allow_any_issuer: false,
        }
    }

    /// Let `autoresolve` work without `claims.issuer`; see the field.
    pub fn with_allow_any_issuer(mut self, allow: bool) -> Self {
        self.allow_any_issuer = allow;
        self
    }

    /// Set an inline Rego policy evaluated against JWT claims on every request
    pub fn with_rego_policy(mut self, text: impl Into<String>) -> Self {
        self.policy = Some(PolicyConfig::Rego(text.into()));
        self
    }

    /// Set a path to a `.rego` file read at server startup
    pub fn with_rego_policy_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.policy = Some(PolicyConfig::RegoFile(path.into()));
        self
    }

    /// Set a CEL expression evaluated against JWT claims on every request
    pub fn with_cel_policy(mut self, expression: impl Into<String>) -> Self {
        self.policy = Some(PolicyConfig::Cel(expression.into()));
        self
    }

    /// Hold each token's `sub` to the peer key that signed it; see the field.
    pub fn with_subject_binding(mut self, mode: IdentityBinding) -> Self {
        self.subject_binding = Some(mode);
        self
    }

    /// Have the verifier take an expired token as the credential of a member that a group
    /// admitted earlier, for an identity that outlives its tokens (a `did:key`). Only
    /// applies to a decoding key. See [`VerifierJwt::with_lapsed_members`].
    pub fn with_lapsed_members(mut self) -> Self {
        self.lapsed_members = true;
        self
    }

    /// Set claims
    pub fn with_claims(self, claims: Claims) -> Self {
        Config { claims, ..self }
    }

    /// Set key
    pub fn with_key(self, key: JwtKey) -> Self {
        Config { key, ..self }
    }

    /// Get the claims
    pub fn claims(&self) -> &Claims {
        &self.claims
    }

    /// Get the key
    pub fn key(&self) -> &JwtKey {
        &self.key
    }

    /// How a token's `sub` is held to the peer key that signed it, if at all.
    pub fn subject_binding(&self) -> Option<IdentityBinding> {
        self.subject_binding
    }

    /// Get the duration
    pub fn duration(&self) -> Duration {
        *self.duration
    }

    fn custom_claims(&self) -> MetadataMap {
        self.claims.custom_claims.clone().unwrap_or_default()
    }

    /// Internal helper to build a base JwtBuilder with configured standard claims.
    fn jwt_builder(&self) -> JwtBuilder {
        let mut builder = JwtBuilder::new().allow_any_issuer(self.allow_any_issuer);
        if let Some(issuer) = &self.claims().issuer {
            builder = builder.issuer(issuer);
        }
        if let Some(audience) = &self.claims().audience {
            builder = builder.audience(audience);
        }
        if let Some(subject) = &self.claims().subject {
            builder = builder.subject(subject);
        }
        builder
    }

    /// Build and return a SignerJwt from this configuration.
    /// Returns an error if the configuration does not contain an encoding key.
    pub fn get_provider(&self) -> Result<SignerJwt, AuthError> {
        match self.key() {
            JwtKey::Encoding(key) => {
                let custom_claims = self.custom_claims();
                self.jwt_builder()
                    .private_key(key)
                    .token_duration(self.duration())
                    .custom_claims(custom_claims)
                    .build()
            }
            _ => Err(AuthError::JwtMissingPrivateKey),
        }
    }

    /// Build and return a VerifierJwt from this configuration.
    /// Returns an error if neither a decoding key nor autoresolve=true are configured.
    pub fn get_verifier(&self) -> Result<VerifierJwt, AuthError> {
        match self.key() {
            JwtKey::Decoding(key) => {
                let mut verifier = self.jwt_builder().public_key(key).build()?;
                if let Some(mode) = self.subject_binding {
                    verifier = verifier.with_subject_binding(mode);
                }
                if self.lapsed_members {
                    verifier = verifier.with_lapsed_members();
                }
                Ok(verifier)
            }
            JwtKey::Autoresolve => self.jwt_builder().auto_resolve_keys(true).build(),
            _ => Err(AuthError::JwtMissingDecodingKeyOrKeyResolver),
        }
    }
}

// Using the JWT middleware from jwt_middleware.rs

impl ClientAuthenticator for Config {
    // Associated types
    type ClientLayer = AddJwtLayer<SignerJwt>;

    fn get_client_layer(&self) -> Result<Self::ClientLayer, ConfigAuthError> {
        let signer = self.get_provider()?;
        Ok(AddJwtLayer::new(signer))
    }
}

impl<Response> ServerAuthenticator<Response> for Config
where
    Response: Default + Send + 'static,
{
    // Associated types
    type ServerLayer = Stack<PolicyCheckLayer, ValidateJwtLayer<MetadataMap, VerifierJwt>>;

    fn get_server_layer(&self) -> Result<Self::ServerLayer, ConfigAuthError> {
        self.server_layer(self.get_verifier()?)
    }
}

impl Config {
    fn server_layer(
        &self,
        verifier: VerifierJwt,
    ) -> Result<Stack<PolicyCheckLayer, ValidateJwtLayer<MetadataMap, VerifierJwt>>, ConfigAuthError>
    {
        let jwt_layer = ValidateJwtLayer::new(verifier, self.custom_claims());
        let policy_layer = match &self.policy {
            None => PolicyCheckLayer::none(),
            Some(PolicyConfig::Rego(text)) => PolicyCheckLayer::rego(text)?,
            Some(PolicyConfig::RegoFile(path)) => PolicyCheckLayer::rego_file(path)?,
            Some(PolicyConfig::Cel(expr)) => PolicyCheckLayer::cel(expr)?,
        };
        Ok(Stack::new(policy_layer, jwt_layer))
    }

    /// Like [`ServerAuthenticator::get_server_layer`], but initializes the verifier
    /// first, which fetches the configured issuer's signing keys. Verification only
    /// reads cached keys, so a server that skips this rejects requests until a background
    /// fetch has filled the cache.
    pub async fn get_initialized_server_layer(
        &self,
    ) -> Result<Stack<PolicyCheckLayer, ValidateJwtLayer<MetadataMap, VerifierJwt>>, ConfigAuthError>
    {
        let mut verifier = self.get_verifier()?;
        slim_auth::traits::Verifier::initialize(&mut verifier).await?;
        self.server_layer(verifier)
    }
}

// tests
#[cfg(test)]
mod tests {
    use crate::testutils::tower_service::{Body, HeaderCheckService};
    use crate::tls::provider::initialize_crypto_provider;
    use http::{Response, StatusCode};
    use serde_json;
    use slim_auth::jwt::Algorithm;
    use slim_auth::jwt::KeyData;
    use slim_auth::jwt::KeyFormat;
    use slim_auth::metadata::MetadataMap;
    use slim_auth::traits::{Signer, StandardClaims, Verifier};
    use tower::{Service, ServiceBuilder};

    use super::*;

    fn hs256_encoding_key() -> JwtKey {
        JwtKey::Encoding(Key {
            algorithm: Algorithm::HS256,
            format: KeyFormat::Pem,
            key: KeyData::Data("policy-test-secret".to_string()),
        })
    }

    fn hs256_decoding_key() -> JwtKey {
        JwtKey::Decoding(Key {
            algorithm: Algorithm::HS256,
            format: KeyFormat::Pem,
            key: KeyData::Data("policy-test-secret".to_string()),
        })
    }

    fn token_with_groups(groups: Vec<&str>) -> String {
        let mut custom = MetadataMap::new();
        custom.insert("groups", groups);
        let cfg = Config::new(
            Claims::new(None, None, None, Some(custom)),
            Duration::from_secs(3600),
            hs256_encoding_key(),
        );
        cfg.get_provider().unwrap().sign_standard_claims().unwrap()
    }

    #[test]
    fn test_config() {
        let claims = Claims {
            audience: Some(vec!["audience".to_string()]),
            issuer: Some("issuer".to_string()),
            subject: Some("subject".to_string()),
            custom_claims: None,
        };

        let key = JwtKey::Encoding(Key {
            algorithm: Algorithm::HS256,
            format: KeyFormat::Pem,
            key: KeyData::Data("test-key".to_string()),
        });

        let config = Config::new(claims.clone(), Duration::from_secs(3600), key);

        assert_eq!(config.claims(), &claims);
        assert_eq!(config.duration, Duration::from_secs(3600));
    }

    #[tokio::test]
    async fn test_authenticator() {
        let claims = Claims {
            audience: Some(vec!["audience".to_string()]),
            issuer: Some("issuer".to_string()),
            subject: Some("subject".to_string()),
            custom_claims: None,
        };

        let encoding_key = JwtKey::Encoding(Key {
            algorithm: Algorithm::HS256,
            format: KeyFormat::Pem,
            key: KeyData::Data("test-key".to_string()),
        });

        let decoding_key = JwtKey::Decoding(Key {
            algorithm: Algorithm::HS256,
            format: KeyFormat::Pem,
            key: KeyData::Data("test-key".to_string()),
        });

        let client_config = Config::new(claims.clone(), Duration::from_secs(3600), encoding_key);
        let server_config = Config::new(claims.clone(), Duration::from_secs(3600), decoding_key);

        // Construct a client service that adds a JWT token
        let _client = ServiceBuilder::new()
            .layer(client_config.get_client_layer().unwrap())
            .service(HeaderCheckService);

        // Construct a server service that verifies the JWT token
        let _server = ServiceBuilder::new()
            .layer(
                <Config as ServerAuthenticator<Response<Body>>>::get_server_layer(&server_config)
                    .unwrap(),
            )
            .service(HeaderCheckService);
    }

    #[test]
    fn subject_binding_is_read_from_config_and_absent_by_default() {
        let json = r#"{ "key": { "type": "autoresolve" }, "subject_binding": "enforce" }"#;
        let cfg: Config = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.subject_binding(), Some(IdentityBinding::Enforce));

        let json = r#"{ "key": { "type": "autoresolve" } }"#;
        let cfg: Config = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.subject_binding(), None);
    }

    #[test]
    fn test_jwt_config_valid_duration_deserialize() {
        // Use autoresolve to avoid specifying key details
        let json = r#"{
            "duration": "1h2m3s",
            "key": { "type": "autoresolve" }
        }"#;
        let cfg: Config = serde_json::from_str(json).expect("valid duration should deserialize");
        assert_eq!(cfg.duration, Duration::from_secs(3600 + 120 + 3));

        let json = r#"{
            "duration": "750ms",
            "key": { "type": "autoresolve" }
        }"#;
        let cfg: Config = serde_json::from_str(json).expect("millis duration should deserialize");
        assert_eq!(cfg.duration, Duration::from_millis(750));
    }

    #[test]
    fn test_jwt_config_invalid_duration_deserialize() {
        let cases = [
            r#"{ "duration": "abc", "key": { "type": "autoresolve" } }"#,
            r#"{ "duration": "10x", "key": { "type": "autoresolve" } }"#,
            r#"{ "duration": "-5s", "key": { "type": "autoresolve" } }"#,
        ];
        for js in cases {
            let res: Result<Config, _> = serde_json::from_str(js);
            assert!(res.is_err(), "expected error for json: {}", js);
        }
    }

    #[test]
    fn test_jwt_config_duration_roundtrip() {
        let cfg = Config::new(
            Claims::default(),
            Duration::from_secs(125),
            JwtKey::Autoresolve,
        );
        let ser = serde_json::to_string(&cfg).expect("serialize");
        let de: Config = serde_json::from_str(&ser).expect("deserialize");
        assert_eq!(de.duration, Duration::from_secs(125));
    }

    #[test]
    fn test_get_signer_ok() {
        let cfg = Config::new(
            Claims::default(),
            Duration::from_secs(60),
            JwtKey::Encoding(Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-signing-key".to_string()),
            }),
        );
        let signer = cfg.get_provider();
        assert!(
            signer.is_ok(),
            "expected signer to be created: {:?}",
            signer.err()
        );
    }

    #[test]
    fn test_signed_token_lifetime_follows_duration() {
        let duration = Duration::from_secs(120);
        let token = Config::new(Claims::default(), duration, hs256_encoding_key())
            .get_provider()
            .unwrap()
            .sign_standard_claims()
            .unwrap();
        let verifier = Config::new(Claims::default(), duration, hs256_decoding_key())
            .get_verifier()
            .unwrap();
        let claims: StandardClaims = verifier.get_claims(&token).unwrap();
        assert_eq!(claims.exp - claims.iat.unwrap(), duration.as_secs());
    }

    #[test]
    fn test_get_signer_err_with_decoding_key() {
        let cfg = Config::new(
            Claims::default(),
            Duration::from_secs(60),
            JwtKey::Decoding(Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("verification-key".to_string()),
            }),
        );
        let signer = cfg.get_provider();
        assert!(
            signer.is_err(),
            "expected error when using decoding key for signer"
        );
    }

    #[test]
    fn test_get_verifier_ok_with_decoding_key() {
        let cfg = Config::new(
            Claims::default(),
            Duration::from_secs(60),
            JwtKey::Decoding(Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("verification-key".to_string()),
            }),
        );
        let verifier = cfg.get_verifier();
        assert!(
            verifier.is_ok(),
            "expected verifier to be created: {:?}",
            verifier.err()
        );
    }

    #[test]
    fn test_get_verifier_ok_with_autoresolve() {
        // init crypto provider first
        initialize_crypto_provider();
        let cfg = Config::new(
            Claims::default().with_issuer("https://issuer.example.com"),
            Duration::from_secs(60),
            JwtKey::Autoresolve,
        );
        let verifier = cfg.get_verifier();
        assert!(
            verifier.is_ok(),
            "expected verifier with autoresolve: {:?}",
            verifier.err()
        );
    }

    /// Automatic key resolution without an issuer would fetch from whichever issuer a
    /// token names, so it is an error unless `allow_any_issuer` asks for it.
    #[test]
    fn test_autoresolve_needs_an_issuer_or_allow_any_issuer() {
        initialize_crypto_provider();
        let cfg = Config::new(
            Claims::default(),
            Duration::from_secs(60),
            JwtKey::Autoresolve,
        );
        assert!(matches!(
            cfg.get_verifier(),
            Err(AuthError::JwtAutoResolveNeedsIssuer)
        ));
        assert!(cfg.with_allow_any_issuer(true).get_verifier().is_ok());
    }

    #[test]
    fn test_allow_any_issuer_is_read_from_the_config() {
        initialize_crypto_provider();
        let cfg: Config = serde_json::from_str(
            r#"{ "key": { "type": "autoresolve" }, "allow_any_issuer": true }"#,
        )
        .unwrap();
        assert!(cfg.get_verifier().is_ok());
        let cfg: Config = serde_json::from_str(r#"{ "key": { "type": "autoresolve" } }"#).unwrap();
        assert!(cfg.get_verifier().is_err());
    }

    #[test]
    fn test_server_layer_with_cel_policy() {
        let cfg = Config::new(
            Claims::default(),
            Duration::from_secs(60),
            JwtKey::Decoding(Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("verification-key".to_string()),
            }),
        )
        .with_cel_policy("\"admin\" in claims.groups");
        assert!(
            <Config as super::ServerAuthenticator<http::Response<Body>>>::get_server_layer(&cfg)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_cel_policy_allows_member_of_group() {
        let token = token_with_groups(vec!["slim-node", "ops"]);
        let server_cfg = Config::new(
            Claims::default(),
            Duration::from_secs(3600),
            hs256_decoding_key(),
        )
        .with_cel_policy("\"slim-node\" in claims.groups");
        let layer =
            <Config as ServerAuthenticator<Response<Body>>>::get_server_layer(&server_cfg).unwrap();
        let mut svc = ServiceBuilder::new()
            .layer(layer)
            .service(HeaderCheckService);

        let req = http::Request::builder()
            .header(http::header::AUTHORIZATION, format!("Bearer {}", token))
            .body(vec![])
            .unwrap();
        assert_eq!(svc.call(req).await.unwrap().status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_cel_policy_rejects_non_member() {
        let token = token_with_groups(vec!["other-group"]);
        let server_cfg = Config::new(
            Claims::default(),
            Duration::from_secs(3600),
            hs256_decoding_key(),
        )
        .with_cel_policy("\"slim-node\" in claims.groups");
        let layer =
            <Config as ServerAuthenticator<Response<Body>>>::get_server_layer(&server_cfg).unwrap();
        let mut svc = ServiceBuilder::new()
            .layer(layer)
            .service(HeaderCheckService);

        let req = http::Request::builder()
            .header(http::header::AUTHORIZATION, format!("Bearer {}", token))
            .body(vec![])
            .unwrap();
        assert_eq!(svc.call(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_rego_policy_allows_member_of_group() {
        let token = token_with_groups(vec!["slim-node", "ops"]);
        let server_cfg =
            Config::new(Claims::default(), Duration::from_secs(3600), hs256_decoding_key())
                .with_rego_policy(
                    "package slim.auth\ndefault allow = false\nallow if \"slim-node\" in input.claims.groups",
                );
        let layer =
            <Config as ServerAuthenticator<Response<Body>>>::get_server_layer(&server_cfg).unwrap();
        let mut svc = ServiceBuilder::new()
            .layer(layer)
            .service(HeaderCheckService);

        let req = http::Request::builder()
            .header(http::header::AUTHORIZATION, format!("Bearer {}", token))
            .body(vec![])
            .unwrap();
        assert_eq!(svc.call(req).await.unwrap().status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_rego_policy_rejects_non_member() {
        let token = token_with_groups(vec!["other-group"]);
        let server_cfg =
            Config::new(Claims::default(), Duration::from_secs(3600), hs256_decoding_key())
                .with_rego_policy(
                    "package slim.auth\ndefault allow = false\nallow if \"slim-node\" in input.claims.groups",
                );
        let layer =
            <Config as ServerAuthenticator<Response<Body>>>::get_server_layer(&server_cfg).unwrap();
        let mut svc = ServiceBuilder::new()
            .layer(layer)
            .service(HeaderCheckService);

        let req = http::Request::builder()
            .header(http::header::AUTHORIZATION, format!("Bearer {}", token))
            .body(vec![])
            .unwrap();
        assert_eq!(svc.call(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn test_get_verifier_err_with_encoding_key() {
        let cfg = Config::new(
            Claims::default(),
            Duration::from_secs(60),
            JwtKey::Encoding(Key {
                algorithm: Algorithm::HS256,
                format: KeyFormat::Pem,
                key: KeyData::Data("secret-signing-key".to_string()),
            }),
        );
        let verifier = cfg.get_verifier();
        assert!(
            verifier.is_err(),
            "expected error when using encoding key for verifier"
        );
    }
}
