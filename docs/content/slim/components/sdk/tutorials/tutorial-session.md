# Tutorial: Creating a Session

This tutorial shows how to create point-to-point and group sessions to exchange messages between applications. Sessions provide reliable, optionally encrypted communication on top of the SLIM data plane.

## Prerequisites

- Completed [Creating an App](./tutorial-app.md)
- Two running SLIM applications or two instances of the same service

For conceptual background on session types, see [Sessions](../../../architecture/sessions/index.md).

## Point-to-Point Session

A point-to-point session connects your application to a single remote instance. SLIM performs a discovery phase to locate the remote, then binds all subsequent messages in the session to that endpoint.

### Create the Session

=== "Rust"

    ```rust
    use slim_session::{SessionConfig, Notification};
    use slim_session::session_config::MlsSettings;
    use slim_datapath::api::{ProtoName, ProtoSessionType};
    use std::time::Duration;
    use std::collections::HashMap;

    let remote_name = ProtoName::from_strings(["myorg", "default", "other-service"]);

    let session_config = SessionConfig {
        session_type: ProtoSessionType::PointToPoint,
        max_retries: Some(5),
        interval: Some(Duration::from_secs(5)),
        mls_settings: Some(MlsSettings {
            header_integrity_validation_percent: 100,
            ..Default::default()
        }),
        initiator: true,
        metadata: HashMap::new(),
    };

    // Create the session — discovery happens automatically
    let (ctx, completion) = app.create_session(session_config, remote_name.clone(), None).await?;
    // Wait until the session is fully established
    completion.await?;

    let session = ctx.session_arc().unwrap();
    println!("Point-to-point session established");
    ```

=== "Python"

    ```python
    import asyncio
    import datetime
    import slim_bindings

    async def run_client(app, remote_name):
        session_config = slim_bindings.SessionConfig(
            session_type=slim_bindings.SessionType.POINT_TO_POINT,
            max_retries=5,
            interval=datetime.timedelta(seconds=5),
            metadata={},
            mls_settings=slim_bindings.MlsSettings(
                header_integrity_validation_percent=100,
                max_seen_control_message_ids_size=None,
            ),
        )

        # Create the session — discovery happens automatically
        session_context = await app.create_session_async(session_config, remote_name)

        # Wait until the session is fully established
        await session_context.completion.wait_async()

        session = session_context.session
        print("Point-to-point session established")
        return session
    ```

=== "Go"

    ```go
    import (
        "fmt"
        "log"
        "time"

        slim "github.com/agntcy/slim-bindings-go/v3"
    )

    func runClient(app *slim.App, remoteName *slim.Name) *slim.Session {
        maxRetries := uint32(5)
        interval := 5 * time.Second
        config := slim.SessionConfig{
            SessionType: slim.SessionTypePointToPoint,
            MaxRetries:  &maxRetries,
            Interval:    &interval,
            MlsSettings: &slim.MlsSettings{
                HeaderIntegrityValidationPercent: 100,
            },
        }

        // Create the session — discovery happens automatically
        // Blocks until the session is fully established
        session, err := app.CreateSessionAndWaitAsync(config, remoteName)
        if err != nil {
            log.Fatal(err)
        }

        fmt.Println("Point-to-point session established")
        return session
    }
    ```

=== "Java"

    ```java
    import io.agntcy.slim.bindings.*;
    import java.time.Duration;
    import java.util.Map;

    Session runClient(App app, Name remoteName) throws Exception {
        SessionConfig sessionConfig = new SessionConfig(
            SessionType.POINT_TO_POINT,
            5,                       // maxRetries
            Duration.ofSeconds(5),   // interval
            Map.of(),                // metadata
            new MlsSettings(100, null) // Enable E2E encryption
        );

        // Create the session — discovery happens automatically
        // Blocks until the session is fully established
        Session session = app.createSessionAndWait(sessionConfig, remoteName);

        System.out.println("Point-to-point session established");
        return session;
    }
    ```

=== "Kotlin"

    ```kotlin
    import io.agntcy.slim.bindings.*
    import java.time.Duration

    suspend fun runClient(app: App, remoteName: Name): Session {
        val sessionConfig = SessionConfig(
            sessionType = SessionType.POINT_TO_POINT,
            maxRetries = 5u,
            interval = Duration.ofSeconds(5),
            metadata = emptyMap(),
            mlsSettings = MlsSettings(100u, null)
        )

        // Create the session — discovery happens automatically
        val sessionContext = app.createSession(sessionConfig, remoteName)

        // Wait until the session is fully established
        sessionContext.completion.waitAsync()

        val session = sessionContext.session
        println("Point-to-point session established")
        return session
    }
    ```

=== "Node.js"

    ```typescript
    import slimBindings, { type AppLike, type NameLike } from '@agntcy/slim-bindings';

    async function runClient(app: AppLike, remoteName: NameLike) {
        const sessionConfig = {
            sessionType: slimBindings.SessionType.PointToPoint,
            maxRetries: 5,
            interval: 5000, // milliseconds
            metadata: new Map(),
            mlsSettings: { headerIntegrityValidationPercent: 100 },
        };

        // Create the session — discovery happens automatically
        // Resolves when the session is fully established
        const session = await app.createSessionAndWaitAsync(sessionConfig, remoteName);

        console.log("Point-to-point session established");
        return session;
    }
    ```

=== ".NET"

    ```csharp
    using Agntcy.Slim;

    var config = new SlimSessionConfig
    {
        SessionType = SlimSessionType.PointToPoint,
        MlsSettings = new SlimMlsSettings(),
        MaxRetries = 5,
        RetryInterval = TimeSpan.FromSeconds(5),
        Metadata = new Dictionary<string, string>()
    };

    // Create the session — discovery happens automatically
    // Blocks until the session is fully established
    using var session = await app.CreateSessionAsync(remoteName, config);

    Console.WriteLine("Point-to-point session established");
    ```

=== "React Native"

    ```tsx
    const sessionConfig = {
        sessionType: slimBindings.SessionType.PointToPoint,
        maxRetries: 5,
        interval: 5000, // milliseconds
        metadata: new Map(),
        mlsSettings: { headerIntegrityValidationPercent: 100 },
    };

    // Create the session — discovery happens automatically
    const session = await app.createSessionAndWaitAsync(sessionConfig, remoteName);

    console.log("Point-to-point session established");
    ```

## Group Session

A group session enables many-to-many communication on a named channel. Every message sent to the channel is delivered to all current participants.

### Create the Session

=== "Rust"

    ```rust
    let channel_name = ProtoName::from_strings(["myorg", "default", "my-group"]);

    let session_config = SessionConfig {
        session_type: ProtoSessionType::Multicast,
        max_retries: Some(5),
        interval: Some(Duration::from_secs(5)),
        mls_settings: Some(MlsSettings {
            header_integrity_validation_percent: 100,
            ..Default::default()
        }),
        initiator: true,
        metadata: HashMap::new(),
    };

    // Create the group session on the given channel
    let (ctx, completion) = app.create_session(session_config, channel_name.clone(), None).await?;
    completion.await?;

    let session = ctx.session_arc().unwrap();
    println!("Group session created on channel: myorg/default/my-group");
    ```

=== "Python"

    ```python
    async def create_group_session(app, channel_name):
        session_config = slim_bindings.SessionConfig(
            session_type=slim_bindings.SessionType.GROUP,
            max_retries=5,
            interval=datetime.timedelta(seconds=5),
            metadata={},
            mls_settings=slim_bindings.MlsSettings(
                header_integrity_validation_percent=100,
                max_seen_control_message_ids_size=None,
            ),
        )

        # Create the session on the given channel
        session_context = await app.create_session_async(session_config, channel_name)

        # Wait until the session is ready
        await session_context.completion.wait_async()

        session = session_context.session
        print("Group session created on channel:", channel_name)
        return session
    ```

=== "Go"

    ```go
    func createGroupSession(app *slim.App, channelName *slim.Name) *slim.Session {
        maxRetries := uint32(5)
        interval := 5 * time.Second
        config := slim.SessionConfig{
            SessionType: slim.SessionTypeGroup,
            MaxRetries:  &maxRetries,
            Interval:    &interval,
            MlsSettings: &slim.MlsSettings{
                HeaderIntegrityValidationPercent: 100,
            },
        }

        // Create the session on the given channel
        // Blocks until the session is ready
        session, err := app.CreateSessionAndWaitAsync(config, channelName)
        if err != nil {
            log.Fatal(err)
        }

        fmt.Println("Group session created on channel:", channelName)
        return session
    }
    ```

=== "Java"

    ```java
    Session createGroupSession(App app, Name channelName) throws Exception {
        SessionConfig sessionConfig = new SessionConfig(
            SessionType.GROUP,
            5,                       // maxRetries
            Duration.ofSeconds(5),   // interval
            Map.of(),                // metadata
            new MlsSettings(100, null) // Enable E2E encryption
        );

        // Create the session on the given channel
        // Blocks until the session is ready
        Session session = app.createSessionAndWait(sessionConfig, channelName);

        System.out.println("Group session created on channel: " + channelName);
        return session;
    }
    ```

=== "Kotlin"

    ```kotlin
    suspend fun createGroupSession(app: App, channelName: Name): Session {
        val sessionConfig = SessionConfig(
            sessionType = SessionType.GROUP,
            maxRetries = 5u,
            interval = Duration.ofSeconds(5),
            metadata = emptyMap(),
            mlsSettings = MlsSettings(100u, null)
        )

        // Create the session on the given channel
        val sessionContext = app.createSession(sessionConfig, channelName)

        // Wait until the session is ready
        sessionContext.completion.waitAsync()

        val session = sessionContext.session
        println("Group session created on channel: $channelName")
        return session
    }
    ```

=== "Node.js"

    ```typescript
    const sessionConfig = {
        sessionType: slimBindings.SessionType.Group,
        maxRetries: 5,
        interval: 5000, // milliseconds
        metadata: new Map(),
        mlsSettings: { headerIntegrityValidationPercent: 100 },
    };

    // Create the group session on the given channel
    const session = await app.createSessionAndWaitAsync(sessionConfig, channelName);

    console.log(`Group session created on channel: ${channelName}`);
    ```

=== ".NET"

    ```csharp
    using Agntcy.Slim;

    var config = new SlimSessionConfig
    {
        SessionType = SlimSessionType.Group,
        MlsSettings = new SlimMlsSettings(),
        MaxRetries = 5,
        RetryInterval = TimeSpan.FromSeconds(5),
        Metadata = new Dictionary<string, string>()
    };

    // Create the group session on the given channel
    using var session = await app.CreateSessionAsync(channelName, config);

    Console.WriteLine($"Group session created on channel: {channelName}");
    ```

=== "React Native"

    ```tsx
    const sessionConfig = {
        sessionType: slimBindings.SessionType.Group,
        maxRetries: 5,
        interval: 5000, // milliseconds
        metadata: new Map(),
        mlsSettings: { headerIntegrityValidationPercent: 100 },
    };

    // Create the group session on the given channel
    const session = await app.createSessionAndWaitAsync(sessionConfig, channelName);

    console.log(`Group session created on channel: ${channelName}`);
    ```

### Invite a Participant

The session creator acts as a moderator and can invite other applications to join.

When the service has one Edge connection and `default_gateway` is `auto` (the
default), SLIM automatically uses that connection for the discovery publish.
No route needs to be configured before the invite. If the service has multiple
Edge connections, automatic selection is ambiguous; use `set_route` (or pin a
default gateway) when the invite must use a specific uplink. The same explicit
routing is required when `default_gateway` is set to `off`.

=== "Rust"

    ```rust
    let participant_name = ProtoName::from_strings(["myorg", "default", "participant"]);

    // Invite — performs discovery + MLS key exchange
    session.invite_participant(&participant_name).await?.await?;
    println!("Invited participant to the group");
    ```

=== "Python"

    ```python
    async def invite_participant(app, session, participant_name):
        # Invite the participant — this performs discovery + MLS key exchange
        handle = await session.invite_async(participant_name)
        await handle.wait_async()

        print(f"Invited {participant_name} to the group")
    ```

=== "Go"

    ```go
    func inviteParticipant(session *slim.Session, name *slim.Name) error {
        // Invite the participant — this performs discovery + MLS key exchange
        if err := session.InviteAndWaitAsync(name); err != nil {
            return err
        }
        return nil
    }
    ```

=== "Java"

    ```java
    void inviteParticipant(Session session, Name participantName) throws Exception {
        // Invite the participant — this performs discovery + MLS key exchange
        session.inviteAndWait(participantName);

        System.out.println("Invited " + participantName + " to the group");
    }
    ```

=== "Kotlin"

    ```kotlin
    suspend fun inviteParticipant(session: Session, participantName: Name) {
        // Invite the participant — this performs discovery + MLS key exchange
        val handle = session.inviteAsync(participantName)
        handle.waitAsync()

        println("Invited $participantName to the group")
    }
    ```

=== "Node.js"

    ```typescript
    // Invite the participant
    await session.inviteAndWaitAsync(inviteName);

    console.log(`Invited ${inviteName} to the group`);
    ```

=== ".NET"

    ```csharp
    using var inviteName = SlimName.Parse("myorg/default/participant");

    // Invite the participant (synchronous)
    session.Invite(inviteName);

    Console.WriteLine($"Invited {inviteName} to the group");
    ```

=== "React Native"

    ```tsx
    // Invite the participant
    await session.inviteAndWaitAsync(inviteName);

    console.log(`Invited ${inviteName} to the group`);
    ```

## Send a Message

`publish_and_wait_async` / `PublishAndWaitAsync` delivers the message to all current session participants. For point-to-point sessions this is just the single remote peer; for group sessions every member receives it.

=== "Rust"

    ```rust
    session.publish(&channel_name, b"hello".to_vec(), None, None).await?;
    ```

=== "Python"

    ```python
    await session.publish_and_wait_async(
        b"hello",   # payload: bytes
        None,       # payload_type: str | None
        None,       # metadata: dict | None
    )
    ```

=== "Go"

    ```go
    if err := session.PublishAndWaitAsync([]byte("hello"), nil, nil); err != nil {
        log.Fatal(err)
    }
    ```

=== "Java"

    ```java
    session.publishAndWait("hello".getBytes(), null, null);
    ```

=== "Kotlin"

    ```kotlin
    val handle = session.publishAsync("hello".toByteArray(), null, null)
    handle.waitAsync()
    ```

=== "Node.js"

    ```typescript
    await session.publishAndWaitAsync(new TextEncoder().encode("hello").buffer, undefined, undefined);
    ```

=== ".NET"

    ```csharp
    await session.PublishAsync("hello");
    ```

=== "React Native"

    ```tsx
    // Payload is an ArrayBuffer
    const payload = new Uint8Array("hello".split('').map(c => c.charCodeAt(0))).buffer;
    await session.publishAndWaitAsync(payload, undefined, undefined);
    ```

## Listen for a Reply

After sending, call `get_message_async` to wait for an inbound message on the same session.

=== "Rust"

    ```rust
    // Messages arrive via spawn_receiver on the session context
    ctx.spawn_receiver(|mut msg_rx, _| async move {
        while let Some(received) = msg_rx.recv().await {
            match received {
                Ok(msg) => {
                    if let Some(payload) = msg.get_payload().and_then(|c| c.as_application_payload().ok()) {
                        println!("Received: {}", String::from_utf8_lossy(&payload.blob));
                    }
                    break;
                }
                // a message was dropped, the session is still open
                Err(SessionError::DecryptionFailed { .. }) => continue,
                Err(_) => break,
            }
        }
    });
    ```

=== "Python"

    ```python
    import datetime

    while True:
        try:
            received = await session.get_message_async(
                timeout=datetime.timedelta(seconds=30)
            )
            break
        except slim_bindings.SlimError.DecryptionFailed:
            continue  # a message was dropped, the session is still open
    print("Received:", received.payload.decode())
    ```

=== "Go"

    ```go
    import (
        "errors"
        "time"
    )

    timeout := 30 * time.Second
    msg, err := session.GetMessageAsync(&timeout)
    for errors.Is(err, slim.ErrSlimErrorDecryptionFailed) {
        // a message was dropped, the session is still open
        msg, err = session.GetMessageAsync(&timeout)
    }
    if err != nil {
        log.Fatal(err)
    }
    fmt.Println("Received:", string(msg.Payload))
    ```

=== "Java"

    ```java
    import java.time.Duration;

    ReceivedMessage msg;
    while (true) {
        try {
            msg = session.getMessage(Duration.ofSeconds(30));
            break;
        } catch (SlimException.DecryptionFailed e) {
            // a message was dropped, the session is still open
        }
    }
    System.out.println("Received: " + new String(msg.payload()));
    ```

=== "Kotlin"

    ```kotlin
    import java.time.Duration

    var msg: ReceivedMessage? = null
    while (msg == null) {
        try {
            msg = session.getMessageAsync(Duration.ofSeconds(30))
        } catch (e: SlimException.DecryptionFailed) {
            // a message was dropped, the session is still open
        }
    }
    println("Received: " + String(msg.payload))
    ```

=== "Node.js"

    ```typescript
    let msg;
    while (!msg) {
        try {
            msg = await session.getMessageAsync(30000); // timeout in milliseconds
        } catch (e) {
            // a message was dropped, the session is still open
            if (!SlimError.DecryptionFailed.instanceOf(e)) throw e;
        }
    }
    console.log("Received:", Buffer.from(msg.payload).toString());
    ```

=== ".NET"

    ```csharp
    ReceivedMessage? msg = null;
    while (msg is null)
    {
        try
        {
            msg = await session.GetMessageAsync(TimeSpan.FromSeconds(30));
        }
        catch (SlimException.DecryptionFailed)
        {
            // a message was dropped, the session is still open
        }
    }
    Console.WriteLine($"Received: {msg.Text}");
    ```

=== "React Native"

    ```tsx
    let msg;
    while (!msg) {
        try {
            msg = await session.getMessageAsync(30000);
        } catch (e) {
            // a message was dropped, the session is still open
            if (!SlimError.DecryptionFailed.instanceOf(e)) throw e;
        }
    }
    const text = String.fromCharCode(...new Uint8Array(msg.payload));
    console.log("Received:", text);
    ```

## Send to a Specific Participant

In a group session, `publish_to_and_wait_async` / `PublishToAndWaitAsync` sends to a single participant using the context from a previously received message. Other group members do not see the message.

=== "Rust"

    ```rust
    // Inside a receive loop (see Receiving a Session), where msg is a received message
    // Reply to the sender of a received message, on the connection it arrived on
    if let Err(e) = session
        .publish_to(&msg.get_source(), msg.get_incoming_conn(), b"private reply".to_vec(), None, None)
        .await
    {
        eprintln!("Reply failed: {e}");
    }
    ```

=== "Python"

    ```python
    # received is a ReceivedMessage obtained from session.get_message_async(...)
    await session.publish_to_and_wait_async(
        received.context,
        b"private reply",
        None,   # payload_type
        {},     # metadata
    )
    ```

=== "Go"

    ```go
    // msg is obtained from session.GetMessageAsync(...)
    if err := session.PublishToAndWaitAsync(msg.Context, []byte("private reply"), nil, nil); err != nil {
        log.Fatal(err)
    }
    ```

=== "Java"

    ```java
    // msg is obtained from session.getMessage(...)
    session.publishToAndWait(msg.context(), "private reply".getBytes(), null, null);
    ```

=== "Kotlin"

    ```kotlin
    // msg is obtained from session.getMessageAsync(...)
    val handle = session.publishToAsync(msg.context, "private reply".toByteArray(), null, null)
    handle.waitAsync()
    ```

=== "Node.js"

    ```typescript
    // msg is obtained from session.getMessageAsync(...)
    await session.publishToAndWaitAsync(
        msg.context,
        new TextEncoder().encode("private reply").buffer,
        undefined,
        undefined
    );
    ```

=== ".NET"

    ```csharp
    // msg is obtained from session.GetMessageAsync(...)
    await session.ReplyAsync(msg, "private reply");
    ```

=== "React Native"

    ```tsx
    // msg is obtained from session.getMessageAsync(...)
    const payload = new Uint8Array("private reply".split('').map(c => c.charCodeAt(0))).buffer;
    await session.publishToAndWaitAsync(msg.context, payload, undefined, undefined);
    ```

## Close the Session

Always call `close` when you are finished with a session. This notifies the remote peer (P2P) or all group members (group session) that you are leaving, flushes any in-flight messages, and releases local resources.

=== "Rust"

    ```rust
    // Close the session and wait for the operation to complete
    session.close()?.await?;
    ```

=== "Python"

    ```python
    await session.close_and_wait_async()
    ```

=== "Go"

    ```go
    if err := session.CloseAndWaitAsync(); err != nil {
        log.Fatal(err)
    }
    ```

=== "Java"

    ```java
    session.closeAndWait();
    ```

=== "Kotlin"

    ```kotlin
    session.closeAndWaitAsync()
    ```

=== "Node.js"

    ```typescript
    await session.closeAndWaitAsync();
    ```

=== ".NET"

    ```csharp
    // Closing goes through the app that owns the session
    await app.DeleteSessionAsync(session);
    ```

=== "React Native"

    ```tsx
    await session.closeAndWaitAsync();
    ```

!!! tip "Group sessions: soft close vs hard close"
    `close_with_mode(CloseMode::Soft)` / `closeWithModeAndWaitAsync(CloseMode.SOFT)` goes offline temporarily without leaving the roster — the session can be restored later with `rejoin`. `CloseMode::Hard` (or the plain `close()` call) terminates the session permanently. When using persistence, prefer `CloseMode::Soft` so the session survives a restart. See [Session Persistence](./tutorial-persistence.md#close-and-rejoin).

## Advanced Session Config

### Reliability

By default, if `max_retries` and `interval` are omitted (or set to `null`/`nil`), the session layer sends messages fire-and-forget — no acknowledgement is requested and no retransmission occurs.

When `max_retries` and `interval` are set, the session layer requests an acknowledgement for each message. If no ack arrives within `interval`, the message is resent. This repeats up to `max_retries` times before the session reports a delivery failure to your application.

The code examples in this tutorial use `max_retries=5` and a 5-second interval. Leave both unset (`None`/`null`/`nil`) for unreliable (fire-and-forget) delivery; setting `max_retries` to `0` still requests acknowledgements, it just never retransmits. The .NET `SlimSessionConfig` always sets both (defaults: 5 retries, 1-second `RetryInterval`), so .NET sessions are always reliable.

### End-to-End Encryption

Provide an `MlsSettings` object in the `SessionConfig` to enable MLS-based end-to-end encryption. The `header_integrity_validation_percent` field controls what percentage of message headers are validated (100 = all headers).

The session layer handles all key establishment automatically — your application code stays the same.

The examples in this tutorial already have MLS enabled. To disable it, set `mls_settings=None` / `MlsSettings = null` / `MlsSettings: nil` / omit the `MlsSettings` argument.

## Runnable Examples

The [slim-bindings repository](https://github.com/agntcy/slim-bindings) contains complete, runnable examples:

- [Python point-to-point example](https://github.com/agntcy/slim-bindings/blob/main/python/examples/point_to_point.py)
- [Python group example](https://github.com/agntcy/slim-bindings/blob/main/python/examples/group.py)
- [Go examples](https://github.com/agntcy/slim-bindings/tree/main/go/examples)
- [Java examples](https://github.com/agntcy/slim-bindings/tree/main/java/examples)
- [Kotlin examples](https://github.com/agntcy/slim-bindings/tree/main/kotlin/examples)
- [Node.js examples](https://github.com/agntcy/slim-bindings/tree/main/node/examples)

## Next Steps

- [Receiving a Session](./tutorial-receive.md) — Listen for incoming sessions, receive messages, and reply
- [Sessions](../../../architecture/sessions/index.md) — Deep dive into session types, sequence diagrams, and the full API
- [Groups](../../../architecture/sessions/group.md) — Group creation and membership management via the SLIM Controller
