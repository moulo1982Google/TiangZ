use super::*;
use crate::config::{EndpointAudience, EndpointProtocol, ProcessNetworkConfig, SceneConfig};
use crate::transport_backend::admission::ConnectionAdmission;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

struct EndpointFixture {
    task: crate::transport_backend::EndpointTask,
    address: std::net::SocketAddr,
    writers: ConnectionWriters,
    admission: Arc<ConnectionAdmission>,
    next_connection_id: Arc<AtomicU64>,
    _control: mpsc::Receiver<ProcessEvent>,
    _data: mpsc::Receiver<ProcessEvent>,
    _wake: mpsc::Receiver<()>,
}

/// 通过生产 backend 启动端点，隔离 Tokio 测试运行时持有其任务生命周期。 / Starts the production backend within an isolated Tokio test runtime.
fn endpoint(audience: EndpointAudience, protocol: EndpointProtocol) -> EndpointFixture {
    let network = ProcessNetworkConfig::default();
    endpoint_with_admission(
        audience,
        protocol,
        Arc::new(ConnectionAdmission::new(
            network.max_accepted_connections,
            network.max_pending_handshakes,
        )),
    )
}

/// 多个真实端点使用相同准入所有者，复现生产 Process 的共享范围。 / Shares one admission owner across real endpoints, matching the production process scope.
fn endpoint_with_admission(
    audience: EndpointAudience,
    protocol: EndpointProtocol,
    admission: Arc<ConnectionAdmission>,
) -> EndpointFixture {
    endpoint_with_stats(
        audience,
        protocol,
        Arc::new(ProcessQueueStats {
            admission,
            ..ProcessQueueStats::new(16)
        }),
    )
}

fn endpoint_with_stats(
    audience: EndpointAudience,
    protocol: EndpointProtocol,
    stats: Arc<ProcessQueueStats>,
) -> EndpointFixture {
    endpoint_with_network(audience, protocol, stats, &ProcessNetworkConfig::default())
}

/// 显式选择实际后端，不能将启用 feature 当作运行 io-uring 的证据。 / Selects the actual backend explicitly; enabling a feature does not prove io-uring execution.
fn endpoint_with_network(
    audience: EndpointAudience,
    protocol: EndpointProtocol,
    stats: Arc<ProcessQueueStats>,
    network: &ProcessNetworkConfig,
) -> EndpointFixture {
    let address = if protocol == EndpointProtocol::Kcp {
        std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    } else {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    };
    let admission = stats.admission.clone();
    let next_connection_id = Arc::new(AtomicU64::new(1));
    let writers = Arc::new(Mutex::new(HashMap::new()));
    let (control_sender, control) = mpsc::sync_channel(8);
    let (data_sender, data) = mpsc::sync_channel(8);
    let (wake_sender, wake) = mpsc::sync_channel(1);
    let scene = SceneConfig {
        name: "audience-test".into(),
        scene_type: "Fixture".into(),
        inner_ip: "127.0.0.1".into(),
        bind_ip: None,
        outer_ip: None,
        outer_port: None,
        port: address.port(),
        protocol,
        audience,
        static_map_ids: None,
        accept_dynamic_maps: None,
        http: None,
        external_wire_codec: None,
    };
    let task = create_io_backend(network)
        .unwrap()
        .start_endpoint(EndpointContext {
            shutdown_timeout: Duration::from_millis(500),
            write_timeout: Duration::from_millis(500),
            scene_index: 0,
            scene,
            event_tx: ProcessEventSender {
                control_sender,
                data_sender,
                wake_sender,
                stats: stats.clone(),
            },
            writers: writers.clone(),
            next_connection_id: Arc::clone(&next_connection_id),
            stats,
        })
        .unwrap();
    EndpointFixture {
        task,
        address,
        writers,
        admission,
        next_connection_id,
        _control: control,
        _data: data,
        _wake: wake,
    }
}

#[cfg(all(target_os = "linux", feature = "io-uring"))]
#[tokio::test]
async fn io_uring_handshake_timeout_closes_socket_while_listener_remains_alive() {
    let fixture = endpoint_with_network(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        Arc::new(ProcessQueueStats::new(16)),
        &ProcessNetworkConfig {
            io_backend: crate::config::IoBackendKind::IoUring,
            ..ProcessNetworkConfig::default()
        },
    );
    let mut client = TcpStream::connect(fixture.address).await.unwrap();
    client.write_all(b"G").await.unwrap();
    wait_admission(&fixture.admission, 1, 1).await;
    let closed = timeout(Duration::from_secs(6), client.read(&mut [0u8])).await;
    wait_admission(&fixture.admission, 0, 0).await;
    assert!(fixture.writers.lock().unwrap().is_empty());
    assert!(
        matches!(closed, Ok(Ok(0)))
            || matches!(closed, Ok(Err(ref error)) if error.kind() == std::io::ErrorKind::ConnectionReset),
        "expired handshake returned its slots but retained the real socket: {closed:?}"
    );
    assert!(fixture._control.try_recv().is_err());
    assert!(fixture._data.try_recv().is_err());
    let mut recovered = preamble(&fixture, false).await;
    wait_registered(&fixture).await;
    let writer = fixture
        .writers
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    try_queue_connection_frame(&writer, Bytes::from_static(&[0, 1])).unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), recovered.read_u32())
            .await
            .unwrap()
            .unwrap(),
        2
    );
    let mut payload = [0; 2];
    timeout(Duration::from_secs(1), recovered.read_exact(&mut payload))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(payload, [0, 1]);
    fixture.task.request_stop();
    timeout(Duration::from_secs(1), fixture.task)
        .await
        .unwrap()
        .unwrap();
    wait_admission(&fixture.admission, 0, 0).await;
    assert!(fixture.writers.lock().unwrap().is_empty());
    assert_capacity_rejected(recovered).await;
    let _rebound = std::net::TcpListener::bind(fixture.address).unwrap();
}

#[tokio::test]
async fn connection_id_exhaustion_fails_before_publishing_an_invalid_host_event() {
    for protocol in [
        EndpointProtocol::Tcp,
        EndpointProtocol::Auto,
        EndpointProtocol::WebSocket,
    ] {
        verify_stream_connection_id_exhaustion(
            protocol,
            endpoint(EndpointAudience::Outer, protocol),
        )
        .await;
    }
}

/// 验证共享编号在各流握手前耗尽，不把最后合法连接误判为超宽。 / Checks exhaustion before each stream handshake without rejecting the final legal connection.
async fn verify_stream_connection_id_exhaustion(
    protocol: EndpointProtocol,
    mut fixture: EndpointFixture,
) {
    fixture
        .next_connection_id
        .store(u64::from(u32::MAX), Ordering::Relaxed);
    let first = if protocol == EndpointProtocol::WebSocket {
        let mut first = websocket_client(&fixture).await;
        first
            .write_all(&[0x82, 0x82, 1, 2, 3, 4, 1, 3])
            .await
            .unwrap();
        first
    } else {
        let mut first = preamble(&fixture, false).await;
        first.write_all(&[0, 1]).await.unwrap();
        first
    };
    let event = timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(event) = fixture._data.try_recv() {
                break event;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        matches!(&event, ProcessEvent::Frame { connection_id, .. } if *connection_id == u64::from(u32::MAX))
    );
    let stats = ProcessQueueStats::default();
    let mut batch = HostEventBatch::new();
    assert!(batch.try_push(event, &stats).unwrap().is_none());
    let mut rejected = TcpStream::connect(fixture.address).await.unwrap();
    // 新实现应在任何流握手前关闭；TCP/Auto 旧路径会接受这一合法外部帧。 / The new path closes before any stream handshake; the old TCP/Auto path accepts this valid external frame.
    let _ = rejected.write_all(&[0, 0, 0, 2, 0, 1]).await;
    timeout(Duration::from_secs(2), async {
        tokio::select! {
            outcome = &mut fixture.task => assert!(format!("{:#}", outcome.unwrap_err()).contains("connection id space exhausted")),
            event = async {
                loop {
                    if let Ok(event) = fixture._data.try_recv() { break event; }
                    tokio::task::yield_now().await;
                }
            } => panic!("endpoint published an event after exhausting uint32 ids: {event:?}"),
        }
    }).await.unwrap();
    assert_eq!(
        fixture.next_connection_id.load(Ordering::Relaxed),
        u64::from(u32::MAX) + 1
    );
    wait_admission(&fixture.admission, 0, 0).await;
    assert!(fixture.writers.lock().unwrap().is_empty());
    assert_capacity_rejected(rejected).await;
    assert_capacity_rejected(first).await;
}

#[cfg(all(target_os = "linux", feature = "io-uring"))]
#[tokio::test]
async fn io_uring_audiences_and_final_connection_id_keep_the_shared_contract() {
    let network = ProcessNetworkConfig {
        io_backend: crate::config::IoBackendKind::IoUring,
        ..ProcessNetworkConfig::default()
    };
    for (audience, internal) in [
        (EndpointAudience::Inner, false),
        (EndpointAudience::Outer, true),
    ] {
        let fixture = endpoint_with_network(
            audience,
            EndpointProtocol::Tcp,
            Arc::new(ProcessQueueStats::new(16)),
            &network,
        );
        let client = preamble(&fixture, internal).await;
        assert_rejected(client, &fixture).await;
        fixture.task.request_stop();
        timeout(Duration::from_secs(1), fixture.task)
            .await
            .unwrap()
            .unwrap();
        let _rebound = std::net::TcpListener::bind(fixture.address).unwrap();
    }
    let fixture = endpoint_with_network(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        Arc::new(ProcessQueueStats::new(16)),
        &network,
    );
    verify_stream_connection_id_exhaustion(EndpointProtocol::Tcp, fixture).await;
}

#[cfg(all(target_os = "linux", feature = "io-uring"))]
#[tokio::test]
async fn io_uring_shared_admission_recovers_and_stop_preserves_the_final_notice() {
    let network = ProcessNetworkConfig {
        io_backend: crate::config::IoBackendKind::IoUring,
        ..ProcessNetworkConfig::default()
    };
    let stats = Arc::new(ProcessQueueStats {
        admission: Arc::new(ConnectionAdmission::new(2, 1)),
        ..ProcessQueueStats::new(16)
    });
    let first = endpoint_with_network(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        stats.clone(),
        &network,
    );
    let second = endpoint_with_network(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        stats.clone(),
        &network,
    );
    let mut active = TcpStream::connect(first.address).await.unwrap();
    active.write_all(&[0]).await.unwrap();
    wait_admission(&stats.admission, 1, 1).await;
    assert_capacity_rejected(TcpStream::connect(second.address).await.unwrap()).await;
    active.write_all(&[0, 0, 2]).await.unwrap();
    wait_registered(&first).await;
    wait_admission(&stats.admission, 1, 0).await;
    let partial = TcpStream::connect(second.address).await.unwrap();
    wait_admission(&stats.admission, 2, 1).await;
    assert_capacity_rejected(TcpStream::connect(first.address).await.unwrap()).await;
    drop(partial);
    wait_admission(&stats.admission, 1, 0).await;
    let mut recovered = TcpStream::connect(second.address).await.unwrap();
    recovered.write_all(b"G").await.unwrap();
    wait_admission(&stats.admission, 2, 1).await;
    let writer = first
        .writers
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    try_queue_connection_frame(&writer, Bytes::from_static(&[0, 1])).unwrap();
    first.task.request_stop();
    second.task.request_stop();
    let mut received = Vec::new();
    timeout(Duration::from_secs(1), active.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, [0, 0, 0, 2, 0, 1]);
    assert_capacity_rejected(recovered).await;
    for task in [first.task, second.task] {
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }
    wait_admission(&stats.admission, 0, 0).await;
    assert!(first.writers.lock().unwrap().is_empty());
    assert!(second.writers.lock().unwrap().is_empty());
    assert_eq!(stats.outbound_buffers.snapshot().used_bytes, 0);
    for address in [first.address, second.address] {
        let _rebound = std::net::TcpListener::bind(address).unwrap();
    }
}

#[cfg(all(target_os = "linux", feature = "io-uring"))]
#[tokio::test]
async fn io_uring_writer_timeout_closes_socket_before_blocked_disconnect_can_finish() {
    let stats = Arc::new(ProcessQueueStats::new(16));
    let fixture = endpoint_with_network(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        stats.clone(),
        &ProcessNetworkConfig {
            io_backend: crate::config::IoBackendKind::IoUring,
            ..ProcessNetworkConfig::default()
        },
    );
    // 八条真实连接填满夹具控制通道，也验证回收连接不会遗弃 pending accept。 / Eight real disconnects fill the control lane and exercise accept retention across task reaping.
    for _ in 0..8 {
        let client = preamble(&fixture, false).await;
        wait_registered(&fixture).await;
        drop(client);
        wait_admission(&stats.admission, 0, 0).await;
    }
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(1024).unwrap();
    let mut client = socket.connect(fixture.address).await.unwrap();
    client.write_u32(2).await.unwrap();
    wait_registered(&fixture).await;
    let local = format!("0100007F:{:04X}", fixture.address.port());
    let remote = format!("0100007F:{:04X}", client.local_addr().unwrap().port());
    // 只检查本测试的四元组及非零 inode，不用全进程 FD 数，也不把 TIME_WAIT 当作活跃 Socket。 / Checks this socket tuple and live inode, not total FDs or TIME_WAIT.
    let socket_retained = || {
        std::fs::read_to_string("/proc/net/tcp")
            .unwrap()
            .lines()
            .skip(1)
            .any(|line| {
                let columns: Vec<_> = line.split_whitespace().collect();
                columns.len() > 9
                    && columns[1] == local
                    && columns[2] == remote
                    && columns[9] != "0"
            })
    };
    assert!(socket_retained());
    let writer = fixture
        .writers
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    let frame = Bytes::from(vec![0; crate::transport_backend::MAX_FRAME_LEN]);
    try_queue_connection_frame(&writer, frame.clone()).unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), client.read_u32())
            .await
            .unwrap()
            .unwrap(),
        frame.len() as u32
    );
    let mut admitted = 1;
    timeout(Duration::from_secs(2), async {
        while !writer.sender.is_closed() {
            match try_queue_connection_frame(&writer, frame.clone()) {
                Ok(()) => {
                    admitted += 1;
                    assert!(admitted <= 64);
                }
                Err(crate::transport_backend::ConnectionQueueError::ByteLimit) => {}
                Err(crate::transport_backend::ConnectionQueueError::Closed) => break,
                Err(error) => panic!("unexpected queue result: {error}"),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        while socket_retained() || stats.outbound_buffers.snapshot().used_bytes != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("writer timeout must close the actual socket while disconnect is blocked");
    assert!(admitted > 1);
    wait_admission(&stats.admission, 1, 0).await;
    assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(writer.queued_frames.load(Ordering::Relaxed), 0);
    assert!(matches!(
        fixture._control.try_recv(),
        Ok(ProcessEvent::Disconnect { .. })
    ));
    wait_admission(&stats.admission, 0, 0).await;
    fixture.task.request_stop();
    timeout(Duration::from_secs(1), fixture.task)
        .await
        .unwrap()
        .unwrap();
    let _rebound = std::net::TcpListener::bind(fixture.address).unwrap();
}

async fn wait_ingress(stats: &ProcessQueueStats, bytes: u64, rejected: u64) {
    timeout(Duration::from_secs(2), async {
        loop {
            let snapshot = stats.ingress_buffers.snapshot();
            if snapshot.used_bytes == bytes && snapshot.rejections == rejected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "unexpected ingress budget: {:?}",
            stats.ingress_buffers.snapshot()
        )
    });
}

#[tokio::test]
async fn ingress_byte_budget_is_shared_across_real_tcp_websocket_listeners_and_recovers() {
    let stats = Arc::new(ProcessQueueStats::with_network_limits(
        16,
        &ProcessNetworkConfig {
            max_ingress_buffered_bytes: 2,
            ..Default::default()
        },
    ));
    let tcp = endpoint_with_stats(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        stats.clone(),
    );
    let websocket = endpoint_with_stats(
        EndpointAudience::Outer,
        EndpointProtocol::WebSocket,
        stats.clone(),
    );
    let mut accepted = preamble(&tcp, false).await;
    accepted.write_all(&[0, 1]).await.unwrap();
    wait_ingress(&stats, 2, 0).await;
    let mut rejected = websocket_client(&websocket).await;
    // Masked payload [0, 1], valid at the decoder; rejected only by the shared byte pool.
    rejected
        .write_all(&[0x82, 0x82, 1, 2, 3, 4, 1, 3])
        .await
        .unwrap();
    wait_ingress(&stats, 2, 1).await;
    assert_capacity_rejected(rejected).await;
    assert!(matches!(
        websocket._control.try_recv().unwrap(),
        ProcessEvent::Disconnect { .. }
    ));
    assert!(websocket._data.try_recv().is_err());
    assert_eq!(tcp.writers.lock().unwrap().len(), 1);
    assert_eq!(stats.slow_client_disconnects.load(Ordering::Relaxed), 0);
    drop(tcp._data.try_recv().unwrap());
    wait_ingress(&stats, 0, 1).await;
    let mut recovered = websocket_client(&websocket).await;
    recovered
        .write_all(&[0x82, 0x82, 1, 2, 3, 4, 1, 3])
        .await
        .unwrap();
    wait_ingress(&stats, 2, 1).await;
    drop(websocket._data.try_recv().unwrap());
    drop((accepted, recovered));
    tcp.task.request_stop();
    websocket.task.request_stop();
    timeout(Duration::from_secs(2), tcp.task)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(2), websocket.task)
        .await
        .unwrap()
        .unwrap();
    wait_ingress(&stats, 0, 1).await;
    wait_admission(&stats.admission, 0, 0).await;
}

#[tokio::test]
async fn control_ingress_real_inner_tcp_rejects_full_quota_and_retains_disconnect_cleanup() {
    let stats = Arc::new(ProcessQueueStats {
        control_admission: super::control_ingress::ControlAdmission::with_capacity(2),
        ..ProcessQueueStats::default()
    });
    let fixture = endpoint_with_stats(
        EndpointAudience::Inner,
        EndpointProtocol::Tcp,
        Arc::clone(&stats),
    );
    let mut client = preamble(&fixture, true).await;
    // 只验证 Transport 的保留 Inner 范围与 rpcId，不冒充生成业务协议。 / Exercises transport-only reserved Inner codes and rpcId, not a generated business protocol.
    let mut request = [0, 0, 0xd0, 0x05, 1];
    request[..2].copy_from_slice(&crate::transport_backend::INNER_MSGCODE_START.to_be_bytes());
    for id in 1..=2 {
        request[4] = id;
        client.write_u32(5).await.unwrap();
        client.write_all(&request).await.unwrap();
    }
    wait_ingress(&stats, 10, 0).await;
    let mut batch = HostEventBatch::new();
    for _ in 0..2 {
        let event = fixture._control.try_recv().unwrap();
        stats.dequeue(event.kind(), event.ingress_class());
        assert!(batch.try_push(event, &stats).unwrap().is_none());
    }
    let payload = batch.into_payload(&stats);
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.control_admission.snapshot().reserved, 2);
    let mut published =
        super::control_ingress::PublishedControls::new(Arc::clone(&stats.control_admission));
    published.publish(payload.reservations);
    drop(payload.bytes);
    request[4] = 3;
    client.write_u32(5).await.unwrap();
    client.write_all(&request).await.unwrap();
    let response = timeout(Duration::from_secs(2), async {
        let length = client.read_u32().await.unwrap();
        let mut response = vec![0; length as usize];
        client.read_exact(&mut response).await.unwrap();
        response
    })
    .await
    .unwrap();
    assert_eq!(response, crate::transport::build_target_ingress_overload(3));
    assert_eq!(stats.control_admission.snapshot().rejections, 1);
    assert!(fixture._control.try_recv().is_err());
    published.release(1.0).unwrap();
    request[4] = 4;
    client.write_u32(5).await.unwrap();
    client.write_all(&request).await.unwrap();
    wait_ingress(&stats, 5, 0).await;
    let recovered = fixture._control.try_recv().unwrap();
    stats.dequeue(recovered.kind(), recovered.ingress_class());
    assert!(matches!(
        &recovered,
        ProcessEvent::Frame {
            connection_id: 1,
            ..
        }
    ));
    drop(client);
    timeout(Duration::from_secs(2), async {
        while stats.control_admission.snapshot().waits != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        stats.admission.snapshot().connections,
        1,
        "cleanup retains its original connection permit"
    );
    assert!(fixture.writers.lock().unwrap().is_empty());
    drop(recovered);
    wait_admission(&stats.admission, 0, 0).await;
    let disconnected = fixture._control.try_recv().unwrap();
    assert!(matches!(
        disconnected,
        ProcessEvent::Disconnect {
            connection_id: 1,
            ..
        }
    ));
    stats.dequeue(disconnected.kind(), disconnected.ingress_class());
    drop(disconnected);
    published.release(1.0).unwrap();
    assert_eq!(stats.control_admission.snapshot().reserved, 0);
    assert_eq!(stats.control_admission.snapshot().peak, 2);
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn ingress_full_inner_rpc_returns_wire_overload_and_same_connection_recovers() {
    let stats = Arc::new(ProcessQueueStats::with_network_limits(
        16,
        &ProcessNetworkConfig {
            max_ingress_buffered_bytes: 5,
            ..Default::default()
        },
    ));
    let fixture = endpoint_with_stats(
        EndpointAudience::Inner,
        EndpointProtocol::Tcp,
        stats.clone(),
    );
    let mut client = preamble(&fixture, true).await;
    // Transport-only fixture: use the reserved Inner range, not a client message code.
    let mut request = [0, 0, 0xd0, 0x05, 0x01];
    request[..2].copy_from_slice(&crate::transport_backend::INNER_MSGCODE_START.to_be_bytes());
    client.write_u32(request.len() as u32).await.unwrap();
    client.write_all(&request).await.unwrap();
    wait_ingress(&stats, 5, 0).await;
    client.write_u32(request.len() as u32).await.unwrap();
    client.write_all(&request).await.unwrap();
    let response = timeout(Duration::from_secs(2), async {
        let length = client.read_u32().await.unwrap();
        assert_eq!(length, 6);
        let mut response = vec![0; length as usize];
        client.read_exact(&mut response).await.unwrap();
        response
    })
    .await
    .unwrap();
    assert_eq!(response, crate::transport::build_target_ingress_overload(1));
    wait_ingress(&stats, 5, 1).await;
    drop(fixture._control.try_recv().unwrap());
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    client.write_u32(request.len() as u32).await.unwrap();
    client.write_all(&request).await.unwrap();
    wait_ingress(&stats, 5, 1).await;
    assert_eq!(fixture.writers.lock().unwrap().len(), 1);
    drop(fixture._control.try_recv().unwrap());
    drop(client);
    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
    wait_ingress(&stats, 0, 1).await;
    wait_admission(&stats.admission, 0, 0).await;
}

/// 只发准入前导，不向业务队列投递消息。 / Sends only the admission preamble, without business frames.
async fn preamble(fixture: &EndpointFixture, internal: bool) -> TcpStream {
    let mut client = TcpStream::connect(fixture.address).await.unwrap();
    if internal {
        let token = crate::transport::inner_token();
        client
            .write_u32(crate::transport::INNER_HANDSHAKE_MAGIC)
            .await
            .unwrap();
        client.write_u16(token.len() as u16).await.unwrap();
        client.write_all(token.as_bytes()).await.unwrap();
    } else {
        client.write_u32(2).await.unwrap();
    }
    client
}

/// 确认拒绝发生在 writer 登记和业务投递之前。 / Verifies rejection precedes writer registration and business delivery.
async fn assert_rejected(mut client: TcpStream, fixture: &EndpointFixture) {
    let result = timeout(Duration::from_millis(400), client.read(&mut [0u8])).await;
    assert!(
        matches!(result, Ok(Ok(0)))
            || matches!(result, Ok(Err(ref error)) if error.kind() == std::io::ErrorKind::ConnectionReset),
        "endpoint must close a disallowed connection: {result:?}"
    );
    assert!(fixture.writers.lock().unwrap().is_empty());
    assert!(fixture._data.try_recv().is_err());
    assert!(fixture._control.try_recv().is_err());
    wait_admission(&fixture.admission, 0, 0).await;
}

/// 在真实任务调度后检查资源回收，不把客户端 connect 成功当作服务端已接受。 / Observes real task scheduling rather than assuming client connect means server admission.
async fn wait_admission(admission: &ConnectionAdmission, connections: u64, handshakes: u64) {
    timeout(Duration::from_secs(1), async {
        loop {
            let snapshot = admission.snapshot();
            if snapshot.connections == connections && snapshot.handshakes == handshakes {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "admission did not settle at {connections}/{handshakes}: {:?}",
            admission.snapshot()
        )
    });
}

/// 过载关闭新 Socket，已有其他连接仍可登记与工作。 / Checks overload closes only the new socket while existing connections remain registered.
async fn assert_capacity_rejected(mut client: TcpStream) {
    let result = timeout(Duration::from_secs(1), client.read(&mut [0u8]))
        .await
        .unwrap();
    assert!(
        matches!(result, Ok(0))
            || matches!(result, Err(ref error) if error.kind() == std::io::ErrorKind::ConnectionReset),
        "capacity rejection must close socket: {result:?}"
    );
}

#[tokio::test]
async fn process_admission_is_shared_across_tcp_and_websocket_listeners_and_recovers() {
    let admission = Arc::new(ConnectionAdmission::new(2, 1));
    let tcp = endpoint_with_admission(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        admission.clone(),
    );
    let websocket = endpoint_with_admission(
        EndpointAudience::Outer,
        EndpointProtocol::WebSocket,
        admission.clone(),
    );
    let mut slow = TcpStream::connect(tcp.address).await.unwrap();
    wait_admission(&admission, 1, 1).await;
    assert_capacity_rejected(TcpStream::connect(websocket.address).await.unwrap()).await;
    wait_admission(&admission, 1, 1).await;
    assert_eq!(admission.snapshot().handshake_rejections, 1);
    assert_eq!(admission.snapshot().connection_rejections, 0);

    slow.write_u32(2).await.unwrap();
    wait_registered(&tcp).await;
    wait_admission(&admission, 1, 0).await;
    let web_client = websocket_client(&websocket).await;
    wait_admission(&admission, 2, 0).await;
    assert_capacity_rejected(TcpStream::connect(tcp.address).await.unwrap()).await;
    assert_eq!(admission.snapshot().connection_rejections, 1);
    assert_eq!(tcp.writers.lock().unwrap().len(), 1);
    assert_eq!(websocket.writers.lock().unwrap().len(), 1);

    drop(slow);
    wait_admission(&admission, 1, 0).await;
    let recovered = preamble(&tcp, false).await;
    wait_registered(&tcp).await;
    wait_admission(&admission, 2, 0).await;
    tcp.task.request_stop();
    timeout(Duration::from_secs(1), tcp.task)
        .await
        .unwrap()
        .unwrap();
    wait_admission(&admission, 1, 0).await;
    drop(websocket);
    wait_admission(&admission, 0, 0).await;
    drop((recovered, web_client));
}

#[tokio::test]
async fn inner_endpoints_reject_external_tcp_before_business_registration() {
    for protocol in [EndpointProtocol::Tcp, EndpointProtocol::Auto] {
        let fixture = endpoint(EndpointAudience::Inner, protocol);
        let client = preamble(&fixture, false).await;
        assert_rejected(client, &fixture).await;
    }
}

#[tokio::test]
async fn outer_endpoints_reject_authenticated_inner_tcp_before_business_registration() {
    for protocol in [EndpointProtocol::Tcp, EndpointProtocol::Auto] {
        let fixture = endpoint(EndpointAudience::Outer, protocol);
        let client = preamble(&fixture, true).await;
        assert_rejected(client, &fixture).await;
    }
}

#[tokio::test]
async fn inner_auto_endpoint_rejects_websocket_before_http_upgrade() {
    let fixture = endpoint(EndpointAudience::Inner, EndpointProtocol::Auto);
    let mut client = TcpStream::connect(fixture.address).await.unwrap();
    client.write_all(b"GET").await.unwrap();
    assert_rejected(client, &fixture).await;
}

#[tokio::test]
async fn allowed_audiences_keep_normal_connection_lifecycle() {
    for protocol in [EndpointProtocol::Tcp, EndpointProtocol::Auto] {
        for (audience, internal) in [
            (EndpointAudience::Mixed, false),
            (EndpointAudience::Mixed, true),
            (EndpointAudience::Inner, true),
            (EndpointAudience::Outer, false),
        ] {
            let fixture = endpoint(audience, protocol);
            let client = preamble(&fixture, internal).await;
            timeout(Duration::from_secs(1), async {
                while fixture.writers.lock().unwrap().is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            drop(client);
            timeout(Duration::from_secs(1), async {
                while !fixture.writers.lock().unwrap().is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
    }
}

/// 完成真实 HTTP Upgrade，保留原始 Socket 以控制未完成的数据帧。 / Completes HTTP Upgrade and keeps the raw socket for incomplete-frame tests.
async fn websocket_client(fixture: &EndpointFixture) -> TcpStream {
    let mut client = TcpStream::connect(fixture.address).await.unwrap();
    client.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").await.unwrap();
    let mut response = Vec::new();
    timeout(Duration::from_secs(1), async {
        while !response.ends_with(b"\r\n\r\n") {
            response.push(client.read_u8().await.unwrap());
        }
    })
    .await
    .unwrap();
    assert!(response.starts_with(b"HTTP/1.1 101"));
    client
}

/// 使用零 mask 的合法客户端帧，只测试传输大小而不构造业务协议。 / Uses a valid zero-mask client frame to test transport sizes without a business protocol.
async fn websocket_header(client: &mut TcpStream, opcode: u8, length: usize) {
    client.write_all(&[opcode, 0x80 | 127]).await.unwrap();
    client.write_u64(length as u64).await.unwrap();
    client.write_all(&[0; 4]).await.unwrap();
}

/// 等待解码器主动断开，并确保没有向业务层提交不完整消息。 / Awaits decoder rejection and verifies no incomplete message reaches business ingress.
async fn assert_websocket_rejected(mut client: TcpStream, fixture: &EndpointFixture) {
    let result = timeout(Duration::from_secs(1), client.read(&mut [0u8])).await;
    assert!(
        matches!(result, Ok(Ok(0)))
            || matches!(result, Ok(Err(ref error)) if error.kind() == std::io::ErrorKind::ConnectionReset),
        "oversized websocket must close before more payload: {result:?}"
    );
    assert!(fixture.writers.lock().unwrap().is_empty());
    assert!(fixture._data.try_recv().is_err());
}

#[tokio::test]
async fn websocket_rejects_oversized_frame_header_without_reading_payload() {
    for protocol in [EndpointProtocol::WebSocket, EndpointProtocol::Auto] {
        let fixture = endpoint(EndpointAudience::Outer, protocol);
        let mut client = websocket_client(&fixture).await;
        websocket_header(
            &mut client,
            0x82,
            crate::transport_backend::MAX_FRAME_LEN + 1,
        )
        .await;
        assert_websocket_rejected(client, &fixture).await;
    }
}

#[tokio::test]
async fn websocket_rejects_oversized_fragmented_message_before_final_fragment() {
    let fixture = endpoint(EndpointAudience::Outer, EndpointProtocol::WebSocket);
    let mut client = websocket_client(&fixture).await;
    let fragment = vec![0; crate::transport_backend::MAX_FRAME_LEN / 2 + 1];
    websocket_header(&mut client, 0x02, fragment.len()).await;
    client.write_all(&fragment).await.unwrap();
    websocket_header(&mut client, 0x00, fragment.len()).await;
    client.write_all(&fragment).await.unwrap();
    assert_websocket_rejected(client, &fixture).await;
}

#[tokio::test]
async fn websocket_accepts_fragmented_message_at_exact_size_limit() {
    let fixture = endpoint(EndpointAudience::Outer, EndpointProtocol::WebSocket);
    let mut client = websocket_client(&fixture).await;
    let fragment = vec![0; crate::transport_backend::MAX_FRAME_LEN / 2];
    websocket_header(&mut client, 0x02, fragment.len()).await;
    client.write_all(&fragment).await.unwrap();
    websocket_header(&mut client, 0x80, fragment.len()).await;
    client.write_all(&fragment).await.unwrap();
    let event = timeout(Duration::from_secs(1), async {
        loop {
            if let Ok(event) = fixture._data.try_recv() {
                break event;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        matches!(event, ProcessEvent::Frame { frame, .. } if frame.len() == crate::transport_backend::MAX_FRAME_LEN)
    );
    assert_eq!(fixture.writers.lock().unwrap().len(), 1);
}

/// 等待生产连接完成登记，避免把未启动任务当作取消成功。 / Waits for production registration so cancellation cannot pass without starting a connection.
async fn wait_registered(fixture: &EndpointFixture) {
    timeout(Duration::from_secs(1), async {
        while fixture.writers.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slow_tcp_reader_expires_actual_outbound_write_and_reclaims_registration() {
    let fixture = endpoint(EndpointAudience::Outer, EndpointProtocol::Tcp);
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(1024).unwrap();
    let mut client = socket.connect(fixture.address).await.unwrap();
    client.write_u32(2).await.unwrap();
    wait_registered(&fixture).await;
    let writer = fixture
        .writers
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    let frame = Bytes::from(vec![0; crate::transport_backend::MAX_FRAME_LEN]);
    try_queue_connection_frame(&writer, frame.clone()).unwrap();
    // 收到真实帧头证明写入已开始，再停止读取，直到窗口及本机发送缓存耗尽。
    // Receiving the real header proves writing started; stop reading until both TCP buffers fill.
    assert_eq!(
        timeout(Duration::from_secs(1), client.read_u32())
            .await
            .unwrap()
            .unwrap(),
        frame.len() as u32
    );
    let mut admitted = 1;
    timeout(Duration::from_secs(2), async {
        while !writer.sender.is_closed() {
            match try_queue_connection_frame(&writer, frame.clone()) {
                Ok(()) => {
                    admitted += 1;
                    assert!(
                        admitted <= 64,
                        "fixture must establish actual backpressure within 64 MiB"
                    );
                }
                Err(crate::transport_backend::ConnectionQueueError::ByteLimit) => {}
                Err(crate::transport_backend::ConnectionQueueError::Closed) => break,
                Err(error) => panic!("unexpected queue result: {error}"),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        while !fixture.writers.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("slow write must expire without endpoint shutdown");
    assert!(admitted > 1);
    assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(writer.queued_frames.load(Ordering::Relaxed), 0);
    assert!(matches!(
        fixture._control.try_recv(),
        Ok(ProcessEvent::Disconnect { .. })
    ));
}

#[tokio::test]
async fn endpoint_drop_reclaims_active_connections_and_releases_listener() {
    for protocol in [EndpointProtocol::Tcp, EndpointProtocol::WebSocket] {
        let fixture = endpoint(EndpointAudience::Outer, protocol);
        let mut client = if protocol == EndpointProtocol::Tcp {
            preamble(&fixture, false).await
        } else {
            websocket_client(&fixture).await
        };
        wait_registered(&fixture).await;
        let address = fixture.address;
        let writers = fixture.writers.clone();
        let admission = fixture.admission.clone();
        drop(fixture);
        // Drop仍须释放实际Socket；WebSocket可能在abort前写出Close或其前缀。
        // Drop must release the real socket; WebSocket may write Close or its prefix before abort.
        let mut terminal_bytes = Vec::new();
        let result = timeout(
            Duration::from_secs(1),
            (&mut client).take(3).read_to_end(&mut terminal_bytes),
        )
        .await
        .expect("endpoint drop retained the client socket");
        assert!(
            result.is_ok()
                || matches!(result, Err(ref error) if error.kind() == std::io::ErrorKind::ConnectionReset)
        );
        assert!(
            terminal_bytes.is_empty()
                || (protocol == EndpointProtocol::WebSocket
                    && matches!(terminal_bytes.as_slice(), [0x88] | [0x88, 0])),
            "endpoint drop emitted unexpected data: protocol={protocol:?}, bytes={terminal_bytes:?}"
        );
        assert!(writers.lock().unwrap().is_empty());
        wait_admission(&admission, 0, 0).await;
        let _rebound = std::net::TcpListener::bind(address).unwrap();
    }
}

#[tokio::test]
async fn endpoint_stop_cancels_incomplete_handshakes_and_releases_listener() {
    for protocol in [
        EndpointProtocol::Tcp,
        EndpointProtocol::Auto,
        EndpointProtocol::WebSocket,
    ] {
        let fixture = endpoint(EndpointAudience::Outer, protocol);
        let mut client = TcpStream::connect(fixture.address).await.unwrap();
        client.write_all(b"G").await.unwrap();
        wait_admission(&fixture.admission, 1, 1).await;
        fixture.task.request_stop();
        timeout(Duration::from_secs(1), fixture.task)
            .await
            .unwrap()
            .unwrap();
        let result = timeout(Duration::from_secs(1), client.read(&mut [0u8]))
            .await
            .unwrap();
        assert!(
            matches!(result, Ok(0))
                || matches!(result, Err(ref error) if error.kind() == std::io::ErrorKind::ConnectionReset)
        );
        assert!(fixture.writers.lock().unwrap().is_empty());
        wait_admission(&fixture.admission, 0, 0).await;
        let _rebound = std::net::TcpListener::bind(fixture.address).unwrap();
    }
}

#[tokio::test]
async fn endpoint_stop_drains_already_queued_tcp_notice_before_close() {
    let fixture = endpoint(EndpointAudience::Outer, EndpointProtocol::Tcp);
    let mut client = preamble(&fixture, false).await;
    wait_registered(&fixture).await;
    {
        let writers = fixture.writers.lock().unwrap();
        let writer = writers.values().next().unwrap();
        try_queue_connection_frame(writer, Bytes::from_static(&[0, 1])).unwrap();
    }
    fixture.task.request_stop();
    let mut received = Vec::new();
    timeout(Duration::from_secs(1), client.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, [0, 0, 0, 2, 0, 1]);
    timeout(Duration::from_secs(1), fixture.task)
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.writers.lock().unwrap().is_empty());
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn process_admission_counts_kcp_only_after_cookie_and_shares_tcp_capacity() {
    use tiangz_transport::kcp_wire::*;
    let admission = Arc::new(ConnectionAdmission::new(1, 1));
    let tcp = endpoint_with_admission(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        admission.clone(),
    );
    let kcp = endpoint_with_admission(
        EndpointAudience::Outer,
        EndpointProtocol::Kcp,
        admission.clone(),
    );
    let slow = TcpStream::connect(tcp.address).await.unwrap();
    wait_admission(&admission, 1, 1).await;
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(kcp.address).await.unwrap();
    let mut hello = [0; HELLO_BYTES];
    hello[0] = HELLO;
    hello[1] = PROTOCOL_VERSION;
    write_u32(&mut hello, 2, 77);
    write_u64(&mut hello, 6, 123);
    udp.send(&hello).await.unwrap();
    let mut connect = [0; CHALLENGE_BYTES];
    assert_eq!(
        timeout(Duration::from_secs(1), udp.recv(&mut connect))
            .await
            .unwrap()
            .unwrap(),
        CHALLENGE_BYTES
    );
    assert_eq!(connect[0], CHALLENGE);
    assert_eq!(admission.snapshot().handshake_rejections, 0);
    assert!(kcp.writers.lock().unwrap().is_empty());

    connect[0] = CONNECT;
    udp.send(&connect).await.unwrap();
    timeout(Duration::from_secs(1), async {
        while admission.snapshot().connection_rejections == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(kcp.writers.lock().unwrap().is_empty());
    drop(slow);
    wait_admission(&admission, 0, 0).await;
    let mut accepted = [0; ACCEPT_BYTES];
    for _ in 0..2 {
        // 同一已认证 CONNECT 的重传必须重用现有 Session，不再申请名额。
        // A retransmitted authenticated CONNECT must reuse its session without another slot.
        udp.send(&connect).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(1), udp.recv(&mut accepted))
                .await
                .unwrap()
                .unwrap(),
            ACCEPT_BYTES
        );
        assert_eq!(accepted[0], ACCEPT);
        wait_admission(&admission, 1, 0).await;
        assert_eq!(kcp.writers.lock().unwrap().len(), 1);
        assert_eq!(admission.snapshot().connection_rejections, 1);
    }
    assert_capacity_rejected(TcpStream::connect(tcp.address).await.unwrap()).await;
    assert_eq!(admission.snapshot().connection_rejections, 2);
    let mut close = [0; CLOSE_BYTES];
    close[0] = CLOSE;
    close[1] = PROTOCOL_VERSION;
    write_u32(&mut close, 2, 77);
    write_u32(&mut close, 6, read_u32(&accepted, 2).unwrap());
    udp.send(&close).await.unwrap();
    wait_admission(&admission, 0, 0).await;

    let _client = tiangz_transport::KcpClient::connect(kcp.address)
        .await
        .unwrap();
    wait_admission(&admission, 1, 0).await;
    kcp.task.request_stop();
    timeout(Duration::from_secs(1), kcp.task)
        .await
        .unwrap()
        .unwrap();
    wait_admission(&admission, 0, 0).await;
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn kcp_connection_id_exhaustion_releases_sessions_after_the_last_legal_echo() {
    use tiangz_transport::kcp_wire::*;
    let stats = Arc::new(ProcessQueueStats::new(16));
    let fixture = endpoint_with_stats(
        EndpointAudience::Outer,
        EndpointProtocol::Kcp,
        stats.clone(),
    );
    fixture
        .next_connection_id
        .store(u64::from(u32::MAX), Ordering::Relaxed);
    let mut first = timeout(
        Duration::from_secs(2),
        tiangz_transport::KcpClient::connect(fixture.address),
    )
    .await
    .unwrap()
    .unwrap();
    let (response, ()) = tokio::join!(first.request(&[0, 1], Duration::from_secs(2)), async {
        timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(event) = fixture._data.try_recv() {
                    let ProcessEvent::Frame {
                        connection_id,
                        frame,
                        ..
                    } = &event
                    else {
                        panic!("expected the last legal KCP frame")
                    };
                    assert_eq!(*connection_id, u64::from(u32::MAX));
                    let reply = frame.clone();
                    let id = *connection_id;
                    let mut batch = HostEventBatch::new();
                    assert!(batch.try_push(event, &stats).unwrap().is_none());
                    try_queue_connection_frame(
                        fixture.writers.lock().unwrap().get(&id).unwrap(),
                        reply,
                    )
                    .unwrap();
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    });
    assert_eq!(response.unwrap(), [0, 1]);
    wait_admission(&fixture.admission, 1, 0).await;
    let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    peer.connect(fixture.address).await.unwrap();
    let mut hello = [0; HELLO_BYTES];
    hello[0] = HELLO;
    hello[1] = PROTOCOL_VERSION;
    write_u32(&mut hello, 2, 77);
    write_u64(&mut hello, 6, 123);
    peer.send(&hello).await.unwrap();
    let mut connect = [0; CHALLENGE_BYTES];
    assert_eq!(
        timeout(Duration::from_secs(1), peer.recv(&mut connect))
            .await
            .unwrap()
            .unwrap(),
        CHALLENGE_BYTES
    );
    assert_eq!(connect[0], CHALLENGE);
    assert_eq!(
        fixture.next_connection_id.load(Ordering::Relaxed),
        u64::from(u32::MAX) + 1
    );
    connect[0] = CONNECT;
    peer.send(&connect).await.unwrap();
    let error = timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap_err();
    assert!(format!("{error:#}").contains("connection id space exhausted"));
    assert_eq!(
        fixture.next_connection_id.load(Ordering::Relaxed),
        u64::from(u32::MAX) + 1
    );
    wait_admission(&fixture.admission, 0, 0).await;
    assert!(fixture.writers.lock().unwrap().is_empty());
    assert!(fixture._data.try_recv().is_err());
    timeout(Duration::from_secs(1), async {
        while stats.kcp_buffers.snapshot().used_bytes != 0
            || stats.outbound_buffers.snapshot().used_bytes != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let rebound = tokio::net::UdpSocket::bind(fixture.address).await.unwrap();
    drop((first, peer, rebound));
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn ingress_byte_budget_closes_only_rejected_kcp_session_and_listener_recovers() {
    let stats = Arc::new(ProcessQueueStats::with_network_limits(
        16,
        &ProcessNetworkConfig {
            max_ingress_buffered_bytes: 2,
            ..Default::default()
        },
    ));
    let tcp = endpoint_with_stats(
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        stats.clone(),
    );
    let kcp = endpoint_with_stats(
        EndpointAudience::Outer,
        EndpointProtocol::Kcp,
        stats.clone(),
    );
    let mut held = preamble(&tcp, false).await;
    held.write_all(&[0, 1]).await.unwrap();
    wait_ingress(&stats, 2, 0).await;
    let mut rejected = tiangz_transport::KcpClient::connect(kcp.address)
        .await
        .unwrap();
    assert!(
        rejected
            .request(&[0, 1], Duration::from_millis(100))
            .await
            .is_err()
    );
    wait_ingress(&stats, 2, 1).await;
    wait_admission(&stats.admission, 1, 0).await;
    assert!(kcp.writers.lock().unwrap().is_empty());
    assert!(matches!(
        kcp._control.try_recv().unwrap(),
        ProcessEvent::Disconnect { .. }
    ));
    assert!(kcp._data.try_recv().is_err());
    assert_eq!(tcp.writers.lock().unwrap().len(), 1);
    drop(tcp._data.try_recv().unwrap());
    let mut recovered = tiangz_transport::KcpClient::connect(kcp.address)
        .await
        .unwrap();
    let (response, ()) = tokio::join!(recovered.request(&[0, 1], Duration::from_secs(1)), async {
        timeout(Duration::from_secs(1), async {
            loop {
                if let Ok(ProcessEvent::Frame {
                    connection_id,
                    frame,
                    ..
                }) = kcp._data.try_recv()
                {
                    // Last ingress owner follows the echoed Bytes until the forwarder releases it.
                    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 2);
                    let writers = kcp.writers.lock().unwrap();
                    try_queue_connection_frame(writers.get(&connection_id).unwrap(), frame)
                        .unwrap();
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    });
    assert_eq!(response.unwrap(), [0, 1]);
    recovered.close().await.unwrap();
    drop(held);
    tcp.task.request_stop();
    kcp.task.request_stop();
    timeout(Duration::from_secs(2), tcp.task)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(2), kcp.task)
        .await
        .unwrap()
        .unwrap();
    wait_ingress(&stats, 0, 1).await;
    wait_admission(&stats.admission, 0, 0).await;
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn kcp_cache_budget_rejects_creation_without_stopping_shared_listener() {
    let stats = Arc::new(ProcessQueueStats::with_network_limits(
        16,
        &ProcessNetworkConfig {
            max_kcp_buffered_bytes: 16 * 1024,
            ..Default::default()
        },
    ));
    let fixture = endpoint_with_stats(
        EndpointAudience::Outer,
        EndpointProtocol::Kcp,
        stats.clone(),
    );
    let occupied = stats.kcp_buffers.try_reserve(16 * 1024).unwrap();
    assert!(
        timeout(
            Duration::from_millis(100),
            tiangz_transport::KcpClient::connect(fixture.address)
        )
        .await
        .is_err()
    );
    assert!(stats.kcp_buffers.snapshot().rejections >= 1);
    assert!(fixture.writers.lock().unwrap().is_empty());
    wait_admission(&stats.admission, 0, 0).await;
    drop(occupied);
    let recovered = timeout(
        Duration::from_secs(1),
        tiangz_transport::KcpClient::connect(fixture.address),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fixture.writers.lock().unwrap().len(), 1);
    assert!(stats.kcp_buffers.snapshot().used_bytes > 0);
    recovered.close().await.unwrap();
    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
    wait_admission(&stats.admission, 0, 0).await;
    assert_eq!(stats.kcp_buffers.snapshot().used_bytes, 0);
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn kcp_unacknowledged_output_exhaustion_closes_only_its_session_and_releases_cache() {
    let stats = Arc::new(ProcessQueueStats::with_network_limits(
        16,
        &ProcessNetworkConfig {
            max_kcp_buffered_bytes: 16 * 1024,
            ..Default::default()
        },
    ));
    let fixture = endpoint_with_stats(
        EndpointAudience::Outer,
        EndpointProtocol::Kcp,
        stats.clone(),
    );
    let _nonreading = tiangz_transport::KcpClient::connect(fixture.address)
        .await
        .unwrap();
    let mut healthy = tiangz_transport::KcpClient::connect(fixture.address)
        .await
        .unwrap();
    {
        let writers = fixture.writers.lock().unwrap();
        let writer = writers.get(&1).unwrap();
        let mut payload = vec![7; 8192];
        payload[..2].copy_from_slice(&1_u16.to_be_bytes());
        for _ in 0..8 {
            try_queue_connection_frame(writer, Bytes::copy_from_slice(&payload)).unwrap();
        }
    }
    timeout(Duration::from_secs(2), async {
        while fixture.writers.lock().unwrap().contains_key(&1) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(stats.kcp_buffers.snapshot().rejections >= 1);
    assert!(fixture.writers.lock().unwrap().contains_key(&2));
    assert_eq!(stats.slow_client_disconnects.load(Ordering::Relaxed), 0);
    let (response, ()) = tokio::join!(healthy.request(&[0, 1], Duration::from_secs(1)), async {
        timeout(Duration::from_secs(1), async {
            loop {
                if let Ok(ProcessEvent::Frame {
                    connection_id,
                    frame,
                    ..
                }) = fixture._data.try_recv()
                {
                    assert_eq!(connection_id, 2);
                    let writers = fixture.writers.lock().unwrap();
                    try_queue_connection_frame(writers.get(&connection_id).unwrap(), frame)
                        .unwrap();
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    });
    assert_eq!(response.unwrap(), [0, 1]);
    healthy.close().await.unwrap();
    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stats.kcp_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.outbound_buffers.snapshot().used_bytes, 0);
    wait_admission(&stats.admission, 0, 0).await;
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn kcp_endpoint_stop_releases_udp_listener() {
    let fixture = endpoint(EndpointAudience::Outer, EndpointProtocol::Kcp);
    fixture.task.request_stop();
    timeout(Duration::from_secs(1), fixture.task)
        .await
        .unwrap()
        .unwrap();
    let _rebound = std::net::UdpSocket::bind(fixture.address).unwrap();
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn invalid_kcp_session_cannot_stop_listener_or_other_sessions() {
    use futures_util::FutureExt;
    let mut fixture = endpoint(EndpointAudience::Outer, EndpointProtocol::Kcp);
    let mut bad_client = tiangz_transport::KcpClient::connect(fixture.address)
        .await
        .unwrap();
    let mut good_client = tiangz_transport::KcpClient::connect(fixture.address)
        .await
        .unwrap();
    // 直接测试传输准入：外部 KCP 不得投递内部保留 msgcode。
    // Tests transport admission directly: outer KCP cannot deliver a reserved inner msgcode.
    let invalid = crate::transport_backend::INNER_MSGCODE_START.to_be_bytes();
    assert!(
        bad_client
            .request(&invalid, Duration::from_millis(50))
            .await
            .is_err()
    );
    assert!(
        (&mut fixture.task).now_or_never().is_none(),
        "one invalid KCP session stopped its endpoint"
    );
    assert_eq!(fixture.writers.lock().unwrap().len(), 1);
    let (response, ()) = tokio::join!(
        good_client.request(&[0, 1], Duration::from_secs(1)),
        async {
            timeout(Duration::from_secs(1), async {
                loop {
                    if let Ok(ProcessEvent::Frame {
                        connection_id,
                        frame,
                        ..
                    }) = fixture._data.try_recv()
                    {
                        let writers = fixture.writers.lock().unwrap();
                        try_queue_connection_frame(writers.get(&connection_id).unwrap(), frame)
                            .unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
    );
    assert_eq!(response.unwrap(), [0, 1]);
    fixture.task.request_stop();
    timeout(Duration::from_secs(1), fixture.task)
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.writers.lock().unwrap().is_empty());
}

/// 构造挂载指定 `ExternalWireCodecConfig`、可共享 `writers` 与 `stats` 的真实端点夹具。
/// Starts a real endpoint fixture bound to the given `ExternalWireCodecConfig`, sharing `writers` and `stats`.
#[allow(clippy::too_many_arguments)]
fn endpoint_with_codec(
    name: &str,
    audience: EndpointAudience,
    protocol: EndpointProtocol,
    codec: Option<crate::config::ExternalWireCodecConfig>,
    writers: ConnectionWriters,
    next_connection_id: Arc<AtomicU64>,
    stats: Arc<ProcessQueueStats>,
    write_timeout: Duration,
) -> EndpointFixture {
    let address = if protocol == EndpointProtocol::Kcp {
        std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    } else {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    };
    let admission = stats.admission.clone();
    let (control_sender, control) = mpsc::sync_channel(32);
    let (data_sender, data) = mpsc::sync_channel(32);
    let (wake_sender, wake) = mpsc::sync_channel(1);
    let scene = SceneConfig {
        name: name.into(),
        scene_type: "Gate".into(),
        inner_ip: "127.0.0.1".into(),
        bind_ip: None,
        outer_ip: None,
        outer_port: None,
        port: address.port(),
        protocol,
        audience,
        static_map_ids: None,
        accept_dynamic_maps: None,
        http: None,
        external_wire_codec: codec,
    };
    let task = create_io_backend(&ProcessNetworkConfig::default())
        .unwrap()
        .start_endpoint(EndpointContext {
            shutdown_timeout: Duration::from_millis(500),
            write_timeout,
            scene_index: 0,
            scene,
            event_tx: ProcessEventSender {
                control_sender,
                data_sender,
                wake_sender,
                stats: stats.clone(),
            },
            writers: writers.clone(),
            next_connection_id: Arc::clone(&next_connection_id),
            stats,
        })
        .unwrap();
    EndpointFixture {
        task,
        address,
        writers,
        admission,
        next_connection_id,
        _control: control,
        _data: data,
        _wake: wake,
    }
}

async fn recv_data_frame(fixture: &EndpointFixture) -> (u64, bool, Bytes) {
    timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ProcessEvent::Frame {
                connection_id,
                internal,
                frame,
                ..
            }) = fixture._data.try_recv()
            {
                return (connection_id, internal, frame);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("timed out waiting for ProcessEvent::Frame")
}

async fn recv_control_frame(fixture: &EndpointFixture) -> (u64, bool, Bytes) {
    timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(ProcessEvent::Frame {
                connection_id,
                internal,
                frame,
                ..
            }) = fixture._control.try_recv()
            {
                return (connection_id, internal, frame);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("timed out waiting for control ProcessEvent::Frame")
}

async fn read_length_prefixed_frame(stream: &mut TcpStream) -> Vec<u8> {
    let len = timeout(Duration::from_secs(2), stream.read_u32())
        .await
        .expect("timed out reading frame length")
        .unwrap() as usize;
    let mut frame = vec![0_u8; len];
    timeout(Duration::from_secs(2), stream.read_exact(&mut frame))
        .await
        .expect("timed out reading frame body")
        .unwrap();
    frame
}

async fn write_length_prefixed_frame(stream: &mut TcpStream, frame: &[u8]) {
    let mut packet = Vec::with_capacity(4 + frame.len());
    packet.extend_from_slice(&(frame.len() as u32).to_be_bytes());
    packet.extend_from_slice(frame);
    stream.write_all(&packet).await.unwrap();
}

async fn read_custom_tcp_frame_v1(stream: &mut TcpStream) -> Vec<u8> {
    let mut header = [0_u8; tiangz_transport::external_wire_codec::CUSTOM_TCP_FRAME_HEADER_LEN];
    timeout(Duration::from_secs(2), stream.read_exact(&mut header))
        .await
        .expect("timed out reading custom TCP header")
        .unwrap();
    assert_eq!(
        &header[..4],
        tiangz_transport::external_wire_codec::CUSTOM_TCP_FRAME_MAGIC
    );
    let body_len = u32::from_le_bytes(header[6..10].try_into().unwrap()) as usize;
    let mut full = Vec::with_capacity(header.len() + body_len);
    full.extend_from_slice(&header);
    full.resize(header.len() + body_len, 0);
    timeout(
        Duration::from_secs(2),
        stream.read_exact(&mut full[header.len()..]),
    )
    .await
    .expect("timed out reading custom TCP body")
    .unwrap();
    full
}

#[tokio::test]
async fn custom_tcp_incremental_framer_handles_byte_fragments_sticky_rpc_push_error_and_faults() {
    use tiangz_transport::external_wire_codec::{
        CUSTOM_TCP_FRAME_V1_CODEC_ID, ExternalWireCodecConfig, decode_custom_tcp_frame_v1_client,
        decode_standard_tiangz_frame, encode_custom_tcp_frame_v1_client,
        encode_standard_tiangz_frame,
    };

    let stats = Arc::new(ProcessQueueStats::new(32));
    let writers: ConnectionWriters = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    let codec_cfg = ExternalWireCodecConfig {
        codec_id: CUSTOM_TCP_FRAME_V1_CODEC_ID.into(),
        version: 1,
        max_wire_frame_bytes: Some(256),
        max_decoded_bytes: Some(256),
        max_expansion_ratio: Some(4),
        max_pending_rpcs: Some(8),
        pending_rpc_timeout_ms: Some(2_000),
        max_partial_frame_bytes: Some(256),
        partial_frame_timeout_ms: Some(80),
        max_parse_steps: Some(64),
        allowed_msgcodes: None,
    };
    let fixture = endpoint_with_codec(
        "gate-custom-tcp",
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        Some(codec_cfg),
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(500),
    );
    let mut spills = OutboundSpills::new(Duration::from_millis(500));

    // 1. 兼容客户端逐字节发送第一条 RPC，再单包粘连发送第二条 RPC 与一条单向消息。
    let mut client = TcpStream::connect(fixture.address).await.unwrap();
    client.set_nodelay(true).unwrap();

    let rpc1_wire =
        encode_custom_tcp_frame_v1_client(10_001, Some(0x1000_0000_0001), b"\x0a\x04ping", false);
    let rpc2_wire =
        encode_custom_tcp_frame_v1_client(10_003, Some(0x1000_0000_0002), b"\x0a\x03err", false);
    let oneway_wire = encode_custom_tcp_frame_v1_client(10_010, None, b"oneway-body", false);

    for &byte in &rpc1_wire {
        client.write_all(&[byte]).await.unwrap();
        tokio::task::yield_now().await;
    }
    let mut sticky = Vec::new();
    sticky.extend_from_slice(&rpc2_wire);
    sticky.extend_from_slice(&oneway_wire);
    client.write_all(&sticky).await.unwrap();

    let (conn_id, internal1, std1) = recv_data_frame(&fixture).await;
    let (conn_id2, internal2, std2) = recv_data_frame(&fixture).await;
    let (conn_id3, internal3, std3) = recv_data_frame(&fixture).await;
    assert_eq!((conn_id, conn_id2, conn_id3), (1, 1, 1));
    assert!(!internal1 && !internal2 && !internal3);

    let (code1, Some(int_rpc1), body1) = decode_standard_tiangz_frame(&std1).unwrap() else {
        panic!("expected mapped internal rpcId for rpc1");
    };
    let (code2, Some(int_rpc2), body2) = decode_standard_tiangz_frame(&std2).unwrap() else {
        panic!("expected mapped internal rpcId for rpc2");
    };
    let (code3, rpc3, body3) = decode_standard_tiangz_frame(&std3).unwrap();
    assert_eq!(
        (code1, body1.as_slice()),
        (10_001, b"\x0a\x04ping".as_slice())
    );
    assert_eq!(
        (code2, body2.as_slice()),
        (10_003, b"\x0a\x03err".as_slice())
    );
    assert_eq!(
        (code3, rpc3, body3.as_slice()),
        (10_010, None, b"oneway-body".as_slice())
    );
    drop((std1, std2, std3));

    // 2. 通过生产 flush_outbound 回送：正常 RPC 回复、错误响应（含错误码字段 + 原 internal rpcId）以及主动推送。
    let reply1_std = encode_standard_tiangz_frame(10_002, Some(int_rpc1), b"\x0a\x04pong");
    let err_reply2_std =
        encode_standard_tiangz_frame(10_004, Some(int_rpc2), b"\x08\x05\x12\x06denied");
    let push_std = encode_standard_tiangz_frame(10_020, None, b"server-push");
    flush_outbound(
        vec![
            BinaryOutboundBatch {
                connection_ids: vec![conn_id],
                frame: Bytes::from(reply1_std),
            },
            BinaryOutboundBatch {
                connection_ids: vec![conn_id],
                frame: Bytes::from(err_reply2_std),
            },
            BinaryOutboundBatch {
                connection_ids: vec![conn_id],
                frame: Bytes::from(push_std),
            },
        ],
        &writers,
        &stats,
        &mut spills,
    )
    .unwrap();

    let got_reply1 = read_custom_tcp_frame_v1(&mut client).await;
    let got_err2 = read_custom_tcp_frame_v1(&mut client).await;
    let got_push = read_custom_tcp_frame_v1(&mut client).await;
    assert_eq!(
        decode_custom_tcp_frame_v1_client(&got_reply1).unwrap(),
        (10_002, Some(0x1000_0000_0001), b"\x0a\x04pong".to_vec())
    );
    assert_eq!(
        decode_custom_tcp_frame_v1_client(&got_err2).unwrap(),
        (
            10_004,
            Some(0x1000_0000_0002),
            b"\x08\x05\x12\x06denied".to_vec()
        )
    );
    assert_eq!(
        decode_custom_tcp_frame_v1_client(&got_push).unwrap(),
        (10_020, None, b"server-push".to_vec())
    );
    drop(client);

    // 3. 错误前导（如 Inner 魔数 ETSI）与慢速部分帧超时都必须断开并精确归还预算。
    let mut inner_intruder = TcpStream::connect(fixture.address).await.unwrap();
    inner_intruder.write_all(b"ETSI\x00\x04test").await.unwrap();
    let closed = timeout(Duration::from_secs(1), inner_intruder.read(&mut [0_u8; 8]))
        .await
        .unwrap();
    assert!(matches!(closed, Ok(0)) || closed.is_err());

    let mut slow_partial = TcpStream::connect(fixture.address).await.unwrap();
    let incomplete = encode_custom_tcp_frame_v1_client(10_001, None, b"never-finished", false);
    slow_partial.write_all(&incomplete[..8]).await.unwrap();
    let timed_out = timeout(Duration::from_secs(1), slow_partial.read(&mut [0_u8; 8]))
        .await
        .unwrap();
    assert!(matches!(timed_out, Ok(0)) || timed_out.is_err());

    // 4. 解码扩张炸弹必须断开并归零预算。
    let mut bomb_client = TcpStream::connect(fixture.address).await.unwrap();
    let bomb = encode_custom_tcp_frame_v1_client(10_001, None, &[0x00, 200, 0x00], true);
    bomb_client.write_all(&bomb).await.unwrap();
    let bomb_closed = timeout(Duration::from_secs(1), bomb_client.read(&mut [0_u8; 8]))
        .await
        .unwrap();
    assert!(matches!(bomb_closed, Ok(0)) || bomb_closed.is_err());

    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
    assert!(writers.lock().unwrap().is_empty());
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.outbound_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.admission.snapshot().connections, 0);
    assert_eq!(stats.admission.snapshot().handshakes, 0);
}

#[tokio::test]
async fn websocket_and_mixed_auto_external_codec_preserve_inner_isolation_and_full_roundtrip() {
    use futures_util::{SinkExt, StreamExt};
    use tiangz_transport::external_wire_codec::{
        EXTERNAL_ENVELOPE_V1_CODEC_ID, ExternalWireCodecConfig, decode_external_envelope_v1_client,
        decode_standard_tiangz_frame, encode_external_envelope_v1_client,
        encode_standard_tiangz_frame,
    };
    use tokio_tungstenite::tungstenite::Message;

    let stats = Arc::new(ProcessQueueStats::new(32));
    let writers: ConnectionWriters = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    let codec_cfg = ExternalWireCodecConfig {
        codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
        version: 1,
        max_wire_frame_bytes: Some(512),
        max_decoded_bytes: Some(512),
        max_expansion_ratio: Some(4),
        max_pending_rpcs: Some(8),
        pending_rpc_timeout_ms: Some(2_000),
        ..Default::default()
    };
    let fixture = endpoint_with_codec(
        "gate-mixed-auto-codec",
        EndpointAudience::Mixed,
        EndpointProtocol::Auto,
        Some(codec_cfg),
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(500),
    );
    let mut spills = OutboundSpills::new(Duration::from_millis(500));

    // 1. 外部 WebSocket 客户端通过 Auto 探测进入外网路径并完成请求/回复/主动推送。
    let (mut ws_client, _) = tokio_tungstenite::connect_async(format!("ws://{}", fixture.address))
        .await
        .unwrap();
    let ws_req =
        encode_external_envelope_v1_client(10_101, Some(0x2000_0000_0042), b"\x0a\x02ws", false);
    ws_client
        .send(Message::Binary(Bytes::from(ws_req)))
        .await
        .unwrap();
    let (ws_conn, ws_internal, ws_std) = recv_data_frame(&fixture).await;
    assert!(!ws_internal);
    let (ws_code, Some(ws_int_rpc), ws_body) = decode_standard_tiangz_frame(&ws_std).unwrap()
    else {
        panic!("expected internal rpcId for WS request");
    };
    assert_eq!(
        (ws_code, ws_body.as_slice()),
        (10_101, b"\x0a\x02ws".as_slice())
    );
    drop(ws_std);

    flush_outbound(
        vec![
            BinaryOutboundBatch {
                connection_ids: vec![ws_conn],
                frame: Bytes::from(encode_standard_tiangz_frame(
                    10_102,
                    Some(ws_int_rpc),
                    b"\x0a\x04wsok",
                )),
            },
            BinaryOutboundBatch {
                connection_ids: vec![ws_conn],
                frame: Bytes::from(encode_standard_tiangz_frame(10_109, None, b"ws-push")),
            },
        ],
        &writers,
        &stats,
        &mut spills,
    )
    .unwrap();
    let Message::Binary(ws_reply) = timeout(Duration::from_secs(2), ws_client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
    else {
        panic!("expected binary WS reply");
    };
    let Message::Binary(ws_push) = timeout(Duration::from_secs(2), ws_client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
    else {
        panic!("expected binary WS push");
    };
    assert_eq!(
        decode_external_envelope_v1_client(&ws_reply).unwrap(),
        (10_102, Some(0x2000_0000_0042), b"\x0a\x04wsok".to_vec())
    );
    assert_eq!(
        decode_external_envelope_v1_client(&ws_push).unwrap(),
        (10_109, None, b"ws-push".to_vec())
    );

    // 2. 同一 Mixed/Auto 端点上的 Inner TCP 连接始终走既有内部协议，绝不进入 ExternalWireCodec。
    let mut inner_client = TcpStream::connect(fixture.address).await.unwrap();
    inner_client.set_nodelay(true).unwrap();
    let inner_token_value = crate::transport::inner_token();
    let token = inner_token_value.as_bytes();
    let mut hello = Vec::new();
    hello.extend_from_slice(&crate::transport::INNER_HANDSHAKE_MAGIC.to_be_bytes());
    hello.extend_from_slice(&(token.len() as u16).to_be_bytes());
    hello.extend_from_slice(token);
    inner_client.write_all(&hello).await.unwrap();
    let inner_req = encode_standard_tiangz_frame(20_001, Some(99), b"\x0a\x05inner");
    write_length_prefixed_frame(&mut inner_client, &inner_req).await;

    let (inner_conn, is_inner, got_inner_std) = recv_control_frame(&fixture).await;
    assert!(is_inner);
    assert_eq!(got_inner_std.as_ref(), inner_req.as_slice());
    drop(got_inner_std);

    let inner_reply = encode_standard_tiangz_frame(20_002, Some(99), b"\x0a\x02ok");
    flush_outbound(
        vec![BinaryOutboundBatch {
            connection_ids: vec![inner_conn],
            frame: Bytes::from(inner_reply.clone()),
        }],
        &writers,
        &stats,
        &mut spills,
    )
    .unwrap();
    let got_inner_wire = read_length_prefixed_frame(&mut inner_client).await;
    assert_eq!(got_inner_wire, inner_reply);

    drop(ws_client);
    drop(inner_client);
    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
    assert!(writers.lock().unwrap().is_empty());
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.outbound_buffers.snapshot().used_bytes, 0);
}

#[tokio::test]
async fn mixed_codec_broadcast_shares_compatible_encodings_isolates_stateful_and_zeros_budget() {
    use futures_util::{SinkExt, StreamExt};
    use tiangz_transport::external_wire_codec::{
        CUSTOM_TCP_FRAME_V1_CODEC_ID, EXTERNAL_ENVELOPE_V1_CODEC_ID, ExternalWireCodecConfig,
        SESSION_STATEFUL_V1_CODEC_ID, decode_custom_tcp_frame_v1_client,
        decode_external_envelope_v1_client, decode_session_stateful_v1_client,
        encode_custom_tcp_frame_v1_client, encode_external_envelope_v1_client,
        encode_session_stateful_v1_client, encode_standard_tiangz_frame,
    };
    use tokio_tungstenite::tungstenite::Message;

    let stats = Arc::new(ProcessQueueStats::new(64));
    let writers: ConnectionWriters = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    let mut spills = OutboundSpills::new(Duration::from_millis(500));

    let ep_default = endpoint_with_codec(
        "gate-bcast-default",
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        None,
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(500),
    );
    let ep_ws_env = endpoint_with_codec(
        "gate-bcast-ws-env",
        EndpointAudience::Outer,
        EndpointProtocol::WebSocket,
        Some(ExternalWireCodecConfig {
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
            ..Default::default()
        }),
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(500),
    );
    let ep_custom_tcp = endpoint_with_codec(
        "gate-bcast-custom-tcp",
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        Some(ExternalWireCodecConfig {
            codec_id: CUSTOM_TCP_FRAME_V1_CODEC_ID.into(),
            ..Default::default()
        }),
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(500),
    );
    let ep_stateful = endpoint_with_codec(
        "gate-bcast-stateful",
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        Some(ExternalWireCodecConfig {
            codec_id: SESSION_STATEFUL_V1_CODEC_ID.into(),
            ..Default::default()
        }),
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(500),
    );

    // 建立 8 条真实连接（4 种 codec 各 2 条）并各发 1 条首帧完成注册。
    let mut def1 = TcpStream::connect(ep_default.address).await.unwrap();
    let mut def2 = TcpStream::connect(ep_default.address).await.unwrap();
    write_length_prefixed_frame(
        &mut def1,
        &encode_standard_tiangz_frame(10_001, None, b"d1"),
    )
    .await;
    write_length_prefixed_frame(
        &mut def2,
        &encode_standard_tiangz_frame(10_001, None, b"d2"),
    )
    .await;
    let (id_def1, _, _) = recv_data_frame(&ep_default).await;
    let (id_def2, _, _) = recv_data_frame(&ep_default).await;

    let (mut ws1, _) = tokio_tungstenite::connect_async(format!("ws://{}", ep_ws_env.address))
        .await
        .unwrap();
    let (mut ws2, _) = tokio_tungstenite::connect_async(format!("ws://{}", ep_ws_env.address))
        .await
        .unwrap();
    ws1.send(Message::Binary(Bytes::from(
        encode_external_envelope_v1_client(10_001, None, b"w1", false),
    )))
    .await
    .unwrap();
    ws2.send(Message::Binary(Bytes::from(
        encode_external_envelope_v1_client(10_001, None, b"w2", false),
    )))
    .await
    .unwrap();
    let (id_ws1, _, _) = recv_data_frame(&ep_ws_env).await;
    let (id_ws2, _, _) = recv_data_frame(&ep_ws_env).await;

    let mut ctcp1 = TcpStream::connect(ep_custom_tcp.address).await.unwrap();
    let mut ctcp2 = TcpStream::connect(ep_custom_tcp.address).await.unwrap();
    ctcp1
        .write_all(&encode_custom_tcp_frame_v1_client(
            10_001, None, b"c1", false,
        ))
        .await
        .unwrap();
    ctcp2
        .write_all(&encode_custom_tcp_frame_v1_client(
            10_001, None, b"c2", false,
        ))
        .await
        .unwrap();
    let (id_ctcp1, _, _) = recv_data_frame(&ep_custom_tcp).await;
    let (id_ctcp2, _, _) = recv_data_frame(&ep_custom_tcp).await;

    let mut st1 = TcpStream::connect(ep_stateful.address).await.unwrap();
    let mut st2 = TcpStream::connect(ep_stateful.address).await.unwrap();
    write_length_prefixed_frame(
        &mut st1,
        &encode_session_stateful_v1_client(11, 1, 10_001, None, b"s1"),
    )
    .await;
    write_length_prefixed_frame(
        &mut st2,
        &encode_session_stateful_v1_client(22, 1, 10_001, None, b"s2"),
    )
    .await;
    let (id_st1, _, _) = recv_data_frame(&ep_stateful).await;
    let (id_st2, _, _) = recv_data_frame(&ep_stateful).await;

    // 同一广播批次同时发送给 8 个混合 codec 连接。
    let broadcast_std = encode_standard_tiangz_frame(10_500, None, b"mixed-codec-world-sync");
    flush_outbound(
        vec![BinaryOutboundBatch {
            connection_ids: vec![
                id_def1, id_def2, id_ws1, id_ws2, id_ctcp1, id_ctcp2, id_st1, id_st2,
            ],
            frame: Bytes::from(broadcast_std.clone()),
        }],
        &writers,
        &stats,
        &mut spills,
    )
    .unwrap();

    // 核验缓存复用与不可共享编码计数：2 个可共享自定义 codec 组各 1 miss + 1 hit，2 个有状态连接独立编码 2 次。
    assert_eq!(
        stats
            .external_broadcast_cache_misses
            .load(Ordering::Relaxed),
        2
    );
    assert_eq!(
        stats.external_broadcast_cache_hits.load(Ordering::Relaxed),
        2
    );
    assert_eq!(
        stats
            .external_broadcast_non_shareable_encodes
            .load(Ordering::Relaxed),
        2
    );

    // 全部 8 条真实客户端精确收到各自协议的字节且零串帧。
    assert_eq!(read_length_prefixed_frame(&mut def1).await, broadcast_std);
    assert_eq!(read_length_prefixed_frame(&mut def2).await, broadcast_std);

    let Message::Binary(ws_b1) = timeout(Duration::from_secs(2), ws1.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
    else {
        panic!("expected binary ws1 broadcast");
    };
    let Message::Binary(ws_b2) = timeout(Duration::from_secs(2), ws2.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
    else {
        panic!("expected binary ws2 broadcast");
    };
    assert_eq!(ws_b1, ws_b2);
    assert_eq!(
        decode_external_envelope_v1_client(&ws_b1).unwrap(),
        (10_500, None, b"mixed-codec-world-sync".to_vec())
    );

    let ct_b1 = read_custom_tcp_frame_v1(&mut ctcp1).await;
    let ct_b2 = read_custom_tcp_frame_v1(&mut ctcp2).await;
    assert_eq!(ct_b1, ct_b2);
    assert_eq!(
        decode_custom_tcp_frame_v1_client(&ct_b1).unwrap(),
        (10_500, None, b"mixed-codec-world-sync".to_vec())
    );

    let st_b1 = read_length_prefixed_frame(&mut st1).await;
    let st_b2 = read_length_prefixed_frame(&mut st2).await;
    assert_ne!(
        st_b1, st_b2,
        "non-shareable stateful codec connections must produce distinct per-session wire bytes"
    );
    let dec1 = decode_session_stateful_v1_client(&st_b1).unwrap();
    let dec2 = decode_session_stateful_v1_client(&st_b2).unwrap();
    assert_ne!(dec1.session_tag, dec2.session_tag);
    assert_eq!((dec1.seq, dec2.seq), (1, 1));
    assert_eq!(
        (dec1.msgcode, dec1.ext_rpc_id, dec1.body.as_slice()),
        (10_500, None, b"mixed-codec-world-sync".as_slice())
    );
    assert_eq!(
        (dec2.msgcode, dec2.ext_rpc_id, dec2.body.as_slice()),
        (10_500, None, b"mixed-codec-world-sync".as_slice())
    );

    drop((def1, def2, ws1, ws2, ctcp1, ctcp2, st1, st2));
    for ep in [ep_default, ep_ws_env, ep_custom_tcp, ep_stateful] {
        ep.task.request_stop();
        timeout(Duration::from_secs(2), ep.task)
            .await
            .unwrap()
            .unwrap();
    }
    assert!(writers.lock().unwrap().is_empty());
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.outbound_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.admission.snapshot().connections, 0);
}

#[tokio::test]
async fn slow_custom_codec_connection_closes_and_returns_buffer_budget_to_zero() {
    use tiangz_transport::external_wire_codec::{
        CUSTOM_TCP_FRAME_V1_CODEC_ID, ExternalWireCodecConfig, encode_custom_tcp_frame_v1_client,
        encode_standard_tiangz_frame,
    };

    let network = ProcessNetworkConfig {
        max_outbound_buffered_bytes: 512 * 1024,
        ..ProcessNetworkConfig::default()
    };
    let stats = Arc::new(ProcessQueueStats::with_network_limits(32, &network));
    let writers: ConnectionWriters = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    let mut spills = OutboundSpills::new(Duration::from_millis(50));
    let fixture = endpoint_with_codec(
        "gate-slow-custom",
        EndpointAudience::Outer,
        EndpointProtocol::Tcp,
        Some(ExternalWireCodecConfig {
            codec_id: CUSTOM_TCP_FRAME_V1_CODEC_ID.into(),
            ..Default::default()
        }),
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(80),
    );

    // 客户端发送一条 RPC 建立关联后不再读取任何下行数据，模拟慢客户端背压退出。
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(1024).unwrap();
    let mut slow_client = socket.connect(fixture.address).await.unwrap();
    let req = encode_custom_tcp_frame_v1_client(10_001, Some(777), b"\x0a\x02hi", false);
    slow_client.write_all(&req).await.unwrap();
    let (conn_id, _, _) = recv_data_frame(&fixture).await;
    let codec_session = writers
        .lock()
        .unwrap()
        .get(&conn_id)
        .unwrap()
        .external_codec
        .clone()
        .unwrap();
    assert_eq!(codec_session.lock().unwrap().pending_rpc_count(), 1);

    let big_push = Bytes::from(encode_standard_tiangz_frame(10_200, None, &[0xAB; 60_000]));
    timeout(Duration::from_secs(3), async {
        while writers.lock().unwrap().contains_key(&conn_id) {
            flush_outbound(
                vec![BinaryOutboundBatch {
                    connection_ids: vec![conn_id],
                    frame: big_push.clone(),
                }],
                &writers,
                &stats,
                &mut spills,
            )
            .unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("slow custom codec connection must disconnect under outbound backpressure");

    // 慢连接已从 writer 移除，挂起 RPC 关联已清空，进程出站与入站预算精确归零。
    timeout(Duration::from_secs(2), async {
        while !writers.lock().unwrap().is_empty()
            || stats.outbound_buffers.snapshot().used_bytes > 0
            || stats.ingress_buffers.snapshot().used_bytes > 0
            || codec_session.lock().unwrap().pending_rpc_count() > 0
        {
            flush_outbound(Vec::new(), &writers, &stats, &mut spills).unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("slow custom codec connection must release all budgets");

    assert_eq!(codec_session.lock().unwrap().pending_rpc_count(), 0);
    assert_eq!(stats.outbound_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    drop(slow_client);
    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stats.admission.snapshot().connections, 0);
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn kcp_outer_endpoint_supports_external_envelope_codec_rpc_push_and_session_isolation() {
    use tiangz_transport::external_wire_codec::{
        EXTERNAL_ENVELOPE_V1_CODEC_ID, ExternalWireCodecConfig, decode_external_envelope_v1_client,
        decode_standard_tiangz_frame, encode_external_envelope_v1_client,
        encode_standard_tiangz_frame,
    };

    let stats = Arc::new(ProcessQueueStats::new(32));
    let writers: ConnectionWriters = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    let mut spills = OutboundSpills::new(Duration::from_millis(500));
    let fixture = endpoint_with_codec(
        "gate-kcp-custom",
        EndpointAudience::Outer,
        EndpointProtocol::Kcp,
        Some(ExternalWireCodecConfig {
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
            ..Default::default()
        }),
        Arc::clone(&writers),
        Arc::clone(&next_id),
        Arc::clone(&stats),
        Duration::from_millis(500),
    );

    let mut bad_client = tiangz_transport::KcpClient::connect(fixture.address)
        .await
        .unwrap();
    let mut good_client = tiangz_transport::KcpClient::connect(fixture.address)
        .await
        .unwrap();

    // 非法魔数的坏 KCP Session 被隔离断开，不得影响共享 KCP listener 或其他健康 Session。
    assert!(
        bad_client
            .request(b"BAD-MAGIC", Duration::from_millis(80))
            .await
            .is_err()
    );

    // 合法 KCP 客户端发送 external-envelope-v1 RPC（前两字节 b"XE"=0x5845=22597 位于内部段，
    // 同时验证 KCP 出站路径不会对已编码线字节误报 inner msgcode）。
    let kcp_req =
        encode_external_envelope_v1_client(10_301, Some(0x3000_0000_0007), b"\x0a\x03kcp", false);
    let (reply_wire, ()) = tokio::join!(
        good_client.request(&kcp_req, Duration::from_secs(2)),
        async {
            let (conn_id, is_internal, std_frame) = recv_data_frame(&fixture).await;
            assert!(!is_internal);
            let (code, Some(int_rpc), body) = decode_standard_tiangz_frame(&std_frame).unwrap()
            else {
                panic!("expected KCP mapped internal rpcId");
            };
            assert_eq!((code, body.as_slice()), (10_301, b"\x0a\x03kcp".as_slice()));
            flush_outbound(
                vec![BinaryOutboundBatch {
                    connection_ids: vec![conn_id],
                    frame: Bytes::from(encode_standard_tiangz_frame(
                        10_302,
                        Some(int_rpc),
                        b"\x0a\x05kcpok",
                    )),
                }],
                &writers,
                &stats,
                &mut spills,
            )
            .unwrap();
        }
    );
    let reply_wire = reply_wire.unwrap();
    assert_eq!(
        decode_external_envelope_v1_client(&reply_wire).unwrap(),
        (10_302, Some(0x3000_0000_0007), b"\x0a\x05kcpok".to_vec())
    );

    good_client.close().await.unwrap();
    fixture.task.request_stop();
    timeout(Duration::from_secs(2), fixture.task)
        .await
        .unwrap()
        .unwrap();
    assert!(writers.lock().unwrap().is_empty());
    assert_eq!(stats.ingress_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.outbound_buffers.snapshot().used_bytes, 0);
    assert_eq!(stats.kcp_buffers.snapshot().used_bytes, 0);
}
