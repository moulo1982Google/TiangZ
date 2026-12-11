//! Gate 端点级外部线协议编解码器、自定义 TCP 增量分帧器、有界 RPC 关联表与广播复用缓存。
//! Endpoint-level external wire codec, custom TCP incremental framer, bounded RPC correlation
//! table, and shareable broadcast encoding cache for Gate outer endpoints.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use bytes::{Buf, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::buffer_budget::{BufferBudget, BufferReservation};

/// 默认外部协议编解码器标识，沿用既有 `[u16 BE msgcode][protobuf payload]` 字节路径。
/// Default external wire codec id keeping the legacy `[u16 BE msgcode][protobuf payload]` wire path.
pub const DEFAULT_EXTERNAL_WIRE_CODEC_ID: &str = "tiangz-v1";

/// 默认外部协议版本号。 / Default external wire codec version.
pub const DEFAULT_EXTERNAL_WIRE_CODEC_VERSION: u32 = 1;

/// 逻辑消息类受信任 Rust 自定义编解码器（支持 TCP 长度前缀 / WebSocket / KCP / Auto 外网）。
/// Trusted Rust logical-message custom codec supporting length-prefixed TCP, WebSocket, KCP, and Auto outer.
pub const EXTERNAL_ENVELOPE_V1_CODEC_ID: &str = "external-envelope-v1";

/// 显式 `outer/tcp` 自定义增量 TCP 分帧编解码器（独立 4 字节魔数与小端长度头）。
/// Explicit `outer/tcp` custom incremental TCP framer codec with its own 4-byte magic and LE header.
pub const CUSTOM_TCP_FRAME_V1_CODEC_ID: &str = "custom-tcp-frame-v1";

/// 不可共享广播编码的每连接有状态外部编解码器（每连接独立会话标签与递增序号掩码）。
/// Non-shareable per-session stateful external codec using connection-scoped session tags and sequence masking.
pub const SESSION_STATEFUL_V1_CODEC_ID: &str = "session-stateful-v1";

/// 外部逻辑帧与标准帧的最大字节上限（与既有 1 MiB 帧契约一致）。
/// Maximum external wire/decoded frame size in bytes (matching the existing 1 MiB frame contract).
pub const EXTERNAL_MAX_FRAME_LEN: usize = 1024 * 1024;

/// 内部服务协议消息号起点（闭区间）。 / Start of the reserved inner msgcode range (inclusive).
pub const EXTERNAL_INNER_MSGCODE_START: u16 = 20_000;

/// 内部服务协议消息号终点（开区间）。 / End of the reserved inner msgcode range (exclusive).
pub const EXTERNAL_INNER_MSGCODE_END_EXCLUSIVE: u16 = 30_000;

/// 默认最大解码扩张比。 / Default maximum decode expansion ratio.
pub const DEFAULT_MAX_EXPANSION_RATIO: u32 = 4;

/// 允许配置的最大解码扩张比上界。 / Upper bound for configurable decode expansion ratio.
pub const MAX_ALLOWED_EXPANSION_RATIO: u32 = 64;

/// 默认每连接最大在途外部 RPC 关联条目数。 / Default max pending external RPC correlations per connection.
pub const DEFAULT_MAX_PENDING_RPCS: usize = 1_024;

/// 允许配置的每连接最大在途外部 RPC 关联条目数上界。 / Upper bound for configurable pending RPC correlations.
pub const MAX_ALLOWED_PENDING_RPCS: usize = 65_536;

/// 默认外部 RPC 关联条目超时时间（毫秒）。 / Default timeout for pending external RPC correlations in ms.
pub const DEFAULT_PENDING_RPC_TIMEOUT_MS: u64 = 30_000;

/// 允许配置的最小/最大外部 RPC 关联超时时间（毫秒）。 / Minimum and maximum configurable pending RPC timeout in ms.
pub const MIN_PENDING_RPC_TIMEOUT_MS: u64 = 100;
pub const MAX_PENDING_RPC_TIMEOUT_MS: u64 = 300_000;

/// 默认自定义 TCP 部分帧最大累计缓冲字节数。 / Default max buffered partial TCP frame bytes.
pub const DEFAULT_MAX_PARTIAL_FRAME_BYTES: usize = EXTERNAL_MAX_FRAME_LEN + 64;

/// 允许配置的最小/最大自定义 TCP 部分帧缓冲字节数。 / Minimum and maximum configurable partial TCP frame buffer bytes.
pub const MIN_PARTIAL_FRAME_BYTES: usize = 16;
pub const MAX_PARTIAL_FRAME_BYTES: usize = EXTERNAL_MAX_FRAME_LEN * 2;

/// 默认自定义 TCP 原始部分帧超时时间（毫秒）。 / Default timeout for an incomplete partial TCP frame in ms.
pub const DEFAULT_PARTIAL_FRAME_TIMEOUT_MS: u64 = 5_000;

/// 允许配置的最小/最大自定义 TCP 原始部分帧超时时间（毫秒）。 / Minimum and maximum configurable partial frame timeout in ms.
pub const MIN_PARTIAL_FRAME_TIMEOUT_MS: u64 = 10;
pub const MAX_PARTIAL_FRAME_TIMEOUT_MS: u64 = 60_000;

/// 默认单帧解析最大步数（防恶意高频字段/指令 DoS）。 / Default maximum parse steps per frame.
pub const DEFAULT_MAX_PARSE_STEPS: usize = 4_096;

/// 允许配置的最大解析步数上界。 / Upper bound for configurable parse steps per frame.
pub const MAX_ALLOWED_PARSE_STEPS: usize = 1_000_000;

/// 自定义逻辑包络 `external-envelope-v1` 魔数。 / Wire magic for `external-envelope-v1`.
pub const EXTERNAL_ENVELOPE_MAGIC: &[u8; 2] = b"XE";

/// 自定义增量 TCP 分帧 `custom-tcp-frame-v1` 魔数。 / Wire magic for `custom-tcp-frame-v1`.
pub const CUSTOM_TCP_FRAME_MAGIC: &[u8; 4] = b"TZCF";

/// 自定义增量 TCP 分帧固定头字节数（4 魔数 + 1 版本 + 1 标志 + 4 小端载荷长度）。
/// Fixed header size for `custom-tcp-frame-v1` (4 magic + 1 version + 1 flags + 4 LE body length).
pub const CUSTOM_TCP_FRAME_HEADER_LEN: usize = 10;

/// 每连接不可共享有状态编解码器 `session-stateful-v1` 魔数。 / Wire magic for `session-stateful-v1`.
pub const SESSION_STATEFUL_MAGIC: &[u8; 2] = b"XS";

const FLAG_HAS_EXTERNAL_RPC_ID: u8 = 0x01;
const FLAG_COMPACT_ZERO_RUN: u8 = 0x02;
const ALLOWED_ENVELOPE_FLAGS: u8 = FLAG_HAS_EXTERNAL_RPC_ID | FLAG_COMPACT_ZERO_RUN;
const ALLOWED_STATEFUL_FLAGS: u8 = FLAG_HAS_EXTERNAL_RPC_ID;
const PROTOBUF_RPC_ID_FIELD_NUMBER: u64 = 90;
const PROTOBUF_RPC_ID_TAG_BYTES: [u8; 2] = [0xD0, 0x05];

static NEXT_SESSION_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 端点传输协议种类，用于冷配置阶段校验编解码器支持的传输集合。
/// Endpoint transport kind used during cold-config validation of codec transport compatibility.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ExternalTransportKind {
    Auto,
    Tcp,
    WebSocket,
    Kcp,
}

/// 端点受众分类，用于拒绝在 `inner` 上配置非默认外部编解码器并约束自定义 TCP 分帧。
/// Endpoint audience used to forbid non-default external codecs on `inner` and gate custom TCP framing.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ExternalEndpointAudience {
    Mixed,
    Inner,
    Outer,
}

/// TCP 出站线封装方式：默认附加 4 字节大端长度头，自定义 TCP 分帧原样写出完整线字节。
/// Outbound TCP wire framing mode: standard 4-byte BE length prefix vs verbatim custom TCP wire bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutboundWireFraming {
    #[default]
    StandardLengthPrefixed,
    RawCustomTcpWire,
}

/// 单个外部 listener 的 `externalWireCodec` 冷配置。
/// Cold configuration for one outer listener's `externalWireCodec`.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalWireCodecConfig {
    /// 已登记的受信任 Rust 编解码器标识，默认 `"tiangz-v1"`。
    /// Registered trusted Rust codec identifier; defaults to `"tiangz-v1"`.
    #[serde(default = "default_codec_id")]
    pub codec_id: String,
    /// 编解码器协议版本号，默认 `1`；连接中途保持协商版本不变。
    /// Codec protocol version; defaults to `1` and stays fixed for the lifetime of a connection.
    #[serde(default = "default_codec_version")]
    pub version: u32,
    /// 可选覆盖单条线帧最大字节数（必须 `2..=descriptor.max_wire_frame_bytes`）。
    /// Optional override for maximum wire frame size (`2..=descriptor.max_wire_frame_bytes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wire_frame_bytes: Option<usize>,
    /// 可选覆盖解码后标准外部逻辑帧最大字节数（必须 `2..=descriptor.max_decoded_bytes`）。
    /// Optional override for maximum decoded standard frame size (`2..=descriptor.max_decoded_bytes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_decoded_bytes: Option<usize>,
    /// 可选覆盖最大解码扩张比（必须 `1..=64`）。
    /// Optional override for maximum decode expansion ratio (`1..=64`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_expansion_ratio: Option<u32>,
    /// 可选覆盖每连接外部↔内部 RPC 关联表最大在途条数（必须 `1..=65536`）。
    /// Optional override for maximum pending external-to-internal RPC correlations (`1..=65536`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_pending_rpcs: Option<usize>,
    /// 可选覆盖每条 RPC 关联项的生存期限（毫秒，必须 `100..=300000`）。
    /// Optional override for pending RPC correlation timeout in milliseconds (`100..=300000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rpc_timeout_ms: Option<u64>,
    /// 可选覆盖自定义 TCP 增量分帧的累计部分帧字节上限（必须 `16..=2097152`）。
    /// Optional override for cumulative partial TCP frame byte cap (`16..=2097152`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_partial_frame_bytes: Option<usize>,
    /// 可选覆盖自定义 TCP 原始部分帧截止时间（毫秒，必须 `10..=60000`）。
    /// Optional override for original partial TCP frame timeout in milliseconds (`10..=60000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_frame_timeout_ms: Option<u64>,
    /// 可选覆盖单帧解析最大步数（必须 `1..=1000000`）。
    /// Optional override for maximum per-frame parse steps (`1..=1000000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parse_steps: Option<usize>,
    /// 可选显式允许产出的外部 msgcode 白名单（禁止空表、0、内部段 `20000..30000` 与重复项）。
    /// Optional explicit allowlist of outer msgcodes (rejects empty, 0, inner `20000..30000`, and duplicates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_msgcodes: Option<Vec<u16>>,
}

impl Default for ExternalWireCodecConfig {
    fn default() -> Self {
        Self {
            codec_id: default_codec_id(),
            version: default_codec_version(),
            max_wire_frame_bytes: None,
            max_decoded_bytes: None,
            max_expansion_ratio: None,
            max_pending_rpcs: None,
            pending_rpc_timeout_ms: None,
            max_partial_frame_bytes: None,
            partial_frame_timeout_ms: None,
            max_parse_steps: None,
            allowed_msgcodes: None,
        }
    }
}

fn default_codec_id() -> String {
    DEFAULT_EXTERNAL_WIRE_CODEC_ID.to_string()
}

fn default_codec_version() -> u32 {
    DEFAULT_EXTERNAL_WIRE_CODEC_VERSION
}

/// 编解码器内核分类。 / Built-in trusted codec engine kind.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BuiltinExternalCodecKind {
    TiangzV1,
    ExternalEnvelopeV1,
    CustomTcpFrameV1,
    SessionStatefulV1,
}

/// 已登记外部编解码器的静态元数据描述符（支持传输、帧上界、广播共享声明与协议指纹）。
/// Static descriptor of a registered external wire codec (transports, frame bounds, broadcast shareability, and fingerprint).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalWireCodecDescriptor {
    pub kind: BuiltinExternalCodecKind,
    pub codec_id: &'static str,
    pub version: u32,
    pub supported_transports: &'static [ExternalTransportKind],
    pub uses_custom_tcp_framer: bool,
    pub shareable_broadcast_encoding: bool,
    pub capability_bits: u64,
    pub max_wire_frame_bytes: usize,
    pub max_decoded_bytes: usize,
    pub protocol_fingerprint: [u8; 32],
}

impl ExternalWireCodecDescriptor {
    /// 判断是否允许在指定传输协议上运行。 / Checks whether this codec supports the given transport kind.
    pub fn supports_transport(&self, transport: ExternalTransportKind) -> bool {
        self.supported_transports.contains(&transport)
    }

    /// 判断是否为默认 `tiangz-v1` v1 透传路径。 / Returns true for the default `tiangz-v1` v1 passthrough codec.
    pub fn is_default_passthrough(&self) -> bool {
        self.kind == BuiltinExternalCodecKind::TiangzV1
            && self.version == DEFAULT_EXTERNAL_WIRE_CODEC_VERSION
    }
}

/// 经冷配置校验后的完整端点外部编解码器规格，启动期一次解析并在连接创建时零开销克隆。
/// Validated cold-config external wire codec specification resolved once at startup and cloned per connection.
#[derive(Clone, Debug)]
pub struct ResolvedExternalWireCodec {
    pub descriptor: ExternalWireCodecDescriptor,
    pub max_wire_frame_bytes: usize,
    pub max_decoded_bytes: usize,
    pub max_expansion_ratio: u32,
    pub max_pending_rpcs: usize,
    pub pending_rpc_timeout: Duration,
    pub max_partial_frame_bytes: usize,
    pub partial_frame_timeout: Duration,
    pub max_parse_steps: usize,
    pub allowed_msgcodes: Option<Arc<HashSet<u16>>>,
    pub capability_fingerprint: [u8; 32],
}

impl ResolvedExternalWireCodec {
    /// 返回默认 `tiangz-v1` v1 解析结果。 / Returns the default resolved `tiangz-v1` v1 specification.
    pub fn default_tiangz_v1() -> Self {
        resolve_external_wire_codec(
            None,
            ExternalTransportKind::Auto,
            ExternalEndpointAudience::Mixed,
        )
        .expect("default tiangz-v1 codec must always resolve")
    }

    /// 是否可直接走既有零拷贝 `tiangz-v1` 字节路径（无白名单覆盖与非默认帧上限）。
    /// Returns true when the connection can take the exact legacy zero-copy `tiangz-v1` byte path.
    pub fn is_zero_copy_passthrough(&self) -> bool {
        self.descriptor.is_default_passthrough()
            && self.allowed_msgcodes.is_none()
            && self.max_wire_frame_bytes == EXTERNAL_MAX_FRAME_LEN
            && self.max_decoded_bytes == EXTERNAL_MAX_FRAME_LEN
    }

    /// 返回该端点外部连接的 TCP 出站封装方式。 / Returns the outbound TCP wire framing mode for outer connections.
    pub fn outbound_wire_framing(&self) -> OutboundWireFraming {
        if self.descriptor.uses_custom_tcp_framer {
            OutboundWireFraming::RawCustomTcpWire
        } else {
            OutboundWireFraming::StandardLengthPrefixed
        }
    }

    /// 校验标准外部逻辑帧的 `msgcode` 是否允许由此 codec 产出或发出。
    /// Checks whether `msgcode` is permitted for an outer connection on this codec.
    pub fn validate_outer_msgcode(&self, msgcode: u16) -> Result<()> {
        if msgcode == 0 {
            bail!("external wire codec rejected zero msgcode");
        }
        if (EXTERNAL_INNER_MSGCODE_START..EXTERNAL_INNER_MSGCODE_END_EXCLUSIVE).contains(&msgcode) {
            bail!("external wire codec cannot emit or accept inner msgcode {msgcode}");
        }
        if let Some(allowlist) = &self.allowed_msgcodes
            && !allowlist.contains(&msgcode)
        {
            bail!(
                "external wire codec {} v{} does not allow msgcode {}",
                self.descriptor.codec_id,
                self.descriptor.version,
                msgcode
            );
        }
        Ok(())
    }

    /// 为新建立的外部连接创建有界状态的编解码会话。 / Creates a bounded per-connection codec session for a new outer connection.
    pub fn create_session(&self, connection_id: u64) -> ExternalWireCodecSession {
        ExternalWireCodecSession::new(self.clone(), connection_id)
    }

    /// 为显式 `outer/tcp` 自定义分帧端点构造增量 TCP 分帧器。
    /// Creates the incremental TCP framer for an explicit `outer/tcp` custom-framer endpoint.
    pub fn create_tcp_framer(&self) -> Result<Box<dyn TcpIncrementalFramer>> {
        match self.descriptor.kind {
            BuiltinExternalCodecKind::CustomTcpFrameV1 => {
                Ok(Box::new(CustomTcpFrameV1Framer::new(
                    self.max_wire_frame_bytes.min(self.max_partial_frame_bytes),
                )))
            }
            _ => bail!(
                "codec {} v{} does not provide a custom TCP incremental framer",
                self.descriptor.codec_id,
                self.descriptor.version
            ),
        }
    }
}

/// 查询已构建登记的受信任 Rust 外部编解码器描述符。
/// Looks up a registered trusted Rust external wire codec descriptor by `(codec_id, version)`.
pub fn lookup_external_wire_codec(
    codec_id: &str,
    version: u32,
) -> Option<ExternalWireCodecDescriptor> {
    const ALL_TRANSPORTS: &[ExternalTransportKind] = &[
        ExternalTransportKind::Auto,
        ExternalTransportKind::Tcp,
        ExternalTransportKind::WebSocket,
        ExternalTransportKind::Kcp,
    ];
    const TCP_ONLY: &[ExternalTransportKind] = &[ExternalTransportKind::Tcp];

    match (codec_id, version) {
        (DEFAULT_EXTERNAL_WIRE_CODEC_ID, 1) => Some(ExternalWireCodecDescriptor {
            kind: BuiltinExternalCodecKind::TiangzV1,
            codec_id: DEFAULT_EXTERNAL_WIRE_CODEC_ID,
            version: 1,
            supported_transports: ALL_TRANSPORTS,
            uses_custom_tcp_framer: false,
            shareable_broadcast_encoding: true,
            capability_bits: 0x0001,
            max_wire_frame_bytes: EXTERNAL_MAX_FRAME_LEN,
            max_decoded_bytes: EXTERNAL_MAX_FRAME_LEN,
            protocol_fingerprint: compute_descriptor_fingerprint(
                DEFAULT_EXTERNAL_WIRE_CODEC_ID,
                1,
                false,
                true,
                0x0001,
            ),
        }),
        (EXTERNAL_ENVELOPE_V1_CODEC_ID, 1) => Some(ExternalWireCodecDescriptor {
            kind: BuiltinExternalCodecKind::ExternalEnvelopeV1,
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID,
            version: 1,
            supported_transports: ALL_TRANSPORTS,
            uses_custom_tcp_framer: false,
            shareable_broadcast_encoding: true,
            capability_bits: 0x0003,
            max_wire_frame_bytes: EXTERNAL_MAX_FRAME_LEN,
            max_decoded_bytes: EXTERNAL_MAX_FRAME_LEN,
            protocol_fingerprint: compute_descriptor_fingerprint(
                EXTERNAL_ENVELOPE_V1_CODEC_ID,
                1,
                false,
                true,
                0x0003,
            ),
        }),
        (CUSTOM_TCP_FRAME_V1_CODEC_ID, 1) => Some(ExternalWireCodecDescriptor {
            kind: BuiltinExternalCodecKind::CustomTcpFrameV1,
            codec_id: CUSTOM_TCP_FRAME_V1_CODEC_ID,
            version: 1,
            supported_transports: TCP_ONLY,
            uses_custom_tcp_framer: true,
            shareable_broadcast_encoding: true,
            capability_bits: 0x0007,
            max_wire_frame_bytes: EXTERNAL_MAX_FRAME_LEN,
            max_decoded_bytes: EXTERNAL_MAX_FRAME_LEN,
            protocol_fingerprint: compute_descriptor_fingerprint(
                CUSTOM_TCP_FRAME_V1_CODEC_ID,
                1,
                true,
                true,
                0x0007,
            ),
        }),
        (SESSION_STATEFUL_V1_CODEC_ID, 1) => Some(ExternalWireCodecDescriptor {
            kind: BuiltinExternalCodecKind::SessionStatefulV1,
            codec_id: SESSION_STATEFUL_V1_CODEC_ID,
            version: 1,
            supported_transports: ALL_TRANSPORTS,
            uses_custom_tcp_framer: false,
            shareable_broadcast_encoding: false,
            capability_bits: 0x0009,
            max_wire_frame_bytes: EXTERNAL_MAX_FRAME_LEN,
            max_decoded_bytes: EXTERNAL_MAX_FRAME_LEN,
            protocol_fingerprint: compute_descriptor_fingerprint(
                SESSION_STATEFUL_V1_CODEC_ID,
                1,
                false,
                false,
                0x0009,
            ),
        }),
        _ => None,
    }
}

/// 严格校验端点 `externalWireCodec` 冷配置并解析为运行时规格。
/// Strictly validates an endpoint's `externalWireCodec` cold config and resolves its runtime spec.
pub fn resolve_external_wire_codec(
    config: Option<&ExternalWireCodecConfig>,
    protocol: ExternalTransportKind,
    audience: ExternalEndpointAudience,
) -> Result<ResolvedExternalWireCodec> {
    let owned_default;
    let cfg = match config {
        Some(cfg) => cfg,
        None => {
            owned_default = ExternalWireCodecConfig::default();
            &owned_default
        }
    };
    if cfg.codec_id.trim().is_empty()
        || cfg.codec_id.len() > 64
        || !cfg
            .codec_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("externalWireCodec.codecId must be 1..=64 ASCII [A-Za-z0-9._-] bytes");
    }
    let Some(descriptor) = lookup_external_wire_codec(&cfg.codec_id, cfg.version) else {
        bail!(
            "unregistered externalWireCodec: codecId={} version={}",
            cfg.codec_id,
            cfg.version
        );
    };

    if audience == ExternalEndpointAudience::Inner && cfg != &ExternalWireCodecConfig::default() {
        bail!(
            "non-default externalWireCodec configuration is forbidden on an inner endpoint (codecId={} version={})",
            descriptor.codec_id,
            descriptor.version
        );
    }
    if !descriptor.supports_transport(protocol) {
        bail!(
            "externalWireCodec {} v{} does not support transport {:?}",
            descriptor.codec_id,
            descriptor.version,
            protocol
        );
    }
    if descriptor.uses_custom_tcp_framer
        && (audience != ExternalEndpointAudience::Outer || protocol != ExternalTransportKind::Tcp)
    {
        bail!(
            "custom TCP incremental framer codec {} v{} requires explicit audience=outer and protocol=tcp",
            descriptor.codec_id,
            descriptor.version
        );
    }

    let max_wire_frame_bytes = cfg
        .max_wire_frame_bytes
        .unwrap_or(descriptor.max_wire_frame_bytes);
    if !(2..=descriptor.max_wire_frame_bytes).contains(&max_wire_frame_bytes) {
        bail!(
            "externalWireCodec.maxWireFrameBytes must be between 2 and {}",
            descriptor.max_wire_frame_bytes
        );
    }

    let max_decoded_bytes = cfg
        .max_decoded_bytes
        .unwrap_or(descriptor.max_decoded_bytes);
    if !(2..=descriptor.max_decoded_bytes).contains(&max_decoded_bytes) {
        bail!(
            "externalWireCodec.maxDecodedBytes must be between 2 and {}",
            descriptor.max_decoded_bytes
        );
    }

    let max_expansion_ratio = cfg
        .max_expansion_ratio
        .unwrap_or(DEFAULT_MAX_EXPANSION_RATIO);
    if !(1..=MAX_ALLOWED_EXPANSION_RATIO).contains(&max_expansion_ratio) {
        bail!(
            "externalWireCodec.maxExpansionRatio must be between 1 and {MAX_ALLOWED_EXPANSION_RATIO}"
        );
    }

    let max_pending_rpcs = cfg.max_pending_rpcs.unwrap_or(DEFAULT_MAX_PENDING_RPCS);
    if !(1..=MAX_ALLOWED_PENDING_RPCS).contains(&max_pending_rpcs) {
        bail!("externalWireCodec.maxPendingRpcs must be between 1 and {MAX_ALLOWED_PENDING_RPCS}");
    }

    let pending_rpc_timeout_ms = cfg
        .pending_rpc_timeout_ms
        .unwrap_or(DEFAULT_PENDING_RPC_TIMEOUT_MS);
    if !(MIN_PENDING_RPC_TIMEOUT_MS..=MAX_PENDING_RPC_TIMEOUT_MS).contains(&pending_rpc_timeout_ms)
    {
        bail!(
            "externalWireCodec.pendingRpcTimeoutMs must be between {MIN_PENDING_RPC_TIMEOUT_MS} and {MAX_PENDING_RPC_TIMEOUT_MS}"
        );
    }

    let max_partial_frame_bytes = cfg
        .max_partial_frame_bytes
        .unwrap_or_else(|| DEFAULT_MAX_PARTIAL_FRAME_BYTES.min(MAX_PARTIAL_FRAME_BYTES));
    if !(MIN_PARTIAL_FRAME_BYTES..=MAX_PARTIAL_FRAME_BYTES).contains(&max_partial_frame_bytes) {
        bail!(
            "externalWireCodec.maxPartialFrameBytes must be between {MIN_PARTIAL_FRAME_BYTES} and {MAX_PARTIAL_FRAME_BYTES}"
        );
    }

    let partial_frame_timeout_ms = cfg
        .partial_frame_timeout_ms
        .unwrap_or(DEFAULT_PARTIAL_FRAME_TIMEOUT_MS);
    if !(MIN_PARTIAL_FRAME_TIMEOUT_MS..=MAX_PARTIAL_FRAME_TIMEOUT_MS)
        .contains(&partial_frame_timeout_ms)
    {
        bail!(
            "externalWireCodec.partialFrameTimeoutMs must be between {MIN_PARTIAL_FRAME_TIMEOUT_MS} and {MAX_PARTIAL_FRAME_TIMEOUT_MS}"
        );
    }

    let max_parse_steps = cfg.max_parse_steps.unwrap_or(DEFAULT_MAX_PARSE_STEPS);
    if !(1..=MAX_ALLOWED_PARSE_STEPS).contains(&max_parse_steps) {
        bail!("externalWireCodec.maxParseSteps must be between 1 and {MAX_ALLOWED_PARSE_STEPS}");
    }

    let allowed_msgcodes = match &cfg.allowed_msgcodes {
        None => None,
        Some(list) => {
            if list.is_empty() {
                bail!("externalWireCodec.allowedMsgcodes must not be empty when specified");
            }
            let mut set = HashSet::with_capacity(list.len());
            for &code in list {
                if code == 0 {
                    bail!("externalWireCodec.allowedMsgcodes must not contain 0");
                }
                if (EXTERNAL_INNER_MSGCODE_START..EXTERNAL_INNER_MSGCODE_END_EXCLUSIVE)
                    .contains(&code)
                {
                    bail!("externalWireCodec.allowedMsgcodes cannot include inner msgcode {code}");
                }
                if !set.insert(code) {
                    bail!("externalWireCodec.allowedMsgcodes contains duplicate msgcode {code}");
                }
            }
            Some(Arc::new(set))
        }
    };

    let capability_fingerprint = compute_capability_fingerprint(
        &descriptor,
        max_wire_frame_bytes,
        max_decoded_bytes,
        max_expansion_ratio,
        allowed_msgcodes.as_deref(),
    );

    Ok(ResolvedExternalWireCodec {
        descriptor,
        max_wire_frame_bytes,
        max_decoded_bytes,
        max_expansion_ratio,
        max_pending_rpcs,
        pending_rpc_timeout: Duration::from_millis(pending_rpc_timeout_ms),
        max_partial_frame_bytes,
        partial_frame_timeout: Duration::from_millis(partial_frame_timeout_ms),
        max_parse_steps,
        allowed_msgcodes,
        capability_fingerprint,
    })
}

fn compute_descriptor_fingerprint(
    codec_id: &str,
    version: u32,
    uses_custom_tcp_framer: bool,
    shareable_broadcast_encoding: bool,
    capability_bits: u64,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"tz.external_wire_codec.descriptor.v1\0");
    hasher.update((codec_id.len() as u32).to_be_bytes());
    hasher.update(codec_id.as_bytes());
    hasher.update(version.to_be_bytes());
    hasher.update([
        u8::from(uses_custom_tcp_framer),
        u8::from(shareable_broadcast_encoding),
    ]);
    hasher.update(capability_bits.to_be_bytes());
    hasher.finalize().into()
}

fn compute_capability_fingerprint(
    descriptor: &ExternalWireCodecDescriptor,
    max_wire_frame_bytes: usize,
    max_decoded_bytes: usize,
    max_expansion_ratio: u32,
    allowed_msgcodes: Option<&HashSet<u16>>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"tz.external_wire_codec.capability.v1\0");
    hasher.update(descriptor.protocol_fingerprint);
    hasher.update((max_wire_frame_bytes as u64).to_be_bytes());
    hasher.update((max_decoded_bytes as u64).to_be_bytes());
    hasher.update(max_expansion_ratio.to_be_bytes());
    match allowed_msgcodes {
        None => hasher.update([0_u8]),
        Some(set) => {
            hasher.update([1_u8]);
            let mut sorted: Vec<u16> = set.iter().copied().collect();
            sorted.sort_unstable();
            hasher.update((sorted.len() as u32).to_be_bytes());
            for code in sorted {
                hasher.update(code.to_be_bytes());
            }
        }
    }
    hasher.finalize().into()
}

/// 增量 TCP 分帧步骤结果；宿主强制校验 `consumed > 0`，`0` 视为协议违例断开。
/// Result of one incremental TCP framing step; the host rejects `consumed == 0` as a protocol violation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FramerStep {
    NeedMore,
    Frame { consumed: usize, payload: Bytes },
    Reject(String),
}

/// 显式 `outer/tcp` 自定义增量 TCP 分帧器契约。
/// Incremental TCP stream framer trait for explicit `outer/tcp` custom-header endpoints.
pub trait TcpIncrementalFramer: Send {
    /// 基于当前累计输入尝试提取单条完整线帧；绝不允许返回 `consumed == 0`。
    /// Attempts to extract one complete wire frame from `buf`; must never return `consumed == 0`.
    fn step(&mut self, buf: &[u8]) -> FramerStep;
}

impl TcpIncrementalFramer for Box<dyn TcpIncrementalFramer> {
    fn step(&mut self, buf: &[u8]) -> FramerStep {
        (**self).step(buf)
    }
}

/// 推入式增量 TCP 缓冲驱动器：供 io_uring 等非 `AsyncRead` 后端共享同一套 `consumed > 0`、部分帧上限、原始截止时间与 `BufferBudget` 守卫。
/// Push-based incremental TCP buffer driver for non-`AsyncRead` backends (such as io_uring) sharing identical
/// `consumed > 0`, partial-byte cap, original deadline, and `BufferBudget` guards.
pub struct IncrementalTcpBufferDriver<F> {
    framer: F,
    buffer: BytesMut,
    buffer_reservation: Option<BufferReservation>,
    budget: Arc<BufferBudget>,
    max_partial_frame_bytes: usize,
    partial_frame_timeout: Duration,
    partial_deadline: Option<tokio::time::Instant>,
}

impl<F: TcpIncrementalFramer> IncrementalTcpBufferDriver<F> {
    /// 以初始前导字节初始化推入式增量分帧缓冲驱动器。
    /// Initializes the push-based incremental framer buffer driver with any initial preamble bytes.
    pub fn new(
        framer: F,
        initial_bytes: &[u8],
        budget: Arc<BufferBudget>,
        max_partial_frame_bytes: usize,
        partial_frame_timeout: Duration,
    ) -> Result<Self> {
        if initial_bytes.len() > max_partial_frame_bytes {
            bail!(
                "initial preamble bytes {} exceed maxPartialFrameBytes {}",
                initial_bytes.len(),
                max_partial_frame_bytes
            );
        }
        let buffer_reservation = if initial_bytes.is_empty() {
            None
        } else {
            Some(budget.try_reserve(initial_bytes.len()).ok_or_else(|| {
                anyhow::anyhow!("ingress buffer budget exhausted during TCP preamble buffering")
            })?)
        };
        let mut buffer = BytesMut::with_capacity(initial_bytes.len().max(64));
        buffer.extend_from_slice(initial_bytes);
        let partial_deadline =
            (!buffer.is_empty()).then(|| tokio::time::Instant::now() + partial_frame_timeout);
        Ok(Self {
            framer,
            buffer,
            buffer_reservation,
            budget,
            max_partial_frame_bytes,
            partial_frame_timeout,
            partial_deadline,
        })
    }

    /// 返回当前部分帧的原始截止时间（空闲缓冲为空时返回 `None`）。
    /// Returns the original deadline for an active partial frame, or `None` when idle.
    pub fn partial_deadline(&self) -> Option<tokio::time::Instant> {
        self.partial_deadline
    }

    /// 返回当前部分帧还能继续接收的最大字节数。 / Returns remaining byte headroom before `maxPartialFrameBytes`.
    pub fn remaining_capacity(&self) -> usize {
        self.max_partial_frame_bytes
            .saturating_sub(self.buffer.len())
    }

    /// 推入新读取的 TCP 字节切片并立即更新 `BufferBudget` 预留；若既有半包已超期则立即拒绝。
    /// Pushes newly read TCP bytes while immediately charging `BufferBudget` and rejecting already-expired partial frames.
    pub fn push(&mut self, bytes: &[u8]) -> Result<()> {
        if !self.buffer.is_empty()
            && self
                .partial_deadline
                .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            bail!(
                "incomplete custom TCP frame timed out after {:?}",
                self.partial_frame_timeout
            );
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let new_len = self
            .buffer
            .len()
            .checked_add(bytes.len())
            .filter(|&len| len <= self.max_partial_frame_bytes)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "partial custom TCP frame exceeded maxPartialFrameBytes ({})",
                    self.max_partial_frame_bytes
                )
            })?;
        match &mut self.buffer_reservation {
            Some(reservation) => {
                if !reservation.try_resize(new_len) {
                    bail!("process ingress byte budget exceeded while buffering custom TCP frame");
                }
            }
            None => {
                let reservation = self.budget.try_reserve(new_len).ok_or_else(|| {
                    anyhow::anyhow!(
                        "process ingress byte budget exceeded while buffering custom TCP frame"
                    )
                })?;
                self.buffer_reservation = Some(reservation);
            }
        }
        self.buffer.extend_from_slice(bytes);
        if self.partial_deadline.is_none() {
            self.partial_deadline = Some(tokio::time::Instant::now() + self.partial_frame_timeout);
        }
        Ok(())
    }

    /// 尝试从当前缓冲提取下一条完整线帧；先校验未超期，再检查 `consumed > 0` 与部分帧上限。
    /// Attempts to extract one complete wire frame while checking expiry first, then `consumed > 0` and caps.
    pub fn try_next_frame(&mut self) -> Result<Option<Bytes>> {
        if self.buffer.is_empty() {
            return Ok(None);
        }
        if self
            .partial_deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            bail!(
                "incomplete custom TCP frame timed out after {:?}",
                self.partial_frame_timeout
            );
        }
        match self.framer.step(&self.buffer) {
            FramerStep::Frame { consumed, payload } => {
                if consumed == 0 || consumed > self.buffer.len() {
                    bail!(
                        "custom TCP framer protocol violation: invalid consumed byte count {consumed} (buffered={})",
                        self.buffer.len()
                    );
                }
                self.buffer.advance(consumed);
                let len = self.buffer.len();
                if len == 0 {
                    self.buffer_reservation = None;
                    self.partial_deadline = None;
                } else {
                    if let Some(reservation) = &mut self.buffer_reservation {
                        let resized = reservation.try_resize(len);
                        debug_assert!(resized, "shrinking BufferReservation must never fail");
                    }
                    self.partial_deadline =
                        Some(tokio::time::Instant::now() + self.partial_frame_timeout);
                }
                Ok(Some(payload))
            }
            FramerStep::Reject(reason) => bail!("custom TCP framer rejected stream: {reason}"),
            FramerStep::NeedMore => {
                if self.buffer.len() >= self.max_partial_frame_bytes {
                    bail!(
                        "partial custom TCP frame exceeded maxPartialFrameBytes ({})",
                        self.max_partial_frame_bytes
                    );
                }
                if self
                    .partial_deadline
                    .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
                {
                    bail!(
                        "incomplete custom TCP frame timed out after {:?}",
                        self.partial_frame_timeout
                    );
                }
                Ok(None)
            }
        }
    }

    /// 确认流结束（EOF）时不存在残缺半包字节。 / Verifies no truncated partial frame remains on EOF.
    pub fn finish_eof(&self) -> Result<()> {
        if !self.buffer.is_empty() {
            bail!(
                "unexpected EOF with {} incomplete custom TCP frame bytes",
                self.buffer.len()
            );
        }
        Ok(())
    }
}

/// `custom-tcp-frame-v1` 增量 TCP 分帧器：`[b"TZCF"][ver:u8][flags:u8][body_len:u32 LE][payload]`。
/// Incremental TCP framer for `custom-tcp-frame-v1`: `[b"TZCF"][ver:u8][flags:u8][body_len:u32 LE][payload]`.
pub struct CustomTcpFrameV1Framer {
    max_wire_frame_bytes: usize,
}

impl CustomTcpFrameV1Framer {
    /// 创建带单帧线字节上限的 `custom-tcp-frame-v1` 分帧器。
    /// Creates a `custom-tcp-frame-v1` framer bounded by `max_wire_frame_bytes`.
    pub fn new(max_wire_frame_bytes: usize) -> Self {
        Self {
            max_wire_frame_bytes,
        }
    }
}

impl TcpIncrementalFramer for CustomTcpFrameV1Framer {
    fn step(&mut self, buf: &[u8]) -> FramerStep {
        if buf.is_empty() {
            return FramerStep::NeedMore;
        }
        let magic_check = buf.len().min(CUSTOM_TCP_FRAME_MAGIC.len());
        if buf[..magic_check] != CUSTOM_TCP_FRAME_MAGIC[..magic_check] {
            return FramerStep::Reject("invalid custom-tcp-frame-v1 magic prefix".to_string());
        }
        if buf.len() < CUSTOM_TCP_FRAME_HEADER_LEN {
            return FramerStep::NeedMore;
        }
        let version = buf[4];
        if version != 1 {
            return FramerStep::Reject(format!(
                "unsupported custom-tcp-frame-v1 version {version}"
            ));
        }
        let flags = buf[5];
        if flags & !ALLOWED_ENVELOPE_FLAGS != 0 {
            return FramerStep::Reject(format!(
                "unsupported custom-tcp-frame-v1 flags 0x{flags:02x}"
            ));
        }
        let body_len = u32::from_le_bytes([buf[6], buf[7], buf[8], buf[9]]) as usize;
        if body_len < 2 {
            return FramerStep::Reject(format!("custom-tcp-frame-v1 body_len {body_len} < 2"));
        }
        let Some(total_len) = CUSTOM_TCP_FRAME_HEADER_LEN.checked_add(body_len) else {
            return FramerStep::Reject(
                "custom-tcp-frame-v1 total frame length overflow".to_string(),
            );
        };
        if total_len > self.max_wire_frame_bytes {
            return FramerStep::Reject(format!(
                "custom-tcp-frame-v1 frame size {total_len} exceeds maxWireFrameBytes {}",
                self.max_wire_frame_bytes
            ));
        }
        if buf.len() < total_len {
            return FramerStep::NeedMore;
        }
        FramerStep::Frame {
            consumed: total_len,
            payload: Bytes::copy_from_slice(&buf[..total_len]),
        }
    }
}

/// 宿主侧自定义增量 TCP 流读取器：统一实施 `consumed > 0` 保护、部分帧累计字节上限、原始部分帧截止时间与 `BufferBudget` 记账。
/// Host-side incremental TCP stream reader enforcing `consumed > 0`, cumulative partial byte cap,
/// original partial-frame deadline, and `BufferBudget` accounting across sticky frames, fragments, and EOF.
pub struct IncrementalTcpStreamReader<R, F> {
    reader: R,
    framer: F,
    buffer: BytesMut,
    buffer_reservation: Option<BufferReservation>,
    budget: Arc<BufferBudget>,
    max_partial_frame_bytes: usize,
    partial_frame_timeout: Duration,
    partial_deadline: Option<tokio::time::Instant>,
    eof: bool,
}

impl<R, F> IncrementalTcpStreamReader<R, F>
where
    R: AsyncRead + Unpin,
    F: TcpIncrementalFramer,
{
    /// 以已读取的初始前导字节初始化增量读取器，并将部分帧字节立即计入共享 `BufferBudget`。
    /// Initializes the incremental reader with any already-read preamble bytes charged to `budget`.
    pub fn new(
        reader: R,
        framer: F,
        initial_bytes: &[u8],
        budget: Arc<BufferBudget>,
        max_partial_frame_bytes: usize,
        partial_frame_timeout: Duration,
    ) -> Result<Self> {
        if initial_bytes.len() > max_partial_frame_bytes {
            bail!(
                "initial preamble bytes {} exceed maxPartialFrameBytes {}",
                initial_bytes.len(),
                max_partial_frame_bytes
            );
        }
        let buffer_reservation = if initial_bytes.is_empty() {
            None
        } else {
            Some(budget.try_reserve(initial_bytes.len()).ok_or_else(|| {
                anyhow::anyhow!("ingress buffer budget exhausted during TCP preamble buffering")
            })?)
        };
        let mut buffer = BytesMut::with_capacity(initial_bytes.len().max(64));
        buffer.extend_from_slice(initial_bytes);
        let partial_deadline =
            (!buffer.is_empty()).then(|| tokio::time::Instant::now() + partial_frame_timeout);
        Ok(Self {
            reader,
            framer,
            buffer,
            buffer_reservation,
            budget,
            max_partial_frame_bytes,
            partial_frame_timeout,
            partial_deadline,
            eof: false,
        })
    }

    /// 提取下一条完整自定义 TCP 线帧；正常空闲 EOF 返回 `Ok(None)`，残缺半包 EOF/超限/超时/`consumed==0` 均返回错误。
    /// Reads the next complete custom TCP wire frame; returns `Ok(None)` on clean EOF and errors on truncated EOF,
    /// budget/cap overflow, partial-frame timeout, or framer `consumed == 0`.
    pub async fn next_frame(&mut self) -> Result<Option<Bytes>> {
        let mut read_scratch = [0_u8; 4096];
        loop {
            if !self.buffer.is_empty() {
                match self.framer.step(&self.buffer) {
                    FramerStep::Frame { consumed, payload } => {
                        if consumed == 0 || consumed > self.buffer.len() {
                            bail!(
                                "custom TCP framer protocol violation: invalid consumed byte count {consumed} (buffered={})",
                                self.buffer.len()
                            );
                        }
                        self.buffer.advance(consumed);
                        self.sync_reservation_shrink();
                        self.partial_deadline = if self.buffer.is_empty() {
                            None
                        } else {
                            Some(tokio::time::Instant::now() + self.partial_frame_timeout)
                        };
                        return Ok(Some(payload));
                    }
                    FramerStep::Reject(reason) => {
                        bail!("custom TCP framer rejected stream: {reason}");
                    }
                    FramerStep::NeedMore => {
                        if self.eof {
                            bail!(
                                "unexpected EOF with {} incomplete custom TCP frame bytes",
                                self.buffer.len()
                            );
                        }
                        if self.buffer.len() >= self.max_partial_frame_bytes {
                            bail!(
                                "partial custom TCP frame exceeded maxPartialFrameBytes ({})",
                                self.max_partial_frame_bytes
                            );
                        }
                        if self.partial_deadline.is_none() {
                            self.partial_deadline =
                                Some(tokio::time::Instant::now() + self.partial_frame_timeout);
                        }
                    }
                }
            } else if self.eof {
                return Ok(None);
            }

            let remaining_cap = self.max_partial_frame_bytes - self.buffer.len();
            let to_read = remaining_cap.min(read_scratch.len());
            let read_len = if let Some(deadline) = self.partial_deadline {
                if tokio::time::Instant::now() >= deadline {
                    bail!(
                        "incomplete custom TCP frame timed out after {:?}",
                        self.partial_frame_timeout
                    );
                }
                match tokio::time::timeout_at(
                    deadline,
                    self.reader.read(&mut read_scratch[..to_read]),
                )
                .await
                {
                    Ok(result) => result?,
                    Err(_) => {
                        bail!(
                            "incomplete custom TCP frame timed out after {:?}",
                            self.partial_frame_timeout
                        );
                    }
                }
            } else {
                self.reader.read(&mut read_scratch[..to_read]).await?
            };

            if read_len == 0 {
                self.eof = true;
                if self.buffer.is_empty() {
                    return Ok(None);
                }
                continue;
            }

            let new_len = self.buffer.len() + read_len;
            self.reserve_buffer_growth(new_len)?;
            self.buffer.extend_from_slice(&read_scratch[..read_len]);
            if self.partial_deadline.is_none() {
                self.partial_deadline =
                    Some(tokio::time::Instant::now() + self.partial_frame_timeout);
            }
        }
    }

    fn reserve_buffer_growth(&mut self, new_len: usize) -> Result<()> {
        match &mut self.buffer_reservation {
            Some(reservation) => {
                if !reservation.try_resize(new_len) {
                    bail!("process ingress byte budget exceeded while buffering custom TCP frame");
                }
            }
            None => {
                let reservation = self.budget.try_reserve(new_len).ok_or_else(|| {
                    anyhow::anyhow!(
                        "process ingress byte budget exceeded while buffering custom TCP frame"
                    )
                })?;
                self.buffer_reservation = Some(reservation);
            }
        }
        Ok(())
    }

    fn sync_reservation_shrink(&mut self) {
        let len = self.buffer.len();
        if len == 0 {
            self.buffer_reservation = None;
        } else if let Some(reservation) = &mut self.buffer_reservation {
            let resized = reservation.try_resize(len);
            debug_assert!(resized, "shrinking BufferReservation must never fail");
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingRpcCorrelation {
    external_rpc_id: u64,
    session_generation: u64,
    deadline: Instant,
}

/// 带 Session 代次、最大在途条数与期限的有界外部↔内部 RPC 关联表。
/// Bounded external-to-internal RPC correlation table carrying session generation, capacity cap, and entry deadlines.
#[derive(Debug)]
pub struct RpcCorrelationTable {
    session_generation: u64,
    max_entries: usize,
    entry_timeout: Duration,
    next_internal_rpc_id: u32,
    entries: HashMap<u32, PendingRpcCorrelation>,
    active_external_ids: HashSet<u64>,
    deadlines: BinaryHeap<Reverse<(Instant, u32)>>,
    expired_total: u64,
    cleared_on_close_total: u64,
}

impl RpcCorrelationTable {
    /// 创建绑定到特定连接 Session 代次的有界 RPC 关联表。
    /// Creates a bounded RPC correlation table bound to one connection `session_generation`.
    pub fn new(session_generation: u64, max_entries: usize, entry_timeout: Duration) -> Self {
        Self {
            session_generation,
            max_entries,
            entry_timeout,
            next_internal_rpc_id: 1,
            entries: HashMap::new(),
            active_external_ids: HashSet::new(),
            deadlines: BinaryHeap::new(),
            expired_total: 0,
            cleared_on_close_total: 0,
        }
    }

    /// 返回当前在途关联条目数（不含已回收项）。 / Returns the current active pending correlation count.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 返回关联表是否为空。 / Returns true when no pending RPC correlations remain.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 返回绑定的连接代次。 / Returns the session generation bound to this correlation table.
    pub fn session_generation(&self) -> u64 {
        self.session_generation
    }

    /// 返回因期限到期而回收的条目总数。 / Returns the total number of entries evicted on deadline expiry.
    pub fn expired_total(&self) -> u64 {
        self.expired_total
    }

    /// 返回断线或重连清理归还的条目总数。 / Returns the total number of entries cleared on disconnect/close.
    pub fn cleared_on_close_total(&self) -> u64 {
        self.cleared_on_close_total
    }

    /// 清理所有已到期的关联条目并归还名额。 / Prunes all expired correlation entries and reclaims their slots.
    pub fn prune_expired(&mut self, now: Instant) -> usize {
        let mut evicted = 0_usize;
        while let Some(Reverse((deadline, internal_rpc_id))) = self.deadlines.peek().copied() {
            if deadline > now {
                break;
            }
            self.deadlines.pop();
            if self
                .entries
                .get(&internal_rpc_id)
                .is_some_and(|entry| entry.deadline == deadline)
                && let Some(removed) = self.entries.remove(&internal_rpc_id)
            {
                self.active_external_ids.remove(&removed.external_rpc_id);
                evicted += 1;
                self.expired_total = self.expired_total.saturating_add(1);
            }
        }
        evicted
    }

    /// 登记一条外部 RPC 请求并分配非零内部 `u32 rpcId`；零 ID、在途重复 ID 或超容量均立即拒绝。
    /// Registers one external RPC request and allocates a non-zero internal `u32 rpcId`, rejecting zero, duplicate in-flight external IDs, or capacity overflow.
    pub fn insert(&mut self, external_rpc_id: u64, now: Instant) -> Result<u32> {
        if external_rpc_id == 0 {
            bail!("external RPC correlation rejected zero external_rpc_id");
        }
        self.prune_expired(now);
        if self.active_external_ids.contains(&external_rpc_id) {
            bail!("duplicate pending external_rpc_id {external_rpc_id}");
        }
        if self.entries.len() >= self.max_entries {
            bail!(
                "external RPC correlation table is full (maxPendingRpcs={})",
                self.max_entries
            );
        }
        let mut allocated = None;
        for _ in 0..=self.max_entries {
            let candidate = self.next_internal_rpc_id;
            self.next_internal_rpc_id = self.next_internal_rpc_id.wrapping_add(1);
            if self.next_internal_rpc_id == 0 {
                self.next_internal_rpc_id = 1;
            }
            if !self.entries.contains_key(&candidate) {
                allocated = Some(candidate);
                break;
            }
        }
        let internal_rpc_id = allocated
            .ok_or_else(|| anyhow::anyhow!("failed to allocate non-zero internal rpcId"))?;
        let deadline = now + self.entry_timeout;
        self.entries.insert(
            internal_rpc_id,
            PendingRpcCorrelation {
                external_rpc_id,
                session_generation: self.session_generation,
                deadline,
            },
        );
        self.active_external_ids.insert(external_rpc_id);
        self.deadlines.push(Reverse((deadline, internal_rpc_id)));
        Ok(internal_rpc_id)
    }

    /// 按内部 `rpcId` 取出并归还对应的外部 RPC ID；超时或代次不匹配返回 `None`。
    /// Pops and returns the mapped external RPC ID if active, unexpired, and matching this session generation.
    pub fn take(&mut self, internal_rpc_id: u32, now: Instant) -> Option<u64> {
        self.prune_expired(now);
        let entry = self.entries.remove(&internal_rpc_id)?;
        self.active_external_ids.remove(&entry.external_rpc_id);
        if entry.session_generation != self.session_generation || entry.deadline <= now {
            if entry.deadline <= now {
                self.expired_total = self.expired_total.saturating_add(1);
            }
            return None;
        }
        Some(entry.external_rpc_id)
    }

    /// 连接断开或重连重建时清空所有未完成关联项并归还名额。
    /// Clears all pending correlations on disconnect or reconnect, returning the released count.
    pub fn clear_on_close(&mut self) -> usize {
        let cleared = self.entries.len();
        self.entries.clear();
        self.active_external_ids.clear();
        self.deadlines.clear();
        self.cleared_on_close_total = self.cleared_on_close_total.saturating_add(cleared as u64);
        cleared
    }
}

/// 出站编解码结果：正常产出线字节，或因关联 RPC 已超时/代次过期而静默丢弃迟到回复。
/// Outbound codec result: encoded wire frame, or drop of a late reply whose RPC correlation expired.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OutboundEncodeResult {
    Frame(Bytes),
    DropExpiredRpc,
}

/// 出站编解码错误分类，区分共享进程预算耗尽与编解码协议/上限错误。
/// Outbound codec error distinguishing shared process buffer exhaustion from codec failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OutboundEncodeError {
    ProcessByteLimit,
    Codec(String),
}

impl std::fmt::Display for OutboundEncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProcessByteLimit => f.write_str("process outbound byte budget is full"),
            Self::Codec(reason) => write!(f, "external wire codec encode failed: {reason}"),
        }
    }
}

impl std::error::Error for OutboundEncodeError {}

/// 可共享广播编码缓存键：只有 `(codec_id, version)`、能力指纹与影响编码的会话状态完全一致且声明可共享时才命中。
/// Shareable broadcast encoding cache key requiring identical codec id, version, capability fingerprint, and session state.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct BroadcastEncodeCacheKey {
    pub codec_id: &'static str,
    pub version: u32,
    pub capability_fingerprint: [u8; 32],
    pub session_state_fingerprint: u64,
}

/// 单批广播的编码复用缓存及命中统计（按单条逻辑广播帧作用域隔离，缓存存活期间持有 `BufferReservation`）。
/// Per-batch broadcast encoding cache and hit/miss counters scoped to one logical outbound frame, holding `BufferReservation` while live.
#[derive(Default)]
pub struct BroadcastEncodeCache {
    encoded: HashMap<BroadcastEncodeCacheKey, (Bytes, BufferReservation)>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub non_shareable_encodes: u64,
    pub passthrough_deliveries: u64,
}

impl std::fmt::Debug for BroadcastEncodeCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BroadcastEncodeCache")
            .field("cached_entries", &self.encoded.len())
            .field("cached_bytes", &self.cached_bytes())
            .field("cache_hits", &self.cache_hits)
            .field("cache_misses", &self.cache_misses)
            .field("non_shareable_encodes", &self.non_shareable_encodes)
            .field("passthrough_deliveries", &self.passthrough_deliveries)
            .finish()
    }
}

impl BroadcastEncodeCache {
    /// 创建空的单批广播编码复用缓存。 / Creates an empty per-batch broadcast encoding cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回当前缓存条目累计占用的线帧字节数。 / Returns total wire bytes currently retained by cached entries.
    pub fn cached_bytes(&self) -> usize {
        self.encoded.values().map(|(wire, _)| wire.len()).sum()
    }

    /// 为广播中的单个外部连接编码或复用已缓存的线字节；`recipient_count <= 1` 或 RPC 回复永不进入缓存。
    /// Encodes or reuses cached wire bytes for one recipient; single-recipient frames and RPC replies bypass caching.
    pub fn encode_for_session(
        &mut self,
        session: &mut ExternalWireCodecSession,
        standard_frame: &Bytes,
        recipient_count: usize,
        outbound_budget: &Arc<BufferBudget>,
    ) -> Result<OutboundEncodeResult, OutboundEncodeError> {
        if recipient_count > 1
            && let Some(key) = session.broadcast_cache_key(standard_frame)
        {
            if let Some((cached, _reservation)) = self.encoded.get(&key) {
                session.validate_cached_broadcast_frame(standard_frame, cached)?;
                self.cache_hits = self.cache_hits.saturating_add(1);
                return Ok(OutboundEncodeResult::Frame(cached.clone()));
            }
            let (wire, cache_reservation) = session
                .encode_shareable_broadcast_frame_reserved(standard_frame, outbound_budget)?;
            self.cache_misses = self.cache_misses.saturating_add(1);
            self.encoded.insert(key, (wire.clone(), cache_reservation));
            return Ok(OutboundEncodeResult::Frame(wire));
        }

        if recipient_count > 1 && !session.resolved.descriptor.shareable_broadcast_encoding {
            self.non_shareable_encodes = self.non_shareable_encodes.saturating_add(1);
        }
        session.encode_outbound(standard_frame, outbound_budget)
    }
}

/// 单条外部连接的有限状态编解码会话；连接中途固定协商版本并在断开时清理全部在途 RPC 关联。
/// Per-connection bounded-state external wire codec session; keeps its version fixed and clears correlations on close.
#[derive(Debug)]
pub struct ExternalWireCodecSession {
    resolved: ResolvedExternalWireCodec,
    connection_id: u64,
    session_generation: u64,
    rpc_table: RpcCorrelationTable,
    session_tag: u32,
    outbound_seq: u32,
    inbound_decode_count: u64,
    outbound_encode_count: u64,
}

impl ExternalWireCodecSession {
    /// 为外部连接分配新的单调 `session_generation` 并构造有界编解码会话。
    /// Allocates a monotonic `session_generation` and constructs a bounded session for one outer connection.
    pub fn new(resolved: ResolvedExternalWireCodec, connection_id: u64) -> Self {
        let session_generation = NEXT_SESSION_GENERATION.fetch_add(1, Ordering::Relaxed);
        let rpc_table = RpcCorrelationTable::new(
            session_generation,
            resolved.max_pending_rpcs,
            resolved.pending_rpc_timeout,
        );
        let session_tag = derive_session_tag(connection_id, session_generation);
        Self {
            resolved,
            connection_id,
            session_generation,
            rpc_table,
            session_tag,
            outbound_seq: 0,
            inbound_decode_count: 0,
            outbound_encode_count: 0,
        }
    }

    /// 返回当前会话绑定的连接 ID。 / Returns the connection id bound to this codec session.
    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// 返回当前会话的单调代次。 / Returns the monotonic session generation of this codec session.
    pub fn session_generation(&self) -> u64 {
        self.session_generation
    }

    /// 返回会话状态标签（用于不可共享会话编解码器区分连接输出）。
    /// Returns the per-connection session tag used by stateful non-shareable codecs.
    pub fn session_tag(&self) -> u32 {
        self.session_tag
    }

    /// 返回解析后的冷配置规格引用。 / Returns the resolved cold codec specification.
    pub fn resolved(&self) -> &ResolvedExternalWireCodec {
        &self.resolved
    }

    /// 返回允许的最大线帧长度。 / Returns the maximum permitted wire frame byte length.
    pub fn max_wire_frame_bytes(&self) -> usize {
        self.resolved.max_wire_frame_bytes
    }

    /// 返回当前在途 RPC 关联数量。 / Returns the current pending RPC correlation count.
    pub fn pending_rpc_count(&self) -> usize {
        self.rpc_table.len()
    }

    /// 返回超时回收的 RPC 关联总数。 / Returns the count of RPC correlations evicted on expiry.
    pub fn expired_rpc_count(&self) -> u64 {
        self.rpc_table.expired_total()
    }

    /// 返回累计入站解码次数。 / Returns total inbound decode operations executed on this session.
    pub fn inbound_decode_count(&self) -> u64 {
        self.inbound_decode_count
    }

    /// 返回累计出站实际编码次数（不含广播缓存命中）。 / Returns total outbound encode calls (excluding broadcast cache hits).
    pub fn outbound_encode_count(&self) -> u64 {
        self.outbound_encode_count
    }

    /// 返回 RPC 关联表只读引用，供测试与诊断核验。 / Returns an immutable view of the RPC correlation table.
    pub fn rpc_table(&self) -> &RpcCorrelationTable {
        &self.rpc_table
    }

    /// 主动清理所有已到期的 RPC 关联项。 / Actively prunes expired RPC correlation entries at `now`.
    pub fn prune_expired_rpcs(&mut self, now: Instant) -> usize {
        self.rpc_table.prune_expired(now)
    }

    /// 连接断开或重连时显式归还全部在途 RPC 关联项。 / Explicitly releases all pending RPC correlations on disconnect.
    pub fn on_disconnect(&mut self) -> usize {
        self.rpc_table.clear_on_close()
    }

    /// 入站解码：将外部线帧转换为标准外部逻辑帧 `[u16 BE msgcode][payload]`，并同时预留输入与标准帧驻留预算。
    /// Decodes one external wire frame into a standard `[u16 BE msgcode][payload]` frame while reserving
    /// simultaneous residency for both wire input and decoded output in `ingress_budget`.
    pub fn decode_inbound(
        &mut self,
        wire_frame: &[u8],
        ingress_budget: &Arc<BufferBudget>,
    ) -> Result<Bytes> {
        self.decode_inbound_at(wire_frame, ingress_budget, Instant::now())
    }

    /// 使用调用方提供的时间戳执行入站解码，便于确定性超时测试。
    /// Decodes one external wire frame at an explicit `now` timestamp for deterministic timeout tests.
    pub fn decode_inbound_at(
        &mut self,
        wire_frame: &[u8],
        ingress_budget: &Arc<BufferBudget>,
        now: Instant,
    ) -> Result<Bytes> {
        if wire_frame.is_empty() || wire_frame.len() > self.resolved.max_wire_frame_bytes {
            bail!(
                "wire frame length {} outside 1..={}",
                wire_frame.len(),
                self.resolved.max_wire_frame_bytes
            );
        }
        // 为输入与解码输出的同时驻留预留预算；任一失败立即随 RAII 归还。
        // Reserve simultaneous residency for input and decoded output; RAII returns on any failure.
        let _input_reservation = ingress_budget
            .try_reserve(wire_frame.len())
            .ok_or_else(|| {
                anyhow::anyhow!("process ingress byte budget exceeded before external codec decode")
            })?;

        let (standard, allocated_rpc_id) = match self.resolved.descriptor.kind {
            BuiltinExternalCodecKind::TiangzV1 => (self.decode_tiangz_v1(wire_frame)?, None),
            BuiltinExternalCodecKind::ExternalEnvelopeV1 => {
                self.decode_external_envelope_v1(wire_frame, now)?
            }
            BuiltinExternalCodecKind::CustomTcpFrameV1 => {
                self.decode_custom_tcp_frame_v1(wire_frame, now)?
            }
            BuiltinExternalCodecKind::SessionStatefulV1 => {
                self.decode_session_stateful_v1(wire_frame, now)?
            }
        };

        if !(2..=self.resolved.max_decoded_bytes).contains(&standard.len()) {
            if let Some(internal_rpc_id) = allocated_rpc_id {
                let _ = self.rpc_table.take(internal_rpc_id, now);
            }
            bail!(
                "decoded standard frame length {} outside 2..={}",
                standard.len(),
                self.resolved.max_decoded_bytes
            );
        }
        let msgcode = u16::from_be_bytes([standard[0], standard[1]]);
        if let Err(error) = self.resolved.validate_outer_msgcode(msgcode) {
            if let Some(internal_rpc_id) = allocated_rpc_id {
                let _ = self.rpc_table.take(internal_rpc_id, now);
            }
            return Err(error);
        }

        let Some(_decoded_reservation) = ingress_budget.try_reserve(standard.len()) else {
            if let Some(internal_rpc_id) = allocated_rpc_id {
                let _ = self.rpc_table.take(internal_rpc_id, now);
            }
            bail!("process ingress byte budget exceeded for decoded standard frame");
        };
        self.inbound_decode_count = self.inbound_decode_count.saturating_add(1);
        Ok(Bytes::from(standard))
    }

    /// 出站编码：将标准外部逻辑帧编码为所选外部线帧，同时预留标准帧与编码结果驻留预算并在失败时归还 RPC 关联。
    /// Encodes one standard external frame into wire bytes while reserving simultaneous residency in `outbound_budget`
    /// and releasing any popped RPC correlation even on encode failure.
    pub fn encode_outbound(
        &mut self,
        standard_frame: &[u8],
        outbound_budget: &Arc<BufferBudget>,
    ) -> Result<OutboundEncodeResult, OutboundEncodeError> {
        self.encode_outbound_at(standard_frame, outbound_budget, Instant::now())
    }

    /// 使用调用方提供的时间戳执行出站编码，便于确定性超时回收测试。
    /// Encodes one standard external frame at an explicit `now` timestamp for deterministic expiry tests.
    pub fn encode_outbound_at(
        &mut self,
        standard_frame: &[u8],
        outbound_budget: &Arc<BufferBudget>,
        now: Instant,
    ) -> Result<OutboundEncodeResult, OutboundEncodeError> {
        match self.encode_outbound_reserved_at(standard_frame, outbound_budget, now)? {
            OutboundEncodeReserved::Frame {
                wire,
                reservation: _released_on_return,
            } => Ok(OutboundEncodeResult::Frame(wire)),
            OutboundEncodeReserved::DropExpiredRpc => Ok(OutboundEncodeResult::DropExpiredRpc),
        }
    }

    fn encode_outbound_reserved_at(
        &mut self,
        standard_frame: &[u8],
        outbound_budget: &Arc<BufferBudget>,
        now: Instant,
    ) -> Result<OutboundEncodeReserved, OutboundEncodeError> {
        if !(2..=EXTERNAL_MAX_FRAME_LEN).contains(&standard_frame.len()) {
            return Err(OutboundEncodeError::Codec(format!(
                "standard outbound frame length {} outside 2..={EXTERNAL_MAX_FRAME_LEN}",
                standard_frame.len()
            )));
        }
        let msgcode = u16::from_be_bytes([standard_frame[0], standard_frame[1]]);
        if let Err(error) = self.resolved.validate_outer_msgcode(msgcode) {
            self.release_outbound_rpc_on_error(&standard_frame[2..], now);
            return Err(OutboundEncodeError::Codec(error.to_string()));
        }

        let Some(_standard_reservation) = outbound_budget.try_reserve(standard_frame.len()) else {
            self.release_outbound_rpc_on_error(&standard_frame[2..], now);
            return Err(OutboundEncodeError::ProcessByteLimit);
        };

        let encoded = match self.resolved.descriptor.kind {
            BuiltinExternalCodecKind::TiangzV1 => standard_frame.to_vec(),
            BuiltinExternalCodecKind::ExternalEnvelopeV1 => {
                let Some(bytes) =
                    self.encode_external_envelope_v1(msgcode, &standard_frame[2..], now)?
                else {
                    return Ok(OutboundEncodeReserved::DropExpiredRpc);
                };
                bytes
            }
            BuiltinExternalCodecKind::CustomTcpFrameV1 => {
                let Some(bytes) =
                    self.encode_custom_tcp_frame_v1(msgcode, &standard_frame[2..], now)?
                else {
                    return Ok(OutboundEncodeReserved::DropExpiredRpc);
                };
                bytes
            }
            BuiltinExternalCodecKind::SessionStatefulV1 => {
                let Some(bytes) =
                    self.encode_session_stateful_v1(msgcode, &standard_frame[2..], now)?
                else {
                    return Ok(OutboundEncodeReserved::DropExpiredRpc);
                };
                bytes
            }
        };

        if encoded.len() > self.resolved.max_wire_frame_bytes {
            return Err(OutboundEncodeError::Codec(format!(
                "encoded wire frame length {} exceeds maxWireFrameBytes {}",
                encoded.len(),
                self.resolved.max_wire_frame_bytes
            )));
        }
        let encoded_reservation = outbound_budget
            .try_reserve(encoded.len())
            .ok_or(OutboundEncodeError::ProcessByteLimit)?;
        self.outbound_encode_count = self.outbound_encode_count.saturating_add(1);
        Ok(OutboundEncodeReserved::Frame {
            wire: Bytes::from(encoded),
            reservation: encoded_reservation,
        })
    }

    /// 判断给定标准帧能否参与共享广播编码缓存；仅当明确确认不含 `rpcId` 且未超 `maxParseSteps`、且编码器声明可共享时返回 `Some`。
    /// Returns a broadcast cache key only when the codec declares shareable encoding and the frame is confirmed to carry no RPC ID within `maxParseSteps`.
    pub fn broadcast_cache_key(&self, standard_frame: &[u8]) -> Option<BroadcastEncodeCacheKey> {
        if !self.resolved.descriptor.shareable_broadcast_encoding || standard_frame.len() < 2 {
            return None;
        }
        match inspect_protobuf_rpc_id(&standard_frame[2..], self.resolved.max_parse_steps) {
            ProtobufRpcInspection::Valid {
                rpc_id: None,
                saw_rpc_id_field: false,
                ..
            } => Some(BroadcastEncodeCacheKey {
                codec_id: self.resolved.descriptor.codec_id,
                version: self.resolved.descriptor.version,
                capability_fingerprint: self.resolved.capability_fingerprint,
                session_state_fingerprint: 0,
            }),
            ProtobufRpcInspection::NotProtobuf {
                saw_rpc_id_field: false,
                ..
            } if !contains_possible_rpc_id_tag_bytes(&standard_frame[2..]) => {
                Some(BroadcastEncodeCacheKey {
                    codec_id: self.resolved.descriptor.codec_id,
                    version: self.resolved.descriptor.version,
                    capability_fingerprint: self.resolved.capability_fingerprint,
                    session_state_fingerprint: 0,
                })
            }
            ProtobufRpcInspection::Valid { .. }
            | ProtobufRpcInspection::NotProtobuf { .. }
            | ProtobufRpcInspection::StepLimitExceeded => None,
        }
    }

    /// 校验缓存命中的共享广播线帧仍满足当前连接的 `msgcode` 白名单与线长上限。
    /// Verifies that a cached broadcast wire frame satisfies this session's allowlist and wire-size limit.
    pub fn validate_cached_broadcast_frame(
        &self,
        standard_frame: &[u8],
        cached_wire: &[u8],
    ) -> Result<(), OutboundEncodeError> {
        if standard_frame.len() < 2 {
            return Err(OutboundEncodeError::Codec(
                "standard broadcast frame shorter than msgcode".to_string(),
            ));
        }
        let msgcode = u16::from_be_bytes([standard_frame[0], standard_frame[1]]);
        self.resolved
            .validate_outer_msgcode(msgcode)
            .map_err(|error| OutboundEncodeError::Codec(error.to_string()))?;
        if cached_wire.len() > self.resolved.max_wire_frame_bytes {
            return Err(OutboundEncodeError::Codec(format!(
                "cached broadcast wire frame {} exceeds maxWireFrameBytes {}",
                cached_wire.len(),
                self.resolved.max_wire_frame_bytes
            )));
        }
        Ok(())
    }

    /// 为可共享广播生成一次线字节并计入出站编解码驻留预算。
    /// Encodes one shareable non-RPC broadcast frame while reserving simultaneous residency in `outbound_budget`.
    pub fn encode_shareable_broadcast_frame(
        &mut self,
        standard_frame: &[u8],
        outbound_budget: &Arc<BufferBudget>,
    ) -> Result<Bytes, OutboundEncodeError> {
        let (wire, _reservation) =
            self.encode_shareable_broadcast_frame_reserved(standard_frame, outbound_budget)?;
        Ok(wire)
    }

    fn encode_shareable_broadcast_frame_reserved(
        &mut self,
        standard_frame: &[u8],
        outbound_budget: &Arc<BufferBudget>,
    ) -> Result<(Bytes, BufferReservation), OutboundEncodeError> {
        if !self.resolved.descriptor.shareable_broadcast_encoding {
            return Err(OutboundEncodeError::Codec(
                "codec does not support shareable broadcast encoding".to_string(),
            ));
        }
        match self.encode_outbound_reserved_at(standard_frame, outbound_budget, Instant::now())? {
            OutboundEncodeReserved::Frame { wire, reservation } => Ok((wire, reservation)),
            OutboundEncodeReserved::DropExpiredRpc => Err(OutboundEncodeError::Codec(
                "broadcast frame unexpectedly carried an expired RPC id".to_string(),
            )),
        }
    }

    fn decode_tiangz_v1(&self, wire_frame: &[u8]) -> Result<Vec<u8>> {
        if wire_frame.len() < 2 {
            bail!("tiangz-v1 frame shorter than msgcode");
        }
        Ok(wire_frame.to_vec())
    }

    fn decode_external_envelope_v1(
        &mut self,
        wire_frame: &[u8],
        now: Instant,
    ) -> Result<(Vec<u8>, Option<u32>)> {
        if wire_frame.len() < 6 {
            bail!("external-envelope-v1 frame shorter than 6-byte header");
        }
        if &wire_frame[..2] != EXTERNAL_ENVELOPE_MAGIC {
            bail!("invalid external-envelope-v1 magic");
        }
        if wire_frame[2] != 1 {
            bail!("unsupported external-envelope-v1 version {}", wire_frame[2]);
        }
        let flags = wire_frame[3];
        if flags & !ALLOWED_ENVELOPE_FLAGS != 0 {
            bail!("unsupported external-envelope-v1 flags 0x{flags:02x}");
        }
        let msgcode = u16::from_le_bytes([wire_frame[4], wire_frame[5]]);
        self.decode_envelope_body(flags, msgcode, &wire_frame[6..], wire_frame.len(), now)
    }

    fn decode_custom_tcp_frame_v1(
        &mut self,
        wire_frame: &[u8],
        now: Instant,
    ) -> Result<(Vec<u8>, Option<u32>)> {
        if wire_frame.len() < CUSTOM_TCP_FRAME_HEADER_LEN + 2 {
            bail!("custom-tcp-frame-v1 frame shorter than minimum header + msgcode");
        }
        if &wire_frame[..4] != CUSTOM_TCP_FRAME_MAGIC {
            bail!("invalid custom-tcp-frame-v1 magic");
        }
        if wire_frame[4] != 1 {
            bail!("unsupported custom-tcp-frame-v1 version {}", wire_frame[4]);
        }
        let flags = wire_frame[5];
        if flags & !ALLOWED_ENVELOPE_FLAGS != 0 {
            bail!("unsupported custom-tcp-frame-v1 flags 0x{flags:02x}");
        }
        let declared_body_len =
            u32::from_le_bytes([wire_frame[6], wire_frame[7], wire_frame[8], wire_frame[9]])
                as usize;
        if CUSTOM_TCP_FRAME_HEADER_LEN + declared_body_len != wire_frame.len() {
            bail!(
                "custom-tcp-frame-v1 declared body length {} does not match wire frame length {}",
                declared_body_len,
                wire_frame.len()
            );
        }
        let payload = &wire_frame[CUSTOM_TCP_FRAME_HEADER_LEN..];
        let msgcode = u16::from_le_bytes([payload[0], payload[1]]);
        self.decode_envelope_body(flags, msgcode, &payload[2..], wire_frame.len(), now)
    }

    fn decode_envelope_body(
        &mut self,
        flags: u8,
        msgcode: u16,
        rest: &[u8],
        wire_len: usize,
        now: Instant,
    ) -> Result<(Vec<u8>, Option<u32>)> {
        self.resolved.validate_outer_msgcode(msgcode)?;
        let (ext_rpc_id, raw_body) = if flags & FLAG_HAS_EXTERNAL_RPC_ID != 0 {
            if rest.len() < 8 {
                bail!("external RPC frame truncated before 8-byte external_rpc_id");
            }
            let id = u64::from_le_bytes(rest[..8].try_into().unwrap());
            (Some(id), &rest[8..])
        } else {
            (None, rest)
        };

        let body = if flags & FLAG_COMPACT_ZERO_RUN != 0 {
            let max_expanded = self
                .resolved
                .max_decoded_bytes
                .saturating_sub(2)
                .min(wire_len.saturating_mul(self.resolved.max_expansion_ratio as usize));
            expand_compact_zero_run(raw_body, max_expanded, self.resolved.max_parse_steps)?
        } else {
            raw_body.to_vec()
        };

        let (standard_payload, allocated_rpc_id) = if let Some(external_rpc_id) = ext_rpc_id {
            // 先校验 protobuf 结构，再占用 RPC 关联名额，防止畸形输入污染关联表。
            // Validate protobuf structure before claiming an RPC slot so malformed input never pollutes the table.
            let stripped = strip_protobuf_rpc_id(&body, self.resolved.max_parse_steps)?;
            let internal_rpc_id = self.rpc_table.insert(external_rpc_id, now)?;
            let mut rewritten = Vec::with_capacity(stripped.len() + 7);
            rewritten.extend_from_slice(&stripped);
            rewritten.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
            encode_varint(u64::from(internal_rpc_id), &mut rewritten);
            (rewritten, Some(internal_rpc_id))
        } else {
            // 无外部 RPC 头的非 RPC 帧严禁偷带内部 protobuf field 90，防止劫持在途 RPC 关联槽。
            // Non-RPC frames without an external RPC header must never smuggle internal protobuf field 90.
            reject_inbound_smuggled_rpc_id(&body, self.resolved.max_parse_steps)?;
            (body, None)
        };

        let mut standard = Vec::with_capacity(2 + standard_payload.len());
        standard.extend_from_slice(&msgcode.to_be_bytes());
        standard.extend_from_slice(&standard_payload);
        Ok((standard, allocated_rpc_id))
    }

    fn decode_session_stateful_v1(
        &mut self,
        wire_frame: &[u8],
        now: Instant,
    ) -> Result<(Vec<u8>, Option<u32>)> {
        if wire_frame.len() < 14 {
            bail!("session-stateful-v1 frame shorter than 14-byte header");
        }
        if &wire_frame[..2] != SESSION_STATEFUL_MAGIC {
            bail!("invalid session-stateful-v1 magic");
        }
        if wire_frame[2] != 1 {
            bail!("unsupported session-stateful-v1 version {}", wire_frame[2]);
        }
        let flags = wire_frame[3];
        if flags & !ALLOWED_STATEFUL_FLAGS != 0 {
            bail!("unsupported session-stateful-v1 flags 0x{flags:02x}");
        }
        let tag = u32::from_le_bytes(wire_frame[4..8].try_into().unwrap());
        let seq = u32::from_le_bytes(wire_frame[8..12].try_into().unwrap());
        let msgcode = u16::from_le_bytes([wire_frame[12], wire_frame[13]]);
        self.resolved.validate_outer_msgcode(msgcode)?;
        let (ext_rpc_id, masked_body) = if flags & FLAG_HAS_EXTERNAL_RPC_ID != 0 {
            if wire_frame.len() < 22 {
                bail!("session-stateful-v1 RPC frame truncated before external_rpc_id");
            }
            let id = u64::from_le_bytes(wire_frame[14..22].try_into().unwrap());
            (Some(id), &wire_frame[22..])
        } else {
            (None, &wire_frame[14..])
        };

        let body = apply_session_xor_mask(tag, seq, masked_body);
        let (standard_payload, allocated_rpc_id) = if let Some(external_rpc_id) = ext_rpc_id {
            let stripped = strip_protobuf_rpc_id(&body, self.resolved.max_parse_steps)?;
            let internal_rpc_id = self.rpc_table.insert(external_rpc_id, now)?;
            let mut rewritten = Vec::with_capacity(stripped.len() + 7);
            rewritten.extend_from_slice(&stripped);
            rewritten.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
            encode_varint(u64::from(internal_rpc_id), &mut rewritten);
            (rewritten, Some(internal_rpc_id))
        } else {
            reject_inbound_smuggled_rpc_id(&body, self.resolved.max_parse_steps)?;
            (body, None)
        };

        let mut standard = Vec::with_capacity(2 + standard_payload.len());
        standard.extend_from_slice(&msgcode.to_be_bytes());
        standard.extend_from_slice(&standard_payload);
        Ok((standard, allocated_rpc_id))
    }

    fn release_outbound_rpc_on_error(&mut self, payload: &[u8], now: Instant) {
        if self.rpc_table.is_empty() {
            return;
        }
        // 宿主产出的标准帧上界为 1 MiB，按 payload.len() 作硬上界扫描可保证无论 maxParseSteps 取何值都能回收末尾 field 90。
        // Host-produced frames are capped at 1 MiB; scanning with `payload.len()` as a hard bound always reclaims any trailing field 90.
        let full_scan_limit = payload.len().max(1);
        let rpc_id = match inspect_protobuf_rpc_id(payload, full_scan_limit) {
            ProtobufRpcInspection::Valid { rpc_id, .. }
            | ProtobufRpcInspection::NotProtobuf { rpc_id, .. } => rpc_id,
            ProtobufRpcInspection::StepLimitExceeded => None,
        };
        if let Some(internal_rpc_id) = rpc_id {
            let _ = self.rpc_table.take(internal_rpc_id, now);
        }
    }

    fn resolve_outbound_rpc<'a>(
        &mut self,
        payload: &'a [u8],
        now: Instant,
    ) -> Result<ResolvedOutboundRpc<'a>, OutboundEncodeError> {
        match inspect_protobuf_rpc_id(payload, self.resolved.max_parse_steps) {
            ProtobufRpcInspection::Valid {
                rpc_id: Some(internal_rpc_id),
                stripped_body,
                ..
            } => {
                let Some(external_rpc_id) = self.rpc_table.take(internal_rpc_id, now) else {
                    return Ok(ResolvedOutboundRpc::DropExpired);
                };
                Ok(ResolvedOutboundRpc::Ready {
                    external_rpc_id: Some(external_rpc_id),
                    body: std::borrow::Cow::Owned(stripped_body),
                })
            }
            ProtobufRpcInspection::Valid {
                rpc_id: None,
                saw_rpc_id_field: false,
                ..
            }
            | ProtobufRpcInspection::NotProtobuf {
                saw_rpc_id_field: false,
                ..
            } => Ok(ResolvedOutboundRpc::Ready {
                external_rpc_id: None,
                body: std::borrow::Cow::Borrowed(payload),
            }),
            ProtobufRpcInspection::Valid {
                rpc_id: None,
                saw_rpc_id_field: true,
                stripped_body,
            } => Ok(ResolvedOutboundRpc::Ready {
                external_rpc_id: None,
                body: std::borrow::Cow::Owned(stripped_body),
            }),
            ProtobufRpcInspection::NotProtobuf {
                saw_rpc_id_field: true,
                rpc_id,
            } => {
                if let Some(internal_rpc_id) = rpc_id {
                    let _ = self.rpc_table.take(internal_rpc_id, now);
                }
                Err(OutboundEncodeError::Codec(
                    "malformed outbound protobuf payload carrying rpcId (field 90)".to_string(),
                ))
            }
            ProtobufRpcInspection::StepLimitExceeded => {
                // 超步数时绝不误当单向帧透传原始 field 90；回收末尾可能存在的关联槽并返回明确编码错误。
                // Never fall back to one-way passthrough on step-limit overflow; reclaim any trailing RPC slot and fail explicitly.
                self.release_outbound_rpc_on_error(payload, now);
                Err(OutboundEncodeError::Codec(format!(
                    "outbound frame exceeded maxParseSteps ({})",
                    self.resolved.max_parse_steps
                )))
            }
        }
    }

    fn encode_external_envelope_v1(
        &mut self,
        msgcode: u16,
        payload: &[u8],
        now: Instant,
    ) -> Result<Option<Vec<u8>>, OutboundEncodeError> {
        let ResolvedOutboundRpc::Ready {
            external_rpc_id: ext_rpc_id,
            body,
        } = self.resolve_outbound_rpc(payload, now)?
        else {
            return Ok(None);
        };
        let flags = if ext_rpc_id.is_some() {
            FLAG_HAS_EXTERNAL_RPC_ID
        } else {
            0
        };
        let mut out = Vec::with_capacity(6 + usize::from(ext_rpc_id.is_some()) * 8 + body.len());
        out.extend_from_slice(EXTERNAL_ENVELOPE_MAGIC);
        out.push(1);
        out.push(flags);
        out.extend_from_slice(&msgcode.to_le_bytes());
        if let Some(id) = ext_rpc_id {
            out.extend_from_slice(&id.to_le_bytes());
        }
        out.extend_from_slice(&body);
        Ok(Some(out))
    }

    fn encode_custom_tcp_frame_v1(
        &mut self,
        msgcode: u16,
        payload: &[u8],
        now: Instant,
    ) -> Result<Option<Vec<u8>>, OutboundEncodeError> {
        let ResolvedOutboundRpc::Ready {
            external_rpc_id: ext_rpc_id,
            body,
        } = self.resolve_outbound_rpc(payload, now)?
        else {
            return Ok(None);
        };
        let flags = if ext_rpc_id.is_some() {
            FLAG_HAS_EXTERNAL_RPC_ID
        } else {
            0
        };
        let body_len = 2 + usize::from(ext_rpc_id.is_some()) * 8 + body.len();
        let body_len_u32 = u32::try_from(body_len)
            .map_err(|_| OutboundEncodeError::Codec("custom-tcp-frame-v1 body overflow".into()))?;
        let mut out = Vec::with_capacity(CUSTOM_TCP_FRAME_HEADER_LEN + body_len);
        out.extend_from_slice(CUSTOM_TCP_FRAME_MAGIC);
        out.push(1);
        out.push(flags);
        out.extend_from_slice(&body_len_u32.to_le_bytes());
        out.extend_from_slice(&msgcode.to_le_bytes());
        if let Some(id) = ext_rpc_id {
            out.extend_from_slice(&id.to_le_bytes());
        }
        out.extend_from_slice(&body);
        Ok(Some(out))
    }

    fn encode_session_stateful_v1(
        &mut self,
        msgcode: u16,
        payload: &[u8],
        now: Instant,
    ) -> Result<Option<Vec<u8>>, OutboundEncodeError> {
        let ResolvedOutboundRpc::Ready {
            external_rpc_id: ext_rpc_id,
            body,
        } = self.resolve_outbound_rpc(payload, now)?
        else {
            return Ok(None);
        };
        self.outbound_seq = self.outbound_seq.wrapping_add(1).max(1);
        let seq = self.outbound_seq;
        let flags = if ext_rpc_id.is_some() {
            FLAG_HAS_EXTERNAL_RPC_ID
        } else {
            0
        };
        let masked = apply_session_xor_mask(self.session_tag, seq, &body);
        let mut out = Vec::with_capacity(14 + usize::from(ext_rpc_id.is_some()) * 8 + masked.len());
        out.extend_from_slice(SESSION_STATEFUL_MAGIC);
        out.push(1);
        out.push(flags);
        out.extend_from_slice(&self.session_tag.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&msgcode.to_le_bytes());
        if let Some(id) = ext_rpc_id {
            out.extend_from_slice(&id.to_le_bytes());
        }
        out.extend_from_slice(&masked);
        Ok(Some(out))
    }
}

impl Drop for ExternalWireCodecSession {
    /// 会话销毁时自动清空所有未完成的 RPC 关联项，避免断开后泄漏状态。
    /// Automatically clears all pending RPC correlations on drop so disconnect never leaks state.
    fn drop(&mut self) {
        self.rpc_table.clear_on_close();
    }
}

fn derive_session_tag(connection_id: u64, session_generation: u64) -> u32 {
    let mut hasher = Sha256::new();
    hasher.update(b"tz.external_wire_codec.session_tag.v1\0");
    hasher.update(connection_id.to_be_bytes());
    hasher.update(session_generation.to_be_bytes());
    let digest = hasher.finalize();
    let tag = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
    if tag == 0 { 0x5A5A_A5A5 } else { tag }
}

fn apply_session_xor_mask(session_tag: u32, seq: u32, input: &[u8]) -> Vec<u8> {
    let key = (session_tag ^ seq.rotate_left(13)).to_le_bytes();
    input
        .iter()
        .enumerate()
        .map(|(index, &byte)| byte ^ key[index & 3])
        .collect()
}

fn expand_compact_zero_run(
    input: &[u8],
    max_decoded_bytes: usize,
    max_parse_steps: usize,
) -> Result<Vec<u8>> {
    let mut offset = 0_usize;
    let mut steps = 0_usize;
    let mut output = Vec::with_capacity(input.len().min(max_decoded_bytes));
    while offset < input.len() {
        steps += 1;
        if steps > max_parse_steps {
            bail!("compact_zero_run exceeded maxParseSteps ({max_parse_steps})");
        }
        let op = input[offset];
        offset += 1;
        if offset + 2 > input.len() {
            bail!("compact_zero_run truncated length operand");
        }
        let count = u16::from_le_bytes([input[offset], input[offset + 1]]) as usize;
        offset += 2;
        match op {
            0x00 => {
                let next_len = output
                    .len()
                    .checked_add(count)
                    .filter(|&len| len <= max_decoded_bytes)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "decoded expansion exceeded maxDecodedBytes / maxExpansionRatio ({max_decoded_bytes})"
                        )
                    })?;
                output.resize(next_len, 0);
            }
            0x01 => {
                if offset + count > input.len() {
                    bail!("compact_zero_run literal truncated");
                }
                let next_len = output
                    .len()
                    .checked_add(count)
                    .filter(|&len| len <= max_decoded_bytes)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "decoded expansion exceeded maxDecodedBytes / maxExpansionRatio ({max_decoded_bytes})"
                        )
                    })?;
                output.reserve(next_len - output.len());
                output.extend_from_slice(&input[offset..offset + count]);
                offset += count;
            }
            _ => bail!("invalid compact_zero_run opcode 0x{op:02x}"),
        }
    }
    Ok(output)
}

enum OutboundEncodeReserved {
    Frame {
        wire: Bytes,
        reservation: BufferReservation,
    },
    DropExpiredRpc,
}

enum ResolvedOutboundRpc<'a> {
    Ready {
        external_rpc_id: Option<u64>,
        body: std::borrow::Cow<'a, [u8]>,
    },
    DropExpired,
}

enum ProtobufRpcInspection {
    Valid {
        rpc_id: Option<u32>,
        saw_rpc_id_field: bool,
        stripped_body: Vec<u8>,
    },
    NotProtobuf {
        saw_rpc_id_field: bool,
        rpc_id: Option<u32>,
    },
    StepLimitExceeded,
}

fn inspect_protobuf_rpc_id(payload: &[u8], max_parse_steps: usize) -> ProtobufRpcInspection {
    let mut offset = 0_usize;
    let mut steps = 0_usize;
    let mut rpc_id: Option<u32> = None;
    let mut saw_rpc_id_field = false;
    let mut stripped = Vec::with_capacity(payload.len());
    while offset < payload.len() {
        steps += 1;
        if steps > max_parse_steps {
            return ProtobufRpcInspection::StepLimitExceeded;
        }
        let field_start = offset;
        let Ok(tag) = read_varint(payload, &mut offset) else {
            return ProtobufRpcInspection::NotProtobuf {
                saw_rpc_id_field,
                rpc_id,
            };
        };
        let Ok(tag_u32) = u32::try_from(tag) else {
            if u64::from((tag as u32) >> 3) == PROTOBUF_RPC_ID_FIELD_NUMBER {
                saw_rpc_id_field = true;
            }
            return ProtobufRpcInspection::NotProtobuf {
                saw_rpc_id_field,
                rpc_id,
            };
        };
        let field_number = u64::from(tag_u32 >> 3);
        let wire_type = (tag_u32 & 0x07) as u8;
        if field_number == 0 {
            return ProtobufRpcInspection::NotProtobuf {
                saw_rpc_id_field,
                rpc_id,
            };
        }
        if field_number == PROTOBUF_RPC_ID_FIELD_NUMBER {
            saw_rpc_id_field = true;
            if wire_type != 0 {
                return ProtobufRpcInspection::NotProtobuf {
                    saw_rpc_id_field: true,
                    rpc_id,
                };
            }
            let Ok(value) = read_varint(payload, &mut offset) else {
                return ProtobufRpcInspection::NotProtobuf {
                    saw_rpc_id_field: true,
                    rpc_id,
                };
            };
            let Ok(id) = u32::try_from(value) else {
                return ProtobufRpcInspection::NotProtobuf {
                    saw_rpc_id_field: true,
                    rpc_id,
                };
            };
            if id != 0 {
                rpc_id = Some(id);
            }
            continue;
        }
        if skip_protobuf_field(payload, &mut offset, wire_type).is_err() {
            return ProtobufRpcInspection::NotProtobuf {
                saw_rpc_id_field,
                rpc_id,
            };
        }
        stripped.extend_from_slice(&payload[field_start..offset]);
    }
    ProtobufRpcInspection::Valid {
        rpc_id,
        saw_rpc_id_field,
        stripped_body: stripped,
    }
}

fn contains_possible_rpc_id_tag_bytes(payload: &[u8]) -> bool {
    // 任意低 32 位解码为 fieldNo == 90 的 varint tag，前两字节必满足 (b0 & 0xF8) == 0xD0 且 (b1 & 0x7F) == 0x05。
    // Any varint tag whose low 32 bits decode to fieldNo == 90 starts with (b0 & 0xF8) == 0xD0 and (b1 & 0x7F) == 0x05.
    payload
        .windows(2)
        .any(|pair| (pair[0] & 0xF8) == 0xD0 && (pair[1] & 0x7F) == 0x05)
}

fn scan_binary_reader_smuggled_rpc_id(payload: &[u8], max_parse_steps: usize) -> Result<()> {
    let mut offset = 0_usize;
    let mut steps = 0_usize;
    while offset < payload.len() {
        steps += 1;
        if steps > max_parse_steps {
            bail!(
                "inbound non-RPC external frame exceeded maxParseSteps ({max_parse_steps}) while checking for smuggled rpcId"
            );
        }
        let Ok(raw_tag) = read_varint(payload, &mut offset) else {
            return Ok(());
        };
        let tag_u32 = raw_tag as u32;
        let field_no = u64::from(tag_u32 >> 3);
        let wire_type = (tag_u32 & 0x07) as u8;
        if field_no == PROTOBUF_RPC_ID_FIELD_NUMBER {
            bail!(
                "inbound non-RPC external frame must not carry internal protobuf rpcId (field 90)"
            );
        }
        match wire_type {
            0 => {
                if read_varint(payload, &mut offset).is_err() {
                    return Ok(());
                }
            }
            1 => {
                let Some(next) = offset.checked_add(8).filter(|&end| end <= payload.len()) else {
                    return Ok(());
                };
                offset = next;
            }
            2 => {
                let Ok(raw_len) = read_varint(payload, &mut offset) else {
                    return Ok(());
                };
                let len = (raw_len as u32) as usize;
                let Some(next) = offset.checked_add(len).filter(|&end| end <= payload.len()) else {
                    return Ok(());
                };
                offset = next;
            }
            5 => {
                let Some(next) = offset.checked_add(4).filter(|&end| end <= payload.len()) else {
                    return Ok(());
                };
                offset = next;
            }
            _ => return Ok(()),
        }
    }
    Ok(())
}

fn reject_inbound_smuggled_rpc_id(payload: &[u8], max_parse_steps: usize) -> Result<()> {
    match inspect_protobuf_rpc_id(payload, max_parse_steps) {
        ProtobufRpcInspection::Valid {
            rpc_id: None,
            saw_rpc_id_field: false,
            ..
        } => Ok(()),
        ProtobufRpcInspection::NotProtobuf {
            saw_rpc_id_field: false,
            ..
        } => {
            // 若存在 TS BinaryReader 32 位截断或 field 0 跳过后仍可能触达 field 90 的字节序列，按 BinaryReader 精确语义二次扫描。
            // Guard against TS BinaryReader differentials (field 0 skip, 32-bit tag/length truncation) reaching field 90.
            if contains_possible_rpc_id_tag_bytes(payload) {
                scan_binary_reader_smuggled_rpc_id(payload, max_parse_steps)?;
            }
            Ok(())
        }
        ProtobufRpcInspection::Valid { .. }
        | ProtobufRpcInspection::NotProtobuf {
            saw_rpc_id_field: true,
            ..
        } => {
            bail!(
                "inbound non-RPC external frame must not carry internal protobuf rpcId (field 90)"
            )
        }
        ProtobufRpcInspection::StepLimitExceeded => {
            bail!(
                "inbound non-RPC external frame exceeded maxParseSteps ({max_parse_steps}) while checking for smuggled rpcId"
            )
        }
    }
}

fn strip_protobuf_rpc_id(payload: &[u8], max_parse_steps: usize) -> Result<Vec<u8>> {
    let mut offset = 0_usize;
    let mut steps = 0_usize;
    let mut stripped = Vec::with_capacity(payload.len());
    while offset < payload.len() {
        steps += 1;
        if steps > max_parse_steps {
            bail!("protobuf RPC payload exceeded maxParseSteps ({max_parse_steps})");
        }
        let field_start = offset;
        let tag = read_varint(payload, &mut offset)?;
        let tag_u32 = u32::try_from(tag)
            .map_err(|_| anyhow::anyhow!("protobuf tag exceeds u32 in external RPC payload"))?;
        let field_number = u64::from(tag_u32 >> 3);
        let wire_type = (tag_u32 & 0x07) as u8;
        if field_number == 0 {
            bail!("invalid protobuf field number 0 in external RPC payload");
        }
        skip_protobuf_field(payload, &mut offset, wire_type)?;
        if field_number != PROTOBUF_RPC_ID_FIELD_NUMBER {
            stripped.extend_from_slice(&payload[field_start..offset]);
        }
    }
    Ok(stripped)
}

fn read_varint(bytes: &[u8], offset: &mut usize) -> Result<u64> {
    let mut value = 0_u64;
    for shift in (0..70).step_by(7) {
        let Some(&byte) = bytes.get(*offset) else {
            bail!("unexpected EOF while reading protobuf varint");
        };
        *offset += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!("protobuf varint exceeds 10 bytes")
}

fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
            out.push(byte);
        } else {
            out.push(byte);
            break;
        }
    }
}

fn skip_protobuf_field(bytes: &[u8], offset: &mut usize, wire_type: u8) -> Result<()> {
    let length = match wire_type {
        0 => {
            read_varint(bytes, offset)?;
            return Ok(());
        }
        1 => 8,
        2 => {
            let len_u32 = u32::try_from(read_varint(bytes, offset)?)
                .map_err(|_| anyhow::anyhow!("protobuf length-delimited field exceeds u32"))?;
            len_u32 as usize
        }
        5 => 4,
        _ => bail!("unsupported protobuf wire type {wire_type}"),
    };
    let next = offset
        .checked_add(length)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| anyhow::anyhow!("unexpected EOF while skipping protobuf field"))?;
    *offset = next;
    Ok(())
}

/// 客户端辅助：编码标准 TiangZ 外部逻辑帧 `[u16 BE msgcode][body][optional rpcId field 90]`。
/// Client helper encoding a standard TiangZ external logical frame `[u16 BE msgcode][body][optional rpcId field 90]`.
pub fn encode_standard_tiangz_frame(msgcode: u16, rpc_id: Option<u32>, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + body.len() + 7);
    out.extend_from_slice(&msgcode.to_be_bytes());
    out.extend_from_slice(body);
    if let Some(id) = rpc_id
        && id != 0
    {
        out.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
        encode_varint(u64::from(id), &mut out);
    }
    out
}

/// 客户端辅助：从标准 TiangZ 逻辑帧提取 `(msgcode, optional rpcId, stripped body)`。
/// Client helper extracting `(msgcode, optional rpcId, stripped body)` from a standard TiangZ frame.
pub fn decode_standard_tiangz_frame(frame: &[u8]) -> Result<(u16, Option<u32>, Vec<u8>)> {
    if frame.len() < 2 {
        bail!("standard TiangZ frame shorter than 2 bytes");
    }
    let msgcode = u16::from_be_bytes([frame[0], frame[1]]);
    match inspect_protobuf_rpc_id(&frame[2..], DEFAULT_MAX_PARSE_STEPS) {
        ProtobufRpcInspection::Valid {
            rpc_id,
            stripped_body,
            ..
        } => Ok((msgcode, rpc_id, stripped_body)),
        ProtobufRpcInspection::NotProtobuf { .. } => Ok((msgcode, None, frame[2..].to_vec())),
        ProtobufRpcInspection::StepLimitExceeded => {
            bail!("standard TiangZ frame exceeded DEFAULT_MAX_PARSE_STEPS")
        }
    }
}

/// 客户端辅助：编码 `external-envelope-v1` 线帧。 / Client helper encoding an `external-envelope-v1` wire frame.
pub fn encode_external_envelope_v1_client(
    msgcode: u16,
    ext_rpc_id: Option<u64>,
    body: &[u8],
    compact_zero_run: bool,
) -> Vec<u8> {
    let mut flags = 0_u8;
    if ext_rpc_id.is_some() {
        flags |= FLAG_HAS_EXTERNAL_RPC_ID;
    }
    if compact_zero_run {
        flags |= FLAG_COMPACT_ZERO_RUN;
    }
    let mut out = Vec::with_capacity(6 + usize::from(ext_rpc_id.is_some()) * 8 + body.len());
    out.extend_from_slice(EXTERNAL_ENVELOPE_MAGIC);
    out.push(1);
    out.push(flags);
    out.extend_from_slice(&msgcode.to_le_bytes());
    if let Some(id) = ext_rpc_id {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(body);
    out
}

/// 客户端辅助：解码 `external-envelope-v1` 线帧为 `(msgcode, optional ext_rpc_id, body)`。
/// Client helper decoding an `external-envelope-v1` wire frame into `(msgcode, optional ext_rpc_id, body)`.
pub fn decode_external_envelope_v1_client(wire: &[u8]) -> Result<(u16, Option<u64>, Vec<u8>)> {
    if wire.len() < 6 || &wire[..2] != EXTERNAL_ENVELOPE_MAGIC || wire[2] != 1 {
        bail!("invalid external-envelope-v1 client frame");
    }
    let flags = wire[3];
    let msgcode = u16::from_le_bytes([wire[4], wire[5]]);
    if flags & FLAG_HAS_EXTERNAL_RPC_ID != 0 {
        if wire.len() < 14 {
            bail!("truncated external-envelope-v1 RPC reply");
        }
        let ext_rpc_id = u64::from_le_bytes(wire[6..14].try_into().unwrap());
        Ok((msgcode, Some(ext_rpc_id), wire[14..].to_vec()))
    } else {
        Ok((msgcode, None, wire[6..].to_vec()))
    }
}

/// 客户端辅助：编码完整 `custom-tcp-frame-v1` 自定义 TCP 线帧（不含 4 字节大端长度头）。
/// Client helper encoding a complete `custom-tcp-frame-v1` custom TCP wire frame without a 4-byte BE length prefix.
pub fn encode_custom_tcp_frame_v1_client(
    msgcode: u16,
    ext_rpc_id: Option<u64>,
    body: &[u8],
    compact_zero_run: bool,
) -> Vec<u8> {
    let mut flags = 0_u8;
    if ext_rpc_id.is_some() {
        flags |= FLAG_HAS_EXTERNAL_RPC_ID;
    }
    if compact_zero_run {
        flags |= FLAG_COMPACT_ZERO_RUN;
    }
    let body_len = (2 + usize::from(ext_rpc_id.is_some()) * 8 + body.len()) as u32;
    let mut out = Vec::with_capacity(CUSTOM_TCP_FRAME_HEADER_LEN + body_len as usize);
    out.extend_from_slice(CUSTOM_TCP_FRAME_MAGIC);
    out.push(1);
    out.push(flags);
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(&msgcode.to_le_bytes());
    if let Some(id) = ext_rpc_id {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(body);
    out
}

/// 客户端辅助：解码 `custom-tcp-frame-v1` 线帧为 `(msgcode, optional ext_rpc_id, body)`。
/// Client helper decoding a `custom-tcp-frame-v1` wire frame into `(msgcode, optional ext_rpc_id, body)`.
pub fn decode_custom_tcp_frame_v1_client(wire: &[u8]) -> Result<(u16, Option<u64>, Vec<u8>)> {
    if wire.len() < CUSTOM_TCP_FRAME_HEADER_LEN + 2
        || &wire[..4] != CUSTOM_TCP_FRAME_MAGIC
        || wire[4] != 1
    {
        bail!("invalid custom-tcp-frame-v1 client frame");
    }
    let flags = wire[5];
    let body_len = u32::from_le_bytes(wire[6..10].try_into().unwrap()) as usize;
    if CUSTOM_TCP_FRAME_HEADER_LEN + body_len != wire.len() {
        bail!("custom-tcp-frame-v1 client frame length mismatch");
    }
    let payload = &wire[CUSTOM_TCP_FRAME_HEADER_LEN..];
    let msgcode = u16::from_le_bytes([payload[0], payload[1]]);
    if flags & FLAG_HAS_EXTERNAL_RPC_ID != 0 {
        if payload.len() < 10 {
            bail!("truncated custom-tcp-frame-v1 RPC frame");
        }
        let ext_rpc_id = u64::from_le_bytes(payload[2..10].try_into().unwrap());
        Ok((msgcode, Some(ext_rpc_id), payload[10..].to_vec()))
    } else {
        Ok((msgcode, None, payload[2..].to_vec()))
    }
}

/// 客户端辅助：编码 `session-stateful-v1` 线帧。 / Client helper encoding a `session-stateful-v1` wire frame.
pub fn encode_session_stateful_v1_client(
    session_tag: u32,
    seq: u32,
    msgcode: u16,
    ext_rpc_id: Option<u64>,
    body: &[u8],
) -> Vec<u8> {
    let flags = if ext_rpc_id.is_some() {
        FLAG_HAS_EXTERNAL_RPC_ID
    } else {
        0
    };
    let masked = apply_session_xor_mask(session_tag, seq, body);
    let mut out = Vec::with_capacity(14 + usize::from(ext_rpc_id.is_some()) * 8 + masked.len());
    out.extend_from_slice(SESSION_STATEFUL_MAGIC);
    out.push(1);
    out.push(flags);
    out.extend_from_slice(&session_tag.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&msgcode.to_le_bytes());
    if let Some(id) = ext_rpc_id {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(&masked);
    out
}

/// 客户端辅助解码后的 `session-stateful-v1` 帧结构。
/// Decoded `session-stateful-v1` frame returned by [`decode_session_stateful_v1_client`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedSessionStatefulFrame {
    pub session_tag: u32,
    pub seq: u32,
    pub msgcode: u16,
    pub ext_rpc_id: Option<u64>,
    pub body: Vec<u8>,
}

/// 客户端辅助：解码 `session-stateful-v1` 线帧。
/// Client helper decoding a `session-stateful-v1` wire frame into [`DecodedSessionStatefulFrame`].
pub fn decode_session_stateful_v1_client(wire: &[u8]) -> Result<DecodedSessionStatefulFrame> {
    if wire.len() < 14 || &wire[..2] != SESSION_STATEFUL_MAGIC || wire[2] != 1 {
        bail!("invalid session-stateful-v1 client frame");
    }
    let flags = wire[3];
    let session_tag = u32::from_le_bytes(wire[4..8].try_into().unwrap());
    let seq = u32::from_le_bytes(wire[8..12].try_into().unwrap());
    let msgcode = u16::from_le_bytes([wire[12], wire[13]]);
    let (ext_rpc_id, masked) = if flags & FLAG_HAS_EXTERNAL_RPC_ID != 0 {
        if wire.len() < 22 {
            bail!("truncated session-stateful-v1 RPC reply");
        }
        (
            Some(u64::from_le_bytes(wire[14..22].try_into().unwrap())),
            &wire[22..],
        )
    } else {
        (None, &wire[14..])
    };
    let body = apply_session_xor_mask(session_tag, seq, masked);
    Ok(DecodedSessionStatefulFrame {
        session_tag,
        seq,
        msgcode,
        ext_rpc_id,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    struct ZeroConsumeBuggyFramer;

    impl TcpIncrementalFramer for ZeroConsumeBuggyFramer {
        fn step(&mut self, buf: &[u8]) -> FramerStep {
            FramerStep::Frame {
                consumed: 0,
                payload: Bytes::copy_from_slice(buf),
            }
        }
    }

    struct AlwaysNeedMoreFramer;

    impl TcpIncrementalFramer for AlwaysNeedMoreFramer {
        fn step(&mut self, _buf: &[u8]) -> FramerStep {
            FramerStep::NeedMore
        }
    }

    #[test]
    fn default_tiangz_v1_preserves_golden_bytes_and_rejects_inner_msgcodes() {
        let resolved = ResolvedExternalWireCodec::default_tiangz_v1();
        assert!(resolved.is_zero_copy_passthrough());
        assert_eq!(resolved.descriptor.codec_id, "tiangz-v1");
        assert_eq!(resolved.descriptor.version, 1);

        let budget = BufferBudget::new(4096);
        let mut session = resolved.create_session(1);
        // 黄金字节样本：C2G_Ping (10001 = 0x2711) + protobuf field 90 rpcId = 7 ([0xD0, 0x05, 0x07])。
        let golden = vec![0x27, 0x11, 0xD0, 0x05, 0x07];
        let decoded = session.decode_inbound(&golden, &budget).unwrap();
        assert_eq!(decoded.as_ref(), golden.as_slice());
        assert_eq!(
            session.encode_outbound(&decoded, &budget).unwrap(),
            OutboundEncodeResult::Frame(Bytes::from(golden.clone()))
        );
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 绝不允许外部 codec 产出或转发 inner 协议段 [20000..30000)。
        let inner_frame = vec![0x4E, 0x20, 0x01]; // 20000
        assert!(session.decode_inbound(&inner_frame, &budget).is_err());
        assert!(matches!(
            session.encode_outbound(&inner_frame, &budget),
            Err(OutboundEncodeError::Codec(_))
        ));
        assert_eq!(budget.snapshot().used_bytes, 0);
    }

    #[test]
    fn cold_config_validation_enforces_registry_audience_transport_and_bounds() {
        // 未注册 codecId / version 拒绝。
        let unknown = ExternalWireCodecConfig {
            codec_id: "unknown-codec".into(),
            ..Default::default()
        };
        assert!(
            resolve_external_wire_codec(
                Some(&unknown),
                ExternalTransportKind::Tcp,
                ExternalEndpointAudience::Outer,
            )
            .is_err()
        );
        let bad_ver = ExternalWireCodecConfig {
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
            version: 2,
            ..Default::default()
        };
        assert!(
            resolve_external_wire_codec(
                Some(&bad_ver),
                ExternalTransportKind::Tcp,
                ExternalEndpointAudience::Outer,
            )
            .is_err()
        );

        // Inner 端点禁止非默认 external codec。
        let envelope = ExternalWireCodecConfig {
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
            ..Default::default()
        };
        assert!(
            resolve_external_wire_codec(
                Some(&envelope),
                ExternalTransportKind::Tcp,
                ExternalEndpointAudience::Inner,
            )
            .is_err()
        );

        // 自定义 TCP 增量分帧器只能绑定在显式 outer/tcp 上。
        let custom_tcp = ExternalWireCodecConfig {
            codec_id: CUSTOM_TCP_FRAME_V1_CODEC_ID.into(),
            ..Default::default()
        };
        assert!(
            resolve_external_wire_codec(
                Some(&custom_tcp),
                ExternalTransportKind::Tcp,
                ExternalEndpointAudience::Outer,
            )
            .is_ok()
        );
        for (proto, audience) in [
            (ExternalTransportKind::Tcp, ExternalEndpointAudience::Mixed),
            (ExternalTransportKind::Tcp, ExternalEndpointAudience::Inner),
            (ExternalTransportKind::Auto, ExternalEndpointAudience::Outer),
            (
                ExternalTransportKind::WebSocket,
                ExternalEndpointAudience::Outer,
            ),
            (ExternalTransportKind::Kcp, ExternalEndpointAudience::Outer),
        ] {
            assert!(
                resolve_external_wire_codec(Some(&custom_tcp), proto, audience).is_err(),
                "custom TCP framer must reject ({proto:?}, {audience:?})"
            );
        }

        // audience=inner 不仅拒绝非默认编解码器，也拒绝 tiangz-v1 附带任何会被静默忽略的非默认覆盖项。
        assert!(
            resolve_external_wire_codec(
                Some(&ExternalWireCodecConfig::default()),
                ExternalTransportKind::Tcp,
                ExternalEndpointAudience::Inner,
            )
            .is_ok()
        );
        for inner_override in [
            ExternalWireCodecConfig {
                max_wire_frame_bytes: Some(4096),
                ..Default::default()
            },
            ExternalWireCodecConfig {
                allowed_msgcodes: Some(vec![10_001]),
                ..Default::default()
            },
            ExternalWireCodecConfig {
                max_pending_rpcs: Some(16),
                ..Default::default()
            },
        ] {
            assert!(
                resolve_external_wire_codec(
                    Some(&inner_override),
                    ExternalTransportKind::Tcp,
                    ExternalEndpointAudience::Inner,
                )
                .is_err(),
                "inner endpoint must reject non-default override: {inner_override:?}"
            );
        }

        // 零值、越界扩张比、空/内部白名单均拒绝。
        for bad in [
            ExternalWireCodecConfig {
                max_wire_frame_bytes: Some(0),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                max_decoded_bytes: Some(1),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                max_expansion_ratio: Some(0),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                max_expansion_ratio: Some(65),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                max_pending_rpcs: Some(0),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                partial_frame_timeout_ms: Some(0),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                allowed_msgcodes: Some(vec![]),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                allowed_msgcodes: Some(vec![20_000]),
                ..envelope.clone()
            },
            ExternalWireCodecConfig {
                allowed_msgcodes: Some(vec![10_001, 10_001]),
                ..envelope
            },
        ] {
            assert!(
                resolve_external_wire_codec(
                    Some(&bad),
                    ExternalTransportKind::Tcp,
                    ExternalEndpointAudience::Outer,
                )
                .is_err(),
                "expected invalid config to fail: {bad:?}"
            );
        }
    }

    #[test]
    fn rpc_correlation_enforces_bounds_timeout_encode_failure_and_disconnect_cleanup() {
        let cfg = ExternalWireCodecConfig {
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
            max_pending_rpcs: Some(2),
            pending_rpc_timeout_ms: Some(200),
            max_wire_frame_bytes: Some(40),
            ..Default::default()
        };
        let resolved = resolve_external_wire_codec(
            Some(&cfg),
            ExternalTransportKind::WebSocket,
            ExternalEndpointAudience::Outer,
        )
        .unwrap();
        let budget = BufferBudget::new(4096);
        let mut session = resolved.create_session(7);
        let t0 = Instant::now();

        // 提交两条 RPC 占满 maxPendingRpcs=2；第三条立拒。
        let req1 = encode_external_envelope_v1_client(10_001, Some(0xAA01), b"\x0a\x02hi", false);
        let req2 = encode_external_envelope_v1_client(10_001, Some(0xAA02), b"\x0a\x02ok", false);
        let req3 = encode_external_envelope_v1_client(10_001, Some(0xAA03), b"\x0a\x02no", false);

        let std1 = session.decode_inbound_at(&req1, &budget, t0).unwrap();
        let std2 = session.decode_inbound_at(&req2, &budget, t0).unwrap();
        assert!(session.decode_inbound_at(&req3, &budget, t0).is_err());
        assert_eq!(session.pending_rpc_count(), 2);

        let (_, Some(internal_1), body_1) = decode_standard_tiangz_frame(&std1).unwrap() else {
            panic!("expected internal rpc id 1");
        };
        let (_, Some(internal_2), _) = decode_standard_tiangz_frame(&std2).unwrap() else {
            panic!("expected internal rpc id 2");
        };
        assert_eq!(body_1, b"\x0a\x02hi");

        // 正常回复归还第一条关联项并精确还原 64 位 external_rpc_id。
        let reply1_std = encode_standard_tiangz_frame(10_002, Some(internal_1), b"\x0a\x03ack");
        let OutboundEncodeResult::Frame(reply1_wire) = session
            .encode_outbound_at(&reply1_std, &budget, t0)
            .unwrap()
        else {
            panic!("expected encoded reply 1");
        };
        let (resp_code, resp_ext_id, resp_body) =
            decode_external_envelope_v1_client(&reply1_wire).unwrap();
        assert_eq!(resp_code, 10_002);
        assert_eq!(resp_ext_id, Some(0xAA01));
        assert_eq!(resp_body, b"\x0a\x03ack");
        assert_eq!(session.pending_rpc_count(), 1);

        // 编码超限失败时同样必须归还已弹出的关联项，不能泄漏名额。
        let mut huge_pb = vec![0x0a, 64];
        huge_pb.extend_from_slice(&[0x41; 64]);
        let huge_reply2 = encode_standard_tiangz_frame(10_002, Some(internal_2), &huge_pb);
        assert!(matches!(
            session.encode_outbound_at(&huge_reply2, &budget, t0),
            Err(OutboundEncodeError::Codec(_))
        ));
        assert_eq!(session.pending_rpc_count(), 0);

        // 超时自动回收后，迟到回复返回 DropExpiredRpc，且名额可供新请求复用。
        let std3 = session.decode_inbound_at(&req3, &budget, t0).unwrap();
        let (_, Some(internal_3), _) = decode_standard_tiangz_frame(&std3).unwrap() else {
            panic!("expected internal rpc id 3");
        };
        let after_timeout = t0 + Duration::from_millis(250);
        let late_reply3 = encode_standard_tiangz_frame(10_002, Some(internal_3), b"");
        assert_eq!(
            session
                .encode_outbound_at(&late_reply3, &budget, after_timeout)
                .unwrap(),
            OutboundEncodeResult::DropExpiredRpc
        );
        assert_eq!(session.pending_rpc_count(), 0);
        assert_eq!(session.expired_rpc_count(), 1);

        // 断线显式清空未完成关联项；重连新会话使用全新 session_generation，无旧项残留。
        let _ = session
            .decode_inbound_at(&req1, &budget, after_timeout)
            .unwrap();
        assert_eq!(session.pending_rpc_count(), 1);
        assert_eq!(session.on_disconnect(), 1);
        assert_eq!(session.pending_rpc_count(), 0);

        let reconnected = resolved.create_session(7);
        assert!(reconnected.session_generation() > session.session_generation());
        assert_eq!(reconnected.pending_rpc_count(), 0);
        assert_eq!(budget.snapshot().used_bytes, 0);
    }

    #[test]
    fn expansion_ratio_parse_steps_and_simultaneous_residency_budget_are_enforced() {
        let cfg = ExternalWireCodecConfig {
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
            max_decoded_bytes: Some(128),
            max_expansion_ratio: Some(4),
            max_parse_steps: Some(4),
            ..Default::default()
        };
        let resolved = resolve_external_wire_codec(
            Some(&cfg),
            ExternalTransportKind::Tcp,
            ExternalEndpointAudience::Outer,
        )
        .unwrap();
        let budget = BufferBudget::new(4096);
        let mut session = resolved.create_session(9);

        // 合法有界零游程：输入 9 字节展开为 20 字节 (<= 9 * 4 = 36)。
        let ok_rle = encode_external_envelope_v1_client(10_005, None, &[0x00, 20, 0x00], true);
        let decoded = session.decode_inbound(&ok_rle, &budget).unwrap();
        assert_eq!(decoded.len(), 2 + 20);
        assert!(decoded[2..].iter().all(|&b| b == 0));

        // 扩张炸弹：输入 9 字节尝试展开为 100 字节 (> 9 * 4 = 36) -> 拒绝！
        let bomb_rle = encode_external_envelope_v1_client(10_005, None, &[0x00, 100, 0x00], true);
        assert!(session.decode_inbound(&bomb_rle, &budget).is_err());

        // 超过 maxParseSteps=4 的 5 条零长度指令 -> 拒绝！
        let too_many_steps = [0x00, 1, 0x00].repeat(5);
        let step_bomb = encode_external_envelope_v1_client(10_005, None, &too_many_steps, true);
        assert!(session.decode_inbound(&step_bomb, &budget).is_err());
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 同时驻留预算验证：标准帧 10 字节 + 编码输出 14 字节 = 24 字节，20 字节预算必拒并归零。
        let tight_budget = BufferBudget::new(20);
        let std_push = encode_standard_tiangz_frame(10_005, None, &[0x33; 8]);
        assert_eq!(
            session.encode_outbound(&std_push, &tight_budget),
            Err(OutboundEncodeError::ProcessByteLimit)
        );
        assert_eq!(tight_budget.snapshot().used_bytes, 0);
    }

    #[test]
    fn mixed_codec_broadcast_cache_reuses_shareable_and_isolates_stateful_sessions() {
        let env_resolved = resolve_external_wire_codec(
            Some(&ExternalWireCodecConfig {
                codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
                ..Default::default()
            }),
            ExternalTransportKind::Tcp,
            ExternalEndpointAudience::Outer,
        )
        .unwrap();
        let stateful_resolved = resolve_external_wire_codec(
            Some(&ExternalWireCodecConfig {
                codec_id: SESSION_STATEFUL_V1_CODEC_ID.into(),
                ..Default::default()
            }),
            ExternalTransportKind::Tcp,
            ExternalEndpointAudience::Outer,
        )
        .unwrap();

        let mut env_a = env_resolved.create_session(1);
        let mut env_b = env_resolved.create_session(2);
        let mut state_a = stateful_resolved.create_session(3);
        let mut state_b = stateful_resolved.create_session(4);

        let budget = BufferBudget::new(4096);
        let broadcast_std = Bytes::from(encode_standard_tiangz_frame(
            10_050,
            None,
            b"world-broadcast-payload",
        ));

        let mut cache = BroadcastEncodeCache::new();
        let OutboundEncodeResult::Frame(wire_env_a) = cache
            .encode_for_session(&mut env_a, &broadcast_std, 4, &budget)
            .unwrap()
        else {
            panic!("expected env_a frame");
        };
        let OutboundEncodeResult::Frame(wire_env_b) = cache
            .encode_for_session(&mut env_b, &broadcast_std, 4, &budget)
            .unwrap()
        else {
            panic!("expected env_b frame");
        };
        let OutboundEncodeResult::Frame(wire_state_a) = cache
            .encode_for_session(&mut state_a, &broadcast_std, 4, &budget)
            .unwrap()
        else {
            panic!("expected state_a frame");
        };
        let OutboundEncodeResult::Frame(wire_state_b) = cache
            .encode_for_session(&mut state_b, &broadcast_std, 4, &budget)
            .unwrap()
        else {
            panic!("expected state_b frame");
        };

        assert_eq!(cache.cache_misses, 1);
        assert_eq!(cache.cache_hits, 1);
        assert_eq!(cache.non_shareable_encodes, 2);
        assert_eq!(env_a.outbound_encode_count(), 1);
        assert_eq!(env_b.outbound_encode_count(), 0);
        assert_eq!(wire_env_a, wire_env_b);
        assert_ne!(wire_state_a, wire_state_b);

        let (code_a, rpc_a, body_a) = decode_external_envelope_v1_client(&wire_env_a).unwrap();
        assert_eq!(
            (code_a, rpc_a, body_a.as_slice()),
            (10_050, None, b"world-broadcast-payload".as_slice())
        );

        let dec_a = decode_session_stateful_v1_client(&wire_state_a).unwrap();
        let dec_b = decode_session_stateful_v1_client(&wire_state_b).unwrap();
        assert_ne!(dec_a.session_tag, dec_b.session_tag);
        assert_eq!((dec_a.seq, dec_b.seq), (1, 1));
        assert_eq!(
            (dec_a.msgcode, dec_a.ext_rpc_id, dec_a.body.as_slice()),
            (10_050, None, b"world-broadcast-payload".as_slice())
        );
        assert_eq!(
            (dec_b.msgcode, dec_b.ext_rpc_id, dec_b.body.as_slice()),
            (10_050, None, b"world-broadcast-payload".as_slice())
        );
        // 缓存在单批存活期间必须真正占用出站 BufferBudget，释放后精确归零。
        assert_eq!(cache.cached_bytes(), wire_env_a.len());
        assert_eq!(budget.snapshot().used_bytes, wire_env_a.len() as u64);
        drop(cache);
        assert_eq!(budget.snapshot().used_bytes, 0);
    }

    #[tokio::test]
    async fn incremental_tcp_framer_enforces_zero_consume_cap_timeout_sticky_and_fragments() {
        let budget = BufferBudget::new(4096);

        // 1. consumed == 0 必须按协议违例立即拒绝并归还预算。
        {
            let (mut tx, rx) = tokio::io::duplex(64);
            tx.write_all(b"abcd").await.unwrap();
            let mut reader = IncrementalTcpStreamReader::new(
                rx,
                ZeroConsumeBuggyFramer,
                &[],
                budget.clone(),
                64,
                Duration::from_millis(200),
            )
            .unwrap();
            let err = reader.next_frame().await.unwrap_err();
            assert!(err.to_string().contains("invalid consumed byte count 0"));
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 2. 部分帧累计超 maxPartialFrameBytes 拒绝并归还预算。
        {
            let (mut tx, rx) = tokio::io::duplex(64);
            tx.write_all(&[0x55; 32]).await.unwrap();
            let mut reader = IncrementalTcpStreamReader::new(
                rx,
                AlwaysNeedMoreFramer,
                &[],
                budget.clone(),
                16,
                Duration::from_millis(200),
            )
            .unwrap();
            let err = reader.next_frame().await.unwrap_err();
            assert!(err.to_string().contains("maxPartialFrameBytes"));
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 3. 慢速半包持续滴灌不能重置原始部分帧截止时间，到期必须断开并归还预算。
        {
            let (mut tx, rx) = tokio::io::duplex(64);
            let mut reader = IncrementalTcpStreamReader::new(
                rx,
                CustomTcpFrameV1Framer::new(128),
                &[],
                budget.clone(),
                128,
                Duration::from_millis(60),
            )
            .unwrap();
            let trickle = tokio::spawn(async move {
                let frame = encode_custom_tcp_frame_v1_client(10_001, None, b"slow-body", false);
                for &byte in &frame[..6] {
                    if tx.write_all(&[byte]).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            });
            let err = reader.next_frame().await.unwrap_err();
            assert!(err.to_string().contains("timed out"));
            trickle.abort();
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 4. 逐字节分片 + 单包粘连多帧 + 正常 EOF 与残缺 EOF 全部精确处理。
        {
            let (mut tx, rx) = tokio::io::duplex(256);
            let f1 = encode_custom_tcp_frame_v1_client(10_001, Some(1), b"one", false);
            let f2 = encode_custom_tcp_frame_v1_client(10_002, None, b"two", false);
            let f3 = encode_custom_tcp_frame_v1_client(10_003, Some(2), b"three", false);
            let f1_clone = f1.clone();
            let f2_clone = f2.clone();
            let f3_clone = f3.clone();
            let writer = tokio::spawn(async move {
                // 第一帧逐字节发送。
                for &b in &f1_clone {
                    tx.write_all(&[b]).await.unwrap();
                    tokio::task::yield_now().await;
                }
                // 第二与第三帧粘连在一个 write 中发送。
                let mut sticky = Vec::new();
                sticky.extend_from_slice(&f2_clone);
                sticky.extend_from_slice(&f3_clone);
                tx.write_all(&sticky).await.unwrap();
                tx.shutdown().await.unwrap();
            });
            let mut reader = IncrementalTcpStreamReader::new(
                rx,
                CustomTcpFrameV1Framer::new(256),
                &[],
                budget.clone(),
                256,
                Duration::from_secs(1),
            )
            .unwrap();
            assert_eq!(
                reader.next_frame().await.unwrap().unwrap().as_ref(),
                f1.as_slice()
            );
            assert_eq!(
                reader.next_frame().await.unwrap().unwrap().as_ref(),
                f2.as_slice()
            );
            assert_eq!(
                reader.next_frame().await.unwrap().unwrap().as_ref(),
                f3.as_slice()
            );
            assert!(reader.next_frame().await.unwrap().is_none());
            writer.await.unwrap();
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 5. 残缺半包遇 EOF 必须报错。
        {
            let (mut tx, rx) = tokio::io::duplex(64);
            let f1 = encode_custom_tcp_frame_v1_client(10_001, None, b"truncated", false);
            tx.write_all(&f1[..f1.len() - 2]).await.unwrap();
            drop(tx);
            let mut reader = IncrementalTcpStreamReader::new(
                rx,
                CustomTcpFrameV1Framer::new(128),
                &[],
                budget.clone(),
                128,
                Duration::from_secs(1),
            )
            .unwrap();
            assert!(
                reader
                    .next_frame()
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("EOF")
            );
        }
        assert_eq!(budget.snapshot().used_bytes, 0);
    }

    #[test]
    fn inbound_non_rpc_smuggled_field90_and_duplicate_inflight_external_rpc_id_are_rejected() {
        let budget = BufferBudget::new(4096);
        let t0 = Instant::now();

        // 覆盖三种非透传外部 codec：external-envelope-v1、custom-tcp-frame-v1、session-stateful-v1。
        for (codec_id, make_frame) in [
            (
                EXTERNAL_ENVELOPE_V1_CODEC_ID,
                (|code, rpc_id, body: &[u8]| {
                    encode_external_envelope_v1_client(code, rpc_id, body, false)
                }) as fn(u16, Option<u64>, &[u8]) -> Vec<u8>,
            ),
            (
                CUSTOM_TCP_FRAME_V1_CODEC_ID,
                (|code, rpc_id, body: &[u8]| {
                    encode_custom_tcp_frame_v1_client(code, rpc_id, body, false)
                }) as fn(u16, Option<u64>, &[u8]) -> Vec<u8>,
            ),
            (
                SESSION_STATEFUL_V1_CODEC_ID,
                (|code, rpc_id, body: &[u8]| {
                    encode_session_stateful_v1_client(0x1122_3344, 1, code, rpc_id, body)
                }) as fn(u16, Option<u64>, &[u8]) -> Vec<u8>,
            ),
        ] {
            let cfg = ExternalWireCodecConfig {
                codec_id: codec_id.into(),
                max_pending_rpcs: Some(4),
                pending_rpc_timeout_ms: Some(200),
                max_parse_steps: Some(4),
                ..Default::default()
            };
            let resolved = resolve_external_wire_codec(
                Some(&cfg),
                ExternalTransportKind::Tcp,
                ExternalEndpointAudience::Outer,
            )
            .unwrap();
            let mut session = resolved.create_session(101);

            // 先建立一条真实在途 RPC（external_rpc_id = 0xAA01 -> internal_rpc_id = 1）。
            let real_rpc = make_frame(10_001, Some(0xAA01), b"\x0a\x02hi");
            let std_real = session.decode_inbound_at(&real_rpc, &budget, t0).unwrap();
            let (_, Some(internal_id), _) = decode_standard_tiangz_frame(&std_real).unwrap() else {
                panic!("expected allocated internal_rpc_id for {codec_id}");
            };
            assert_eq!(session.pending_rpc_count(), 1);

            // 1. 同一连接上在途重复 external_rpc_id 必须被拒绝且不破坏既有在途槽位。
            let dup_rpc = make_frame(10_001, Some(0xAA01), b"\x0a\x03dup");
            let dup_err = session
                .decode_inbound_at(&dup_rpc, &budget, t0)
                .unwrap_err();
            assert!(
                dup_err
                    .to_string()
                    .contains("duplicate pending external_rpc_id"),
                "unexpected duplicate error for {codec_id}: {dup_err}"
            );
            assert_eq!(session.pending_rpc_count(), 1);

            // 2. flags == 0 的非 RPC 帧偷带内部 protobuf field 90（非零、零、后接垃圾或超步数）必须一律拒绝。
            let mut smuggled_valid = b"\x0a\x02hi".to_vec();
            smuggled_valid.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
            encode_varint(u64::from(internal_id), &mut smuggled_valid);
            assert!(
                session
                    .decode_inbound_at(&make_frame(10_005, None, &smuggled_valid), &budget, t0)
                    .is_err(),
                "{codec_id} must reject smuggled non-zero field 90 on non-RPC frame"
            );

            let mut smuggled_zero = b"\x0a\x02hi".to_vec();
            smuggled_zero.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
            smuggled_zero.push(0x00);
            assert!(
                session
                    .decode_inbound_at(&make_frame(10_005, None, &smuggled_zero), &budget, t0)
                    .is_err(),
                "{codec_id} must reject smuggled zero field 90 on non-RPC frame"
            );

            let mut smuggled_prefix_garbage = PROTOBUF_RPC_ID_TAG_BYTES.to_vec();
            smuggled_prefix_garbage.extend_from_slice(&[0x01, 0xFF, 0xFF]);
            assert!(
                session
                    .decode_inbound_at(
                        &make_frame(10_005, None, &smuggled_prefix_garbage),
                        &budget,
                        t0,
                    )
                    .is_err(),
                "{codec_id} must reject smuggled field 90 followed by garbage"
            );

            let mut smuggled_past_steps = [0x08_u8, 0x01].repeat(5);
            smuggled_past_steps.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
            encode_varint(u64::from(internal_id), &mut smuggled_past_steps);
            assert!(
                session
                    .decode_inbound_at(&make_frame(10_005, None, &smuggled_past_steps), &budget, t0)
                    .is_err(),
                "{codec_id} must reject non-RPC frame exceeding maxParseSteps"
            );

            // 2b. 对齐 TS BinaryReader 语义的解析器分歧绕过尝试（field 0 前缀、超 32 位 tag 截断、超 32 位 length 截断）也必须拒绝。
            let mut smuggled_field0_prefix = vec![0x00, 0x00];
            smuggled_field0_prefix.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
            encode_varint(u64::from(internal_id), &mut smuggled_field0_prefix);
            assert!(
                session
                    .decode_inbound_at(
                        &make_frame(10_005, None, &smuggled_field0_prefix),
                        &budget,
                        t0,
                    )
                    .is_err(),
                "{codec_id} must reject field-0 prefixed smuggled field 90"
            );

            let mut smuggled_u64_tag = vec![0xD0, 0x85, 0x80, 0x80, 0x10];
            encode_varint(u64::from(internal_id), &mut smuggled_u64_tag);
            assert!(
                session
                    .decode_inbound_at(&make_frame(10_005, None, &smuggled_u64_tag), &budget, t0)
                    .is_err(),
                "{codec_id} must reject 64-bit truncated field-90 tag on non-RPC frame"
            );
            assert!(
                session
                    .decode_inbound_at(
                        &make_frame(10_001, Some(0xAA99), &smuggled_u64_tag),
                        &budget,
                        t0,
                    )
                    .is_err(),
                "{codec_id} must reject 64-bit truncated tag on RPC frame without polluting table"
            );
            assert_eq!(session.pending_rpc_count(), 1);

            let mut smuggled_u64_len = vec![0x0A, 0x80, 0x80, 0x80, 0x80, 0x10];
            smuggled_u64_len.extend_from_slice(&PROTOBUF_RPC_ID_TAG_BYTES);
            encode_varint(u64::from(internal_id), &mut smuggled_u64_len);
            assert!(
                session
                    .decode_inbound_at(&make_frame(10_005, None, &smuggled_u64_len), &budget, t0)
                    .is_err(),
                "{codec_id} must reject 64-bit truncated length-delimited smuggling"
            );

            // 2c. 合法 protobuf string/bytes 字段内容恰好包含 [0xD0, 0x05, 0x01] 不应误判拒绝。
            let pb_bytes_containing_tag = b"\x0a\x03\xD0\x05\x01";
            let decoded_nested = session
                .decode_inbound_at(
                    &make_frame(10_005, None, pb_bytes_containing_tag),
                    &budget,
                    t0,
                )
                .unwrap();
            assert_eq!(&decoded_nested[2..], pb_bytes_containing_tag);

            // 2d. 解码后预算不足失败时，必须回滚当次刚插入的 RPC 槽位，不残留占坑。
            let rpc_for_budget_fail = make_frame(10_001, Some(0xAA77), b"\x0a\x02hi");
            let tiny_ingress_budget = BufferBudget::new(rpc_for_budget_fail.len());
            assert!(
                session
                    .decode_inbound_at(&rpc_for_budget_fail, &tiny_ingress_budget, t0)
                    .is_err(),
                "{codec_id} must fail simultaneous ingress residency reservation"
            );
            assert_eq!(session.pending_rpc_count(), 1);
            assert_eq!(tiny_ingress_budget.snapshot().used_bytes, 0);
            // 刚失败的 external_rpc_id 0xAA77 未残留，后续预算充足时仍可正常使用。
            let std_retry = session
                .decode_inbound_at(&rpc_for_budget_fail, &budget, t0)
                .unwrap();
            let (_, Some(retry_internal_id), _) = decode_standard_tiangz_frame(&std_retry).unwrap()
            else {
                panic!("expected allocated internal_rpc_id after rollback for {codec_id}");
            };
            assert_eq!(session.pending_rpc_count(), 2);
            let retry_reply = encode_standard_tiangz_frame(10_002, Some(retry_internal_id), b"");
            assert!(matches!(
                session
                    .encode_outbound_at(&retry_reply, &budget, t0)
                    .unwrap(),
                OutboundEncodeResult::Frame(_)
            ));
            assert_eq!(session.pending_rpc_count(), 1);

            // 3. 合法的非 RPC 单向帧（标准 protobuf 与不透明非 protobuf 字节）仍正常通过。
            let ok_pb_oneway = make_frame(10_005, None, b"\x0a\x04ping");
            let std_pb = session
                .decode_inbound_at(&ok_pb_oneway, &budget, t0)
                .unwrap();
            assert_eq!(
                decode_standard_tiangz_frame(&std_pb).unwrap(),
                (10_005, None, b"\x0a\x04ping".to_vec())
            );
            let ok_raw_oneway = make_frame(10_006, None, b"oneway-body");
            let std_raw = session
                .decode_inbound_at(&ok_raw_oneway, &budget, t0)
                .unwrap();
            assert_eq!(std_raw.as_ref()[2..], *b"oneway-body");

            // 4. 正常回复归还后，以及超时回收后，同一个 external_rpc_id 可以安全复用。
            let reply_std = encode_standard_tiangz_frame(10_002, Some(internal_id), b"\x0a\x02ok");
            assert!(matches!(
                session.encode_outbound_at(&reply_std, &budget, t0).unwrap(),
                OutboundEncodeResult::Frame(_)
            ));
            assert_eq!(session.pending_rpc_count(), 0);

            let reused_after_reply = make_frame(10_001, Some(0xAA01), b"\x0a\x02r2");
            assert!(
                session
                    .decode_inbound_at(&reused_after_reply, &budget, t0)
                    .is_ok()
            );
            assert_eq!(session.pending_rpc_count(), 1);
            assert!(
                session
                    .decode_inbound_at(&reused_after_reply, &budget, t0)
                    .is_err()
            );

            // 超时后再次使用同一 external_rpc_id 必须自动回收旧槽并成功登记。
            let after_expiry = t0 + Duration::from_millis(250);
            assert!(
                session
                    .decode_inbound_at(&reused_after_reply, &budget, after_expiry)
                    .is_ok()
            );
            assert_eq!(session.pending_rpc_count(), 1);
            assert_eq!(session.expired_rpc_count(), 1);
            assert_eq!(session.on_disconnect(), 1);
        }
        assert_eq!(budget.snapshot().used_bytes, 0);
    }

    #[test]
    fn outbound_step_limit_exceeded_reclaims_rpc_slot_rejects_codec_and_skips_broadcast_cache() {
        let cfg = ExternalWireCodecConfig {
            codec_id: EXTERNAL_ENVELOPE_V1_CODEC_ID.into(),
            max_parse_steps: Some(4),
            allowed_msgcodes: Some(vec![10_001, 10_002, 10_050]),
            ..Default::default()
        };
        let resolved = resolve_external_wire_codec(
            Some(&cfg),
            ExternalTransportKind::Tcp,
            ExternalEndpointAudience::Outer,
        )
        .unwrap();
        let budget = BufferBudget::new(4096);
        let mut session = resolved.create_session(202);
        let t0 = Instant::now();

        // 构造含 6 个顶层字段（> maxParseSteps=4）且末尾带 field 90 的宿主 RPC 回复。
        let req1 = encode_external_envelope_v1_client(10_001, Some(0xBB01), b"\x0a\x02q1", false);
        let std1 = session.decode_inbound_at(&req1, &budget, t0).unwrap();
        let (_, Some(internal_1), _) = decode_standard_tiangz_frame(&std1).unwrap() else {
            panic!("expected internal rpc id 1");
        };
        let many_fields = [0x08_u8, 0x01].repeat(6);
        let big_reply = encode_standard_tiangz_frame(10_002, Some(internal_1), &many_fields);

        // broadcast_cache_key 不得将超步数帧误判为无 rpc_id。
        assert!(session.broadcast_cache_key(&big_reply).is_none());

        // encode_outbound_at 必须明确返回 Codec 错误，绝不能走 flags=0 单向透传，且必须归还关联槽。
        let err = session
            .encode_outbound_at(&big_reply, &budget, t0)
            .unwrap_err();
        assert!(
            matches!(err, OutboundEncodeError::Codec(ref msg) if msg.contains("maxParseSteps")),
            "expected maxParseSteps codec error, got {err:?}"
        );
        assert_eq!(session.pending_rpc_count(), 0);

        // 即便是在白名单校验失败路径上，末尾带 field 90 的超步数回复也必须回收关联槽。
        let req2 = encode_external_envelope_v1_client(10_001, Some(0xBB02), b"\x0a\x02q2", false);
        let std2 = session.decode_inbound_at(&req2, &budget, t0).unwrap();
        let (_, Some(internal_2), _) = decode_standard_tiangz_frame(&std2).unwrap() else {
            panic!("expected internal rpc id 2");
        };
        let disallowed_big_reply =
            encode_standard_tiangz_frame(10_999, Some(internal_2), &many_fields);
        assert!(matches!(
            session.encode_outbound_at(&disallowed_big_reply, &budget, t0),
            Err(OutboundEncodeError::Codec(_))
        ));
        assert_eq!(session.pending_rpc_count(), 0);

        // 纯多字段广播超步数同样不会误入缓存键，且返回明确编码错误。
        let many_fields_broadcast = encode_standard_tiangz_frame(10_050, None, &many_fields);
        assert!(
            session
                .broadcast_cache_key(&many_fields_broadcast)
                .is_none()
        );
        let mut cache = BroadcastEncodeCache::new();
        assert!(matches!(
            cache.encode_for_session(
                &mut session,
                &Bytes::from(many_fields_broadcast),
                3,
                &budget,
            ),
            Err(OutboundEncodeError::Codec(_))
        ));
        assert_eq!(cache.cache_misses, 0);
        assert_eq!(cache.cache_hits, 0);
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 早期 ProcessByteLimit 失败路径同样回收在途 RPC 关联槽，且另外两种外部 codec 超步数同样回收关联槽。
        let req3 = encode_external_envelope_v1_client(10_001, Some(0xBB03), b"\x0a\x02q3", false);
        let std3 = session.decode_inbound_at(&req3, &budget, t0).unwrap();
        let (_, Some(internal_3), _) = decode_standard_tiangz_frame(&std3).unwrap() else {
            panic!("expected internal rpc id 3");
        };
        let reply3 = encode_standard_tiangz_frame(10_002, Some(internal_3), b"\x0a\x04body");
        let zero_budget = BufferBudget::new(1);
        assert_eq!(
            session.encode_outbound_at(&reply3, &zero_budget, t0),
            Err(OutboundEncodeError::ProcessByteLimit)
        );
        assert_eq!(session.pending_rpc_count(), 0);
        assert_eq!(zero_budget.snapshot().used_bytes, 0);

        for (codec_id, make_req) in [
            (
                CUSTOM_TCP_FRAME_V1_CODEC_ID,
                (|code, rpc_id, body: &[u8]| {
                    encode_custom_tcp_frame_v1_client(code, rpc_id, body, false)
                }) as fn(u16, Option<u64>, &[u8]) -> Vec<u8>,
            ),
            (
                SESSION_STATEFUL_V1_CODEC_ID,
                (|code, rpc_id, body: &[u8]| {
                    encode_session_stateful_v1_client(0x2233_4455, 1, code, rpc_id, body)
                }) as fn(u16, Option<u64>, &[u8]) -> Vec<u8>,
            ),
        ] {
            let other_resolved = resolve_external_wire_codec(
                Some(&ExternalWireCodecConfig {
                    codec_id: codec_id.into(),
                    max_parse_steps: Some(4),
                    ..Default::default()
                }),
                ExternalTransportKind::Tcp,
                ExternalEndpointAudience::Outer,
            )
            .unwrap();
            let mut other_session = other_resolved.create_session(203);
            let req = make_req(10_001, Some(0xBC01), b"\x0a\x02ok");
            let std_req = other_session.decode_inbound_at(&req, &budget, t0).unwrap();
            let (_, Some(int_id), _) = decode_standard_tiangz_frame(&std_req).unwrap() else {
                panic!("expected internal rpc id for {codec_id}");
            };
            let big = encode_standard_tiangz_frame(10_002, Some(int_id), &many_fields);
            assert!(other_session.broadcast_cache_key(&big).is_none());
            assert!(matches!(
                other_session.encode_outbound_at(&big, &budget, t0),
                Err(OutboundEncodeError::Codec(ref msg)) if msg.contains("maxParseSteps")
            ));
            assert_eq!(other_session.pending_rpc_count(), 0);
        }
        assert_eq!(budget.snapshot().used_bytes, 0);
    }

    #[tokio::test]
    async fn incremental_tcp_buffer_driver_enforces_deadline_on_push_and_all_framing_invariants() {
        let budget = BufferBudget::new(4096);

        // 1. consumed == 0 立即拒绝并归还预算。
        {
            let mut driver = IncrementalTcpBufferDriver::new(
                ZeroConsumeBuggyFramer,
                b"abcd",
                budget.clone(),
                64,
                Duration::from_millis(200),
            )
            .unwrap();
            let err = driver.try_next_frame().unwrap_err();
            assert!(err.to_string().contains("invalid consumed byte count 0"));
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 2. 超过 maxPartialFrameBytes 立即拒绝并归还预算。
        {
            let mut driver = IncrementalTcpBufferDriver::new(
                AlwaysNeedMoreFramer,
                &[0x11; 8],
                budget.clone(),
                16,
                Duration::from_millis(200),
            )
            .unwrap();
            assert!(driver.try_next_frame().unwrap().is_none());
            let err = driver.push(&[0x22; 9]).unwrap_err();
            assert!(err.to_string().contains("maxPartialFrameBytes"));
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 3. 持续慢速滴灌不得重置原始部分帧截止时间；超时后即使一次性补齐剩余完整字节，push 与 try_next_frame 均必须拒绝。
        {
            let full = encode_custom_tcp_frame_v1_client(10_001, None, b"late-complete", false);
            let mut driver = IncrementalTcpBufferDriver::new(
                CustomTcpFrameV1Framer::new(128),
                &full[..4],
                budget.clone(),
                128,
                Duration::from_millis(50),
            )
            .unwrap();
            let initial_deadline = driver.partial_deadline().unwrap();
            assert!(driver.try_next_frame().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(20)).await;
            driver.push(&full[4..6]).unwrap();
            assert_eq!(
                driver.partial_deadline(),
                Some(initial_deadline),
                "trickle push must never extend the original partial_deadline"
            );
            assert!(driver.try_next_frame().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(45)).await;
            let push_err = driver.push(&full[6..]).unwrap_err();
            assert!(push_err.to_string().contains("timed out"));
            let next_err = driver.try_next_frame().unwrap_err();
            assert!(next_err.to_string().contains("timed out"));
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 3b. 进程入站预算不足时 push 立即拒绝并在释放后预算精确归零。
        {
            let tight_budget = BufferBudget::new(8);
            let full = encode_custom_tcp_frame_v1_client(10_001, None, b"over-budget", false);
            let mut driver = IncrementalTcpBufferDriver::new(
                CustomTcpFrameV1Framer::new(128),
                &full[..6],
                tight_budget.clone(),
                128,
                Duration::from_secs(1),
            )
            .unwrap();
            assert_eq!(tight_budget.snapshot().used_bytes, 6);
            let err = driver.push(&full[6..]).unwrap_err();
            assert!(err.to_string().contains("budget"));
            assert_eq!(tight_budget.snapshot().used_bytes, 6);
            drop(driver);
            assert_eq!(tight_budget.snapshot().used_bytes, 0);
        }

        // 4. 逐字节分片 + 单次推入粘连多帧 + 正常 EOF。
        {
            let f1 = encode_custom_tcp_frame_v1_client(10_001, Some(1), b"frag", false);
            let f2 = encode_custom_tcp_frame_v1_client(10_002, None, b"sticky-1", false);
            let f3 = encode_custom_tcp_frame_v1_client(10_003, Some(2), b"sticky-2", false);
            let mut driver = IncrementalTcpBufferDriver::new(
                CustomTcpFrameV1Framer::new(256),
                &[],
                budget.clone(),
                256,
                Duration::from_secs(1),
            )
            .unwrap();
            for &b in &f1[..f1.len() - 1] {
                driver.push(&[b]).unwrap();
                assert!(driver.try_next_frame().unwrap().is_none());
            }
            driver.push(&f1[f1.len() - 1..]).unwrap();
            assert_eq!(
                driver.try_next_frame().unwrap().unwrap().as_ref(),
                f1.as_slice()
            );
            assert_eq!(budget.snapshot().used_bytes, 0);

            let mut sticky = Vec::new();
            sticky.extend_from_slice(&f2);
            sticky.extend_from_slice(&f3);
            driver.push(&sticky).unwrap();
            assert_eq!(
                driver.try_next_frame().unwrap().unwrap().as_ref(),
                f2.as_slice()
            );
            assert_eq!(
                driver.try_next_frame().unwrap().unwrap().as_ref(),
                f3.as_slice()
            );
            assert!(driver.try_next_frame().unwrap().is_none());
            driver.finish_eof().unwrap();
        }
        assert_eq!(budget.snapshot().used_bytes, 0);

        // 5. 残缺半包遇 EOF 必须报错并归零预算。
        {
            let f1 = encode_custom_tcp_frame_v1_client(10_001, None, b"eof-cut", false);
            let driver = IncrementalTcpBufferDriver::new(
                CustomTcpFrameV1Framer::new(128),
                &f1[..f1.len() - 3],
                budget.clone(),
                128,
                Duration::from_secs(1),
            )
            .unwrap();
            assert!(driver.finish_eof().unwrap_err().to_string().contains("EOF"));
        }
        assert_eq!(budget.snapshot().used_bytes, 0);
    }
}
