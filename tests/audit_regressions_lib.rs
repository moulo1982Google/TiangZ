//! 针对 v0.7.12 两轮审计（R-P0-1、R-P0-2、R-P1-6、F-16）的库目标一对一回归测试。 / 1-to-1 library-target regression tests for the v0.7.12 two-round audit (R-P0-1, R-P0-2, R-P1-6, F-16).

use std::rc::Rc;

use tiangz_transport::navigation::{NavBuildConfig, NavigationAsset, bake_obj};

#[test]
fn r_p0_2_navmesh_ffi_rejects_corrupted_assets_and_bounds_corridor_queries() {
    for corrupted in [
        Vec::new(),
        vec![0_u8; 7],
        b"TZNM\x01\x00\x00\x00\xff\xff\xff\x7f".to_vec(),
    ] {
        let error = NavigationAsset::load(corrupted, None)
            .expect_err("corrupted NavMesh binary must fail cleanly across extern \"C\"");
        assert!(
            !error.to_string().is_empty(),
            "noexcept set_error must populate diagnostic message"
        );
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let obj_path = dir.path().join("arena.obj");
    std::fs::write(
        &obj_path,
        concat!(
            "v -16.0 0.0 -16.0\n",
            "v  16.0 0.0 -16.0\n",
            "v  16.0 0.0  16.0\n",
            "v -16.0 0.0  16.0\n",
            "f 1 3 2\n",
            "f 1 4 3\n",
        ),
    )
    .expect("write obj");

    let (bytes, seed) = bake_obj(&obj_path, NavBuildConfig::default()).expect("bake_obj");
    assert_eq!(seed.vertex_count, 4);
    assert_eq!(seed.triangle_count, 2);

    // 截断合法资产尾部字节，验证反序列化错误经 noexcept set_error 安全返回。
    // Truncate a valid baked asset to verify deserialization errors return safely through noexcept set_error.
    let truncated = bytes[..bytes.len() / 2].to_vec();
    assert!(NavigationAsset::load(truncated, None).is_err());

    let asset = Rc::new(NavigationAsset::load(bytes, None).expect("load valid asset"));
    let world = asset.create_world().expect("create query world");
    let start = [-10.0, 0.0, -10.0];
    let end = [10.0, 0.0, 10.0];
    let extents = [2.0, 4.0, 2.0];

    assert!(world.find_path(start, end, extents, 0).is_err());
    let single = world
        .find_path(start, end, extents, 1)
        .expect("max_points=1");
    assert_eq!(single.len(), 1);
    let large_cap = world
        .find_path(start, end, extents, 512)
        .expect("max_points > 256 stack corridor cap must clamp safely");
    assert!(large_cap.len() >= 2);
}

#[cfg(feature = "kcp")]
mod kcp_audit_regressions {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tiangz_transport::KcpClient;
    use tiangz_transport::buffer_budget::BufferBudget;
    use tiangz_transport::kcp::{KcpConfig, KcpProfile, KcpSession};
    use tiangz_transport::kcp_wire::{
        ACCEPT, ACCEPT_BYTES, CHALLENGE, CHALLENGE_BYTES, CLOSE, CONNECT, DATA, DATA_HEADER_BYTES,
        HELLO, HELLO_BYTES, PROTOCOL_VERSION, read_u32, read_u64, write_u32, write_u64,
    };
    use tokio::net::UdpSocket;

    #[test]
    fn r_p0_1_kcp_session_nonnull_output_queue_ownership_and_drop_order() {
        let budget = BufferBudget::new(128 * 1024);

        // 预算不足导致创建失败时，不得泄漏 OutputQueue 或污染共享额度。
        // Creation failure under a tiny budget must neither leak OutputQueue nor retain budget bytes.
        let tiny_budget = BufferBudget::new(64);
        assert!(
            KcpSession::new_with_budget(
                7,
                KcpConfig::for_profile(KcpProfile::Outer),
                tiny_budget.clone(),
            )
            .is_err()
        );
        assert_eq!(tiny_budget.snapshot().used_bytes, 0);

        let client = KcpSession::new_with_budget(
            42,
            KcpConfig::for_profile(KcpProfile::Outer),
            budget.clone(),
        )
        .expect("client session");
        let mut server = KcpSession::new_with_budget(
            42,
            KcpConfig::for_profile(KcpProfile::Outer),
            budget.clone(),
        )
        .expect("server session");

        // 跨线程移动 KcpSession 后触发 C 侧 kcp_output 回调并完成双端收发。
        // Move KcpSession across threads, trigger C's kcp_output callback, and complete a peer roundtrip.
        let mut client = std::thread::spawn(move || {
            let mut moved = client;
            moved.send(b"r-p0-1-payload").expect("send");
            moved.update(10).expect("update");
            moved
        })
        .join()
        .expect("join thread");

        while let Some(datagram) = client.take_output() {
            server.input(&datagram).expect("server input");
        }
        server.update(10).expect("server update");
        assert_eq!(
            server.receive().expect("server receive").as_deref(),
            Some(b"r-p0-1-payload".as_slice())
        );

        drop(client);
        drop(server);
        assert_eq!(budget.snapshot().used_bytes, 0);
    }

    #[tokio::test]
    async fn r_p1_6_kcp_client_rejects_overflowing_timeout_before_sending_or_mutating_session() {
        let server_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.expect("bind udp"));
        let server_addr = server_socket.local_addr().expect("local_addr");
        let data_packets_seen = Arc::new(AtomicUsize::new(0));
        let data_counter = Arc::clone(&data_packets_seen);
        let responder_socket = Arc::clone(&server_socket);

        let server_task = tokio::spawn(async move {
            let mut buf = [0_u8; 2048];
            let server_conn: u32 = 9001;
            let mut session: Option<KcpSession> = None;
            let mut client_conn: u32 = 0;
            let mut now_ms: u32 = 0;

            loop {
                let (len, peer) = responder_socket.recv_from(&mut buf).await.expect("recv");
                if len == HELLO_BYTES && buf[0] == HELLO && buf[1] == PROTOCOL_VERSION {
                    let c_conn = read_u32(&buf, 2).expect("client conn");
                    let nonce = read_u64(&buf, 6).expect("nonce");
                    let mut challenge = [0_u8; CHALLENGE_BYTES];
                    challenge[0] = CHALLENGE;
                    challenge[1] = PROTOCOL_VERSION;
                    write_u32(&mut challenge, 2, c_conn);
                    write_u64(&mut challenge, 6, nonce);
                    write_u64(&mut challenge, 14, 0xAA55_AA55_1234_5678);
                    write_u32(&mut challenge, 22, 1);
                    responder_socket
                        .send_to(&challenge, peer)
                        .await
                        .expect("send challenge");
                } else if len == CHALLENGE_BYTES && buf[0] == CONNECT && buf[1] == PROTOCOL_VERSION
                {
                    client_conn = read_u32(&buf, 2).expect("client conn");
                    session = Some(
                        KcpSession::new(server_conn, KcpConfig::for_profile(KcpProfile::Outer))
                            .expect("server kcp"),
                    );
                    let mut accept = [0_u8; ACCEPT_BYTES];
                    accept[0] = ACCEPT;
                    accept[1] = PROTOCOL_VERSION;
                    write_u32(&mut accept, 2, server_conn);
                    write_u32(&mut accept, 6, client_conn);
                    responder_socket
                        .send_to(&accept, peer)
                        .await
                        .expect("send accept");
                } else if len >= DATA_HEADER_BYTES && buf[0] == DATA && buf[1] == PROTOCOL_VERSION {
                    data_counter.fetch_add(1, Ordering::SeqCst);
                    if let Some(kcp) = session.as_mut() {
                        kcp.input(&buf[DATA_HEADER_BYTES..len])
                            .expect("server kcp input");
                        now_ms += 20;
                        kcp.update(now_ms).expect("server kcp update");
                        while let Some(msg) = kcp.receive().expect("server recv") {
                            kcp.send(&msg).expect("echo send");
                        }
                        now_ms += 20;
                        kcp.update(now_ms).expect("server flush update");
                        while let Some(out) = kcp.take_output() {
                            let mut wire = Vec::with_capacity(DATA_HEADER_BYTES + out.len());
                            wire.resize(DATA_HEADER_BYTES, 0);
                            wire[0] = DATA;
                            wire[1] = PROTOCOL_VERSION;
                            write_u32(&mut wire, 2, server_conn);
                            write_u32(&mut wire, 6, client_conn);
                            wire.extend_from_slice(&out);
                            responder_socket
                                .send_to(&wire, peer)
                                .await
                                .expect("echo udp");
                        }
                    }
                } else if len >= 2 && buf[0] == CLOSE {
                    return true;
                }
            }
        });

        let mut client = KcpClient::connect(server_addr).await.expect("connect kcp");

        // Duration::MAX 在 KcpClient::request 进入 self.kcp.send 前即被 checked_add 拒绝，
        // 故会话发送队列与序号不被污染，随后发出的正常 echo 请求无任何脏帧串扰。
        // Duration::MAX fails checked_add before KcpClient::request calls self.kcp.send, leaving
        // session send queues untouched so the subsequent echo completes without dirty segments.
        let overflow_err = client
            .request(b"must-not-be-enqueued", Duration::MAX)
            .await
            .expect_err("Duration::MAX must fail");
        assert!(
            overflow_err.to_string().contains("timeout overflow"),
            "unexpected error: {overflow_err}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            data_packets_seen.load(Ordering::SeqCst),
            0,
            "overflowing request must not enqueue or transmit any DATA packet"
        );

        // 紧随其后的正常请求必须只收到其自身回复，证明会话未被脏帧污染。
        // A subsequent valid request must receive its own echoed payload cleanly, proving session state stayed clean.
        let reply = client
            .request(b"clean-echo", Duration::from_secs(2))
            .await
            .expect("valid request");
        assert_eq!(reply, b"clean-echo");
        assert!(data_packets_seen.load(Ordering::SeqCst) >= 1);

        client.close().await.expect("close client");
        let saw_close = tokio::time::timeout(Duration::from_secs(2), server_task)
            .await
            .expect("KCP loopback responder timed out waiting for CLOSE exit")
            .expect("KCP loopback responder panicked");
        assert!(
            saw_close,
            "KCP loopback responder must exit cleanly on CLOSE packet"
        );
    }

    #[test]
    fn f_16_kcp_wire_public_option_helpers_reject_short_slices_and_overflow_offsets() {
        for short_len in 0..4 {
            let buf = vec![0xAB_u8; short_len];
            assert_eq!(read_u32(&buf, 0), None);
        }
        for short_len in 0..8 {
            let buf = vec![0xCD_u8; short_len];
            assert_eq!(read_u64(&buf, 0), None);
        }

        let mut buf = [0_u8; 12];
        write_u32(&mut buf, 0, 0xCAFE_BABE);
        write_u64(&mut buf, 4, 0x0102_0304_0506_0708);
        assert_eq!(read_u32(&buf, 0), Some(0xCAFE_BABE));
        assert_eq!(read_u64(&buf, 4), Some(0x0102_0304_0506_0708));
        assert_eq!(read_u32(&buf, 9), None);
        assert_eq!(read_u64(&buf, 5), None);
        assert_eq!(read_u32(&buf, usize::MAX), None);
        assert_eq!(read_u64(&buf, usize::MAX - 3), None);
    }

    #[test]
    fn wave5b_kcp_message_boundary_roundtrips_external_wire_codec_and_zeros_budget() {
        use tiangz_transport::external_wire_codec::{
            EXTERNAL_ENVELOPE_V1_CODEC_ID, ExternalEndpointAudience, ExternalTransportKind,
            ExternalWireCodecConfig, OutboundEncodeResult, decode_external_envelope_v1_client,
            decode_standard_tiangz_frame, encode_external_envelope_v1_client,
            encode_standard_tiangz_frame, resolve_external_wire_codec,
        };

        let kcp_budget = BufferBudget::new(128 * 1024);
        let codec_budget = BufferBudget::new(64 * 1024);
        let resolved = resolve_external_wire_codec(
            Some(&ExternalWireCodecConfig {
                codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
                version: 1,
                max_expansion_ratio: Some(4),
                ..Default::default()
            }),
            ExternalTransportKind::Kcp,
            ExternalEndpointAudience::Outer,
        )
        .expect("resolve KCP external codec");
        let mut session = resolved.create_session(101);

        let mut client = KcpSession::new_with_budget(
            88,
            KcpConfig::for_profile(KcpProfile::Outer),
            kcp_budget.clone(),
        )
        .expect("client kcp");
        let mut server = KcpSession::new_with_budget(
            88,
            KcpConfig::for_profile(KcpProfile::Outer),
            kcp_budget.clone(),
        )
        .expect("server kcp");

        // 连续发送两条独立 KCP 可靠消息（1 条 RPC + 1 条大载荷推送跨 MTU 分片），核验 KCP 消息边界保持。
        let msg1 = encode_external_envelope_v1_client(
            10_401,
            Some(0xDEAD_BEEF_0001),
            b"\x0a\x04body",
            false,
        );
        let large_push = vec![0x5A_u8; 2048];
        let msg2 = encode_external_envelope_v1_client(10_402, None, &large_push, false);
        client.send(&msg1).expect("send msg1");
        client.send(&msg2).expect("send msg2");

        let mut clock = 10_u32;
        let mut received = Vec::new();
        for _ in 0..40 {
            client.update(clock).expect("client update");
            while let Some(dgram) = client.take_output() {
                server.input(&dgram).expect("server input");
            }
            server.update(clock).expect("server update");
            while let Some(dgram) = server.take_output() {
                client.input(&dgram).expect("client input");
            }
            while let Some(frame) = server.receive().expect("server receive") {
                received.push(frame);
            }
            if received.len() == 2 {
                break;
            }
            clock += 10;
        }
        assert_eq!(received.len(), 2, "KCP must preserve two distinct messages");

        let std1 = session
            .decode_inbound(&received[0], &codec_budget)
            .expect("decode KCP msg1");
        let std2 = session
            .decode_inbound(&received[1], &codec_budget)
            .expect("decode KCP msg2");
        let (code1, Some(int_rpc1), body1) = decode_standard_tiangz_frame(&std1).unwrap() else {
            panic!("expected internal rpc id");
        };
        let (code2, rpc2, body2) = decode_standard_tiangz_frame(&std2).unwrap();
        assert_eq!(
            (code1, body1.as_slice()),
            (10_401, b"\x0a\x04body".as_slice())
        );
        assert_eq!((code2, rpc2, body2), (10_402, None, large_push));

        let OutboundEncodeResult::Frame(reply_wire) = session
            .encode_outbound(
                &encode_standard_tiangz_frame(10_403, Some(int_rpc1), b"\x0a\x02ok"),
                &codec_budget,
            )
            .expect("encode KCP reply")
        else {
            panic!("expected encoded KCP reply");
        };
        assert_eq!(
            decode_external_envelope_v1_client(&reply_wire).unwrap(),
            (10_403, Some(0xDEAD_BEEF_0001), b"\x0a\x02ok".to_vec())
        );
        assert_eq!(session.pending_rpc_count(), 0);
        drop((client, server, session));
        assert_eq!(codec_budget.snapshot().used_bytes, 0);
        assert_eq!(kcp_budget.snapshot().used_bytes, 0);
    }
}
