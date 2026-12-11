//! 将端点协议语义与所选操作系统 I/O 后端分离。 / Separates endpoint protocol semantics from the selected operating-system I/O backend.

pub(crate) mod admission;
mod epoll;
mod handshake;
#[cfg(feature = "kcp")]
mod kcp;
mod lifecycle;
#[cfg(all(target_os = "linux", feature = "io-uring"))]
mod uring;
#[cfg(test)]
mod write_tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use bytes::Bytes;
#[cfg(any(test, all(target_os = "linux", feature = "io-uring")))]
use bytes::{Buf, BytesMut};
use tiangz_transport::buffer_budget::{BufferBudget, BufferReservation};
use tiangz_transport::external_wire_codec::ExternalWireCodecSession;
use tokio::sync::{mpsc, watch};

use crate::config::{EndpointAudience, IoBackendKind, ProcessNetworkConfig, SceneConfig};
use crate::process::{ProcessEventSender, ProcessQueueStats};
pub(crate) use lifecycle::{EndpointTask, stop_endpoints};

pub(crate) const MAX_FRAME_LEN: usize = 1024 * 1024;
pub(crate) const CONNECTION_OUTBOUND_FRAME_CAPACITY: usize = 4096;
pub(crate) const CONNECTION_OUTBOUND_BYTE_CAPACITY: usize = 4 * 1024 * 1024;
pub(crate) const WRITE_BATCH_FRAME_CAPACITY: usize = 64;
pub(crate) const WRITE_BATCH_BYTE_CAPACITY: usize = 256 * 1024;
pub(crate) const INNER_MSGCODE_START: u16 = 20_000;
pub(crate) const INNER_MSGCODE_END_EXCLUSIVE: u16 = 30_000;
pub(crate) const MAX_INNER_TOKEN_LEN: usize = 1024;

#[derive(Clone)]
pub(crate) struct ConnectionWriter {
    pub(crate) process_buffer_budget: Arc<BufferBudget>,
    pub(crate) sender: mpsc::Sender<ConnectionWriteBatch>,
    pub(crate) queued_bytes: Arc<AtomicUsize>,
    pub(crate) queued_frames: Arc<AtomicUsize>,
    pub(crate) shutdown_tx: watch::Sender<bool>,
    /// 外部非默认编解码器会话；内部连接与默认 `tiangz-v1` 透传连接为 `None`。
    /// Per-connection external wire codec session; `None` for inner and default `tiangz-v1` passthrough connections.
    pub(crate) external_codec: Option<Arc<Mutex<ExternalWireCodecSession>>>,
}

pub(crate) struct ConnectionWriteBatch {
    pub(crate) frames: Vec<Bytes>,
    pub(crate) frame_bytes: usize,
    reservation: Option<Arc<QueueReservation>>,
}

struct QueueReservation {
    process_bytes: Option<BufferReservation>,
    admitted_at: tokio::time::Instant,
    queued_bytes: Arc<AtomicUsize>,
    queued_frames: Arc<AtomicUsize>,
    bytes: usize,
    frames: usize,
}

impl Drop for QueueReservation {
    /// 排队、写出或转发失败均只释放一次实际预留。 / Releases the actual reservation exactly once after queuing, writing or forwarding.
    fn drop(&mut self) {
        self.queued_bytes.fetch_sub(self.bytes, Ordering::Relaxed);
        self.queued_frames.fetch_sub(self.frames, Ordering::Relaxed);
    }
}

impl ConnectionWriteBatch {
    /// 排队及 I/O 共用准入期限，期限已耗尽时不得启动立即 ready 的写操作。 / Shares admission time across queuing/I/O and refuses ready writes after expiry.
    pub(super) async fn write_within<T>(
        &self,
        budget: std::time::Duration,
        operation: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        let admitted_at = self
            .reservation
            .as_ref()
            .map(|reservation| reservation.admitted_at)
            .unwrap_or_else(tokio::time::Instant::now);
        let deadline = admitted_at + budget;
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "outbound batch expired before writing: frames={} bytes={}",
                self.frames.len(),
                self.frame_bytes
            );
        }
        tokio::time::timeout_at(deadline, operation).await.map_err(|_| anyhow::anyhow!(
            "outbound batch write timed out: frames={} bytes={}; connection result may be partial",
            self.frames.len(), self.frame_bytes,
        ))?
    }

    /// 构造尚未占用连接预算的单帧批次。 / Builds an unreserved single-frame batch.
    fn single(frame: Bytes) -> Self {
        let frame_bytes = frame.len();
        Self {
            frames: vec![frame],
            frame_bytes,
            reservation: None,
        }
    }

    /// 批次接收入队时才预留预算，构造本身不改变连接计数。 / Reserves only on admission; constructing a batch does not change connection counters.
    pub(crate) fn from_frames(frames: Vec<Bytes>) -> Self {
        let frame_bytes = frames.iter().map(Bytes::len).sum();
        Self {
            frames,
            frame_bytes,
            reservation: None,
        }
    }
}

pub(crate) type ConnectionWriters = Arc<Mutex<HashMap<u64, ConnectionWriter>>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConnectionQueueError {
    ProcessByteLimit,
    ByteLimit,
    FrameLimit,
    Full,
    /// 暂存的帧在写期限内没有任何进展。 / Spilled frames made no progress within the write deadline.
    Stalled,
    /// 外部线协议编解码器出站编码失败。 / External wire codec failed to encode an outbound frame.
    CodecEncodeFailed,
    Closed,
}

impl std::fmt::Display for ConnectionQueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ProcessByteLimit => "process outbound byte budget is full",
            Self::ByteLimit => "connection outbound byte queue is full",
            Self::FrameLimit => "connection outbound frame queue is full",
            Self::Full => "connection outbound batch queue is full",
            Self::Stalled => "connection outbound made no progress within the write deadline",
            Self::CodecEncodeFailed => "external wire codec outbound encode failed",
            Self::Closed => "connection outbound queue is closed",
        })
    }
}

/// 把宿主控制响应放入既有连接写队列，同时遵守每连接字节上限。
/// Queues a host control response on an existing connection while preserving the per-connection
/// byte bound.
pub(crate) fn try_queue_connection_frame(
    writer: &ConnectionWriter,
    frame: Bytes,
) -> std::result::Result<(), ConnectionQueueError> {
    try_queue_connection_batch(writer, ConnectionWriteBatch::single(frame))
}

/// 失败时撤销本批队列计数，并区分容量拒绝与接收端关闭。
/// Rolls back this batch's queue accounting and distinguishes capacity from receiver closure.
pub(crate) fn try_queue_connection_batch(
    writer: &ConnectionWriter,
    mut batch: ConnectionWriteBatch,
) -> std::result::Result<(), ConnectionQueueError> {
    let frame_count = batch.frames.len();
    if frame_count == 0 {
        return Ok(());
    }
    if writer.sender.is_closed() {
        return Err(ConnectionQueueError::Closed);
    }
    let frame_bytes = batch.frame_bytes;
    if writer
        .queued_bytes
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |queued| {
            queued
                .checked_add(frame_bytes)
                .filter(|total| *total <= CONNECTION_OUTBOUND_BYTE_CAPACITY)
        })
        .is_err()
    {
        return Err(ConnectionQueueError::ByteLimit);
    }
    let mut reservation = QueueReservation {
        process_bytes: None,
        admitted_at: tokio::time::Instant::now(),
        queued_bytes: writer.queued_bytes.clone(),
        queued_frames: writer.queued_frames.clone(),
        bytes: frame_bytes,
        frames: 0,
    };
    if writer
        .queued_frames
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |queued| {
            queued
                .checked_add(frame_count)
                .filter(|total| *total <= CONNECTION_OUTBOUND_FRAME_CAPACITY)
        })
        .is_err()
    {
        return Err(ConnectionQueueError::FrameLimit);
    }
    reservation.frames = frame_count;
    reservation.process_bytes = Some(
        writer
            .process_buffer_budget
            .try_reserve(frame_bytes)
            .ok_or(ConnectionQueueError::ProcessByteLimit)?,
    );
    batch.reservation = Some(Arc::new(reservation));
    writer.sender.try_send(batch).map_err(|error| match error {
        mpsc::error::TrySendError::Full(_) => ConnectionQueueError::Full,
        mpsc::error::TrySendError::Closed(_) => ConnectionQueueError::Closed,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConnectionKind {
    External,
    Internal,
}

/// 在业务登记前限制连接用途；内部身份仍须先通过凭据握手，不能由来源 IP 推断。 / Enforces endpoint audience before registration; inner identity still requires credentials, never an IP guess.
pub(crate) fn validate_connection_audience(
    audience: EndpointAudience,
    kind: ConnectionKind,
) -> Result<()> {
    match (audience, kind) {
        (EndpointAudience::Mixed, _)
        | (EndpointAudience::Inner, ConnectionKind::Internal)
        | (EndpointAudience::Outer, ConnectionKind::External) => Ok(()),
        _ => bail!("connection kind {kind:?} is not allowed on an {audience:?} endpoint"),
    }
}

#[cfg(any(test, all(target_os = "linux", feature = "io-uring")))]
pub(crate) struct RawFrameDecoder {
    buffered: BytesMut,
    next_frame_len: Option<usize>,
    max_frame_len: usize,
}

#[cfg(any(test, all(target_os = "linux", feature = "io-uring")))]
impl RawFrameDecoder {
    #[cfg(test)]
    pub(crate) fn new(capacity: usize, first_frame_len: Option<usize>) -> Result<Self> {
        Self::with_max_frame_len(capacity, first_frame_len, MAX_FRAME_LEN)
    }

    pub(crate) fn with_max_frame_len(
        capacity: usize,
        first_frame_len: Option<usize>,
        max_frame_len: usize,
    ) -> Result<Self> {
        let max_frame_len = max_frame_len.clamp(2, MAX_FRAME_LEN);
        if let Some(length) = first_frame_len {
            validate_frame_length_with_limit(length, max_frame_len)?;
        }
        Ok(Self {
            buffered: BytesMut::with_capacity(capacity),
            next_frame_len: first_frame_len,
            max_frame_len,
        })
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.buffered.extend_from_slice(bytes);
    }

    pub(crate) fn next_frame(&mut self) -> Result<Option<Bytes>> {
        let length = match self.next_frame_len {
            Some(length) => length,
            None => {
                if self.buffered.len() < 4 {
                    return Ok(None);
                }
                let length = u32::from_be_bytes(self.buffered[..4].try_into().unwrap()) as usize;
                validate_frame_length_with_limit(length, self.max_frame_len)?;
                self.buffered.advance(4);
                self.next_frame_len = Some(length);
                length
            }
        };
        if self.buffered.len() < length {
            return Ok(None);
        }
        self.next_frame_len = None;
        Ok(Some(self.buffered.split_to(length).freeze()))
    }
}

#[cfg(any(test, all(target_os = "linux", feature = "io-uring")))]
fn validate_frame_length_with_limit(length: usize, max_frame_len: usize) -> Result<()> {
    validate_frame_length(length)?;
    if length > max_frame_len {
        bail!("frame length {length} exceeds endpoint maxWireFrameBytes ({max_frame_len})");
    }
    Ok(())
}

pub(crate) struct EndpointContext {
    pub(crate) shutdown_timeout: std::time::Duration,
    pub(crate) write_timeout: std::time::Duration,
    pub(crate) scene_index: u32,
    pub(crate) scene: SceneConfig,
    pub(crate) event_tx: ProcessEventSender,
    pub(crate) writers: ConnectionWriters,
    pub(crate) next_connection_id: Arc<AtomicU64>,
    pub(crate) stats: Arc<ProcessQueueStats>,
}

/// 选择操作系统 I/O 机制；端点协议仍由 `SceneConfig::protocol` 独立选择。
///
/// Selects the operating-system I/O mechanism. The endpoint protocol remains
/// an independent choice in `SceneConfig::protocol`.
pub(crate) trait IoBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn start_endpoint(&self, context: EndpointContext) -> Result<EndpointTask>;
}

pub(crate) fn create_io_backend(config: &ProcessNetworkConfig) -> Result<Arc<dyn IoBackend>> {
    match config.io_backend {
        IoBackendKind::Epoll => Ok(Arc::new(epoll::EpollIoBackend)),
        IoBackendKind::IoUring => create_uring_backend(config),
    }
}

#[cfg(all(target_os = "linux", feature = "io-uring"))]
fn create_uring_backend(config: &ProcessNetworkConfig) -> Result<Arc<dyn IoBackend>> {
    Ok(Arc::new(uring::UringIoBackend::new(
        config.uring_entries,
        config.uring_read_buffer_bytes,
    )))
}

#[cfg(not(all(target_os = "linux", feature = "io-uring")))]
fn create_uring_backend(_config: &ProcessNetworkConfig) -> Result<Arc<dyn IoBackend>> {
    bail!("network.ioBackend=io-uring requires Linux and a binary built with --features io-uring")
}

pub(crate) fn validate_frame_access(kind: ConnectionKind, frame: &[u8]) -> Result<()> {
    if frame.len() < 2 {
        bail!("frame is shorter than msgcode");
    }
    let msgcode = u16::from_be_bytes([frame[0], frame[1]]);
    let is_inner = (INNER_MSGCODE_START..INNER_MSGCODE_END_EXCLUSIVE).contains(&msgcode);
    match (kind, is_inner) {
        (ConnectionKind::External, true) => {
            bail!("external connection cannot send inner msgcode {msgcode}")
        }
        (ConnectionKind::Internal, false) => {
            bail!("internal connection cannot send client msgcode {msgcode}")
        }
        _ => Ok(()),
    }
}

#[cfg(any(test, all(target_os = "linux", feature = "io-uring")))]
pub(crate) fn validate_frame_length(length: usize) -> Result<()> {
    if (2..=MAX_FRAME_LEN).contains(&length) {
        Ok(())
    } else {
        bail!("invalid frame length: {length}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_process_bytes_cover_in_flight_and_forwarded_batches_across_connections() {
        let budget = BufferBudget::new(6);
        let writer = || {
            let (sender, receiver) = mpsc::channel(2);
            let (shutdown_tx, _) = watch::channel(false);
            (
                ConnectionWriter {
                    process_buffer_budget: budget.clone(),
                    sender,
                    shutdown_tx,
                    queued_bytes: Arc::new(AtomicUsize::new(0)),
                    queued_frames: Arc::new(AtomicUsize::new(0)),
                    external_codec: None,
                },
                receiver,
            )
        };
        let (first, mut first_receiver) = writer();
        let (second, second_receiver) = writer();
        let (third, third_receiver) = writer();
        try_queue_connection_frame(&first, Bytes::from_static(b"four")).unwrap();
        assert_eq!(
            try_queue_connection_frame(&second, Bytes::from_static(b"big")),
            Err(ConnectionQueueError::ProcessByteLimit)
        );
        assert_eq!(second.queued_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(second.queued_frames.load(Ordering::Relaxed), 0);
        try_queue_connection_frame(&second, Bytes::from_static(b"ok")).unwrap();
        let in_flight = first_receiver.recv().await.unwrap();
        assert_eq!(budget.snapshot().used_bytes, 6);
        let forwarded = in_flight.reservation.clone();
        drop(in_flight);
        drop(first_receiver);
        assert_eq!(budget.snapshot().used_bytes, 6);
        drop(second_receiver);
        assert_eq!(budget.snapshot().used_bytes, 4);
        assert_eq!(
            try_queue_connection_frame(&third, Bytes::from_static(b"big")),
            Err(ConnectionQueueError::ProcessByteLimit)
        );
        drop(forwarded);
        assert_eq!(budget.snapshot().used_bytes, 0);
        try_queue_connection_frame(&third, Bytes::from_static(b"reused")).unwrap();
        assert_eq!(budget.snapshot().used_bytes, 6);
        drop(third_receiver);
        assert_eq!(budget.snapshot().used_bytes, 0);
        assert_eq!(budget.snapshot().rejections, 2);
    }

    #[tokio::test]
    async fn outbound_accounting_lives_until_in_flight_batch_and_receiver_are_dropped() {
        use std::sync::atomic::Ordering;
        let (sender, mut receiver) = mpsc::channel(2);
        let (shutdown_tx, _) = watch::channel(false);
        let writer = ConnectionWriter {
            process_buffer_budget: BufferBudget::new(64 * 1024 * 1024),
            sender,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            queued_frames: Arc::new(AtomicUsize::new(0)),
            shutdown_tx,
            external_codec: None,
        };
        try_queue_connection_batch(
            &writer,
            ConnectionWriteBatch::from_frames(vec![Bytes::from_static(&[0, 1]); 2]),
        )
        .unwrap();
        try_queue_connection_frame(&writer, Bytes::from_static(&[0, 1, 2])).unwrap();
        let in_flight = receiver.recv().await.unwrap();
        assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), 7);
        assert_eq!(writer.queued_frames.load(Ordering::Relaxed), 3);
        drop(receiver);
        assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), 4);
        assert_eq!(writer.queued_frames.load(Ordering::Relaxed), 2);
        drop(in_flight);
        assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(writer.queued_frames.load(Ordering::Relaxed), 0);
        assert_eq!(
            try_queue_connection_frame(&writer, Bytes::from_static(&[0, 1])),
            Err(ConnectionQueueError::Closed)
        );
        assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn outbound_queue_errors_preserve_existing_accounting() {
        use std::sync::atomic::Ordering;
        for (bytes, frames, expected) in [
            (
                CONNECTION_OUTBOUND_BYTE_CAPACITY,
                0,
                ConnectionQueueError::ByteLimit,
            ),
            (
                0,
                CONNECTION_OUTBOUND_FRAME_CAPACITY,
                ConnectionQueueError::FrameLimit,
            ),
            (2, 1, ConnectionQueueError::Full),
        ] {
            let (sender, _receiver) = mpsc::channel(1);
            if expected == ConnectionQueueError::Full {
                sender
                    .try_send(ConnectionWriteBatch::single(Bytes::from_static(&[0, 1])))
                    .unwrap();
            }
            let (shutdown_tx, _) = watch::channel(false);
            let writer = ConnectionWriter {
                process_buffer_budget: BufferBudget::new(64 * 1024 * 1024),
                sender,
                queued_bytes: Arc::new(AtomicUsize::new(bytes)),
                queued_frames: Arc::new(AtomicUsize::new(frames)),
                shutdown_tx,
                external_codec: None,
            };
            assert_eq!(
                try_queue_connection_frame(&writer, Bytes::from_static(&[2, 3])),
                Err(expected)
            );
            assert_eq!(writer.queued_bytes.load(Ordering::Relaxed), bytes);
            assert_eq!(writer.queued_frames.load(Ordering::Relaxed), frames);
            assert_eq!(writer.process_buffer_budget.snapshot().used_bytes, 0);
        }
    }

    #[test]
    fn decoder_extracts_multiple_frames_and_keeps_partial_tail() {
        let mut decoder = RawFrameDecoder::new(64, None).unwrap();
        let mut input = Vec::new();
        input.extend_from_slice(&2_u32.to_be_bytes());
        input.extend_from_slice(&[1, 2]);
        input.extend_from_slice(&3_u32.to_be_bytes());
        input.extend_from_slice(&[3]);
        decoder.push(&input);

        assert_eq!(decoder.next_frame().unwrap().unwrap().as_ref(), &[1, 2]);
        assert!(decoder.next_frame().unwrap().is_none());
        decoder.push(&[4, 5]);
        assert_eq!(decoder.next_frame().unwrap().unwrap().as_ref(), &[3, 4, 5]);
        assert!(decoder.next_frame().unwrap().is_none());
    }

    #[test]
    fn decoder_accepts_first_length_from_external_preamble() {
        let mut decoder = RawFrameDecoder::new(16, Some(2)).unwrap();
        decoder.push(&[9, 8]);
        assert_eq!(decoder.next_frame().unwrap().unwrap().as_ref(), &[9, 8]);
    }

    #[test]
    fn decoder_enforces_custom_endpoint_max_wire_frame_bytes() {
        assert!(RawFrameDecoder::with_max_frame_len(32, Some(9), 8).is_err());
        let mut decoder = RawFrameDecoder::with_max_frame_len(32, None, 8).unwrap();
        let mut ok_input = Vec::new();
        ok_input.extend_from_slice(&8_u32.to_be_bytes());
        ok_input.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        decoder.push(&ok_input);
        assert_eq!(
            decoder.next_frame().unwrap().unwrap().as_ref(),
            &[1, 2, 3, 4, 5, 6, 7, 8]
        );
        decoder.push(&9_u32.to_be_bytes());
        assert!(
            decoder
                .next_frame()
                .unwrap_err()
                .to_string()
                .contains("maxWireFrameBytes")
        );
    }
}
