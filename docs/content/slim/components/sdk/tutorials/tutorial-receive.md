# Tutorial: Receiving a Session

This tutorial shows how to receive an incoming session, read messages from it, and send replies. This is the counterpart to [Creating a Session](./tutorial-session.md), which covers the initiating side.

## Prerequisites

- Completed [Creating an App](./tutorial-app.md) — you need the `app` and `conn_id` objects

## Listen for an Incoming Session

The receiving side does not call `create_session`. Instead it calls `listen_for_session_async`, which blocks until the remote peer initiates a session (either a point-to-point connection or a group invitation).

=== "Rust"

    ```rust
    use slim_session::Notification;

    // rx is the notification receiver from service.create_app(...): bind it as `mut rx`
    // Wait for an incoming session invitation
    let ctx = loop {
        match rx.recv().await {
            Some(Ok(Notification::NewSession(ctx))) => break ctx,
            Some(_) => continue,
            None => anyhow::bail!("app closed"),
        }
    };
    println!("Session received");
    ```

=== "Python"

    ```python
    import asyncio
    import slim_bindings

    # Wait indefinitely for an incoming session
    session = await local_app.listen_for_session_async(None)

    print(f"Session received from: {session.destination()}")
    ```

=== "Go"

    ```go
    import (
        "fmt"
        "log"

        slim "github.com/agntcy/slim-bindings-go/v3"
    )

    // Wait indefinitely for an incoming session (nil = no timeout)
    session, err := app.ListenForSessionAsync(nil)
    if err != nil {
        log.Fatal(err)
    }

    fmt.Println("Session received")
    ```

=== "Java"

    ```java
    // Wait indefinitely for an incoming session (null = no timeout)
    Session session = app.listenForSession(null);

    System.out.println("Session received");
    ```

=== "Kotlin"

    ```kotlin
    // Wait indefinitely for an incoming session (null = no timeout)
    val session = app.listenForSessionAsync(null)

    println("Session received")
    ```

=== "Node.js"

    ```typescript
    // Wait up to 60 seconds for an incoming session (pass undefined to wait forever)
    const session = await app.listenForSessionAsync(60000);

    console.log("Session received");
    ```

=== ".NET"

    ```csharp
    // Wait up to 60 seconds for an incoming session
    using var session = await app.ListenForSessionAsync(TimeSpan.FromSeconds(60));

    Console.WriteLine($"Session received: {session.Destination}");
    ```

=== "React Native"

    ```tsx
    // Wait up to 60 seconds for an incoming session
    const session = await app.listenForSessionAsync(60000);

    console.log("Session received");
    ```

## Receive Messages

Once the session is established, call `get_message_async` in a loop to receive messages. The call blocks until a message arrives or the timeout expires.

=== "Rust"

    ```rust
    // spawn_receiver consumes ctx, so keep a session handle first
    let session = ctx.session_arc().unwrap();
    let rx_session = session.clone();

    // Spawn a receiver task on the session context
    ctx.spawn_receiver(|mut msg_rx, _| async move {
        let session = rx_session;
        loop {
            match msg_rx.recv().await {
                Some(Ok(msg)) => {
                    if let Some(payload) = msg.get_payload().and_then(|c| c.as_application_payload().ok()) {
                        println!("Received: {}", String::from_utf8_lossy(&payload.blob));
                    }
                    // Reply here, using session and msg (see Reply to Messages below)
                }
                Some(Err(SessionError::DecryptionFailed { .. })) => continue,
                Some(Err(e)) => {
                    eprintln!("Session error: {e}");
                    break;
                }
                None => break, // Session closed
            }
        }
    });
    ```

=== "Python"

    ```python
    import datetime

    while True:
        try:
            msg = await session.get_message_async(
                timeout=datetime.timedelta(seconds=30)
            )
            print("Received:", msg.payload.decode())
        except slim_bindings.SlimError.DecryptionFailed:
            continue  # a message was dropped, the session is still open
        except Exception as e:
            if "session closed" in str(e).lower():
                break
            continue
    ```

=== "Go"

    ```go
    import (
        "errors"
        "fmt"
        "time"

        slim "github.com/agntcy/slim-bindings-go/v3"
    )

    for {
        timeout := 30 * time.Second
        msg, err := session.GetMessageAsync(&timeout)
        if errors.Is(err, slim.ErrSlimErrorDecryptionFailed) {
            continue // a message was dropped, the session is still open
        }
        if err != nil {
            break
        }
        fmt.Println("Received:", string(msg.Payload))
    }
    ```

=== "Java"

    ```java
    import java.time.Duration;

    while (true) {
        try {
            ReceivedMessage msg = session.getMessage(Duration.ofSeconds(30));
            System.out.println("Received: " + new String(msg.payload()));
        } catch (SlimException.DecryptionFailed e) {
            continue;  // a message was dropped, the session is still open
        } catch (Exception e) {
            break;
        }
    }
    ```

=== "Kotlin"

    ```kotlin
    import java.time.Duration

    while (true) {
        try {
            val msg = session.getMessageAsync(Duration.ofSeconds(30))
            println("Received: " + String(msg.payload))
        } catch (e: SlimException.DecryptionFailed) {
            continue  // a message was dropped, the session is still open
        } catch (e: Exception) {
            break
        }
    }
    ```

=== "Node.js"

    ```typescript
    while (true) {
        try {
            const msg = await session.getMessageAsync(30000);
            console.log("Received:", Buffer.from(msg.payload).toString());
        } catch (e) {
            if (SlimError.DecryptionFailed.instanceOf(e)) {
                continue;  // a message was dropped, the session is still open
            }
            break;  // Session closed or timeout
        }
    }
    ```

=== ".NET"

    ```csharp
    while (true)
    {
        try
        {
            var msg = await session.GetMessageAsync(TimeSpan.FromSeconds(30));
            Console.WriteLine($"Received: {msg.Text}");
        }
        catch (SlimException.DecryptionFailed)
        {
            continue;  // a message was dropped, the session is still open
        }
        catch (Exception ex) when (ex.Message.Contains("timeout"))
        {
            continue;
        }
        catch
        {
            break;  // Session closed
        }
    }
    ```

=== "React Native"

    ```tsx
    while (true) {
        try {
            const msg = await session.getMessageAsync(30000);
            const text = String.fromCharCode(...new Uint8Array(msg.payload));
            console.log("Received:", text);
        } catch (e) {
            if (SlimError.DecryptionFailed.instanceOf(e)) {
                continue;  // a message was dropped, the session is still open
            }
            break;  // Session closed or timeout
        }
    }
    ```

!!! note "Messages that cannot be decrypted"
    On an encrypted (MLS) session, a message that cannot be decrypted or authenticated is dropped, and the receive call fails with a `DecryptionFailed` error (`SessionError::DecryptionFailed` in Rust, the `DecryptionFailed` variant of `SlimError` in the bindings). Match on the variant, not on the message text. The session stays open, so keep receiving instead of treating it as the end of the session. A message is reported once however often it is retransmitted, and failures with no decrypted message in between are reported on a doubling schedule (the 1st, 2nd, 4th, 8th, ...). In Rust, the error also carries the sender, the message id and the number of failures left out since the previous report.

## Reply to Messages

There are two ways to reply:

- **Broadcast** (`publish_and_wait_async` / `PublishAndWaitAsync`) — sends to all current session participants. For point-to-point sessions this is just the remote peer; for group sessions every member receives it.
- **Direct reply** (`publish_to_and_wait_async` / `PublishToAndWaitAsync` / `ReplyAsync`) — uses the context from the received message to send back only to the original sender. Other group participants do not see the reply.

=== "Rust"

    ```rust
    // Inside the receive loop above, where `msg` is the received message
    // Broadcast to all participants
    if let Err(e) = session.publish(session.dst(), b"hello everyone".to_vec(), None, None).await {
        eprintln!("Publish failed: {e}");
    }

    // Reply only to the sender, on the connection the received message arrived on
    if let Err(e) = session
        .publish_to(&msg.get_source(), msg.get_incoming_conn(), b"hello back".to_vec(), None, None)
        .await
    {
        eprintln!("Reply failed: {e}");
    }
    ```

=== "Python"

    ```python
    # Broadcast to all participants
    await session.publish_and_wait_async(b"hello everyone", None, None)

    # Reply only to the sender
    await session.publish_to_and_wait_async(
        msg.context,
        b"hello back",
        None,   # payload_type
        {},     # metadata
    )
    ```

=== "Go"

    ```go
    // Broadcast to all participants
    if err := session.PublishAndWaitAsync([]byte("hello everyone"), nil, nil); err != nil {
        log.Fatal(err)
    }

    // Reply only to the sender
    if err := session.PublishToAndWaitAsync(msg.Context, []byte("hello back"), nil, nil); err != nil {
        log.Fatal(err)
    }
    ```

=== "Java"

    ```java
    // Broadcast to all participants
    session.publishAndWait("hello everyone".getBytes(), null, null);

    // Reply only to the sender
    session.publishToAndWait(msg.context(), "hello back".getBytes(), null, null);
    ```

=== "Kotlin"

    ```kotlin
    // Broadcast to all participants
    val broadcastHandle = session.publishAsync("hello everyone".toByteArray(), null, null)
    broadcastHandle.waitAsync()

    // Reply only to the sender
    val replyHandle = session.publishToAsync(msg.context, "hello back".toByteArray(), null, null)
    replyHandle.waitAsync()
    ```

=== "Node.js"

    ```typescript
    // Broadcast to all participants
    await session.publishAndWaitAsync(new TextEncoder().encode("hello everyone").buffer, undefined, undefined);

    // Reply only to the sender
    await session.publishToAndWaitAsync(
        msg.context,
        new TextEncoder().encode("hello back").buffer,
        undefined,
        undefined
    );
    ```

=== ".NET"

    ```csharp
    // Broadcast to all participants
    await session.PublishAsync("hello everyone");

    // Reply only to the sender
    await session.ReplyAsync(msg, "hello back");
    ```

=== "React Native"

    ```tsx
    // Broadcast to all participants
    const broadcast = new Uint8Array("hello everyone".split('').map(c => c.charCodeAt(0))).buffer;
    await session.publishAndWaitAsync(broadcast, undefined, undefined);

    // Reply only to the sender
    const reply = new Uint8Array("hello back".split('').map(c => c.charCodeAt(0))).buffer;
    await session.publishToAndWaitAsync(msg.context, reply, undefined, undefined);
    ```

## Close the Session

When the message loop exits — either because you are done or because the remote side closed the session — call `close` to release local resources and signal the remote peer that you are leaving.

For group sessions there are two close modes: `CloseMode::Soft` goes offline temporarily (you stay on the roster and can rejoin later, including after a process restart when using persistence); `CloseMode::Hard` terminates the session permanently. The examples below use a hard close. If you need to pause and resume, see [Session Persistence](./tutorial-persistence.md#close-and-rejoin).

=== "Rust"

    ```rust
    // Session closed is signalled by None on the receiver; close on your side too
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

## Next Steps

- [Sessions](../../../architecture/sessions/index.md) — Deep dive into session types, sequence diagrams, and the full API
- [Groups](../../../architecture/sessions/group.md) — Group creation and membership management via the SLIM Controller
