# Authentication

SLIM has two authentication mechanisms, and they answer different questions.

- **Network authentication** authenticates a link. It runs on each connection between an application and a SLIM node, or between two SLIM nodes, and with TLS or mTLS it tells each side who the peer at the other end of that connection is. It says nothing about the end participants: it does not establish which application a message came from, or whether the endpoint that claims to have sent it is the one that did.
- **End-to-end authentication** authenticates the endpoints of a session. It runs in the session layer inside each application node, which verifies the identity of the application that sends a message and the identity of the application that receives it and, with MLS, the sender of every data message. It holds however many SLIM nodes forward the messages in between, and it is independent of them.

Network authentication on its own gives no end-to-end guarantee. An application whose messages travel over an authenticated link is not authenticated by it, and a node that has authenticated a link still cannot tell which application originated a message that arrives over that link.

```mermaid
graph LR
    subgraph "Application node A"
        APP_A["Application"]
        SES_A["Session layer"]
        DP_A["Data plane client"]
        APP_A --> SES_A --> DP_A
    end

    subgraph "SLIM network"
        NODE_1["SLIM node"]
        NODE_2["SLIM node"]
        NODE_1 <-- "network authentication" --> NODE_2
    end

    subgraph "Application node B"
        DP_B["Data plane client"]
        SES_B["Session layer"]
        APP_B["Application"]
        DP_B --> SES_B --> APP_B
    end

    DP_A <-- "network authentication" --> NODE_1
    NODE_2 <-- "network authentication" --> DP_B
    SES_A -.->|"end-to-end authentication"| SES_B
```

Network authentication stops at each hop: a node authenticates the client that connects to it, and two nodes authenticate each other. End-to-end authentication runs from the session layer in one application node to the session layer in the other. The nodes in between forward the messages and hold none of the session's keys, so they are not part of that trust boundary and nothing they do is needed for it to hold.

| | Network authentication | End-to-end authentication |
|---|---|---|
| Runs on | Each link: client to node, node to node | Each session: application to application |
| Proves | The peer on this connection holds the certificate, or the credentials, that the other end accepts | The endpoint holds a credential for the identity it claims, and with MLS the sender of every data message is the member whose identity was verified |
| Does not prove | Which application is behind the node it talks to, or where a forwarded message came from | That the links it crossed were authenticated, or who forwarded the message. It does not depend on either |
| If a forwarding node is compromised | Every message that node forwards is only as trustworthy as that node | With MLS, messages stay authenticated, and unreadable to that node |

## Network authentication

Connections between clients and SLIM nodes, and between SLIM nodes themselves, can be secured with TLS. This encrypts traffic in transit and, when mutual TLS (mTLS) is used, provides cryptographic authentication at the connection level.

- **TLS**: encrypts traffic; clients verify the server certificate against a trusted CA.
- **mTLS**: both sides present and verify certificates, providing mutual connection-level authentication. A server verifies client certificates against the CA in its `client_ca`.

Network authentication is configured on the data plane, per server and per client, so every hop has its own; [Data Plane Configuration](../components/data-plane/config.md) covers the TLS, mTLS and certificate settings. A server can also require credentials in its `auth` block (`basic`, `jwt` or `oidc`, and `spire` on Unix hosts), which are checked on the requests that use the connection and identify the caller of that node's API.

What it authenticates is the connection: the client that opened it, or the node at the other end of a link. Because messages are forwarded hop by hop, the authentication one node performs says nothing about the links before or after its own, and nothing about the identity a session uses.

## End-to-end authentication

The session layer authenticates the endpoints themselves. Each application has an identity, carried as an identity token that is signed with its credential and travels with every message it sends, and the receiving session verifies that token in the application node rather than trusting the link the message arrived on. No forwarding node takes part in it.

A session verifies a join request before it accepts it, always, so the peer it is set up with is authenticated at that point. A node also verifies a discovery request before it replies to it, whenever MLS is enabled or identity binding is on; with both off, the request is answered without an end-to-end check. With MLS the session also verifies every control message, and it decrypts each data message with the group key and learns which member sent it, so a message that carries another member's name id is dropped once identity binding is enforced. Without MLS it verifies no data message at all.

!!! warning "Without MLS, data messages are not authenticated end to end"
    The joining side is still verified when the session is set up, and [identity binding](#name-ids-and-identity-binding) still covers the control messages after it when it is enabled, but a data message is delivered with whatever identity and name its header carries. Nothing checks that its sender is the participant it claims to be, so anything able to put a message on the session's path, a compromised SLIM node included, can send one under another participant's name. Enable MLS wherever the sender of a data message has to be proved rather than read from the header.

### Application identity

Every SLIM application has an identity, a string identifier that travels with every message the application sends. The form of this identifier depends on the credential method in use:

| Credential method | Identity |
|-------------------|----------|
| Shared secret | `<base_name>_<random_suffix>`, derived from the application name with a unique random component |
| JWT | The `sub` (subject) claim of the JWT, set by the token issuer |
| SPIRE | The SPIFFE ID from the JWT-SVID (e.g. `spiffe://domain.test/ns/default/sa/my-app`) |
| Custom identity | The `sub` your provider returns and your verifier reports, in the form your scheme uses |

The credential does not authenticate the application to the SLIM node as in a login model. It determines how the application's identity token is signed when sending and verified when receiving.

### Name ids and identity binding

An application's name id, the last component of its name, is the XXH3-128 hash of its identity, and a multicast channel's ids are derived from its moderator's identity. Sessions check these against the identities they verify:

- **Control messages:** a join request and an invite reply pinned to an identity are always verified, and with MLS so is every control message. With identity binding set to `warn` or `enforce`, every control message is checked the same way, so that its sender's name id can be held to the identity it verifies as.
- **Payloads:** a control message's payload and metadata are signed too, with the key that signs its header, except trace context that nodes add in transit. Where the message is verified, a payload signature that doesn't verify is refused. A payload with no signature comes from a peer that predates payload signatures, and is dropped only under `enforce`.
- **Invites:** a moderator accepts replies only from the name it invited, and the join reply must name its sender and, with MLS, carry a key package for that same identity. An invitee joins only a channel derived from the moderator's verified identity, which is refused under `enforce`.
- **Membership:** a participant accepts group updates, removals, welcomes, the group's close and further invites only from its moderator, and a member may announce only its own state.
- **Data messages:** with MLS, a message's source name id must be the one its MLS sender's identity derives, so a group member can't send under another member's name once the checks are enforced.

The `SLIM_IDENTITY_BINDING` environment variable sets what happens on a mismatch: `warn` (the default) logs it, `enforce` drops the message, and `off` turns the checks off. Before setting `enforce`, check the logs for mismatches from applications whose identity provider can't report an id, and from channels that aren't created by their moderator.

A caller can also require a specific identity. `App::create_session_pinned`, for a point-to-point session, and `SessionController::invite_participant_pinned`, for a group member, admit the peer only if it is verified as the given `sub`, which is its DID for a `did:key` identity. A peer verified as anyone else is refused, whatever `SLIM_IDENTITY_BINDING` is set to. With MLS, `SessionController::peer_identity` and `participant_identity` return the identity each peer was verified as.

## Credential Methods

These are the credentials that sign the identity token the session layer verifies end to end.

### Shared Secret

A symmetric key used to sign and verify application identity tokens. Each application's identity is independently generated from a base name (derived from the application name) plus a random suffix. When the application sends a message, SLIM creates a token containing the identity and signs it with an HMAC keyed by the shared secret. When a session receives a message, it verifies the HMAC using the same secret: if verification passes, the sender's identity is trusted, and if not, the message is dropped.

**Properties:**

- Simple to configure, with no external infrastructure required
- Any application holding the same secret can verify messages from any other holder, and, symmetrically, can *sign* as any identity that shares the secret. There is no per-application isolation and no non-repudiation: the secret proves membership in the group, not which member sent a given message.
- Each application has a unique identity (base name + random suffix); the secret only governs whether that identity is trusted
- A single leaked secret compromises every identity that uses it, and rotation means redistributing the new secret to every holder at once

**Use when:** Development, local testing, or closed internal networks where all participants are equally trusted. Prefer JWT or SPIRE for anything else: both give each application its own credential, so with MLS and identity binding set to `enforce`, one compromised application can't impersonate the rest.

### JWT (JSON Web Tokens)

The application holds a signed JWT. The `sub` (subject) claim of the JWT is the application's identity. When the application sends a message, the JWT is included as the identity token. When a session receives a message, it verifies the JWT signature using the issuer's public key or JWKS endpoint; if valid, the `sub` claim is accepted as the sender's identity.

Tokens can come from:

- **An external identity provider**: any OIDC-compatible IdP issues tokens; SLIM verifies them against the provider's public key or JWKS endpoint.
- **SLIM-issued tokens**: a SLIM node can sign and issue tokens directly if provided with a private signing key, useful when no external IdP is available.

With a trust list of peer keys, such as a JWKS of `did:key` identities, every listed key can sign a valid token. SLIM therefore also checks that a token's `sub` belongs to the key that signed it: it must be that key's `kid` or, for an Ed25519 key, its `did:key`. The `jwt` app identity always runs this check, in the mode set by the `SLIM_IDENTITY_BINDING` environment variable: `warn` (the default) logs a mismatch, `enforce` rejects the token, and `off` turns the check off. A JWT verifier configured by hand runs it when `subject_binding` is set. Tokens from an identity provider's keys aren't checked, because the provider vouches for each `sub`.

**Properties:**

- Tokens are short-lived and can be revoked at expiry
- Each application has a distinct identity tied to the `sub` claim set by the issuer
- Stateless verification: receivers only need the issuer's public key

**Use when:** Service-to-service authentication with an existing identity provider, or when per-application credential differentiation is needed without a full PKI.

### did:key

The application's identity is the [`did:key`](https://w3c-ccg.github.io/did-key-spec/) of an Ed25519 key that it holds. When the application sends a message, SLIM signs a short-lived JWT with that key (`EdDSA`) whose issuer and subject are the `did:key`. A receiver verifies it against a **trust anchor**, the JWKS of the public keys of the applications it accepts, and checks that the token's subject is the `did:key` of the key that signed it. No identity provider, certificate authority or shared secret is involved: an application is identified by its key, and the receiver decides whose keys it trusts.

An application is created from two inputs:

- **The private key**: an Ed25519 key as a PKCS#8 PEM document (`-----BEGIN PRIVATE KEY-----`), such as `openssl genpkey -algorithm ed25519` writes. The application's identity is its `did:key`.
- **The trust anchor**: a JWKS (JSON) with one `OKP` `Ed25519` JWK (`{"kty":"OKP","crv":"Ed25519","x":"…"}`) per application that it accepts. It has to list the application's own key too, because MLS verifies the application's own token against it. SLIM rejects a JWKS that doesn't, and the error names the `did:key` to add.

In Rust, with `slim-service`:

```rust
let (app, notifications) = service
    .create_app_with_did_key(&app_name, &private_key_pem, &trusted_keys_jwks)
    .await?;
```

`create_app_with_did_key_and_direction` also takes the traffic direction. The `slim-bindings` crate exposes the same helper as `Service.create_app_with_did_key` and `create_app_with_did_key_async`, and as the `App` constructors `new_with_did_key` and `new_with_did_key_async`, with the two keys as strings. `did_key_of_private_key` returns the `did:key` of a private key, which is the identity that peers list in their trust anchor. In every case the identity is initialized when the application is created.

To try it, the Rust `sender` and `receiver` examples of `slim-bindings` take `--private-key` (a PEM file) and `--trusted-keys` (a JWKS file) instead of a shared secret, and `examples/did_key/generate-keys.sh` writes one key per application and a JWKS that lists them all:

```bash
crates/slim-bindings/examples/did_key/generate-keys.sh /tmp/keys alice bob
cargo run --example receiver -- --local agntcy/ns/alice \
  --private-key /tmp/keys/alice.pem --trusted-keys /tmp/keys/trusted-keys.jwks
cargo run --example sender -- --local agntcy/ns/bob \
  --private-key /tmp/keys/bob.pem --trusted-keys /tmp/keys/trusted-keys.jwks \
  --session-type p2p --participants agntcy/ns/alice
```

**Properties:**

- Each application has its own credential, so with MLS and identity binding set to `enforce`, one compromised application can't impersonate the others
- The identity is the key itself: there is nothing to issue, renew or revoke centrally. Removing a key from a trust anchor stops that application from being accepted by those that use it
- Only Ed25519 keys are supported
- The members of a group session verify each other, so every member's trust anchor must list every other member. A peer that is not in an application's trust anchor can't start a session with it

**Use when:** You want per-application credentials without running an identity provider or a SPIRE deployment, and the set of applications that trust each other can be distributed as a list of public keys.

### SPIRE / SPIFFE

[SPIFFE](https://spiffe.io/) (Secure Production Identity Framework For Everyone) is a standard for workload identity. [SPIRE](https://spiffe.io/docs/latest/spire-about/) is its reference implementation, issuing JWT-SVIDs to workloads via a local agent socket.

SLIM integrates with SPIRE by consuming JWT-SVIDs from the SPIRE Workload API. The SPIFFE ID embedded in the JWT-SVID (e.g. `spiffe://domain.test/ns/default/sa/my-app`) is the application's identity. When a session receives a message, it validates the JWT-SVID against the SPIRE trust bundle (JWT bundle set); if valid, the SPIFFE ID is accepted as the sender's identity.

**Properties:**

- **Zero-secret bootstrapping**: no static secrets or certificates need to be distributed to workloads
- **Automatic rotation**: SPIRE rotates JWT-SVIDs before expiry; applications receive fresh credentials without restart
- **Workload attestation**: SPIRE verifies the identity of the requesting workload (Kubernetes ServiceAccount, process attributes, etc.) before issuing credentials, making impersonation very difficult

**Use when:** Production deployments, especially Kubernetes, where strong workload identity and automatic rotation are required.

### Custom identity (language bindings)

The four methods above are selected by configuration. When none of them matches how your platform issues credentials, the language bindings let you supply the identity yourself: implement the `IdentityProvider` and `IdentityVerifier` traits and pass the objects to the app instead of the configuration enums. The provider mints the token and signs the session control messages; the verifier checks peers' tokens and returns the subject and the public key SLIM needs to check their signatures.

**Use when:** Your platform already issues a credential SLIM does not speak, such as a cloud workload token or an OAuth access token with a DPoP confirmation, or when signing keys have to stay in a HSM or secret manager. See [Custom Identity Providers](./custom-identity.md) for the contract and a worked example.

## Choosing a Credential Method

| Method | Application identity | Rotation | Workload attestation | Recommended for |
|--------|---------------------|---------|---------------------|-----------------|
| Shared secret | Base name + random suffix | Manual | No | Development, trusted LANs |
| JWT (external IdP) | `sub` claim from token | Token expiry | IdP-dependent | Existing IdP integration |
| JWT (SLIM-issued) | `sub` claim from token | Token expiry | No | Simple production, no IdP |
| did:key | `did:key` of the application's Ed25519 key | Replace the key and the trust anchors | No | Per-application keys without an IdP |
| SPIRE | SPIFFE ID | Automatic | Yes | Production, Kubernetes |
| Custom identity | The `sub` your provider defines | Your scheme | Your scheme | Credentials your platform already issues |

## Related

- [Naming](./naming.md): how SLIM names map to application identities
- [Sessions](./sessions/index.md): point-to-point and group sessions, and which of them use MLS
- [Custom Identity Providers](./custom-identity.md): implement your own identity provider and verifier in a language binding
- [SLIM Data Plane Configuration](../components/data-plane/config.md): configure TLS, mTLS, shared secret, and JWT on a SLIM node
- [Kubernetes Deployment](../deploy/kubernetes.md): deploy SLIM with SPIRE in Kubernetes
