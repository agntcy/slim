# Tutorial: Creating an App

This tutorial shows how to register an application identity in the SLIM network. An app identity is the routable name other services use to reach your application, and is required before establishing sessions or subscribing to channels.

## Prerequisites

- Completed [Connecting to SLIM](./tutorial-connect.md) — you need the `service` object and `conn_id` from that tutorial

## Application Identity

Every SLIM application is identified by a hierarchical name:

```
org/namespace/service/clientId
```

The first three components (`org/namespace/service`) are chosen by you and describe your organisation, deployment context, and service. The fourth component (`clientId`) is assigned by SLIM based on the client's cryptographic identity.

See [Naming](../../../architecture/naming.md) for full details on the naming scheme.

## Step 1: Create the App

Pass the `service` obtained from initialisation to create an app bound to a name. The shared secret seeds the MLS cryptographic identity — use a long, random value in production.

=== "Rust"

    ```rust
    use slim_auth::shared_secret::SharedSecret;
    use slim_datapath::api::ProtoName;

    // Define the application name (org / namespace / service)
    // The client ID is assigned by SLIM based on the cryptographic identity
    let name = ProtoName::from_strings(["myorg", "default", "my-service"]);

    // Shared-secret identity — use a long, random value in production
    let provider = SharedSecret::new("myorg/default/my-service", "change-me-before-going-to-production")?;
    let verifier = SharedSecret::new("myorg/default/my-service", "change-me-before-going-to-production")?;

    // Create the app — returns the app handle and a notification receiver
    let (app, _rx) = service.create_app(&name, provider, verifier).await?;
    println!("App created");
    ```

=== "Python"

    ```python
    import slim_bindings

    # Define the application name (org / namespace / service)
    # clientId is derived from the cryptographic identity and assigned by SLIM
    local_name = slim_bindings.Name("myorg", "default", "my-service")

    # Create the app — registers this name with the cryptographic identity
    local_app = service.create_app_with_secret(local_name, "change-me-before-going-to-production")

    print(f"App created, id={local_app.id()}")
    ```

=== "Go"

    ```go
    // Define the application name (org / namespace / service)
    appName, err := slim.NameFromString("myorg/default/my-service")
    if err != nil {
        log.Fatal(err)
    }

    // Create the app — registers this name with the cryptographic identity
    app, err := slim.GetGlobalService().CreateAppWithSecret(appName, "change-me-before-going-to-production")
    if err != nil {
        log.Fatal(err)
    }
    defer app.Destroy()

    fmt.Printf("App created, id=%s\n", app.Id())
    ```

=== "Java"

    ```java
    // Define the application name (org / namespace / service)
    Name localName = Name.fromString("myorg/default/my-service");

    // Create the app — registers this name with the cryptographic identity
    App app = service.createAppWithSecret(localName, "change-me-before-going-to-production");

    System.out.println("App created, id=" + app.id());
    ```

=== "Kotlin"

    ```kotlin
    // Define the application name (org / namespace / service)
    val localName = Name.fromString("myorg/default/my-service")

    // Create the app — registers this name with the cryptographic identity
    val localApp = service.createAppWithSecret(localName, "change-me-before-going-to-production")

    println("App created, id=${localApp.id()}")
    ```

=== "Node.js"

    ```typescript
    // Define the application name (org / namespace / service)
    const localName = new slimBindings.Name("myorg", "default", "my-service");

    // Create the app — registers this name with the cryptographic identity
    const app = service.createAppWithSecret(localName, "change-me-before-going-to-production");

    console.log(`App created, id=${app.id()}`);
    ```

=== ".NET"

    ```csharp
    // Define the application name (org / namespace / service)
    // clientId is derived from the cryptographic identity and assigned by SLIM
    using var localName = SlimName.Parse("myorg/default/my-service");

    // Create the app — service is obtained from Slim.GetGlobalService() (see previous tutorial)
    var app = service.CreateApp(localName, "change-me-before-going-to-production");

    Console.WriteLine($"App created, id={app.Id}");
    ```

=== "React Native"

    ```tsx
    // Define the application name (org / namespace / service)
    // clientId is derived from the cryptographic identity and assigned by SLIM
    const localName = new slimBindings.Name("myorg", "default", "my-service");

    // Create the app — service is from the previous tutorial
    const app = service.createAppWithSecret(localName, "change-me-before-going-to-production");

    console.log(`App created, id=${app.id()}`);
    ```

## Other App Identities

Every app that holds the shared secret can act as any other, so a shared secret suits development only. An app can instead have a `did:key` identity, or an identity you implement yourself. Either way you create the app with a different call, and the rest of the tutorials stay the same. See [Authentication](../../../architecture/authentication.md) for how the methods compare.

### did:key

The app's identity is the [`did:key`](https://w3c-ccg.github.io/did-key-spec/) of an Ed25519 key it holds. SLIM signs the tokens it sends with that key, and a receiver accepts them only if the key is in its **trust anchor**, a JWKS of the public keys of the apps it accepts. An app needs two inputs:

- **Its private key**, an Ed25519 key as a PKCS#8 PEM document (`-----BEGIN PRIVATE KEY-----`).
- **Its trust anchor**, a JWKS with one `OKP` `Ed25519` JWK per app it accepts. The trust anchor must list the app's own key too, because MLS verifies the app's own token against it.

This script writes a private key for each app and one `trusted-keys.jwks` that lists them all, so the apps accept each other. Save it as `gen-keys.sh` and run `bash gen-keys.sh`. It needs OpenSSL 1.1.1 or later. The `openssl` that macOS ships is LibreSSL, which can't create Ed25519 keys, so on macOS install OpenSSL with `brew install openssl@3` and put `$(brew --prefix openssl@3)/bin` first on your `PATH`.

```bash
#!/usr/bin/env bash
set -euo pipefail

mkdir -p keys
public_keys=""
for name in alice bob; do
  openssl genpkey -algorithm ed25519 -out "keys/$name.pem"
  # The public key is the last 32 bytes of its DER encoding, as base64url without padding
  x=$(openssl pkey -in "keys/$name.pem" -pubout -outform DER \
    | tail -c 32 | base64 | tr '+/' '-_' | tr -d '=\n')
  public_keys="${public_keys:+$public_keys,}{\"kty\":\"OKP\",\"crv\":\"Ed25519\",\"alg\":\"EdDSA\",\"use\":\"sig\",\"x\":\"$x\"}"
done
printf '{"keys":[%s]}\n' "$public_keys" > keys/trusted-keys.jwks
```

Then create the app from its key and the trust anchor. `did_key_of_private_key` (each language spells it in its own style) returns the `did:key` that other apps verify this app as.

=== "Rust"

    ```rust
    use slim_datapath::api::ProtoName;

    let name = ProtoName::from_strings(["myorg", "default", "alice"]);
    let private_key_pem = std::fs::read_to_string("keys/alice.pem")?;
    let trusted_keys = std::fs::read_to_string("keys/trusted-keys.jwks")?;

    // The did:key verifier uses rustls: install its crypto provider once per process
    slim_config::tls::provider::initialize_crypto_provider();

    let (app, _rx) = service
        .create_app_with_did_key(&name, &private_key_pem, &trusted_keys)
        .await?;
    println!("App created");
    ```

=== "Python"

    ```python
    from pathlib import Path

    import slim_bindings

    local_name = slim_bindings.Name("myorg", "default", "alice")
    private_key_pem = Path("keys/alice.pem").read_text()
    trusted_keys = Path("keys/trusted-keys.jwks").read_text()

    local_app = await service.create_app_with_did_key_async(
        local_name, private_key_pem, trusted_keys, slim_bindings.Direction.BIDIRECTIONAL
    )
    print(f"App created as {slim_bindings.did_key_of_private_key(private_key_pem)}")
    ```

=== "Go"

    ```go
    appName, err := slim.NameFromString("myorg/default/alice")
    if err != nil {
        log.Fatal(err)
    }
    privateKeyPem, err := os.ReadFile("keys/alice.pem")
    if err != nil {
        log.Fatal(err)
    }
    trustedKeys, err := os.ReadFile("keys/trusted-keys.jwks")
    if err != nil {
        log.Fatal(err)
    }

    app, err := slim.GetGlobalService().CreateAppWithDidKey(
        appName, string(privateKeyPem), string(trustedKeys), slim.DirectionBidirectional)
    if err != nil {
        log.Fatal(err)
    }
    defer app.Destroy()

    did, err := slim.DidKeyOfPrivateKey(string(privateKeyPem))
    if err != nil {
        log.Fatal(err)
    }
    fmt.Printf("App created as %s\n", did)
    ```

=== "Java"

    ```java
    import java.nio.file.Files;
    import java.nio.file.Path;

    Name localName = Name.fromString("myorg/default/alice");
    String privateKeyPem = Files.readString(Path.of("keys/alice.pem"));
    String trustedKeys = Files.readString(Path.of("keys/trusted-keys.jwks"));

    App app = service.createAppWithDidKey(localName, privateKeyPem, trustedKeys, Direction.BIDIRECTIONAL);
    System.out.println("App created as " + SlimBindings.didKeyOfPrivateKey(privateKeyPem));
    ```

=== "Kotlin"

    ```kotlin
    import java.io.File

    val localName = Name.fromString("myorg/default/alice")
    val privateKeyPem = File("keys/alice.pem").readText()
    val trustedKeys = File("keys/trusted-keys.jwks").readText()

    // Inside a coroutine; outside one, use the blocking createAppWithDidKey
    val localApp = service.createAppWithDidKeyAsync(localName, privateKeyPem, trustedKeys, Direction.BIDIRECTIONAL)
    println("App created as ${didKeyOfPrivateKey(privateKeyPem)}")
    ```

=== "Node.js"

    ```typescript
    import { readFileSync } from "node:fs";

    const localName = new slimBindings.Name("myorg", "default", "alice");
    const privateKeyPem = readFileSync("keys/alice.pem", "utf8");
    const trustedKeys = readFileSync("keys/trusted-keys.jwks", "utf8");

    const app = await service.createAppWithDidKeyAsync(
      localName, privateKeyPem, trustedKeys, slimBindings.Direction.Bidirectional);
    console.log(`App created as ${slimBindings.didKeyOfPrivateKey(privateKeyPem)}`);
    ```

=== ".NET"

    ```csharp
    using var localName = SlimName.Parse("myorg/default/alice");
    var privateKeyPem = File.ReadAllText("keys/alice.pem");
    var trustedKeys = File.ReadAllText("keys/trusted-keys.jwks");

    var app = await service.CreateAppWithDidKeyAsync(localName, privateKeyPem, trustedKeys);
    Console.WriteLine($"App created as {Slim.DidKeyOfPrivateKey(privateKeyPem)}");
    ```

=== "React Native"

    ```tsx
    // A mobile app has no key files: load the PEM and the JWKS from its secure storage
    const localName = new slimBindings.Name("myorg", "default", "alice");

    const app = await service.createAppWithDidKeyAsync(
      localName, privateKeyPem, trustedKeys, slimBindings.Direction.Bidirectional);
    console.log(`App created as ${slimBindings.didKeyOfPrivateKey(privateKeyPem)}`);
    ```

Every app that talks to this one, including every member of a group session it joins, needs this app's public key in its own trust anchor. A peer whose key is missing can't start a session with it.

### Custom identity

To use another identity scheme, such as X.509 certificates or tokens from your own identity service, implement two interfaces and pass instances of them to `create_app_with_custom_identity` (`createAppWithCustomIdentity`, `CreateAppWithCustomIdentity`), or to its `_async` / `Async` variant:

- **`IdentityProvider`** proves who this app is. It returns the app's token (`get_token`) and the subject the token carries (`get_id`). It also holds the key pair SLIM signs session control messages with (`get_signature_keys`, `set_signature_keys`), and it can export and restore that identity for [persistence](./tutorial-persistence.md) (`export_identity`, `restore_identity`).
- **`IdentityVerifier`** checks who a peer is. It verifies a peer's token (`verify`) and returns the token's claims, its subject and the public key the peer signs with (`get_claims`, `get_subject`, `get_public_key`). With MLS, it also checks that the token is bound to the peer's key (`verify_key_binding`).

Both interfaces also have an async `initialize`, which SLIM awaits once while the app is created. In Python, register the event loop with `uniffi_set_event_loop` and use the async create call, because SLIM calls the async methods from its own threads. The key pairs are raw bytes, not PEM or DER; the doc comment on `SignatureKeys` describes their format, and `generate_signature_keys` creates a pair for a provider that has none.

The slim-bindings repository has a complete example in several languages. Each one uses X.509 certificates issued by a CA as the identity:

| Language | Example |
|---|---|
| Python | [`python/examples/custom_identity.py`](https://github.com/agntcy/slim-bindings/blob/main/python/examples/custom_identity.py) |
| Go | [`go/examples/custom_identity/main.go`](https://github.com/agntcy/slim-bindings/blob/main/go/examples/custom_identity/main.go) |
| Node.js | [`node/examples/custom-identity.ts`](https://github.com/agntcy/slim-bindings/blob/main/node/examples/custom-identity.ts) |
| .NET | [`dotnet/Slim.Examples.CustomIdentity/Program.cs`](https://github.com/agntcy/slim-bindings/blob/main/dotnet/Slim.Examples.CustomIdentity/Program.cs) |

Java, Kotlin and React Native have the same two interfaces and the same create calls. In .NET, custom identity is not in the `SlimService` wrapper yet: use `App.NewWithCustomIdentityAsync` from the generated `uniffi.slim_bindings` namespace, as the example does. In Rust, `create_app` already takes any provider and verifier.

## Step 2: Subscribe to Receive Messages

Subscribing tells the SLIM node to route inbound messages for this name to your application. Pass the `conn_id` returned by `connect_async` in the previous tutorial.

=== "Rust"

    ```rust
    // Subscribe — the SLIM node will now deliver messages for name to this app
    app.subscribe(&name, Some(conn_id)).await?;
    println!("Subscribed as: myorg/default/my-service");
    ```

=== "Python"

    ```python
    # Subscribe — the SLIM node will now deliver messages for local_name to this app
    await local_app.subscribe_async(local_name, conn_id)

    print(f"Subscribed as: {local_name}")
    ```

=== "Go"

    ```go
    // Subscribe — the SLIM node will now deliver messages for appName to this app
    if err := app.SubscribeAsync(app.Name(), &connID); err != nil {
        log.Fatal(err)
    }

    fmt.Println("Subscribed as:", appName)
    ```

=== "Java"

    ```java
    // Subscribe — the SLIM node will now deliver messages for localName to this app
    app.subscribe(app.name(), connId);

    System.out.println("Subscribed as: " + localName);
    ```

=== "Kotlin"

    ```kotlin
    // Subscribe — the SLIM node will now deliver messages for localName to this app
    localApp.subscribeAsync(localName, connId)

    println("Subscribed as: $localName")
    ```

=== "Node.js"

    ```typescript
    // Subscribe — the SLIM node will now deliver messages for localName to this app
    await app.subscribeAsync(localName, connId);

    console.log(`Subscribed as: ${localName}`);
    ```

=== ".NET"

    ```csharp
    // Subscribe — the SLIM node will now deliver messages for localName to this app
    app.Subscribe(app.Name, connId);

    Console.WriteLine($"Subscribed as: {app.Name}");
    ```

=== "React Native"

    ```tsx
    // Subscribe — the SLIM node will now deliver messages for localName to this app
    await app.subscribeAsync(localName, connId);

    console.log(`Subscribed as: ${localName}`);
    ```

## Step 3: Set a Route (Optional)

With the default `default_gateway: auto` setting, a service with exactly one
Edge connection can discover and reach a remote application without a manual
route. The fallback does not guess when multiple Edge connections are
available, and it is disabled when `default_gateway: off` is configured. In
those cases, add an explicit route before creating the session. An explicit
`set_default_gateway` pin is another option when all unrouted publishes should
use the same Edge connection.

Use `set_route` when this application needs a specific uplink for this remote
name, or when running with multiple Edge connections:

=== "Rust"

    ```rust
    // Tell the local SLIM node how to reach the remote service
    let remote_name = ProtoName::from_strings(["myorg", "default", "other-service"]);
    app.set_route(&remote_name, conn_id).await?;
    ```

=== "Python"

    ```python
    # Tell the local SLIM node how to reach the remote service
    remote_name = slim_bindings.Name("myorg", "default", "other-service")

    await local_app.set_route_async(remote_name, conn_id)
    ```

=== "Go"

    ```go
    // Tell the local SLIM node how to reach the remote service
    remoteName, _ := slim.NameFromString("myorg/default/other-service")

    if err := app.SetRouteAsync(remoteName, connID); err != nil {
        log.Fatal(err)
    }
    ```

=== "Java"

    ```java
    // Tell the local SLIM node how to reach the remote service
    Name remoteName = Name.fromString("myorg/default/other-service");

    app.setRoute(remoteName, connId);
    ```

=== "Kotlin"

    ```kotlin
    // Tell the local SLIM node how to reach the remote service
    val remoteName = Name.fromString("myorg/default/other-service")

    localApp.setRouteAsync(remoteName, connId)
    ```

=== "Node.js"

    ```typescript
    // Tell the local SLIM node how to reach the remote service
    const remoteName = new slimBindings.Name("myorg", "default", "other-service");

    app.setRoute(remoteName, connId);
    ```

=== ".NET"

    ```csharp
    // Tell the local SLIM node how to reach the remote service
    using var remoteName = SlimName.Parse("myorg/default/other-service");
    app.SetRoute(remoteName, connId);
    ```

=== "React Native"

    ```tsx
    // Tell the local SLIM node how to reach the remote service
    const remoteName = new slimBindings.Name("myorg", "default", "other-service");
    await app.setRoute(remoteName, connId);
    ```

## Putting It Together

{% include-markdown "slim/components/sdk/tutorials/_snippets/putting-it-together.md" %}

## Next Steps

- [Creating a Session](./tutorial-session.md) — Establish point-to-point and group sessions using the `local_app` and `conn_id` from this tutorial
- [Naming](../../../architecture/naming.md) — Understand the full naming scheme including anycast vs. unicast
