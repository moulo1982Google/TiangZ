//! 托管带认证的外网 KCP Session，同时保持统一进程事件契约。 / Hosts authenticated outer KCP sessions while preserving the common process event contract.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::admission::{ConnectionPermit, allocate_connection_id};
use super::lifecycle::{
    ConnectionRegistration, OwnedTask, drain_writer, next_write_batch, stopped,
};
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use tiangz_transport::external_wire_codec::{ExternalWireCodecSession, ResolvedExternalWireCodec};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use super::{
    CONNECTION_OUTBOUND_FRAME_CAPACITY, ConnectionKind, ConnectionWriteBatch, ConnectionWriter,
    EndpointContext, EndpointTask, MAX_FRAME_LEN, validate_frame_access,
};
use crate::process::ProcessEvent;
use tiangz_transport::kcp::{KcpConfig, KcpProfile, KcpSession};
use tiangz_transport::kcp_wire::{
    ACCEPT, ACCEPT_BYTES, CHALLENGE, CHALLENGE_BYTES, CLOSE, CLOSE_BYTES, CONNECT, DATA,
    DATA_HEADER_BYTES, HELLO, HELLO_BYTES, PROTOCOL_VERSION, read_u32, read_u64, write_u32,
    write_u64,
};

const COOKIE_BUCKET_SECONDS: u64 = 10;
const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const SESSION_CAPACITY: usize = 65_536;
const OUTBOUND_CAPACITY: usize = 8_192;

struct KcpServerSession {
    _admission: ConnectionPermit,
    connection_id: u64,
    local_conn: u32,
    remote_conn: u32,
    peer: SocketAddr,
    kcp: KcpSession,
    last_activity: Instant,
    shutdown_tx: watch::Sender<bool>,
    _registration: ConnectionRegistration,
    forwarder: Option<OwnedTask<Result<()>>>,
    external_codec: Option<Arc<Mutex<ExternalWireCodecSession>>>,
}

enum OutboundEvent {
    Frame {
        local_conn: u32,
        frame: Bytes,
        reservation: Option<Arc<super::QueueReservation>>,
    },
    Closed {
        local_conn: u32,
    },
}

/// KCP 只承载外部 Session，绑定后将 listener 所有权交给 Process。 / Restricts KCP to outer sessions and hands listener ownership to the process.
pub(crate) fn start_kcp_endpoint(context: EndpointContext) -> Result<EndpointTask> {
    if context.scene.audience != crate::config::EndpointAudience::Outer {
        bail!("KCP endpoints only support outer audience");
    }
    let resolved_codec = context.scene.resolved_external_wire_codec()?;
    let bind_addr = format!("{}:{}", context.scene.bind_ip(), context.scene.port);
    let socket = std::net::UdpSocket::bind(&bind_addr).with_context(|| {
        format!(
            "scene {} failed to bind UDP {bind_addr}",
            context.scene.name
        )
    })?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket)?;
    tracing::info!(target: "tiangz::transport",
        "scene {} ({}) listening on {} protocol=Kcp audience={:?} io_backend=epoll codec={} v{}",
        context.scene.name,
        context.scene.scene_type,
        bind_addr,
        context.scene.audience,
        resolved_codec.descriptor.codec_id,
        resolved_codec.descriptor.version
    );
    let (shutdown, shutdown_rx) = watch::channel(false);
    let scene_name = context.scene.name.clone();
    let task = tokio::spawn(run_kcp_endpoint(
        socket,
        context,
        resolved_codec,
        shutdown_rx,
    ));
    Ok(EndpointTask::new(scene_name, shutdown, task))
}

/// 停止新 Session 后排空已有发送；Session 与转发任务随端点销毁。 / Drains existing sessions after stopping admission and owns their forwarding tasks.
async fn run_kcp_endpoint(
    socket: UdpSocket,
    context: EndpointContext,
    resolved_codec: ResolvedExternalWireCodec,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let mut datagram = vec![0_u8; 2048];
    let mut sessions = HashMap::<u32, KcpServerSession>::new();
    let mut session_by_peer = HashMap::<(SocketAddr, u32), u32>::new();
    let cookie_state = RandomState::new();
    let started_at = Instant::now();
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<OutboundEvent>(OUTBOUND_CAPACITY);
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut accepting = true;

    loop {
        if !accepting && sessions.is_empty() {
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = stopped(&mut shutdown), if accepting => {
                accepting = false;
                for session in sessions.values() {
                    let _ = session.shutdown_tx.send(true);
                }
            }
            received = socket.recv_from(&mut datagram) => {
                // Windows surfaces an ICMP port-unreachable from a closed UDP peer as WSAECONNRESET.
                let (length, peer) = match received {
                    Ok(received) => received,
                    Err(error) if error.kind() == ErrorKind::ConnectionReset => continue,
                    Err(error) => return Err(error.into()),
                };
                if !accepting && length > 0 && matches!(datagram[0], HELLO | CONNECT) {
                    continue;
                }
                context.stats.transport_read_completed(0, length);
                handle_datagram(
                    &socket,
                    &context,
                    &resolved_codec,
                    &cookie_state,
                    started_at,
                    peer,
                    &datagram[..length],
                    &mut sessions,
                    &mut session_by_peer,
                    &outbound_tx,
                ).await?;
            }
            Some(outbound) = outbound_rx.recv() => {
                match outbound {
                    OutboundEvent::Frame { local_conn, frame, reservation } => {
                        if reservation.as_ref().is_some_and(|reservation| reservation.admitted_at.elapsed() >= context.write_timeout) {
                            tracing::warn!(target: "tiangz::transport", local_conn, bytes = frame.len(), "KCP frame expired before reliable transport admission");
                            remove_session(&socket, local_conn, &context, &mut sessions, &mut session_by_peer, true).await?;
                            continue;
                        }
                        if let Some(session) = sessions.get_mut(&local_conn) {
                            // 启用外部非默认编解码器时，标准外部逻辑帧访问校验已在出站编码前完成，此处仅核验线长上界。
                            // With a custom external codec, outer msgcode validation ran before encode; enforce wire size here.
                            let checked = if session.external_codec.is_some() {
                                if frame.is_empty() || frame.len() > resolved_codec.max_wire_frame_bytes {
                                    Err(anyhow::anyhow!(
                                        "encoded KCP frame length {} exceeds maxWireFrameBytes {}",
                                        frame.len(),
                                        resolved_codec.max_wire_frame_bytes
                                    ))
                                } else {
                                    Ok(())
                                }
                            } else {
                                validate_frame_access(ConnectionKind::External, &frame)
                            };
                            if let Err(error) = checked.and_then(|_| session.kcp.send(&frame)) {
                                tracing::warn!(target: "tiangz::transport", connection_id = session.connection_id, error = ?error, "KCP outbound frame rejected");
                                remove_session(&socket, local_conn, &context, &mut sessions, &mut session_by_peer, true).await?;
                            } else {
                                session.last_activity = Instant::now();
                            }
                        }
                    }
                    OutboundEvent::Closed { local_conn } => {
                        remove_session(
                            &socket,
                            local_conn,
                            &context,
                            &mut sessions,
                            &mut session_by_peer,
                            true,
                        ).await?;
                    }
                }
            }
            _ = tick.tick() => {}
        }

        let now = elapsed_ms(started_at);
        let mut expired = Vec::new();
        for session in sessions.values_mut() {
            if session
                .forwarder
                .as_ref()
                .is_some_and(OwnedTask::is_finished)
            {
                let result = session
                    .forwarder
                    .take()
                    .expect("completed forwarder exists")
                    .await;
                if !matches!(result, Ok(Ok(()))) {
                    tracing::warn!(target: "tiangz::transport", local_conn = session.local_conn, error = ?result, "KCP outbound forwarding failed");
                    expired.push(session.local_conn);
                    continue;
                }
            }
            if let Err(error) = session.kcp.update(now) {
                tracing::warn!(target: "tiangz::transport", local_conn = session.local_conn, error = ?error, "KCP output failed; closing session");
                expired.push(session.local_conn);
                continue;
            }
            flush_kcp_output(&socket, session, &context).await?;
            if session.last_activity.elapsed() >= SESSION_IDLE_TIMEOUT {
                expired.push(session.local_conn);
            }
        }
        for local_conn in expired {
            remove_session(
                &socket,
                local_conn,
                &context,
                &mut sessions,
                &mut session_by_peer,
                true,
            )
            .await?;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_datagram(
    socket: &UdpSocket,
    context: &EndpointContext,
    resolved_codec: &ResolvedExternalWireCodec,
    cookie_state: &RandomState,
    started_at: Instant,
    peer: SocketAddr,
    packet: &[u8],
    sessions: &mut HashMap<u32, KcpServerSession>,
    session_by_peer: &mut HashMap<(SocketAddr, u32), u32>,
    outbound_tx: &mpsc::Sender<OutboundEvent>,
) -> Result<()> {
    if packet.len() < 2 || packet[1] != PROTOCOL_VERSION {
        return Ok(());
    }
    match packet[0] {
        HELLO if packet.len() == HELLO_BYTES => {
            let (Some(client_conn), Some(nonce)) = (read_u32(packet, 2), read_u64(packet, 6))
            else {
                return Ok(());
            };
            if client_conn == 0 {
                return Ok(());
            }
            let bucket = cookie_bucket();
            let cookie = make_cookie(cookie_state, peer, client_conn, nonce, bucket);
            let mut response = [0_u8; CHALLENGE_BYTES];
            response[0] = CHALLENGE;
            response[1] = PROTOCOL_VERSION;
            write_u32(&mut response, 2, client_conn);
            write_u64(&mut response, 6, nonce);
            write_u32(&mut response, 14, bucket);
            write_u64(&mut response, 18, cookie);
            socket.send_to(&response, peer).await?;
            context.stats.transport_write_completed(0, response.len());
        }
        CONNECT if packet.len() == CHALLENGE_BYTES => {
            let (Some(client_conn), Some(nonce), Some(bucket), Some(cookie)) = (
                read_u32(packet, 2),
                read_u64(packet, 6),
                read_u32(packet, 14),
                read_u64(packet, 18),
            ) else {
                return Ok(());
            };
            if !valid_cookie(cookie_state, peer, client_conn, nonce, bucket, cookie) {
                return Ok(());
            }
            if let Some(&local_conn) = session_by_peer.get(&(peer, client_conn)) {
                send_accept(socket, context, peer, local_conn, client_conn).await?;
                return Ok(());
            }
            if sessions.len() >= SESSION_CAPACITY {
                return Ok(());
            }
            let Some(admission) = context.stats.admission.accept_session() else {
                return Ok(());
            };
            let connection_id = allocate_connection_id(&context.next_connection_id)?;
            let local_conn = allocate_local_conn(connection_id, sessions)?;
            let profile = KcpProfile::Outer;
            let kcp = match KcpSession::new_with_budget(
                local_conn,
                KcpConfig::for_profile(profile),
                Arc::clone(&context.stats.kcp_buffers),
            ) {
                Ok(kcp) => kcp,
                Err(error) => {
                    tracing::warn!(target: "tiangz::transport", error = ?error, "KCP session admission rejected");
                    return Ok(());
                }
            };
            let (write_tx, write_rx) =
                mpsc::channel::<ConnectionWriteBatch>(CONNECTION_OUTBOUND_FRAME_CAPACITY);
            let queued_bytes = Arc::new(AtomicUsize::new(0));
            let queued_frames = Arc::new(AtomicUsize::new(0));
            let (shutdown_tx, _) = watch::channel(false);
            let external_codec = (!resolved_codec.is_zero_copy_passthrough())
                .then(|| Arc::new(Mutex::new(resolved_codec.create_session(connection_id))));
            let registration = ConnectionRegistration::new(
                context.writers.clone(),
                connection_id,
                ConnectionWriter {
                    process_buffer_budget: context.stats.outbound_buffers.clone(),
                    sender: write_tx,
                    queued_bytes: Arc::clone(&queued_bytes),
                    queued_frames: Arc::clone(&queued_frames),
                    shutdown_tx: shutdown_tx.clone(),
                    external_codec: external_codec.clone(),
                },
            );
            let forwarder = spawn_outbound_forwarder(
                local_conn,
                write_rx,
                shutdown_tx.clone(),
                outbound_tx.clone(),
                context.write_timeout,
                context.shutdown_timeout,
            );
            sessions.insert(
                local_conn,
                KcpServerSession {
                    _admission: admission,
                    connection_id,
                    local_conn,
                    remote_conn: client_conn,
                    peer,
                    kcp,
                    last_activity: Instant::now(),
                    shutdown_tx,
                    _registration: registration,
                    forwarder: Some(forwarder),
                    external_codec,
                },
            );
            session_by_peer.insert((peer, client_conn), local_conn);
            send_accept(socket, context, peer, local_conn, client_conn).await?;
        }
        DATA if packet.len() >= DATA_HEADER_BYTES + 24 => {
            let (Some(remote_conn), Some(local_conn)) = (read_u32(packet, 2), read_u32(packet, 6))
            else {
                return Ok(());
            };
            let Some(session) = sessions.get_mut(&local_conn) else {
                return Ok(());
            };
            if session.remote_conn != remote_conn || session.peer != peer {
                return Ok(());
            }
            let received: Result<()> = async {
                session.kcp.input(&packet[DATA_HEADER_BYTES..])?;
                session.kcp.update(elapsed_ms(started_at))?;
                session.last_activity = Instant::now();
                while let Some(frame) = session.kcp.receive()? {
                    let standard_frame: Bytes = if let Some(codec_session) = &session.external_codec
                    {
                        let mut guard = codec_session
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        guard.decode_inbound(&frame, &context.stats.ingress_buffers)?
                    } else {
                        if !(2..=MAX_FRAME_LEN).contains(&frame.len()) {
                            bail!("invalid KCP frame length: {}", frame.len());
                        }
                        frame.into()
                    };
                    validate_frame_access(ConnectionKind::External, &standard_frame)?;
                    context
                        .event_tx
                        .send(
                            ProcessEvent::Frame {
                                backing_reservation: None,
                                control_reservation: None,
                                internal: false,
                                scene_index: context.scene_index,
                                connection_id: session.connection_id,
                                frame: standard_frame,
                            },
                            None,
                        )
                        .await
                        .map_err(anyhow::Error::msg)?;
                }
                flush_kcp_output(socket, session, context).await
            }
            .await;
            if let Err(error) = received {
                // 对端已由 conn/peer 匹配确认，只回收它的 Session；非法帧不能停止共享 listener。
                // The conn/peer pair is verified: reclaim only this session, never the shared listener for a bad frame.
                tracing::warn!(target: "tiangz::transport", local_conn, error = ?error, "KCP session rejected incoming data");
                remove_session(socket, local_conn, context, sessions, session_by_peer, true)
                    .await?;
            }
        }
        CLOSE if packet.len() == CLOSE_BYTES => {
            let (Some(remote_conn), Some(local_conn)) = (read_u32(packet, 2), read_u32(packet, 6))
            else {
                return Ok(());
            };
            let Some(session) = sessions.get(&local_conn) else {
                return Ok(());
            };
            if session.remote_conn == remote_conn && session.peer == peer {
                remove_session(
                    socket,
                    local_conn,
                    context,
                    sessions,
                    session_by_peer,
                    false,
                )
                .await?;
            }
        }
        _ => {}
    }
    Ok(())
}

async fn send_accept(
    socket: &UdpSocket,
    context: &EndpointContext,
    peer: SocketAddr,
    server_conn: u32,
    client_conn: u32,
) -> Result<()> {
    let mut response = [0_u8; ACCEPT_BYTES];
    response[0] = ACCEPT;
    response[1] = PROTOCOL_VERSION;
    write_u32(&mut response, 2, server_conn);
    write_u32(&mut response, 6, client_conn);
    socket.send_to(&response, peer).await?;
    context.stats.transport_write_completed(0, response.len());
    Ok(())
}

async fn flush_kcp_output(
    socket: &UdpSocket,
    session: &mut KcpServerSession,
    context: &EndpointContext,
) -> Result<()> {
    while let Some(datagram) = session.kcp.take_output() {
        let mut packet = Vec::with_capacity(DATA_HEADER_BYTES + datagram.len());
        packet.push(DATA);
        packet.push(PROTOCOL_VERSION);
        packet.extend_from_slice(&session.local_conn.to_le_bytes());
        packet.extend_from_slice(&session.remote_conn.to_le_bytes());
        packet.extend_from_slice(&datagram);
        socket.send_to(&packet, session.peer).await?;
        context.stats.transport_write_completed(0, packet.len());
    }
    Ok(())
}

/// Session 持有转发任务，取消 Session 时同步撤销仍在等待队列的转发。 / Makes the session own and cancel a forwarder waiting on queue capacity.
fn spawn_outbound_forwarder(
    local_conn: u32,
    mut write_rx: mpsc::Receiver<ConnectionWriteBatch>,
    shutdown: watch::Sender<bool>,
    outbound_tx: mpsc::Sender<OutboundEvent>,
    write_timeout: Duration,
    close_timeout: Duration,
) -> OwnedTask<Result<()>> {
    let mut shutdown_rx = shutdown.subscribe();
    OwnedTask::new(tokio::spawn(drain_writer(
        async move {
            while let Some(batch) = next_write_batch(&mut write_rx, &mut shutdown_rx).await {
                batch
                    .write_within(write_timeout, async {
                        for frame in &batch.frames {
                            outbound_tx
                                .send(OutboundEvent::Frame {
                                    local_conn,
                                    frame: frame.clone(),
                                    reservation: batch.reservation.clone(),
                                })
                                .await
                                .context("KCP endpoint outbound queue closed")?;
                        }
                        Ok(())
                    })
                    .await?;
            }
            outbound_tx
                .send(OutboundEvent::Closed { local_conn })
                .await
                .context("KCP endpoint closed before final notice")?;
            Ok(())
        },
        shutdown,
        close_timeout,
    )))
}

async fn remove_session(
    socket: &UdpSocket,
    local_conn: u32,
    context: &EndpointContext,
    sessions: &mut HashMap<u32, KcpServerSession>,
    session_by_peer: &mut HashMap<(SocketAddr, u32), u32>,
    notify_peer: bool,
) -> Result<()> {
    let Some(session) = sessions.remove(&local_conn) else {
        return Ok(());
    };
    if let Some(codec_session) = &session.external_codec {
        codec_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .on_disconnect();
    }
    session_by_peer.remove(&(session.peer, session.remote_conn));
    context
        .writers
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&session.connection_id);
    let _ = session.shutdown_tx.send(true);
    if notify_peer {
        let mut packet = [0_u8; CLOSE_BYTES];
        packet[0] = CLOSE;
        packet[1] = PROTOCOL_VERSION;
        write_u32(&mut packet, 2, session.local_conn);
        write_u32(&mut packet, 6, session.remote_conn);
        socket.send_to(&packet, session.peer).await?;
        context.stats.transport_write_completed(0, packet.len());
    }
    context
        .event_tx
        .send(
            ProcessEvent::Disconnect {
                backing_reservation: None,
                control_reservation: None,
                scene_index: context.scene_index,
                connection_id: session.connection_id,
            },
            None,
        )
        .await
        .map_err(anyhow::Error::msg)?;
    Ok(())
}

fn allocate_local_conn(
    connection_id: u64,
    sessions: &HashMap<u32, KcpServerSession>,
) -> Result<u32> {
    let mut candidate = (connection_id as u32).wrapping_add(100).max(100);
    for _ in 0..u16::MAX {
        if !sessions.contains_key(&candidate) {
            return Ok(candidate);
        }
        candidate = candidate.wrapping_add(1).max(100);
    }
    bail!("failed to allocate KCP server connection id")
}

fn valid_cookie(
    state: &RandomState,
    peer: SocketAddr,
    client_conn: u32,
    nonce: u64,
    bucket: u32,
    cookie: u64,
) -> bool {
    let now = cookie_bucket();
    (bucket == now || bucket.wrapping_add(1) == now)
        && make_cookie(state, peer, client_conn, nonce, bucket) == cookie
}

fn make_cookie(
    state: &RandomState,
    peer: SocketAddr,
    client_conn: u32,
    nonce: u64,
    bucket: u32,
) -> u64 {
    let mut hasher = state.build_hasher();
    peer.hash(&mut hasher);
    client_conn.hash(&mut hasher);
    nonce.hash(&mut hasher);
    bucket.hash(&mut hasher);
    hasher.finish()
}

fn cookie_bucket() -> u32 {
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / COOKIE_BUCKET_SECONDS) as u32
}

fn elapsed_ms(started_at: Instant) -> u32 {
    started_at.elapsed().as_millis() as u32
}
