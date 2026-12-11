//! 实现可移植的 Tokio/epoll 或 IOCP 流后端，并支持批量写入。 / Implements the portable Tokio/epoll-or-IOCP stream backend with batched writes.

use std::io::IoSlice;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tiangz_transport::external_wire_codec::{
    ExternalWireCodecSession, IncrementalTcpStreamReader, OutboundWireFraming,
    ResolvedExternalWireCodec,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use super::admission::{ConnectionPermit, allocate_connection_id};
use super::handshake::{
    AcceptedConnection, AcceptedTcp, AcceptedWebSocket, accept_connection_with_options,
};
use super::lifecycle::{
    ConnectionRegistration, OwnedTask, drain_writer, next_write_batch, stopped,
};

use super::{
    CONNECTION_OUTBOUND_FRAME_CAPACITY, ConnectionKind, ConnectionWriteBatch, ConnectionWriter,
    EndpointContext, EndpointTask, IoBackend, MAX_FRAME_LEN, try_queue_connection_frame,
    validate_frame_access,
};
use crate::config::EndpointProtocol;
use crate::process::{ProcessEvent, ProcessIngressTrySendError};
use crate::transport::{build_target_ingress_overload, inner_frame_rpc_id};

pub(crate) struct EpollIoBackend;

impl IoBackend for EpollIoBackend {
    fn name(&self) -> &'static str {
        "epoll"
    }

    /// 绑定端点后返回其所有权，启动失败由 Process 回滚。 / Returns endpoint ownership after binding so the process can roll back startup.
    fn start_endpoint(&self, context: EndpointContext) -> Result<EndpointTask> {
        if context.scene.protocol == EndpointProtocol::Kcp {
            #[cfg(feature = "kcp")]
            return super::kcp::start_kcp_endpoint(context);
            #[cfg(not(feature = "kcp"))]
            bail!("KCP endpoint requires a binary built with --features kcp");
        }
        let resolved_codec = context.scene.resolved_external_wire_codec()?;
        let bind_addr = format!("{}:{}", context.scene.bind_ip(), context.scene.port);
        let listener = std::net::TcpListener::bind(&bind_addr)
            .with_context(|| format!("scene {} failed to bind {bind_addr}", context.scene.name))?;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        tracing::info!(target: "tiangz::transport",
            "scene {} ({}) listening on {} protocol={:?} audience={:?} io_backend={} codec={} v{}",
            context.scene.name,
            context.scene.scene_type,
            bind_addr,
            context.scene.protocol,
            context.scene.audience,
            self.name(),
            resolved_codec.descriptor.codec_id,
            resolved_codec.descriptor.version
        );
        let (shutdown, shutdown_rx) = watch::channel(false);
        let scene_name = context.scene.name.clone();
        let task = tokio::spawn(run_scene_listener(
            listener,
            context,
            resolved_codec,
            shutdown_rx,
        ));
        Ok(EndpointTask::new(scene_name, shutdown, task))
    }
}

/// 端点持有所有连接任务；停止准入后等待连接排空，异常退出则取消子任务。 / Owns all connections, drains after stopping admission and cancels children on failure.
async fn run_scene_listener(
    listener: TcpListener,
    context: EndpointContext,
    resolved_codec: ResolvedExternalWireCodec,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let context = Arc::new(context);
    let resolved_codec = Arc::new(resolved_codec);
    let mut connections = JoinSet::new();
    loop {
        let (stream, peer) = tokio::select! {
            biased;
            _ = stopped(&mut shutdown) => break,
            completed = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = completed {
                    tracing::warn!(target: "tiangz::transport", error = ?error, "connection task failed");
                }
                continue;
            }
            accepted = listener.accept() => accepted?,
        };
        let Some(permit) = context.stats.admission.accept_stream() else {
            continue;
        };
        let connection_id = allocate_connection_id(&context.next_connection_id)?;
        tracing::debug!(target: "tiangz::transport",
            "{} accepted {} as conn {} backend=epoll",
            context.scene.name, peer, connection_id
        );

        let connection_context = context.clone();
        let connection_codec = resolved_codec.clone();
        let connection_shutdown = shutdown.clone();
        connections.spawn(async move {
            if let Err(error) = handle_connection(
                connection_context,
                connection_codec,
                connection_id,
                stream,
                connection_shutdown,
                permit,
            )
            .await
            {
                tracing::warn!(target: "tiangz::transport", connection_id, error = ?error, "connection closed with error");
            }
        });
    }
    drop(listener);
    tokio::time::timeout(context.shutdown_timeout, async {
        while connections.join_next().await.is_some() {}
    })
    .await
    .context("endpoint connections exceeded process stop budget")?;
    Ok(())
}

/// 握手属于端点生命周期，未完成握手不得阻止停机。 / Keeps handshakes within endpoint lifetime so incomplete peers cannot prevent shutdown.
async fn handle_connection(
    context: Arc<EndpointContext>,
    resolved_codec: Arc<ResolvedExternalWireCodec>,
    connection_id: u64,
    stream: TcpStream,
    mut shutdown: watch::Receiver<bool>,
    mut permit: ConnectionPermit,
) -> Result<()> {
    stream
        .set_nodelay(true)
        .context("failed to enable TCP_NODELAY")?;
    let accepted = tokio::select! {
        biased;
        _ = stopped(&mut shutdown) => return Ok(()),
        accepted = accept_connection_with_options(
            stream,
            context.scene.protocol,
            context.scene.audience,
            resolved_codec.max_wire_frame_bytes,
            resolved_codec.descriptor.uses_custom_tcp_framer,
        ) => accepted?,
    };
    permit.complete_handshake();
    match accepted {
        Some(AcceptedConnection::WebSocket(websocket)) => {
            handle_websocket_connection(
                context,
                resolved_codec,
                connection_id,
                *websocket,
                shutdown,
            )
            .await
        }
        Some(AcceptedConnection::Tcp(connection)) => {
            handle_raw_tcp_connection(context, resolved_codec, connection_id, connection, shutdown)
                .await
        }
        None => Ok(()),
    }
}

/// 原生连接持有 writer 与登记，端点停止走正常排空，任务取消走 RAII。 / Owns the native writer/registration, drains on endpoint stop and uses RAII on cancellation.
async fn handle_raw_tcp_connection(
    context: Arc<EndpointContext>,
    resolved_codec: Arc<ResolvedExternalWireCodec>,
    connection_id: u64,
    connection: AcceptedTcp,
    mut endpoint_shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let scene_index = context.scene_index;
    let event_tx = &context.event_tx;
    let writers = &context.writers;
    let stats = &context.stats;
    let AcceptedTcp {
        mut reader,
        mut writer,
        kind: connection_kind,
        mut first_frame_len,
        initial_bytes,
    } = connection;
    // Inner 连接始终走既有内部协议，绝不进入 ExternalWireCodec；外部连接按冷配置决定透传或会话编解码。
    // Inner connections always use the existing inner protocol; outer connections follow their resolved codec.
    let external_codec: Option<Arc<Mutex<ExternalWireCodecSession>>> =
        (connection_kind == ConnectionKind::External && !resolved_codec.is_zero_copy_passthrough())
            .then(|| Arc::new(Mutex::new(resolved_codec.create_session(connection_id))));
    let wire_framing = if connection_kind == ConnectionKind::External {
        resolved_codec.outbound_wire_framing()
    } else {
        OutboundWireFraming::StandardLengthPrefixed
    };
    let (write_tx, mut write_rx) =
        mpsc::channel::<ConnectionWriteBatch>(CONNECTION_OUTBOUND_FRAME_CAPACITY);
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    let queued_frames = Arc::new(AtomicUsize::new(0));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let connection_writer = ConnectionWriter {
        process_buffer_budget: stats.outbound_buffers.clone(),
        sender: write_tx,
        queued_bytes,
        queued_frames,
        shutdown_tx: shutdown_tx.clone(),
        external_codec: external_codec.clone(),
    };
    let _registration =
        ConnectionRegistration::new(writers.clone(), connection_id, connection_writer.clone());

    let mut writer_shutdown = shutdown_rx.clone();
    let writer_shutdown_tx = shutdown_tx.clone();
    let writer_stats = Arc::clone(stats);
    let write_timeout = context.write_timeout;
    let writer_task = OwnedTask::new(tokio::spawn(drain_writer(
        async move {
            while let Some(batch) = next_write_batch(&mut write_rx, &mut writer_shutdown).await {
                let frame_count = batch.frames.len();
                let packet_bytes = match wire_framing {
                    OutboundWireFraming::StandardLengthPrefixed => {
                        batch.frame_bytes + frame_count * 4
                    }
                    OutboundWireFraming::RawCustomTcpWire => batch.frame_bytes,
                };
                batch
                    .write_within(write_timeout, async {
                        match wire_framing {
                            OutboundWireFraming::StandardLengthPrefixed => {
                                write_raw_frames_vectored(&mut writer, &batch.frames).await
                            }
                            OutboundWireFraming::RawCustomTcpWire => {
                                write_raw_slices_vectored(&mut writer, &batch.frames).await
                            }
                        }
                    })
                    .await?;
                writer_stats.transport_write_completed(frame_count, packet_bytes);
            }
            Result::<()>::Ok(())
        },
        writer_shutdown_tx,
        context.shutdown_timeout,
    )));

    let mut reader_shutdown = shutdown_rx;
    let read_result: Result<()> = if connection_kind == ConnectionKind::External
        && resolved_codec.descriptor.uses_custom_tcp_framer
    {
        let framer = resolved_codec.create_tcp_framer()?;
        let mut stream_reader = IncrementalTcpStreamReader::new(
            reader,
            framer,
            &initial_bytes,
            stats.ingress_buffers.clone(),
            resolved_codec.max_partial_frame_bytes,
            resolved_codec.partial_frame_timeout,
        )?;
        let codec_session = external_codec
            .as_ref()
            .expect("custom TCP framer always creates an ExternalWireCodecSession");
        tokio::select! {
            biased;
            _ = stopped(&mut endpoint_shutdown) => Ok(()),
            _ = stopped(&mut reader_shutdown) => Ok(()),
            result = async {
                while let Some(wire_frame) = stream_reader.next_frame().await? {
                    let wire_len = wire_frame.len();
                    let standard_frame = {
                        let mut guard = codec_session
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        guard.decode_inbound(&wire_frame, &stats.ingress_buffers)?
                    };
                    validate_frame_access(ConnectionKind::External, &standard_frame)?;
                    stats.transport_read_completed(1, wire_len);
                    let event = ProcessEvent::Frame {
                        backing_reservation: None,
                        control_reservation: None,
                        internal: false,
                        scene_index,
                        connection_id,
                        frame: standard_frame,
                    };
                    event_tx
                        .send(event, None)
                        .await
                        .map_err(anyhow::Error::msg)?;
                }
                Ok(())
            } => result,
        }
    } else {
        let max_wire_len = if connection_kind == ConnectionKind::External {
            resolved_codec.max_wire_frame_bytes
        } else {
            MAX_FRAME_LEN
        };
        let result = tokio::select! {
            biased;
            _ = stopped(&mut endpoint_shutdown) => Ok(()),
            _ = stopped(&mut reader_shutdown) => Ok(()),
            result = async {
                loop {
                    let wire = read_raw_frame_bounded(
                        &mut reader,
                        &mut first_frame_len,
                        max_wire_len,
                    )
                    .await?;
                    let Some(wire) = wire else {
                        break;
                    };
                    let wire_len = wire.len();
                    let frame: Bytes = if let Some(codec_session) = &external_codec {
                        let mut guard = codec_session
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        guard.decode_inbound(&wire, &stats.ingress_buffers)?
                    } else {
                        wire.into()
                    };
                    validate_frame_access(connection_kind, &frame)?;
                    stats.transport_read_completed(1, wire_len + 4);
                    let rpc_id = (connection_kind == ConnectionKind::Internal)
                        .then(|| inner_frame_rpc_id(&frame))
                        .flatten();
                    let event = ProcessEvent::Frame {
                        backing_reservation: None,
                        control_reservation: None,
                        internal: connection_kind == ConnectionKind::Internal,
                        scene_index,
                        connection_id,
                        frame,
                    };
                    if let Some(rpc_id) = rpc_id {
                        match event_tx.try_send_control(event) {
                            Ok(()) => continue,
                            Err(ProcessIngressTrySendError::Overloaded) => {
                                try_queue_connection_frame(
                                    &connection_writer,
                                    build_target_ingress_overload(rpc_id),
                                )
                                .map_err(anyhow::Error::msg)?;
                                tracing::warn!(
                                    target: "tiangz::transport",
                                    connection_id,
                                    rpc_id,
                                    "rejected inner RPC because target ingress capacity is exhausted"
                                );
                                continue;
                            }
                            Err(ProcessIngressTrySendError::Stopped) => {
                                return Err(anyhow::anyhow!("process event queue is stopped"));
                            }
                        }
                    }
                    event_tx
                        .send(event, None)
                        .await
                        .map_err(anyhow::Error::msg)?;
                }
                Ok(())
            } => result,
        };
        // 断线通知等待业务准入时不继续占有读半边 Socket。 / Releases the read half before disconnect notification waits for ingress.
        drop(reader);
        result
    };
    if let Some(codec_session) = &external_codec {
        codec_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .on_disconnect();
    }
    // 错误也必须移除writer并通知断线；恶意/损坏连接不再等待发送排空。
    // Errors must remove the writer and notify disconnect; corrupt peers skip outbound draining.
    if read_result.is_err() {
        writer_task.abort();
    }
    let finish_result =
        finish_connection(scene_index, connection_id, event_tx, writers, &shutdown_tx).await;
    if finish_result.is_err() {
        writer_task.abort();
    }
    let writer_result = writer_task.await;
    read_result?;
    finish_result?;
    writer_result??;
    Ok(())
}

/// WebSocket 连接与 writer 共享端点的停止与取消所有权。 / Shares endpoint stop/cancellation ownership with the WebSocket writer.
async fn handle_websocket_connection(
    context: Arc<EndpointContext>,
    resolved_codec: Arc<ResolvedExternalWireCodec>,
    connection_id: u64,
    websocket: AcceptedWebSocket,
    mut endpoint_shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let scene_index = context.scene_index;
    let event_tx = &context.event_tx;
    let writers = &context.writers;
    let stats = &context.stats;
    let external_codec: Option<Arc<Mutex<ExternalWireCodecSession>>> = (!resolved_codec
        .is_zero_copy_passthrough())
    .then(|| Arc::new(Mutex::new(resolved_codec.create_session(connection_id))));
    let (mut writer, mut reader) = websocket.split();
    let (write_tx, mut write_rx) =
        mpsc::channel::<ConnectionWriteBatch>(CONNECTION_OUTBOUND_FRAME_CAPACITY);
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    let queued_frames = Arc::new(AtomicUsize::new(0));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let _registration = ConnectionRegistration::new(
        writers.clone(),
        connection_id,
        ConnectionWriter {
            process_buffer_budget: stats.outbound_buffers.clone(),
            sender: write_tx,
            queued_bytes,
            queued_frames,
            shutdown_tx: shutdown_tx.clone(),
            external_codec: external_codec.clone(),
        },
    );

    let mut writer_shutdown = shutdown_rx.clone();
    let writer_shutdown_tx = shutdown_tx.clone();
    let writer_stats = Arc::clone(stats);
    let write_timeout = context.write_timeout;
    let writer_task = OwnedTask::new(tokio::spawn(drain_writer(
        async move {
            let drained: Result<()> = async {
                while let Some(batch) = next_write_batch(&mut write_rx, &mut writer_shutdown).await
                {
                    let frame_count = batch.frames.len();
                    batch
                        .write_within(write_timeout, async {
                            for frame in &batch.frames {
                                writer.feed(Message::Binary(frame.clone())).await?;
                            }
                            writer.flush().await?;
                            Ok(())
                        })
                        .await?;
                    writer_stats.transport_write_completed(frame_count, batch.frame_bytes);
                }
                Ok(())
            }
            .await;
            if let Err(error) = drained {
                match error.downcast_ref::<tokio_tungstenite::tungstenite::Error>() {
                    Some(
                        tokio_tungstenite::tungstenite::Error::ConnectionClosed
                        | tokio_tungstenite::tungstenite::Error::AlreadyClosed,
                    ) => return Ok(()),
                    Some(tokio_tungstenite::tungstenite::Error::Protocol(
                        tokio_tungstenite::tungstenite::error::ProtocolError::SendAfterClosing,
                    )) => {}
                    _ => return Err(error),
                }
            }
            // 保留0.7排空总预算与RAII记账，排空后发关闭帧。 / Retains the 0.7 total drain budget and RAII accounting, then sends Close.
            match writer.close().await {
                Ok(())
                | Err(tokio_tungstenite::tungstenite::Error::ConnectionClosed)
                | Err(tokio_tungstenite::tungstenite::Error::AlreadyClosed) => Ok(()),
                Err(error) => Err(error.into()),
            }
        },
        writer_shutdown_tx,
        context.shutdown_timeout,
    )));

    let mut reader_shutdown = shutdown_rx;
    let read_result: Result<()> = tokio::select! {
        biased;
        _ = stopped(&mut endpoint_shutdown) => {
            let _ = shutdown_tx.send(true);
            let _ = timeout(context.shutdown_timeout, async {
                while let Some(Ok(message)) = reader.next().await {
                    if matches!(message, Message::Close(_)) { break; }
                }
            }).await;
            Ok(())
        },
        _ = stopped(&mut reader_shutdown) => {
            let _ = timeout(context.shutdown_timeout, async {
                while let Some(Ok(message)) = reader.next().await {
                    if matches!(message, Message::Close(_)) { break; }
                }
            }).await;
            Ok(())
        },
        result = async {
        loop {
            let message = reader.next().await;
            let Some(message) = message else {
                break;
            };
            match message? {
                Message::Binary(wire_frame) => {
                    let wire_len = wire_frame.len();
                    let frame = if let Some(codec_session) = &external_codec {
                        let mut guard = codec_session
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        guard.decode_inbound(&wire_frame, &stats.ingress_buffers)?
                    } else {
                        if !(2..=MAX_FRAME_LEN).contains(&wire_len) {
                            bail!("invalid websocket frame length: {wire_len}");
                        }
                        wire_frame
                    };
                    validate_frame_access(ConnectionKind::External, &frame)?;
                    stats.transport_read_completed(1, wire_len);
                    event_tx
                        .send(
                            ProcessEvent::Frame {
                                backing_reservation: None,
                                control_reservation: None,
                                internal: false,
                                scene_index,
                                connection_id,
                                frame,
                            },
                            None,
                        )
                        .await
                        .map_err(anyhow::Error::msg)?;
                }
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Text(_) => bail!("websocket text frames are not supported"),
                Message::Frame(_) => {}
            }
        }
        Ok(())
        } => result,
    };

    // writer 已由预算约束，读半边无需在断线通知排队时继续持有。 / The writer has its own budget; disconnect queue wait need not retain the read half.
    drop(reader);
    if let Some(codec_session) = &external_codec {
        codec_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .on_disconnect();
    }
    // 协议校验和读取失败同样走统一清理，防止孤儿发送任务留住Socket。
    // Protocol/read failures also run cleanup so orphaned writers cannot retain sockets.
    if read_result.is_err() {
        writer_task.abort();
    }
    let finish_result =
        finish_connection(scene_index, connection_id, event_tx, writers, &shutdown_tx).await;
    if finish_result.is_err() {
        writer_task.abort();
    }
    let writer_result = writer_task.await;
    read_result?;
    finish_result?;
    writer_result??;
    Ok(())
}

async fn finish_connection(
    scene_index: u32,
    connection_id: u64,
    event_tx: &crate::process::ProcessEventSender,
    writers: &super::ConnectionWriters,
    shutdown_tx: &watch::Sender<bool>,
) -> Result<()> {
    let _ = shutdown_tx.send(true);
    writers
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&connection_id);
    event_tx
        .send(
            ProcessEvent::Disconnect {
                backing_reservation: None,
                control_reservation: None,
                scene_index,
                connection_id,
            },
            None,
        )
        .await
        .map_err(anyhow::Error::msg)
}

pub(super) async fn write_raw_frames_vectored(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    frames: &[Bytes],
) -> Result<()> {
    let prefixes: Vec<[u8; 4]> = frames
        .iter()
        .map(|frame| (frame.len() as u32).to_be_bytes())
        .collect();
    let mut slices = Vec::with_capacity(frames.len() * 2);
    for (prefix, frame) in prefixes.iter().zip(frames) {
        slices.push(IoSlice::new(prefix));
        slices.push(IoSlice::new(frame));
    }
    let mut remaining = slices.as_mut_slice();
    while !remaining.is_empty() {
        let written = writer.write_vectored(remaining).await?;
        if written == 0 {
            bail!("client socket closed during vectored write");
        }
        IoSlice::advance_slices(&mut remaining, written);
    }
    Ok(())
}

pub(super) async fn write_raw_slices_vectored(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    frames: &[Bytes],
) -> Result<()> {
    let mut slices: Vec<IoSlice<'_>> = frames.iter().map(|frame| IoSlice::new(frame)).collect();
    let mut remaining = slices.as_mut_slice();
    while !remaining.is_empty() {
        let written = writer.write_vectored(remaining).await?;
        if written == 0 {
            bail!("client socket closed during vectored write");
        }
        IoSlice::advance_slices(&mut remaining, written);
    }
    Ok(())
}

async fn read_raw_frame_bounded(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    first_frame_len: &mut Option<usize>,
    max_frame_len: usize,
) -> Result<Option<Vec<u8>>> {
    let len = match first_frame_len.take() {
        Some(len) => len,
        None => match reader.read_u32().await {
            Ok(len) => len as usize,
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error.into()),
        },
    };
    if !(2..=max_frame_len).contains(&len) {
        bail!("invalid frame length: {len}");
    }
    let mut frame = vec![0_u8; len];
    reader.read_exact(&mut frame).await?;
    Ok(Some(frame))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EndpointAudience, EndpointProtocol};
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tokio::time::timeout;

    type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;
    struct Fixture {
        client: Client,
        writer: super::super::ConnectionWriter,
        writers: super::super::ConnectionWriters,
        server: tokio::task::JoinHandle<Result<()>>,
        events: std::sync::mpsc::Receiver<ProcessEvent>,
    }

    /// 随机端口的真实 WebSocket 对，不依赖游戏配置或 V8。 / A real WebSocket pair on an ephemeral port, independent of game config and V8.
    async fn fixture() -> Fixture {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (event_tx, events) = crate::process::ProcessEventSender::test_channel();
        let writers = super::super::ConnectionWriters::default();
        let server_writers = Arc::clone(&writers);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let Some(AcceptedConnection::WebSocket(websocket)) =
                super::super::handshake::accept_connection(
                    stream,
                    EndpointProtocol::WebSocket,
                    EndpointAudience::Outer,
                )
                .await
                .unwrap()
            else {
                panic!("expected WebSocket handshake");
            };
            let scene: crate::config::SceneConfig = serde_json::from_value(serde_json::json!({
                "name": "close-test", "sceneType": "Test", "innerIp": "127.0.0.1", "port": 0,
            }))
            .unwrap();
            let resolved_codec = Arc::new(scene.resolved_external_wire_codec().unwrap());
            let context = Arc::new(EndpointContext {
                shutdown_timeout: Duration::from_secs(3),
                write_timeout: Duration::from_secs(3),
                scene_index: 0,
                scene,
                event_tx,
                writers: server_writers,
                next_connection_id: Arc::new(std::sync::atomic::AtomicU64::new(2)),
                stats: Arc::new(crate::process::ProcessQueueStats::default()),
            });
            let (_endpoint_tx, endpoint_rx) = watch::channel(false);
            handle_websocket_connection(context, resolved_codec, 1, *websocket, endpoint_rx).await
        });
        let (client, _) = tokio_tungstenite::connect_async(format!("ws://{address}"))
            .await
            .unwrap();
        let writer = loop {
            if let Some(writer) = writers.lock().unwrap().get(&1).cloned() {
                break writer;
            }
            tokio::task::yield_now().await;
        };

        Fixture {
            client,
            writer,
            writers,
            server,
            events,
        }
    }

    /// 顶号通知后仍有旧输入时，通知及关闭帧都必须有序送达。 / Deliver the notice then the close frame even with late client input.
    #[tokio::test]
    async fn websocket_server_close_drains_then_handshakes_with_late_input() {
        timeout(Duration::from_secs(5), async {
            let Fixture {
                mut client,
                writer,
                writers,
                server,
                events,
            } = fixture().await;
            let notice = Bytes::from_static(&[0x27, 0x11, 1]);
            try_queue_connection_frame(&writer, notice.clone()).unwrap();
            writer.shutdown_tx.send(true).unwrap();
            client
                .send(Message::Binary(Bytes::from_static(&[0x27, 0x12, 2])))
                .await
                .unwrap();
            assert_eq!(
                client.next().await.unwrap().unwrap(),
                Message::Binary(notice)
            );
            assert!(matches!(
                client.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
            client.flush().await.unwrap();
            server.await.unwrap().unwrap();
            assert!(writers.lock().unwrap().is_empty());
            assert!(events.try_iter().any(|event| matches!(
                event,
                ProcessEvent::Disconnect {
                    connection_id: 1,
                    ..
                }
            )));
        })
        .await
        .expect("WebSocket close must be bounded");
    }
    /// 不回复关闭握手的客户端也必须按固定预算释放。 / Release a peer that never acknowledges Close within the fixed budget.
    #[tokio::test]
    async fn websocket_close_nonresponsive_peer_is_bounded() {
        timeout(Duration::from_secs(5), async {
            let Fixture {
                mut client,
                writer,
                writers,
                server,
                events: _events,
                ..
            } = fixture().await;
            writer.shutdown_tx.send(true).unwrap();
            assert!(matches!(
                client.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
            // 不再 poll/flush 客户端，故意不发送自动排队的关闭确认。 / Do not poll/flush the automatically queued acknowledgement.
            server.await.unwrap().unwrap();
            assert!(writers.lock().unwrap().is_empty());
            assert!(writer.sender.is_closed());
        })
        .await
        .expect("unresponsive peer must not retain transport tasks");
    }

    /// 对端主动关闭仍得到关闭确认且只产生一次断连。 / A peer-initiated close is acknowledged with one disconnect event.
    #[tokio::test]
    async fn websocket_peer_close_is_acknowledged() {
        timeout(Duration::from_secs(5), async {
            let Fixture {
                mut client,
                writers,
                server,
                events,
                ..
            } = fixture().await;
            client.close(None).await.unwrap();
            assert!(matches!(
                client.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
            server.await.unwrap().unwrap();
            assert!(writers.lock().unwrap().is_empty());
            assert_eq!(
                events
                    .try_iter()
                    .filter(|e| matches!(e, ProcessEvent::Disconnect { .. }))
                    .count(),
                1
            );
        })
        .await
        .unwrap();
    }

    /// 多批通知必须全部先于关闭帧，不能只保证最后一个批次。 / Every queued batch must precede Close, not just the final batch.
    #[tokio::test]
    async fn websocket_close_drains_multiple_batches() {
        timeout(Duration::from_secs(5), async {
            let Fixture {
                mut client,
                writer,
                server,
                events: _events,
                ..
            } = fixture().await;
            for i in 0..32 {
                try_queue_connection_frame(&writer, Bytes::from(vec![42; 1024 + i])).unwrap();
            }
            writer.shutdown_tx.send(true).unwrap();
            for i in 0..32 {
                assert_eq!(
                    client.next().await.unwrap().unwrap(),
                    Message::Binary(Bytes::from(vec![42; 1024 + i]))
                );
            }
            assert!(matches!(
                client.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
            client.flush().await.unwrap();
            server.await.unwrap().unwrap();
            assert_eq!(writer.queued_frames.load(Ordering::Relaxed), 0);
            assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), 0);
        })
        .await
        .unwrap();
    }

    /// 对端先关闭时，积压应用帧不能阻止关闭确认。 / Pending application frames must not prevent acknowledgement of a peer close.
    #[tokio::test]
    async fn websocket_peer_close_with_pending_output_is_acknowledged() {
        // 每轮建独立连接，覆盖读写任务竞争；仍必须读到 Close 并成功回收服务端。
        // Exercise independent read/write races, requiring a Close and successful server cleanup each time.
        for _ in 0..32 {
            timeout(Duration::from_secs(5), async {
                let Fixture {
                    mut client,
                    writer,
                    server,
                    events: _events,
                    ..
                } = fixture().await;
                client.close(None).await.unwrap();
                for _ in 0..32 {
                    try_queue_connection_frame(&writer, Bytes::from(vec![42; 32768])).unwrap();
                }
                loop {
                    if matches!(client.next().await.unwrap().unwrap(), Message::Close(_)) {
                        break;
                    }
                }
                server.await.unwrap().unwrap();
                assert!(writer.sender.is_closed());
            })
            .await
            .unwrap();
        }
    }

    /// 不支持的文本帧仍按协议错误中止并回收写任务。 / Unsupported text still aborts as a protocol error and releases the writer.
    #[tokio::test]
    async fn websocket_invalid_input_cleans_up_writer() {
        timeout(Duration::from_secs(5), async {
            let Fixture {
                mut client,
                writer,
                writers,
                server,
                events: _events,
                ..
            } = fixture().await;
            client.send(Message::Text("invalid".into())).await.unwrap();
            let error = server.await.unwrap().unwrap_err();
            assert!(error.to_string().contains("text frames are not supported"));
            assert!(writers.lock().unwrap().is_empty());
            assert!(writer.sender.is_closed());
        })
        .await
        .unwrap();
    }
}
