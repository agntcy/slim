# Tutorial: Connecting to SLIM

This tutorial walks through the two steps required before your application can send or receive messages: initialising the SLIM service and connecting to a SLIM node.

## Prerequisites

- A running SLIM node (see [SLIM Data Plane Installation](../../data-plane/install.md))
- The SLIM SDK installed for your language (see [SLIM SDK Installation](../install.md))

## Step 1: Initialise the Service

The SLIM service is the global runtime that manages connections and application state. It must be initialised once per process before any other SLIM calls.

=== "Rust"

    The Rust snippets in these tutorials use the SLIM crates directly. Add them to your `Cargo.toml`; `agntcy-slim-persistence` is needed only for [Session Persistence](./tutorial-persistence.md):

    ```toml
    # Cargo.toml
    [dependencies]
    agntcy-slim-service = "0.15.1"
    agntcy-slim-auth = "0.19.1"
    agntcy-slim-config = "0.18.1"
    agntcy-slim-datapath = "0.20.1"
    agntcy-slim-session = "0.8.2"
    agntcy-slim-persistence = "0.2.4"
    anyhow = "1"
    tokio = { version = "1", features = ["full"] }
    ```

    The crates are imported as `slim_service`, `slim_auth` and so on.

    ```rust
    use slim_config::component::ComponentBuilder;
    use slim_service::Service;

    // Build the service — the ID "slim-0" identifies this instance
    // (lowercase letters, digits and '-' only)
    let service = Service::builder().build("slim-0".to_string())?;
    ```

=== "Python"

    The simplest initialisation uses `initialize_with_defaults()`, which sets up the runtime with sensible defaults for tracing and threading:

    ```python
    import asyncio
    import slim_bindings

    async def main():
        # Register the event loop for async callbacks from Rust (required for SLIMRPC servers)
        slim_bindings.uniffi_set_event_loop(asyncio.get_running_loop())

        # Initialise the global SLIM service with defaults
        slim_bindings.initialize_with_defaults()

        # Obtain a reference to the global service
        service = slim_bindings.get_global_service()

    asyncio.run(main())
    ```

    For more control over tracing, threading, and service options use `initialize_with_configs`:

    ```python
    tracing_config = slim_bindings.new_tracing_config()
    tracing_config.log_level = "info"

    runtime_config = slim_bindings.new_runtime_config()
    service_config = slim_bindings.new_service_config()

    slim_bindings.initialize_with_configs(
        tracing_config=tracing_config,
        runtime_config=runtime_config,
        service_config=[service_config],
    )

    service = slim_bindings.get_global_service()
    ```

=== "Go"

    ```go
    import slim "github.com/agntcy/slim-bindings-go/v3"

    func main() {
        // Initialise the global SLIM service with defaults
        slim.InitializeWithDefaults()
    }
    ```

=== "Java"

    ```java
    import io.agntcy.slim.bindings.*;

    public class Main {
        public static void main(String[] args) throws Exception {
            // Initialise the global SLIM service with defaults
            SlimBindings.initializeWithDefaults();

            // Obtain a reference to the global service
            Service service = SlimBindings.getGlobalService();
        }
    }
    ```

=== "Kotlin"

    ```kotlin
    import io.agntcy.slim.bindings.*

    fun main() {
        // Initialise the global SLIM service with defaults
        initializeWithDefaults()

        // Obtain a reference to the global service
        val service = getGlobalService()
    }
    ```

=== "Node.js"

    ```typescript
    import slimBindings from '@agntcy/slim-bindings';

    // Initialise the global SLIM service with defaults
    slimBindings.initializeWithDefaults();

    // Obtain a reference to the global service
    const service = slimBindings.getGlobalService();
    ```

=== ".NET"

    ```csharp
    using Agntcy.Slim;

    // Initialise the global SLIM service with defaults
    Slim.Initialize();

    // Obtain a reference to the global service
    using var service = Slim.GetGlobalService();
    ```

=== "React Native"

    ```tsx
    import slimBindings, { waitForJSIBindings } from '@agntcy/slim-bindings-react-native';

    // Wait for JSI native module, then initialise (call once per app lifecycle)
    await waitForJSIBindings(5000);
    slimBindings.initializeWithDefaults();

    // Obtain a reference to the global service
    const service = slimBindings.getGlobalService();
    ```

## Step 2: Connect to a SLIM Node

With the service initialised, connect to a SLIM node. The connection returns a `conn_id` that is used in subsequent calls to identify which node an app or subscription is associated with.

=== "Rust"

    ```rust
    use slim_config::client::ClientConfig;
    use slim_config::tls::client::TlsClientConfig;

    // Build a client config pointing at your SLIM node (plain text, no TLS)
    let client_config = ClientConfig::with_endpoint("http://127.0.0.1:46357")
        .with_tls_setting(TlsClientConfig::insecure());

    // Connect — returns a connection ID used in later calls
    let conn_id = service.connect(&client_config).await?;
    println!("Connected, conn_id={conn_id}");
    ```

=== "Python"

    ```python
    # Build a client config pointing at your SLIM node
    client_config = slim_bindings.new_insecure_client_config("http://127.0.0.1:46357")

    # Connect — returns a connection ID used in later calls
    conn_id = await service.connect_async(client_config)

    print(f"Connected, conn_id={conn_id}")
    ```

=== "Go"

    ```go
    // Build a client config pointing at your SLIM node
    config := slim.NewInsecureClientConfig("http://127.0.0.1:46357")

    // Connect — returns a connection ID used in later calls
    connID, err := slim.GetGlobalService().ConnectAsync(config)
    if err != nil {
        log.Fatal(err)
    }

    fmt.Printf("Connected, connID=%d\n", connID)
    ```

=== "Java"

    ```java
    // Build a client config pointing at your SLIM node
    ClientConfig config = SlimBindings.newInsecureClientConfig("http://127.0.0.1:46357");

    // Connect — returns a connection ID used in later calls
    Long connId = service.connect(config);

    System.out.println("Connected, connId=" + connId);
    ```

=== "Kotlin"

    ```kotlin
    // Build a client config pointing at your SLIM node
    val clientConfig = newInsecureClientConfig("http://127.0.0.1:46357")

    // Connect — returns a connection ID used in later calls
    val connId: ULong = service.connectAsync(clientConfig)

    println("Connected, connId=$connId")
    ```

=== "Node.js"

    ```typescript
    // Build a client config pointing at your SLIM node
    const config = slimBindings.newInsecureClientConfig("http://127.0.0.1:46357");

    // Connect — returns a connection ID used in later calls
    const connId = await service.connectAsync(config);

    console.log(`Connected, connId=${connId}`);
    ```

=== ".NET"

    ```csharp
    // Build a client config pointing at your SLIM node
    var config = Slim.NewInsecureClientConfig("http://127.0.0.1:46357");

    // Connect — returns a connection ID used in later calls
    var connId = service.Connect(config);

    Console.WriteLine($"Connected, connId={connId}");
    ```

=== "React Native"

    ```tsx
    // Create client config and connect
    const config = slimBindings.newInsecureClientConfig("http://192.168.1.x:46357");
    const connId = await service.connectAsync(config);

    console.log(`Connected, connId=${connId}`);
    ```

!!! note "Not for production"
    The insecure client config skips TLS verification and should not be used in production. Full client configuration options, including TLS settings, are available in the [ClientConfig API reference](https://docs.rs/agntcy-slim-bindings/latest/slim_bindings/struct.ClientConfig.html).

## Putting It Together

=== "Rust"

    ```rust
    use slim_config::client::ClientConfig;
    use slim_config::component::ComponentBuilder;
    use slim_config::tls::client::TlsClientConfig;
    use slim_service::Service;

    #[tokio::main]
    async fn main() -> anyhow::Result<()> {
        let service = Service::builder().build("slim-0".to_string())?;

        let client_config = ClientConfig::with_endpoint("http://127.0.0.1:46357")
            .with_tls_setting(TlsClientConfig::insecure());
        let conn_id = service.connect(&client_config).await?;
        println!("Connected, conn_id={conn_id}");
        // service and conn_id are passed to create_app in the next tutorial

        Ok(())
    }
    ```

=== "Python"

    ```python
    import asyncio
    import slim_bindings

    async def main():
        slim_bindings.uniffi_set_event_loop(asyncio.get_running_loop())
        slim_bindings.initialize_with_defaults()

        service = slim_bindings.get_global_service()

        client_config = slim_bindings.new_insecure_client_config("http://127.0.0.1:46357")
        conn_id = await service.connect_async(client_config)

        print(f"Connected, conn_id={conn_id}")
        # service and conn_id are passed to create_app in the next tutorial

    asyncio.run(main())
    ```

=== "Go"

    ```go
    package main

    import (
        "fmt"
        "log"

        slim "github.com/agntcy/slim-bindings-go/v3"
    )

    func main() {
        slim.InitializeWithDefaults()

        config := slim.NewInsecureClientConfig("http://127.0.0.1:46357")
        connID, err := slim.GetGlobalService().ConnectAsync(config)
        if err != nil {
            log.Fatal(err)
        }

        fmt.Printf("Connected, connID=%d\n", connID)
        // service and connID are passed to create_app in the next tutorial
    }
    ```

=== "Java"

    ```java
    import io.agntcy.slim.bindings.*;

    public class Main {
        public static void main(String[] args) throws Exception {
            SlimBindings.initializeWithDefaults();
            Service service = SlimBindings.getGlobalService();

            ClientConfig config = SlimBindings.newInsecureClientConfig("http://127.0.0.1:46357");
            Long connId = service.connect(config);

            System.out.println("Connected, connId=" + connId);
            // service and connId are passed to create_app in the next tutorial
        }
    }
    ```

=== "Kotlin"

    ```kotlin
    import io.agntcy.slim.bindings.*
    import kotlinx.coroutines.runBlocking

    fun main() = runBlocking {
        initializeWithDefaults()
        val service = getGlobalService()

        val clientConfig = newInsecureClientConfig("http://127.0.0.1:46357")
        val connId: ULong = service.connectAsync(clientConfig)

        println("Connected, connId=$connId")
        // service and connId are passed to create_app in the next tutorial
    }
    ```

=== "Node.js"

    ```typescript
    import slimBindings from '@agntcy/slim-bindings';

    async function main() {
        slimBindings.initializeWithDefaults();
        const service = slimBindings.getGlobalService();

        const config = slimBindings.newInsecureClientConfig("http://127.0.0.1:46357");
        const connId = await service.connectAsync(config);

        console.log(`Connected, connId=${connId}`);
        // service and connId are passed to create_app in the next tutorial
    }

    main();
    ```

=== ".NET"

    ```csharp
    using Agntcy.Slim;

    Slim.Initialize();
    using var service = Slim.GetGlobalService();

    var config = Slim.NewInsecureClientConfig("http://127.0.0.1:46357");
    var connId = service.Connect(config);

    Console.WriteLine($"Connected, connId={connId}");
    // service and connId are passed to CreateApp in the next tutorial
    ```

=== "React Native"

    ```tsx
    import slimBindings, { waitForJSIBindings } from '@agntcy/slim-bindings-react-native';

    await waitForJSIBindings(5000);
    slimBindings.initializeWithDefaults();
    const service = slimBindings.getGlobalService();

    const config = slimBindings.newInsecureClientConfig("http://192.168.1.x:46357");
    const connId = await service.connectAsync(config);

    console.log(`Connected, connId=${connId}`);
    // service and connId are passed to createApp in the next tutorial
    ```

## Next Steps

- [Creating an App](./tutorial-app.md) — Register an application identity using the `service` and `conn_id` from this tutorial
