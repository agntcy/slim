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

    /// A session message sent over a real gRPC link whose peer accepts a smaller
    /// message size than the sender: the limit is learned during link
    /// negotiation, so the failure is reported to the local app with the session
    /// context instead of being lost on the wire.
    #[tokio::test]
    async fn test_message_over_peer_limit_is_reported_to_the_local_app() {
        use slim_datapath::api::{ProtoSessionMessageType, ProtoSessionType};
        use slim_datapath::errors::ErrorPayload;

        const MIB: usize = 1024 * 1024;

        // Server accepts at most 1 MiB, the client side keeps the 4 MiB default.
        let port = reserve_local_port();
        let mut server_conf = ServerConfig::with_endpoint(&format!("127.0.0.1:{port}"))
            .with_max_message_size(slim_config::ByteSize::mib(1));
        server_conf.tls_setting.insecure = true;
        let server = MessageProcessor::new();
        let server_token = server.run_server(&server_conf).await.unwrap();
        wait_for_server_ready(&format!("127.0.0.1:{port}"), 40).await;

        let client = MessageProcessor::new();
        let mut client_conf = ClientConfig::with_endpoint(&format!("http://127.0.0.1:{port}"));
        client_conf.tls_setting.insecure = true;
        let (_handle, conn_index) = client
            .connect(
                client_conf,
                None,
                Some(SocketAddr::from(([127, 0, 0, 1], port))),
            )
            .await
            .expect("error creating channel");

        // The local app of the client node.
        let (_app_conn, app_tx, mut app_rx) = client.register_local_connection(false).unwrap();

        let session_msg = |payload_len: usize| {
            Message::builder()
                .source(Name::from_strings(["org", "ns", "app"]).with_id(1))
                .destination(Name::from_strings(["org", "ns", "dst"]))
                .forward_to(conn_index)
                .session_type(ProtoSessionType::PointToPoint)
                .session_message_type(ProtoSessionMessageType::Msg)
                .session_id(42)
                .message_id(7)
                .application_payload("text/plain", vec![0u8; payload_len])
                .build_publish()
                .unwrap()
        };

        // 2 MiB: below the local limit but above the peer one.
        app_tx.send(Ok(session_msg(2 * MIB))).await.unwrap();

        let status = tokio::time::timeout(std::time::Duration::from_secs(5), app_rx.recv())
            .await
            .expect("the app was not notified")
            .expect("app channel closed")
            .expect_err("expected an error for the oversized message");
        let payload = ErrorPayload::from_json_str(status.message()).expect("error payload");
        assert!(payload.error.contains("too large"), "{}", payload.error);
        let ctx = payload.session_context.expect("session context");
        assert_eq!(ctx.session_id, 42);
        assert_eq!(ctx.message_id, 7);

        // The link is still up and a message within the limit goes through.
        app_tx.send(Ok(session_msg(1024))).await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), app_rx.recv())
                .await
                .is_err(),
            "no error expected for a message within the limit"
        );
        client
            .send_msg(session_msg(1024), conn_index)
            .await
            .unwrap();

        let _ = client.disconnect(conn_index);
        server_token.cancel();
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
