// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Integration test: a session message above the size limit of the link is
//! reported to the application that sent it.
//!
//! Scenario: a SLIM node accepts messages up to 1 MiB, while the two client
//! apps connected to it keep the 4 MiB default. The limit of the node is learned
//! by the clients during link negotiation. An app opens a point-to-point
//! session and publishes a 2 MiB message: the data plane rejects it before it
//! hits the wire, the error reaches the session layer, and the completion handle
//! of the publish fails.

use std::time::Duration;

use slim_config::ByteSize;
use slim_config::component::{Component, id::ID};
use slim_config::grpc::server::ServerConfig as GrpcServerConfig;
use slim_config::tls::server::TlsServerConfig;
use slim_datapath::api::ProtoName as Name;
use slim_service::ServiceConfiguration;
use slim_session::{Notification, SessionConfig};
use slim_testing::build_client_service;
use slim_testing::common::{create_and_subscribe_app, reserve_local_port};

const MIB: usize = 1024 * 1024;

#[tokio::test(flavor = "multi_thread")]
async fn test_message_over_link_limit_fails_the_publish() {
    // 1. SLIM node accepting at most 1 MiB per message.
    let port = reserve_local_port();
    let server_config = GrpcServerConfig::with_endpoint(&format!("0.0.0.0:{port}"))
        .with_tls_settings(TlsServerConfig::default().with_insecure(true))
        .with_max_message_size(ByteSize::mib(1));
    let mut node = ServiceConfiguration::new()
        .with_dataplane_server(vec![server_config])
        .build_server(ID::new_with_str("slim/0").unwrap())
        .expect("failed to build the node");
    node.start().await.expect("failed to start the node");
    tokio::time::sleep(Duration::from_millis(500)).await;

    // 2. Two apps with the default (4 MiB) limit.
    let sender_name = Name::from_strings(["org", "ns", "sender"]);
    let receiver_name = Name::from_strings(["org", "ns", "receiver"]);

    let (receiver_app, mut receiver_rx, _receiver_conn, _receiver_svc) =
        create_and_subscribe_app(build_client_service(port, &receiver_name), &receiver_name)
            .await
            .expect("failed to create the receiver");
    // Accept the session and drain its messages.
    tokio::spawn(async move {
        while let Some(Ok(Notification::NewSession(ctx))) = receiver_rx.recv().await {
            ctx.spawn_receiver(
                move |mut rx, _weak| async move { while rx.recv().await.is_some() {} },
            );
        }
    });

    let (sender_app, _sender_rx, sender_conn, _sender_svc) =
        create_and_subscribe_app(build_client_service(port, &sender_name), &sender_name)
            .await
            .expect("failed to create the sender");
    sender_app
        .set_route(&receiver_name, sender_conn)
        .await
        .expect("failed to set the route to the receiver");

    // 3. Point-to-point session from the sender to the receiver.
    let config = SessionConfig {
        session_type: slim_datapath::api::ProtoSessionType::PointToPoint,
        max_retries: Some(3),
        interval: Some(Duration::from_secs(1)),
        mls_settings: None,
        initiator: true,
        metadata: Default::default(),
    };
    let (session_ctx, completion) = sender_app
        .create_session(config, receiver_name.clone(), None)
        .await
        .expect("failed to create the session");
    completion.await.expect("session establishment failed");
    let session = session_ctx.session_arc().expect("no session arc");

    // 4. A message above the limit of the link: the publish completion fails.
    let handle = session
        .publish(session.dst(), vec![0u8; 2 * MIB], None, None)
        .await
        .expect("publish should be accepted by the session");
    let result = tokio::time::timeout(Duration::from_secs(10), handle)
        .await
        .expect("the publish never completed: the error was not reported");
    let err = result.expect_err("an oversized message must fail");
    assert!(
        format!("{err:?}").contains("too large"),
        "unexpected error: {err:?}"
    );

    drop(receiver_app);
}
