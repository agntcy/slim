# Node.js SDK

The SLIM Node.js SDK (`@agntcy/slim-bindings`) provides a TypeScript-friendly API for building applications on SLIM. Bindings are generated from the same Rust core as every other language binding via UniFFI, with native ESM modules and optional platform-specific native addons published to npm.

## Requirements

| | |
|---|---|
| **Runtime** | Node.js 18 or higher |
| **Package** | [`@agntcy/slim-bindings`](https://www.npmjs.com/package/@agntcy/slim-bindings) on npm |
| **Module format** | Native ESM (`import` only — `require()` is not supported) |
| **Examples** | [node/examples](https://github.com/agntcy/slim-bindings/tree/main/node/examples) in slim-bindings |

npm installs this package and, when published for your OS/arch, the matching optional native addon (`@agntcy/slim-bindings-*`). Full TypeScript types ship under `types/` in the published package.

## Installation

=== "npm"

    ```bash
    npm install @agntcy/slim-bindings
    ```

=== "yarn"

    ```bash
    yarn add @agntcy/slim-bindings
    ```

=== "pnpm"

    ```bash
    pnpm add @agntcy/slim-bindings
    ```

## Getting Started

The [SDK tutorials](./tutorials/index.md) build a full application step by step — initialising the service, connecting to a node, creating an app, opening sessions, receiving messages, and adding persistence — with Node.js snippets shown alongside every other binding.

Start with [Connecting to SLIM](./tutorials/tutorial-connect.md).

## API Overview

| Type | Description |
|---|---|
| Default export | Static entry point for initialisation and global service access |
| `Service` | Manages connections and creates apps |
| `App` | Application handle for sessions, subscriptions, and routing |
| `Session` | Session for sending and receiving messages |
| `Name` | Identity in `org/namespace/app` format |
| `ReceivedMessage` | Received message with `payload` (bytes) and context metadata |
| `SessionConfig` | Session configuration (type, MLS, retries) |
| `ClientConfig` | Client connection configuration (endpoint, TLS, transport auth) |
| `ServerConfig` | Server listen configuration (endpoint, TLS, transport auth) |
| `OidcConfig` | OIDC transport authentication settings |
| `OidcPolicyConfig` | Claim-based access policy (`Cel`, `Rego`, `RegoFile`) |

### Type notes

64-bit values (like the connection ID from `connectAsync`) are real `bigint` end to end — pass them through as-is rather than converting to `Number`. Enum-typed fields (like `SessionConfig.sessionType`) are real TypeScript enums (`SessionType.PointToPoint`), not string literals.

### Session Configuration

```typescript
import slimBindings, { type SessionConfig } from '@agntcy/slim-bindings';

const sessionConfig: SessionConfig = {
  sessionType: slimBindings.SessionType.PointToPoint,
  metadata: new Map(),
  mlsSettings: { headerIntegrityValidationPercent: 100 },
};

const session = await app.createSessionAndWaitAsync(sessionConfig, remoteName);
```

Annotate the object as `SessionConfig` rather than leaving it inferred — that is what catches an unknown field, which is otherwise accepted and silently ignored. `metadata` is required, omitting `maxRetries` or `interval` gives fire-and-forget delivery (no acknowledgements, no retransmission), and omitting `mlsSettings` disables MLS. The type comes from a named import: the default export is a value, so `slimBindings.SessionConfig` is not a type.

## App Identity

An app is created with one of three identities, described in [Creating an App](./tutorials/tutorial-app.md#other-app-identities).

| Identity | Call on `Service` |
|---|---|
| Shared secret (development only) | `createAppWithSecret(name, secret)` |
| `did:key` | `createAppWithDidKeyAsync(name, privateKeyPem, trustedKeys, direction)` |
| Custom (`IdentityProvider` and `IdentityVerifier`) | `createAppWithCustomIdentityAsync(name, provider, verifier, direction)` |

The did:key and custom calls return a `Promise`; the variants without `Async` block the event loop until the app is created. `App` has matching constructors (`App.newWithDidKeyAsync`, `App.newWithCustomIdentityAsync`). `didKeyOfPrivateKey(privateKeyPem)` returns an app's `did:key`, and `generateSignatureKeys()` creates a key pair for a custom `IdentityProvider`.

## Transport Authentication

Separate from the app identity passed to `createAppWithSecret`, the gRPC connection to a SLIM node can carry its own credentials via `config.auth`.

### OIDC (client credentials)

```typescript
const config = slimBindings.newInsecureClientConfig('http://127.0.0.1:46357');
config.auth = new slimBindings.ClientAuthenticationConfig.Oidc({
  config: {
    issuerUrl: 'https://auth.example.com',
    clientId: 'my-client',
    clientSecret: 's3cr3t',
    scope: 'openid profile',
    timeout: 30_000,  // durations are milliseconds
  },
});

const connId = await service.connectAsync(config);
```

For the refresh-token flow, set `refreshToken` (or `refreshTokenFile`, which is rewritten in place as tokens rotate) instead of `clientSecret`.

### OIDC (server verification)

```typescript
const config = slimBindings.newInsecureServerConfig('0.0.0.0:46357');
config.auth = new slimBindings.ServerAuthenticationConfig.Oidc({
  config: {
    issuerUrl: 'https://auth.example.com',
    audience: 'slim',
    jwksTtl: 3_600_000,
    policy: new slimBindings.OidcPolicyConfig.Cel({
      expression: '"admin" in claims.groups',
    }),
  },
});

await service.runServerAsync(config);
```

`policy` accepts `OidcPolicyConfig.Cel`, `OidcPolicyConfig.Rego` (which must define `package slim.auth` with `default allow = false`), or `OidcPolicyConfig.RegoFile`.

### JSON configuration

`newConfigFromJson` accepts a full gRPC client config covering TLS material, backoff, and every authentication mode:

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

The Node.js SDK includes SLIMRPC support for Protobuf-based RPC over SLIM. Install the `protoc-gen-slimrpc-node` plugin and add it to your `buf.gen.yaml` alongside the standard protobuf-es plugin. The generated code needs the protobuf-es runtime in your project: `npm install @bufbuild/protobuf` (v2). See the [SLIMRPC Compiler](./slimrpc/compiler.md) and the [Serving](./tutorials/slimrpc/tutorial-serve.md) and [Client](./tutorials/slimrpc/tutorial-client.md) tutorials.

## Examples

The [slim-bindings/node](https://github.com/agntcy/slim-bindings/tree/main/node) directory includes complete working examples:

| Example | Description |
|---|---|
| `examples/point-to-point-alice.ts` | 1:1 messaging receiver |
| `examples/point-to-point-bob.ts` | 1:1 messaging sender |
| `examples/group.ts` | Group sessions with moderator/participant roles |
| `examples/slimrpc/simple` | Protobuf RPC over SLIM |

**Point-to-point:**

```bash
cd node
task example:server  # SLIM node (also installs the example dependencies)
task example:alice   # Receiver (in another terminal)
task example:bob     # Sender (in a third terminal)
```

**SLIMRPC** (requires a running SLIM node and generated proto code):

```bash
task example:slimrpc:server
task example:slimrpc:client
```

## Platform Support

| Platform | Architecture | Status |
|---|---|---|
| Linux | x86_64 | Supported |
| Linux | aarch64 | Supported |
| Linux (musl) | x86_64 | Supported |
| Linux (musl) | aarch64 | Supported |
| macOS | x86_64 | Supported |
| macOS | aarch64 (Apple Silicon) | Supported |
| Windows | x86_64 | Supported |
| Windows | aarch64 | Supported |

If install fails with a native-load error, your platform/version combination may not have a published binary yet. Build from source or check the [node README](https://github.com/agntcy/slim-bindings/blob/main/node/README_dev.md) for maintainer instructions.

## Building from Source

To build the Node.js SDK from the slim-bindings repository:

```bash
git clone https://github.com/agntcy/slim-bindings
cd slim-bindings/node

npm install
task generate           # regenerate the bindings and build the native addon
task test:integration   # starts its own embedded SLIM server
```

See [README_dev.md](https://github.com/agntcy/slim-bindings/blob/main/node/README_dev.md) for generator setup, Task commands, and publishing.

## Next Steps

- [Connecting to SLIM](./tutorials/tutorial-connect.md) — Initialise the service and connect to a node
- [Creating an App](./tutorials/tutorial-app.md) — Register an application identity
- [Creating a Session](./tutorials/tutorial-session.md) — Open a point-to-point or group session
- [SLIMRPC](./slimrpc/index.md) — Protobuf RPC over SLIM
