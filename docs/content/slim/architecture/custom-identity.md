# Custom Identity Providers

SLIM's built-in credential methods are selected by configuration: `IdentityProviderConfig` and `IdentityVerifierConfig` each name one mechanism (shared secret, JWT, static JWT, `did:key`, SPIRE). When none of them matches how your platform already issues credentials, you can supply the identity yourself. The bindings expose two traits, `IdentityProvider` and `IdentityVerifier`, that your language implements and SLIM calls:

- the **provider** proves this application's identity to its peers;
- the **verifier** checks the identity of peers.

Both are implemented in the host language and handed to an app when it is created, in place of the configuration enums. This page covers what they are responsible for, when to write one, the contract each trait must satisfy, and a worked example in Python.

## How identity reaches a message

An application has one identity string, its `sub`. It travels on every message:

1. `IdentityProvider.get_token()` returns the identity token. SLIM puts it in the `identity` field of the SLIM header of every message the application's sessions send, including subscription, discovery and session control messages.
2. `IdentityProvider.get_id()` returns the `sub` the application registers under. SLIM derives the application's name id from it: the last component of the app name is the XXH3-128 hash of the identity.
3. `IdentityProvider.get_signature_keys()` returns the signature key pair SLIM uses to sign the control messages of every session, with or without MLS.
4. On the receiving side, `IdentityVerifier.verify()` decides whether an incoming token is acceptable. When a control message must be checked end to end, SLIM then calls `get_claims()` and `get_public_key()` and verifies the message signature with the key the verifier returns.
5. `IdentityVerifier.get_subject()` returns the `sub` of a valid token. SLIM compares the sender's name id against the hash of that subject, and derives a multicast channel's ids from its moderator's subject.

A token is therefore not a login ticket that SLIM exchanges once. It is attached to traffic, and the verifier must be able to recover from the token alone both the subject and the public key whose signature the sender uses.

## When to write one

Write a custom provider and verifier when:

- your platform already issues a credential SLIM does not speak: a cloud workload identity token, an OAuth access token with a DPoP confirmation, a certificate-derived assertion, a token from an internal control plane;
- the private key must stay in a HSM, KMS or secret manager, and signing happens through that service rather than from key bytes in the process;
- your tokens carry claims SLIM needs for authorisation, or your subject has a form none of the built-in identities produce;
- you need rotation, revocation or auditing that the built-in mechanisms do not give you.

Prefer a built-in method when one fits. `did:key` already gives per-application keys without an identity provider, and SPIRE already gives attestation and automatic rotation. `did:key` supports Ed25519 only, and the JWT and SPIRE paths come with their own infrastructure requirements; a custom identity is the escape hatch when those constraints do not match your estate.

A custom identity is available in the language bindings. Applications built directly on the Rust crates use `slim_auth::traits::TokenProvider` and `slim_auth::traits::Verifier` instead, which are the traits the bindings wrap.

## The provider contract

The provider is called from SLIM worker threads, so state it keeps must be safe for concurrent use.

| Method | Returns | Responsibility |
|--------|---------|----------------|
| `initialize()` | `None` | One-time async setup, awaited while the app is created, before any other method. Called once per app creation, so make it idempotent. Load credentials or contact an identity service here. |
| `get_token()` | `str` | A token proving this application's identity. Called every time a token is needed, so cache and refresh as appropriate. |
| `get_id()` | `str` | The `sub` the token carries. SLIM hashes it into the app's name id, so it must equal the subject the verifier reports for the same token. |
| `get_signature_keys()` | `SignatureKeys` | The signature key pair currently in use, as `secret_key` and `public_key` bytes. Must always be available: SLIM signs session control messages with it. Return the bytes it was given, unchanged. |
| `mls_signature_keys_installed()` | `bool` | Whether SLIM installed a pair through `set_signature_keys()` or `restore_identity()`. Return `False` until then, even if you generated a pair yourself. |
| `set_signature_keys(private_key, public_key)` | `None` | Called when MLS is used, with the pair MLS generated. Adopt it for the next tokens and for signing. |
| `export_identity()` | `IdentityExport` or `None` | The persistable identity, or `None` if the provider does not support persistence. |
| `holds_long_term_signing_key()` | `bool` | Whether the signing key is long term, so persisted group state would expose it. |
| `restore_identity(identity)` | `None` | Adopt an identity returned earlier by `export_identity()`, all or nothing. |

Key handling details that are easy to get wrong:

- `generate_signature_keys()` produces a pair in the encoding of the MLS crypto provider that the library was built with. Do not assume a format: build defaults are P-256 (a secret scalar of at most 32 bytes and a 65 byte uncompressed SEC1 public point), the `curve25519` build is Ed25519 (a 64 byte secret and a 32 byte public key). Neither is PEM, DER or base64.
- A P-256 secret key drops leading zero bytes, so roughly one key in 256 is shorter than 32 bytes. Never store it in a fixed size slot or check for an exact length.
- Tokens must let the paired verifier recover the current public key. If you place it in a claim as text, use standard base64 with `=` padding.
- `set_signature_keys` means the pair changed. Tokens minted afterwards must carry the new public key, or peers will reject the signature of new control messages.
- One provider object per app. SLIM clones its handle for every session of an app and all clones call the same object, so sessions share one key slot. Two apps given the same object share it too, and rotating in one changes the other.

## The verifier contract

| Method | Returns | Responsibility |
|--------|---------|----------------|
| `initialize()` | `None` | One-time async setup, awaited once while the app is created. This is the only place to do I/O: fetch trust bundles or keys here. |
| `verify(token)` | `None` | Fail if the token is invalid or expired. This is the method SLIM calls. |
| `verify_async(token)` | `None` | Not called any more. It stays in the interface for compatibility; implement it by delegating to `verify`. |
| `get_claims(token)` | `str` | The claims of a verified token, as a JSON object, including a `sub` claim. |
| `get_subject(token)` | `str` | The subject a valid token identifies. Must match the peer's `get_id()`. |
| `get_public_key(token)` | `bytes` | The raw public key the token holder signs session control messages with. Required with or without MLS. |
| `verify_key_binding(token, public_key)` | `None` | Check that a valid token is bound to the given public key. Only MLS calls it. |

`get_claims` must include a `sub` claim. SLIM binds a peer's name id to the subject of its token; without `sub` (or `id`) there is no subject to bind, and none of those checks run for that peer. See [name ids and identity binding](./authentication.md#name-ids-and-identity-binding).

`verify_key_binding` is the MLS case: MLS holds its own public key for a peer and asks whether the token vouches for it. What "bound" means is your choice, a claim holding the key or a DPoP `cnf`/`jkt` thumbprint, for example. Fail with `IdentityCallbackError.PublicKeyMismatch` when the token is bound to another key, and with `IdentityCallbackError.Failed` if your scheme has no MLS support at all; MLS reports the error and sessions without MLS are unaffected.

`get_public_key` is different: every session needs it, because the discovery and join requests that open a session are signed with it. A verifier that cannot return a key cannot be used for sessions. The key must be recoverable from the token itself. A `did:key` identifier holds the key; a thumbprint such as a DPoP `jkt` does not, since it is a hash.

## Errors

Both traits return `IdentityCallbackError`, with three variants:

| Variant | Meaning |
|---------|---------|
| `Failed(message)` | Invalid token, signing error, or any other failure. |
| `PublicKeyMismatch(message)` | `verify_key_binding` only: the token is valid but bound to a different key. |
| `IdentityMismatch(message)` | `restore_identity` only: the persisted identity does not belong to this provider. SLIM then turns persistence off for the app instead of resuming MLS state that belongs to someone else. |

In Python these are `slim_bindings.IdentityCallbackError.Failed`, `.PublicKeyMismatch` and `.IdentityMismatch`. Raising anything else across the binding boundary is reported as a generic failure; it is never read as a made up answer.

Failing calls are reported, never silently reinterpreted. If `get_signature_keys` fails, session setup fails. If `mls_signature_keys_installed` fails, MLS setup for that session fails rather than treating the answer as "not installed", which would replace the keys every session shares. If `export_identity` fails, SLIM logs it and does not update the session record next to a stale identity.

## Implementing it in Python

Every binding is generated from the same Uniffi definitions, so Python, Go, .NET, Java, Kotlin, Node.js and React Native all expose both traits, and so do the Rust `slim_bindings` types. The SDK guides are in [the SDK section](../components/sdk/index.md). The example below uses Python, because its SDK guide and tutorials are the most complete, and because Python needs two things that other bindings do not: the event loop has to be registered, and the app has to be created with the async constructor.

Python needs the event loop registered because SLIM awaits the async methods from its own threads. It needs the async constructor because the blocking one waits for `initialize` on the loop it is blocking, which deadlocks.

The scheme below is a platform token, `<sub>.<base64 public key>.<expiry>.<mac>`, authenticated with a key the process loads from its secret store. It is deliberately small, but it is a real scheme: it signs the token, checks the signature in constant time, and rejects expired tokens.

```python
import asyncio
import base64
import hashlib
import hmac
import json
import time

import slim_bindings


def _mac(key, body):
    return hmac.new(key, body.encode(), hashlib.sha256).hexdigest()


class PlatformProvider(slim_bindings.IdentityProvider):
    """Mints <sub>.<base64 public key>.<expiry>.<mac> for this application."""

    def __init__(self, sub, signing_key):
        self._sub = sub
        self._signing_key = signing_key
        self._keys = slim_bindings.generate_signature_keys()
        self._installed = False

    async def initialize(self):
        return None

    def get_id(self):
        return self._sub

    def get_token(self):
        body = "{}.{}.{}".format(
            self._sub,
            base64.b64encode(self._keys.public_key).decode(),
            int(time.time()) + 300,
        )
        return "{}.{}".format(body, _mac(self._signing_key, body))

    def get_signature_keys(self):
        return self._keys

    def mls_signature_keys_installed(self):
        return self._installed

    def set_signature_keys(self, private_key, public_key):
        # MLS installed the pair it signs with. Adopt it, so the next token
        # carries the key the peer will check.
        self._keys = slim_bindings.SignatureKeys(
            secret_key=private_key, public_key=public_key
        )
        self._installed = True

    def export_identity(self):
        return None  # see "Session persistence" below

    def holds_long_term_signing_key(self):
        return False

    def restore_identity(self, identity):
        raise slim_bindings.IdentityCallbackError.Failed("no persisted identity")


class PlatformVerifier(slim_bindings.IdentityVerifier):
    """Checks a peer's platform token."""

    def __init__(self, signing_key):
        self._signing_key = signing_key

    async def initialize(self):
        return None

    def _verified(self, token):
        parts = token.split(".")
        if len(parts) != 4:
            raise slim_bindings.IdentityCallbackError.Failed("malformed token")
        sub, encoded_key, expiry, mac = parts
        body = "{}.{}.{}".format(sub, encoded_key, expiry)
        if not hmac.compare_digest(mac, _mac(self._signing_key, body)):
            raise slim_bindings.IdentityCallbackError.Failed("bad token signature")
        if int(expiry) < time.time():
            raise slim_bindings.IdentityCallbackError.Failed("expired token")
        return sub, base64.b64decode(encoded_key)

    def verify(self, token):
        self._verified(token)

    async def verify_async(self, token):
        self.verify(token)

    def get_claims(self, token):
        return json.dumps({"sub": self._verified(token)[0]})

    def get_subject(self, token):
        return self._verified(token)[0]

    def get_public_key(self, token):
        return self._verified(token)[1]

    def verify_key_binding(self, token, public_key):
        if self._verified(token)[1] != public_key:
            raise slim_bindings.IdentityCallbackError.PublicKeyMismatch(
                "token bound to another key"
            )
```

Register the objects instead of the configuration enums:

```python
async def main():
    slim_bindings.uniffi_set_event_loop(asyncio.get_running_loop())
    slim_bindings.initialize_with_defaults()

    service = slim_bindings.get_global_service()
    conn_id = await service.connect_async(
        slim_bindings.new_insecure_client_config("http://127.0.0.1:46357")
    )

    name = slim_bindings.Name("myorg", "default", "my-service")
    signing_key = load_signing_key()  # bytes, from your secret store

    app = await slim_bindings.App.new_with_custom_identity_async(
        name,
        PlatformProvider("myorg/default/my-service", signing_key),
        PlatformVerifier(signing_key),
        slim_bindings.Direction.BIDIRECTIONAL,
    )
    await app.subscribe_async(name, conn_id)
    print(f"App ready as {app.id()}")


asyncio.run(main())
```

`signing_key` is shared with peers out of band here. That is what keeps the example short, and it is also its weakness: a key every peer holds cannot distinguish peers, so a real scheme signs with a key the receiver can attribute to one issuer, such as an asymmetric signature verified against that issuer's JWKS.

The same objects work through a `Service` instance, which is what you want if you do not use the global service:

```python
app = await service.create_app_with_custom_identity_async(
    name, provider, verifier, slim_bindings.Direction.BIDIRECTIONAL
)
app = service.create_app_with_custom_identity(
    name, provider, verifier, slim_bindings.Direction.BIDIRECTIONAL
)
```

`App.new_with_custom_identity` and `Service.create_app_with_custom_identity` are the blocking forms; they wait for `initialize` on the calling thread. In the Rust crate the constructors are `App::new_with_custom_identity` and `App::new_with_custom_identity_async`, and the service methods have the same names.

## Session persistence

Persistence is opt-in and app level. Pass a `PersistenceConfig` when the app is created, and the provider's identity hooks are used to save and restore the app's identity alongside the session and MLS state:

```python
app = await service.create_app_with_custom_identity_and_persistence_async(
    name,
    PlatformProvider("myorg/default/my-service", signing_key),
    PlatformVerifier(signing_key),
    slim_bindings.Direction.BIDIRECTIONAL,
    slim_bindings.PersistenceConfig(
        path="./slim-state",
        passphrase="change-me-in-production",
    ),
)
sessions = await app.restore_sessions_async(conn_id)
```

`create_app_with_custom_identity_and_persistence` is the blocking form; the core Rust entry point is `Service::create_app_with_custom_identity_and_persistence_async`.

For this to work the provider must implement the three persistence hooks:

- `export_identity()` returns an `IdentityExport` with `id`, `credential`, `signature_secret_key` and `signature_public_key`. `credential` is your own material and is stored, so treat it as a secret; it is encrypted with the persistence passphrase. Return `None` if the provider cannot be restored, and make the call reliable: on failure nothing is saved next to a stale identity, though MLS group state still is.
- `restore_identity(identity)` adopts it, sets the keys as installed, and leaves the provider untouched if it fails. Raise `IdentityMismatch` when the identity is not this provider's, for instance because it was issued for another subject or key. Any failure turns persistence off for the app and leaves the stored identity alone.
- `holds_long_term_signing_key()` tells SLIM whether persisted MLS state would expose the signing key. When it returns `True`, persistence requires a passphrase. If the call fails, SLIM assumes `True` and fails to restore a persisted group.

Restoring matters for more than convenience. The app's name id is derived from `get_id()`, and it must be the same after a restart, or peers that persisted a session with the old id will not reach the app. That is why the app id is derived after the identity is restored.

Set the passphrase. Without one the store is keyed from the app's public name: it still detects tampering, but anyone who can read the file and knows the name can decrypt it.

## Security notes

The verifier authenticates peers for the session layer, so an implementation that returns `None` without checking anything authenticates nobody while looking like it does.

- **Verify the token, not just its shape.** `verify`, `get_claims`, `get_subject`, `get_public_key` and `verify_key_binding` all verify the token first and fail on an invalid or expired one. Never return claims or a key from a token that did not verify: the session layer signs and checks control messages with what `get_public_key` returns, so a key taken from an unverified token hands message signing to whoever wrote the token.
- **Check the signature with the right key for the right issuer.** If tokens come from several issuers, pick the verification key by `iss` or `kid` before trusting any claim, and reject tokens whose issuer you do not accept. Accepting any key in a bundle means accepting every issuer that key belongs to.
- **Check expiry, and a not-before or issued-at bound** to limit replay, plus the audience if your tokens are minted for more than SLIM.
- **Check that the token is bound to the key it ships.** A token that carries a public key without a proof that the holder owns the corresponding secret key is a claim, not a credential. Bind the subject to the key with a signature, a DPoP confirmation or your own mechanism, and implement `verify_key_binding` on the same binding.
- **Compare keys after decoding.** When a token carries a base64 key, decode it and compare the bytes. Comparing an encoded form against raw bytes fails closed in a confusing way; comparing with `!=` on decoded bytes is fine, but compare MACs and digests in constant time.
- **Do not let a mismatch pass as success.** Return `PublicKeyMismatch` from `verify_key_binding` when the binding fails, so the error names the subject and the expected key in the logs and the session is refused.
- **Keep the sync methods cheap and non-blocking.** Every method except `initialize` is called from SLIM worker threads, including from MLS. Fetch trust material in `initialize`, refresh it in the background, and serve the synchronous calls from memory under a lock that is held briefly.
- **Rotate deliberately.** A token minted before `set_signature_keys` carries the old key and will not verify against the pair MLS now signs with. Mint from `get_signature_keys` at call time, or rebuild the token inside `set_signature_keys`.
- **Give each app its own provider object.** Clones share the object and therefore the key slot.
- **Identity binding is a name check, not authentication.** The name id is an XXH3 hash, so it binds a message to a subject but proves nothing by itself; the token verification is the authentication. `SLIM_IDENTITY_BINDING` only decides what happens on a mismatch.
- **Transport security is separate.** mTLS authenticates connections to SLIM nodes. A custom identity authenticates applications to each other and does not replace it.

## Related

- [Authentication](./authentication.md): the built-in credential methods and identity binding
- [Naming](./naming.md): how names and name ids are derived from identities
- [Session Persistence](../components/sdk/tutorials/tutorial-persistence.md): persistence from a binding
- [SDK](../components/sdk/index.md): the language bindings that expose these traits
