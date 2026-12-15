# Go SDK

The SLIM Go SDK (`github.com/agntcy/slim-bindings-go/v3`) provides an idiomatic Go API for building applications on SLIM. Bindings are generated from the same Rust core as every other language binding via [uniffi-bindgen-go](https://github.com/NordSecurity/uniffi-bindgen-go), with native libraries loaded through CGO.

## Requirements

| | |
|---|---|
| **Runtime** | Go 1.23 or higher |
| **Package** | [`github.com/agntcy/slim-bindings-go/v3`](https://github.com/agntcy/slim-bindings-go) |
| **Build tools** | C compiler (GCC or Clang) for CGO |
| **Examples** | [go/examples](https://github.com/agntcy/slim-bindings/tree/main/go/examples) in slim-bindings |

Go's module system requires source hosting rather than a package registry, so the binding is distributed as a separate module. After `go get`, run the setup tool once to install native libraries for your platform.

!!! warning "CGO Requirement"
    The Go bindings use native libraries via [CGO](https://pkg.go.dev/cmd/cgo). A C compiler must be installed.

## Installation

```bash
go get github.com/agntcy/slim-bindings-go/v3
```

Then run the setup tool to install the native libraries:

```bash
go run github.com/agntcy/slim-bindings-go/v3/cmd/slim-bindings-setup
```

The tool downloads the native library for your OS and architecture from the matching GitHub release and caches it under `$GOPATH/.cgo-cache/slim-bindings/<version>`. Run it again whenever you upgrade to a new binding version.

Import the package under the `slim` alias used throughout these docs:

```go
import slim "github.com/agntcy/slim-bindings-go/v3"
```

## Getting Started

The [SDK tutorials](./tutorials/index.md) build a full application step by step — initialising the service, connecting to a node, creating an app, opening sessions, receiving messages, and adding persistence — with Go snippets shown alongside every other binding.

Start with [Connecting to SLIM](./tutorials/tutorial-connect.md).

## API Overview

| Type | Description |
|---|---|
| `slim` package | Static entry point for initialisation and global service access |
| `Service` | Manages connections and creates apps |
| `App` | Application handle for sessions, subscriptions, and routing |
| `Session` | Session for sending and receiving messages |
| `Name` | Identity in `org/namespace/app` format |
| `ReceivedMessage` | Received message with `Payload` (bytes) and context metadata |
| `SessionConfig` | Session configuration (type, MLS, retries) |
| `ClientConfig` | Client connection configuration (endpoint, TLS, transport auth) |
| `ServerConfig` | Server listen configuration (endpoint, TLS, transport auth) |
| `OidcConfig` | OIDC transport authentication settings |
| `OidcPolicyConfig` | Claim-based access policy (`OidcPolicyConfigCel`, `Rego`, `RegoFile`) |

Call `app.Destroy()` when finished to release native resources.

### Session Configuration

```go
config := slim.SessionConfig{
    SessionType: slim.SessionTypePointToPoint,
    MlsSettings: &slim.MlsSettings{HeaderIntegrityValidationPercent: 100},
}

session, err := app.CreateSessionAndWaitAsync(config, remoteName)
if err != nil {
    log.Fatal(err)
}
```

`MaxRetries` and `Interval` are `*uint32` and `*time.Duration`; leaving either one nil gives fire-and-forget delivery (no acknowledgements, no retransmission). A nil `MlsSettings` disables MLS.

## App Identity

An app is created with one of three identities, described in [Creating an App](./tutorials/tutorial-app.md#other-app-identities).

| Identity | Call on `Service` |
|---|---|
| Shared secret (development only) | `CreateAppWithSecret(name, secret)` |
| `did:key` | `CreateAppWithDidKey(name, privateKeyPem, trustedKeys, direction)` |
| Custom (`IdentityProvider` and `IdentityVerifier`) | `CreateAppWithCustomIdentity(name, provider, verifier, direction)` |

Each also has an `Async` variant, which blocks the same way in Go, and the package has matching constructors (`AppNewWithDidKey`, `AppNewWithCustomIdentity`). `DidKeyOfPrivateKey(privateKeyPem)` returns an app's `did:key`, and `GenerateSignatureKeys()` creates a key pair for a custom `IdentityProvider`.

## Transport Authentication

Separate from the app identity passed to `CreateAppWithSecret`, the gRPC connection to a SLIM node can carry its own credentials via `ClientConfig.Auth`.

### OIDC (client credentials)

Optional fields are pointers. The OIDC snippets use a small package-level helper to take the address of a literal:

```go
func ptr[T any](v T) *T { return &v }
```

```go
timeout := 30 * time.Second
var auth slim.ClientAuthenticationConfig = slim.ClientAuthenticationConfigOidc{
    Config: slim.OidcConfig{
        IssuerUrl:    "https://auth.example.com",
        ClientId:     ptr("my-client"),
        ClientSecret: ptr("s3cr3t"),
        Scope:        ptr("openid profile"),
        Timeout:      &timeout,
    },
}

config := slim.NewInsecureClientConfig("http://127.0.0.1:46357")
config.Auth = &auth
connID, err := service.ConnectAsync(config)
```

For the refresh-token flow, set `RefreshToken` (or `RefreshTokenFile`, which is rewritten in place as tokens rotate) instead of `ClientSecret`.

### OIDC (server verification)

```go
jwksTTL := time.Hour
var policy slim.OidcPolicyConfig = slim.OidcPolicyConfigCel{
    Expression: `"admin" in claims.groups`,
}
var auth slim.ServerAuthenticationConfig = slim.ServerAuthenticationConfigOidc{
    Config: slim.OidcConfig{
        IssuerUrl: "https://auth.example.com",
        Audience:  ptr("slim"),
        JwksTtl:   &jwksTTL,
        Policy:    &policy,
    },
}

config := slim.NewInsecureServerConfig("127.0.0.1:46357")
config.Auth = &auth
```

`Policy` accepts `OidcPolicyConfigCel`, `OidcPolicyConfigRego` (which must define `package slim.auth` with `default allow = false`), or `OidcPolicyConfigRegoFile`.

### JSON configuration

`NewConfigFromJson` accepts a full gRPC client config covering TLS material, backoff, and every authentication mode:

```json
{
  "endpoint": "http://127.0.0.1:46357",
  "tls": { "insecure": true },
  "auth": {
    "type": "oidc",
    "issuer_url": "https://auth.example.com",
    "client_id": "my-client",
    "client_secret": "s3cr3t"
  }
}
```

The format follows the [client configuration schema](https://github.com/agntcy/slim/blob/main/crates/config/src/schema/client-config.schema.json) in the slim repository. The generated schema does not yet list the `oidc` auth type; its field names follow [`crates/config/src/client.rs`](https://github.com/agntcy/slim/blob/main/crates/config/src/client.rs) and [`crates/config/src/auth/oidc.rs`](https://github.com/agntcy/slim/blob/main/crates/config/src/auth/oidc.rs).

## SLIMRPC

The Go SDK includes SLIMRPC support for Protobuf-based RPC over SLIM. Install the `protoc-gen-slimrpc-go` plugin and add it to your `buf.gen.yaml` alongside the standard Go protobuf plugin. See the [SLIMRPC Compiler](./slimrpc/compiler.md) and the [Serving](./tutorials/slimrpc/tutorial-serve.md) and [Client](./tutorials/slimrpc/tutorial-client.md) tutorials.

## Examples

The [slim-bindings/go](https://github.com/agntcy/slim-bindings/tree/main/go) directory includes complete working examples:

| Example | Description |
|---|---|
| `examples/point_to_point` | 1:1 messaging with request/reply |
| `examples/group` | Group sessions with moderator/participant roles |
| `examples/slimrpc/simple` | Protobuf RPC over SLIM |
| `examples/server` | SLIM data plane server |

**Point-to-point:**

```bash
cd go
task examples:p2p:alice       # Receiver
task examples:p2p:no-mls:bob  # Sender (in another terminal)
```

**SLIMRPC** (requires a running SLIM node and generated proto code):

```bash
task examples:rpc:server
task examples:rpc:client
```

## Platform Support

| Platform | Architecture | Status |
|---|---|---|
| Linux | x86_64 | Supported |
| Linux | aarch64 | Supported |
| macOS | x86_64 | Supported |
| macOS | aarch64 (Apple Silicon) | Supported |
| Windows | x86_64 | Supported |

## Building from Source

To build the Go SDK from the slim-bindings repository:

```bash
git clone https://github.com/agntcy/slim-bindings
cd slim-bindings/go

task generate   # regenerate Go bindings from Rust artifacts
task build
task test
```

See the [go README](https://github.com/agntcy/slim-bindings/blob/main/go/slim_bindings/README.md) for the full list of development tasks.

## Next Steps

- [Connecting to SLIM](./tutorials/tutorial-connect.md) — Initialise the service and connect to a node
- [Creating an App](./tutorials/tutorial-app.md) — Register an application identity
- [Creating a Session](./tutorials/tutorial-session.md) — Open a point-to-point or group session
- [SLIMRPC](./slimrpc/index.md) — Protobuf RPC over SLIM
