// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

mod tests {
    use std::{net::SocketAddr, sync::Arc};

    use anyhow::Context;
    use slim_datapath::api::ProtoName as Name;
    use slim_datapath::messages::utils::SlimHeaderFlags;
    use slim_testing::common::reserve_local_port;
    use tracing::info;
    use tracing_test::traced_test;

    use slim_config::tls::client::TlsClientConfig;
    use slim_config::tls::server::TlsServerConfig;
    use slim_config::{client::ClientConfig, server::ServerConfig};
    use slim_datapath::api::{DataPlaneServiceServer, ProtoMessage as Message};
    use slim_datapath::errors::DataPathError;
    use slim_datapath::message_processing::MessageProcessor;

    /// Poll for server readiness with exponential backoff (max 2 seconds)
    async fn wait_for_server_ready(addr: &str, max_attempts: u32) {
        for attempt in 0..max_attempts {
            match tokio::net::TcpStream::connect(addr).await {
                Ok(_) => return, // Server is ready
                Err(_) => {
                    if attempt < max_attempts - 1 {
                        let backoff =
                            std::time::Duration::from_millis(50 * (1 + attempt as u64).min(10));
                        tokio::time::sleep(backoff).await;
                    }
                }
            }
        }
    }

    async fn run_transport_roundtrip(
        server_conf: ServerConfig,
        client_conf: ClientConfig,
        connect_addr: Option<SocketAddr>,
        transport_label: &str,
    ) -> anyhow::Result<u64> {
        let processor = MessageProcessor::new();
        let server_token = processor.run_server(&server_conf).await.context(format!(
            "failed to start {transport_label} dataplane server"
        ))?;

        // Wait for server to be ready by polling instead of fixed sleep
        let addr = if let Some(addr) = connect_addr {
            addr.to_string()
        } else {
            let port = server_conf
                .endpoint
                .rsplit(':')
                .next()
                .and_then(|p| p.parse::<u16>().ok())
                .expect("failed to parse port from server endpoint");
            format!("127.0.0.1:{port}")
        };
        wait_for_server_ready(&addr, 40).await;

        let (_handle, conn_index) = processor
            .connect(client_conf, None, connect_addr)
            .await
            .context(format!("failed to connect {transport_label} client"))?;

        for _ in 0..3 {
            processor
                .send_msg(make_message("org", "namespace", "type"), conn_index)
                .await
                .context(format!(
                    "failed to send message over {transport_label} client transport"
                ))?;
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        for _ in 0..3 {
            processor
                .send_msg(make_message("org", "namespace", "type"), 0)
                .await
                .context(format!(
                    "failed to send message over {transport_label} server transport"
                ))?;
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        let _ = processor.disconnect(conn_index);
        server_token.cancel();
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        processor
            .shutdown()
            .await
            .context(format!("failed to shutdown {transport_label} processor"))?;

        Ok(conn_index)
    }

    #[tokio::test]
    #[traced_test]
    async fn test_connection() {
        let port = reserve_local_port();
        // setup server from configuration
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"));
        server_conf.tls_setting.insecure = true;

        let processor = MessageProcessor::new();
        let svc = Arc::new(processor);
        let msg_processor = svc.clone();
        let ep_server = server_conf
            .to_server_future(&[DataPlaneServiceServer::from_arc(svc)])
            .await
            .unwrap();

        // start server
        tokio::spawn(async move {
            if let Err(e) = ep_server.await {
                // panic to stop the test
                panic!("Server error: {:?}", e);
            }
        });

        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;

        // connect client
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.tls_setting.insecure = true;

        // create bidirectional stream
        info!("Client connected");
        let (_, conn_index) = msg_processor
            .connect(
                client_config,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            )
            .await
            .expect("error creating channel");

        // send messages from the client
        for n in 0..5 {
            let msg = make_message("org", "namespace", "type");
            let res = msg_processor.send_msg(msg, conn_index);
            match res.await {
                Ok(_) => {
                    info!(%n, "sent message to the server");
                }
                Err(err) => {
                    panic!("error sending message {:?}", err);
                }
            };
        }

        // wait for messages to be received by the server
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        // assert messages from the client were received by the server
        let expected_msg = "received message from connection conn_index=0";
        assert!(logs_contain(expected_msg));

        // send messages from server
        for n in 0..5 {
            let msg = make_message("org", "namespace", "type");
            // let's assume that the connection index is 0
            let res = msg_processor.send_msg(msg, 0).await;
            match res {
                Ok(_) => info!(%n, "sent message to the client"),
                Err(e) => panic!("error sending message {:?}", e),
            };
        }

        // wait for messages to be received by the client
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        // assert messages from the server were received by the client
        let expected_msg = "received message from connection conn_index=".to_string()
            + conn_index.to_string().as_ref();
        assert!(logs_contain(&expected_msg));

        // test the local connections
        let (_conn_id, tx, mut rx) = msg_processor.register_local_connection(false).unwrap();

        // send messages from tx and verify that they are received by rx
        let msg = make_message("org", "namespace", "type");
        tx.send(Ok(msg)).await.unwrap();

        // wait for messages to be received by the server
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        // assert messages from the client were received by the server
        let expected_msg =
            "received message from connection conn_index=".to_string() + (2).to_string().as_ref();
        assert!(logs_contain(&expected_msg));

        // let's now send a message to the connection 2 in the connection table
        let msg = make_message("message-for-us", "namespace-for-us", "type-for-us");

        // clone to keep a copy
        msg_processor.send_msg(msg.clone(), 2).await.unwrap();

        // read from rx channel
        let received_msg = rx.recv().await.unwrap();

        assert!(
            received_msg.is_ok(),
            "error receiving message {:?}",
            received_msg.err()
        );

        // make sure what we received is what we sent
        assert_eq!(received_msg.unwrap(), msg);

        // try to send a subscription_from message
        let sub_form = make_sub_from_command("org", "ns", "type", 0);
        tx.send(Ok(sub_form)).await.unwrap();

        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        let expected_msg = "processing subscription";
        assert!(logs_contain(expected_msg));

        // try to send a forward_to message
        let fwd_to = make_fwd_to_command("org", "ns", "type", 0);
        tx.send(Ok(fwd_to)).await.unwrap();

        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        // The subscription forwarder handles forwarding to the forward connection.
        assert!(
            logs_contain("spawning subscription forwarder task")
                || logs_contain("forwarding subscription to forward connection")
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_disconnection() {
        let port = reserve_local_port();
        // setup server from configuration
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"));
        server_conf.tls_setting.insecure = true;

        let processor = MessageProcessor::new();
        let svc = Arc::new(processor);
        let msg_processor = svc.clone();

        let ep_server = server_conf
            .to_server_future(&[DataPlaneServiceServer::from_arc(svc)])
            .await
            .unwrap();

        tokio::spawn(async move {
            if let Err(e) = ep_server.await {
                panic!("Server error: {:?}", e);
            }
        });

        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;

        // create a client config we will attach to the connection
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.tls_setting.insecure = true;

        // connect with client_config Some(...)
        let (_, conn_index) = msg_processor
            .connect(
                client_config.clone(),
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            )
            .await
            .expect("error creating channel");

        // ensure connection exists before disconnect
        assert!(msg_processor.connection_table().get(conn_index).is_some());

        // disconnect (should cancel stream and eventually remove connection)
        let _returned_cfg = msg_processor
            .disconnect(conn_index)
            .expect("disconnect should return client config");

        // wait for cancellation to propagate and stream task to drop connection
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

        // after disconnect the connection should be removed
        assert!(
            msg_processor.connection_table().get(conn_index).is_none(),
            "connection should be removed after disconnect"
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_transport_roundtrip_grpc() -> anyhow::Result<()> {
        let port = reserve_local_port();
        let server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"))
            .with_tls_settings(TlsServerConfig::insecure());

        let client_conf = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"))
            .with_tls_setting(TlsClientConfig::insecure());

        let conn_index = run_transport_roundtrip(
            server_conf,
            client_conf,
            Some(SocketAddr::from(([127, 0, 0, 1], port))),
            "grpc",
        )
        .await?;

        assert!(logs_contain(
            "received message from connection conn_index=0"
        ));
        let expected = format!("received message from connection conn_index={conn_index}");
        assert!(logs_contain(expected.as_str()));
        Ok(())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_websocket_connection_ws() -> anyhow::Result<()> {
        let port = reserve_local_port();
        let server_conf = ServerConfig::with_endpoint(&format!("ws://127.0.0.1:{port}"))
            .with_tls_settings(TlsServerConfig::insecure());

        let client_conf = ClientConfig::with_endpoint(&format!("ws://127.0.0.1:{port}"))
            .with_tls_setting(TlsClientConfig::insecure());
        let conn_index =
            run_transport_roundtrip(server_conf, client_conf, None, "websocket ws").await?;

        assert!(logs_contain(
            "received message from connection conn_index=0"
        ));
        let expected = format!("received message from connection conn_index={conn_index}");
        assert!(logs_contain(expected.as_str()));
        Ok(())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_websocket_connection_wss() -> anyhow::Result<()> {
        let port = reserve_local_port();
        let grpc_tls_testdata = slim_testing::keys::grpc_dir()
            .to_string_lossy()
            .into_owned();

        let server_tls = TlsServerConfig::new().with_cert_and_key_file(
            &format!("{}/server.crt", grpc_tls_testdata),
            &format!("{}/server.key", grpc_tls_testdata),
        );

        let server_conf = ServerConfig::with_endpoint(&format!("wss://127.0.0.1:{port}"))
            .with_tls_settings(server_tls);

        let client_tls =
            TlsClientConfig::new().with_ca_file(&format!("{}/ca.crt", grpc_tls_testdata));

        let client_conf = ClientConfig::with_endpoint(&format!("wss://127.0.0.1:{port}"))
            .with_server_name("example1")
            .with_tls_setting(client_tls);
        let conn_index =
            run_transport_roundtrip(server_conf, client_conf, None, "websocket wss").await?;

        assert!(logs_contain(
            "received message from connection conn_index=0"
        ));
        let expected = format!("received message from connection conn_index={conn_index}");
        assert!(logs_contain(expected.as_str()));
        Ok(())
    }

    fn make_message(org: &str, ns: &str, name: &str) -> Message {
        let source = Name::from_strings([org, ns, name]).with_id(0);
        let name = Name::from_strings([org, ns, name]).with_id(1);
        Message::builder()
            .source(source)
            .destination(name)
            .build_subscribe()
            .unwrap()
    }

    fn make_sub_from_command(org: &str, ns: &str, name_str: &str, from_conn: u64) -> Message {
        let source = Name::from_strings([org, ns, name_str]).with_id(0);
        let name = Name::from_strings([org, ns, name_str]);
        Message::builder()
            .source(source)
            .destination(name)
            .flags(SlimHeaderFlags::default().with_recv_from(from_conn))
            .build_subscribe()
            .unwrap()
    }

    fn make_fwd_to_command(org: &str, ns: &str, name_str: &str, to_conn: u64) -> Message {
        let source = Name::from_strings([org, ns, name_str]).with_id(0);
        let name = Name::from_strings([org, ns, name_str]);
        Message::builder()
            .source(source)
            .destination(name)
            .flags(SlimHeaderFlags::default().with_forward_to(to_conn))
            .build_subscribe()
            .unwrap()
    }

    #[tokio::test]
    #[traced_test]
    async fn test_message_processor_shutdown() {
        // create a message processor
        let processor = MessageProcessor::new();
        // register a local connection to create background tasks
        let (_conn_id, tx, _rx) = processor.register_local_connection(false).unwrap();
        // send a message to exercise processing path
        let msg = make_message("org", "ns", "type");
        tx.send(Ok(msg)).await.unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        // first shutdown succeeds
        processor.shutdown().await.expect("shutdown should succeed");
        // second shutdown must fail with AlreadyCloseError
        let err = processor
            .shutdown()
            .await
            .expect_err("second shutdown must fail");
        assert!(
            matches!(err, DataPathError::AlreadyClosedError),
            "error must be AlreadyClosedError"
        );
    }

    #[tokio::test]
    #[traced_test]
    async fn test_edge_connection_reconnects_on_drop() {
        use slim_config::conn_type::ConnType;

        let port = reserve_local_port();
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"));
        server_conf.tls_setting.insecure = true;

        // Use a separate processor for the server side
        let server_processor = MessageProcessor::new();
        let server_arc = Arc::new(server_processor);
        let server_mp = server_arc.clone();

        let ep_server = server_conf
            .to_server_future(&[DataPlaneServiceServer::from_arc(server_arc)])
            .await
            .unwrap();

        let server_handle = tokio::spawn(async move {
            let _ = ep_server.await;
        });

        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;

        // Client processor is separate
        let client_processor = MessageProcessor::new();

        // Connect with Edge connection type
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.tls_setting.insecure = true;
        client_config.connection_type = ConnType::Edge;

        let (_, conn_index) = client_processor
            .connect(
                client_config,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            )
            .await
            .expect("error creating channel");

        assert!(
            client_processor
                .connection_table()
                .get(conn_index)
                .is_some()
        );

        // Shut down the server processor and abort the server to break the connection
        server_mp.shutdown().await.ok();
        server_handle.abort();

        // Give time for the client to detect the broken connection and attempt reconnect
        tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;

        // Edge connection should attempt to reconnect
        assert!(logs_contain(
            "connection lost with remote endpoint, attempting to reconnect"
        ));

        client_processor.shutdown().await.ok();
    }

    #[tokio::test]
    #[traced_test]
    async fn test_remote_connection_does_not_reconnect_on_drop() {
        use slim_config::conn_type::ConnType;

        let port = reserve_local_port();
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"));
        server_conf.tls_setting.insecure = true;

        // Use a separate processor for the server side
        let server_processor = MessageProcessor::new();
        let server_arc = Arc::new(server_processor);
        let server_mp = server_arc.clone();

        let ep_server = server_conf
            .to_server_future(&[DataPlaneServiceServer::from_arc(server_arc)])
            .await
            .unwrap();

        let server_handle = tokio::spawn(async move {
            let _ = ep_server.await;
        });

        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;

        // Client processor is separate
        let client_processor = MessageProcessor::new();

        // Connect with Remote connection type (controller-managed)
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.tls_setting.insecure = true;
        client_config.connection_type = ConnType::Remote;

        let (_, conn_index) = client_processor
            .connect(
                client_config,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            )
            .await
            .expect("error creating channel");

        assert!(
            client_processor
                .connection_table()
                .get(conn_index)
                .is_some()
        );

        // Shut down the server processor and abort the server to break the connection
        server_mp.shutdown().await.ok();
        server_handle.abort();

        // Give time for the client to detect the broken connection
        tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;

        // Remote connection should NOT attempt to reconnect
        assert!(!logs_contain(
            "connection lost with remote endpoint, attempting to reconnect"
        ));

        // Connection should be cleaned up
        assert!(
            client_processor
                .connection_table()
                .get(conn_index)
                .is_none(),
            "remote connection should be removed without reconnection"
        );

        client_processor.shutdown().await.ok();
    }

    /// A negotiated incoming Remote connection is reported to the server's
    /// controller with the link id of the connection.
    #[tokio::test]
    async fn test_remote_link_negotiated_is_sent_to_controller() {
        use slim_config::conn_type::ConnType;
        use slim_datapath::controller_events::DataPlaneEvent;

        let port = reserve_local_port();
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"));
        server_conf.tls_setting.insecure = true;

        let server_processor = MessageProcessor::new();
        let mut server_events = server_processor
            .register_controller_events()
            .expect("controller events already registered");
        let server_token = server_processor
            .run_server(&server_conf)
            .await
            .expect("error starting server");
        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;

        let client_processor = MessageProcessor::new();
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.tls_setting.insecure = true;
        client_config.connection_type = ConnType::Remote;

        let (_, conn_index) = client_processor
            .connect(
                client_config,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            )
            .await
            .expect("error creating channel");
        let link_id = client_processor
            .connection_table()
            .get(conn_index)
            .and_then(|c| c.link_id())
            .expect("negotiated connection has a link id");

        let event = tokio::time::timeout(std::time::Duration::from_secs(5), server_events.recv())
            .await
            .expect("timeout waiting for controller event")
            .expect("controller events channel closed");
        match event {
            DataPlaneEvent::LinkNegotiated {
                link_id: received, ..
            } => assert_eq!(received, link_id),
            other => panic!("unexpected event {other:?}"),
        }

        server_token.cancel();
        client_processor.shutdown().await.ok();
        server_processor.shutdown().await.ok();
    }

    /// The epoch the connecting side sets on the link negotiation reaches the
    /// accepting side's controller, and a re-created connection of the same
    /// link carries a larger one.
    #[tokio::test]
    async fn test_link_epoch_is_sent_to_controller_and_increases_on_reconnect() {
        use slim_config::conn_type::ConnType;
        use slim_datapath::controller_events::DataPlaneEvent;

        let port = reserve_local_port();
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"));
        server_conf.tls_setting.insecure = true;

        let server_processor = MessageProcessor::new();
        let mut server_events = server_processor
            .register_controller_events()
            .expect("controller events already registered");
        let server_token = server_processor
            .run_server(&server_conf)
            .await
            .expect("error starting server");
        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;

        let client_processor = MessageProcessor::new();
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.tls_setting.insecure = true;
        client_config.connection_type = ConnType::Remote;
        let link_id = client_config.link_id.clone();

        let mut epochs = Vec::new();
        for _ in 0..2 {
            let (_, conn_index) = client_processor
                .connect(
                    client_config.clone(),
                    None,
                    Some(SocketAddr::from(([127, 0, 0, 1], port))),
                )
                .await
                .expect("error creating channel");
            let sent = client_processor
                .connection_table()
                .get(conn_index)
                .map(|c| c.link_epoch())
                .expect("negotiated connection");
            assert_ne!(sent, 0, "the connecting side sets an epoch");

            let event =
                tokio::time::timeout(std::time::Duration::from_secs(5), server_events.recv())
                    .await
                    .expect("timeout waiting for controller event")
                    .expect("controller events channel closed");
            match event {
                DataPlaneEvent::LinkNegotiated {
                    link_id: received,
                    link_epoch,
                    ..
                } => {
                    assert_eq!(received, link_id);
                    assert_eq!(link_epoch, sent);
                }
                other => panic!("unexpected event {other:?}"),
            }
            epochs.push(sent);
            client_processor.disconnect(conn_index).expect("disconnect");
        }
        assert!(
            epochs[1] > epochs[0],
            "a re-created connection carries a larger epoch: {epochs:?}"
        );

        server_token.cancel();
        client_processor.shutdown().await.ok();
        server_processor.shutdown().await.ok();
    }

    /// A data plane server on 127.0.0.1:`port`, served by its own processor.
    async fn start_dataplane_server(
        port: u16,
    ) -> (Arc<MessageProcessor>, tokio::task::JoinHandle<()>) {
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"));
        server_conf.tls_setting.insecure = true;
        let processor = Arc::new(MessageProcessor::new());
        let server = server_conf
            .to_server_future(&[DataPlaneServiceServer::from_arc(processor.clone())])
            .await
            .unwrap();
        let handle = tokio::spawn(async move {
            let _ = server.await;
        });
        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;
        (processor, handle)
    }

    /// Connect `processor` to the server on 127.0.0.1:`port`.
    async fn connect_to(
        processor: &MessageProcessor,
        port: u16,
        mut client_config: ClientConfig,
    ) -> u64 {
        client_config.tls_setting.insecure = true;
        let (_, conn_index) = processor
            .connect(
                client_config,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            )
            .await
            .expect("error creating channel");
        conn_index
    }

    /// Wait until `conn_index` is no longer in the connection table.
    async fn wait_for_connection_removed(processor: &MessageProcessor, conn_index: u64) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while processor.connection_table().get(conn_index).is_some() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "connection {conn_index} not removed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Fail if a `LinkDown` arrives on `events` within half a second.
    async fn assert_no_link_down(
        events: &mut tokio::sync::mpsc::Receiver<slim_datapath::controller_events::DataPlaneEvent>,
    ) {
        use slim_datapath::controller_events::DataPlaneEvent;

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.recv()).await {
            assert!(
                !matches!(event, DataPlaneEvent::LinkDown { .. }),
                "unexpected {event:?}"
            );
        }
    }

    /// When the stream of an outgoing Remote connection ends, the connection
    /// is removed and the controller is told which link went down.
    #[tokio::test]
    async fn test_outgoing_remote_link_down_is_sent_to_controller() {
        use slim_config::conn_type::ConnType;
        use slim_datapath::controller_events::DataPlaneEvent;

        let port = reserve_local_port();
        let (server_mp, server_handle) = start_dataplane_server(port).await;

        let client_processor = MessageProcessor::new();
        let mut client_events = client_processor
            .register_controller_events()
            .expect("controller events already registered");
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.connection_type = ConnType::Remote;
        client_config.link_id = "link-down-test".to_string();
        let conn_index = connect_to(&client_processor, port, client_config).await;

        // The remote end goes away.
        server_mp.shutdown().await.ok();
        server_handle.abort();

        let event = loop {
            let event =
                tokio::time::timeout(std::time::Duration::from_secs(5), client_events.recv())
                    .await
                    .expect("timeout waiting for link down")
                    .expect("controller events channel closed");
            if matches!(event, DataPlaneEvent::LinkDown { .. }) {
                break event;
            }
        };
        assert_eq!(
            event,
            DataPlaneEvent::LinkDown {
                conn_index,
                link_id: "link-down-test".to_string(),
            }
        );
        // Sent once the connection is gone.
        assert!(
            client_processor
                .connection_table()
                .get(conn_index)
                .is_none()
        );

        client_processor.shutdown().await.ok();
    }

    /// A Remote connection closed on purpose with `disconnect` is not
    /// reported as a link down.
    #[tokio::test]
    async fn test_no_link_down_on_disconnect() {
        use slim_config::conn_type::ConnType;

        let port = reserve_local_port();
        let (server_mp, server_handle) = start_dataplane_server(port).await;

        let client_processor = MessageProcessor::new();
        let mut client_events = client_processor
            .register_controller_events()
            .expect("controller events already registered");
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.connection_type = ConnType::Remote;
        let conn_index = connect_to(&client_processor, port, client_config).await;

        client_processor
            .disconnect(conn_index)
            .expect("disconnect failed");
        wait_for_connection_removed(&client_processor, conn_index).await;
        assert_no_link_down(&mut client_events).await;

        client_processor.shutdown().await.ok();
        server_mp.shutdown().await.ok();
        server_handle.abort();
    }

    /// The end of an incoming Remote connection (the server side of a link)
    /// is not reported as a link down.
    #[tokio::test]
    async fn test_no_link_down_for_incoming_remote_connection() {
        use slim_config::conn_type::ConnType;
        use slim_datapath::controller_events::DataPlaneEvent;

        let port = reserve_local_port();
        let (server_mp, server_handle) = start_dataplane_server(port).await;
        let mut server_events = server_mp
            .register_controller_events()
            .expect("controller events already registered");

        let client_processor = MessageProcessor::new();
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.connection_type = ConnType::Remote;
        connect_to(&client_processor, port, client_config).await;

        let server_conn =
            match tokio::time::timeout(std::time::Duration::from_secs(5), server_events.recv())
                .await
                .expect("timeout waiting for controller event")
                .expect("controller events channel closed")
            {
                DataPlaneEvent::LinkNegotiated { conn_index, .. } => conn_index,
                other => panic!("unexpected event {other:?}"),
            };

        // The client goes away: the server side of the link is removed.
        client_processor.shutdown().await.ok();
        wait_for_connection_removed(&server_mp, server_conn).await;
        assert_no_link_down(&mut server_events).await;

        server_mp.shutdown().await.ok();
        server_handle.abort();
    }

    /// An Edge connection that is removed after it failed to reconnect is not
    /// reported as a link down.
    #[tokio::test]
    async fn test_no_link_down_for_edge_connection() {
        use slim_config::client::BackoffConfig;
        use slim_config::conn_type::ConnType;

        let port = reserve_local_port();
        let (server_mp, server_handle) = start_dataplane_server(port).await;

        let client_processor = MessageProcessor::new();
        let mut client_events = client_processor
            .register_controller_events()
            .expect("controller events already registered");
        let mut client_config =
            ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}")).with_backoff(
                BackoffConfig::new_fixed_interval(std::time::Duration::from_millis(50), 2),
            );
        client_config.connection_type = ConnType::Edge;
        let conn_index = connect_to(&client_processor, port, client_config).await;

        // The remote end goes away and does not come back: the reconnection
        // attempts fail and the connection is removed.
        server_mp.shutdown().await.ok();
        server_handle.abort();
        wait_for_connection_removed(&client_processor, conn_index).await;
        assert_no_link_down(&mut client_events).await;

        client_processor.shutdown().await.ok();
    }

    /// Dropping a `connect` future that has not returned yet closes the
    /// connection it was setting up, even if the link negotiation already
    /// registered it: no connection is left that nobody owns.
    #[tokio::test]
    async fn test_dropped_connect_leaves_no_connection() {
        use futures::FutureExt;
        use slim_config::conn_type::ConnType;

        let port = reserve_local_port();
        let (server_mp, server_handle) = start_dataplane_server(port).await;

        let client_processor = MessageProcessor::new();
        let link_id = "dropped-connect";
        let mut client_config = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_config.tls_setting.insecure = true;
        client_config.connection_type = ConnType::Remote;
        client_config.link_id = link_id.to_string();
        let has_link = |processor: &MessageProcessor| {
            let mut found = false;
            processor.connection_table().for_each(|_, conn| {
                found |= conn.link_id().as_deref() == Some(link_id);
            });
            found
        };

        // Drive the connect by hand until the negotiation task registered the
        // connection, then drop the connect before it returns. The test runs
        // on a current-thread runtime: the negotiation task does not run
        // between the check of the table and the poll, so the poll never sees
        // a completed negotiation.
        {
            let mut connect = std::pin::pin!(client_processor.connect(
                client_config,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            ));
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            while !has_link(&client_processor) {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "connection not registered"
                );
                if let Some(res) = connect.as_mut().now_or_never() {
                    panic!("connect returned before the connection was registered: {res:?}");
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while has_link(&client_processor) || !server_mp.connection_table().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the connection of a dropped connect was not closed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        client_processor.shutdown().await.ok();
        server_mp.shutdown().await.ok();
        server_handle.abort();
    }

    #[test]
    fn test_conn_type_index_stability() {
        use slim_config::conn_type::ConnType;

        assert_eq!(ConnType::Local.index(), 0);
        assert_eq!(ConnType::Remote.index(), 1);
        assert_eq!(ConnType::Peer.index(), 2);
        assert_eq!(ConnType::Edge.index(), 3);
        assert_eq!(ConnType::ALL.len(), 4);
        assert_eq!(ConnType::COUNT, 4);
    }

    #[test]
    fn test_conn_type_edge_proto_mapping() {
        use slim_datapath::api::proto::dataplane::v1::LinkConnectionType;
        use slim_datapath::tables::ConnType;

        // ConnType::Edge -> LinkConnectionType::Edge
        let proto: LinkConnectionType = ConnType::Edge.into();
        assert_eq!(proto, LinkConnectionType::Edge);

        // ConnType::Remote -> LinkConnectionType::Remote (unchanged)
        let proto: LinkConnectionType = ConnType::Remote.into();
        assert_eq!(proto, LinkConnectionType::Remote);

        // ConnType::Peer -> LinkConnectionType::Peer (unchanged)
        let proto: LinkConnectionType = ConnType::Peer.into();
        assert_eq!(proto, LinkConnectionType::Peer);
    }
}
