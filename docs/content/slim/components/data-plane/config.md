# SLIM Data Plane Configuration

This document provides comprehensive documentation for configuring the SLIM data plane. The configuration is written in YAML format and defines how the data plane runtime, services, authentication, and observability components operate.

This documentation corresponds to the JSON schemas in the SLIM repository:
  
- [Client Configuration Schema](https://github.com/agntcy/slim/blob/main/crates/config/src/schema/client-config.schema.json)
- [Server Configuration Schema](https://github.com/agntcy/slim/blob/main/crates/config/src/schema/server-config.schema.json)

## Configuration Structure Overview

The SLIM configuration file consists of three main sections:

=== "Tracing"
    Observability and logging configuration
    ```yaml
    tracing:
      log_level: info
      opentelemetry:
        enabled: true
    ```

=== "Runtime"
    Runtime behavior configuration
    ```yaml
    runtime:
      n_cores: 0
      drain_timeout: "10s"
    ```

=== "Services"
    Services configuration
    ```yaml
    services:
      slim/0:
        domain_name: "cluster-a"
        auth: {...}
        dataplane:
          servers: [...]
          clients: [...]
        controller:
          servers: [...]
          clients: [...]
        peers: {...}
    ```

## Top-Level Configuration Sections

### Tracing Configuration

The `tracing` section configures logging, observability, and OpenTelemetry integration.

#### Basic Tracing Options

```yaml
tracing:
  # Logging level - controls verbosity of log output
  # Available options: trace, debug, info, warn, error
  # Default: info
  log_level: debug

  # Whether to display thread names in log output
  # Default: true
  display_thread_names: true

  # Whether to display thread IDs in log output
  # Default: false
  display_thread_ids: true

  # Additional log filtering (optional)
  # Can be used to filter logs by module or target
  # Default: "info"
  filter: "slim=debug"
```

#### OpenTelemetry Configuration

```yaml
tracing:
  opentelemetry:
    # Enable OpenTelemetry integration for distributed tracing
    # Default: false
    enabled: true

    # Service name for telemetry identification
    # Default: "slim-data-plane"
    service_name: "slim-data-plane"

    # Service version for telemetry
    # Default: "v0.1.0"
    service_version: "v0.2.0"

    # Environment identifier (e.g., prod, staging, dev)
    # Default: "development"
    environment: "production"

    # Metrics collection interval in seconds
    # Default: 30
    metrics_interval_secs: 60

    # gRPC configuration for OpenTelemetry exporter
    grpc:
      endpoint: "http://otel-collector:4317"
      tls:
        insecure: true
```

### Runtime Configuration

The `runtime` section configures the async runtime behavior and resource allocation.

```yaml
runtime:
  # Number of worker threads for the async runtime
  # 0 = use all available CPU cores
  # Default: 0
  n_cores: 4

  # Thread name prefix for runtime worker threads
  # Default: "slim"
  thread_name: "slim-data-plane"

  # Timeout for graceful shutdown - how long to wait for tasks to complete
  # Format: "<number>s", "<number>ms", "<number>m", "<number>h"
  # Default: "10s"
  drain_timeout: "30s"
```

### Services Configuration

The `services` section defines SLIM service instances and their network configurations. Each service is identified by a unique ID in the format `slim/<instance_number>`.

## Service Configuration

### Basic Service Structure

```yaml
services:
  # Service identifier - format: slim/<instance_number>
  slim/0:
    # Optional node ID override. Defaults to a random UUID if not set.
    # This is the global identity used for peer sync and controller communication.
    node_id: "my-node-01"

    # Domain this node belongs to (used for Controller-based inter-domain routing).
    domain_name: "cluster-a.example"

    # Authentication presented to the Controller on registration (optional).
    # Must match the topology.registration_auth configured in the Controller.
    auth:
      type: shared_secret
      secret: "secret-for-cluster-a-abcdefghi-1234567890"
      # SPIRE (production) -- see "Choosing a Credential Method" in
      # architecture/authentication.md
      # type: spire
      # socket_path: "/run/spire/agent-sockets/api.sock"

    # Data plane API configuration
    dataplane:
      servers: [...] # Server endpoints this instance will listen on
      clients: [...] # Client connections this instance will make

    # Fallback for local publishes that have no matching route.
    # `auto` (default) selects the only Edge connection; with zero or multiple
    # Edge connections, configure an explicit route or gateway pin instead.
    # `off` disables automatic fallback; explicit set_route and
    # set_default_gateway calls remain available.
    default_gateway: auto

    # Controller connectivity configuration (optional)
    controller:
      # gRPC server this node exposes for the Controller to push route updates
      servers: [...]
      # Connection(s) to the SLIM Controller's southbound gRPC API
      clients: [...]
      # Outbound connections the Controller creates on behalf of this node
      # (links to other data-plane nodes in remote domains)
      outbound_clients: [...]

    # Peer replica sync configuration (optional — for multi-replica deployments)
    peers:
      discovery:
        type: static
        peers: [...]
```

### Default Gateway Fallback

`default_gateway` controls how a local publish is forwarded when no route
matches its destination:

| Value | Behavior |
|-------|----------|
| `auto` | Automatically forwards through the only Edge connection. With no Edge connection, or with more than one, the publish is not forwarded automatically. This is the default. |
| `off` | Disables automatic fallback. Explicit `set_route` routes and `set_default_gateway` pins are still honored. |

The fallback only applies to local-origin publishes. Messages arriving from
an Edge, Remote, or Peer connection are never sent back through the default
gateway automatically, which prevents gateway loops.

### Post-Quantum Cryptography (`enforce_pqc`)

The `enforce_pqc` field is a boolean that enables a deployment-wide post-quantum cryptography policy. When set to `true`, all three security layers on the node must use post-quantum algorithms:

- **TLS** — hybrid key exchange (requires `tls_version: tls1.3`)
- **Link negotiation** — hybrid KEM for the per-link HMAC session key
- **MLS** — ML-KEM ciphersuite for group key agreement

Default is `false` (disabled). Enabling it while any endpoint is configured with TLS 1.2 is a startup error.

```yaml
services:
  slim/0:
    dataplane:
      enforce_pqc: true   # require PQC on TLS, link negotiation, and MLS
      servers:
        - endpoint: "0.0.0.0:46357"
          tls:
            tls_version: tls1.3   # required when enforce_pqc is true
            ...
```

### Domain and Controller Registration

The `domain_name` field assigns this node to a routing domain. Nodes in the same domain form a peer group and are managed together by the SLIM Controller. When a node registers with the Controller, it presents the credentials in `auth` to prove domain membership:

```yaml
services:
  slim/0:
    domain_name: "cluster-a.example"
    auth:
      # Shared secret — must match topology.registration_auth.secrets in the Controller config
      type: shared_secret
      secret: "secret-for-cluster-a-abcdefghi-1234567890"
      # SPIRE (production)
      # type: spire
      # socket_path: "/run/spire/agent-sockets/api.sock"
```

### Controller Connectivity

The `controller` section controls how the data-plane node communicates with the SLIM Controller:

```yaml
services:
  slim/0:
    controller:
      # gRPC server for inbound Controller connections (route/link updates pushed by Controller)
      servers:
        - endpoint: "0.0.0.0:47101"
          tls:
            insecure: true
          # Optional metadata — external_endpoint tells the Controller the address
          # other nodes should use to reach this node's controller port
          metadata:
            external_endpoint: "10.0.1.5:47101"

      # Client connection(s) to the Controller's southbound registration API
      clients:
        - endpoint: "http://slim-controller:50052"
          tls:
            insecure: true
```

### Peer Replica Sync

The `peers` section enables subscription synchronisation between multiple replicas of the same SLIM node (e.g. a Kubernetes Deployment). Replicas authenticate each other using the service-level `domain_name` as the shared group identity — all replicas must have the same `domain_name` to accept peer connections from each other.

=== "Static peers"
    ```yaml
    services:
      slim/0:
        domain_name: "cluster-a"
        peers:
          topology: full_mesh  # default — the only supported topology
          discovery:
            type: static
            peers:
              - node_id: "node-1"
                endpoint: "http://127.0.0.1:46101"
                tls:
                  insecure: true
              - node_id: "node-2"
                endpoint: "http://127.0.0.1:46102"
                tls:
                  insecure: true
    ```

=== "Kubernetes discovery"
    ```yaml
    services:
      slim/0:
        domain_name: "slim"
        peers:
          discovery:
            type: kubernetes
            namespace: "default"
            service_name: "slim-svc"
            port: 46357
    ```

## TLS Configuration

TLS configuration is used throughout SLIM for securing connections. The same TLS configuration structure applies to:

- Servers (`dataplane.servers[].tls`, `controller.servers[].tls`)
- Clients (`dataplane.clients[].tls`, `controller.clients[].tls`)
- Proxies (`dataplane.clients[].proxy.tls`)

All TLS options documented in this section can be used in any context that accepts a `tls` configuration block. The behavior adapts based on the context (server vs client).

### TLS Modes

=== "Insecure Mode (Development)"
    ```yaml
    tls:
      insecure: true # Disable TLS (not recommended for production)
    ```

=== "Secure Mode (Production)"
    ```yaml
    tls:
      insecure: false # Default: false - requires certificates
      source:
        type: file
        cert: "./certs/cert.pem"
        key: "./certs/key.pem"
    ```

!!! warning "TLS Configuration Required"
    When `insecure: false` (the default), you must provide certificates via `source`. The service does not start without them.

### Certificate Sources (`source`)

The `source` field provides the certificate and private key for the TLS endpoint.

Certificate source usage varies by component type:

- Servers provide the server's identity certificate
- Clients provide the client certificate for mutual TLS (mTLS)

=== "File-based Certificates"
    ```yaml
    tls:
      source:
        type: file
        cert: "./certs/cert.pem"
        key: "./certs/key.pem"
    ```

=== "Inline PEM Certificates"
    ```yaml
    tls:
      source:
        type: pem
        cert: |
          -----BEGIN CERTIFICATE-----
          ...
          -----END CERTIFICATE-----
        key: |
          -----BEGIN PRIVATE KEY-----
          ...
          -----END PRIVATE KEY-----
    ```

=== "SPIRE Integration"
    ```yaml
    tls:
      source:
        type: spire
        socket_path: "/run/spire/sockets/agent.sock"
        jwt_audiences: ["slim", "dataplane"]
        target_spiffe_id: "spiffe://example.org/service"
        trust_domains: ["example.org"]
    ```

=== "No Certificate"
    ```yaml
    tls:
      source:
        type: none  # No certificate configured
    ```

### CA Certificate Sources

CA sources are used for certificate verification. The field name differs based on context:

- Servers use `client_ca` to verify client certificates (for mTLS)
- Clients use `ca_source` to verify server certificates
- Proxies use `ca_source` to verify proxy server certificates

#### Server Client CA (`client_ca`)

Used by servers to verify client certificates when mTLS is required.

=== "File-based CA"
    ```yaml
    tls:
      client_ca:
        type: file
        path: "./certs/ca-cert.pem"
    ```

=== "Inline PEM CA"
    ```yaml
    tls:
      client_ca:
        type: pem
        data: |
          -----BEGIN CERTIFICATE-----
          ...
          -----END CERTIFICATE-----
    ```

=== "SPIRE Bundle"
    ```yaml
    tls:
      client_ca:
        type: spire
        socket_path: "/run/spire/sockets/agent.sock"
        trust_domains: ["example.org"]
    ```

=== "No Client Verification"
    ```yaml
    tls:
      client_ca:
        type: none  # No client certificate verification
    ```

#### Client CA Source (`ca_source`)

Used by clients to verify server certificates.

=== "File-based CA"
    ```yaml
    tls:
      ca_source:
        type: file
        path: "./certs/ca-cert.pem"
    ```

=== "Inline PEM CA"
    ```yaml
    tls:
      ca_source:
        type: pem
        data: |
          -----BEGIN CERTIFICATE-----
          ...
          -----END CERTIFICATE-----
    ```

=== "SPIRE Bundle"
    ```yaml
    tls:
      ca_source:
        type: spire
        socket_path: "/run/spire/sockets/agent.sock"
        trust_domains: ["example.org"]
    ```

=== "No CA"
    ```yaml
    tls:
      ca_source:
        type: none  # No CA configured
    ```

### TLS Options

```yaml
tls:
  # TLS version constraint
  # Options: "tls1.2", "tls1.3"
  # Default: "tls1.3"
  tls_version: "tls1.3"
  
  # Include system CA certificates (CLIENT ONLY)
  # Default: true
  # Only used by clients when verifying servers
  include_system_ca_certs_pool: true
  
  # Skip server name verification (CLIENT ONLY - INSECURE)
  # Default: false
  insecure_skip_verify: false
  
  # Reload client CA file when modified (SERVER ONLY - NOT YET IMPLEMENTED)
  # Default: false
  # reload_client_ca_file: false
```

The following options are context-specific:

- `include_system_ca_certs_pool` - Only used by clients, ignored by servers
- `insecure_skip_verify` - Only used by clients, ignored by servers
- `client_ca` - Only used by servers, not available for clients
- `ca_source` - Used by clients and proxies, exists in server schema but unused

### TLS Examples by Context

=== "Server with mTLS"
    ```yaml
    dataplane:
      servers:
        - endpoint: "0.0.0.0:46357"
          tls:
            insecure: false
            # Server's certificate
            source:
              type: file
              cert: "./certs/server-cert.pem"
              key: "./certs/server-key.pem"
            # Verify client certificates
            client_ca:
              type: file
              path: "./certs/ca-cert.pem"
            tls_version: "tls1.3"
    ```

=== "Client with mTLS"
    ```yaml
    dataplane:
      clients:
        - endpoint: "remote-slim:46357"
          tls:
            insecure: false
            # Client's certificate for mTLS
            source:
              type: file
              cert: "./certs/client-cert.pem"
              key: "./certs/client-key.pem"
            # Verify server certificate
            ca_source:
              type: file
              path: "./certs/ca-cert.pem"
            include_system_ca_certs_pool: true
            tls_version: "tls1.3"
    ```

=== "HTTPS Proxy"
    ```yaml
    dataplane:
      clients:
        - endpoint: "remote-slim:46357"
          proxy:
            url: "https://proxy.example.com:8443"
            tls:
              insecure: false
              # Verify proxy server
              ca_source:
                type: file
                path: "./certs/proxy-ca.crt"
    ```

## Authentication Configuration

Authentication configuration is used throughout SLIM for securing API access. The same authentication structure applies to:

- Servers (`dataplane.servers[].auth`, `controller.servers[].auth`)
- Clients (`dataplane.clients[].auth`, `controller.clients[].auth`)

All authentication options documented in this section can be used in any context that accepts an `auth` configuration block. The behavior adapts based on the context (server vs client).

### Authentication Types

=== "Basic Authentication"
    Username and password authentication.
  
    **Server (Verification):**
    ```yaml
    auth:
      type: basic
      username: "admin"
      password: "secret123"
      # Or use environment variables:
      # password: "${env:ADMIN_PASSWORD}"
    ```
    
    **Client (Credentials):**
    ```yaml
    auth:
      type: basic
      username: "client-user"
      password: "${env:CLIENT_PASSWORD}"
    ```

=== "JWT - Dynamic Generation"
    Generate JWT tokens on-the-fly with signing.
  
    **Server (Verification):**
    ```yaml
    auth:
      type: jwt
      claims:
        audience: ["slim-dataplane"]
        issuer: "slim-auth-service"
        subject: "dataplane-access"
        custom_claims:
          role: "dataplane-user"
          permissions: "read,write"
      duration: "1h"
      key:
        type: decoding  # Verify tokens
        algorithm: "ES256"
        format: pem
        key:
          file: "./keys/jwt-public.pem"
    ```
    
    **Client (Signing):**
    ```yaml
    auth:
      type: jwt
      claims:
        audience: ["remote-slim"]
        issuer: "local-slim"
        subject: "client-connection"
        custom_claims:
          client_id: "slim-instance-01"
      duration: "1h"
      key:
        type: encoding  # Sign tokens
        algorithm: "ES256"
        format: pem
        key:
          file: "./keys/jwt-private.pem"
    ```

=== "JWT - Shared Secret (HMAC)"
    Use shared secrets for JWT signing and verification.
  
    **Server (Verification):**
    ```yaml
    auth:
      type: jwt
      claims:
        audience: ["slim-dataplane"]
        issuer: "slim-client"
      key:
        type: decoding
        algorithm: "HS256"
        format: pem
        key:
          data: "my-secure-shared-secret"
          # Or: file: "/run/secrets/jwt-shared-secret"
    ```
    
    **Client (Signing):**
    ```yaml
    auth:
      type: jwt
      claims:
        audience: ["slim-dataplane"]
        issuer: "slim-client"
      duration: "1h"
      key:
        type: encoding
        algorithm: "HS256"  # Must match server
        format: pem
        key:
          data: "my-secure-shared-secret"  # Must match server
          # Or: file: "/run/secrets/jwt-shared-secret"
    ```

=== "Static JWT Token (Client Only)"
    Use pre-generated JWT tokens from files.
  
    ```yaml
    auth:
      type: static_jwt
      file: "/run/secrets/jwt-token"
      duration: "1h"  # Cache validity before re-reading file
    ```
    
    !!! note
        Static JWT authentication is only available for clients.

=== "JWT - Autoresolve"
    Verify tokens with the keys that the issuer publishes. The keys are fetched from the issuer's JWKS endpoint when the node starts, which fails if the issuer is unreachable. A background task then refreshes them before they expire, retries with a backoff if the issuer is down, and refreshes early (at most every 30 s) when a token names a key id that is not cached.
  
    ```yaml
    auth:
      type: jwt
      claims:
        issuer: "https://issuer.example.com"
        audience: ["remote-slim"]
      duration: "1h"
      key:
        type: autoresolve  # Fetch the issuer's keys
    ```

    !!! warning
        `claims.issuer` is required. Without it the configuration is rejected, unless `allow_any_issuer: true` is set. In that case keys are fetched from whichever issuer a token names, before the token is verified, so any sender can make the node send a request to a URL of its choosing.

=== "No Authentication"
    ```yaml
    auth:
      type: none
    ```

### OIDC Authentication

`type: oidc` delegates token issuance to an external OIDC provider. A client spends the credential it is configured with at the provider's token endpoint and presents the access token it gets back. A server verifies that token against the issuer's JWKS and, when `policy` is set, evaluates the policy against its claims. Endpoints are discovered from `{issuer_url}/.well-known/openid-configuration` the first time a token is needed.

`issuer_url` must be `https` (plain `http` is accepted only for a loopback host), and the discovered `token_endpoint` must share the issuer's origin.

`issuer_url` is always required. The other fields are:

| Field | Applies to | Description |
|-------|------------|-------------|
| `issuer_url` | both, required | Issuer URL: discovery base and, for a server, the expected `iss` |
| `client_id` | client, required | OAuth2 client identifier. Defaults to the stored one in the [slimctl credentials flow](#credentials-written-by-slimctl-login) |
| `client_secret` | client | Client credentials flow |
| `refresh_token` | client | Inline refresh token flow; also accepts a token substituted with `${file:...}` |
| `refresh_token_file` | client | File-backed refresh token flow |
| `access_token_file` | client | Optional access token cache, used with `refresh_token_file` |
| `scope` | client | Scope sent with the token request; client credentials flow only |
| `timeout` | client | HTTP timeout for token requests, default `30s` |
| `audience` | server, required | Expected `aud` claim |
| `jwks_ttl` | server | JWKS cache TTL, default `1h` |
| `claim_cache_ttl` | server | Cache TTL for merged JWT and userinfo claims; absent means no caching |
| `policy` | server | `rego`, `rego_file` or `cel`, evaluated against the claims on every request |

A client takes its credential from the first of these that is set, in order: `refresh_token_file`, `refresh_token`, `client_secret`, `~/.slimctl/credentials.yaml`.

#### Client Credentials

The client exchanges a stable secret for an access token and renews it before it expires. Use this for service-to-service connections where the provider issues a secret that does not rotate.

```yaml
auth:
  type: oidc
  issuer_url: "https://auth.example.com"
  client_id: "slim-client"
  client_secret: "${env:SLIM_CLIENT_SECRET}"  # or ${file:...}
  scope: "openid"
```

See `config/oidc-policy-filter/example-client-config.yaml` for a complete file.

#### Inline Refresh Token

```yaml
auth:
  type: oidc
  issuer_url: "https://auth.example.com"
  client_id: "slim-client"
  refresh_token: "${file:/run/secrets/refresh_token}"
```

The value is only read: nothing writes a rotated token back, so a provider that rotates on every exchange invalidates this token after its first use. Use this for short-lived or programmatic clients, such as an invocation that already holds a token, where the process ends before a second exchange is due.

#### File-Backed Refresh Token

Recommended for long-lived processes. The token is read from `refresh_token_file` and, when the provider rotates it, the new value is written back to the same path (mode 0600 on Unix) before the new access token is handed out. A restart resumes the chain instead of replaying a token the provider has already invalidated.

```yaml
auth:
  type: oidc
  issuer_url: "https://auth.example.com"
  client_id: "slim-client"
  refresh_token_file: "/var/lib/slim/refresh_token"
  access_token_file: "/var/lib/slim/access_token"  # optional
```

- A missing or empty `refresh_token_file` is an error and the client does not start. Create it from a token the provider issued, for example by copying `~/.slimctl/refresh_token` after a `slimctl login`.
- A sibling `<refresh_token_file>.lock` serialises exchanges, so processes that share a file do not spend the same token twice.
- `access_token_file` is an optional companion cache. A still-valid access token found there seeds the in-memory cache, sparing a restart both a token endpoint round trip and a rotation. Refreshed access tokens are written back to it too. A missing or stale cache is ignored rather than fatal.
- `refresh_token_file` takes precedence over an inline `refresh_token` and over `client_secret`.
- A refresh token serves one process at a time: whoever exchanges it invalidates the copy everyone else holds. Give each long-lived consumer its own file.

See `config/oidc-policy-filter/example-client-config-refresh-token.yaml` for a complete file.

#### Credentials written by slimctl login

When `client_secret`, `refresh_token` and `refresh_token_file` are all absent, the client loads `~/.slimctl/credentials.yaml`, which `slimctl login` writes after an authorization code flow with PKCE:

```bash
slimctl login --client-id slim-client \
  --discovery-uri https://auth.example.com/.well-known/openid-configuration
```

- The stored `issuer` must match `issuer_url`, otherwise the client reports that no identity provider is configured and does not start.
- The stored refresh token is used, and rotations are written back to the same file (mode 0600 on Unix), so the next command starts from the live token.
- A `client_id` in the configuration overrides the stored one; when it is absent, the stored `client_id` is used.
- `slimctl` itself authenticates with the access token, as `static_jwt`, and never spends the refresh token. Re-run `slimctl login` when commands stop authenticating.

!!! note
    The same block configures a server, which needs `audience` and usually `policy` instead. See `config/oidc-policy-filter/example-server-config.yaml` and [Authentication](../../architecture/authentication.md).

### JWT Key Configuration

JWT keys support multiple formats and algorithms.

#### Key Types

The following key types are supported:

- `encoding` for signing JWTs (typically client-side)
- `decoding` for verifying JWTs (typically server-side)
- `autoresolve` for verifying JWTs with the keys fetched from the issuer (`claims.issuer`, required unless `allow_any_issuer` is set)

#### Key Formats

=== "PEM Format"
    ```yaml
    key:
      type: encoding
      algorithm: "RS256"
      format: pem
      key:
        file: "./keys/private.pem"
        # OR inline:
        # data: |
        #   -----BEGIN PRIVATE KEY-----
        #   ...
        #   -----END PRIVATE KEY-----
    ```

=== "JWK Format"
    ```yaml
    key:
      type: decoding
      algorithm: "RS256"
      format: jwk
      key:
        file: "./keys/public.jwk"
        # OR inline:
        # data: '{"kty":"RSA","n":"...","e":"AQAB"}'
    ```

=== "JWKS Format"
    ```yaml
    key:
      type: decoding
      algorithm: "RS256"
      format: jwks
      key:
        file: "./keys/jwks.json"
        # OR inline:
        # data: '{"keys":[{"kty":"RSA","n":"...","e":"AQAB"}]}'
    ```

!!! note "A JWKS of peer keys"
    When each key in the JWKS belongs to one peer, set `subject_binding` so
    that a peer can sign only its own identity: a token's `sub` must be the
    `kid` of the key that signed it or, for an Ed25519 key, its `did:key`.
    `warn` logs a mismatch, `enforce` rejects the token, and `off` turns the
    check off. Leave it unset for an identity provider's keys, which sign
    tokens for many subjects.

    ```yaml
    auth:
      type: jwt
      subject_binding: enforce
      key:
        type: decoding
        algorithm: "EdDSA"
        format: jwks
        key:
          file: "./keys/peers.jwks.json"
    ```

!!! tip "Shared Secret Security"
    - Both client and server must use the **same** shared secret
    - Both must use the **same** HMAC algorithm (HS256, HS384, or HS512)
    - Consider using environment variable substitution: `data: "${env:JWT_SECRET}"`
    - For production, store secrets in secure secret management systems

!!! warning "Shared secret is a symmetric credential"
    Every holder of a shared secret can sign as, and therefore impersonate,
    every other holder — there is no per-application isolation and no
    non-repudiation. A single leaked secret compromises every identity that
    uses it, and rotating it requires redistributing it to every holder at
    once. Rotating the secret string does not change this.

    Use shared secret for development, local testing, or closed networks
    where all participants are equally trusted. For anything else, use JWT
    with an external identity provider or SPIRE — see [Choosing a Credential
    Method](../../architecture/authentication.md#choosing-a-credential-method).

#### SPIRE Authentication

SPIRE does not have a separate `auth` type. Instead, SPIRE provides authentication through the following mechanisms:

- TLS mutual authentication using `tls.source: { type: spire }` for certificate-based authentication
- JWT SVIDs using `auth: { type: jwt }` or `auth: { type: static_jwt }` with SPIRE-issued JWT tokens

See the [Native SPIRE Integration](#native-spire-integration) section for complete examples.

## Server Configuration

Servers define endpoints that the SLIM instance listens on for incoming connections.

### Server Endpoint Configuration

#### Network Address

```yaml
dataplane:
  servers:
    - # REQUIRED: Listen address
      endpoint: "0.0.0.0:46357"
      
      # TLS configuration (see TLS Configuration section)
      tls:
        insecure: false
        source:
          type: file
          cert: "./certs/server-cert.pem"
          key: "./certs/server-key.pem"
      
      # Authentication (see Authentication Configuration section)
      auth:
        type: none
```

#### Unix Socket

```yaml
dataplane:
  servers:
    - # REQUIRED: Unix socket path
      endpoint: "unix:///var/run/slim/dataplane.sock"
      
      # TLS must be set to insecure for unix sockets
      tls:
        insecure: true
```

### Server Connection Settings

```yaml
servers:
  - endpoint: "0.0.0.0:46357"
    
    # HTTP/2 configuration
    # Default: true
    http2_only: true
    
    # Maximum size (in MiB) of messages
    # Default: 4
    max_frame_size: 4
    
    # Connection limits
    # Default: 100
    max_concurrent_streams: 100
    # Default: null (unlimited)
    max_header_list_size: 16384 # 16 KiB
    
    # Buffer sizes for gRPC server
    # Default: 1048576 (1 MiB) for both
    read_buffer_size: 1048576 # 1 MiB
    write_buffer_size: 1048576 # 1 MiB
    
    # Connection keepalive settings
    keepalive:
      max_connection_idle: "3600s" # Close idle connections after 1 hour
      max_connection_age: "7200s" # Maximum connection lifetime
      max_connection_age_grace: "300s" # Grace period before force close
      time: "120s" # Keepalive ping interval
      timeout: "20s" # Keepalive ping timeout
    
    # Arbitrary user-provided metadata (optional)
    metadata:
      role: "ingress"
      replicas: 3
      environment: "production"
      tags:
        - "dataplane"
        - "grpc"
```

## Client Configuration

Clients define outbound connections that the SLIM instance establishes to other services.

### Client Endpoint Configuration

#### Network Address

```yaml
dataplane:
  clients:
    - # REQUIRED: Target endpoint
      endpoint: "http://remote-slim:46357"
      
      # TLS configuration (see TLS Configuration section)
      tls:
        insecure: false
        ca_source:
          type: file
          path: "./certs/ca-cert.pem"
      
      # Authentication (see Authentication Configuration section)
      auth:
        type: none
```

#### Unix Socket

```yaml
dataplane:
  clients:
    - # REQUIRED: Unix socket path
      endpoint: "unix:///var/run/slim/remote-node.sock"
      
      # TLS must be set to insecure for unix sockets
      tls:
        insecure: true
```

### Client Connection Settings

```yaml
clients:
  - endpoint: "http://remote-slim:46357"
    
    # Optional TLS SNI server name override
    # Default: null (uses host from endpoint/origin)
    server_name: "service.example.com"
    
    # Optional origin for client requests
    origin: "https://my-client.example.com"
    
    # Connection timeouts (0s means no timeout)
    # Default: 0s for both
    connect_timeout: "10s"
    request_timeout: "30s"
    
    # Buffer configuration
    buffer_size: 8192
    
    # Custom headers
    headers:
      x-client-id: "slim-instance-01"
      x-environment: "production"
    
    # Rate limiting
    # Format: "<requests>/<duration_in_seconds>"
    rate_limit: "100/60" # 100 requests per minute
```

### HTTP Proxy Configuration

Proxy configuration supports both HTTP and HTTPS proxies with optional authentication.

=== "HTTP Proxy"
    ```yaml
    dataplane:
      clients:
        - endpoint: "remote-slim:46357"
          proxy:
            url: "http://proxy.example.com:8080"
            username: "proxy-user"
            password: "${env:PROXY_PASSWORD}"
            headers:
              x-proxy-client: "slim-dataplane"
    ```

=== "HTTPS Proxy"
    ```yaml
    dataplane:
      clients:
        - endpoint: "remote-slim:46357"
          proxy:
            url: "https://secure-proxy.example.com:8443"
            username: "${env:PROXY_USER}"
            password: "${env:PROXY_PASS}"
            # TLS configuration for proxy connection
            # (see TLS Configuration section)
            tls:
              insecure: false
              ca_source:
                type: file
                path: "./certs/proxy-ca.crt"
            headers:
              x-department: "engineering"
    ```

### Connection Keepalive

```yaml
clients:
  - endpoint: "remote-slim:46357"
    keepalive:
      tcp_keepalive: "60s"
      http2_keepalive: "60s"
      timeout: "10s"
      keep_alive_while_idle: false
```

### Backoff Configuration

=== "Exponential Backoff"
    ```yaml
    dataplane:
      clients:
        - endpoint: "remote-slim:46357"
          backoff:
            type: exponential
            base: 100 # Base delay in milliseconds (default: 100)
            factor: 2 # Multiply delay by this factor each retry (default: 1)
            jitter: true # Add random variation (default: true)
            max_delay: "10s" # Maximum delay between retries (default: "1s")
            max_attempts: 10 # Maximum number of retry attempts (default: unlimited)
    ```

=== "Fixed Interval Backoff"
    ```yaml
    dataplane:
      clients:
        - endpoint: "remote-slim:46357"
          backoff:
            type: fixed_interval
            interval: "2s" # Wait 2 seconds between each retry (default: "1s")
            max_attempts: 5 # Maximum number of retry attempts (default: unlimited)
    ```

!!! info "Default Backoff"
    Default: fixed interval, 2s between retries, unlimited attempts

## Native SPIRE Integration

SLIM has native support for SPIFFE/SPIRE Workload API for automatic certificate management and zero-trust authentication.

### Server with SPIRE

```yaml
dataplane:
  servers:
    - endpoint: "0.0.0.0:46357"
      tls:
        # Get server certificate from SPIRE
        source:
          type: spire
          # Optional socket path (defaults to SPIFFE_ENDPOINT_SOCKET env var)
          socket_path: "/run/spire/sockets/agent.sock"
          # JWT SVID audiences
          jwt_audiences: ["slim", "dataplane"]
          # Optional target SPIFFE ID for JWT SVIDs
          target_spiffe_id: "spiffe://example.org/dataplane"
          # Optional trust domains override
          trust_domains: ["example.org", "partner.org"]
        
        # Verify client certificates using SPIRE bundle
        client_ca:
          type: spire
          socket_path: "/run/spire/sockets/agent.sock"
          trust_domains: ["example.org"]
      
      auth:
        type: jwt
        claims:
          audience: ["slim-cluster"]
        key:
          type: decoding
          algorithm: "RS256"
          format: jwks
          key:
            # JWT bundles from SPIRE
            file: "/run/spire/jwt-bundle.json"
```

### Client with SPIRE

```yaml
dataplane:
  clients:
    - endpoint: "remote-service:46357"
      tls:
        # Use SPIRE for client certificate
        source:
          type: spire
          socket_path: "/run/spire/sockets/agent.sock"
          jwt_audiences: ["slim"]
          target_spiffe_id: "spiffe://example.org/remote-service"
          trust_domains: ["example.org"]
        
        # Verify server using SPIRE bundle
        ca_source:
          type: spire
          socket_path: "/run/spire/sockets/agent.sock"
          trust_domains: ["example.org"]
      
      # Optional: Add SPIFFE ID to headers
      headers:
        x-spiffe-id: "${env:SPIFFE_ID}"
```

When configuring SPIRE, keep the following in mind:

- Automatic rotation: SPIRE automatically rotates certificates.
- Socket path: If not specified, uses `SPIFFE_ENDPOINT_SOCKET` environment variable.
- Trust domains: When not specified, SLIM derives from the current SVID.
- JWT audiences: Used when requesting JWT SVIDs from SPIRE.
- Zero-trust: SPIRE provides cryptographic workload identity without long-lived secrets.

## Reference: JWT Algorithms

### Symmetric Algorithms (HMAC - Shared Secret)

These algorithms use a shared secret for both signing and verification. Recommended use case is when both client and server can securely share a secret. The same secret is used for signing (client) and verification (server).

| Algorithm | Description | Key Size |
|-----------|-------------|----------|
| `HS256` | HMAC using SHA-256 ⭐ | Any |
| `HS384` | HMAC using SHA-384 | Any |
| `HS512` | HMAC using SHA-512 | Any |

### Asymmetric Algorithms (RSA - Public/Private Key)

The recommended use case is when client and server have different secrets. Client signs with private key, server verifies with public key.

| Algorithm | Description | Key Size |
|-----------|-------------|----------|
| `RS256` | RSA signature with SHA-256 ⭐ | 2048+ bits |
| `RS384` | RSA signature with SHA-384 | 2048+ bits |
| `RS512` | RSA signature with SHA-512 | 2048+ bits |

### Asymmetric Algorithms (RSA-PSS)

| Algorithm | Description | Key Size |
|-----------|-------------|----------|
| `PS256` | RSA-PSS signature with SHA-256 | 2048+ bits |
| `PS384` | RSA-PSS signature with SHA-384 | 2048+ bits |
| `PS512` | RSA-PSS signature with SHA-512 | 2048+ bits |

### Asymmetric Algorithms (ECDSA - Public/Private Key)

The recommended use case is when client and server have different secrets. Client signs with private key, server verifies with public key.

| Algorithm | Description | Curve |
|-----------|-------------|-------|
| `ES256` | ECDSA using P-256 and SHA-256 ⭐ | P-256 |
| `ES384` | ECDSA using P-384 and SHA-384 | P-384 |

### EdDSA

| Algorithm | Description |
|-----------|-------------|
| `EdDSA` | EdDSA signature algorithms |

## Configuration Value Substitution

SLIM supports dynamic configuration value substitution from environment variables and files.

### Environment Variable Substitution

Configuration values can reference environment variables using the `${env:VARIABLE_NAME}` syntax:

```yaml
tracing:
  log_level: "${env:LOG_LEVEL}"

runtime:
  n_cores: "${env:WORKER_THREADS}"

services:
  slim/0:
    dataplane:
      servers:
        - endpoint: "0.0.0.0:${env:LISTEN_PORT}"
          auth:
            type: basic
            username: "${env:AUTH_USERNAME}"
            password: "${env:AUTH_PASSWORD}"
```

### File Content Substitution

Configuration values can reference file contents using the `${file:PATH}` syntax:

```yaml
services:
  slim/0:
    dataplane:
      servers:
        - endpoint: "0.0.0.0:46357"
          tls:
            source:
              type: file
              cert: "/etc/slim/certs/server.crt"
              key: "/etc/slim/certs/server.key"
          auth:
            type: basic
            # Load password from a secure file
            password: "${file:/run/secrets/admin_password}"
```

### Substitution Examples

=== "Kubernetes Secrets"
    ```yaml
    # Perfect for Kubernetes deployments with mounted secrets
    services:
      slim/0:
        dataplane:
          servers:
            - endpoint: "0.0.0.0:46357"
              tls:
                source:
                  type: file
                  cert: "/var/run/secrets/kubernetes.io/tls/tls.crt"
                  key: "/var/run/secrets/kubernetes.io/tls/tls.key"
              auth:
                type: jwt
                key:
                  type: decoding
                  algorithm: "RS256"
                  format: pem
                  key:
                    file: "/var/run/secrets/jwt/public.key"
    ```

=== "Docker Secrets"
    ```yaml
    # For Docker Swarm or Compose with secrets
    services:
      slim/0:
        dataplane:
          servers:
            - endpoint: "0.0.0.0:46357"
              auth:
                type: basic
                username: "${env:AUTH_USERNAME}"
                # Docker secret mounted as file
                password: "${file:/run/secrets/db_password}"
    ```

=== "Environment Variables"
    ```yaml
    tracing:
      log_level: "${env:LOG_LEVEL}"
      opentelemetry:
        service_name: "${env:SERVICE_NAME}"
        environment: "${env:ENVIRONMENT}"
  
    services:
      slim/0:
        node_id: "${env:POD_NAME}"
        dataplane:
          servers:
            - endpoint: "0.0.0.0:${env:DATAPLANE_PORT}"
    ```

The following rules apply to substitution:

- Exact Replacement: The entire value must be a substitution expression.
  - Valid: `password: "${env:PASSWORD}"`
  - Invalid: `password: "prefix-${env:PASSWORD}-suffix"`
- Error Handling: If substitution fails, configuration loading will fail.
- File Content: Reads entire file content as string, including newlines.
- Security: File paths are relative to working directory or absolute.

## Duration Format

SLIM uses two different duration formats depending on the field.

### DurationString Format (Most Fields)

Most duration fields use a human-readable string format:

```yaml
# Supported units: y, w, d, h, m, s, ms
timeout: "30s"
max_age: "1h30m"
interval: "500ms"
connect_timeout: "1m30s"
```

**Examples:**

- `"10s"` - 10 seconds
- `"5m"` - 5 minutes  
- `"1h30m"` - 1 hour 30 minutes
- `"2d"` - 2 days
- `"100ms"` - 100 milliseconds

## Complete Configuration Examples

### Development Configuration

```yaml
# config/development.yaml
tracing:
  log_level: debug

runtime:
  n_cores: 0
  drain_timeout: "5s"

services:
  slim/0:
    domain_name: "dev-cluster"
    auth:
      type: shared_secret
      secret: "dev-secret-abcdefghi-1234567890"
    dataplane:
      servers:
        - endpoint: "0.0.0.0:46357"
          tls:
            insecure: true
          metadata:
            external_endpoint: "127.0.0.1:46357"
    controller:
      servers:
        - endpoint: "0.0.0.0:47357"
          tls:
            insecure: true
      clients:
        - endpoint: "http://127.0.0.1:50052"
          tls:
            insecure: true
```

### Production Configuration with mTLS

```yaml
# config/production.yaml
tracing:
  log_level: info
  opentelemetry:
    enabled: true
    service_name: "slim-dataplane"
    service_version: "v1.0.0"
    environment: "production"

runtime:
  n_cores: 0
  drain_timeout: "30s"

services:
  slim/0:
    node_id: "${env:NODE_ID}"
    domain_name: "${env:DOMAIN_NAME}"
    auth:
      type: shared_secret
      secret: "${env:DOMAIN_SECRET}"

    dataplane:
      servers:
        - endpoint: "0.0.0.0:46357"
          tls:
            insecure: false
            source:
              type: file
              cert: "/etc/slim/certs/server.crt"
              key: "/etc/slim/certs/server.key"
            client_ca:
              type: file
              path: "/etc/slim/certs/ca.crt"
            tls_version: "tls1.3"
          metadata:
            external_endpoint: "${env:EXTERNAL_ENDPOINT}"
          keepalive:
            max_connection_idle: "1800s"
            time: "300s"
            timeout: "60s"

    controller:
      servers:
        - endpoint: "0.0.0.0:47357"
          tls:
            insecure: false
            source:
              type: file
              cert: "/etc/slim/certs/server.crt"
              key: "/etc/slim/certs/server.key"
          metadata:
            external_endpoint: "${env:CONTROLLER_EXTERNAL_ENDPOINT}"
      clients:
        - endpoint: "${env:CONTROLLER_ENDPOINT}"
          tls:
            insecure: false
            ca_source:
              type: file
              path: "/etc/slim/certs/ca.crt"
```

### JWT Authentication Configuration

```yaml
# config/jwt-auth.yaml
tracing:
  log_level: info

runtime:
  n_cores: 4
  thread_name: "slim-jwt"
  drain_timeout: "15s"

services:
  slim/0:
    dataplane:
      servers:
        - endpoint: "0.0.0.0:46357"
          tls:
            insecure: false
            source:
              type: file
              cert: "./certs/server.crt"
              key: "./certs/server.key"
          auth:
            type: jwt
            claims:
              audience: ["slim-cluster"]
              issuer: "slim-auth"
              subject: "dataplane-access"
            key:
              type: decoding
              algorithm: "ES256"
              format: pem
              key:
                file: "./keys/jwt-public.pem"

      clients:
        - endpoint: "remote.example.com:46357"
          tls:
            ca_source:
              type: file
              path: "./certs/ca.crt"
          auth:
            type: jwt
            claims:
              audience: ["remote-slim"]
              issuer: "local-slim"
            duration: "2h"
            key:
              type: encoding
              algorithm: "ES256"
              format: pem
              key:
                file: "./keys/jwt-private.pem"
```

### Kubernetes Deployment Configuration

```yaml
# config/kubernetes.yaml
tracing:
  log_level: "${env:LOG_LEVEL}"
  opentelemetry:
    enabled: true
    service_name: "${env:SERVICE_NAME}"
    environment: "${env:ENVIRONMENT}"
    grpc:
      endpoint: "${env:OTEL_COLLECTOR_ENDPOINT}"

runtime:
  n_cores: "${env:WORKER_THREADS}"
  thread_name: "${env:SERVICE_NAME}"
  drain_timeout: "${env:SHUTDOWN_TIMEOUT}"

services:
  slim/0:
    node_id: "${env:POD_NAME}"
    dataplane:
      servers:
        - endpoint: "0.0.0.0:${env:DATAPLANE_PORT}"
          tls:
            insecure: false
            source:
              type: file
              cert: "/var/run/secrets/kubernetes.io/tls/tls.crt"
              key: "/var/run/secrets/kubernetes.io/tls/tls.key"
            client_ca:
              type: file
              path: "/var/run/secrets/kubernetes.io/ca/ca.crt"
          auth:
            type: jwt
            claims:
              audience: ["${env:JWT_AUDIENCE}"]
              issuer: "${env:JWT_ISSUER}"
            key:
              type: decoding
              algorithm: "RS256"
              format: pem
              key:
                file: "/var/run/secrets/jwt/public.key"

      clients:
        - endpoint: "${env:PEER_ENDPOINT}"
          proxy:
            url: "${env:HTTP_PROXY}"
            username: "${env:PROXY_USER}"
            password: "${env:PROXY_PASSWORD}"
          tls:
            ca_source:
              type: file
              path: "/var/run/secrets/kubernetes.io/ca/ca.crt"
            source:
              type: file
              cert: "/var/run/secrets/kubernetes.io/tls/tls.crt"
              key: "/var/run/secrets/kubernetes.io/tls/tls.key"
          headers:
            x-service-account: "${file:/var/run/secrets/kubernetes.io/serviceaccount/token}"
            x-cluster-id: "${env:CLUSTER_ID}"
          backoff:
            type: exponential
            base: 100
            factor: 2
            jitter: true
            max_delay: "30s"
            max_attempts: 10

    controller:
      servers:
        - endpoint: "0.0.0.0:${env:CONTROLLER_PORT}"
          tls:
            source:
              type: file
              cert: "/var/run/secrets/kubernetes.io/tls/tls.crt"
              key: "/var/run/secrets/kubernetes.io/tls/tls.key"
          auth:
            type: basic
            username: "${env:CONTROLLER_USER}"
            password: "${file:/var/run/secrets/controller/password}"
```

### Native SPIRE Zero Trust Configuration

```yaml
# config/spire-native.yaml
tracing:
  log_level: "${env:LOG_LEVEL}"
  opentelemetry:
    enabled: true
    service_name: "slim-spire-${env:SPIFFE_ID}"
    environment: "${env:ENVIRONMENT}"

runtime:
  n_cores: "${env:WORKER_THREADS}"
  thread_name: "slim-spire"
  drain_timeout: "30s"

services:
  slim/0:
    node_id: "${env:SPIFFE_ID}"
    
    dataplane:
      servers:
        - endpoint: "0.0.0.0:${env:DATAPLANE_PORT}"
          tls:
            insecure: false
            
            # Automatically rotated certificates from SPIRE
            source:
              type: spire
              socket_path: "/run/spire/sockets/agent.sock"
              jwt_audiences: ["slim", "dataplane"]
              trust_domains: ["${env:SPIFFE_TRUST_DOMAIN}"]
            
            # Client verification using SPIRE bundle
            client_ca:
              type: spire
              socket_path: "/run/spire/sockets/agent.sock"
              trust_domains: ["${env:SPIFFE_TRUST_DOMAIN}"]
            
            tls_version: "tls1.3"
          
          auth:
            type: jwt
            claims:
              audience: ["spiffe://${env:SPIFFE_TRUST_DOMAIN}/slim-cluster"]
              issuer: "spiffe://${env:SPIFFE_TRUST_DOMAIN}/slim-issuer"
              subject: "${env:SPIFFE_ID}"
              custom_claims:
                spiffe_id: "${env:SPIFFE_ID}"
                trust_domain: "${env:SPIFFE_TRUST_DOMAIN}"
            key:
              type: decoding
              algorithm: "RS256"
              format: jwks
              key:
                file: "/run/spire/jwt-bundle.json"
          
          keepalive:
            max_connection_idle: "600s"
            time: "60s"
            timeout: "10s"

      clients:
        - endpoint: "${env:PEER_ENDPOINT}"
          tls:
            insecure: false
            
            source:
              type: spire
              socket_path: "/run/spire/sockets/agent.sock"
              target_spiffe_id: "${env:PEER_SPIFFE_ID}"
              jwt_audiences: ["slim"]
              trust_domains: ["${env:SPIFFE_TRUST_DOMAIN}"]
            
            ca_source:
              type: spire
              socket_path: "/run/spire/sockets/agent.sock"
              trust_domains: ["${env:SPIFFE_TRUST_DOMAIN}"]
          
          headers:
            x-spiffe-id: "${env:SPIFFE_ID}"
            x-trust-domain: "${env:SPIFFE_TRUST_DOMAIN}"
          
          connect_timeout: "10s"
          request_timeout: "30s"
          
          backoff:
            type: exponential
            base: 100
            factor: 2
            jitter: true
            max_delay: "5s"
            max_attempts: 5
          
          auth:
            type: jwt
            claims:
              audience: ["${env:PEER_SPIFFE_ID}"]
              issuer: "${env:SPIFFE_ID}"
              subject: "${env:SPIFFE_ID}"
            duration: "5m"
            key:
              type: encoding
              algorithm: "RS256"
              format: pem
              key:
                file: "/run/spire/jwt-signing-key.pem"

    controller:
      servers:
        - endpoint: "0.0.0.0:${env:CONTROLLER_PORT}"
          tls:
            insecure: false
            source:
              type: spire
              socket_path: "/run/spire/sockets/agent.sock"
              trust_domains: ["${env:SPIFFE_TRUST_DOMAIN}"]
            client_ca:
              type: spire
              socket_path: "/run/spire/sockets/agent.sock"
              trust_domains: ["${env:SPIFFE_TRUST_DOMAIN}"]
          
          auth:
            type: jwt
            claims:
              audience: ["spiffe://${env:SPIFFE_TRUST_DOMAIN}/slim-controller"]
              issuer: "spiffe://${env:SPIFFE_TRUST_DOMAIN}/slim-issuer"
              subject: "${env:SPIFFE_ID}"
            key:
              type: decoding
              algorithm: "RS256"
              format: jwks
              key:
                file: "/run/spire/jwt-bundle.json"
```

## Configuration Reference Tables

### Endpoint Configuration

The `endpoint` field can be configured as either a network address or a Unix socket:

- Network address: standard TCP address for gRPC/HTTP/2 connections (e.g., `0.0.0.0:8080`, `example.com:443`)
- Unix socket: local socket file path prefixed with `unix://` (e.g., `unix:///var/run/slim.sock`)

!!! warning "Unix Socket Limitations"
    When using Unix sockets, TLS and other transport-related options (such as `tls`, `keepalive`, `proxy`) are not supported and will be ignored. Unix sockets provide local inter-process communication without network transport.

### Server Configuration Options

| Field | Type | Required | Default | Description | Required When |
|-------|------|----------|---------|-------------|---------------|
| `endpoint` | string | ✅ | - | Listen address (network or unix socket) | Always |
| `tls.insecure` | boolean | ❌ | `false` | Disable TLS | - |
| `tls.source` | TlsSource | ⚠️ | `none` | Server certificate source | Required when `tls.insecure=false` |
| `tls.client_ca` | CaSource | ❌ | `none` | Client CA for mTLS | Optional (enables client cert verification) |
| `tls.tls_version` | string | ❌ | `"tls1.3"` | TLS protocol version | - |
| `http2_only` | boolean | ❌ | `true` | HTTP/2 only mode | - |
| `max_frame_size` | integer | ❌ | `4` | Max message size (MiB) | - |
| `max_concurrent_streams` | integer | ❌ | `100` | Max concurrent streams | - |
| `read_buffer_size` | integer | ❌ | `1048576` | Read buffer (bytes) | - |
| `write_buffer_size` | integer | ❌ | `1048576` | Write buffer (bytes) | - |
| `keepalive.max_connection_idle` | duration | ❌ | `"1h"` | Idle timeout | - |
| `keepalive.max_connection_age` | duration | ❌ | `"2h"` | Max connection age | - |
| `keepalive.time` | duration | ❌ | `"2m"` | Keepalive interval | - |
| `keepalive.timeout` | duration | ❌ | `"20s"` | Keepalive timeout | - |
| `tcp_nodelay` | boolean | ❌ | `true` | Set TCP_NODELAY on accepted connections | - |
| `auth` | AuthConfig | ❌ | `none` | Authentication config | - |
| `metadata` | object | ❌ | `null` | User metadata | - |

### Client Configuration Options

| Field | Type | Required | Default | Description | Required When |
|-------|------|----------|---------|-------------|---------------|
| `endpoint` | string | ✅ | - | Target endpoint (network or unix socket) | Always |
| `origin` | string | ❌ | `null` | Origin override | - |
| `server_name` | string | ❌ | `null` | SNI override | - |
| `tls.insecure` | boolean | ❌ | `false` | Disable TLS | - |
| `tls.insecure_skip_verify` | boolean | ❌ | `false` | Skip server verification | - |
| `tls.source` | TlsSource | ❌ | `none` | Client certificate | Optional (for mTLS) |
| `tls.ca_source` | CaSource | ❌ | `none` | Server CA verification | Optional (for server verification) |
| `tls.tls_version` | string | ❌ | `"tls1.3"` | TLS protocol version | - |
| `tls.include_system_ca_certs_pool` | boolean | ❌ | `true` | Include system CAs | - |
| `connect_timeout` | duration | ❌ | `"0s"` | Connection timeout | - |
| `request_timeout` | duration | ❌ | `"0s"` | Request timeout | - |
| `buffer_size` | integer | ❌ | `null` | Read buffer size | - |
| `headers` | map | ❌ | `{}` | Custom headers | - |
| `rate_limit` | string | ❌ | `null` | Rate limiting | - |
| `keepalive` | KeepaliveConfig | ❌ | `null` | Keepalive settings | - |
| `tcp_nodelay` | boolean | ❌ | `true` | Set TCP_NODELAY on the connection | - |
| `proxy` | ProxyConfig | ❌ | - | HTTP proxy config | - |
| `auth` | AuthConfig | ❌ | `none` | Authentication config | - |
| `backoff` | BackoffConfig | ❌ | fixed_interval 2s | Retry backoff | - |
| `metadata` | object | ❌ | `null` | User metadata | - |

### Authentication Types

| Type | Server | Client | Description | Required Fields |
|------|--------|--------|-------------|-----------------|
| `basic` | ✅ | ✅ | Username/password | `username`, `password` |
| `jwt` | ✅ | ✅ | Dynamic JWT generation | `key` (with `algorithm`, `format`, `key.file` or `key.data`) |
| `static_jwt` | ❌ | ✅ | Pre-generated JWT from file | `file` |
| `oidc` | ✅ | ✅ | Tokens from an external OIDC provider | `issuer_url`; `audience` on a server, `client_id` plus one credential on a client |
| `none` | ✅ | ✅ | No authentication | None |

!!! note
    SPIRE is not a separate authentication type. Instead, SPIRE provides authentication through the TLS layer and the JWT layer.

    SPIRE configuration is done in the `tls` section, not the `auth` section. See [TLS Configuration](#tls-configuration) and [Native SPIRE Integration](#native-spire-integration) for more information.

**JWT Key Requirements:**

- `key.type` - Required: `encoding`, `decoding`, or `autoresolve`
- `key.algorithm` - Required when `type` is `encoding` or `decoding`
- `key.format` - Required when `type` is `encoding` or `decoding` (values: `pem`, `jwk`, `jwks`)
- `key.key.file` or `key.key.data` - Required: one must be provided
- `claims.issuer` - Required when `type` is `autoresolve`, unless `allow_any_issuer: true`

### TLS Source Types

| Type | Required Fields | Optional Fields | Description |
|------|-----------------|-----------------|-------------|
| `file` | `cert`, `key` | - | Load certificates from files |
| `pem` | `cert`, `key` | - | Inline PEM certificate data |
| `spire` | - | `socket_path`, `jwt_audiences`, `target_spiffe_id`, `trust_domains` | SPIRE Workload API integration |
| `none` | - | - | No TLS source configured |

**SPIRE Field Details:**

- `socket_path` - Optional (defaults to `SPIFFE_ENDPOINT_SOCKET` env var)
- `jwt_audiences` - Optional (defaults to `["slim"]`)
- `target_spiffe_id` - Optional (for requesting specific SPIFFE ID)
- `trust_domains` - Optional (for X.509 bundle retrieval override)

### CA Source Types

| Type | Required Fields | Optional Fields | Description |
|------|-----------------|-----------------|-------------|
| `file` | `path` | - | Load CA certificates from file |
| `pem` | `data` | - | Inline PEM CA certificate data |
| `spire` | - | `socket_path`, `jwt_audiences`, `target_spiffe_id`, `trust_domains` | SPIRE trust bundle |
| `none` | - | - | No CA source configured |

**SPIRE Field Details:**

- `socket_path` - Optional (defaults to `SPIFFE_ENDPOINT_SOCKET` env var)
- `jwt_audiences` - Optional (defaults to `["slim"]`)
- `target_spiffe_id` - Optional (for requesting specific SPIFFE ID)
- `trust_domains` - Optional (for bundle retrieval override)
