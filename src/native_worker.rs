//! 托管模块专用线程、可撤单定长槽位队列、二进制 v2 帧编解码与预算屏障；不接触 V8 内存。
//! Owns module threads, cancellable fixed-slot FIFO queues, binary v2 framing, and budget barriers without accessing V8 memory.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use deno_core::convert::Uint8Array;
use deno_core::{OpMetricsEvent, OpState, ToV8, op2};
use deno_error::JsErrorBox;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, oneshot};

/// 二进制 v2 帧协议版本号。 / Binary v2 frame protocol version.
pub(crate) const BINARY_FRAME_VERSION: u16 = 2;
/// 二进制 v2 固定小端帧头长度（字节）。 / Fixed little-endian header size in bytes for binary v2 frames.
pub(crate) const BINARY_FRAME_HEADER_BYTES: usize = 12;
/// 二进制 v2 请求帧方向标志。 / Binary v2 request direction flag.
pub(crate) const BINARY_FLAG_REQUEST: u16 = 0;
/// 二进制 v2 成功响应帧方向标志。 / Binary v2 success response direction flag.
pub(crate) const BINARY_FLAG_RESPONSE: u16 = 1;
/// 每条待交付结果计入预算的固定开销（字节）。 / Fixed per-delivery byte overhead charged to pending-delivery budgets.
pub(crate) const DELIVERY_FIXED_OVERHEAD_BYTES: usize = 64;
/// 进程级默认在途字节预算上限（64 MiB）。 / Default process-wide in-flight byte budget limit (64 MiB).
pub(crate) const DEFAULT_PROCESS_MAX_IN_FLIGHT_BYTES: usize = 64 * 1024 * 1024;
/// 进程级默认待交付项数上限。 / Default process-wide pending-delivery item limit.
pub(crate) const DEFAULT_PROCESS_MAX_PENDING_DELIVERIES: usize = 16_384;
/// 跨 V8 边界序列化错误消息的最大 UTF-8 字节数。 / Maximum UTF-8 byte length for error messages serialized across V8.
const MAX_WORKER_ERROR_MESSAGE_BYTES: usize = 256;

static NEXT_HOST_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// 传统字符串 Native Worker 启动声明，保持与旧模块 100% 兼容。
/// Legacy string Native Worker startup specification preserved for 100% compatibility with existing modules.
pub(crate) struct WorkerSpec {
    pub name: &'static str,
    pub capacity: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub compute: fn(String) -> Result<String, String>,
}

/// 二进制 v2 Native Worker 启动声明；定义容量、帧上限、预算与受控计算函数。
/// Binary v2 Native Worker startup specification defining capacity, frame caps, budgets, and compute entry.
pub(crate) struct BinaryWorkerSpec {
    pub name: &'static str,
    pub capacity: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_in_flight_bytes: usize,
    pub max_pending_deliveries: usize,
    pub compute: fn(Vec<u8>, &WorkerContext) -> Result<Vec<u8>, WorkerError>,
}

/// 进程级 Native Worker 在途字节与待交付项数预算配置。
/// Process-wide in-flight byte and pending-delivery budget configuration for Native Workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessBudgetConfig {
    pub max_in_flight_bytes: usize,
    pub max_pending_deliveries: usize,
}

impl Default for ProcessBudgetConfig {
    fn default() -> Self {
        Self {
            max_in_flight_bytes: DEFAULT_PROCESS_MAX_IN_FLIGHT_BYTES,
            max_pending_deliveries: DEFAULT_PROCESS_MAX_PENDING_DELIVERIES,
        }
    }
}

/// 进程级在途字节与待交付预算只读快照。
/// Read-only snapshot of process-wide in-flight byte and pending-delivery budgets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub(crate) struct ProcessBudgetSnapshot {
    pub in_flight_bytes: usize,
    pub max_in_flight_bytes: usize,
    pub pending_deliveries: usize,
    pub max_pending_deliveries: usize,
}

/// 传给二进制 Worker 计算函数的受控上下文；仅暴露协作取消检查。
/// Controlled context passed to binary worker compute functions exposing only cooperative cancellation checks.
pub(crate) struct WorkerContext {
    cancelled: Arc<AtomicBool>,
}

impl WorkerContext {
    /// 返回任务是否已收到协作取消请求；业务代码应在安全检查点轮询。
    /// Returns whether cooperative cancellation was requested; compute code should poll this at safe checkpoints.
    #[allow(dead_code)]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// 返回协作取消标志的共享句柄，供组合宿主桥接到模块生成的 WorkerContext。
    /// Returns a shared handle to the cooperative cancellation flag for bridging into module-generated WorkerContext.
    #[allow(dead_code)]
    pub(crate) fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }
}

/// Native Worker 跨边界类型化错误码，区分参数、容量、撤单、帧格式与异常终止。
/// Typed Native Worker error codes distinguishing argument, capacity, cancellation, framing, and termination failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum WorkerErrorCode {
    InvalidArgument,
    Overloaded,
    Draining,
    Cancelled,
    InputTooLarge,
    OutputTooLarge,
    ComputationPanicked,
    WorkerTerminated,
    ProtocolFrame,
    Unavailable,
}

impl WorkerErrorCode {
    /// 返回稳定大写错误码字符串，用于有界跨 V8 错误前缀。
    /// Returns the stable uppercase error code string used in bounded V8 error prefixes.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "INVALID_ARGUMENT",
            Self::Overloaded => "OVERLOADED",
            Self::Draining => "DRAINING",
            Self::Cancelled => "CANCELLED",
            Self::InputTooLarge => "INPUT_TOO_LARGE",
            Self::OutputTooLarge => "OUTPUT_TOO_LARGE",
            Self::ComputationPanicked => "COMPUTATION_PANICKED",
            Self::WorkerTerminated => "WORKER_TERMINATED",
            Self::ProtocolFrame => "PROTOCOL_FRAME",
            Self::Unavailable => "UNAVAILABLE",
        }
    }

    /// 按稳定大写错误码字符串还原宿主错误码；未知字符串回落到 Unavailable。
    /// Maps a stable uppercase error code string back to a host error code, falling back to Unavailable.
    #[allow(dead_code)]
    pub(crate) fn from_code_str(code: &str) -> Self {
        match code {
            "INVALID_ARGUMENT" => Self::InvalidArgument,
            "OVERLOADED" => Self::Overloaded,
            "DRAINING" => Self::Draining,
            "CANCELLED" => Self::Cancelled,
            "INPUT_TOO_LARGE" => Self::InputTooLarge,
            "OUTPUT_TOO_LARGE" => Self::OutputTooLarge,
            "COMPUTATION_PANICKED" => Self::ComputationPanicked,
            "WORKER_TERMINATED" => Self::WorkerTerminated,
            "PROTOCOL_FRAME" => Self::ProtocolFrame,
            "UNAVAILABLE" => Self::Unavailable,
            _ => Self::Unavailable,
        }
    }
}

/// Native Worker 类型化错误；跨 V8 序列化时保证消息字节长度有界。
/// Typed Native Worker error with bounded UTF-8 byte serialization across the V8 boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerError {
    pub code: WorkerErrorCode,
    pub message: String,
}

impl WorkerError {
    /// 构造指定错误码与消息的 WorkerError。 / Constructs a WorkerError with the given code and message.
    pub(crate) fn new(code: WorkerErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// 按稳定大写错误码字符串与消息构造宿主 WorkerError，供模块生成错误桥接使用。
    /// Constructs a host WorkerError from a stable uppercase code string and message for bridging module-generated errors.
    #[allow(dead_code)]
    pub(crate) fn from_code_str(code: &str, message: impl Into<String>) -> Self {
        Self::new(WorkerErrorCode::from_code_str(code), message)
    }

    /// 参数错误。 / Invalid argument error.
    pub(crate) fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(WorkerErrorCode::InvalidArgument, message)
    }

    /// 队列满或预算满。 / Queue or dynamic budget overloaded error.
    pub(crate) fn overloaded(message: impl Into<String>) -> Self {
        Self::new(WorkerErrorCode::Overloaded, message)
    }

    /// Worker 已停止接单。 / Worker draining error.
    pub(crate) fn draining() -> Self {
        Self::new(WorkerErrorCode::Draining, "native worker draining")
    }

    /// 任务已取消。 / Task cancelled error.
    pub(crate) fn cancelled() -> Self {
        Self::new(WorkerErrorCode::Cancelled, "native worker task cancelled")
    }

    /// 输入超出上限。 / Input exceeds configured limit.
    pub(crate) fn input_too_large() -> Self {
        Self::new(
            WorkerErrorCode::InputTooLarge,
            "native worker input too large",
        )
    }

    /// 输出或业务错误超出上限。 / Output or error exceeds configured limit.
    pub(crate) fn output_too_large(message: impl Into<String>) -> Self {
        Self::new(WorkerErrorCode::OutputTooLarge, message)
    }

    /// 计算发生 panic。 / Compute function panicked.
    pub(crate) fn computation_panicked() -> Self {
        Self::new(
            WorkerErrorCode::ComputationPanicked,
            "native worker computation panicked",
        )
    }

    /// Worker 线程异常退出。 / Worker thread exited abnormally.
    pub(crate) fn worker_terminated() -> Self {
        Self::new(
            WorkerErrorCode::WorkerTerminated,
            "native worker terminated",
        )
    }

    /// 二进制协议帧非法。 / Malformed binary protocol frame.
    pub(crate) fn protocol_frame(message: impl Into<String>) -> Self {
        Self::new(WorkerErrorCode::ProtocolFrame, message)
    }

    /// Worker 不可用或槽位已全部退役。 / Worker unavailable or all slots permanently retired.
    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self::new(WorkerErrorCode::Unavailable, message)
    }

    /// 返回按 UTF-8 字节边界裁剪后的有界副本，防止异常大错误穿透宿主。
    /// Returns a copy whose message is truncated on a UTF-8 boundary so oversized errors never escape the host.
    pub(crate) fn bounded(self) -> Self {
        Self {
            code: self.code,
            message: truncate_utf8_bytes(&self.message, MAX_WORKER_ERROR_MESSAGE_BYTES),
        }
    }

    /// 序列化为带稳定 `[CODE]` 前缀的有界 V8 错误。
    /// Serializes into a bounded V8 JsErrorBox prefixed with the stable `[CODE]` tag.
    pub(crate) fn into_js_error(self) -> JsErrorBox {
        let bounded = self.bounded();
        JsErrorBox::generic(format!("[{}] {}", bounded.code.as_str(), bounded.message))
    }
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {}",
            self.code.as_str(),
            truncate_utf8_bytes(&self.message, MAX_WORKER_ERROR_MESSAGE_BYTES)
        )
    }
}

impl std::error::Error for WorkerError {}

/// 在合法 UTF-8 字符边界内裁剪字符串，确保结果字节数不超过上限。
/// Truncates a string on a valid UTF-8 character boundary so the output byte length never exceeds max_bytes.
fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    const ELLIPSIS: &str = "...";
    if max_bytes <= ELLIPSIS.len() {
        let mut end = max_bytes;
        while end > 0 && !value.is_char_boundary(end) {
            end -= 1;
        }
        return value[..end].to_string();
    }
    let mut end = max_bytes - ELLIPSIS.len();
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + ELLIPSIS.len());
    out.push_str(&value[..end]);
    out.push_str(ELLIPSIS);
    out
}

/// 二进制 v2 小端 12 字节帧头：`version: u16 (=2)`、`flags: u16 (0=req, 1=resp)`、`op_id: u32`、`payload_bytes: u32`。
/// Binary v2 little-endian 12-byte header: `version: u16 (=2)`, `flags: u16 (0=req, 1=resp)`, `op_id: u32`, `payload_bytes: u32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BinaryFrameHeader {
    pub version: u16,
    pub flags: u16,
    pub op_id: u32,
    pub payload_bytes: u32,
}

impl BinaryFrameHeader {
    /// 构造请求帧头（`version=2, flags=0`）。 / Builds a request header (`version=2, flags=0`).
    #[allow(dead_code)]
    pub(crate) const fn request(op_id: u32, payload_bytes: u32) -> Self {
        Self {
            version: BINARY_FRAME_VERSION,
            flags: BINARY_FLAG_REQUEST,
            op_id,
            payload_bytes,
        }
    }

    /// 构造成功响应帧头（`version=2, flags=1`）。 / Builds a success response header (`version=2, flags=1`).
    #[allow(dead_code)]
    pub(crate) const fn response(op_id: u32, payload_bytes: u32) -> Self {
        Self {
            version: BINARY_FRAME_VERSION,
            flags: BINARY_FLAG_RESPONSE,
            op_id,
            payload_bytes,
        }
    }

    /// 编码为 12 字节小端帧头。 / Encodes into a 12-byte little-endian header.
    #[allow(dead_code)]
    pub(crate) fn encode(&self) -> [u8; BINARY_FRAME_HEADER_BYTES] {
        let mut out = [0u8; BINARY_FRAME_HEADER_BYTES];
        out[0..2].copy_from_slice(&self.version.to_le_bytes());
        out[2..4].copy_from_slice(&self.flags.to_le_bytes());
        out[4..8].copy_from_slice(&self.op_id.to_le_bytes());
        out[8..12].copy_from_slice(&self.payload_bytes.to_le_bytes());
        out
    }

    /// 解码并校验 12 字节小端帧头的版本与方向标志。
    /// Decodes a 12-byte little-endian header and validates its version and direction flags.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, WorkerError> {
        if bytes.len() < BINARY_FRAME_HEADER_BYTES {
            return Err(WorkerError::protocol_frame("binary frame truncated header"));
        }
        let version = u16::from_le_bytes([bytes[0], bytes[1]]);
        if version != BINARY_FRAME_VERSION {
            return Err(WorkerError::protocol_frame(format!(
                "unsupported binary frame version: {version}"
            )));
        }
        let flags = u16::from_le_bytes([bytes[2], bytes[3]]);
        if flags != BINARY_FLAG_REQUEST && flags != BINARY_FLAG_RESPONSE {
            return Err(WorkerError::protocol_frame(format!(
                "invalid binary frame flags: {flags}"
            )));
        }
        let op_id = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let payload_bytes = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        Ok(Self {
            version,
            flags,
            op_id,
            payload_bytes,
        })
    }
}

/// 校验完整二进制 v2 帧的方向、`op_id`（可选）与精确负载长度，返回帧头与负载切片。
/// Validates direction, optional `op_id`, and exact payload length of a binary v2 frame, returning header and payload slice.
pub(crate) fn decode_frame(
    frame: &[u8],
    expected_flags: u16,
    expected_op_id: Option<u32>,
) -> Result<(BinaryFrameHeader, &[u8]), WorkerError> {
    let header = BinaryFrameHeader::decode(frame)?;
    if header.flags != expected_flags {
        return Err(WorkerError::protocol_frame(format!(
            "binary frame direction mismatch: expected flags={expected_flags}, got {}",
            header.flags
        )));
    }
    if let Some(expected) = expected_op_id
        && header.op_id != expected
    {
        return Err(WorkerError::protocol_frame(format!(
            "binary frame opId mismatch: expected {expected}, got {}",
            header.op_id
        )));
    }
    let payload_len = usize::try_from(header.payload_bytes)
        .map_err(|_| WorkerError::protocol_frame("binary frame payload length overflow"))?;
    let expected_total = BINARY_FRAME_HEADER_BYTES
        .checked_add(payload_len)
        .ok_or_else(|| WorkerError::protocol_frame("binary frame total length overflow"))?;
    if frame.len() != expected_total {
        return Err(WorkerError::protocol_frame(format!(
            "binary frame length mismatch: expected {expected_total}, got {}",
            frame.len()
        )));
    }
    Ok((header, &frame[BINARY_FRAME_HEADER_BYTES..]))
}

/// 有界二进制 v2 帧编码器；所有写入前先检查上界与溢出，禁止无界扩张。
/// Bounded binary v2 frame encoder that checks limits and overflow before writing to prevent unbounded growth.
#[allow(dead_code)]
pub(crate) struct BinaryFrameWriter {
    buf: Vec<u8>,
    max_frame_bytes: usize,
    flags: u16,
    op_id: u32,
}

#[allow(dead_code)]
impl BinaryFrameWriter {
    /// 创建受 `max_frame_bytes` 约束的请求帧编码器。 / Creates a bounded request frame writer capped by `max_frame_bytes`.
    pub(crate) fn request(op_id: u32, max_frame_bytes: usize) -> Result<Self, WorkerError> {
        Self::new(BINARY_FLAG_REQUEST, op_id, max_frame_bytes)
    }

    /// 创建受 `max_frame_bytes` 约束的响应帧编码器。 / Creates a bounded response frame writer capped by `max_frame_bytes`.
    pub(crate) fn response(op_id: u32, max_frame_bytes: usize) -> Result<Self, WorkerError> {
        Self::new(BINARY_FLAG_RESPONSE, op_id, max_frame_bytes)
    }

    /// 按方向、`op_id` 与字节上界初始化编码缓冲区。 / Initializes the encoder buffer with direction, `op_id`, and byte limit.
    pub(crate) fn new(flags: u16, op_id: u32, max_frame_bytes: usize) -> Result<Self, WorkerError> {
        if flags != BINARY_FLAG_REQUEST && flags != BINARY_FLAG_RESPONSE {
            return Err(WorkerError::invalid_argument(format!(
                "invalid binary frame flags: {flags}"
            )));
        }
        if max_frame_bytes < BINARY_FRAME_HEADER_BYTES {
            return Err(WorkerError::output_too_large(
                "native worker output too large",
            ));
        }
        let initial_cap = max_frame_bytes.min(256);
        let mut buf = Vec::with_capacity(initial_cap);
        buf.resize(BINARY_FRAME_HEADER_BYTES, 0);
        Ok(Self {
            buf,
            max_frame_bytes,
            flags,
            op_id,
        })
    }

    /// 写入小端 `u32`。 / Writes a little-endian `u32`.
    pub(crate) fn write_u32(&mut self, value: u32) -> Result<(), WorkerError> {
        self.ensure_space(4)?;
        self.buf.extend_from_slice(&value.to_le_bytes());
        Ok(())
    }

    /// 写入小端 `i64`。 / Writes a little-endian `i64`.
    pub(crate) fn write_i64(&mut self, value: i64) -> Result<(), WorkerError> {
        self.ensure_space(8)?;
        self.buf.extend_from_slice(&value.to_le_bytes());
        Ok(())
    }

    /// 写入带小端 `u32` 长度前缀的字节序列。 / Writes a byte slice prefixed with a little-endian `u32` byte length.
    pub(crate) fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), WorkerError> {
        let len = u32::try_from(bytes.len())
            .map_err(|_| WorkerError::output_too_large("bytes field exceeds u32 length"))?;
        let total = 4usize
            .checked_add(bytes.len())
            .ok_or_else(|| WorkerError::output_too_large("bytes field length overflow"))?;
        self.ensure_space(total)?;
        self.buf.extend_from_slice(&len.to_le_bytes());
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    /// 写入带小端 `u32` 元素数前缀的 `f64` 切片，并校验乘法溢出。
    /// Writes an `f64` slice prefixed with a little-endian `u32` element count after checking multiplication overflow.
    pub(crate) fn write_f64_slice(&mut self, values: &[f64]) -> Result<(), WorkerError> {
        let count_u32 = u32::try_from(values.len())
            .map_err(|_| WorkerError::output_too_large("f64 array exceeds u32 element count"))?;
        let byte_len_u32 = count_u32
            .checked_mul(8)
            .ok_or_else(|| WorkerError::output_too_large("f64 array byte length overflow"))?;
        let byte_len = usize::try_from(byte_len_u32)
            .map_err(|_| WorkerError::output_too_large("f64 array byte length overflow"))?;
        let total = 4usize
            .checked_add(byte_len)
            .ok_or_else(|| WorkerError::output_too_large("f64 array total length overflow"))?;
        self.ensure_space(total)?;
        self.buf.extend_from_slice(&count_u32.to_le_bytes());
        for value in values {
            self.buf.extend_from_slice(&value.to_le_bytes());
        }
        Ok(())
    }

    /// 回填 12 字节帧头并返回完整编码帧。 / Finalizes the 12-byte header and returns the complete encoded frame.
    pub(crate) fn finish(mut self) -> Result<Vec<u8>, WorkerError> {
        let payload_len = u32::try_from(self.buf.len() - BINARY_FRAME_HEADER_BYTES)
            .map_err(|_| WorkerError::output_too_large("binary frame payload exceeds u32"))?;
        let header = BinaryFrameHeader {
            version: BINARY_FRAME_VERSION,
            flags: self.flags,
            op_id: self.op_id,
            payload_bytes: payload_len,
        };
        self.buf[..BINARY_FRAME_HEADER_BYTES].copy_from_slice(&header.encode());
        Ok(self.buf)
    }

    fn ensure_space(&self, additional: usize) -> Result<(), WorkerError> {
        let next_len = self
            .buf
            .len()
            .checked_add(additional)
            .ok_or_else(|| WorkerError::output_too_large("binary frame length overflow"))?;
        if next_len > self.max_frame_bytes {
            return Err(WorkerError::output_too_large(
                "native worker output too large",
            ));
        }
        if next_len - BINARY_FRAME_HEADER_BYTES > u32::MAX as usize {
            return Err(WorkerError::output_too_large(
                "binary frame payload exceeds u32",
            ));
        }
        Ok(())
    }
}

/// 二进制 v2 安全帧解码器；严格校验版本、方向、`op_id`、乘法溢出与精确消费。
/// Safe binary v2 frame decoder validating version, direction, `op_id`, multiplication overflow, and exact consumption.
#[allow(dead_code)]
pub(crate) struct BinaryFrameReader<'a> {
    header: BinaryFrameHeader,
    payload: &'a [u8],
    offset: usize,
}

#[allow(dead_code)]
impl<'a> BinaryFrameReader<'a> {
    /// 解码请求帧（`flags=0`）。 / Decodes a request frame (`flags=0`).
    pub(crate) fn from_request(
        frame: &'a [u8],
        expected_op_id: Option<u32>,
    ) -> Result<Self, WorkerError> {
        Self::from_frame(frame, BINARY_FLAG_REQUEST, expected_op_id)
    }

    /// 解码响应帧（`flags=1`）。 / Decodes a response frame (`flags=1`).
    pub(crate) fn from_response(
        frame: &'a [u8],
        expected_op_id: Option<u32>,
    ) -> Result<Self, WorkerError> {
        Self::from_frame(frame, BINARY_FLAG_RESPONSE, expected_op_id)
    }

    /// 校验帧头与方向后构造负载读取器。 / Validates frame header and direction, then creates a payload reader.
    pub(crate) fn from_frame(
        frame: &'a [u8],
        expected_flags: u16,
        expected_op_id: Option<u32>,
    ) -> Result<Self, WorkerError> {
        let (header, payload) = decode_frame(frame, expected_flags, expected_op_id)?;
        Ok(Self {
            header,
            payload,
            offset: 0,
        })
    }

    /// 返回已验证的帧头。 / Returns the validated frame header.
    pub(crate) fn header(&self) -> BinaryFrameHeader {
        self.header
    }

    /// 返回当前未读负载字节数。 / Returns the number of unread payload bytes.
    pub(crate) fn remaining(&self) -> usize {
        self.payload.len().saturating_sub(self.offset)
    }

    /// 读取小端 `u32`。 / Reads a little-endian `u32`.
    pub(crate) fn read_u32(&mut self) -> Result<u32, WorkerError> {
        let raw = self.take_bytes(4)?;
        Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }

    /// 读取小端 `i64`。 / Reads a little-endian `i64`.
    pub(crate) fn read_i64(&mut self) -> Result<i64, WorkerError> {
        let raw = self.take_bytes(8)?;
        Ok(i64::from_le_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]))
    }

    /// 读取带小端 `u32` 长度前缀的字节切片，零额外拷贝。
    /// Reads a byte slice prefixed with a little-endian `u32` byte length without extra allocation.
    pub(crate) fn read_bytes(&mut self) -> Result<&'a [u8], WorkerError> {
        let len_u32 = self.read_u32()?;
        let len = usize::try_from(len_u32)
            .map_err(|_| WorkerError::protocol_frame("bytes field length overflow"))?;
        self.take_bytes(len)
    }

    /// 读取带小端 `u32` 元素数前缀的 `f64` 数组；先检查乘法溢出与剩余字节再分配。
    /// Reads an `f64` vector prefixed with a little-endian `u32` count after checking multiplication overflow and bounds before allocation.
    pub(crate) fn read_f64_vec(&mut self) -> Result<Vec<f64>, WorkerError> {
        let count_u32 = self.read_u32()?;
        let byte_len_u32 = count_u32
            .checked_mul(8)
            .ok_or_else(|| WorkerError::protocol_frame("f64 array byte length overflow"))?;
        let byte_len = usize::try_from(byte_len_u32)
            .map_err(|_| WorkerError::protocol_frame("f64 array byte length overflow"))?;
        let raw = self.take_bytes(byte_len)?;
        let count = usize::try_from(count_u32)
            .map_err(|_| WorkerError::protocol_frame("f64 array count overflow"))?;
        let mut out = Vec::with_capacity(count);
        for chunk in raw.chunks_exact(8) {
            out.push(f64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        Ok(out)
    }

    /// 确认负载已精确消费完毕，拒绝尾随冗余字节。
    /// Ensures the entire payload was consumed with no trailing garbage bytes.
    pub(crate) fn finish(self) -> Result<(), WorkerError> {
        if self.offset != self.payload.len() {
            return Err(WorkerError::protocol_frame(format!(
                "binary frame has {} trailing bytes",
                self.payload.len() - self.offset
            )));
        }
        Ok(())
    }

    fn take_bytes(&mut self, len: usize) -> Result<&'a [u8], WorkerError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or_else(|| WorkerError::protocol_frame("binary frame offset overflow"))?;
        if end > self.payload.len() {
            return Err(WorkerError::protocol_frame(
                "binary frame truncated payload",
            ));
        }
        let slice = &self.payload[self.offset..end];
        self.offset = end;
        Ok(slice)
    }
}

/// 绑定宿主实例、Worker 标识、槽位下标与槽位代次的任务句柄；陈旧句柄不会命中复用槽位。
/// Task handle carrying host instance id, worker id, slot index, and slot generation so stale handles never hit reused slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskHandle {
    pub host_instance_id: u64,
    pub worker_id: u32,
    pub slot_index: u32,
    pub slot_generation: u32,
}

/// 撤单确认结果，序列化给 JS 为 `"removed" | "requested" | "tooLate"`。
/// Cancellation acknowledgement serialized to JS as `"removed" | "requested" | "tooLate"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CancelAck {
    Removed,
    Requested,
    TooLate,
}

/// 单个 Worker 的运行时观测快照；保留全部既有字段以兼容健康指标与 JS 接口。
/// Runtime observability snapshot for one worker, preserving all existing fields for health metrics and JS callers.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Stats {
    pub accepting: bool,
    pub pending: usize,
    pub running: bool,
    pub completed: u64,
    pub rejected: u64,
    pub failed: u64,
    pub wait_micros: u64,
    pub compute_micros: u64,
    pub cancelled: u64,
    pub in_flight_bytes: usize,
    pub pending_deliveries: usize,
    pub retired_slots: usize,
}

struct WorkerBudgetEntry {
    max_in_flight_bytes: usize,
    max_pending_deliveries: usize,
    in_flight_bytes: usize,
    pending_deliveries: usize,
}

struct BudgetState {
    max_in_flight_bytes: usize,
    max_pending_deliveries: usize,
    in_flight_bytes: usize,
    pending_deliveries: usize,
    workers: Vec<WorkerBudgetEntry>,
}

/// 进程与 Worker 两级在途字节与待交付项数预算账本（锁序始终位于队列锁之后，绝不反向拿锁）。
/// Process- and worker-level in-flight byte and pending-delivery budget ledger (always locked after queue locks, never reverse).
struct ProcessBudget {
    state: Mutex<BudgetState>,
}

impl ProcessBudget {
    fn new(config: ProcessBudgetConfig) -> Self {
        Self {
            state: Mutex::new(BudgetState {
                max_in_flight_bytes: config.max_in_flight_bytes,
                max_pending_deliveries: config.max_pending_deliveries,
                in_flight_bytes: 0,
                pending_deliveries: 0,
                workers: Vec::new(),
            }),
        }
    }

    fn register_worker(&self, max_in_flight_bytes: usize, max_pending_deliveries: usize) -> usize {
        let mut state = lock_unpoisoned(&self.state);
        let idx = state.workers.len();
        state.workers.push(WorkerBudgetEntry {
            max_in_flight_bytes,
            max_pending_deliveries,
            in_flight_bytes: 0,
            pending_deliveries: 0,
        });
        idx
    }

    fn try_reserve_submission(
        self: &Arc<Self>,
        worker_idx: usize,
        input_bytes: usize,
    ) -> Result<(InputByteLease, DeliveryLease), ()> {
        let total_bytes = input_bytes
            .checked_add(DELIVERY_FIXED_OVERHEAD_BYTES)
            .ok_or(())?;
        let mut state = lock_unpoisoned(&self.state);
        let next_process_bytes = state.in_flight_bytes.checked_add(total_bytes).ok_or(())?;
        let next_process_deliveries = state.pending_deliveries.checked_add(1).ok_or(())?;
        if next_process_bytes > state.max_in_flight_bytes
            || next_process_deliveries > state.max_pending_deliveries
        {
            return Err(());
        }
        let worker = state.workers.get_mut(worker_idx).ok_or(())?;
        let next_worker_bytes = worker.in_flight_bytes.checked_add(total_bytes).ok_or(())?;
        let next_worker_deliveries = worker.pending_deliveries.checked_add(1).ok_or(())?;
        if next_worker_bytes > worker.max_in_flight_bytes
            || next_worker_deliveries > worker.max_pending_deliveries
        {
            return Err(());
        }
        worker.in_flight_bytes = next_worker_bytes;
        worker.pending_deliveries = next_worker_deliveries;
        state.in_flight_bytes = next_process_bytes;
        state.pending_deliveries = next_process_deliveries;
        Ok((
            InputByteLease {
                budget: Arc::clone(self),
                worker_idx,
                bytes: input_bytes,
            },
            DeliveryLease {
                budget: Arc::clone(self),
                worker_idx,
                overhead_bytes: DELIVERY_FIXED_OVERHEAD_BYTES,
            },
        ))
    }

    fn try_reserve_output(
        self: &Arc<Self>,
        worker_idx: usize,
        output_bytes: usize,
    ) -> Result<OutputByteLease, ()> {
        let mut state = lock_unpoisoned(&self.state);
        let next_process_bytes = state.in_flight_bytes.checked_add(output_bytes).ok_or(())?;
        if next_process_bytes > state.max_in_flight_bytes {
            return Err(());
        }
        let worker = state.workers.get_mut(worker_idx).ok_or(())?;
        let next_worker_bytes = worker.in_flight_bytes.checked_add(output_bytes).ok_or(())?;
        if next_worker_bytes > worker.max_in_flight_bytes {
            return Err(());
        }
        worker.in_flight_bytes = next_worker_bytes;
        state.in_flight_bytes = next_process_bytes;
        Ok(OutputByteLease {
            budget: Arc::clone(self),
            worker_idx,
            bytes: output_bytes,
        })
    }

    fn release_bytes(&self, worker_idx: usize, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut state = lock_unpoisoned(&self.state);
        debug_assert!(state.in_flight_bytes >= bytes);
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(bytes);
        if let Some(worker) = state.workers.get_mut(worker_idx) {
            debug_assert!(worker.in_flight_bytes >= bytes);
            worker.in_flight_bytes = worker.in_flight_bytes.saturating_sub(bytes);
        }
    }

    fn release_delivery(&self, worker_idx: usize, overhead_bytes: usize) {
        let mut state = lock_unpoisoned(&self.state);
        debug_assert!(state.pending_deliveries >= 1);
        debug_assert!(state.in_flight_bytes >= overhead_bytes);
        state.pending_deliveries = state.pending_deliveries.saturating_sub(1);
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(overhead_bytes);
        if let Some(worker) = state.workers.get_mut(worker_idx) {
            debug_assert!(worker.pending_deliveries >= 1);
            debug_assert!(worker.in_flight_bytes >= overhead_bytes);
            worker.pending_deliveries = worker.pending_deliveries.saturating_sub(1);
            worker.in_flight_bytes = worker.in_flight_bytes.saturating_sub(overhead_bytes);
        }
    }

    fn worker_usage(&self, worker_idx: usize) -> (usize, usize) {
        let state = lock_unpoisoned(&self.state);
        state
            .workers
            .get(worker_idx)
            .map(|entry| (entry.in_flight_bytes, entry.pending_deliveries))
            .unwrap_or((0, 0))
    }

    #[allow(dead_code)]
    fn snapshot(&self) -> ProcessBudgetSnapshot {
        let state = lock_unpoisoned(&self.state);
        ProcessBudgetSnapshot {
            in_flight_bytes: state.in_flight_bytes,
            max_in_flight_bytes: state.max_in_flight_bytes,
            pending_deliveries: state.pending_deliveries,
            max_pending_deliveries: state.max_pending_deliveries,
        }
    }
}

struct InputByteLease {
    budget: Arc<ProcessBudget>,
    worker_idx: usize,
    bytes: usize,
}

impl Drop for InputByteLease {
    fn drop(&mut self) {
        self.budget.release_bytes(self.worker_idx, self.bytes);
    }
}

struct OutputByteLease {
    budget: Arc<ProcessBudget>,
    worker_idx: usize,
    bytes: usize,
}

impl OutputByteLease {
    /// 计算完成后把预留的输出上限收缩到实际响应帧字节数，立即归还多余字节额度。
    /// Shrinks a pre-reserved output budget to the actual response byte length upon completion, refunding the delta immediately.
    fn shrink_to(&mut self, actual_bytes: usize) {
        debug_assert!(actual_bytes <= self.bytes);
        if actual_bytes < self.bytes {
            let refund = self.bytes - actual_bytes;
            self.bytes = actual_bytes;
            self.budget.release_bytes(self.worker_idx, refund);
        }
    }
}

impl Drop for OutputByteLease {
    fn drop(&mut self) {
        self.budget.release_bytes(self.worker_idx, self.bytes);
    }
}

struct DeliveryLease {
    budget: Arc<ProcessBudget>,
    worker_idx: usize,
    overhead_bytes: usize,
}

impl Drop for DeliveryLease {
    fn drop(&mut self) {
        self.budget
            .release_delivery(self.worker_idx, self.overhead_bytes);
    }
}

/// 跟踪已脱离计算槽位但尚未交付给 V8（或尚未释放）的结果数量，保证与队列/运行中任务严格无重叠。
/// Tracks settled job results not yet delivered to V8 (or released), strictly disjoint from queued/running compute slots.
#[derive(Debug)]
struct UndeliveredToken {
    counter: Arc<AtomicUsize>,
}

impl UndeliveredToken {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

impl Drop for UndeliveredToken {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 绑定具体 `worker_idx` 的交付与输出字节预算守卫；随 `GuardedBinaryDelivery::to_v8` 交付 V8 或运行时销毁而精确归还到原 Worker。
/// Per-op delivery and output byte budget guard pinned to its owning `worker_idx`; released directly to that exact worker when V8 receives the value or the runtime shuts down.
struct DeliveredBudgetGuard {
    worker_idx: usize,
    _delivery_lease: DeliveryLease,
    _output_lease: Option<OutputByteLease>,
    _undelivered: Option<UndeliveredToken>,
}

impl DeliveredBudgetGuard {
    fn new(
        delivery_lease: DeliveryLease,
        output_lease: Option<OutputByteLease>,
        undelivered: Option<UndeliveredToken>,
    ) -> Self {
        let worker_idx = delivery_lease.worker_idx;
        if let Some(ref output) = output_lease {
            debug_assert_eq!(output.worker_idx, worker_idx);
        }
        Self {
            worker_idx,
            _delivery_lease: delivery_lease,
            _output_lease: output_lease,
            _undelivered: undelivered,
        }
    }
}

/// 绑定单次异步调用对应 `worker_idx` 预算守卫的二进制 V8 返回体，消除跨 Worker FIFO 配对错位。
/// V8 return wrapper for binary worker awaits carrying the exact owning `worker_idx` budget guard, eliminating cross-worker FIFO mismatch.
struct GuardedBinaryDelivery {
    outcome: Result<Uint8Array, JsErrorBox>,
    guard: Option<DeliveredBudgetGuard>,
}

impl<'a> ToV8<'a> for GuardedBinaryDelivery {
    type Error = JsErrorBox;

    fn to_v8<'i>(
        mut self,
        scope: &mut deno_core::v8::PinScope<'a, 'i>,
    ) -> Result<deno_core::v8::Local<'a, deno_core::v8::Value>, Self::Error> {
        let guard = self.guard.take();
        if let Some(ref g) = guard {
            debug_assert_eq!(g.worker_idx, g._delivery_lease.worker_idx);
        }
        let converted = match self.outcome {
            Ok(bytes) => bytes.to_v8(scope),
            Err(error) => Err(error),
        };
        drop(guard);
        converted
    }
}

/// 绑定传统字符串异步调用待交付令牌的 V8 返回体，仅在结果真正交付给 V8 后归还待交付计数。
/// V8 return wrapper for legacy text worker calls holding the undelivered token until V8 receives the result.
struct GuardedTextDelivery {
    outcome: Result<String, JsErrorBox>,
    undelivered: Option<UndeliveredToken>,
}

impl<'a> ToV8<'a> for GuardedTextDelivery {
    type Error = JsErrorBox;

    fn to_v8<'i>(
        mut self,
        scope: &mut deno_core::v8::PinScope<'a, 'i>,
    ) -> Result<deno_core::v8::Local<'a, deno_core::v8::Value>, Self::Error> {
        let undelivered = self.undelivered.take();
        let converted = match self.outcome {
            Ok(text) => deno_core::v8::String::new(scope, &text)
                .map(Into::into)
                .ok_or_else(|| JsErrorBox::generic("native worker output string too long for V8")),
            Err(error) => Err(error),
        };
        drop(undelivered);
        converted
    }
}

#[derive(Debug)]
struct DeliveredTextResult {
    outcome: Result<String, String>,
    undelivered: UndeliveredToken,
}

struct DeliveredBinaryResult {
    outcome: Result<Vec<u8>, WorkerError>,
    output_lease: Option<OutputByteLease>,
    undelivered: UndeliveredToken,
}

/// Rust 侧持有的二进制任务结果句柄；丢弃不会触发撤单，接收或丢弃时自动归还交付预算。
/// Rust-side handle to a submitted binary task; dropping does not cancel work and releases delivery budgets upon settlement or drop.
#[allow(dead_code)]
pub(crate) struct BinaryTaskHandle {
    handle: TaskHandle,
    receiver: oneshot::Receiver<DeliveredBinaryResult>,
    _delivery_lease: DeliveryLease,
}

#[allow(dead_code)]
impl BinaryTaskHandle {
    /// 返回任务句柄，可用于显式调用 `cancel`。 / Returns the task handle for explicit cancellation.
    pub(crate) fn handle(&self) -> TaskHandle {
        self.handle
    }

    /// 异步等待计算结果，消费结果后立即释放待交付与输出字节预算。
    /// Awaits the task result and releases pending-delivery and output-byte budgets once consumed.
    pub(crate) async fn wait(self) -> Result<Vec<u8>, WorkerError> {
        let Self {
            receiver,
            _delivery_lease,
            ..
        } = self;
        let delivered = receiver
            .await
            .map_err(|_| WorkerError::unavailable("native worker lost result"))?;
        let DeliveredBinaryResult {
            outcome,
            output_lease,
            undelivered,
        } = delivered;
        drop(output_lease);
        drop(undelivered);
        drop(_delivery_lease);
        outcome
    }

    /// 尝试非阻塞读取已完成的结果，仅供测试检查状态。 / Tries to read an already-settled result without blocking.
    #[cfg(test)]
    fn try_recv(&mut self) -> Result<Result<Vec<u8>, WorkerError>, oneshot::error::TryRecvError> {
        self.receiver.try_recv().map(|delivered| delivered.outcome)
    }
}

struct PendingBinaryDelivery {
    receiver: oneshot::Receiver<DeliveredBinaryResult>,
    delivery_lease: DeliveryLease,
}

enum ComputeKind {
    Text(fn(String) -> Result<String, String>),
    Binary(fn(Vec<u8>, &WorkerContext) -> Result<Vec<u8>, WorkerError>),
}

enum JobPayload {
    Text(String),
    Binary { bytes: Vec<u8>, op_id: u32 },
}

enum JobReply {
    Text(oneshot::Sender<DeliveredTextResult>),
    Binary(oneshot::Sender<DeliveredBinaryResult>),
}

impl JobReply {
    fn send_cancelled(self, undelivered: UndeliveredToken) {
        match self {
            Self::Text(tx) => {
                let _ = tx.send(DeliveredTextResult {
                    outcome: Err("native worker task cancelled".into()),
                    undelivered,
                });
            }
            Self::Binary(tx) => {
                let _ = tx.send(DeliveredBinaryResult {
                    outcome: Err(WorkerError::cancelled()),
                    output_lease: None,
                    undelivered,
                });
            }
        }
    }

    fn send_terminated(self, undelivered: UndeliveredToken) {
        match self {
            Self::Text(tx) => {
                let _ = tx.send(DeliveredTextResult {
                    outcome: Err("native worker terminated".into()),
                    undelivered,
                });
            }
            Self::Binary(tx) => {
                let _ = tx.send(DeliveredBinaryResult {
                    outcome: Err(WorkerError::worker_terminated()),
                    output_lease: None,
                    undelivered,
                });
            }
        }
    }

    fn send_panicked(self, undelivered: UndeliveredToken) {
        match self {
            Self::Text(tx) => {
                let _ = tx.send(DeliveredTextResult {
                    outcome: Err("native worker computation panicked".into()),
                    undelivered,
                });
            }
            Self::Binary(tx) => {
                let _ = tx.send(DeliveredBinaryResult {
                    outcome: Err(WorkerError::computation_panicked()),
                    output_lease: None,
                    undelivered,
                });
            }
        }
    }

    fn send_outcome(self, outcome: JobOutcome, undelivered: UndeliveredToken) {
        match (self, outcome) {
            (Self::Text(tx), JobOutcome::Text(result)) => {
                let _ = tx.send(DeliveredTextResult {
                    outcome: result,
                    undelivered,
                });
            }
            (
                Self::Binary(tx),
                JobOutcome::Binary {
                    outcome,
                    output_lease,
                    ..
                },
            ) => {
                let _ = tx.send(DeliveredBinaryResult {
                    outcome,
                    output_lease,
                    undelivered,
                });
            }
            _ => unreachable!("mismatched worker reply and outcome kind"),
        }
    }
}

enum JobOutcome {
    Text(Result<String, String>),
    Binary {
        outcome: Result<Vec<u8>, WorkerError>,
        output_lease: Option<OutputByteLease>,
        executed: ExecutedOutcome,
    },
}

impl JobOutcome {
    fn executed_outcome(&self) -> ExecutedOutcome {
        match self {
            Self::Text(Ok(_)) => ExecutedOutcome::Ok,
            Self::Text(Err(_)) => ExecutedOutcome::Failed,
            Self::Binary { executed, .. } => *executed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecutedOutcome {
    Ok,
    Cancelled,
    Failed,
}

enum TerminalKind {
    QueuedCancelled,
    Executed {
        elapsed_micros: u64,
        outcome: ExecutedOutcome,
    },
    WorkerTerminated,
}

struct SlotJob {
    payload: JobPayload,
    enqueued: Instant,
    input_lease: Option<InputByteLease>,
    cancel_flag: Arc<AtomicBool>,
    reply: JobReply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Free,
    Queued,
    Running,
    Retired,
}

struct Slot {
    state: SlotState,
    generation: u32,
    next_free: Option<usize>,
    prev: Option<usize>,
    next: Option<usize>,
    cancel_flag: Option<Arc<AtomicBool>>,
    job: Option<SlotJob>,
}

struct QueueState {
    stats: Stats,
    slots: Vec<Slot>,
    free_head: Option<usize>,
    fifo_head: Option<usize>,
    fifo_tail: Option<usize>,
    queued_count: usize,
    max_slot_generation: u32,
}

impl QueueState {
    fn new(capacity: usize, max_slot_generation: u32) -> Self {
        let mut slots = Vec::with_capacity(capacity);
        for index in 0..capacity {
            slots.push(Slot {
                state: SlotState::Free,
                generation: 0,
                next_free: (index + 1 < capacity).then_some(index + 1),
                prev: None,
                next: None,
                cancel_flag: None,
                job: None,
            });
        }
        Self {
            stats: Stats {
                accepting: true,
                ..Stats::default()
            },
            slots,
            free_head: (capacity > 0).then_some(0),
            fifo_head: None,
            fifo_tail: None,
            queued_count: 0,
            max_slot_generation,
        }
    }

    fn alloc_and_push_fifo(
        &mut self,
        host_instance_id: u64,
        worker_id: u32,
        job: SlotJob,
    ) -> Result<TaskHandle, WorkerError> {
        let Some(slot_index) = self.free_head else {
            self.stats.rejected = self.stats.rejected.saturating_add(1);
            if self.stats.retired_slots == self.slots.len() {
                return Err(WorkerError::unavailable("native worker slots exhausted"));
            }
            return Err(WorkerError::overloaded("native worker overloaded"));
        };
        let next_free = self.slots[slot_index].next_free;
        self.free_head = next_free;

        let next_gen = self.slots[slot_index].generation.saturating_add(1);
        let cancel_flag = Arc::clone(&job.cancel_flag);
        let prev_tail = self.fifo_tail;

        {
            let slot = &mut self.slots[slot_index];
            slot.state = SlotState::Queued;
            slot.generation = next_gen;
            slot.next_free = None;
            slot.prev = prev_tail;
            slot.next = None;
            slot.cancel_flag = Some(cancel_flag);
            slot.job = Some(job);
        }

        if let Some(tail) = prev_tail {
            self.slots[tail].next = Some(slot_index);
        } else {
            self.fifo_head = Some(slot_index);
        }
        self.fifo_tail = Some(slot_index);
        self.queued_count += 1;
        self.stats.pending += 1;

        Ok(TaskHandle {
            host_instance_id,
            worker_id,
            slot_index: slot_index as u32,
            slot_generation: next_gen,
        })
    }

    fn unlink_fifo(&mut self, slot_index: usize) {
        let (prev, next) = {
            let slot = &mut self.slots[slot_index];
            debug_assert_eq!(slot.state, SlotState::Queued);
            let prev = slot.prev.take();
            let next = slot.next.take();
            (prev, next)
        };
        if let Some(prev_idx) = prev {
            self.slots[prev_idx].next = next;
        } else {
            self.fifo_head = next;
        }
        if let Some(next_idx) = next {
            self.slots[next_idx].prev = prev;
        } else {
            self.fifo_tail = prev;
        }
        self.queued_count = self.queued_count.saturating_sub(1);
    }

    fn pop_fifo_for_running(&mut self) -> Option<(usize, SlotJob)> {
        let head = self.fifo_head?;
        self.unlink_fifo(head);
        let slot = &mut self.slots[head];
        slot.state = SlotState::Running;
        let job = slot.job.take().expect("queued slot must hold a job");
        self.stats.running = true;
        self.stats.wait_micros = self
            .stats
            .wait_micros
            .saturating_add(job.enqueued.elapsed().as_micros() as u64);
        Some((head, job))
    }

    /// 统一终态结算逻辑：释放或退役槽位，并按终态类型一次性更新统计计数。
    /// Unified terminal settlement: releases or retires the slot and updates stats once per job.
    fn settle_slot(&mut self, slot_index: usize, kind: TerminalKind) {
        let slot = &mut self.slots[slot_index];
        slot.cancel_flag = None;
        slot.prev = None;
        slot.next = None;
        slot.job = None;
        if slot.generation >= self.max_slot_generation {
            slot.state = SlotState::Retired;
            slot.next_free = None;
            self.stats.retired_slots += 1;
        } else {
            slot.state = SlotState::Free;
            slot.next_free = self.free_head;
            self.free_head = Some(slot_index);
        }

        self.stats.pending = self.stats.pending.saturating_sub(1);
        match kind {
            TerminalKind::QueuedCancelled => {
                self.stats.cancelled = self.stats.cancelled.saturating_add(1);
            }
            TerminalKind::Executed {
                elapsed_micros,
                outcome,
            } => {
                self.stats.running = false;
                self.stats.compute_micros =
                    self.stats.compute_micros.saturating_add(elapsed_micros);
                self.stats.completed = self.stats.completed.saturating_add(1);
                match outcome {
                    ExecutedOutcome::Ok => {}
                    ExecutedOutcome::Cancelled => {
                        self.stats.cancelled = self.stats.cancelled.saturating_add(1);
                    }
                    ExecutedOutcome::Failed => {
                        self.stats.failed = self.stats.failed.saturating_add(1);
                    }
                }
            }
            TerminalKind::WorkerTerminated => {
                self.stats.failed = self.stats.failed.saturating_add(1);
            }
        }
    }
}

struct Shared {
    queue: Mutex<QueueState>,
    wake_worker: Condvar,
    changed: Notify,
    budget: Arc<ProcessBudget>,
    worker_budget_idx: Option<usize>,
    settled_undelivered: Arc<AtomicUsize>,
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

struct WorkerExitGuard<'a> {
    state: &'a Arc<Shared>,
}

impl Drop for WorkerExitGuard<'_> {
    /// 线程异常退出时关闭准入、排空已排队槽位并唤醒 drain 与主循环，防止停机或热更等到超时。
    /// On abnormal worker exit, closes admission, drains queued slots, and wakes drain and the main loop so shutdown/hotfix never stalls until deadline.
    fn drop(&mut self) {
        let (was_accepting, was_running, drained_jobs) = {
            let mut queue = lock_unpoisoned(&self.state.queue);
            let was_accepting = std::mem::replace(&mut queue.stats.accepting, false);
            let was_running = std::mem::replace(&mut queue.stats.running, false);
            let mut drained_jobs = Vec::with_capacity(queue.queued_count);
            while let Some(slot_index) = queue.fifo_head {
                queue.unlink_fifo(slot_index);
                if let Some(job) = queue.slots[slot_index].job.take() {
                    let undelivered =
                        UndeliveredToken::new(Arc::clone(&self.state.settled_undelivered));
                    drained_jobs.push((job, undelivered));
                }
                queue.settle_slot(slot_index, TerminalKind::WorkerTerminated);
            }
            (was_accepting, was_running, drained_jobs)
        };
        let drained_count = drained_jobs.len();
        for (job, undelivered) in drained_jobs {
            // 释放输入缓冲区与输入字节预算后，再向结果通道发送线程终止错误。
            // Release input payload and byte budget before sending the termination error.
            let SlotJob {
                payload,
                input_lease,
                reply,
                ..
            } = job;
            drop(payload);
            drop(input_lease);
            reply.send_terminated(undelivered);
        }
        if drained_count > 0 || was_running || was_accepting {
            crate::host_wake::notify_async_result();
            self.state.changed.notify_waiters();
        }
    }
}

struct JobGuard<'a> {
    state: &'a Arc<Shared>,
    slot_index: usize,
    started: Instant,
    input_lease: Option<InputByteLease>,
    reply: Option<JobReply>,
    result: Option<JobOutcome>,
}

impl JobGuard<'_> {
    /// 存入计算结果并交由 Drop 统一结算槽位、统计、回传结果与唤醒主循环。
    /// Stores the compute result and lets Drop settle slot state, stats, reply delivery, and loop wakeup once.
    fn finish(mut self, result: JobOutcome) {
        self.result = Some(result);
    }
}

impl Drop for JobGuard<'_> {
    /// 统一释放输入租约、结算槽位与统计、交付结果并唤醒等待方；即使自定义 panic payload 二次 panic 也会按 panic 结算。
    /// Releases input lease, settles slot and stats, delivers the reply, and wakes waiters once even if a custom panic payload panics during drop.
    fn drop(&mut self) {
        drop(self.input_lease.take());
        let outcome = self.result.take();
        let executed = outcome
            .as_ref()
            .map(JobOutcome::executed_outcome)
            .unwrap_or(ExecutedOutcome::Failed);
        let elapsed_micros = self.started.elapsed().as_micros() as u64;
        // 先递增待交付计数再释放计算槽位，确保 pending() 在状态交接瞬间不会出现归零空窗。
        // Increment undelivered count before settling the compute slot so pending() never dips to 0 during handoff.
        let undelivered = self
            .reply
            .is_some()
            .then(|| UndeliveredToken::new(Arc::clone(&self.state.settled_undelivered)));
        {
            let mut queue = lock_unpoisoned(&self.state.queue);
            queue.settle_slot(
                self.slot_index,
                TerminalKind::Executed {
                    elapsed_micros,
                    outcome: executed,
                },
            );
        }
        if let (Some(reply), Some(undelivered)) = (self.reply.take(), undelivered) {
            match outcome {
                Some(result) => reply.send_outcome(result, undelivered),
                None => reply.send_panicked(undelivered),
            }
        }
        // 结果已可取后再叫醒主循环，空闲 Process 无需等到下一个 idle tick。
        // Wake the loop only after the result is observable so an idle Process need not wait for the next idle tick.
        crate::host_wake::notify_async_result();
        self.state.changed.notify_waiters();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerMode {
    Text,
    Binary,
}

struct Worker {
    host_instance_id: u64,
    worker_id: u32,
    mode: WorkerMode,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    shared: Arc<Shared>,
    max_input_bytes: usize,
}

impl Drop for Worker {
    /// 销毁 Worker 时关闭准入并唤醒线程退出，防止未显式 drain 时线程滞留。
    /// Closes admission and wakes the worker thread on drop so it exits cleanly even without an explicit drain.
    fn drop(&mut self) {
        self.stop_admission();
    }
}

impl Worker {
    /// 创建兼容旧模块的传统字符串 Worker。 / Creates a legacy string Worker compatible with existing modules.
    #[cfg(test)]
    fn new(spec: WorkerSpec) -> std::io::Result<Self> {
        let budget = Arc::new(ProcessBudget::new(ProcessBudgetConfig::default()));
        Self::spawn_inner(
            0,
            0,
            spec.name,
            spec.capacity,
            spec.max_input_bytes,
            spec.max_output_bytes,
            u32::MAX,
            ComputeKind::Text(spec.compute),
            budget,
            None,
            Arc::new(AtomicUsize::new(0)),
        )
    }

    /// 在指定 Registry 上下文中创建字符串 Worker。 / Creates a string Worker bound to a Registry context.
    fn new_text_in_registry(
        host_instance_id: u64,
        worker_id: u32,
        spec: WorkerSpec,
        budget: Arc<ProcessBudget>,
        settled_undelivered: Arc<AtomicUsize>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(
            host_instance_id,
            worker_id,
            spec.name,
            spec.capacity,
            spec.max_input_bytes,
            spec.max_output_bytes,
            u32::MAX,
            ComputeKind::Text(spec.compute),
            budget,
            None,
            settled_undelivered,
        )
    }

    /// 在指定 Registry 上下文中创建二进制 v2 Worker。 / Creates a binary v2 Worker bound to a Registry context.
    #[allow(clippy::too_many_arguments)]
    fn new_binary_in_registry(
        host_instance_id: u64,
        worker_id: u32,
        spec: BinaryWorkerSpec,
        budget: Arc<ProcessBudget>,
        worker_budget_idx: usize,
        max_slot_generation: u32,
        settled_undelivered: Arc<AtomicUsize>,
    ) -> std::io::Result<Self> {
        Self::spawn_inner(
            host_instance_id,
            worker_id,
            spec.name,
            spec.capacity,
            spec.max_input_bytes,
            spec.max_output_bytes,
            max_slot_generation,
            ComputeKind::Binary(spec.compute),
            budget,
            Some(worker_budget_idx),
            settled_undelivered,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inner(
        host_instance_id: u64,
        worker_id: u32,
        name: &'static str,
        capacity: usize,
        max_input_bytes: usize,
        max_output_bytes: usize,
        max_slot_generation: u32,
        compute: ComputeKind,
        budget: Arc<ProcessBudget>,
        worker_budget_idx: Option<usize>,
        settled_undelivered: Arc<AtomicUsize>,
    ) -> std::io::Result<Self> {
        let mode = match compute {
            ComputeKind::Text(_) => WorkerMode::Text,
            ComputeKind::Binary(_) => WorkerMode::Binary,
        };
        let shared = Arc::new(Shared {
            queue: Mutex::new(QueueState::new(capacity, max_slot_generation)),
            wake_worker: Condvar::new(),
            changed: Notify::new(),
            budget,
            worker_budget_idx,
            settled_undelivered,
        });
        let state = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name(format!("native:{name}"))
            .spawn(move || {
                let _exit_guard = WorkerExitGuard { state: &state };
                loop {
                    let dequeued = {
                        let mut queue = lock_unpoisoned(&state.queue);
                        loop {
                            if let Some(item) = queue.pop_fifo_for_running() {
                                break Some(item);
                            }
                            if !queue.stats.accepting {
                                break None;
                            }
                            queue = state
                                .wake_worker
                                .wait(queue)
                                .unwrap_or_else(|error| error.into_inner());
                        }
                    };
                    let Some((slot_index, job)) = dequeued else {
                        break;
                    };
                    let started = Instant::now();
                    let SlotJob {
                        payload,
                        input_lease,
                        cancel_flag,
                        reply,
                        ..
                    } = job;
                    let mut job_guard = JobGuard {
                        state: &state,
                        slot_index,
                        started,
                        input_lease,
                        reply: Some(reply),
                        result: None,
                    };
                    match (&compute, payload) {
                        (ComputeKind::Text(func), JobPayload::Text(input)) => {
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    // 业务错误也会跨V8边界；超限用固定诊断替换，panic诊断保持独立。
                                    // Compute errors also cross V8; replace oversized values with fixed diagnostics, preserving panic diagnostics.
                                    match func(input) {
                                        Ok(output) if output.len() > max_output_bytes => {
                                            Err("native worker output too large".into())
                                        }
                                        Err(error) if error.len() > max_output_bytes => {
                                            Err("native worker error too large".into())
                                        }
                                        result => result,
                                    }
                                }))
                                .unwrap_or_else(|_| {
                                    Err("native worker computation panicked".into())
                                });
                            job_guard.finish(JobOutcome::Text(result));
                        }
                        (ComputeKind::Binary(func), JobPayload::Binary { bytes, op_id }) => {
                            // 先按 max_output_bytes 预留输出峰值额度，避免计算闭包在预算不足时盲目分配；
                            // 完成后收缩到实际 output.len()，错误或 panic 时由 RAII 立即归还全部预留。
                            // Pre-reserve `max_output_bytes` before running the compute closure so peak allocations stay within budget;
                            // shrink to actual `output.len()` on success, or release in full on error/panic via RAII.
                            let mut pre_reserved_output =
                                if let Some(budget_idx) = state.worker_budget_idx {
                                    match state
                                        .budget
                                        .try_reserve_output(budget_idx, max_output_bytes)
                                    {
                                        Ok(lease) => Some(lease),
                                        Err(()) => {
                                            drop(bytes);
                                            drop(job_guard.input_lease.take());
                                            job_guard.finish(JobOutcome::Binary {
                                                outcome: Err(WorkerError::output_too_large(
                                                    "native worker output byte budget exceeded",
                                                )),
                                                output_lease: None,
                                                executed: ExecutedOutcome::Failed,
                                            });
                                            continue;
                                        }
                                    }
                                } else {
                                    None
                                };
                            let cx = WorkerContext {
                                cancelled: cancel_flag,
                            };
                            let raw_result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    func(bytes, &cx)
                                }));
                            // 计算函数已消费并释放输入缓冲区，先归还输入字节预算，再按结果收缩或释放输出预留。
                            // Input buffer has been consumed and dropped; release input byte lease before shrinking or releasing the output reservation.
                            drop(job_guard.input_lease.take());
                            let outcome = match raw_result {
                                Err(_) => {
                                    drop(pre_reserved_output);
                                    JobOutcome::Binary {
                                        outcome: Err(WorkerError::computation_panicked()),
                                        output_lease: None,
                                        executed: ExecutedOutcome::Failed,
                                    }
                                }
                                Ok(Err(error)) => {
                                    drop(pre_reserved_output);
                                    if error.code == WorkerErrorCode::Cancelled {
                                        JobOutcome::Binary {
                                            outcome: Err(WorkerError::cancelled()),
                                            output_lease: None,
                                            executed: ExecutedOutcome::Cancelled,
                                        }
                                    } else if error.message.len() > max_output_bytes {
                                        JobOutcome::Binary {
                                            outcome: Err(WorkerError::output_too_large(
                                                "native worker error too large",
                                            )),
                                            output_lease: None,
                                            executed: ExecutedOutcome::Failed,
                                        }
                                    } else {
                                        JobOutcome::Binary {
                                            outcome: Err(error.bounded()),
                                            output_lease: None,
                                            executed: ExecutedOutcome::Failed,
                                        }
                                    }
                                }
                                Ok(Ok(output)) => {
                                    if output.len() > max_output_bytes {
                                        drop(output);
                                        drop(pre_reserved_output);
                                        JobOutcome::Binary {
                                            outcome: Err(WorkerError::output_too_large(
                                                "native worker output too large",
                                            )),
                                            output_lease: None,
                                            executed: ExecutedOutcome::Failed,
                                        }
                                    } else if let Err(frame_error) =
                                        decode_frame(&output, BINARY_FLAG_RESPONSE, Some(op_id))
                                    {
                                        drop(output);
                                        drop(pre_reserved_output);
                                        JobOutcome::Binary {
                                            outcome: Err(frame_error),
                                            output_lease: None,
                                            executed: ExecutedOutcome::Failed,
                                        }
                                    } else {
                                        if let Some(lease) = pre_reserved_output.as_mut() {
                                            lease.shrink_to(output.len());
                                        }
                                        JobOutcome::Binary {
                                            outcome: Ok(output),
                                            output_lease: pre_reserved_output,
                                            executed: ExecutedOutcome::Ok,
                                        }
                                    }
                                }
                            };
                            job_guard.finish(outcome);
                        }
                        _ => unreachable!("mismatched worker compute kind and payload"),
                    }
                }
            })?;
        Ok(Self {
            host_instance_id,
            worker_id,
            mode,
            thread: Mutex::new(Some(thread)),
            shared,
            max_input_bytes,
        })
    }

    /// 准入与计数在同一锁内；调用方丢弃接收端不取消任务。 / Atomically admits and counts jobs; dropping the reply does not cancel work.
    fn submit(&self, input: String) -> Result<oneshot::Receiver<DeliveredTextResult>, String> {
        if self.mode != WorkerMode::Text {
            return Err("native worker requires binary call".into());
        }
        let receiver = {
            let mut queue = lock_unpoisoned(&self.shared.queue);
            let error = if !queue.stats.accepting {
                Some("native worker draining")
            } else if input.len() > self.max_input_bytes {
                Some("native worker input too large")
            } else if queue.free_head.is_none() {
                if queue.stats.retired_slots == queue.slots.len() {
                    Some("native worker unavailable")
                } else {
                    Some("native worker overloaded")
                }
            } else {
                None
            };
            if let Some(error) = error {
                queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                return Err(error.into());
            }
            let (reply, receiver) = oneshot::channel();
            queue
                .alloc_and_push_fifo(
                    self.host_instance_id,
                    self.worker_id,
                    SlotJob {
                        payload: JobPayload::Text(input),
                        enqueued: Instant::now(),
                        input_lease: None,
                        cancel_flag: Arc::new(AtomicBool::new(false)),
                        reply: JobReply::Text(reply),
                    },
                )
                .map_err(|err| err.message)?;
            receiver
        };
        self.shared.wake_worker.notify_one();
        Ok(receiver)
    }

    /// 二进制同步提交：先测长、校验 v2 请求帧、申请两级预算，再复制到自有 Vec 并入队。
    /// Synchronous binary submission: validates limits and v2 request header and reserves budgets before copying into an owned Vec and enqueueing.
    fn submit_binary(
        &self,
        input: &[u8],
    ) -> Result<(TaskHandle, PendingBinaryDelivery), WorkerError> {
        if self.mode != WorkerMode::Binary {
            return Err(WorkerError::invalid_argument(
                "native worker does not support binary protocol",
            ));
        }
        let budget_idx = self
            .shared
            .worker_budget_idx
            .ok_or_else(|| WorkerError::unavailable("native worker budget unavailable"))?;

        // 第一阶段：锁内只做 O(1) 准入校验与预算申请，绝不拷贝输入切片。
        // Phase 1: O(1) admission checks and budget reservation under lock without copying the input slice.
        let (op_id, input_lease, delivery_lease) = {
            let mut queue = lock_unpoisoned(&self.shared.queue);
            if !queue.stats.accepting {
                queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                return Err(WorkerError::draining());
            }
            if input.len() > self.max_input_bytes {
                queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                return Err(WorkerError::input_too_large());
            }
            let (header, _) = match decode_frame(input, BINARY_FLAG_REQUEST, None) {
                Ok(parsed) => parsed,
                Err(error) => {
                    queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                    return Err(error);
                }
            };
            if queue.free_head.is_none() {
                queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                if queue.stats.retired_slots == queue.slots.len() {
                    return Err(WorkerError::unavailable("native worker slots exhausted"));
                }
                return Err(WorkerError::overloaded("native worker overloaded"));
            }
            let Ok((input_lease, delivery_lease)) = self
                .shared
                .budget
                .try_reserve_submission(budget_idx, input.len())
            else {
                queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                return Err(WorkerError::overloaded(
                    "native worker byte or pending delivery budget exceeded",
                ));
            };
            (header.op_id, input_lease, delivery_lease)
        };

        // 第二阶段：在锁外把输入复制到 Rust 自有缓冲；若后续并发竞态导致入队失败，在锁外回滚全部 RAII 租约。
        // Phase 2: copy input into an owned Vec outside locks; drop owned buffer and RAII leases outside lock on any concurrent race.
        let owned_input = input.to_vec();
        let (reply, receiver) = oneshot::channel();
        let mut rollback: Option<(Vec<u8>, InputByteLease, DeliveryLease)> = None;
        let enqueue_result = {
            let mut queue = lock_unpoisoned(&self.shared.queue);
            if !queue.stats.accepting {
                queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                rollback = Some((owned_input, input_lease, delivery_lease));
                Err(WorkerError::draining())
            } else if queue.free_head.is_none() {
                queue.stats.rejected = queue.stats.rejected.saturating_add(1);
                let err = if queue.stats.retired_slots == queue.slots.len() {
                    WorkerError::unavailable("native worker slots exhausted")
                } else {
                    WorkerError::overloaded("native worker overloaded")
                };
                rollback = Some((owned_input, input_lease, delivery_lease));
                Err(err)
            } else {
                let handle = queue.alloc_and_push_fifo(
                    self.host_instance_id,
                    self.worker_id,
                    SlotJob {
                        payload: JobPayload::Binary {
                            bytes: owned_input,
                            op_id,
                        },
                        enqueued: Instant::now(),
                        input_lease: Some(input_lease),
                        cancel_flag: Arc::new(AtomicBool::new(false)),
                        reply: JobReply::Binary(reply),
                    },
                )?;
                Ok((handle, delivery_lease))
            }
        };
        drop(rollback);
        let (handle, delivery_lease) = enqueue_result?;
        self.shared.wake_worker.notify_one();
        Ok((
            handle,
            PendingBinaryDelivery {
                receiver,
                delivery_lease,
            },
        ))
    }

    /// 按句柄撤单：排队中当场摘链释放输入与名额并返回 Removed；运行中置协作标志并返回 Requested；其余返回 TooLate。
    /// Cancels by handle: removes queued work immediately (Removed), flags running work cooperatively (Requested), or returns TooLate.
    fn cancel(&self, handle: TaskHandle) -> CancelAck {
        self.cancel_inner(handle, true)
    }

    /// 仅在任务仍在队列时撤回；供 JS 包装失败安全释放路径使用，不向运行中任务注入额外取消信号。
    /// Withdraws only if still queued; used by JS wrapper failure release without injecting cancellation into already-running compute.
    fn cancel_if_queued(&self, handle: TaskHandle) -> CancelAck {
        self.cancel_inner(handle, false)
    }

    fn cancel_inner(&self, handle: TaskHandle, signal_running: bool) -> CancelAck {
        if handle.host_instance_id != self.host_instance_id
            || handle.worker_id != self.worker_id
            || handle.slot_generation == 0
        {
            return CancelAck::TooLate;
        }
        let slot_index = handle.slot_index as usize;
        let removed_job = {
            let mut queue = lock_unpoisoned(&self.shared.queue);
            let Some(slot) = queue.slots.get(slot_index) else {
                return CancelAck::TooLate;
            };
            if slot.generation != handle.slot_generation {
                return CancelAck::TooLate;
            }
            match slot.state {
                SlotState::Queued => {
                    let undelivered =
                        UndeliveredToken::new(Arc::clone(&self.shared.settled_undelivered));
                    queue.unlink_fifo(slot_index);
                    let job = queue.slots[slot_index]
                        .job
                        .take()
                        .expect("queued slot must hold a job");
                    queue.settle_slot(slot_index, TerminalKind::QueuedCancelled);
                    Some((job, undelivered))
                }
                SlotState::Running => {
                    if signal_running && let Some(flag) = slot.cancel_flag.as_ref() {
                        flag.store(true, Ordering::Release);
                    }
                    return if signal_running {
                        CancelAck::Requested
                    } else {
                        CancelAck::TooLate
                    };
                }
                SlotState::Free | SlotState::Retired => return CancelAck::TooLate,
            }
        };
        if let Some((job, undelivered)) = removed_job {
            // 锁外立即释放输入缓冲与输入字节预算，并以 Cancelled 结算结果通道，再唤醒主循环与 drain。
            // Release input buffer and input byte budget outside lock, settle reply with Cancelled, then wake loop and drain.
            let SlotJob {
                payload,
                input_lease,
                reply,
                ..
            } = job;
            drop(payload);
            drop(input_lease);
            reply.send_cancelled(undelivered);
            crate::host_wake::notify_async_result();
            self.shared.changed.notify_waiters();
            return CancelAck::Removed;
        }
        CancelAck::TooLate
    }

    /// 采样包含实时字节预算与待交付数的 Worker 统计快照。
    /// Samples a Worker stats snapshot including live byte budget and pending-delivery counts.
    fn stats(&self) -> Stats {
        let mut stats = lock_unpoisoned(&self.shared.queue).stats.clone();
        if let Some(budget_idx) = self.shared.worker_budget_idx {
            let (in_flight_bytes, pending_deliveries) = self.shared.budget.worker_usage(budget_idx);
            stats.in_flight_bytes = in_flight_bytes;
            stats.pending_deliveries = pending_deliveries;
        }
        stats
    }

    /// 排空不可逆，接收端超时不能重新打开准入。 / Drain is irreversible; caller timeout cannot reopen admission.
    fn stop_admission(&self) {
        {
            let mut queue = lock_unpoisoned(&self.shared.queue);
            queue.stats.accepting = false;
        }
        self.shared.wake_worker.notify_all();
        self.shared.changed.notify_waiters();
    }

    /// 只 join 已退出线程，超时路径绝不无限阻塞 V8。 / Joins only exited threads and never blocks V8 indefinitely on a timeout path.
    fn exited(&self) -> bool {
        let mut thread = lock_unpoisoned(&self.thread);
        if thread.as_ref().is_some_and(|thread| !thread.is_finished()) {
            return false;
        }
        if let Some(thread) = thread.take() {
            let _ = thread.join();
        }
        true
    }

    /// 先注册通知再检查计数，避免最后一个任务完成时丢失唤醒。 / Registers notification before checking counts to avoid lost completion wakeups.
    async fn drain(&self) {
        self.stop_admission();
        loop {
            let notified = self.shared.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if lock_unpoisoned(&self.shared.queue).stats.pending == 0 {
                break;
            }
            notified.await;
        }
        while !self.exited() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }
}

/// Native Worker 在途工作的无重叠分项快照；将排队、执行中、已结算待交付 V8、活跃排空与未退出线程清晰分离。
/// Non-overlapping breakdown of active Native Worker work separating queued, running, awaiting V8 delivery, active drains, and stopping threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub(crate) struct PendingWorkBreakdown {
    /// 正在各 Worker FIFO 队列中排队等待执行的任务数（与 `running`、`awaiting_delivery` 互斥）。
    /// Jobs queued in worker FIFOs awaiting execution (disjoint from `running` and `awaiting_delivery`).
    pub queued: usize,
    /// 正在 Worker 线程中执行计算的任务数（与 `queued`、`awaiting_delivery` 互斥）。
    /// Jobs currently executing on worker threads (disjoint from `queued` and `awaiting_delivery`).
    pub running: usize,
    /// 已脱离计算槽位但尚未交付 V8（或尚未由调用方取走/释放）的结果数（与 `queued`、`running` 互斥）。
    /// Settled job results not yet delivered to V8 or released by callers (disjoint from `queued` and `running`).
    pub awaiting_delivery: usize,
    /// 尚未交付完成的 `op_native_worker_drain` 异步调用数（与业务计算任务互斥）。
    /// In-flight `op_native_worker_drain` async ops awaiting completion delivery (disjoint from compute/delivery jobs).
    pub active_drains: usize,
    /// 已关闭准入但操作系统线程尚未退出的 Worker 数量。
    /// Stopped workers whose OS thread has not yet exited.
    pub stopping_threads: usize,
}

#[allow(dead_code)]
impl PendingWorkBreakdown {
    /// 返回无重叠的在途工作总数。 / Returns the non-overlapping total of active work items.
    pub const fn total(&self) -> usize {
        self.queued
            + self.running
            + self.awaiting_delivery
            + self.active_drains
            + self.stopping_threads
    }

    /// 返回是否仍存在尚未完成计算、尚未交付 V8 或尚未退出的工作。
    /// Returns whether any compute, V8 delivery, drain, or thread exit is still pending.
    pub const fn has_pending(&self) -> bool {
        self.total() > 0
    }
}

struct DeliveryMetricsState {
    active_drains: AtomicUsize,
    installed: AtomicBool,
}

impl Default for DeliveryMetricsState {
    fn default() -> Self {
        Self {
            active_drains: AtomicUsize::new(0),
            installed: AtomicBool::new(false),
        }
    }
}

/// 进程级 Native Worker 注册表；统一管理传统字符串 Worker、二进制 v2 Worker、交付槽与预算屏障。
/// Process-wide Native Worker registry owning legacy string workers, binary v2 workers, pending deliveries, and budget barriers.
pub(crate) struct Registry {
    host_instance_id: u64,
    workers: BTreeMap<String, Arc<Worker>>,
    workers_by_id: HashMap<u32, Arc<Worker>>,
    budget: Arc<ProcessBudget>,
    pending_deliveries: Mutex<HashMap<TaskHandle, PendingBinaryDelivery>>,
    settled_undelivered: Arc<AtomicUsize>,
    delivery_metrics: Arc<DeliveryMetricsState>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            host_instance_id: NEXT_HOST_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            workers: BTreeMap::new(),
            workers_by_id: HashMap::new(),
            budget: Arc::new(ProcessBudget::new(ProcessBudgetConfig::default())),
            pending_deliveries: Mutex::new(HashMap::new()),
            settled_undelivered: Arc::new(AtomicUsize::new(0)),
            delivery_metrics: Arc::new(DeliveryMetricsState::default()),
        }
    }
}

impl Registry {
    /// 启动期创建固定字符串 Worker 清单，重复身份失败；保持与旧模块 100% 兼容。
    /// Creates an immutable startup catalog of legacy string workers and rejects duplicate identities.
    pub fn new(specs: Vec<WorkerSpec>) -> anyhow::Result<Self> {
        Self::new_with_binary(specs, Vec::new(), ProcessBudgetConfig::default())
    }

    /// 启动期同时创建字符串与二进制 v2 Worker 清单及进程级预算上限。
    /// Creates a startup catalog containing both string and binary v2 workers under a shared process budget.
    pub fn new_with_binary(
        text_specs: Vec<WorkerSpec>,
        binary_specs: Vec<BinaryWorkerSpec>,
        budget_config: ProcessBudgetConfig,
    ) -> anyhow::Result<Self> {
        Self::new_with_binary_and_gen_limit(text_specs, binary_specs, budget_config, u32::MAX)
    }

    fn new_with_binary_and_gen_limit(
        text_specs: Vec<WorkerSpec>,
        binary_specs: Vec<BinaryWorkerSpec>,
        budget_config: ProcessBudgetConfig,
        max_slot_generation: u32,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            budget_config.max_in_flight_bytes > 0 && budget_config.max_pending_deliveries > 0,
            "invalid native worker process budget"
        );
        anyhow::ensure!(
            max_slot_generation > 0,
            "invalid native worker max slot generation"
        );
        let host_instance_id = NEXT_HOST_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        let budget = Arc::new(ProcessBudget::new(budget_config));
        let settled_undelivered = Arc::new(AtomicUsize::new(0));
        let mut workers = BTreeMap::new();
        let mut workers_by_id = HashMap::new();
        let mut next_worker_id = 1u32;

        for spec in text_specs {
            anyhow::ensure!(
                spec.capacity > 0 && spec.max_input_bytes > 0 && spec.max_output_bytes > 0,
                "invalid native worker limits"
            );
            let name = spec.name.to_string();
            anyhow::ensure!(
                !workers.contains_key(&name),
                "duplicate native worker: {name}"
            );
            let worker_id = next_worker_id;
            next_worker_id = next_worker_id
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("too many native workers"))?;
            let worker = Arc::new(Worker::new_text_in_registry(
                host_instance_id,
                worker_id,
                spec,
                Arc::clone(&budget),
                Arc::clone(&settled_undelivered),
            )?);
            workers.insert(name, Arc::clone(&worker));
            workers_by_id.insert(worker_id, worker);
        }

        for spec in binary_specs {
            anyhow::ensure!(
                spec.capacity > 0
                    && spec.max_input_bytes >= BINARY_FRAME_HEADER_BYTES
                    && spec.max_output_bytes >= BINARY_FRAME_HEADER_BYTES
                    && spec.max_in_flight_bytes > 0
                    && spec.max_pending_deliveries > 0,
                "invalid binary native worker limits"
            );
            let name = spec.name.to_string();
            anyhow::ensure!(
                !workers.contains_key(&name),
                "duplicate native worker: {name}"
            );
            let worker_id = next_worker_id;
            next_worker_id = next_worker_id
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("too many native workers"))?;
            let budget_idx =
                budget.register_worker(spec.max_in_flight_bytes, spec.max_pending_deliveries);
            let worker = Arc::new(Worker::new_binary_in_registry(
                host_instance_id,
                worker_id,
                spec,
                Arc::clone(&budget),
                budget_idx,
                max_slot_generation,
                Arc::clone(&settled_undelivered),
            )?);
            workers.insert(name, Arc::clone(&worker));
            workers_by_id.insert(worker_id, worker);
        }

        Ok(Self {
            host_instance_id,
            workers,
            workers_by_id,
            budget,
            pending_deliveries: Mutex::new(HashMap::new()),
            settled_undelivered,
            delivery_metrics: Arc::new(DeliveryMetricsState::default()),
        })
    }

    /// 返回当前宿主实例代次。 / Returns the unique host instance generation id of this Registry.
    #[allow(dead_code)]
    pub fn host_instance_id(&self) -> u64 {
        self.host_instance_id
    }

    /// 返回无重叠的在途工作分项快照，区分排队、执行中、已结算待交付、活跃排空与未退出线程。
    /// Returns a non-overlapping breakdown of active work across queued, running, awaiting delivery, active drains, and stopping threads.
    pub fn pending_breakdown(&self) -> PendingWorkBreakdown {
        let mut queued = 0usize;
        let mut running = 0usize;
        let mut stopping_threads = 0usize;
        for worker in self.workers.values() {
            let (worker_queued, worker_running, accepting) = {
                let queue = lock_unpoisoned(&worker.shared.queue);
                (
                    queue.queued_count,
                    usize::from(queue.stats.running),
                    queue.stats.accepting,
                )
            };
            queued += worker_queued;
            running += worker_running;
            stopping_threads += usize::from(!accepting && !worker.exited());
        }
        PendingWorkBreakdown {
            queued,
            running,
            awaiting_delivery: self.settled_undelivered.load(Ordering::Acquire),
            active_drains: self.delivery_metrics.active_drains.load(Ordering::Acquire),
            stopping_threads,
        }
    }

    /// 返回无重叠的在途工作总数（排队 + 运行中 + 已结算待交付 V8 + 活跃排空 + 停止中未退出线程）。
    /// Returns the non-overlapping total of active work (queued + running + awaiting V8 delivery + active drains + stopping threads).
    pub fn pending(&self) -> usize {
        self.pending_breakdown().total()
    }

    /// 返回是否仍有未完成计算、未交付 V8 结果或未退出线程（供热更/停机屏障判断）。
    /// Returns whether any compute, V8 delivery, drain, or worker thread exit is still pending (for hotfix/shutdown barriers).
    #[allow(dead_code)]
    pub fn has_pending(&self) -> bool {
        self.pending_breakdown().has_pending()
    }

    /// 停机先关闭所有 worker 准入，已准入任务继续。 / Stops admission before shutdown while accepted work continues.
    pub fn stop_admission(&self) {
        for worker in self.workers.values() {
            worker.stop_admission();
        }
    }

    /// 固定名称指标进入宿主采样，不使用请求 ID 作为标签。 / Samples fixed worker names without request-ID label cardinality.
    pub fn snapshot(&self) -> Vec<(String, Stats)> {
        self.workers
            .iter()
            .map(|(name, worker)| (name.clone(), worker.stats()))
            .collect()
    }

    /// 返回进程级在途字节与待交付预算快照。 / Returns the process-wide in-flight byte and pending-delivery budget snapshot.
    #[allow(dead_code)]
    pub fn budget_snapshot(&self) -> ProcessBudgetSnapshot {
        self.budget.snapshot()
    }

    /// 从 Rust 侧直接提交二进制 v2 任务，返回带预算租约的任务结果句柄。
    /// Submits a binary v2 task directly from Rust and returns a task handle holding its delivery lease.
    #[allow(dead_code)]
    pub fn submit_binary(&self, name: &str, input: &[u8]) -> Result<BinaryTaskHandle, WorkerError> {
        let worker = self
            .workers
            .get(name)
            .ok_or_else(|| WorkerError::unavailable("unknown native worker"))?;
        let (handle, pending) = worker.submit_binary(input)?;
        Ok(BinaryTaskHandle {
            handle,
            receiver: pending.receiver,
            _delivery_lease: pending.delivery_lease,
        })
    }

    /// 按任务句柄取消指定任务；跨实例、跨 Worker 或过期句柄一律返回 TooLate。
    /// Cancels a task by handle; cross-instance, cross-worker, or stale handles always return TooLate.
    pub fn cancel(&self, handle: TaskHandle) -> CancelAck {
        if handle.host_instance_id != self.host_instance_id {
            return CancelAck::TooLate;
        }
        let Some(worker) = self.workers_by_id.get(&handle.worker_id) else {
            return CancelAck::TooLate;
        };
        worker.cancel(handle)
    }

    /// 供 V8 同步提交 op 使用：提交任务并把待交付接收槽登记到注册表。
    /// Used by the V8 synchronous submit op: submits the job and installs its delivery slot in the registry.
    fn submit_binary_for_v8(&self, name: &str, input: &[u8]) -> Result<TaskHandle, WorkerError> {
        let worker = self
            .workers
            .get(name)
            .ok_or_else(|| WorkerError::unavailable("unknown native worker"))?;
        let (handle, pending) = worker.submit_binary(input)?;
        lock_unpoisoned(&self.pending_deliveries).insert(handle, pending);
        Ok(handle)
    }

    /// 取出已登记的 V8 待交付接收槽；句柄不属于本实例或已被取走时返回参数错误。
    /// Takes a registered V8 pending delivery slot; rejects wrong-instance or already-consumed handles.
    fn take_pending_delivery(
        &self,
        handle: TaskHandle,
    ) -> Result<PendingBinaryDelivery, WorkerError> {
        if handle.host_instance_id != self.host_instance_id {
            return Err(WorkerError::invalid_argument(
                "native worker task handle belongs to another host instance",
            ));
        }
        lock_unpoisoned(&self.pending_deliveries)
            .remove(&handle)
            .ok_or_else(|| {
                WorkerError::invalid_argument(
                    "unknown or already awaited native worker task handle",
                )
            })
    }

    /// 安全释放尚未 await 的二进制句柄：仍在队列则立即撤回，否则放弃接收端以回收预算。
    /// Safely releases an un-awaited binary handle: withdraws if still queued, or drops the receiver to reclaim budgets.
    fn release_binary_for_v8(&self, handle: TaskHandle) -> bool {
        if handle.host_instance_id != self.host_instance_id {
            return false;
        }
        let pending = lock_unpoisoned(&self.pending_deliveries).remove(&handle);
        let Some(pending) = pending else {
            return false;
        };
        if let Some(worker) = self.workers_by_id.get(&handle.worker_id) {
            let _ = worker.cancel_if_queued(handle);
        }
        drop(pending);
        true
    }

    /// 追踪 `op_native_worker_drain` 异步交付生命周期；业务任务的每 Worker 交付预算则由 `GuardedBinaryDelivery`/`GuardedTextDelivery` 的 `ToV8` 精确按所属 `worker_idx` 归还。
    /// Tracks `op_native_worker_drain` V8 delivery lifetime; per-worker compute delivery budgets are released directly to their owning `worker_idx` via `GuardedBinaryDelivery`/`GuardedTextDelivery` `ToV8`.
    pub fn delivery_metrics(&self) -> deno_core::OpMetricsFactoryFn {
        let metrics = Arc::clone(&self.delivery_metrics);
        metrics.installed.store(true, Ordering::Release);
        Box::new(move |_, _, decl| {
            if decl.name != "op_native_worker_drain" {
                return None;
            }
            let metrics = Arc::clone(&metrics);
            Some(Rc::new(move |_, event, _| {
                if event == OpMetricsEvent::Dispatched {
                    metrics.active_drains.fetch_add(1, Ordering::AcqRel);
                } else {
                    metrics.active_drains.fetch_sub(1, Ordering::AcqRel);
                }
            }))
        })
    }
}

/// 只允许访问构建清单中的 worker。 / Resolves only workers declared in the build catalog.
fn lookup(state: &OpState, name: &str) -> Result<Arc<Worker>, JsErrorBox> {
    state
        .try_borrow::<Registry>()
        .and_then(|registry| registry.workers.get(name).cloned())
        .ok_or_else(|| JsErrorBox::generic("unknown native worker"))
}

#[op2]
async fn op_native_worker_call(
    state: Rc<RefCell<OpState>>,
    #[string] name: String,
    #[string] input: String,
) -> Result<GuardedTextDelivery, JsErrorBox> {
    let worker = lookup(&state.borrow(), &name)?;
    let reply = worker.submit(input).map_err(JsErrorBox::generic)?;
    let (outcome, undelivered) = match reply.await {
        Ok(DeliveredTextResult {
            outcome,
            undelivered,
        }) => (outcome.map_err(JsErrorBox::generic), Some(undelivered)),
        Err(_) => (Err(JsErrorBox::generic("native worker lost result")), None),
    };
    Ok(GuardedTextDelivery {
        outcome,
        undelivered,
    })
}

#[op2]
#[serde]
fn op_native_worker_submit_binary(
    state: &mut OpState,
    #[string] name: String,
    #[buffer] input: &[u8],
) -> Result<TaskHandle, JsErrorBox> {
    let registry = state
        .try_borrow::<Registry>()
        .ok_or_else(|| WorkerError::unavailable("unknown native worker").into_js_error())?;
    registry
        .submit_binary_for_v8(&name, input)
        .map_err(WorkerError::into_js_error)
}

#[op2]
async fn op_native_worker_await_binary(
    state: Rc<RefCell<OpState>>,
    #[serde] handle: TaskHandle,
) -> Result<GuardedBinaryDelivery, JsErrorBox> {
    let pending = {
        let borrowed = state.borrow();
        let registry = borrowed
            .try_borrow::<Registry>()
            .ok_or_else(|| WorkerError::unavailable("unknown native worker").into_js_error())?;
        registry
            .take_pending_delivery(handle)
            .map_err(WorkerError::into_js_error)?
    };
    let PendingBinaryDelivery {
        receiver,
        delivery_lease,
    } = pending;
    let (outcome, output_lease, undelivered) = match receiver.await {
        Ok(DeliveredBinaryResult {
            outcome,
            output_lease,
            undelivered,
        }) => match outcome {
            Ok(bytes) => (Ok(bytes.into()), output_lease, Some(undelivered)),
            Err(error) => (Err(error.into_js_error()), output_lease, Some(undelivered)),
        },
        Err(_) => (
            Err(WorkerError::unavailable("native worker lost result").into_js_error()),
            None,
            None,
        ),
    };
    Ok(GuardedBinaryDelivery {
        outcome,
        guard: Some(DeliveredBudgetGuard::new(
            delivery_lease,
            output_lease,
            undelivered,
        )),
    })
}

#[op2]
#[serde]
fn op_native_worker_cancel_binary(
    state: &mut OpState,
    #[serde] handle: TaskHandle,
) -> Result<CancelAck, JsErrorBox> {
    let Some(registry) = state.try_borrow::<Registry>() else {
        return Ok(CancelAck::TooLate);
    };
    Ok(registry.cancel(handle))
}

#[op2]
fn op_native_worker_release_binary(
    state: &mut OpState,
    #[serde] handle: TaskHandle,
) -> Result<bool, JsErrorBox> {
    let Some(registry) = state.try_borrow::<Registry>() else {
        return Ok(false);
    };
    Ok(registry.release_binary_for_v8(handle))
}

#[op2]
async fn op_native_worker_drain(
    state: Rc<RefCell<OpState>>,
    #[string] name: String,
) -> Result<(), JsErrorBox> {
    let worker = lookup(&state.borrow(), &name)?;
    worker.drain().await;
    Ok(())
}

#[op2]
#[serde]
fn op_native_worker_stats(
    state: &mut OpState,
    #[string] name: String,
) -> Result<Stats, JsErrorBox> {
    Ok(lookup(state, &name)?.stats())
}

deno_core::extension!(
    native_workers,
    ops = [
        op_native_worker_call,
        op_native_worker_submit_binary,
        op_native_worker_await_binary,
        op_native_worker_cancel_binary,
        op_native_worker_release_binary,
        op_native_worker_drain,
        op_native_worker_stats
    ],
    state = |state| {
        state.put(Registry::default());
    },
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, OnceLock};
    static GATE: OnceLock<(Mutex<bool>, std::sync::Condvar)> = OnceLock::new();

    fn compute(input: String) -> Result<String, String> {
        if input == "block" {
            let (lock, cv) = GATE.get_or_init(|| (Mutex::new(false), std::sync::Condvar::new()));
            let _guard = cv
                .wait_while(lock.lock().unwrap(), |released| !*released)
                .unwrap();
        }
        if input == "panic" {
            panic!("test computation panic");
        }
        Ok(input)
    }

    fn encode_score_request(op_id: u32, count: u32, data: &[u8]) -> Vec<u8> {
        let mut writer = BinaryFrameWriter::request(op_id, 1024).unwrap();
        writer.write_u32(count).unwrap();
        writer.write_bytes(data).unwrap();
        writer.finish().unwrap()
    }

    fn encode_u32_request(op_id: u32, value: u32) -> Vec<u8> {
        let mut writer = BinaryFrameWriter::request(op_id, 64).unwrap();
        writer.write_u32(value).unwrap();
        writer.finish().unwrap()
    }

    fn encode_u32_response(op_id: u32, value: u32) -> Vec<u8> {
        let mut writer = BinaryFrameWriter::response(op_id, 64).unwrap();
        writer.write_u32(value).unwrap();
        writer.finish().unwrap()
    }

    #[tokio::test]
    async fn capacity_cancellation_fifo_and_drain() {
        let worker = Worker::new(WorkerSpec {
            name: "test",
            capacity: 2,
            max_input_bytes: 8,
            max_output_bytes: 8,
            compute,
        })
        .unwrap();
        let first = worker.submit("block".into()).unwrap();
        drop(first);
        let second = worker.submit("next".into()).unwrap();
        assert!(
            worker
                .submit("full".into())
                .unwrap_err()
                .contains("overloaded")
        );
        assert_eq!(worker.stats().pending, 2);
        worker.stop_admission();
        assert!(
            worker
                .submit("closed".into())
                .unwrap_err()
                .contains("draining")
        );
        let (lock, cv) = GATE.get_or_init(|| (Mutex::new(false), std::sync::Condvar::new()));
        *lock.lock().unwrap() = true;
        cv.notify_all();
        assert_eq!(second.await.unwrap().outcome.unwrap(), "next");
        worker.drain().await;
        let stats = worker.stats();
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.completed, 2);
        assert!(!stats.accepting);
    }

    // 结果交给 oneshot 之后才叫醒主循环：每个叫醒到来时检查结果，直到结果可取。
    // The loop is woken after the oneshot holds the result: check the result on each wake until it is observable.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn finished_job_wakes_the_process_loop_after_its_result_is_observable() {
        let (_guard, _signal, wake) = crate::host_wake::install_for_test();
        let worker = Worker::new(WorkerSpec {
            name: "wake",
            capacity: 1,
            max_input_bytes: 8,
            max_output_bytes: 8,
            compute,
        })
        .unwrap();
        let mut reply = worker.submit("ok".into()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            wake.recv_timeout(remaining)
                .expect("a finished job must wake the process loop");
            if let Ok(result) = reply.try_recv() {
                assert_eq!(result.outcome.unwrap(), "ok");
                break;
            }
        }
        worker.drain().await;
    }

    #[tokio::test]
    async fn rejects_size_and_recovers_from_computation_panic() {
        let worker = Worker::new(WorkerSpec {
            name: "errors",
            capacity: 1,
            max_input_bytes: 8,
            max_output_bytes: 3,
            compute,
        })
        .unwrap();
        assert!(
            worker
                .submit("123456789".into())
                .unwrap_err()
                .contains("input too large")
        );
        assert!(
            worker
                .submit("panic".into())
                .unwrap()
                .await
                .unwrap()
                .outcome
                .unwrap_err()
                .contains("panicked")
        );
        assert!(
            worker
                .submit("1234".into())
                .unwrap()
                .await
                .unwrap()
                .outcome
                .unwrap_err()
                .contains("output too large")
        );
        assert_eq!(
            worker
                .submit("ok".into())
                .unwrap()
                .await
                .unwrap()
                .outcome
                .unwrap(),
            "ok"
        );
        worker.drain().await;
        let stats = worker.stats();
        assert_eq!(stats.failed, 2);
        assert_eq!(stats.completed, 3);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn v8_promise_runs_on_dedicated_thread_and_drains() {
        let registry = Registry::new(vec![]).unwrap();
        let mut runtime = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
            extensions: vec![native_workers::init()],
            op_metrics_factory_fn: Some(registry.delivery_metrics()),
            ..Default::default()
        });
        let mut workers = Registry::new(vec![WorkerSpec {
            name: "module::test",
            capacity: 2,
            max_input_bytes: 32,
            max_output_bytes: 64,
            compute: |_| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                Ok(std::thread::current()
                    .name()
                    .unwrap_or("unnamed")
                    .to_string())
            },
        }])
        .unwrap();
        workers.delivery_metrics = registry.delivery_metrics;
        runtime.op_state().borrow_mut().put(workers);
        runtime.execute_script("worker-test", r#"
          globalThis.result = null;
          globalThis.response = Deno.core.ops.op_native_worker_call('module::test', 'input').then(value => {
            if (value !== 'native:module::test') throw Error('computation was not on dedicated worker');
            globalThis.result = value;
            return Deno.core.ops.op_native_worker_drain('module::test');
          });
          if (!(response instanceof Promise)) throw Error('missing Promise facade');
          globalThis.otherSceneWork = 42;
          globalThis.rejected = Deno.core.ops.op_native_worker_call('missing', 'input').then(() => {throw Error('unknown worker accepted');}, () => true);
        "#).unwrap();
        // 尚未完成的计算不能阻塞 V8；计算结束但 Promise 尚未交付时屏障仍关闭。
        // V8 stays responsive while compute runs; completion without Promise delivery keeps the barrier closed.
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                runtime.run_event_loop(Default::default())
            )
            .await
            .is_err()
        );
        runtime.execute_script("worker-responsive", "if (otherSceneWork !== 42 || result !== null) throw Error('V8 blocked or early result');").unwrap();
        assert!(runtime.op_state().borrow().borrow::<Registry>().pending() > 0);
        runtime
            .op_state()
            .borrow()
            .borrow::<Registry>()
            .stop_admission();
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(
            runtime.op_state().borrow().borrow::<Registry>().snapshot()[0]
                .1
                .completed,
            1
        );
        assert!(runtime.op_state().borrow().borrow::<Registry>().pending() > 0);
        runtime.run_event_loop(Default::default()).await.unwrap();
        runtime.execute_script("worker-result", r#"
          if (result !== 'native:module::test' || otherSceneWork !== 42) throw Error('missing result');
          const stats = Deno.core.ops.op_native_worker_stats('module::test');
          if (stats.pending !== 0 || stats.accepting || stats.completed !== 1) throw Error('bad drain');
          globalThis.closed = Deno.core.ops.op_native_worker_call('module::test', 'input').then(() => {throw Error('closed worker accepted');}, () => true);
        "#).unwrap();
        runtime.run_event_loop(Default::default()).await.unwrap();
        assert_eq!(
            runtime.op_state().borrow().borrow::<Registry>().pending(),
            0
        );
    }

    /// 业务错误同样按UTF-8字节限长；拒绝大错误后仍可使用原容量。 / Bounds compute errors by UTF-8 bytes and retains capacity after rejecting a large error.
    #[tokio::test]
    async fn bounds_compute_errors_without_losing_capacity() {
        let worker = Worker::new(WorkerSpec {
            name: "error-size",
            capacity: 1,
            max_input_bytes: 16,
            max_output_bytes: 24,
            compute: |input| match input.as_str() {
                "large" => Err("界".repeat(9)),
                "exact" => Err("界".repeat(8)),
                _ => Ok(input),
            },
        })
        .unwrap();
        assert_eq!(
            worker
                .submit("large".into())
                .unwrap()
                .await
                .unwrap()
                .outcome
                .unwrap_err(),
            "native worker error too large"
        );
        assert_eq!(
            worker
                .submit("exact".into())
                .unwrap()
                .await
                .unwrap()
                .outcome
                .unwrap_err(),
            "界".repeat(8)
        );
        assert_eq!(
            worker
                .submit("ok".into())
                .unwrap()
                .await
                .unwrap()
                .outcome
                .unwrap(),
            "ok"
        );
        worker.drain().await;
        let stats = worker.stats();
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.completed, 3);
        assert_eq!(stats.failed, 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn empty_preflight_registry_has_no_workers_to_drain() {
        let mut state = OpState::new(None);
        state.put(Registry::new(vec![]).unwrap());
        state.borrow::<Registry>().stop_admission();
        assert!(state.borrow::<Registry>().snapshot().is_empty());
        assert_eq!(state.borrow::<Registry>().pending(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn extension_state_hook_installs_default_empty_registry() {
        let mut runtime = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
            extensions: vec![native_workers::init()],
            ..Default::default()
        });
        runtime
            .execute_script(
                "default-registry-test",
                r#"
                let threw = false;
                try {
                  Deno.core.ops.op_native_worker_stats("missing");
                } catch (error) {
                  threw = String(error).includes("unknown native worker");
                }
                if (!threw) throw Error("expected unknown native worker error");
                "#,
            )
            .unwrap();
    }

    #[tokio::test]
    async fn r_p1_2_double_panic_in_payload_drop_settles_stats_drains_queued_jobs_and_completes_drain()
     {
        struct PanicOnDrop;

        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("double panic while dropping custom panic payload");
            }
        }

        // 用独立门控确保首个任务进入计算后再入队后续任务，然后触发自定义 payload 二次 panic。
        // Use a dedicated gate so queued jobs are guaranteed in the channel before the first job triggers a payload-drop double panic.
        static DOUBLE_PANIC_GATE: OnceLock<(Mutex<(bool, bool)>, std::sync::Condvar)> =
            OnceLock::new();

        fn double_panic_compute(input: String) -> Result<String, String> {
            if input == "double_panic" {
                let (lock, cv) = DOUBLE_PANIC_GATE
                    .get_or_init(|| (Mutex::new((false, false)), std::sync::Condvar::new()));
                let mut state = lock.lock().unwrap_or_else(|error| error.into_inner());
                state.0 = true;
                cv.notify_all();
                let _guard = cv
                    .wait_while(state, |state| !state.1)
                    .unwrap_or_else(|error| error.into_inner());
                std::panic::panic_any(PanicOnDrop);
            }
            Ok(input)
        }

        let worker = Worker::new(WorkerSpec {
            name: "double-panic",
            capacity: 4,
            max_input_bytes: 32,
            max_output_bytes: 32,
            compute: double_panic_compute,
        })
        .unwrap();

        let first = worker.submit("double_panic".into()).unwrap();
        let (lock, cv) = DOUBLE_PANIC_GATE
            .get_or_init(|| (Mutex::new((false, false)), std::sync::Condvar::new()));
        {
            let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            let _guard = cv
                .wait_while(guard, |state| !state.0)
                .unwrap_or_else(|error| error.into_inner());
        }

        let second = worker.submit("queued_1".into()).unwrap();
        let third = worker.submit("queued_2".into()).unwrap();
        assert_eq!(worker.stats().pending, 3);

        {
            let mut state = lock.lock().unwrap_or_else(|error| error.into_inner());
            state.1 = true;
            cv.notify_all();
        }

        let first_err = first.await.unwrap().outcome.unwrap_err();
        assert!(first_err.contains("panicked"), "{first_err}");
        let second_err = second.await.unwrap().outcome.unwrap_err();
        assert!(second_err.contains("terminated"), "{second_err}");
        let third_err = third.await.unwrap().outcome.unwrap_err();
        assert!(third_err.contains("terminated"), "{third_err}");

        tokio::time::timeout(std::time::Duration::from_secs(2), worker.drain())
            .await
            .expect("drain must complete promptly after abnormal worker exit");

        let stats = worker.stats();
        assert_eq!(stats.pending, 0);
        assert!(!stats.running);
        assert!(!stats.accepting);
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.failed, 3);
        assert!(worker.submit("after".into()).is_err());
    }

    #[tokio::test]
    async fn f_12_job_guard_drop_settles_ok_err_and_panic_through_single_drop_path() {
        fn mixed_compute(input: String) -> Result<String, String> {
            match input.as_str() {
                "ok" => Ok("done".to_string()),
                "err" => Err("business_err".to_string()),
                _ => panic!("boom_in_worker"),
            }
        }

        let worker = Worker::new(WorkerSpec {
            name: "f12-single-drop",
            capacity: 4,
            max_input_bytes: 32,
            max_output_bytes: 32,
            compute: mixed_compute,
        })
        .unwrap();

        let ok_res = worker.submit("ok".into()).unwrap().await.unwrap().outcome;
        assert_eq!(ok_res.as_deref(), Ok("done"));

        let err_res = worker.submit("err".into()).unwrap().await.unwrap().outcome;
        assert_eq!(err_res, Err("business_err".to_string()));

        let panic_res = worker
            .submit("panic".into())
            .unwrap()
            .await
            .unwrap()
            .outcome;
        assert!(panic_res.unwrap_err().contains("panicked"));

        worker.drain().await;
        let stats = worker.stats();
        assert_eq!(stats.pending, 0);
        assert!(!stats.running);
        assert!(!stats.accepting);
        assert_eq!(stats.completed, 3);
        assert_eq!(stats.failed, 2);
        assert_eq!(stats.rejected, 0);
    }

    #[test]
    fn binary_v2_golden_vector_and_malformed_frames() {
        // 设计文档 §2.1 22 字节黄金向量：opId=7, count=2, data=[0xAA, 0xBB]
        // 22-byte golden vector from design §2.1: opId=7, count=2, data=[0xAA, 0xBB]
        const GOLDEN_REQ: [u8; 22] = [
            0x02, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0xAA, 0xBB,
        ];

        let encoded = encode_score_request(7, 2, &[0xAA, 0xBB]);
        assert_eq!(encoded.as_slice(), &GOLDEN_REQ);

        let mut reader = BinaryFrameReader::from_request(&GOLDEN_REQ, Some(7)).unwrap();
        assert_eq!(reader.header(), BinaryFrameHeader::request(7, 10));
        assert_eq!(reader.read_u32().unwrap(), 2);
        assert_eq!(reader.read_bytes().unwrap(), &[0xAA, 0xBB]);
        assert_eq!(reader.remaining(), 0);
        reader.finish().unwrap();

        // 反向响应帧覆盖 u32 / i64 / bytes / f64[] 全部类型。
        // Reverse response frame covering u32, i64, bytes, and f64[].
        let mut resp_writer = BinaryFrameWriter::response(7, 256).unwrap();
        resp_writer.write_u32(42).unwrap();
        resp_writer.write_i64(-9_007_199_254_740_991).unwrap();
        resp_writer.write_bytes(&[0xDE, 0xAD, 0xBE, 0xEF]).unwrap();
        resp_writer.write_f64_slice(&[1.5, -0.25, 1024.0]).unwrap();
        let resp_bytes = resp_writer.finish().unwrap();
        assert_eq!(&resp_bytes[0..4], &[0x02, 0x00, 0x01, 0x00]);
        assert_eq!(&resp_bytes[4..8], &[0x07, 0x00, 0x00, 0x00]);

        let mut resp_reader = BinaryFrameReader::from_response(&resp_bytes, Some(7)).unwrap();
        assert_eq!(resp_reader.read_u32().unwrap(), 42);
        assert_eq!(resp_reader.read_i64().unwrap(), -9_007_199_254_740_991);
        assert_eq!(resp_reader.read_bytes().unwrap(), &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(
            resp_reader.read_f64_vec().unwrap(),
            vec![1.5, -0.25, 1024.0]
        );
        resp_reader.finish().unwrap();

        // 畸形帧：截断帧头、错误版本、非法标志、方向错误、opId 不匹配、截断负载、尾随字节。
        // Malformed frames: truncated header, wrong version, invalid flags, wrong direction, opId mismatch, truncated payload, trailing bytes.
        assert_eq!(
            BinaryFrameReader::from_request(&GOLDEN_REQ[..11], None)
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );

        let mut bad_version = GOLDEN_REQ;
        bad_version[0] = 1;
        assert_eq!(
            BinaryFrameReader::from_request(&bad_version, None)
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );

        let mut bad_flags = GOLDEN_REQ;
        bad_flags[2] = 2;
        assert_eq!(
            BinaryFrameReader::from_request(&bad_flags, None)
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );

        assert_eq!(
            BinaryFrameReader::from_response(&GOLDEN_REQ, Some(7))
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );
        assert_eq!(
            BinaryFrameReader::from_request(&resp_bytes, Some(7))
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );
        assert_eq!(
            BinaryFrameReader::from_request(&GOLDEN_REQ, Some(8))
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );
        assert_eq!(
            BinaryFrameReader::from_request(&GOLDEN_REQ[..21], Some(7))
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );

        let mut with_trailing = GOLDEN_REQ.to_vec();
        with_trailing.push(0xFF);
        assert_eq!(
            BinaryFrameReader::from_request(&with_trailing, Some(7))
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::ProtocolFrame
        );

        // 负载声明合法但未全部消费 -> finish() 拒绝尾随字节。
        // Valid frame length but unconsumed trailing payload -> finish() rejects.
        let mut reader = BinaryFrameReader::from_request(&GOLDEN_REQ, Some(7)).unwrap();
        assert_eq!(reader.read_u32().unwrap(), 2);
        assert_eq!(
            reader.finish().unwrap_err().code,
            WorkerErrorCode::ProtocolFrame
        );

        // f64[] 乘法溢出（0x2000_0000 * 8 溢出 u32）与超剩余长度均安全拒绝且不触发 OOM。
        // f64[] multiplication overflow (0x2000_0000 * 8 overflows u32) and over-length reject safely without OOM.
        let mut overflow_frame = BinaryFrameHeader::request(9, 4).encode().to_vec();
        overflow_frame.extend_from_slice(&0x2000_0000u32.to_le_bytes());
        let mut reader = BinaryFrameReader::from_request(&overflow_frame, Some(9)).unwrap();
        let err = reader.read_f64_vec().unwrap_err();
        assert_eq!(err.code, WorkerErrorCode::ProtocolFrame);
        assert!(err.message.contains("overflow"), "{}", err.message);

        let mut truncated_f64 = BinaryFrameHeader::request(9, 4).encode().to_vec();
        truncated_f64.extend_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        let mut reader = BinaryFrameReader::from_request(&truncated_f64, Some(9)).unwrap();
        assert_eq!(
            reader.read_f64_vec().unwrap_err().code,
            WorkerErrorCode::ProtocolFrame
        );

        // 编码器超出 max_frame_bytes 拒绝并返回 OutputTooLarge。
        // Bounded writer rejects writes exceeding max_frame_bytes with OutputTooLarge.
        let mut tight_writer = BinaryFrameWriter::response(7, 16).unwrap();
        tight_writer.write_u32(1).unwrap();
        assert_eq!(
            tight_writer.write_u32(2).unwrap_err().code,
            WorkerErrorCode::OutputTooLarge
        );
    }

    #[tokio::test]
    async fn binary_queued_cancel_frees_slot_and_input_budget_immediately_with_zero_execution() {
        static QUEUED_CANCEL_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();
        static EXECUTED_IDS: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();

        fn gated_compute(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let tag = reader.read_u32()?;
            reader.finish()?;
            EXECUTED_IDS
                .get_or_init(|| Mutex::new(Vec::new()))
                .lock()
                .unwrap()
                .push(tag);
            if tag == 1 {
                let (lock, cv) =
                    QUEUED_CANCEL_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap();
                state.0 = true;
                cv.notify_all();
                let _guard = cv.wait_while(state, |s| !s.1).unwrap();
            }
            Ok(encode_u32_response(op_id, tag))
        }

        // capacity=3，字节预算仅允许同时容纳 3 个 16 字节输入 + 运行中 1 项 32B 输出峰值预留 + 4 条待交付固定开销。
        // capacity=3, byte budget allows 3x16B inputs + 32B pre-reserved running output + 4 delivery overheads.
        let registry = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "queued-cancel",
                capacity: 3,
                max_input_bytes: 32,
                max_output_bytes: 32,
                max_in_flight_bytes: 3 * 16 + 32 + 4 * DELIVERY_FIXED_OVERHEAD_BYTES,
                max_pending_deliveries: 4,
                compute: gated_compute,
            }],
            ProcessBudgetConfig {
                max_in_flight_bytes: 3 * 16 + 32 + 4 * DELIVERY_FIXED_OVERHEAD_BYTES,
                max_pending_deliveries: 4,
            },
        )
        .unwrap();

        let task1 = registry
            .submit_binary("queued-cancel", &encode_u32_request(1, 1))
            .unwrap();
        let (lock, cv) =
            QUEUED_CANCEL_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap();
            drop(cv.wait_while(guard, |s| !s.0).unwrap());
        }

        // 队列中依次挂入 2（head）、3（middle）、4（tail 不能入队因满容）。
        // Enqueue 2 (head) and 3 (tail); capacity=3 is now full (1 running + 2 queued).
        let task2 = registry
            .submit_binary("queued-cancel", &encode_u32_request(2, 2))
            .unwrap();
        let task3 = registry
            .submit_binary("queued-cancel", &encode_u32_request(3, 3))
            .unwrap();
        let h2 = task2.handle();
        let h3 = task3.handle();

        assert_eq!(
            registry
                .submit_binary("queued-cancel", &encode_u32_request(4, 4))
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::Overloaded
        );
        let before = registry.snapshot()[0].1.clone();
        assert_eq!(before.pending, 3);
        assert_eq!(before.pending_deliveries, 3);
        assert_eq!(
            before.in_flight_bytes,
            3 * (16 + DELIVERY_FIXED_OVERHEAD_BYTES) + 32
        );

        // 撤单排队中的 task2：当场返回 Removed，立即释放 1 个计算名额与 16B 输入预算，但待交付预算保留直到消费。
        // Cancel queued task2: immediately Removed, frees 1 compute slot + 16B input, while keeping delivery overhead until consumed.
        assert_eq!(registry.cancel(h2), CancelAck::Removed);
        assert_eq!(registry.cancel(h2), CancelAck::TooLate);

        let after_cancel = registry.snapshot()[0].1.clone();
        assert_eq!(after_cancel.pending, 2);
        assert_eq!(after_cancel.cancelled, 1);
        assert_eq!(after_cancel.pending_deliveries, 3);
        assert_eq!(
            after_cancel.in_flight_bytes,
            2 * 16 + 32 + 3 * DELIVERY_FIXED_OVERHEAD_BYTES
        );

        // 利用刚释放的名额与输入预算立刻提交 task4（即使 task2 的取消通知尚未消费！）。
        // Reuse the freed slot and input bytes immediately for task4 even before task2's cancellation notice is consumed!
        let task4 = registry
            .submit_binary("queued-cancel", &encode_u32_request(4, 4))
            .unwrap();

        // 消费 task2 的 Cancelled 结果后，待交付计数与固定开销立即归还。
        // Consuming task2's Cancelled result immediately refunds its pending delivery slot and overhead.
        let err2 = task2.wait().await.unwrap_err();
        assert_eq!(err2.code, WorkerErrorCode::Cancelled);
        let after_collect = registry.snapshot()[0].1.clone();
        assert_eq!(after_collect.pending_deliveries, 3);
        assert_eq!(
            after_collect.in_flight_bytes,
            3 * (16 + DELIVERY_FIXED_OVERHEAD_BYTES) + 32
        );

        // 再撤单队列中部的 task3（检验链表头/中/尾摘链），随后释放 task1。
        // Also cancel task3 (head of remaining FIFO) to cover head/middle unlink before releasing task1.
        assert_eq!(registry.cancel(h3), CancelAck::Removed);
        assert_eq!(
            task3.wait().await.unwrap_err().code,
            WorkerErrorCode::Cancelled
        );

        {
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cv.notify_all();
        }

        let r1 = task1.wait().await.unwrap();
        let r4 = task4.wait().await.unwrap();
        let mut rd1 = BinaryFrameReader::from_response(&r1, Some(1)).unwrap();
        assert_eq!(rd1.read_u32().unwrap(), 1);
        let mut rd4 = BinaryFrameReader::from_response(&r4, Some(4)).unwrap();
        assert_eq!(rd4.read_u32().unwrap(), 4);

        registry.workers.get("queued-cancel").unwrap().drain().await;
        // task2 与 task3 的业务函数执行 0 次，且剩余任务按 FIFO 执行。
        // task2 and task3 executed 0 times; remaining tasks ran in strict FIFO order.
        assert_eq!(*EXECUTED_IDS.get().unwrap().lock().unwrap(), vec![1, 4]);
        let final_stats = registry.snapshot()[0].1.clone();
        assert_eq!(final_stats.pending, 0);
        assert_eq!(final_stats.completed, 2);
        assert_eq!(final_stats.cancelled, 2);
        assert_eq!(final_stats.failed, 0);
        assert_eq!(final_stats.in_flight_bytes, 0);
        assert_eq!(final_stats.pending_deliveries, 0);
        assert_eq!(registry.pending(), 0);
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(registry.budget_snapshot().pending_deliveries, 0);
    }

    #[tokio::test]
    async fn binary_running_cancel_checkpoint_vs_past_last_checkpoint() {
        static RUNNING_ENTERED: OnceLock<Arc<Barrier>> = OnceLock::new();
        static RUNNING_RELEASE: OnceLock<Arc<Barrier>> = OnceLock::new();

        fn running_compute(input: Vec<u8>, cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let mode = reader.read_u32()?;
            reader.finish()?;
            if mode == 1 {
                // 检查点前等待测试发起撤单，随后检查 is_cancelled() 并以 Cancelled 收尾。
                // Wait at barrier for cancel(), then observe is_cancelled() and finish as Cancelled.
                RUNNING_ENTERED.get().unwrap().wait();
                RUNNING_RELEASE.get().unwrap().wait();
                if cx.is_cancelled() {
                    return Err(WorkerError::cancelled());
                }
                return Ok(encode_u32_response(op_id, 999));
            }
            // mode == 2：已越过最后检查点，即便收到 Requested 也正常完成且持有计算名额直至退出。
            // mode == 2: already past last checkpoint; completes normally despite Requested and holds slot until exit.
            let pre_check = cx.is_cancelled();
            assert!(!pre_check);
            RUNNING_ENTERED.get().unwrap().wait();
            RUNNING_RELEASE.get().unwrap().wait();
            Ok(encode_u32_response(op_id, 200))
        }

        let _ = RUNNING_ENTERED.set(Arc::new(Barrier::new(2)));
        let _ = RUNNING_RELEASE.set(Arc::new(Barrier::new(2)));

        let registry = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "running-cancel",
                capacity: 2,
                max_input_bytes: 64,
                max_output_bytes: 64,
                max_in_flight_bytes: 4096,
                max_pending_deliveries: 8,
                compute: running_compute,
            }],
            ProcessBudgetConfig::default(),
        )
        .unwrap();

        // 子场景 A：运行中检查点观察到取消。 / Case A: running task observes cooperative cancel at checkpoint.
        let task_a = registry
            .submit_binary("running-cancel", &encode_u32_request(10, 1))
            .unwrap();
        let handle_a = task_a.handle();
        RUNNING_ENTERED.get().unwrap().wait();
        assert_eq!(registry.cancel(handle_a), CancelAck::Requested);
        assert_eq!(registry.cancel(handle_a), CancelAck::Requested);
        assert_eq!(registry.snapshot()[0].1.pending, 1);
        assert!(registry.snapshot()[0].1.running);
        RUNNING_RELEASE.get().unwrap().wait();

        let err_a = task_a.wait().await.unwrap_err();
        assert_eq!(err_a.code, WorkerErrorCode::Cancelled);
        assert_eq!(registry.cancel(handle_a), CancelAck::TooLate);

        // 子场景 B：运行中已越过最后检查点，收到 Requested 后仍正常完成且退出前名额不提前释放。
        // Case B: past last checkpoint -> completes normally after Requested, holding slot until exit.
        let task_b = registry
            .submit_binary("running-cancel", &encode_u32_request(11, 2))
            .unwrap();
        let handle_b = task_b.handle();
        RUNNING_ENTERED.get().unwrap().wait();
        assert_eq!(registry.cancel(handle_b), CancelAck::Requested);
        assert_eq!(registry.snapshot()[0].1.pending, 1);
        assert!(registry.snapshot()[0].1.running);
        RUNNING_RELEASE.get().unwrap().wait();

        let res_b = task_b.wait().await.unwrap();
        let mut rd_b = BinaryFrameReader::from_response(&res_b, Some(11)).unwrap();
        assert_eq!(rd_b.read_u32().unwrap(), 200);
        assert_eq!(registry.cancel(handle_b), CancelAck::TooLate);

        registry
            .workers
            .get("running-cancel")
            .unwrap()
            .drain()
            .await;
        let stats = registry.snapshot()[0].1.clone();
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.completed, 2);
        assert_eq!(stats.cancelled, 1);
        assert_eq!(stats.failed, 0);
        assert_eq!(stats.in_flight_bytes, 0);
        assert_eq!(stats.pending_deliveries, 0);
    }

    #[tokio::test]
    async fn binary_cancel_and_dequeue_race_always_settles_consistently() {
        static RACE_EXECUTIONS: OnceLock<Mutex<HashMap<u32, usize>>> = OnceLock::new();

        fn race_compute(input: Vec<u8>, cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let seq = reader.read_u32()?;
            reader.finish()?;
            *RACE_EXECUTIONS
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
                .unwrap()
                .entry(seq)
                .or_insert(0) += 1;
            if cx.is_cancelled() {
                return Err(WorkerError::cancelled());
            }
            Ok(encode_u32_response(op_id, seq))
        }

        let registry = Arc::new(
            Registry::new_with_binary(
                vec![],
                vec![BinaryWorkerSpec {
                    name: "race",
                    capacity: 4,
                    max_input_bytes: 64,
                    max_output_bytes: 64,
                    max_in_flight_bytes: 4096,
                    max_pending_deliveries: 16,
                    compute: race_compute,
                }],
                ProcessBudgetConfig::default(),
            )
            .unwrap(),
        );

        let mut removed_count = 0usize;
        let mut requested_or_late_count = 0usize;
        for seq in 1..=80u32 {
            let task = registry
                .submit_binary("race", &encode_u32_request(seq, seq))
                .unwrap();
            let handle = task.handle();
            let ack = registry.cancel(handle);
            let outcome = task.wait().await;
            let execs = RACE_EXECUTIONS
                .get()
                .and_then(|m| m.lock().unwrap().get(&seq).copied())
                .unwrap_or(0);
            match ack {
                CancelAck::Removed => {
                    removed_count += 1;
                    assert_eq!(execs, 0, "Removed task must never execute");
                    assert_eq!(outcome.unwrap_err().code, WorkerErrorCode::Cancelled);
                }
                CancelAck::Requested => {
                    requested_or_late_count += 1;
                    assert_eq!(execs, 1, "Requested task must execute once");
                    if let Err(err) = outcome {
                        assert_eq!(err.code, WorkerErrorCode::Cancelled);
                    }
                }
                CancelAck::TooLate => {
                    requested_or_late_count += 1;
                    assert_eq!(execs, 1, "TooLate task must have executed once");
                    assert!(outcome.is_ok());
                }
            }
        }
        assert!(removed_count + requested_or_late_count == 80);

        registry.workers.get("race").unwrap().drain().await;
        let stats = registry.snapshot()[0].1.clone();
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.in_flight_bytes, 0);
        assert_eq!(stats.pending_deliveries, 0);
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(registry.budget_snapshot().pending_deliveries, 0);
    }

    #[tokio::test]
    async fn slot_retirement_at_generation_limit_and_stale_cross_instance_handles() {
        fn echo_compute(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let value = reader.read_u32()?;
            reader.finish()?;
            Ok(encode_u32_response(op_id, value + 1))
        }

        // max_slot_generation = 2, capacity = 2：每个槽位使用 2 代后永久退役。
        // max_slot_generation = 2, capacity = 2: each slot retires permanently after 2 generations.
        let reg_a = Registry::new_with_binary_and_gen_limit(
            vec![],
            vec![
                BinaryWorkerSpec {
                    name: "alpha",
                    capacity: 2,
                    max_input_bytes: 64,
                    max_output_bytes: 64,
                    max_in_flight_bytes: 4096,
                    max_pending_deliveries: 8,
                    compute: echo_compute,
                },
                BinaryWorkerSpec {
                    name: "beta",
                    capacity: 1,
                    max_input_bytes: 64,
                    max_output_bytes: 64,
                    max_in_flight_bytes: 4096,
                    max_pending_deliveries: 8,
                    compute: echo_compute,
                },
            ],
            ProcessBudgetConfig::default(),
            2,
        )
        .unwrap();
        let reg_b = Registry::new_with_binary_and_gen_limit(
            vec![],
            vec![BinaryWorkerSpec {
                name: "alpha",
                capacity: 2,
                max_input_bytes: 64,
                max_output_bytes: 64,
                max_in_flight_bytes: 4096,
                max_pending_deliveries: 8,
                compute: echo_compute,
            }],
            ProcessBudgetConfig::default(),
            2,
        )
        .unwrap();
        assert_ne!(reg_a.host_instance_id(), reg_b.host_instance_id());

        // 运行 4 个串行任务，使两个槽位各自走到 generation=2 后全部退役。
        // Run 4 sequential tasks so both slots reach generation=2 and retire.
        let mut stale_handles = Vec::new();
        for seq in 1..=4u32 {
            let task = reg_a
                .submit_binary("alpha", &encode_u32_request(seq, seq))
                .unwrap();
            let handle = task.handle();
            stale_handles.push(handle);
            // 跨宿主实例撤单句柄必须返回 TooLate，且不影响 reg_a 中任务。
            // Cross-instance cancel must return TooLate without affecting reg_a's task.
            assert_eq!(reg_b.cancel(handle), CancelAck::TooLate);
            // 跨 Worker ID 句柄返回 TooLate。
            // Cross-worker handle returns TooLate.
            let wrong_worker_handle = TaskHandle {
                worker_id: handle.worker_id + 1,
                ..handle
            };
            assert_eq!(reg_a.cancel(wrong_worker_handle), CancelAck::TooLate);

            let res = task.wait().await.unwrap();
            let mut rd = BinaryFrameReader::from_response(&res, Some(seq)).unwrap();
            assert_eq!(rd.read_u32().unwrap(), seq + 1);
            assert_eq!(reg_a.cancel(handle), CancelAck::TooLate);
        }

        // 所有槽位退役后，再次提交返回 Unavailable，所有历史句柄均返回 TooLate。
        // After all slots retire, new submissions return Unavailable and all old handles return TooLate.
        let exhausted = reg_a
            .submit_binary("alpha", &encode_u32_request(5, 5))
            .err()
            .unwrap();
        assert_eq!(exhausted.code, WorkerErrorCode::Unavailable);
        for handle in stale_handles {
            assert_eq!(reg_a.cancel(handle), CancelAck::TooLate);
        }
        let alpha_stats = reg_a.workers.get("alpha").unwrap().stats();
        assert_eq!(alpha_stats.retired_slots, 2);
        assert_eq!(alpha_stats.completed, 4);
        assert_eq!(alpha_stats.rejected, 1);

        reg_a.workers.get("alpha").unwrap().drain().await;
        reg_a.workers.get("beta").unwrap().drain().await;
        reg_b.workers.get("alpha").unwrap().drain().await;
    }

    #[tokio::test]
    async fn dropping_binary_receiver_does_not_cancel_and_budgets_reclaim_on_panic_exit_and_limits()
    {
        static DROP_NO_CANCEL_DONE: OnceLock<Arc<Barrier>> = OnceLock::new();
        static DROP_NO_CANCEL_COUNT: AtomicUsize = AtomicUsize::new(0);

        fn drop_compute(input: Vec<u8>, cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let cmd = reader.read_u32()?;
            reader.finish()?;
            match cmd {
                1 => {
                    // 丢弃接收端不应置位取消标志。 / Dropping receiver must not set cancel flag.
                    assert!(!cx.is_cancelled());
                    DROP_NO_CANCEL_COUNT.fetch_add(1, Ordering::AcqRel);
                    DROP_NO_CANCEL_DONE.get().unwrap().wait();
                    Ok(encode_u32_response(op_id, 1))
                }
                2 => panic!("binary worker panic"),
                3 => {
                    // 返回超大响应帧（超过 max_output_bytes=32）。 / Return oversized frame (> max_output_bytes=32).
                    let mut w = BinaryFrameWriter::response(op_id, 128).unwrap();
                    w.write_bytes(&[0x55; 64]).unwrap();
                    w.finish()
                }
                4 => {
                    // 返回错误方向的帧（request flags=0 冒充 response）。 / Return wrong-direction frame.
                    Ok(encode_u32_request(op_id, 4))
                }
                5 => {
                    // 返回错误 op_id 的响应帧。 / Return mismatched op_id response frame.
                    Ok(encode_u32_response(op_id + 1, 5))
                }
                6 => Err(WorkerError::invalid_argument("x".repeat(40))),
                _ => Ok(encode_u32_response(op_id, cmd)),
            }
        }

        let _ = DROP_NO_CANCEL_DONE.set(Arc::new(Barrier::new(2)));
        let registry = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "edge",
                capacity: 2,
                max_input_bytes: 32,
                max_output_bytes: 32,
                max_in_flight_bytes: 4096,
                max_pending_deliveries: 8,
                compute: drop_compute,
            }],
            ProcessBudgetConfig::default(),
        )
        .unwrap();

        // 1) 丢弃 BinaryTaskHandle 不触发 cancel，计算正常执行完毕。
        // 1) Dropping BinaryTaskHandle does not cancel; compute finishes normally.
        let dropped = registry
            .submit_binary("edge", &encode_u32_request(1, 1))
            .unwrap();
        drop(dropped);
        DROP_NO_CANCEL_DONE.get().unwrap().wait();
        assert_eq!(DROP_NO_CANCEL_COUNT.load(Ordering::Acquire), 1);

        // 2) panic / 输出过大 / 错误方向帧 / 错误 opId / 超大业务错误 均返回准确错误码且不丢容量与预算。
        // 2) Panic, oversized output, wrong flags, mismatched opId, and oversized error return exact codes without losing capacity or budget.
        assert_eq!(
            registry
                .submit_binary("edge", &encode_u32_request(2, 2))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::ComputationPanicked
        );
        assert_eq!(
            registry
                .submit_binary("edge", &encode_u32_request(3, 3))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::OutputTooLarge
        );
        assert_eq!(
            registry
                .submit_binary("edge", &encode_u32_request(4, 4))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::ProtocolFrame
        );
        assert_eq!(
            registry
                .submit_binary("edge", &encode_u32_request(5, 5))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::ProtocolFrame
        );
        assert_eq!(
            registry
                .submit_binary("edge", &encode_u32_request(6, 6))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::OutputTooLarge
        );
        // 恢复后继续正常执行。 / Continues serving normally after failures.
        let ok = registry
            .submit_binary("edge", &encode_u32_request(7, 7))
            .unwrap()
            .wait()
            .await
            .unwrap();
        let mut rd = BinaryFrameReader::from_response(&ok, Some(7)).unwrap();
        assert_eq!(rd.read_u32().unwrap(), 7);

        // 不可逆 drain 后拒绝新任务并返回 Draining。
        // Irreversible drain rejects subsequent submissions with Draining.
        registry.workers.get("edge").unwrap().drain().await;
        assert_eq!(
            registry
                .submit_binary("edge", &encode_u32_request(8, 8))
                .err()
                .unwrap()
                .code,
            WorkerErrorCode::Draining
        );
        let stats = registry.snapshot()[0].1.clone();
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.in_flight_bytes, 0);
        assert_eq!(stats.pending_deliveries, 0);
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(registry.budget_snapshot().pending_deliveries, 0);
    }

    #[tokio::test]
    async fn binary_worker_double_panic_abnormal_exit_drains_queued_and_releases_budgets() {
        struct BinaryPanicOnDrop;
        impl Drop for BinaryPanicOnDrop {
            fn drop(&mut self) {
                panic!("binary double panic on drop");
            }
        }

        static BINARY_DOUBLE_PANIC_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();

        fn binary_double_panic_compute(
            input: Vec<u8>,
            _cx: &WorkerContext,
        ) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let cmd = reader.read_u32()?;
            reader.finish()?;
            if cmd == 1 {
                let (lock, cv) = BINARY_DOUBLE_PANIC_GATE
                    .get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                state.0 = true;
                cv.notify_all();
                drop(
                    cv.wait_while(state, |s| !s.1)
                        .unwrap_or_else(|e| e.into_inner()),
                );
                std::panic::panic_any(BinaryPanicOnDrop);
            }
            Ok(encode_u32_response(op_id, cmd))
        }

        let registry = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "bin-double-panic",
                capacity: 4,
                max_input_bytes: 32,
                max_output_bytes: 32,
                max_in_flight_bytes: 4096,
                max_pending_deliveries: 8,
                compute: binary_double_panic_compute,
            }],
            ProcessBudgetConfig::default(),
        )
        .unwrap();

        let first = registry
            .submit_binary("bin-double-panic", &encode_u32_request(1, 1))
            .unwrap();
        let (lock, cv) =
            BINARY_DOUBLE_PANIC_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            drop(
                cv.wait_while(guard, |s| !s.0)
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
        let second = registry
            .submit_binary("bin-double-panic", &encode_u32_request(2, 2))
            .unwrap();
        let third = registry
            .submit_binary("bin-double-panic", &encode_u32_request(3, 3))
            .unwrap();

        {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.1 = true;
            cv.notify_all();
        }

        assert_eq!(
            first.wait().await.unwrap_err().code,
            WorkerErrorCode::ComputationPanicked
        );
        assert_eq!(
            second.wait().await.unwrap_err().code,
            WorkerErrorCode::WorkerTerminated
        );
        assert_eq!(
            third.wait().await.unwrap_err().code,
            WorkerErrorCode::WorkerTerminated
        );

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            registry.workers.get("bin-double-panic").unwrap().drain(),
        )
        .await
        .expect("binary worker drain must finish after abnormal exit");

        let stats = registry.snapshot()[0].1.clone();
        assert_eq!(stats.pending, 0);
        assert!(!stats.running);
        assert!(!stats.accepting);
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.failed, 3);
        assert_eq!(stats.in_flight_bytes, 0);
        assert_eq!(stats.pending_deliveries, 0);
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(registry.budget_snapshot().pending_deliveries, 0);
    }

    #[tokio::test]
    async fn process_and_worker_byte_budgets_and_pending_delivery_caps() {
        fn fast_echo(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let count = reader.read_u32()?;
            let data = reader.read_bytes()?;
            reader.finish()?;
            let mut writer = BinaryFrameWriter::response(op_id, 256).unwrap();
            writer.write_u32(count).unwrap();
            writer.write_bytes(data).unwrap();
            writer.finish()
        }

        // 进程上限：最多 2 条待交付、最多 2 * (DELIVERY_FIXED_OVERHEAD_BYTES + 22) + 22（执行中 1 项输出峰值预留）字节。
        // Process cap: at most 2 pending deliveries and 2 * (overhead + 22) + 22 (one running output pre-reservation) bytes.
        let one_job_bytes = DELIVERY_FIXED_OVERHEAD_BYTES + 22;
        let registry = Registry::new_with_binary(
            vec![],
            vec![
                BinaryWorkerSpec {
                    name: "alpha",
                    capacity: 4,
                    max_input_bytes: 64,
                    max_output_bytes: 22,
                    max_in_flight_bytes: one_job_bytes * 4,
                    max_pending_deliveries: 2,
                    compute: fast_echo,
                },
                BinaryWorkerSpec {
                    name: "beta",
                    capacity: 4,
                    max_input_bytes: 64,
                    max_output_bytes: 22,
                    max_in_flight_bytes: one_job_bytes + 22,
                    max_pending_deliveries: 4,
                    compute: fast_echo,
                },
            ],
            ProcessBudgetConfig {
                max_in_flight_bytes: one_job_bytes * 2 + 22,
                max_pending_deliveries: 2,
            },
        )
        .unwrap();

        let req = encode_score_request(7, 2, &[0xAA, 0xBB]);
        assert_eq!(req.len(), 22);

        // alpha 提交 2 项后占满进程级待交付上限（即便计算早已完成、未取走结果仍占待交付额度）。
        // Submitting 2 jobs to alpha fills the process pending-delivery cap even after compute completes while results remain uncollected.
        let mut a1 = registry.submit_binary("alpha", &req).unwrap();
        let mut a2 = registry.submit_binary("alpha", &req).unwrap();
        // 等待两个任务计算结束但暂不消费 a1/a2（模拟 V8 积压）。
        // Wait until both compute jobs settle while leaving a1/a2 uncollected (simulating V8 delivery backlog).
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while registry.workers.get("alpha").unwrap().stats().pending > 0 {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert_eq!(registry.workers.get("alpha").unwrap().stats().pending, 0);
        assert_eq!(registry.budget_snapshot().pending_deliveries, 2);
        assert_eq!(
            registry.budget_snapshot().in_flight_bytes,
            one_job_bytes * 2
        );

        // 此时 beta 也被进程级预算拒绝（Overloaded）。
        // beta is also rejected with Overloaded by the shared process budget.
        assert_eq!(
            registry.submit_binary("beta", &req).err().unwrap().code,
            WorkerErrorCode::Overloaded
        );

        // 取走 a1 后释放 1 份待交付额度与字节预算，beta 可接单 1 项，但第 2 项会触及 beta 自身字节上限。
        // Consuming a1 frees 1 delivery + byte budget so beta admits 1 job; a second job hits beta's worker-level byte budget.
        assert!(a1.try_recv().is_ok());
        drop(a1);
        let b1 = registry.submit_binary("beta", &req).unwrap();
        assert_eq!(
            registry.submit_binary("beta", &req).err().unwrap().code,
            WorkerErrorCode::Overloaded
        );
        assert!(a2.try_recv().is_ok());
        drop(a2);
        let b1_out = b1.wait().await.unwrap();
        assert_eq!(b1_out.len(), 22);

        // 动态输出字节预算超限时，不泄漏字节并明确返回 OutputTooLarge。
        // When output exceeds remaining dynamic byte budget, returns OutputTooLarge without leaking bytes.
        fn big_output_compute(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let _ = reader.read_u32()?;
            reader.finish()?;
            let mut writer = BinaryFrameWriter::response(op_id, 128).unwrap();
            writer.write_bytes(&[0x11; 40]).unwrap();
            writer.finish()
        }
        let tight_out_reg = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "tight-out",
                capacity: 2,
                max_input_bytes: 32,
                max_output_bytes: 128,
                // 允许 16B 输入 + 固定开销，但容纳不下 56B 输出帧 + 固定开销。
                // Fits 16B input + overhead, but cannot fit 56B output frame + overhead.
                max_in_flight_bytes: DELIVERY_FIXED_OVERHEAD_BYTES + 32,
                max_pending_deliveries: 2,
                compute: big_output_compute,
            }],
            ProcessBudgetConfig {
                max_in_flight_bytes: DELIVERY_FIXED_OVERHEAD_BYTES + 32,
                max_pending_deliveries: 2,
            },
        )
        .unwrap();
        let out_err = tight_out_reg
            .submit_binary("tight-out", &encode_u32_request(1, 1))
            .unwrap()
            .wait()
            .await
            .unwrap_err();
        assert_eq!(out_err.code, WorkerErrorCode::OutputTooLarge);
        assert_eq!(tight_out_reg.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(tight_out_reg.budget_snapshot().pending_deliveries, 0);

        registry.workers.get("alpha").unwrap().drain().await;
        registry.workers.get("beta").unwrap().drain().await;
        tight_out_reg
            .workers
            .get("tight-out")
            .unwrap()
            .drain()
            .await;
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(registry.budget_snapshot().pending_deliveries, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn v8_binary_and_legacy_ops_interop_delivery_metrics_and_safe_release() {
        static V8_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();

        fn v8_binary_compute(input: Vec<u8>, cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let header = reader.header();
            let count = reader.read_u32()?;
            let data = reader.read_bytes()?;
            reader.finish()?;
            if header.op_id == 99 {
                let (lock, cv) =
                    V8_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap();
                state.0 = true;
                cv.notify_all();
                drop(cv.wait_while(state, |s| !s.1).unwrap());
                if cx.is_cancelled() {
                    return Err(WorkerError::cancelled());
                }
            }
            let mut writer = BinaryFrameWriter::response(header.op_id, 256)?;
            writer.write_u32(count)?;
            writer.write_bytes(data)?;
            writer.finish()
        }

        let workers = Registry::new_with_binary(
            vec![WorkerSpec {
                name: "legacy::echo",
                capacity: 2,
                max_input_bytes: 32,
                max_output_bytes: 32,
                compute: |s| Ok(format!("legacy:{s}")),
            }],
            vec![BinaryWorkerSpec {
                name: "v2::score",
                capacity: 3,
                max_input_bytes: 64,
                max_output_bytes: 64,
                max_in_flight_bytes: 4096,
                max_pending_deliveries: 8,
                compute: v8_binary_compute,
            }],
            ProcessBudgetConfig {
                max_in_flight_bytes: 8192,
                max_pending_deliveries: 16,
            },
        )
        .unwrap();

        let mut runtime = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
            extensions: vec![native_workers::init()],
            op_metrics_factory_fn: Some(workers.delivery_metrics()),
            ..Default::default()
        });
        runtime.op_state().borrow_mut().put(workers);

        // 1) 在 V8 中发送 22 字节黄金向量并验证回包、旧字符串 op 互通、JS 包装失败安全释放以及排队/运行中撤单。
        // 1) Submit 22-byte golden vector from V8, verify legacy interop, JS wrapper safe release, and queued/running cancel.
        runtime
            .execute_script(
                "v8-binary-interop-1",
                r#"
                (() => {
                  const ops = Deno.core.ops;
                  const goldenReq = new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    0x07, 0x00, 0x00, 0x00,
                    0x0A, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0xAA, 0xBB,
                  ]);
                  const blockedReq = new Uint8Array(goldenReq);
                  blockedReq[4] = 99;

                  // 验证同步提交的类型化拒绝：未知 worker、类型错配、畸形帧、超大输入。
                  // Verify synchronous typed rejections: unknown worker, mode mismatch, malformed frame, oversized input.
                  const assertThrowsCode = (fn, code) => {
                    let caught = null;
                    try { fn(); } catch (err) { caught = String(err); }
                    if (!caught || !caught.includes(`[${code}]`)) {
                      throw Error(`expected [${code}], got ${caught}`);
                    }
                  };
                  assertThrowsCode(() => ops.op_native_worker_submit_binary("missing", goldenReq), "UNAVAILABLE");
                  assertThrowsCode(() => ops.op_native_worker_submit_binary("legacy::echo", goldenReq), "INVALID_ARGUMENT");
                  assertThrowsCode(() => ops.op_native_worker_submit_binary("v2::score", new Uint8Array(4)), "PROTOCOL_FRAME");
                  assertThrowsCode(() => ops.op_native_worker_submit_binary("v2::score", new Uint8Array(65)), "INPUT_TOO_LARGE");

                  // 同步提交被阻塞的 op_id=99，进入运行态后再测排队撤单与 JS 包装失败释放。
                  // Submit blocking op_id=99 first to hold worker, then test queued cancel & wrapper release.
                  globalThis.hBlock = ops.op_native_worker_submit_binary("v2::score", blockedReq);
                  globalThis.pBlock = ops.op_native_worker_await_binary(globalThis.hBlock);
                  globalThis.pLegacy = ops.op_native_worker_call("legacy::echo", "hi");
                })();
                "#,
            )
            .unwrap();

        // 等待 op_id=99 真正进入 compute 函数。 / Wait until op_id=99 enters compute.
        let (lock, cv) = V8_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap();
            drop(cv.wait_while(guard, |s| !s.0).unwrap());
        }

        // 在 op_id=99 占线期间：提交 queuedCancel（撤单并 await）与 wrapperFail（模拟 JS 包装抛错调用 release）。
        // While op_id=99 holds the thread: submit queuedCancel (cancel + await) and wrapperFail (release without await).
        runtime
            .execute_script(
                "v8-binary-interop-2",
                r#"
                (() => {
                  const ops = Deno.core.ops;
                  const goldenReq = new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    0x07, 0x00, 0x00, 0x00,
                    0x0A, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0xAA, 0xBB,
                  ]);

                  const hQueued = ops.op_native_worker_submit_binary("v2::score", goldenReq);
                  const ackQueued = ops.op_native_worker_cancel_binary(hQueued);
                  if (ackQueued !== "removed") throw Error("expected removed, got " + ackQueued);
                  const ackAgain = ops.op_native_worker_cancel_binary(hQueued);
                  if (ackAgain !== "tooLate") throw Error("expected tooLate, got " + ackAgain);
                  globalThis.pQueuedCancelled = ops.op_native_worker_await_binary(hQueued).then(
                    () => { throw Error("cancelled task unexpectedly resolved"); },
                    (err) => String(err),
                  );

                  // 模拟 JS 包装失败：submit 后未 await，直接 release_binary 撤回排队任务并归还全部预算。
                  // Simulate JS wrapper failure: submit without await, then release_binary to withdraw and free all budgets.
                  const hWrapFail = ops.op_native_worker_submit_binary("v2::score", goldenReq);
                  const released = ops.op_native_worker_release_binary(hWrapFail);
                  if (!released) throw Error("expected release_binary to return true");
                  if (ops.op_native_worker_release_binary(hWrapFail)) throw Error("double release must return false");

                  // 真正执行的 22 字节黄金向量任务。 / Real 22-byte golden vector job that will run after hBlock.
                  const hGolden = ops.op_native_worker_submit_binary("v2::score", goldenReq);
                  globalThis.pGolden = ops.op_native_worker_await_binary(hGolden);

                  // 对运行中的 hBlock 发起协作取消（应返回 requested）。
                  // Request cooperative cancellation on running hBlock (must return requested).
                  const ackRun = ops.op_native_worker_cancel_binary(globalThis.hBlock);
                  if (ackRun !== "requested") throw Error("expected requested, got " + ackRun);
                  globalThis.pBlockResult = globalThis.pBlock.then(
                    () => { throw Error("running cancelled task unexpectedly resolved"); },
                    (err) => String(err),
                  );

                  // 重复 await 已取走的句柄应拒绝，且不能破坏其他在途交付。
                  // Re-awaiting an already-taken handle must reject without disturbing other deliveries.
                  globalThis.pBadAwait = ops.op_native_worker_await_binary(hGolden).then(
                    () => { throw Error("duplicate await succeeded"); },
                    (err) => String(err),
                  );
                })();
                "#,
            )
            .unwrap();

        // 释放 op_id=99 并等待后端线程把 hBlock 与 hGolden 全部算完，但此时尚未泵 V8 事件循环！
        // Release op_id=99 and wait for worker threads to finish hBlock and hGolden BEFORE pumping the V8 event loop!
        {
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let v2_stats = runtime
                .op_state()
                .borrow()
                .borrow::<Registry>()
                .workers
                .get("v2::score")
                .unwrap()
                .stats();
            if v2_stats.completed == 2 && v2_stats.pending == 0 {
                break;
            }
            assert!(Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        // 三条件独立验证：计算名额已归零，但 V8 尚未泵事件循环，因此 Registry::pending() > 0 且交付预算尚未归零！
        // Three independent conditions: compute slots are 0, yet before V8 pumps, Registry::pending() > 0 and delivery budgets stay held!
        {
            let state = runtime.op_state();
            let borrowed = state.borrow();
            let reg = borrowed.borrow::<Registry>();
            assert!(reg.pending() > 0);
            assert!(reg.budget_snapshot().pending_deliveries > 0);
            assert!(reg.budget_snapshot().in_flight_bytes > 0);
        }

        // 泵 V8 事件循环完成全部 Promise 交付并校验黄金向量回包字节。
        // Pump the V8 event loop to deliver all Promises and verify exact golden-vector response bytes.
        runtime.run_event_loop(Default::default()).await.unwrap();
        runtime
            .execute_script(
                "v8-binary-interop-verify",
                r#"
                globalThis.verified = Promise.all([
                  globalThis.pLegacy,
                  globalThis.pQueuedCancelled,
                  globalThis.pBlockResult,
                  globalThis.pBadAwait,
                  globalThis.pGolden,
                ]).then(([legacy, queuedErr, blockErr, badErr, goldenResp]) => {
                  if (legacy !== "legacy:hi") throw Error("bad legacy result: " + legacy);
                  if (!queuedErr.includes("[CANCELLED]")) throw Error("bad queued cancel err: " + queuedErr);
                  if (!blockErr.includes("[CANCELLED]")) throw Error("bad running cancel err: " + blockErr);
                  if (!badErr.includes("[INVALID_ARGUMENT]")) throw Error("bad duplicate await err: " + badErr);
                  if (!(goldenResp instanceof Uint8Array)) throw Error("expected Uint8Array response");
                  const expectedResp = [
                    0x02, 0x00, 0x01, 0x00,
                    0x07, 0x00, 0x00, 0x00,
                    0x0A, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0xAA, 0xBB,
                  ];
                  if (goldenResp.length !== expectedResp.length) throw Error("bad resp len: " + goldenResp.length);
                  for (let i = 0; i < expectedResp.length; i++) {
                    if (goldenResp[i] !== expectedResp[i]) {
                      throw Error(`resp byte mismatch at ${i}: ${goldenResp[i]} !== ${expectedResp[i]}`);
                    }
                  }
                  return Promise.all([
                    Deno.core.ops.op_native_worker_drain("legacy::echo"),
                    Deno.core.ops.op_native_worker_drain("v2::score"),
                  ]);
                });
                "#,
            )
            .unwrap();
        runtime.run_event_loop(Default::default()).await.unwrap();

        // 全部交付与 drain 完成后，pending()、待交付数与在途字节预算必须严格归零。
        // After all deliveries and drains complete, pending(), pending_deliveries, and in_flight_bytes must all be 0.
        let state = runtime.op_state();
        let borrowed = state.borrow();
        let reg = borrowed.borrow::<Registry>();
        assert_eq!(reg.pending(), 0);
        assert!(!reg.has_pending());
        let budget = reg.budget_snapshot();
        assert_eq!(budget.pending_deliveries, 0);
        assert_eq!(budget.in_flight_bytes, 0);
        let v2_stats = reg.workers.get("v2::score").unwrap().stats();
        assert_eq!(v2_stats.pending, 0);
        assert!(!v2_stats.accepting);
        assert_eq!(v2_stats.completed, 2);
        assert_eq!(v2_stats.cancelled, 3); // hQueued + hWrapFail(queued) + hBlock(running)
        assert_eq!(v2_stats.in_flight_bytes, 0);
        assert_eq!(v2_stats.pending_deliveries, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn v8_running_release_and_undelivered_guard_isolation() {
        static RUN_RELEASE_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();
        static CMD2_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();
        static RUN_RELEASE_FINISHED: AtomicUsize = AtomicUsize::new(0);

        fn compute_for_release(input: Vec<u8>, cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let cmd = reader.read_u32()?;
            reader.finish()?;
            if cmd == 1 {
                let (lock, cv) =
                    RUN_RELEASE_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap();
                state.0 = true;
                cv.notify_all();
                drop(cv.wait_while(state, |s| !s.1).unwrap());
                // release_binary 对已进入运行态的任务不注入取消信号。
                // release_binary does not inject cancellation into an already-running job.
                assert!(!cx.is_cancelled());
                RUN_RELEASE_FINISHED.fetch_add(1, Ordering::AcqRel);
            } else if cmd == 2 {
                let (lock, cv) =
                    CMD2_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap();
                state.0 = true;
                cv.notify_all();
                drop(cv.wait_while(state, |s| !s.1).unwrap());
            }
            Ok(encode_u32_response(op_id, cmd))
        }

        let workers = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "v2::guard",
                capacity: 4,
                max_input_bytes: 64,
                max_output_bytes: 64,
                max_in_flight_bytes: 4096,
                max_pending_deliveries: 8,
                compute: compute_for_release,
            }],
            ProcessBudgetConfig::default(),
        )
        .unwrap();

        let mut runtime = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
            extensions: vec![native_workers::init()],
            op_metrics_factory_fn: Some(workers.delivery_metrics()),
            ..Default::default()
        });
        runtime.op_state().borrow_mut().put(workers);

        // 1) 提交 cmd=1 阻塞在运行态，验证 release_binary(running) 不提前放行 pending()，也不取消计算。
        // 1) Submit blocking cmd=1, verify release_binary(running) keeps pending() > 0 until compute exits and does not cancel compute.
        runtime
            .execute_script(
                "v8-guard-1",
                r#"
                (() => {
                  const ops = Deno.core.ops;
                  const req = new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    0x01, 0x00, 0x00, 0x00,
                    0x04, 0x00, 0x00, 0x00,
                    0x01, 0x00, 0x00, 0x00,
                  ]);
                  globalThis.hRun = ops.op_native_worker_submit_binary("v2::guard", req);
                })();
                "#,
            )
            .unwrap();
        let (lock, cv) =
            RUN_RELEASE_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap();
            drop(cv.wait_while(guard, |s| !s.0).unwrap());
        }
        runtime
            .execute_script(
                "v8-guard-2",
                r#"
                if (!Deno.core.ops.op_native_worker_release_binary(globalThis.hRun)) {
                  throw Error("expected release_binary on running un-awaited handle to return true");
                }
                "#,
            )
            .unwrap();
        // 运行中任务释放接收槽后，计算仍在进行，pending() 必须仍 > 0。
        // Even after releasing the un-awaited handle, the running compute still holds pending() > 0.
        assert_eq!(
            runtime.op_state().borrow().borrow::<Registry>().pending(),
            1
        );
        {
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while runtime.op_state().borrow().borrow::<Registry>().pending() > 0 {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert_eq!(RUN_RELEASE_FINISHED.load(Ordering::Acquire), 1);
        assert_eq!(
            runtime
                .op_state()
                .borrow()
                .borrow::<Registry>()
                .budget_snapshot()
                .in_flight_bytes,
            0
        );

        // 2) 提交 cmd=2（屏障确保 await 真正异步挂起），放行计算完成后在泵事件循环前触发坏句柄与已撤单 await，
        //    验证 cmd=2 的交付守卫与字节预算严格保持至 run_event_loop 泵出后归零。
        // 2) Submit cmd=2 (barrier guarantees async suspension), finish compute, then before pumping V8 trigger bad-handle and
        //    poll-1-ready cancelled awaits; verify cmd=2's delivery budget stays held until run_event_loop pumps, then drops to 0.
        runtime
            .execute_script(
                "v8-guard-3",
                r#"
                (() => {
                  const ops = Deno.core.ops;
                  const req2 = new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0x04, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                  ]);
                  const h2 = ops.op_native_worker_submit_binary("v2::guard", req2);
                  globalThis.p2 = ops.op_native_worker_await_binary(h2);
                  globalThis.h2 = h2;
                })();
                "#,
            )
            .unwrap();
        let (lock2, cv2) = CMD2_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock2.lock().unwrap();
            drop(cv2.wait_while(guard, |s| !s.0).unwrap());
        }
        // 在 cmd=2 占线时入队并立即撤单一个任务（处于就绪 Cancelled 状态，尚未 await）。
        // While cmd=2 holds the thread, submit and cancel a queued job (leaving a ready Cancelled result un-awaited).
        runtime
            .execute_script(
                "v8-guard-3b",
                r#"
                (() => {
                  const ops = Deno.core.ops;
                  const req3 = new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    0x03, 0x00, 0x00, 0x00,
                    0x04, 0x00, 0x00, 0x00,
                    0x03, 0x00, 0x00, 0x00,
                  ]);
                  globalThis.h3 = ops.op_native_worker_submit_binary("v2::guard", req3);
                  if (ops.op_native_worker_cancel_binary(globalThis.h3) !== "removed") {
                    throw Error("expected removed for h3");
                  }
                })();
                "#,
            )
            .unwrap();
        // 放行 cmd=2 并等待其算完，此时尚未泵 V8 事件循环。
        // Release cmd=2 and wait until it finishes computing before pumping the V8 event loop.
        {
            let mut state = lock2.lock().unwrap();
            state.1 = true;
            cv2.notify_all();
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let stats = runtime
                .op_state()
                .borrow()
                .borrow::<Registry>()
                .workers
                .get("v2::guard")
                .unwrap()
                .stats();
            if stats.completed == 2 && stats.pending == 0 {
                break;
            }
            assert!(Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        // 此时 p2 尚未交付 V8，且 h3 的 Cancelled 通知也尚未消费；先消费 h3 并触发坏句柄 await，再验证 p2 预算毫发无损。
        // Before pumping p2, await already-ready h3 and a bad handle; verify p2's delivery budget stays completely intact.
        runtime
            .execute_script(
                "v8-guard-4",
                r#"
                globalThis.p3 = Deno.core.ops.op_native_worker_await_binary(globalThis.h3).then(
                  () => { throw Error("h3 should reject as cancelled"); },
                  (err) => String(err),
                );
                globalThis.pBad2 = Deno.core.ops.op_native_worker_await_binary(globalThis.h2).then(
                  () => { throw Error("bad handle should fail"); },
                  (err) => String(err),
                );
                "#,
            )
            .unwrap();
        {
            let state = runtime.op_state();
            let borrowed = state.borrow();
            let reg = borrowed.borrow::<Registry>();
            assert_eq!(reg.pending(), 1);
            assert_eq!(reg.budget_snapshot().pending_deliveries, 1);
            assert_eq!(
                reg.budget_snapshot().in_flight_bytes,
                DELIVERY_FIXED_OVERHEAD_BYTES + 16
            );
        }

        runtime.run_event_loop(Default::default()).await.unwrap();
        runtime
            .execute_script(
                "v8-guard-5",
                r#"
                globalThis.doneGuard = Promise.all([globalThis.p2, globalThis.p3, globalThis.pBad2]).then(([buf, err3, errBad]) => {
                  if (!(buf instanceof Uint8Array) || buf.length !== 16) throw Error("bad p2 response");
                  if (!err3.includes("[CANCELLED]")) throw Error("bad p3 error: " + err3);
                  if (!errBad.includes("[INVALID_ARGUMENT]")) throw Error("bad pBad2 error: " + errBad);
                  return Deno.core.ops.op_native_worker_drain("v2::guard");
                });
                "#,
            )
            .unwrap();
        runtime.run_event_loop(Default::default()).await.unwrap();

        let state = runtime.op_state();
        let borrowed = state.borrow();
        let reg = borrowed.borrow::<Registry>();
        assert_eq!(reg.pending(), 0);
        assert!(!reg.has_pending());
        assert_eq!(reg.budget_snapshot().pending_deliveries, 0);
        assert_eq!(reg.budget_snapshot().in_flight_bytes, 0);
    }

    #[test]
    fn worker_error_code_str_round_trip_and_cancel_flag_bridge() {
        let all = [
            WorkerErrorCode::InvalidArgument,
            WorkerErrorCode::Overloaded,
            WorkerErrorCode::Draining,
            WorkerErrorCode::Cancelled,
            WorkerErrorCode::InputTooLarge,
            WorkerErrorCode::OutputTooLarge,
            WorkerErrorCode::ComputationPanicked,
            WorkerErrorCode::WorkerTerminated,
            WorkerErrorCode::ProtocolFrame,
            WorkerErrorCode::Unavailable,
        ];
        for code in all {
            assert_eq!(WorkerErrorCode::from_code_str(code.as_str()), code);
            let bridged = WorkerError::from_code_str(code.as_str(), "detail");
            assert_eq!(bridged.code, code);
            assert_eq!(bridged.message, "detail");
        }
        assert_eq!(
            WorkerErrorCode::from_code_str("UNKNOWN_CODE"),
            WorkerErrorCode::Unavailable
        );

        let flag = Arc::new(AtomicBool::new(false));
        let cx = WorkerContext {
            cancelled: Arc::clone(&flag),
        };
        let bridged_flag = cx.cancel_flag();
        assert!(!bridged_flag.load(Ordering::Acquire));
        flag.store(true, Ordering::Release);
        assert!(bridged_flag.load(Ordering::Acquire));
        assert!(cx.is_cancelled());
    }

    #[test]
    fn queue_state_unlink_fifo_covers_middle_tail_head_and_singleton() {
        fn dummy_job() -> SlotJob {
            let (tx, _rx) = oneshot::channel();
            SlotJob {
                payload: JobPayload::Text(String::new()),
                enqueued: Instant::now(),
                input_lease: None,
                cancel_flag: Arc::new(AtomicBool::new(false)),
                reply: JobReply::Text(tx),
            }
        }

        let mut q = QueueState::new(5, u32::MAX);
        let h0 = q.alloc_and_push_fifo(1, 1, dummy_job()).unwrap();
        let h1 = q.alloc_and_push_fifo(1, 1, dummy_job()).unwrap();
        let h2 = q.alloc_and_push_fifo(1, 1, dummy_job()).unwrap();
        let h3 = q.alloc_and_push_fifo(1, 1, dummy_job()).unwrap();
        let (s0, s1, s2, s3) = (
            h0.slot_index as usize,
            h1.slot_index as usize,
            h2.slot_index as usize,
            h3.slot_index as usize,
        );
        // 初始链表：s0 <-> s1 <-> s2 <-> s3 / Initial list: s0 <-> s1 <-> s2 <-> s3
        assert_eq!(q.fifo_head, Some(s0));
        assert_eq!(q.fifo_tail, Some(s3));
        assert_eq!(q.queued_count, 4);

        // 1) 摘除中部节点 s1（prev=Some(s0), next=Some(s2)）
        // 1) Unlink middle node s1 (prev=Some(s0), next=Some(s2))
        q.unlink_fifo(s1);
        q.settle_slot(s1, TerminalKind::QueuedCancelled);
        assert_eq!(q.fifo_head, Some(s0));
        assert_eq!(q.fifo_tail, Some(s3));
        assert_eq!(q.slots[s0].prev, None);
        assert_eq!(q.slots[s0].next, Some(s2));
        assert_eq!(q.slots[s2].prev, Some(s0));
        assert_eq!(q.slots[s2].next, Some(s3));
        assert_eq!(q.queued_count, 3);

        // 2) 摘除尾部节点 s3（prev=Some(s2), next=None）
        // 2) Unlink tail node s3 (prev=Some(s2), next=None)
        q.unlink_fifo(s3);
        q.settle_slot(s3, TerminalKind::QueuedCancelled);
        assert_eq!(q.fifo_head, Some(s0));
        assert_eq!(q.fifo_tail, Some(s2));
        assert_eq!(q.slots[s2].prev, Some(s0));
        assert_eq!(q.slots[s2].next, None);
        assert_eq!(q.queued_count, 2);

        // 3) 摘除头部节点 s0（prev=None, next=Some(s2)）
        // 3) Unlink head node s0 (prev=None, next=Some(s2))
        q.unlink_fifo(s0);
        q.settle_slot(s0, TerminalKind::QueuedCancelled);
        assert_eq!(q.fifo_head, Some(s2));
        assert_eq!(q.fifo_tail, Some(s2));
        assert_eq!(q.slots[s2].prev, None);
        assert_eq!(q.slots[s2].next, None);
        assert_eq!(q.queued_count, 1);

        // 4) 摘除唯一节点 s2（prev=None, next=None）
        // 4) Unlink singleton node s2 (prev=None, next=None)
        q.unlink_fifo(s2);
        q.settle_slot(s2, TerminalKind::QueuedCancelled);
        assert_eq!(q.fifo_head, None);
        assert_eq!(q.fifo_tail, None);
        assert_eq!(q.queued_count, 0);
        assert_eq!(q.stats.pending, 0);
        assert_eq!(q.stats.cancelled, 4);
    }

    #[tokio::test]
    async fn binary_unlink_fifo_middle_tail_head_cancel_preserves_order_and_reuses_slots() {
        static UNLINK_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();
        static UNLINK_EXECUTED: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();

        fn gated_compute(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let tag = reader.read_u32()?;
            reader.finish()?;
            UNLINK_EXECUTED
                .get_or_init(|| Mutex::new(Vec::new()))
                .lock()
                .unwrap()
                .push(tag);
            if tag == 1 {
                let (lock, cv) =
                    UNLINK_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap();
                state.0 = true;
                cv.notify_all();
                drop(cv.wait_while(state, |s| !s.1).unwrap());
            }
            Ok(encode_u32_response(op_id, tag))
        }

        let registry = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "unlink-order",
                capacity: 5,
                max_input_bytes: 32,
                max_output_bytes: 32,
                max_in_flight_bytes: 64 * 1024,
                max_pending_deliveries: 32,
                compute: gated_compute,
            }],
            ProcessBudgetConfig::default(),
        )
        .unwrap();

        let task1 = registry
            .submit_binary("unlink-order", &encode_u32_request(1, 1))
            .unwrap();
        let (lock, cv) = UNLINK_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap();
            drop(cv.wait_while(guard, |s| !s.0).unwrap());
        }

        // 排队 [2(head), 3(middle), 4(middle), 5(tail)]。
        // Queue [2(head), 3(middle), 4(middle), 5(tail)].
        let task2 = registry
            .submit_binary("unlink-order", &encode_u32_request(2, 2))
            .unwrap();
        let task3 = registry
            .submit_binary("unlink-order", &encode_u32_request(3, 3))
            .unwrap();
        let task4 = registry
            .submit_binary("unlink-order", &encode_u32_request(4, 4))
            .unwrap();
        let task5 = registry
            .submit_binary("unlink-order", &encode_u32_request(5, 5))
            .unwrap();

        // 依次撤除中部 3 与尾部 5，再追加 6、7（检验 fifo_tail 维护正确与空槽复用），最后撤除头部 2。
        // Cancel middle (3) and tail (5), append 6 and 7 (verifying fifo_tail and slot reuse), then cancel head (2).
        assert_eq!(registry.cancel(task3.handle()), CancelAck::Removed);
        assert_eq!(registry.cancel(task5.handle()), CancelAck::Removed);
        let task6 = registry
            .submit_binary("unlink-order", &encode_u32_request(6, 6))
            .unwrap();
        let task7 = registry
            .submit_binary("unlink-order", &encode_u32_request(7, 7))
            .unwrap();
        assert_eq!(registry.cancel(task2.handle()), CancelAck::Removed);

        {
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cv.notify_all();
        }

        assert_eq!(
            task3.wait().await.unwrap_err().code,
            WorkerErrorCode::Cancelled
        );
        assert_eq!(
            task5.wait().await.unwrap_err().code,
            WorkerErrorCode::Cancelled
        );
        assert_eq!(
            task2.wait().await.unwrap_err().code,
            WorkerErrorCode::Cancelled
        );

        for (task, expected) in [(task1, 1u32), (task4, 4), (task6, 6), (task7, 7)] {
            let frame = task.wait().await.unwrap();
            let mut reader = BinaryFrameReader::from_response(&frame, Some(expected)).unwrap();
            assert_eq!(reader.read_u32().unwrap(), expected);
            reader.finish().unwrap();
        }

        let executed = UNLINK_EXECUTED.get().unwrap().lock().unwrap().clone();
        assert_eq!(executed, vec![1, 4, 6, 7]);

        registry.workers.get("unlink-order").unwrap().drain().await;
        let stats = registry.workers.get("unlink-order").unwrap().stats();
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.completed, 4);
        assert_eq!(stats.cancelled, 3);
        assert_eq!(stats.failed, 0);
        assert_eq!(stats.in_flight_bytes, 0);
        assert_eq!(stats.pending_deliveries, 0);
        assert_eq!(registry.pending(), 0);
    }

    #[tokio::test]
    async fn binary_output_budget_pre_reserves_max_shrinks_on_completion_and_releases_on_error_and_panic()
     {
        static PRE_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();
        static PRE_EXEC_COUNT: AtomicUsize = AtomicUsize::new(0);

        fn pre_reserve_compute(
            input: Vec<u8>,
            _cx: &WorkerContext,
        ) -> Result<Vec<u8>, WorkerError> {
            PRE_EXEC_COUNT.fetch_add(1, Ordering::AcqRel);
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let cmd = reader.read_u32()?;
            reader.finish()?;
            if cmd == 1 {
                let (lock, cv) =
                    PRE_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap();
                state.0 = true;
                cv.notify_all();
                drop(cv.wait_while(state, |s| !s.1).unwrap());
                return Ok(encode_u32_response(op_id, 42));
            }
            if cmd == 2 {
                return Err(WorkerError::invalid_argument("rejected business input"));
            }
            panic!("intentional panic to verify output pre-reserve release");
        }

        let registry = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "pre-reserve",
                capacity: 2,
                max_input_bytes: 64,
                max_output_bytes: 256,
                max_in_flight_bytes: 1024,
                max_pending_deliveries: 4,
                compute: pre_reserve_compute,
            }],
            ProcessBudgetConfig {
                max_in_flight_bytes: 1024,
                max_pending_deliveries: 4,
            },
        )
        .unwrap();

        // 1) 运行期间必须已预留完整 max_output_bytes (256B)；返回 16B 小响应后收缩到 16B，消费后归零。
        // 1) Full max_output_bytes (256B) is reserved while running; shrinks to 16B on completion, then 0 once collected.
        let req1 = encode_u32_request(1, 1);
        assert_eq!(req1.len(), 16);
        let task1 = registry.submit_binary("pre-reserve", &req1).unwrap();
        let (lock, cv) = PRE_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap();
            drop(cv.wait_while(guard, |s| !s.0).unwrap());
        }
        assert_eq!(
            registry.budget_snapshot().in_flight_bytes,
            DELIVERY_FIXED_OVERHEAD_BYTES + 16 + 256
        );
        {
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while registry.workers.get("pre-reserve").unwrap().stats().pending > 0 {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        // 计算已完成但尚未消费：输入 16B 已释放，预留的 256B 已收缩到实际响应 16B。
        // Compute done before consumption: 16B input released, 256B pre-reservation shrunk to actual 16B output.
        assert_eq!(
            registry.budget_snapshot().in_flight_bytes,
            DELIVERY_FIXED_OVERHEAD_BYTES + 16
        );
        let out1 = task1.wait().await.unwrap();
        assert_eq!(out1.len(), 16);
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(registry.budget_snapshot().pending_deliveries, 0);

        // 2) 业务错误与计算 panic 都必须完整归还预留输出预算。
        // 2) Both business error and compute panic release the pre-reserved output budget in full.
        assert_eq!(
            registry
                .submit_binary("pre-reserve", &encode_u32_request(2, 2))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::InvalidArgument
        );
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(
            registry
                .submit_binary("pre-reserve", &encode_u32_request(3, 3))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::ComputationPanicked
        );
        assert_eq!(registry.budget_snapshot().in_flight_bytes, 0);

        // 3) 剩余字节预算不足以容纳 max_output_bytes 时，计算闭包不得被调用，直接返回 OutputTooLarge 并归零。
        // 3) When remaining byte budget cannot fit max_output_bytes, compute is never invoked and OutputTooLarge is returned.
        let before_tight_execs = PRE_EXEC_COUNT.load(Ordering::Acquire);
        let tight = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "tight-pre",
                capacity: 1,
                max_input_bytes: 32,
                max_output_bytes: 256,
                max_in_flight_bytes: DELIVERY_FIXED_OVERHEAD_BYTES + 64,
                max_pending_deliveries: 2,
                compute: pre_reserve_compute,
            }],
            ProcessBudgetConfig {
                max_in_flight_bytes: DELIVERY_FIXED_OVERHEAD_BYTES + 64,
                max_pending_deliveries: 2,
            },
        )
        .unwrap();
        assert_eq!(
            tight
                .submit_binary("tight-pre", &encode_u32_request(4, 1))
                .unwrap()
                .wait()
                .await
                .unwrap_err()
                .code,
            WorkerErrorCode::OutputTooLarge
        );
        assert_eq!(PRE_EXEC_COUNT.load(Ordering::Acquire), before_tight_execs);
        assert_eq!(tight.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(tight.budget_snapshot().pending_deliveries, 0);

        registry.workers.get("pre-reserve").unwrap().drain().await;
        tight.workers.get("tight-pre").unwrap().drain().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn v8_interleaved_multi_worker_completions_return_delivery_budget_to_exact_owning_worker()
    {
        static SLOW_A_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();

        fn slow_worker_a(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let val = reader.read_u32()?;
            reader.finish()?;
            let (lock, cv) =
                SLOW_A_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
            let mut state = lock.lock().unwrap();
            state.0 = true;
            cv.notify_all();
            drop(cv.wait_while(state, |s| !s.1).unwrap());
            let mut writer = BinaryFrameWriter::response(op_id, 256)?;
            writer.write_u32(val)?;
            writer.write_bytes(&[0xAB; 64])?;
            writer.finish()
        }

        fn fast_worker_b(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let val = reader.read_u32()?;
            reader.finish()?;
            Ok(encode_u32_response(op_id, val + 100))
        }

        let workers = Registry::new_with_binary(
            vec![],
            vec![
                BinaryWorkerSpec {
                    name: "w::slow_a",
                    capacity: 2,
                    max_input_bytes: 64,
                    max_output_bytes: 128,
                    max_in_flight_bytes: 4096,
                    max_pending_deliveries: 4,
                    compute: slow_worker_a,
                },
                BinaryWorkerSpec {
                    name: "w::fast_b",
                    capacity: 2,
                    max_input_bytes: 64,
                    max_output_bytes: 64,
                    max_in_flight_bytes: 4096,
                    max_pending_deliveries: 4,
                    compute: fast_worker_b,
                },
            ],
            ProcessBudgetConfig {
                max_in_flight_bytes: 8192,
                max_pending_deliveries: 8,
            },
        )
        .unwrap();

        let mut runtime = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
            extensions: vec![native_workers::init()],
            op_metrics_factory_fn: Some(workers.delivery_metrics()),
            ..Default::default()
        });
        runtime.op_state().borrow_mut().put(workers);

        // 先提交并 await 慢速 worker A，再提交并 await 快速 worker B（乱序交错完成）。
        // Submit and await slow worker A first, then fast worker B (out-of-order completion).
        runtime
            .execute_script(
                "multi-worker-interleave-1",
                r#"
                (() => {
                  const ops = Deno.core.ops;
                  const reqA = new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    0x01, 0x00, 0x00, 0x00,
                    0x04, 0x00, 0x00, 0x00,
                    0x07, 0x00, 0x00, 0x00,
                  ]);
                  const reqB = new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    0x02, 0x00, 0x00, 0x00,
                    0x04, 0x00, 0x00, 0x00,
                    0x09, 0x00, 0x00, 0x00,
                  ]);
                  globalThis.doneB = false;
                  globalThis.doneA = false;
                  const hA = ops.op_native_worker_submit_binary("w::slow_a", reqA);
                  const hB = ops.op_native_worker_submit_binary("w::fast_b", reqB);
                  globalThis.pA = ops.op_native_worker_await_binary(hA).then((buf) => {
                    globalThis.doneA = buf.length === 84;
                    return buf.length;
                  });
                  globalThis.pB = ops.op_native_worker_await_binary(hB).then((buf) => {
                    globalThis.doneB = buf.length === 16;
                    return buf.length;
                  });
                })();
                "#,
            )
            .unwrap();

        // 等待 worker A 进入阻塞点且 worker B 已完成计算。
        // Wait until worker A blocks at its gate and worker B finishes computing.
        let (lock, cv) = SLOW_A_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap();
            drop(cv.wait_while(guard, |s| !s.0).unwrap());
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while runtime
            .op_state()
            .borrow()
            .borrow::<Registry>()
            .workers
            .get("w::fast_b")
            .unwrap()
            .stats()
            .completed
            < 1
        {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }

        // 在 worker A 仍阻塞期间短暂泵 V8 事件循环，让后提交的 worker B 先交付 V8！
        // Pump V8 briefly while worker A stays blocked so worker B delivers out-of-order first!
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(30),
            runtime.run_event_loop(Default::default()),
        )
        .await;
        runtime
            .execute_script(
                "multi-worker-interleave-mid",
                "if (!globalThis.doneB || globalThis.doneA) throw Error('expected B delivered before A');",
            )
            .unwrap();

        // 核对每个 Worker 精确的预算归属：worker B 必须已精确归零，worker A 保持精确的自身在途字节与 1 条待交付！
        // Verify exact per-worker budget ownership: worker B is 0 while worker A holds its exact own bytes & 1 pending delivery!
        {
            let state = runtime.op_state();
            let borrowed = state.borrow();
            let reg = borrowed.borrow::<Registry>();
            let stats_b = reg.workers.get("w::fast_b").unwrap().stats();
            let stats_a = reg.workers.get("w::slow_a").unwrap().stats();
            assert_eq!(stats_b.pending_deliveries, 0);
            assert_eq!(stats_b.in_flight_bytes, 0);
            assert_eq!(stats_a.pending_deliveries, 1);
            assert_eq!(
                stats_a.in_flight_bytes,
                DELIVERY_FIXED_OVERHEAD_BYTES + 16 + 128
            );
            assert_eq!(reg.budget_snapshot().pending_deliveries, 1);
            assert_eq!(
                reg.budget_snapshot().in_flight_bytes,
                DELIVERY_FIXED_OVERHEAD_BYTES + 16 + 128
            );
        }

        // 放行 worker A 并完成全部交付与 drain，所有每 Worker 与进程级指标必须归零。
        // Release worker A and finish delivery + drains; all per-worker and process budgets return to 0.
        {
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cv.notify_all();
        }
        runtime.run_event_loop(Default::default()).await.unwrap();
        runtime
            .execute_script(
                "multi-worker-interleave-end",
                r#"
                if (!globalThis.doneA || !globalThis.doneB) throw Error('expected both A and B delivered');
                globalThis.drained = Promise.all([
                  Deno.core.ops.op_native_worker_drain("w::slow_a"),
                  Deno.core.ops.op_native_worker_drain("w::fast_b"),
                ]);
                "#,
            )
            .unwrap();
        runtime.run_event_loop(Default::default()).await.unwrap();

        let state = runtime.op_state();
        let borrowed = state.borrow();
        let reg = borrowed.borrow::<Registry>();
        assert_eq!(reg.pending(), 0);
        assert_eq!(
            reg.workers
                .get("w::slow_a")
                .unwrap()
                .stats()
                .in_flight_bytes,
            0
        );
        assert_eq!(
            reg.workers
                .get("w::slow_a")
                .unwrap()
                .stats()
                .pending_deliveries,
            0
        );
        assert_eq!(
            reg.workers
                .get("w::fast_b")
                .unwrap()
                .stats()
                .in_flight_bytes,
            0
        );
        assert_eq!(
            reg.workers
                .get("w::fast_b")
                .unwrap()
                .stats()
                .pending_deliveries,
            0
        );
        assert_eq!(reg.budget_snapshot().in_flight_bytes, 0);
        assert_eq!(reg.budget_snapshot().pending_deliveries, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn registry_pending_breakdown_is_non_overlapping_across_queued_running_delivery_and_drain()
     {
        static BREAKDOWN_GATE: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();

        fn gated_breakdown(input: Vec<u8>, _cx: &WorkerContext) -> Result<Vec<u8>, WorkerError> {
            let mut reader = BinaryFrameReader::from_request(&input, None)?;
            let op_id = reader.header().op_id;
            let tag = reader.read_u32()?;
            reader.finish()?;
            if tag == 1 {
                let (lock, cv) =
                    BREAKDOWN_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
                let mut state = lock.lock().unwrap();
                state.0 = true;
                cv.notify_all();
                drop(cv.wait_while(state, |s| !s.1).unwrap());
            }
            Ok(encode_u32_response(op_id, tag))
        }

        let workers = Registry::new_with_binary(
            vec![],
            vec![BinaryWorkerSpec {
                name: "w::breakdown",
                capacity: 4,
                max_input_bytes: 64,
                max_output_bytes: 64,
                max_in_flight_bytes: 4096,
                max_pending_deliveries: 8,
                compute: gated_breakdown,
            }],
            ProcessBudgetConfig::default(),
        )
        .unwrap();

        let mut runtime = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
            extensions: vec![native_workers::init()],
            op_metrics_factory_fn: Some(workers.delivery_metrics()),
            ..Default::default()
        });
        runtime.op_state().borrow_mut().put(workers);

        // 提交 1 个运行中任务（已 await）+ 1 个排队中任务（未 await）：无重叠计数必须精确为 running=1, queued=1, awaiting_delivery=0, total=2！
        // Submit 1 running (awaited) + 1 queued (un-awaited): non-overlapping breakdown must be running=1, queued=1, awaiting_delivery=0, total=2!
        runtime
            .execute_script(
                "breakdown-1",
                r#"
                (() => {
                  const ops = Deno.core.ops;
                  const mk = (tag) => new Uint8Array([
                    0x02, 0x00, 0x00, 0x00,
                    tag, 0x00, 0x00, 0x00,
                    0x04, 0x00, 0x00, 0x00,
                    tag, 0x00, 0x00, 0x00,
                  ]);
                  globalThis.h1 = ops.op_native_worker_submit_binary("w::breakdown", mk(1));
                  globalThis.p1 = ops.op_native_worker_await_binary(globalThis.h1);
                })();
                "#,
            )
            .unwrap();
        let (lock, cv) =
            BREAKDOWN_GATE.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        {
            let guard = lock.lock().unwrap();
            drop(cv.wait_while(guard, |s| !s.0).unwrap());
        }
        runtime
            .execute_script(
                "breakdown-2",
                r#"
                const req2 = new Uint8Array([
                  0x02, 0x00, 0x00, 0x00,
                  0x02, 0x00, 0x00, 0x00,
                  0x04, 0x00, 0x00, 0x00,
                  0x02, 0x00, 0x00, 0x00,
                ]);
                globalThis.h2 = Deno.core.ops.op_native_worker_submit_binary("w::breakdown", req2);
                "#,
            )
            .unwrap();
        {
            let state = runtime.op_state();
            let borrowed = state.borrow();
            let reg = borrowed.borrow::<Registry>();
            let b = reg.pending_breakdown();
            assert_eq!(b.running, 1);
            assert_eq!(b.queued, 1);
            assert_eq!(b.awaiting_delivery, 0);
            assert_eq!(b.active_drains, 0);
            assert_eq!(b.stopping_threads, 0);
            assert_eq!(reg.pending(), 2);
            assert!(reg.has_pending());
        }

        // 放行计算并等待两个任务均算完，但先不泵 V8 且不 await h2：queued=0, running=0, awaiting_delivery=2, total=2！
        // Release compute until both finish without pumping V8 or awaiting h2: queued=0, running=0, awaiting_delivery=2, total=2!
        {
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while runtime
            .op_state()
            .borrow()
            .borrow::<Registry>()
            .workers
            .get("w::breakdown")
            .unwrap()
            .stats()
            .completed
            < 2
        {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        {
            let state = runtime.op_state();
            let borrowed = state.borrow();
            let reg = borrowed.borrow::<Registry>();
            let b = reg.pending_breakdown();
            assert_eq!(b.running, 0);
            assert_eq!(b.queued, 0);
            assert_eq!(b.awaiting_delivery, 2);
            assert_eq!(reg.pending(), 2);
        }

        // 消费 p1（泵 V8）并释放 h2 后，全部归零；再测 drain 完成归零。
        // Deliver p1 via V8 and release h2 -> breakdown returns to 0; then drain cleanly.
        runtime.run_event_loop(Default::default()).await.unwrap();
        runtime
            .execute_script(
                "breakdown-3",
                r#"
                if (!Deno.core.ops.op_native_worker_release_binary(globalThis.h2)) {
                  throw Error("expected h2 release");
                }
                globalThis.drained = Deno.core.ops.op_native_worker_drain("w::breakdown");
                "#,
            )
            .unwrap();
        runtime.run_event_loop(Default::default()).await.unwrap();

        let state = runtime.op_state();
        let borrowed = state.borrow();
        let reg = borrowed.borrow::<Registry>();
        assert_eq!(reg.pending_breakdown(), PendingWorkBreakdown::default());
        assert_eq!(reg.pending(), 0);
        assert!(!reg.has_pending());
    }
}
