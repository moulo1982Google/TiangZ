//! 加载部署 JSON，并在任何监听器或 V8 启动前校验运行时不变量。 / Loads deployment JSON and enforces runtime invariants before any listener or V8 starts.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
pub use tiangz_transport::external_wire_codec::ExternalWireCodecConfig;
use tiangz_transport::external_wire_codec::{
    ExternalEndpointAudience, ExternalTransportKind, ResolvedExternalWireCodec,
    resolve_external_wire_codec,
};

const MAX_URING_READ_BUFFER_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeConfig {
    pub process: ProcessConfig,
    pub scenes: Vec<SceneConfig>,
    #[serde(default)]
    pub known_scenes: Vec<SceneConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessConfig {
    pub name: String,
    /// 部署环境；缺省 development。宿主只校验并投影给业务，由业务选择环境相关逻辑。 / Deployment environment (default development); the host validates and projects it, business code decides what it means.
    #[serde(default)]
    pub environment: ProcessEnvironment,
    /// 配置文件是否显式写了 environment；由 load_runtime_config 填写，只供宿主判断（如崩溃自测防误设）。 / Whether the config file states environment explicitly; set by load_runtime_config for host-only checks such as the crash self-test guard.
    #[serde(skip)]
    pub environment_declared: bool,
    #[serde(default)]
    pub identity: ProcessIdentityConfig,
    #[serde(default)]
    pub logging: ProcessLoggingConfig,
    #[serde(default)]
    pub network: ProcessNetworkConfig,
    #[serde(default)]
    pub game: ProcessGameConfig,
    #[serde(default)]
    pub scheduling: ProcessSchedulingConfig,
    #[serde(default)]
    pub lifecycle: ProcessLifecycleConfig,
    #[serde(default)]
    pub persistence: ProcessPersistenceConfig,
    /// 仅供宿主使用的发现配置；来源路径永不投影到业务V8。 / Host-only discovery settings; source paths are never projected into business V8 code.
    #[serde(default, skip_serializing)]
    pub data_packs: ProcessDataPackConfig,
    #[serde(default)]
    pub debug: Option<ProcessDebugConfig>,
    #[serde(default)]
    pub observability: Option<ProcessObservabilityConfig>,
    /// 宿主专用的崩溃诊断等配置；目录等部署信息永不投影到业务 V8。 / Host-only diagnostics such as crash reports; directories and other deployment details never reach business V8.
    #[serde(default, skip_serializing)]
    pub diagnostics: ProcessDiagnosticsConfig,
}

/// 崩溃诊断最近日志行数上限；内存按每行至多 4 KiB 估算约 8 MiB。 / Upper bound for recent crash-log lines, roughly 8 MiB at the 4 KiB per-line cap.
pub const MAX_CRASH_RECENT_LOG_LINES: usize = 2_000;
/// 崩溃目录文本报告与退出记录的保留上限。 / Retention ceiling for text crash reports and exit records.
pub const MAX_CRASH_REPORTS: usize = 10_000;
/// 崩溃目录转储文件（.dmp/core）的保留上限。 / Retention ceiling for dump files (.dmp/core) in the crash directory.
pub const MAX_CRASH_DUMPS: usize = 1_000;

/// 宿主诊断配置分组；目前只有崩溃诊断。 / Host diagnostics group; currently only crash diagnostics.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessDiagnosticsConfig {
    #[serde(default)]
    pub crash: CrashDiagnosticsConfig,
}

/// 崩溃诊断开关与保留上限；默认关闭，旧配置行为不变。
///
/// 环境变量 `TIANGZ_CRASH_DIAGNOSTICS=on|off` 优先于 `enabled`。
///
/// Crash-diagnostics switch and retention limits; disabled by default so existing configs keep their behavior.
///
/// The `TIANGZ_CRASH_DIAGNOSTICS=on|off` environment variable takes precedence over `enabled`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CrashDiagnosticsConfig {
    #[serde(default)]
    pub enabled: bool,
    /// 省略时为日志目录同级的 `crash`；相对路径以工程根目录为基准。 / Defaults to a `crash` sibling of the log directory; relative paths resolve against the project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    #[serde(default = "default_crash_recent_log_lines")]
    pub recent_log_lines: usize,
    /// 仅 Windows 生效：未处理异常时写 MiniDump。 / Windows only: writes a MiniDump on unhandled exceptions.
    #[serde(default)]
    pub mini_dump: bool,
    /// 仅 Linux/Unix 生效：启动时把 RLIMIT_CORE 提到上限。 / Linux/Unix only: raises RLIMIT_CORE at startup.
    #[serde(default)]
    pub core_dump: bool,
    #[serde(default = "default_crash_max_reports")]
    pub max_reports: usize,
    #[serde(default = "default_crash_max_dumps")]
    pub max_dumps: usize,
}

impl Default for CrashDiagnosticsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            directory: None,
            recent_log_lines: default_crash_recent_log_lines(),
            mini_dump: false,
            core_dump: false,
            max_reports: default_crash_max_reports(),
            max_dumps: default_crash_max_dumps(),
        }
    }
}

/// 与部署工具的环境取值一致；未知取值在解析阶段拒绝。 / Matches deployment tooling values; unknown values are rejected at parse time.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessEnvironment {
    #[default]
    Development,
    Test,
    Staging,
    Production,
}

impl ProcessEnvironment {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Test => "test",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessDataPackConfig {
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default = "default_data_pack_max_pack_bytes")]
    pub max_pack_bytes: u64,
    #[serde(default = "default_data_pack_max_total_bytes")]
    pub max_total_bytes: u64,
}

impl Default for ProcessDataPackConfig {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            max_pack_bytes: default_data_pack_max_pack_bytes(),
            max_total_bytes: default_data_pack_max_total_bytes(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessPersistenceConfig {
    /// 省略时当前Process使用业务提供的非DBProxy Repository。
    /// When omitted, this Process uses the non-DBProxy Repository selected by business code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_proxy: Option<ProcessDbProxyConfig>,
    /// 消费组连接仅在Rust内可见。 / Consumer connection settings stay in Rust.
    #[serde(default, skip_serializing)]
    pub event_stream: Option<ProcessEventStreamConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessEventStreamConfig {
    pub redis_url_env: String,
    pub stream: String,
    pub group: String,
    pub consumer: String,
    pub claim_idle_ms: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessDbProxyConfig {
    pub endpoint: String,
    /// 首地址不可用时按顺序尝试这些地址；空数组保持单Endpoint兼容行为。
    /// Ordered failover addresses; an empty list preserves single-endpoint compatibility.
    #[serde(default, alias = "endpoints")]
    pub failover_endpoints: Vec<String>,
    /// 配置只保存环境变量名，令牌本身不得进入JSON、V8或日志。
    /// Only the environment-variable name is configured; the token never enters JSON, V8, or logs.
    #[serde(default = "default_dbproxy_auth_token_env")]
    pub auth_token_env: String,
    #[serde(default = "default_dbproxy_client_pool_size")]
    pub client_pool_size: usize,
    /// 排队写（EnqueueSnapshot）专用连接数；0表示与其他请求共用 clientPoolSize 连接。
    /// Connections dedicated to queued writes (EnqueueSnapshot); 0 shares the clientPoolSize connections.
    #[serde(default)]
    pub queued_client_pool_size: usize,
    /// 每条连接同时在途的请求上限，超出时在本进程排队。
    /// In-flight requests per connection; excess requests queue in this process.
    #[serde(default = "default_dbproxy_max_in_flight_per_connection")]
    pub max_in_flight_per_connection: usize,
    #[serde(default = "default_dbproxy_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_dbproxy_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_dbproxy_max_frame_bytes")]
    pub max_frame_bytes: usize,
}

impl ProcessDbProxyConfig {
    /// 返回去重后的候选地址，首地址始终保持优先。
    /// Returns deduplicated candidates while keeping the primary endpoint first.
    pub fn endpoint_candidates(&self) -> Vec<String> {
        let mut candidates = Vec::with_capacity(1 + self.failover_endpoints.len());
        for endpoint in std::iter::once(&self.endpoint).chain(self.failover_endpoints.iter()) {
            if !candidates.iter().any(|item| item == endpoint) {
                candidates.push(endpoint.clone());
            }
        }
        candidates
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessIdentityConfig {
    #[serde(default = "default_origin_server_id")]
    pub origin_server_id: u16,
    #[serde(default)]
    pub worker_id: u8,
    /// DBProxy号段需显式切换，不自动迁移旧生成器。 / DBProxy ranges require explicit opt-in rather than silently migrating legacy generators.
    #[serde(default)]
    pub allocation: GlobalIdAllocation,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum GlobalIdAllocation {
    #[default]
    LocalDevelopment,
    Dbproxy,
}

impl Default for ProcessIdentityConfig {
    fn default() -> Self {
        Self {
            origin_server_id: default_origin_server_id(),
            worker_id: 0,
            allocation: GlobalIdAllocation::LocalDevelopment,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessLoggingConfig {
    #[serde(default)]
    pub level: ProcessLogLevel,
    #[serde(default)]
    pub format: ProcessLogFormat,
    #[serde(default = "default_true")]
    pub console: bool,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default)]
    pub file: Option<ProcessLogFileConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessLifecycleConfig {
    #[serde(default = "default_stop_timeout_ms")]
    pub stop_timeout_ms: u64,
    #[serde(default = "default_hotfix_reload_timeout_ms")]
    pub hotfix_reload_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<ProcessRestartConfig>,
    /// 省略时不开放正式Hotfix操作入口；令牌只从指定环境变量读取。
    /// Omitting this keeps the formal Hotfix operations endpoint disabled; the token is read only from the named environment variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotfix_operations: Option<HotfixOperationsConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HotfixOperationsConfig {
    #[serde(default = "default_hotfix_operations_token_env")]
    pub auth_token_env: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessRestartConfig {
    /// 省略为 bounded（与 0.7.1 相同）；persistent 永不因该进程停止整组。 / Defaults to bounded; persistent never stops the group for this child.
    #[serde(default)]
    pub policy: ProcessRestartPolicy,
    #[serde(default = "default_restart_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "default_restart_window_ms")]
    pub window_ms: u64,
    #[serde(default = "default_restart_backoff_ms")]
    pub backoff_ms: u64,
    /// persistent：第 n 次连续崩溃用第 n 项退避，超出后一直用最后一项。 / Persistent backoff per consecutive failure; the last entry repeats.
    #[serde(default = "default_restart_backoff_schedule_ms")]
    pub backoff_schedule_ms: Vec<u64>,
    /// persistent：重启后连续运行这么久，连续崩溃计数清零。 / Persistent: running this long resets the consecutive-failure count.
    #[serde(default = "default_restart_stable_after_ms")]
    pub stable_after_ms: u64,
}

/// 子进程意外退出后的重启策略。 / Restart policy after an unexpected child exit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProcessRestartPolicy {
    /// 时间窗内有限次数、固定退避；预算耗尽后整组失败收束。 / Limited attempts per window; the group stops when exhausted.
    #[default]
    Bounded,
    /// 按退避表一直重试，只隔离该进程。 / Retries forever with escalating backoff, isolating the child.
    Persistent,
}

impl Default for ProcessLifecycleConfig {
    fn default() -> Self {
        Self {
            stop_timeout_ms: default_stop_timeout_ms(),
            hotfix_reload_timeout_ms: default_hotfix_reload_timeout_ms(),
            restart: None,
            hotfix_operations: None,
        }
    }
}

impl Default for ProcessLoggingConfig {
    fn default() -> Self {
        Self {
            level: ProcessLogLevel::default(),
            format: ProcessLogFormat::default(),
            console: true,
            filter: None,
            file: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessLogLevel {
    Trace,
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

impl ProcessLogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessLogFormat {
    #[default]
    Pretty,
    Json,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessLogFileConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_log_directory")]
    pub directory: String,
    #[serde(default)]
    pub rotation: ProcessLogRotation,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessLogRotation {
    Hourly,
    #[default]
    Daily,
    Never,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum IoBackendKind {
    #[default]
    Epoll,
    IoUring,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessNetworkConfig {
    /// 全部业务监听端口共享的入站连接名额，包含未完成握手。 / Accepted connection slots shared by all business listeners, including pending handshakes.
    #[serde(default = "default_max_accepted_connections")]
    pub max_accepted_connections: usize,
    /// 全部流式监听端口共享的未完成握手名额。 / Pending stream handshake slots shared by all listeners.
    #[serde(default = "default_max_pending_handshakes")]
    pub max_pending_handshakes: usize,
    /// 全部 ConnectionWriter payload 与主动 Inner Host 整包共享预算。 / Shared byte budget for ConnectionWriter payloads and active Inner host packets.
    #[serde(default = "default_max_outbound_buffered_bytes")]
    pub max_outbound_buffered_bytes: usize,
    /// 已解码 Process 入站帧的共享逻辑字节额度，不含解码器或 V8 副本。 / Shared logical byte limit for decoded Process ingress frames, excluding decoders and V8 copies.
    #[serde(default = "default_max_ingress_buffered_bytes")]
    pub max_ingress_buffered_bytes: usize,
    /// KCP C 缓存与输出引用的进程共享保守字节额度。 / Shared conservative byte budget for KCP C caches and output references.
    #[serde(default = "default_max_kcp_buffered_bytes")]
    pub max_kcp_buffered_bytes: usize,
    /// 出站批次从准入到写出完成的总期限，包含排队。 / Total outbound batch budget from admission through writing, including queue wait.
    #[serde(default = "default_connection_write_timeout_ms")]
    pub write_timeout_ms: u64,
    #[serde(default, alias = "backend")]
    pub io_backend: IoBackendKind,
    #[serde(default = "default_uring_entries")]
    pub uring_entries: u32,
    #[serde(default = "default_uring_read_buffer_bytes")]
    pub uring_read_buffer_bytes: usize,
}

impl Default for ProcessNetworkConfig {
    fn default() -> Self {
        Self {
            io_backend: IoBackendKind::default(),
            max_accepted_connections: default_max_accepted_connections(),
            max_pending_handshakes: default_max_pending_handshakes(),
            max_outbound_buffered_bytes: default_max_outbound_buffered_bytes(),
            max_ingress_buffered_bytes: default_max_ingress_buffered_bytes(),
            max_kcp_buffered_bytes: default_max_kcp_buffered_bytes(),
            write_timeout_ms: default_connection_write_timeout_ms(),
            uring_entries: default_uring_entries(),
            uring_read_buffer_bytes: default_uring_read_buffer_bytes(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessGameConfig {
    #[serde(default = "default_fixed_update_ms")]
    pub fixed_update_ms: u64,
    #[serde(default = "default_max_catch_up_steps")]
    pub max_catch_up_steps: usize,
}

impl Default for ProcessGameConfig {
    fn default() -> Self {
        Self {
            fixed_update_ms: default_fixed_update_ms(),
            max_catch_up_steps: default_max_catch_up_steps(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessSchedulingMode {
    LowLatency,
    Throughput,
    #[default]
    Adaptive,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessSchedulingConfig {
    #[serde(default)]
    pub mode: ProcessSchedulingMode,
    pub idle_tick_ms: Option<u64>,
    pub max_events_per_update: Option<usize>,
    pub coalesce_micros: Option<u64>,
    pub event_queue_capacity: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessObservabilityConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<LatencyObservabilityConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthObservabilityConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_data: Option<NativeDataObservabilityConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracing: Option<TracingObservabilityConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TracingObservabilityConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_trace_sample_rate")]
    pub sample_rate: u32,
    #[serde(default = "default_trace_otlp_endpoint")]
    pub otlp_endpoint: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeDataObservabilityConfig {
    #[serde(default)]
    pub debug_scalar_access: bool,
    #[serde(default = "default_native_scalar_access_warn_threshold")]
    pub scalar_access_warn_threshold: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HealthObservabilityConfig {
    #[serde(default = "default_health_ip")]
    pub ip: String,
    pub port: u16,
    #[serde(default = "default_health_stale_after_ms")]
    pub stale_after_ms: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LatencyObservabilityConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_latency_sample_rate")]
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartMachineConfig {
    pub machines: Vec<MachineConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MachineConfig {
    pub name: Option<String>,
    pub inner_ip: String,
    pub processes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneConfig {
    pub name: String,
    pub scene_type: String,
    /// 服务间路由地址；旧配置中的 `ip` 会兼容映射到这里。
    /// Internal service route address; legacy `ip` is accepted as an alias.
    #[serde(alias = "ip")]
    pub inner_ip: String,
    /// 本地监听地址；省略时沿用 innerIp。
    /// Local listener address; defaults to innerIp when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_ip: Option<String>,
    /// 客户端连接地址；仅 LoginMgr/Login/Gate 等外网入口使用。
    /// Client-facing address; used by outer LoginMgr/Login/Gate endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_ip: Option<String>,
    /// 客户端连接端口；省略时沿用 port。
    /// Client-facing port; defaults to port when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_port: Option<u16>,
    pub port: u16,
    #[serde(default, alias = "transport")]
    pub protocol: EndpointProtocol,
    #[serde(default)]
    pub audience: EndpointAudience,
    /// 兼容旧地图部署字段；保留缺失信息，让模块检查显式双写冲突。
    /// Legacy map deployment field; preserve absence for module-owned conflict checks.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub static_map_ids: Option<Vec<u32>>,
    /// 兼容旧动态地图开关；缺失与显式 false 不可混为同一配置来源。
    /// Legacy dynamic-map switch; absence and explicit false have distinct configuration origins.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub accept_dynamic_maps: Option<bool>,
    /// 可选的独立 HTTP 端口，请求进入本 Scene 的 HTTP Handler；不影响 `port` 上的游戏连接与内部通信。
    /// Optional separate HTTP port whose requests enter this Scene's HTTP handlers; the game and
    /// inner traffic on `port` are unaffected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<SceneHttpConfig>,
    /// 可选的端点级外部线协议编解码器冷配置；省略时默认 `tiangz-v1` v1 既有字节路径。
    /// Optional endpoint-level external wire codec cold config; defaults to legacy `tiangz-v1` v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_wire_codec: Option<ExternalWireCodecConfig>,
}

/// 缺失字段用默认 None，显式 null 仍按原字段类型拒绝。
/// Missing fields default to None while explicit null remains invalid for the original type.
fn deserialize_present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// Scene 的 HTTP 入口配置。面向工具与运维接口，不承载游戏帧协议。
/// HTTP ingress settings of a Scene. Intended for tools and operations, not the game frame protocol.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneHttpConfig {
    pub port: u16,
    /// 监听地址；省略时沿用 Scene 的 bindIp/innerIp。 / Listener address; defaults to the Scene bind address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_ip: Option<String>,
    #[serde(default = "default_http_max_body_bytes")]
    pub max_body_bytes: usize,
    #[serde(default = "default_http_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_http_max_in_flight")]
    pub max_in_flight: usize,
    /// 同时存活的连接上限（含 keep-alive 空闲与半包连接）；超出的新连接立即关闭。
    /// 省略时取 1024 与 `maxInFlight` 中较大者。
    /// Live connection limit including idle keep-alive and incomplete ones; new connections beyond it
    /// are closed at once. Defaults to the larger of 1024 and `maxInFlight`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<usize>,
    /// 设置后每个请求必须携带 `Authorization: Bearer <令牌>`；令牌只在 Rust 读取，不进入 V8。
    /// When set, every request must carry `Authorization: Bearer <token>`; the token is read in Rust
    /// only and never enters V8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token_env: Option<String>,
    /// 允许跨域访问的来源；`"*"` 表示任意来源。为空时不输出跨域头。
    /// Origins allowed for cross-origin access; `"*"` allows any. Empty emits no CORS headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cors_allow_origins: Vec<String>,
}

impl SceneHttpConfig {
    /// 返回实际监听地址。 / Returns the effective listener address.
    pub fn bind_ip<'a>(&'a self, scene: &'a SceneConfig) -> &'a str {
        self.bind_ip.as_deref().unwrap_or_else(|| scene.bind_ip())
    }

    /// 返回实际连接上限。 / Returns the effective connection limit.
    pub fn max_connections(&self) -> usize {
        self.max_connections
            .unwrap_or(DEFAULT_HTTP_MAX_CONNECTIONS.max(self.max_in_flight))
    }
}

pub const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_HTTP_IN_FLIGHT: usize = 4096;
pub const DEFAULT_HTTP_MAX_CONNECTIONS: usize = 1024;
pub const MAX_HTTP_CONNECTIONS: usize = 16384;

impl SceneConfig {
    /// 返回实际监听地址；0.0.0.0 只允许出现在这里，不能作为路由地址返回。
    /// Returns the local bind address; 0.0.0.0 is valid here only, never as a route.
    pub fn bind_ip(&self) -> &str {
        self.bind_ip.as_deref().unwrap_or(&self.inner_ip)
    }

    /// 校验并解析本 Scene 端点的外部线协议编解码器冷配置。
    /// Validates and resolves this Scene endpoint's external wire codec cold configuration.
    pub fn resolved_external_wire_codec(&self) -> Result<ResolvedExternalWireCodec> {
        resolve_external_wire_codec(
            self.external_wire_codec.as_ref(),
            self.protocol.into(),
            self.audience.into(),
        )
        .with_context(|| format!("scene {} has invalid externalWireCodec", self.name))
    }
}

impl From<EndpointProtocol> for ExternalTransportKind {
    fn from(protocol: EndpointProtocol) -> Self {
        match protocol {
            EndpointProtocol::Auto => Self::Auto,
            EndpointProtocol::Tcp => Self::Tcp,
            EndpointProtocol::WebSocket => Self::WebSocket,
            EndpointProtocol::Kcp => Self::Kcp,
        }
    }
}

impl From<EndpointAudience> for ExternalEndpointAudience {
    fn from(audience: EndpointAudience) -> Self {
        match audience {
            EndpointAudience::Mixed => Self::Mixed,
            EndpointAudience::Inner => Self::Inner,
            EndpointAudience::Outer => Self::Outer,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KnownSceneFile {
    known_scenes: Vec<SceneConfig>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum EndpointAudience {
    #[default]
    Mixed,
    Inner,
    Outer,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum EndpointProtocol {
    #[default]
    Auto,
    #[serde(alias = "raw")]
    Tcp,
    #[serde(rename = "websocket")]
    WebSocket,
    Kcp,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessDebugConfig {
    #[serde(default = "default_inspector_ip")]
    pub inspector_ip: String,
    pub inspector_port: u16,
    #[serde(default)]
    pub break_on_start: bool,
    #[serde(default)]
    pub allow_remote: bool,
}

fn default_http_max_body_bytes() -> usize {
    64 * 1024
}

fn default_http_request_timeout_ms() -> u64 {
    10_000
}

fn default_http_max_in_flight() -> usize {
    256
}

fn default_inspector_ip() -> String {
    "127.0.0.1".to_string()
}

fn default_origin_server_id() -> u16 {
    1
}

fn default_health_ip() -> String {
    "127.0.0.1".to_string()
}

fn default_health_stale_after_ms() -> u64 {
    15_000
}

fn default_native_scalar_access_warn_threshold() -> u32 {
    10_000
}

fn default_true() -> bool {
    true
}

fn default_log_directory() -> String {
    "logs".to_string()
}

fn default_latency_sample_rate() -> u32 {
    1
}

fn default_trace_sample_rate() -> u32 {
    100
}

fn default_trace_otlp_endpoint() -> String {
    "http://127.0.0.1:4318/v1/traces".to_string()
}

fn default_uring_entries() -> u32 {
    1024
}

fn default_uring_read_buffer_bytes() -> usize {
    64 * 1024
}

fn default_fixed_update_ms() -> u64 {
    // 默认 20Hz 游戏逻辑帧；网络事件仍会即时唤醒 Runtime Pump。
    50
}

fn default_stop_timeout_ms() -> u64 {
    10_000
}

/// 使用独立的慢写默认值，不能因未来停机配置调整而隐式改变。 / Keeps the slow-write default independent from future shutdown-default changes.
fn default_connection_write_timeout_ms() -> u64 {
    10_000
}

/// 保留既有 KCP 端点的最大会话数量级，新增 Process 共享上限。 / Preserves the existing KCP session scale with a new shared process limit.
fn default_max_accepted_connections() -> usize {
    65_536
}

/// 慢握手具有独立额度，避免先占满所有已接受连接。 / Gives slow handshakes a separate bound before they exhaust accepted connections.
fn default_max_pending_handshakes() -> usize {
    1_024
}

/// 默认共享出站预算为 64 MiB，不替代每连接限制。 / Defaults the shared outbound budget to 64 MiB alongside per-connection limits.
fn default_max_outbound_buffered_bytes() -> usize {
    64 * 1024 * 1024
}

fn default_max_ingress_buffered_bytes() -> usize {
    64 * 1024 * 1024
}

fn default_max_kcp_buffered_bytes() -> usize {
    64 * 1024 * 1024
}

fn default_hotfix_reload_timeout_ms() -> u64 {
    3_000
}

fn default_hotfix_operations_token_env() -> String {
    "TIANGZ_HOTFIX_ADMIN_TOKEN".to_string()
}

fn default_restart_max_attempts() -> u32 {
    3
}

fn default_restart_window_ms() -> u64 {
    60_000
}

fn default_restart_backoff_ms() -> u64 {
    1_000
}

fn default_restart_backoff_schedule_ms() -> Vec<u64> {
    vec![1_000, 5_000, 30_000, 120_000]
}

fn default_restart_stable_after_ms() -> u64 {
    600_000
}

fn default_dbproxy_auth_token_env() -> String {
    "TIANGZ_DBPROXY_AUTH_TOKEN".to_string()
}

fn default_dbproxy_client_pool_size() -> usize {
    4
}

fn default_dbproxy_max_in_flight_per_connection() -> usize {
    tiangz_dbproxy_client::DEFAULT_MAX_IN_FLIGHT
}

fn default_dbproxy_connect_timeout_ms() -> u64 {
    5_000
}

fn default_dbproxy_request_timeout_ms() -> u64 {
    5_000
}

fn default_dbproxy_max_frame_bytes() -> usize {
    8 * 1024 * 1024
}

fn default_data_pack_max_pack_bytes() -> u64 {
    16 * 1024 * 1024
}

fn default_data_pack_max_total_bytes() -> u64 {
    256 * 1024 * 1024
}

fn default_max_catch_up_steps() -> usize {
    2
}

fn default_crash_recent_log_lines() -> usize {
    200
}

fn default_crash_max_reports() -> usize {
    50
}

fn default_crash_max_dumps() -> usize {
    5
}

/// 校验崩溃诊断字段；即使未启用也校验，避免应急打开时才发现配置错误。 / Validates crash diagnostics even when disabled so an emergency enable never reveals a bad config.
fn validate_crash_diagnostics(crash: &CrashDiagnosticsConfig) -> Result<()> {
    if crash
        .directory
        .as_ref()
        .is_some_and(|directory| directory.trim().is_empty() || directory.trim() != directory)
    {
        bail!(
            "process diagnostics.crash.directory must not be empty or have leading/trailing whitespace"
        );
    }
    if crash.recent_log_lines > MAX_CRASH_RECENT_LOG_LINES {
        bail!(
            "process diagnostics.crash.recentLogLines must be between 0 and {MAX_CRASH_RECENT_LOG_LINES}"
        );
    }
    if !(1..=MAX_CRASH_REPORTS).contains(&crash.max_reports) {
        bail!("process diagnostics.crash.maxReports must be between 1 and {MAX_CRASH_REPORTS}");
    }
    if !(1..=MAX_CRASH_DUMPS).contains(&crash.max_dumps) {
        bail!("process diagnostics.crash.maxDumps must be between 1 and {MAX_CRASH_DUMPS}");
    }
    Ok(())
}

/// 根据项目根目录解析 CLI 路径，并将目录展开为 `StartMachine.json`。
///
/// 本函数不执行 I/O，不能用它证明目标存在；加载与校验保持分离，
/// 以便诊断信息保留原始启动路径。
///
/// Resolves a CLI path against the project root and expands directories to `StartMachine.json`.
///
/// This function performs no I/O and must not be used as proof that the target
/// exists; loading and validation remain separate so diagnostics retain the
/// original startup path.
pub fn resolve_startup_path(root: &Path, startup_path: String) -> PathBuf {
    let path = PathBuf::from(startup_path);
    let resolved = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };

    if resolved.is_dir() {
        return resolved.join("StartMachine.json");
    }
    resolved
}

/// 判断解析后的启动路径是否选择 Watcher 模式。 / Returns whether a resolved startup path selects Watcher mode.
pub fn is_start_machine_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("StartMachine.json"))
}

/// 加载一份进程配置、应用默认值并完成校验。
///
/// 返回结果保证已填充 `known_scenes`。调用方不应直接反序列化
/// `RuntimeConfig`，否则会绕过端点唯一性和生命周期超时边界等部署不变量。
///
/// Loads, applies defaults, and validates one process configuration.
///
/// The returned `known_scenes` is guaranteed to be populated. Callers should
/// not deserialize `RuntimeConfig` directly because that bypasses deployment
/// invariants such as unique endpoints and lifecycle timeout bounds.
pub fn load_runtime_config(resolved_config: &Path) -> Result<RuntimeConfig> {
    let config_text = std::fs::read_to_string(resolved_config)
        .with_context(|| format!("failed to read {}", resolved_config.display()))?;
    let raw_config: serde_json::Value = serde_json::from_str(&config_text)
        .with_context(|| format!("failed to parse {}", resolved_config.display()))?;
    reject_unknown_object_fields(
        &raw_config,
        &["process", "scenes", "knownScenes", "knownSceneFiles"],
        "process config root",
    )?;
    let mut config: RuntimeConfig = serde_json::from_value(raw_config.clone())
        .with_context(|| format!("failed to parse {}", resolved_config.display()))?;
    let known_scene_files = parse_known_scene_files(&raw_config, resolved_config)?;
    config.process.environment_declared = raw_config
        .get("process")
        .and_then(|process| process.get("environment"))
        .is_some();

    if config.scenes.is_empty() {
        bail!("process must start at least one scene");
    }
    let inline_known_scenes = std::mem::take(&mut config.known_scenes);
    let mut merged_known_scenes = config.scenes.clone();
    for known_scene_file in known_scene_files {
        let file_text = std::fs::read_to_string(&known_scene_file)
            .with_context(|| format!("failed to read {}", known_scene_file.display()))?;
        let shared: KnownSceneFile = serde_json::from_str(&file_text)
            .with_context(|| format!("failed to parse {}", known_scene_file.display()))?;
        merge_known_scenes(
            &mut merged_known_scenes,
            shared.known_scenes,
            &known_scene_file.display().to_string(),
        )?;
    }
    merge_known_scenes(
        &mut merged_known_scenes,
        inline_known_scenes,
        &resolved_config.display().to_string(),
    )?;
    config.known_scenes = merged_known_scenes;
    validate_runtime_config(&config)?;
    Ok(config)
}

fn reject_unknown_object_fields(
    value: &serde_json::Value,
    allowed: &[&str],
    context: &str,
) -> Result<()> {
    let object = value
        .as_object()
        .with_context(|| format!("{context} must be a JSON object"))?;
    let mut unknown = object
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    unknown.sort();
    if !unknown.is_empty() {
        bail!(
            "{context} contains unknown field(s): {}",
            unknown.join(", ")
        );
    }
    Ok(())
}

fn parse_known_scene_files(
    raw_config: &serde_json::Value,
    resolved_config: &Path,
) -> Result<Vec<PathBuf>> {
    let Some(value) = raw_config.get("knownSceneFiles") else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .context("knownSceneFiles must be an array of paths")?;
    let base = resolved_config.parent().unwrap_or_else(|| Path::new("."));
    entries
        .iter()
        .map(|entry| {
            let path = entry
                .as_str()
                .context("knownSceneFiles entries must be strings")?;
            if path.trim().is_empty() {
                bail!("knownSceneFiles entries must not be empty");
            }
            let path = PathBuf::from(path);
            Ok(if path.is_absolute() {
                path
            } else {
                base.join(path)
            })
        })
        .collect()
}

fn merge_known_scenes(
    merged: &mut Vec<SceneConfig>,
    additions: Vec<SceneConfig>,
    source: &str,
) -> Result<()> {
    for addition in additions {
        if let Some(existing_index) = merged.iter().position(|scene| scene.name == addition.name) {
            let existing = &mut merged[existing_index];
            if same_scene_route(existing, &addition) {
                merge_scene_client_endpoint(existing, &addition, source)?;
                continue;
            }
            bail!(
                "known scene {} from {} conflicts with an existing route",
                addition.name,
                source
            );
        }
        if let Some(existing) = merged
            .iter()
            .find(|scene| scene.inner_ip == addition.inner_ip && scene.port == addition.port)
        {
            bail!(
                "known scene {} from {} reuses endpoint {}:{} owned by {}",
                addition.name,
                source,
                addition.inner_ip,
                addition.port,
                existing.name
            );
        }
        merged.push(addition);
    }
    Ok(())
}

fn same_scene_route(left: &SceneConfig, right: &SceneConfig) -> bool {
    left.name == right.name
        && left.scene_type == right.scene_type
        && left.inner_ip == right.inner_ip
        && left.port == right.port
        && left.protocol == right.protocol
        && left.audience == right.audience
}

fn merge_scene_client_endpoint(
    existing: &mut SceneConfig,
    addition: &SceneConfig,
    source: &str,
) -> Result<()> {
    if let (Some(left), Some(right)) = (&existing.outer_ip, &addition.outer_ip)
        && left != right
    {
        bail!(
            "known scene {} from {} conflicts on outerIp: {} vs {}",
            addition.name,
            source,
            left,
            right
        );
    }
    if let (Some(left), Some(right)) = (existing.outer_port, addition.outer_port)
        && left != right
    {
        bail!(
            "known scene {} from {} conflicts on outerPort: {} vs {}",
            addition.name,
            source,
            left,
            right
        );
    }
    if existing.outer_ip.is_none() {
        existing.outer_ip = addition.outer_ip.clone();
    }
    if existing.outer_port.is_none() {
        existing.outer_port = addition.outer_port;
    }
    Ok(())
}

/// 客户端连接主机：IP 字面量，或由字母、数字、连字符标签组成的 DNS 主机名（最长 253，标签 1..=63，
/// 不以连字符开头或结尾，顶级标签不能全为数字）。不接受协议、端口、路径或空白。
/// Client-facing host: an IP literal, or a DNS host name of letter/digit/hyphen labels (at most 253
/// characters, labels 1..=63, no leading or trailing hyphen, non-numeric top-level label). Schemes,
/// ports, paths and whitespace are rejected.
fn is_client_host(value: &str) -> bool {
    if value.parse::<IpAddr>().is_ok() {
        return true;
    }
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = value.split('.').collect();
    let valid_labels = labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    });
    valid_labels
        && labels
            .last()
            .is_some_and(|top| !top.bytes().all(|byte| byte.is_ascii_digit()))
}

fn validate_runtime_config(config: &RuntimeConfig) -> Result<()> {
    if config.process.name.trim().is_empty() {
        bail!("process.name must not be empty");
    }
    if config.process.identity.origin_server_id == 0
        || config.process.identity.origin_server_id > 16_383
    {
        bail!("process identity.originServerId must be between 1 and 16383");
    }
    if config.process.identity.worker_id > 127 {
        bail!("process identity.workerId must be between 0 and 127");
    }
    if config.process.identity.allocation == GlobalIdAllocation::Dbproxy
        && config.process.persistence.db_proxy.is_none()
    {
        bail!("DBProxy global id mode requires process.persistence.dbProxy");
    }
    let log_file_enabled = config
        .process
        .logging
        .file
        .as_ref()
        .is_some_and(|file| file.enabled);
    if !config.process.logging.console && !log_file_enabled {
        bail!("process logging must enable console or file output");
    }
    if config
        .process
        .logging
        .filter
        .as_ref()
        .is_some_and(|filter| filter.trim().is_empty())
    {
        bail!("process logging.filter must not be empty");
    }
    if config
        .process
        .logging
        .file
        .as_ref()
        .is_some_and(|file| file.enabled && file.directory.trim().is_empty())
    {
        bail!("process logging.file.directory must not be empty");
    }
    validate_crash_diagnostics(&config.process.diagnostics.crash)?;
    if config.process.game.fixed_update_ms == 0 {
        bail!("process game.fixedUpdateMs must be greater than 0");
    }
    if config.process.game.fixed_update_ms > 10_000 {
        bail!("process game.fixedUpdateMs must not exceed 10000");
    }
    if config.process.game.max_catch_up_steps == 0 {
        bail!("process game.maxCatchUpSteps must be greater than 0");
    }
    if config.process.game.max_catch_up_steps > 100 {
        bail!("process game.maxCatchUpSteps must not exceed 100");
    }
    if !(100..=120_000).contains(&config.process.lifecycle.stop_timeout_ms) {
        bail!("process lifecycle.stopTimeoutMs must be between 100 and 120000");
    }
    if !(100..=120_000).contains(&config.process.lifecycle.hotfix_reload_timeout_ms) {
        bail!("process lifecycle.hotfixReloadTimeoutMs must be between 100 and 120000");
    }
    if config
        .process
        .lifecycle
        .hotfix_operations
        .as_ref()
        .is_some_and(|operations| {
            operations.auth_token_env.trim().is_empty() || operations.auth_token_env.len() > 128
        })
    {
        bail!("process lifecycle.hotfixOperations.authTokenEnv must contain 1..=128 bytes");
    }
    if let Some(restart) = &config.process.lifecycle.restart {
        if !(1..=100).contains(&restart.max_attempts) {
            bail!("process lifecycle.restart.maxAttempts must be between 1 and 100");
        }
        if !(1_000..=3_600_000).contains(&restart.window_ms) {
            bail!("process lifecycle.restart.windowMs must be between 1000 and 3600000");
        }
        if !(1_000..=120_000).contains(&restart.backoff_ms) {
            bail!("process lifecycle.restart.backoffMs must be between 1000 and 120000");
        }
        let schedule = &restart.backoff_schedule_ms;
        if !(1..=10).contains(&schedule.len())
            || schedule
                .iter()
                .any(|delay| !(1_000..=600_000).contains(delay))
            || schedule.windows(2).any(|pair| pair[1] < pair[0])
        {
            bail!(
                "process lifecycle.restart.backoffScheduleMs must have 1..=10 non-decreasing entries between 1000 and 600000"
            );
        }
        if !(10_000..=86_400_000).contains(&restart.stable_after_ms) {
            bail!("process lifecycle.restart.stableAfterMs must be between 10000 and 86400000");
        }
    }
    if !config.process.network.uring_entries.is_power_of_two()
        || !(64..=32_768).contains(&config.process.network.uring_entries)
    {
        bail!("process network.uringEntries must be a power of two between 64 and 32768");
    }
    if !(4 * 1024..=MAX_URING_READ_BUFFER_BYTES)
        .contains(&config.process.network.uring_read_buffer_bytes)
    {
        bail!(
            "process network.uringReadBufferBytes must be between 4096 and {MAX_URING_READ_BUFFER_BYTES}"
        );
    }
    if !(1..=300_000).contains(&config.process.network.write_timeout_ms) {
        bail!("process network.writeTimeoutMs must be between 1 and 300000");
    }
    if !(1..=1_000_000).contains(&config.process.network.max_accepted_connections) {
        bail!("process network.maxAcceptedConnections must be between 1 and 1000000");
    }
    if !(1..=1_000_000).contains(&config.process.network.max_pending_handshakes) {
        bail!("process network.maxPendingHandshakes must be between 1 and 1000000");
    }
    if !(1..=1024 * 1024 * 1024).contains(&config.process.network.max_outbound_buffered_bytes) {
        bail!("process network.maxOutboundBufferedBytes must be between 1 and 1073741824");
    }
    if !(1..=1024 * 1024 * 1024).contains(&config.process.network.max_ingress_buffered_bytes) {
        bail!("process network.maxIngressBufferedBytes must be between 1 and 1073741824");
    }
    if !(1..=1024 * 1024 * 1024).contains(&config.process.network.max_kcp_buffered_bytes) {
        bail!("process network.maxKcpBufferedBytes must be between 1 and 1073741824");
    }
    if config.process.scheduling.idle_tick_ms == Some(0) {
        bail!("process scheduling.idleTickMs must be greater than 0");
    }
    if config.process.scheduling.max_events_per_update == Some(0) {
        bail!("process scheduling.maxEventsPerUpdate must be greater than 0");
    }
    if config
        .process
        .scheduling
        .coalesce_micros
        .is_some_and(|value| value > 10_000)
    {
        bail!("process scheduling.coalesceMicros must not exceed 10000");
    }
    if config
        .process
        .scheduling
        .max_events_per_update
        .is_some_and(|value| value > 4096)
    {
        bail!("process scheduling.maxEventsPerUpdate must not exceed 4096");
    }
    if config
        .process
        .scheduling
        .event_queue_capacity
        .is_some_and(|value| !(64..=65_536).contains(&value))
    {
        bail!("process scheduling.eventQueueCapacity must be between 64 and 65536");
    }
    if config.process.data_packs.sources.len() > 256 {
        bail!("process dataPacks.sources must contain at most 256 entries");
    }
    let mut data_pack_sources = HashSet::new();
    for source in &config.process.data_packs.sources {
        if source.trim().is_empty() || source.len() > 1024 {
            bail!("process dataPacks.sources entries must contain 1..=1024 bytes");
        }
        if !data_pack_sources.insert(source) {
            bail!("process dataPacks.sources contains duplicate entry {source}");
        }
    }
    if !(1024..=256 * 1024 * 1024).contains(&config.process.data_packs.max_pack_bytes) {
        bail!("process dataPacks.maxPackBytes must be between 1024 and 268435456");
    }
    if config.process.data_packs.max_total_bytes < config.process.data_packs.max_pack_bytes
        || config.process.data_packs.max_total_bytes > 1024 * 1024 * 1024
    {
        bail!("process dataPacks.maxTotalBytes must be between maxPackBytes and 1073741824");
    }
    if let Some(stream) = &config.process.persistence.event_stream {
        crate::event_stream::validate(stream)?;
    }
    if let Some(db_proxy) = &config.process.persistence.db_proxy {
        let candidates = std::iter::once(&db_proxy.endpoint)
            .chain(db_proxy.failover_endpoints.iter())
            .collect::<Vec<_>>();
        if candidates.is_empty() || candidates.len() > 8 {
            bail!("process persistence.dbProxy must contain 1..=8 endpoints");
        }
        let mut endpoint_names = HashSet::new();
        for endpoint in candidates {
            if endpoint.trim().is_empty() || endpoint.len() > 512 {
                bail!("process persistence.dbProxy endpoints must contain 1..=512 bytes");
            }
            if !endpoint_names.insert(endpoint) {
                bail!("process persistence.dbProxy contains duplicate endpoint {endpoint}");
            }
        }
        if db_proxy.auth_token_env.trim().is_empty() || db_proxy.auth_token_env.len() > 128 {
            bail!("process persistence.dbProxy.authTokenEnv must contain 1..=128 bytes");
        }
        if !(1..=64).contains(&db_proxy.client_pool_size) {
            bail!("process persistence.dbProxy.clientPoolSize must be between 1 and 64");
        }
        if db_proxy.queued_client_pool_size > 64 {
            bail!("process persistence.dbProxy.queuedClientPoolSize must be between 0 and 64");
        }
        if !(1..=4096).contains(&db_proxy.max_in_flight_per_connection) {
            bail!(
                "process persistence.dbProxy.maxInFlightPerConnection must be between 1 and 4096"
            );
        }
        if !(100..=120_000).contains(&db_proxy.connect_timeout_ms) {
            bail!("process persistence.dbProxy.connectTimeoutMs must be between 100 and 120000");
        }
        if !(100..=120_000).contains(&db_proxy.request_timeout_ms) {
            bail!("process persistence.dbProxy.requestTimeoutMs must be between 100 and 120000");
        }
        if !(1024..=64 * 1024 * 1024).contains(&db_proxy.max_frame_bytes) {
            bail!("process persistence.dbProxy.maxFrameBytes must be between 1024 and 67108864");
        }
    }
    if let Some(latency) = config
        .process
        .observability
        .as_ref()
        .and_then(|observability| observability.latency.as_ref())
        && latency.sample_rate == 0
    {
        bail!("process observability.latency.sampleRate must not be 0");
    }
    if config
        .process
        .observability
        .as_ref()
        .and_then(|observability| observability.native_data.as_ref())
        .is_some_and(|native_data| native_data.scalar_access_warn_threshold == 0)
    {
        bail!("process observability.nativeData.scalarAccessWarnThreshold must be greater than 0");
    }
    if let Some(tracing) = config
        .process
        .observability
        .as_ref()
        .and_then(|observability| observability.tracing.as_ref())
    {
        if !(1..=1_000_000).contains(&tracing.sample_rate) {
            bail!("process observability.tracing.sampleRate must be between 1 and 1000000");
        }
        if tracing.enabled
            && !(tracing.otlp_endpoint.starts_with("http://")
                || tracing.otlp_endpoint.starts_with("https://"))
        {
            bail!("process observability.tracing.otlpEndpoint must use http or https");
        }
    }

    let mut scene_names = HashSet::new();
    let mut scene_endpoints = HashSet::new();
    let mut bind_endpoints = HashSet::new();
    for scene in &config.scenes {
        if scene.name.trim().is_empty() || scene.scene_type.trim().is_empty() {
            bail!("scene name and sceneType must not be empty");
        }
        if scene.port == 0 {
            bail!("scene {} port must not be 0", scene.name);
        }
        scene.inner_ip.parse::<IpAddr>().with_context(|| {
            format!(
                "scene {} has invalid innerIp: {}",
                scene.name, scene.inner_ip
            )
        })?;
        scene.bind_ip().parse::<IpAddr>().with_context(|| {
            format!(
                "scene {} has invalid bindIp: {}",
                scene.name,
                scene.bind_ip()
            )
        })?;
        // outerIp 只是发给客户端的连接地址，进程不监听它；允许 IP 或域名（如 TLS 由 Nginx 终止）。
        // outerIp is only advertised to clients and never bound; an IP or a DNS name (e.g. Nginx TLS) is valid.
        if let Some(outer_ip) = &scene.outer_ip
            && !is_client_host(outer_ip)
        {
            bail!(
                "scene {} has invalid outerIp: {} (expected an IP address or a DNS host name without scheme, port or path)",
                scene.name,
                outer_ip
            );
        }
        if scene.outer_port == Some(0) {
            bail!("scene {} outerPort must not be 0", scene.name);
        }
        if !scene_names.insert(scene.name.clone()) {
            bail!("duplicate scene name {}", scene.name);
        }
        if !scene_endpoints.insert((scene.inner_ip.clone(), scene.port)) {
            bail!("duplicate scene endpoint {}:{}", scene.inner_ip, scene.port);
        }
        if !bind_endpoints.insert((scene.bind_ip().to_string(), scene.port)) {
            bail!(
                "duplicate listener endpoint {}:{}",
                scene.bind_ip(),
                scene.port
            );
        }
        if scene.protocol == EndpointProtocol::Kcp {
            if scene.audience == EndpointAudience::Mixed {
                bail!(
                    "scene {} must set audience=inner or audience=outer when protocol=kcp",
                    scene.name
                );
            }
            if !cfg!(feature = "kcp") {
                bail!(
                    "scene {} selects protocol=kcp; rebuild Runtime with --features kcp",
                    scene.name
                );
            }
            if scene.audience == EndpointAudience::Inner {
                bail!(
                    "scene {} selects inner KCP, which is not available until the authenticated inner handshake is implemented",
                    scene.name
                );
            }
        }
        if scene.protocol == EndpointProtocol::WebSocket
            && scene.audience == EndpointAudience::Inner
        {
            bail!(
                "scene {} cannot use websocket for an inner endpoint",
                scene.name
            );
        }
        if config.process.network.io_backend == IoBackendKind::IoUring
            && scene.protocol != EndpointProtocol::Tcp
        {
            bail!(
                "scene {} must set protocol=tcp when process network.ioBackend=io-uring",
                scene.name
            );
        }
        if let Some(http) = &scene.http {
            validate_scene_http(scene, http)?;
            if !bind_endpoints.insert((http.bind_ip(scene).to_string(), http.port)) {
                bail!(
                    "scene {} http listener {}:{} conflicts with another listener",
                    scene.name,
                    http.bind_ip(scene),
                    http.port
                );
            }
        }
        scene.resolved_external_wire_codec()?;
    }
    let listener_ports: HashSet<u16> = config
        .scenes
        .iter()
        .flat_map(|scene| {
            std::iter::once(scene.port).chain(scene.http.as_ref().map(|http| http.port))
        })
        .collect();

    let health = config
        .process
        .observability
        .as_ref()
        .and_then(|observability| observability.health.as_ref());
    if config.process.lifecycle.hotfix_operations.is_some() && health.is_none() {
        bail!("process lifecycle.hotfixOperations requires process observability.health");
    }
    if let Some(health) = health {
        health.ip.parse::<IpAddr>().with_context(|| {
            format!(
                "process {} has invalid observability.health.ip: {}",
                config.process.name, health.ip
            )
        })?;
        if health.port == 0 {
            bail!("process observability.health.port must not be 0");
        }
        if health.stale_after_ms < 10_000 {
            bail!("process observability.health.staleAfterMs must be at least 10000");
        }
        if listener_ports.contains(&health.port) {
            bail!(
                "process health port {} conflicts with a scene port",
                health.port
            );
        }
    }

    if let Some(debug) = &config.process.debug {
        let inspector_ip = debug.inspector_ip.parse::<IpAddr>().with_context(|| {
            format!(
                "process {} has invalid debug.inspectorIp: {}",
                config.process.name, debug.inspector_ip
            )
        })?;
        if debug.inspector_port == 0 {
            bail!("process debug.inspectorPort must not be 0");
        }
        if !inspector_ip.is_loopback() && !debug.allow_remote {
            bail!(
                "process inspector {} is not loopback; set debug.allowRemote=true explicitly to expose it",
                debug.inspector_ip
            );
        }
        if listener_ports.contains(&debug.inspector_port) {
            bail!(
                "process inspector port {} conflicts with a scene port",
                debug.inspector_port
            );
        }
        if health.is_some_and(|health| health.port == debug.inspector_port) {
            bail!(
                "process health port {} conflicts with inspector port",
                debug.inspector_port
            );
        }
    }
    Ok(())
}

/// 校验 Scene HTTP 入口的上限与令牌变量名；令牌值在端点启动时读取。
/// Validates Scene HTTP limits and the token variable name; the token value is read at endpoint start.
fn validate_scene_http(scene: &SceneConfig, http: &SceneHttpConfig) -> Result<()> {
    if http.port == 0 {
        bail!("scene {} http.port must not be 0", scene.name);
    }
    if http.port == scene.port {
        bail!(
            "scene {} http.port must differ from its scene port",
            scene.name
        );
    }
    http.bind_ip(scene).parse::<IpAddr>().with_context(|| {
        format!(
            "scene {} has invalid http.bindIp: {}",
            scene.name,
            http.bind_ip(scene)
        )
    })?;
    if !(1..=MAX_HTTP_BODY_BYTES).contains(&http.max_body_bytes) {
        bail!(
            "scene {} http.maxBodyBytes must be between 1 and {MAX_HTTP_BODY_BYTES}",
            scene.name
        );
    }
    if !(100..=120_000).contains(&http.request_timeout_ms) {
        bail!(
            "scene {} http.requestTimeoutMs must be between 100 and 120000",
            scene.name
        );
    }
    if !(1..=MAX_HTTP_IN_FLIGHT).contains(&http.max_in_flight) {
        bail!(
            "scene {} http.maxInFlight must be between 1 and {MAX_HTTP_IN_FLIGHT}",
            scene.name
        );
    }
    // 连接少于并发名额时并发上限永远达不到，按配置错误拒绝。
    // Fewer connections than in-flight slots would make maxInFlight unreachable, so reject it.
    if http
        .max_connections
        .is_some_and(|value| !(http.max_in_flight..=MAX_HTTP_CONNECTIONS).contains(&value))
    {
        bail!(
            "scene {} http.maxConnections must be between maxInFlight ({}) and {MAX_HTTP_CONNECTIONS}",
            scene.name,
            http.max_in_flight
        );
    }
    if http
        .auth_token_env
        .as_deref()
        .is_some_and(|name| name.trim().is_empty())
    {
        bail!("scene {} http.authTokenEnv must not be empty", scene.name);
    }
    for origin in &http.cors_allow_origins {
        let valid = origin == "*"
            || ((origin.starts_with("http://") || origin.starts_with("https://"))
                && !origin.ends_with('/')
                && origin.bytes().all(|byte| byte.is_ascii_graphic()));
        if !valid {
            bail!(
                "scene {} http.corsAllowOrigins entry {origin:?} must be \"*\" or scheme://host[:port]",
                scene.name
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_map_projection_preserves_absence_and_explicit_defaults() {
        let base =
            serde_json::json!({"name":"map_1","sceneType":"MapHost","ip":"127.0.0.1","port":7301});
        let omitted: SceneConfig = serde_json::from_value(base.clone()).unwrap();
        let projected = serde_json::to_value(&omitted).unwrap();
        assert!(projected.get("staticMapIds").is_none());
        assert!(projected.get("acceptDynamicMaps").is_none());
        let mut explicit = base.clone();
        explicit["staticMapIds"] = serde_json::json!([]);
        explicit["acceptDynamicMaps"] = serde_json::json!(false);
        let defaults: SceneConfig = serde_json::from_value(explicit).unwrap();
        let projected = serde_json::to_value(defaults).unwrap();
        assert_eq!(projected["staticMapIds"], serde_json::json!([]));
        assert_eq!(projected["acceptDynamicMaps"], false);
        for (field, values) in [
            (
                "staticMapIds",
                vec![
                    serde_json::Value::Null,
                    serde_json::json!([-1]),
                    serde_json::json!([1.5]),
                    serde_json::json!([4294967296_u64]),
                ],
            ),
            (
                "acceptDynamicMaps",
                vec![
                    serde_json::Value::Null,
                    serde_json::json!(0),
                    serde_json::json!("false"),
                ],
            ),
        ] {
            for value in values {
                let mut invalid = base.clone();
                invalid[field] = value;
                assert!(serde_json::from_value::<SceneConfig>(invalid).is_err());
            }
        }
    }

    #[test]
    fn loads_shared_known_scene_files_and_dynamic_map_role() {
        let directory =
            std::env::temp_dir().join(format!("tiangz-known-scenes-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let shared_path = directory.join("cluster.json");
        let process_path = directory.join("dungeon.json");
        std::fs::write(
            &shared_path,
            r#"{"knownScenes":[{"name":"map_manager","sceneType":"MapManager","ip":"127.0.0.1","port":7100}]}"#,
        )
        .unwrap();
        std::fs::write(
            &process_path,
            r#"{
              "process":{"name":"dungeon","identity":{"originServerId":1,"workerId":8}},
              "scenes":[{"name":"dungeon_1","sceneType":"MapHost","ip":"127.0.0.1","port":7310,"acceptDynamicMaps":true}],
              "knownSceneFiles":["cluster.json"]
            }"#,
        )
        .unwrap();

        let config = load_runtime_config(&process_path).unwrap();
        assert_eq!(config.scenes[0].accept_dynamic_maps, Some(true));
        assert_eq!(config.known_scenes.len(), 2);
        assert!(
            config
                .known_scenes
                .iter()
                .any(|scene| scene.name == "map_manager")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn scene(name: &str, port: u16) -> SceneConfig {
        SceneConfig {
            name: name.to_string(),
            scene_type: "Log".to_string(),
            inner_ip: "127.0.0.1".to_string(),
            bind_ip: None,
            outer_ip: None,
            outer_port: None,
            port,
            protocol: EndpointProtocol::Auto,
            audience: EndpointAudience::Mixed,
            static_map_ids: None,
            accept_dynamic_maps: None,
            http: None,
            external_wire_codec: None,
        }
    }

    fn process(inspector_port: Option<u16>) -> ProcessConfig {
        ProcessConfig {
            name: "test".to_string(),
            environment: ProcessEnvironment::default(),
            environment_declared: false,
            identity: ProcessIdentityConfig::default(),
            logging: ProcessLoggingConfig::default(),
            network: ProcessNetworkConfig::default(),
            game: ProcessGameConfig::default(),
            scheduling: ProcessSchedulingConfig::default(),
            lifecycle: ProcessLifecycleConfig::default(),
            persistence: ProcessPersistenceConfig::default(),
            data_packs: ProcessDataPackConfig::default(),
            debug: inspector_port.map(|inspector_port| ProcessDebugConfig {
                inspector_ip: default_inspector_ip(),
                inspector_port,
                break_on_start: false,
                allow_remote: false,
            }),
            observability: None,
            diagnostics: ProcessDiagnosticsConfig::default(),
        }
    }

    #[test]
    fn rejects_unknown_process_and_nested_fields() {
        let process_error = serde_json::from_str::<ProcessConfig>(
            r#"{ "name": "map", "hotfixReloadTimoutMs": 1000 }"#,
        )
        .unwrap_err()
        .to_string();
        assert!(process_error.contains("hotfixReloadTimoutMs"));

        let lifecycle_error = serde_json::from_str::<ProcessConfig>(
            r#"{ "name": "map", "lifecycle": { "stopTimoutMs": 1000 } }"#,
        )
        .unwrap_err()
        .to_string();
        assert!(lifecycle_error.contains("stopTimoutMs"));
    }

    #[test]
    fn parses_environment_with_development_default() {
        let defaulted: ProcessConfig = serde_json::from_str(r#"{ "name": "map" }"#).unwrap();
        assert_eq!(defaulted.environment, ProcessEnvironment::Development);
        assert_eq!(
            serde_json::to_value(&defaulted).unwrap()["environment"],
            "development"
        );

        for (text, expected) in [
            ("development", ProcessEnvironment::Development),
            ("test", ProcessEnvironment::Test),
            ("staging", ProcessEnvironment::Staging),
            ("production", ProcessEnvironment::Production),
        ] {
            let process: ProcessConfig =
                serde_json::from_str(&format!(r#"{{ "name": "map", "environment": "{text}" }}"#))
                    .unwrap();
            assert_eq!(process.environment, expected);
            assert_eq!(process.environment.as_str(), text);
        }

        for invalid in ["prod", "Production", "release", ""] {
            let error = serde_json::from_str::<ProcessConfig>(&format!(
                r#"{{ "name": "map", "environment": "{invalid}" }}"#
            ))
            .unwrap_err()
            .to_string();
            assert!(error.contains("unknown variant"), "{invalid}: {error}");
        }
    }

    #[test]
    fn parses_io_backend_and_requires_tcp_endpoints() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "gate1",
                "network": {
                    "ioBackend": "io-uring",
                    "uringEntries": 2048,
                    "uringReadBufferBytes": 131072
                }
            }"#,
        )
        .unwrap();
        assert_eq!(process.network.io_backend, IoBackendKind::IoUring);
        assert_eq!(process.network.uring_entries, 2048);
        assert_eq!(process.network.uring_read_buffer_bytes, 131072);

        let config = RuntimeConfig {
            process,
            scenes: vec![scene("gate", 7201)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn validates_total_outbound_write_budget_and_legacy_default() {
        let defaulted: ProcessConfig = serde_json::from_str(r#"{"name":"test"}"#).unwrap();
        assert_eq!(defaulted.network.write_timeout_ms, 10_000);
        for milliseconds in [0, 1, 10_000, 300_000, 300_001] {
            let mut process = process(None);
            process.network.write_timeout_ms = milliseconds;
            let config = RuntimeConfig {
                process,
                scenes: vec![scene("gate", 7201)],
                known_scenes: vec![],
            };
            let result = validate_runtime_config(&config);
            if (1..=300_000).contains(&milliseconds) {
                result.unwrap();
            } else {
                assert!(result.unwrap_err().to_string().contains("writeTimeoutMs"));
            }
        }
        for invalid in ["-1", "1.5", "\"1000\""] {
            assert!(
                serde_json::from_str::<ProcessNetworkConfig>(&format!(
                    r#"{{"writeTimeoutMs":{invalid}}}"#
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn validates_process_admission_bounds_and_legacy_defaults() {
        let legacy: ProcessConfig = serde_json::from_str(r#"{"name":"test"}"#).unwrap();
        assert_eq!(legacy.network.max_accepted_connections, 65_536);
        assert_eq!(legacy.network.max_pending_handshakes, 1_024);
        for field in ["maxAcceptedConnections", "maxPendingHandshakes"] {
            for limit in [0, 1, 1_000_000, 1_000_001] {
                let mut process = process(None);
                process.network =
                    serde_json::from_value(serde_json::json!({ field: limit })).unwrap();
                let config = RuntimeConfig {
                    process,
                    scenes: vec![scene("gate", 7201)],
                    known_scenes: vec![],
                };
                let result = validate_runtime_config(&config);
                if (1..=1_000_000).contains(&limit) {
                    result.unwrap();
                } else {
                    assert!(result.unwrap_err().to_string().contains(field));
                }
            }
            for invalid in ["-1", "1.5", "\"1000\""] {
                assert!(
                    serde_json::from_str::<ProcessNetworkConfig>(&format!(
                        r#"{{"{field}":{invalid}}}"#
                    ))
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn validates_shared_outbound_payload_budget_and_default() {
        let legacy: ProcessConfig = serde_json::from_str(r#"{"name":"test"}"#).unwrap();
        assert_eq!(legacy.network.max_outbound_buffered_bytes, 64 * 1024 * 1024);
        for limit in [0, 1, 1024 * 1024 * 1024, 1024 * 1024 * 1024 + 1] {
            let mut process = process(None);
            process.network.max_outbound_buffered_bytes = limit;
            let config = RuntimeConfig {
                process,
                scenes: vec![scene("gate", 7201)],
                known_scenes: vec![],
            };
            let result = validate_runtime_config(&config);
            if (1..=1024 * 1024 * 1024).contains(&limit) {
                result.unwrap();
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("maxOutboundBufferedBytes")
                );
            }
        }
        for invalid in ["-1", "1.5", "\"4096\""] {
            assert!(
                serde_json::from_str::<ProcessNetworkConfig>(&format!(
                    r#"{{"maxOutboundBufferedBytes":{invalid}}}"#
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn validates_shared_ingress_frame_budget_and_legacy_default() {
        let legacy: ProcessConfig = serde_json::from_str(r#"{"name":"test"}"#).unwrap();
        assert_eq!(legacy.network.max_ingress_buffered_bytes, 64 * 1024 * 1024);
        for limit in [0, 1, 1024 * 1024 * 1024, 1024 * 1024 * 1024 + 1] {
            let mut process = process(None);
            process.network.max_ingress_buffered_bytes = limit;
            let config = RuntimeConfig {
                process,
                scenes: vec![scene("gate", 7201)],
                known_scenes: vec![],
            };
            let result = validate_runtime_config(&config);
            if (1..=1024 * 1024 * 1024).contains(&limit) {
                result.unwrap();
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("maxIngressBufferedBytes")
                );
            }
        }
        for invalid in ["-1", "1.5", "\"4096\"", "null", "true"] {
            assert!(
                serde_json::from_str::<ProcessNetworkConfig>(&format!(
                    r#"{{"maxIngressBufferedBytes":{invalid}}}"#
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn validates_shared_kcp_cache_budget_and_legacy_default() {
        let legacy: ProcessConfig = serde_json::from_str(r#"{"name":"test"}"#).unwrap();
        assert_eq!(legacy.network.max_kcp_buffered_bytes, 64 * 1024 * 1024);
        for limit in [0, 1, 1024 * 1024 * 1024, 1024 * 1024 * 1024 + 1] {
            let mut process = process(None);
            process.network.max_kcp_buffered_bytes = limit;
            let config = RuntimeConfig {
                process,
                scenes: vec![scene("gate", 7201)],
                known_scenes: vec![],
            };
            let result = validate_runtime_config(&config);
            if (1..=1024 * 1024 * 1024).contains(&limit) {
                result.unwrap();
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("maxKcpBufferedBytes")
                );
            }
        }
        for invalid in ["-1", "1.5", "\"4096\"", "null", "true"] {
            assert!(
                serde_json::from_str::<ProcessNetworkConfig>(&format!(
                    r#"{{"maxKcpBufferedBytes":{invalid}}}"#
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn parses_dbproxy_without_exposing_token_value() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "persistence": {
                    "dbProxy": {
                        "endpoint": "127.0.0.1:7800",
                        "authTokenEnv": "TIANGZ_DBPROXY_AUTH_TOKEN",
                        "clientPoolSize": 8,
                        "requestTimeoutMs": 9000
                    }
                }
            }"#,
        )
        .unwrap();
        let db_proxy = process.persistence.db_proxy.unwrap();
        assert_eq!(db_proxy.endpoint, "127.0.0.1:7800");
        assert!(db_proxy.failover_endpoints.is_empty());
        assert_eq!(db_proxy.auth_token_env, "TIANGZ_DBPROXY_AUTH_TOKEN");
        assert_eq!(db_proxy.client_pool_size, 8);
        assert_eq!(db_proxy.queued_client_pool_size, 0);
        assert_eq!(
            db_proxy.max_in_flight_per_connection,
            tiangz_dbproxy_client::DEFAULT_MAX_IN_FLIGHT
        );
        assert_eq!(db_proxy.connect_timeout_ms, 5_000);
        assert_eq!(db_proxy.request_timeout_ms, 9_000);
        assert_eq!(db_proxy.max_frame_bytes, 8 * 1024 * 1024);
    }

    #[test]
    fn parses_dbproxy_failover_endpoints_and_legacy_endpoints_alias() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "persistence": {
                    "dbProxy": {
                        "endpoint": "127.0.0.1:7800",
                        "failoverEndpoints": ["127.0.0.1:7801"]
                    }
                }
            }"#,
        )
        .unwrap();
        let db_proxy = process.persistence.db_proxy.unwrap();
        assert_eq!(
            db_proxy.endpoint_candidates(),
            vec!["127.0.0.1:7800", "127.0.0.1:7801"]
        );

        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "persistence": {
                    "dbProxy": {
                        "endpoint": "127.0.0.1:7800",
                        "endpoints": ["127.0.0.1:7801"]
                    }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            process.persistence.db_proxy.unwrap().failover_endpoints,
            vec!["127.0.0.1:7801"]
        );
    }

    #[test]
    fn validates_dedicated_queued_connections_and_in_flight_limit() {
        let config_with = |fields: &str| -> RuntimeConfig {
            serde_json::from_str(&format!(
                r#"{{
                    "process": {{
                        "name": "map1",
                        "persistence": {{ "dbProxy": {{ "endpoint": "127.0.0.1:7800", {fields} }} }}
                    }},
                    "scenes": [{{ "name": "map_1", "sceneType": "Map", "innerIp": "127.0.0.1", "port": 7301 }}]
                }}"#
            ))
            .unwrap()
        };
        let accepted = config_with(r#""queuedClientPoolSize": 2, "maxInFlightPerConnection": 128"#);
        assert!(validate_runtime_config(&accepted).is_ok());
        let db_proxy = accepted.process.persistence.db_proxy.as_ref().unwrap();
        assert_eq!(db_proxy.queued_client_pool_size, 2);
        assert_eq!(db_proxy.max_in_flight_per_connection, 128);
        for (fields, name) in [
            (r#""queuedClientPoolSize": 65"#, "queuedClientPoolSize"),
            (
                r#""maxInFlightPerConnection": 0"#,
                "maxInFlightPerConnection",
            ),
            (
                r#""maxInFlightPerConnection": 4097"#,
                "maxInFlightPerConnection",
            ),
        ] {
            let error = validate_runtime_config(&config_with(fields))
                .unwrap_err()
                .to_string();
            assert!(error.contains(name), "{error}");
        }
    }

    #[test]
    fn accepts_legacy_network_and_scene_names() {
        let config: RuntimeConfig = serde_json::from_str(
            r#"{
                "process": { "name": "legacy", "network": { "backend": "epoll" } },
                "scenes": [{
                    "name": "gate", "sceneType": "Gate",
                    "ip": "127.0.0.1", "port": 7201, "transport": "raw"
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(config.process.network.io_backend, IoBackendKind::Epoll);
        assert_eq!(config.scenes[0].protocol, EndpointProtocol::Tcp);
    }

    #[test]
    fn separates_listener_inner_and_outer_scene_addresses() {
        let config: RuntimeConfig = serde_json::from_str(
            r#"{
                "process": { "name": "cloud-gate" },
                "scenes": [{
                    "name": "gate_1",
                    "sceneType": "Gate",
                    "innerIp": "192.0.2.5",
                    "bindIp": "0.0.0.0",
                    "outerIp": "203.0.113.10",
                    "outerPort": 17201,
                    "port": 7201
                }]
            }"#,
        )
        .unwrap();

        let scene = &config.scenes[0];
        assert_eq!(scene.inner_ip, "192.0.2.5");
        assert_eq!(scene.bind_ip(), "0.0.0.0");
        assert_eq!(scene.outer_ip.as_deref(), Some("203.0.113.10"));
        assert_eq!(scene.outer_port, Some(17_201));
        assert!(validate_runtime_config(&config).is_ok());

        let serialized = serde_json::to_value(scene).unwrap();
        assert_eq!(serialized["innerIp"], "192.0.2.5");
        assert_eq!(serialized["bindIp"], "0.0.0.0");
        assert_eq!(serialized["outerIp"], "203.0.113.10");
        assert_eq!(serialized["outerPort"], 17_201);
        assert!(serialized.get("ip").is_none());
    }

    #[test]
    fn outer_ip_accepts_ip_or_dns_name_but_not_urls() {
        let config_with = |outer_ip: &str| -> RuntimeConfig {
            serde_json::from_value(serde_json::json!({
                "process": { "name": "cloud-gate" },
                "scenes": [{
                    "name": "gate_1", "sceneType": "Gate", "innerIp": "192.0.2.5",
                    "bindIp": "0.0.0.0", "outerIp": outer_ip, "outerPort": 443, "port": 7201
                }]
            }))
            .unwrap()
        };
        for valid in [
            "203.0.113.10",
            "2001:db8::1",
            "game.example.com",
            "gate-1.realm-2.example.com",
            "localhost",
        ] {
            assert!(
                validate_runtime_config(&config_with(valid)).is_ok(),
                "{valid}"
            );
        }
        let too_long = format!("{}.com", "a".repeat(250));
        let long_label = format!("{}.example.com", "a".repeat(64));
        for invalid in [
            "",
            "wss://game.example.com",
            "game.example.com:443",
            "game.example.com/ws",
            "game example.com",
            "-game.example.com",
            "game-.example.com",
            "game..example.com",
            "game.example.com.",
            "1.2.3",
            "game_1.example.com",
            too_long.as_str(),
            long_label.as_str(),
        ] {
            let error = validate_runtime_config(&config_with(invalid))
                .unwrap_err()
                .to_string();
            assert!(error.contains("invalid outerIp"), "{invalid}: {error}");
        }
    }

    #[test]
    fn merges_optional_outer_endpoint_metadata_for_shared_routes() {
        let mut base = scene("login_1", 7001);
        let mut shared = scene("login_1", 7001);
        shared.outer_ip = Some("203.0.113.10".to_string());
        shared.outer_port = Some(17_001);

        let mut merged = vec![base.clone()];
        merge_known_scenes(&mut merged, vec![shared], "known-scenes.json").unwrap();
        base.outer_ip = Some("203.0.113.10".to_string());
        base.outer_port = Some(17_001);
        assert_eq!(merged[0].outer_ip, base.outer_ip);
        assert_eq!(merged[0].outer_port, base.outer_port);
    }

    #[test]
    fn requires_kcp_feature_when_disabled() {
        let mut kcp_scene = scene("gate", 7201);
        kcp_scene.protocol = EndpointProtocol::Kcp;
        kcp_scene.audience = EndpointAudience::Outer;
        let config = RuntimeConfig {
            process: process(None),
            scenes: vec![kcp_scene],
            known_scenes: vec![],
        };
        let result = validate_runtime_config(&config);
        if cfg!(feature = "kcp") {
            assert!(result.is_ok());
        } else {
            assert!(result.unwrap_err().to_string().contains("--features kcp"));
        }
    }

    #[test]
    fn kcp_endpoint_requires_explicit_audience() {
        let mut kcp_scene = scene("gate", 7201);
        kcp_scene.protocol = EndpointProtocol::Kcp;
        let config = RuntimeConfig {
            process: process(None),
            scenes: vec![kcp_scene],
            known_scenes: vec![],
        };
        let error = validate_runtime_config(&config).unwrap_err().to_string();
        assert!(error.contains("audience=inner or audience=outer"));
    }

    fn http_scene(name: &str, port: u16, http_port: u16) -> SceneConfig {
        let mut scene = scene(name, port);
        scene.http = Some(
            serde_json::from_value(serde_json::json!({ "port": http_port }))
                .expect("minimal http config"),
        );
        scene
    }

    fn http_config_error(scenes: Vec<SceneConfig>, inspector_port: Option<u16>) -> String {
        let config = RuntimeConfig {
            process: process(inspector_port),
            scenes,
            known_scenes: vec![],
        };
        validate_runtime_config(&config).unwrap_err().to_string()
    }

    #[test]
    fn scene_http_defaults_and_accepts_valid_listener() {
        let scene = http_scene("tools", 7100, 7180);
        let http = scene.http.as_ref().unwrap();
        assert_eq!(http.max_body_bytes, 64 * 1024);
        assert_eq!(http.request_timeout_ms, 10_000);
        assert_eq!(http.max_in_flight, 256);
        assert_eq!(http.max_connections(), DEFAULT_HTTP_MAX_CONNECTIONS);
        assert_eq!(http.bind_ip(&scene), "127.0.0.1");
        let config = RuntimeConfig {
            process: process(None),
            scenes: vec![scene],
            known_scenes: vec![],
        };
        validate_runtime_config(&config).unwrap();
    }

    #[test]
    fn scene_http_rejects_port_conflicts_and_bad_limits() {
        assert!(http_config_error(vec![http_scene("a", 7100, 7100)], None).contains("must differ"));
        assert!(
            http_config_error(vec![http_scene("a", 7100, 7180), scene("b", 7180)], None)
                .contains("duplicate listener endpoint")
        );
        assert!(
            http_config_error(vec![scene("b", 7180), http_scene("a", 7100, 7180)], None)
                .contains("conflicts with another listener")
        );
        assert!(
            http_config_error(vec![http_scene("a", 7100, 7180)], Some(7180))
                .contains("inspector port")
        );
        let mut oversized = http_scene("a", 7100, 7180);
        oversized.http.as_mut().unwrap().max_body_bytes = MAX_HTTP_BODY_BYTES + 1;
        assert!(http_config_error(vec![oversized], None).contains("maxBodyBytes"));
        let mut wide = http_scene("a", 7100, 7180);
        wide.http.as_mut().unwrap().max_in_flight = MAX_HTTP_IN_FLIGHT;
        assert_eq!(
            wide.http.as_ref().unwrap().max_connections(),
            MAX_HTTP_IN_FLIGHT
        );
        for invalid in [MAX_HTTP_IN_FLIGHT - 1, MAX_HTTP_CONNECTIONS + 1] {
            let mut scene = wide.clone();
            scene.http.as_mut().unwrap().max_connections = Some(invalid);
            assert!(http_config_error(vec![scene], None).contains("maxConnections"));
        }
        let mut bad_origin = http_scene("a", 7100, 7180);
        bad_origin.http.as_mut().unwrap().cors_allow_origins = vec!["example.com".to_string()];
        assert!(http_config_error(vec![bad_origin], None).contains("corsAllowOrigins"));
        let unknown = serde_json::from_value::<SceneHttpConfig>(
            serde_json::json!({ "port": 7180, "tls": true }),
        );
        assert!(unknown.is_err());
    }

    #[test]
    fn rejects_inspector_scene_port_conflict() {
        let config = RuntimeConfig {
            process: process(Some(7100)),
            scenes: vec![scene("log", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn rejects_duplicate_scene_names() {
        let config = RuntimeConfig {
            process: process(None),
            scenes: vec![scene("map", 7100), scene("map", 7101)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn parses_process_scheduling_overrides() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "scheduling": {
                    "mode": "throughput",
                    "idleTickMs": 25,
                    "maxEventsPerUpdate": 1024,
                    "coalesceMicros": 500,
                    "eventQueueCapacity": 8192
                }
            }"#,
        )
        .unwrap();

        assert!(matches!(
            process.scheduling.mode,
            ProcessSchedulingMode::Throughput
        ));
        assert_eq!(process.scheduling.idle_tick_ms, Some(25));
        assert_eq!(process.scheduling.max_events_per_update, Some(1024));
        assert_eq!(process.scheduling.coalesce_micros, Some(500));
        assert_eq!(process.scheduling.event_queue_capacity, Some(8192));
    }

    #[test]
    fn validates_process_event_queue_capacity_bounds() {
        for capacity in [64, 65_536] {
            let mut process = process(None);
            process.scheduling.event_queue_capacity = Some(capacity);
            let config = RuntimeConfig {
                process,
                scenes: vec![scene("map", 7100)],
                known_scenes: vec![],
            };
            assert!(validate_runtime_config(&config).is_ok());
        }

        for capacity in [63, 65_537] {
            let mut process = process(None);
            process.scheduling.event_queue_capacity = Some(capacity);
            let config = RuntimeConfig {
                process,
                scenes: vec![scene("map", 7100)],
                known_scenes: vec![],
            };
            let error = validate_runtime_config(&config).unwrap_err().to_string();
            assert!(error.contains("eventQueueCapacity"));
        }
    }

    #[test]
    fn parses_process_logging_config() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "logging": {
                    "level": "debug",
                    "format": "json",
                    "console": false,
                    "filter": "TiangZ=debug,tokio=warn",
                    "file": {
                        "directory": "logs/server",
                        "rotation": "hourly"
                    }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(process.logging.level, ProcessLogLevel::Debug);
        assert_eq!(process.logging.format, ProcessLogFormat::Json);
        assert!(!process.logging.console);
        assert_eq!(
            process.logging.filter.as_deref(),
            Some("TiangZ=debug,tokio=warn")
        );
        let file = process.logging.file.unwrap();
        assert!(file.enabled);
        assert_eq!(file.directory, "logs/server");
        assert_eq!(file.rotation, ProcessLogRotation::Hourly);
    }

    #[test]
    fn parses_and_validates_health_endpoint() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "observability": {
                    "health": { "ip": "127.0.0.1", "port": 7601 }
                }
            }"#,
        )
        .unwrap();
        let health = process
            .observability
            .as_ref()
            .unwrap()
            .health
            .as_ref()
            .unwrap();
        assert_eq!(health.ip, "127.0.0.1");
        assert_eq!(health.port, 7601);
        assert_eq!(health.stale_after_ms, 15_000);
        let serialized = serde_json::to_value(&process).unwrap();
        assert!(serialized["observability"].get("latency").is_none());

        let valid = RuntimeConfig {
            process: process.clone(),
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&valid).is_ok());

        let conflict = RuntimeConfig {
            process,
            scenes: vec![scene("map", 7601)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&conflict).is_err());
    }

    #[test]
    fn hotfix_operations_require_health_and_a_named_token_environment() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "lifecycle": {
                    "hotfixOperations": { "authTokenEnv": "TEST_HOTFIX_TOKEN" }
                },
                "observability": {
                    "health": { "ip": "127.0.0.1", "port": 7601 }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            process
                .lifecycle
                .hotfix_operations
                .as_ref()
                .unwrap()
                .auth_token_env,
            "TEST_HOTFIX_TOKEN"
        );
        let valid = RuntimeConfig {
            process: process.clone(),
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&valid).is_ok());

        let mut missing_health = valid;
        missing_health.process.observability = None;
        assert!(
            validate_runtime_config(&missing_health)
                .unwrap_err()
                .to_string()
                .contains("requires process observability.health")
        );
    }

    #[test]
    fn parses_game_update_overrides_and_defaults() {
        let overridden: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "game": {
                    "fixedUpdateMs": 100,
                    "maxCatchUpSteps": 3
                },
                "lifecycle": {
                    "stopTimeoutMs": 30000,
                    "hotfixReloadTimeoutMs": 45000,
                    "restart": {
                        "maxAttempts": 4,
                        "windowMs": 90000,
                        "backoffMs": 1500
                    }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(overridden.game.fixed_update_ms, 100);
        assert_eq!(overridden.game.max_catch_up_steps, 3);
        assert_eq!(overridden.lifecycle.stop_timeout_ms, 30_000);
        assert_eq!(overridden.lifecycle.hotfix_reload_timeout_ms, 45_000);
        let restart = overridden.lifecycle.restart.unwrap();
        assert_eq!(restart.max_attempts, 4);
        assert_eq!(restart.window_ms, 90_000);
        assert_eq!(restart.backoff_ms, 1_500);

        let defaults: ProcessConfig = serde_json::from_str(r#"{ "name": "map2" }"#).unwrap();
        assert_eq!(defaults.game.fixed_update_ms, 50);
        assert_eq!(defaults.game.max_catch_up_steps, 2);
        assert_eq!(defaults.lifecycle.stop_timeout_ms, 10_000);
        assert_eq!(defaults.lifecycle.hotfix_reload_timeout_ms, 3_000);
        assert!(defaults.lifecycle.restart.is_none());
        assert_eq!(
            restart.policy,
            ProcessRestartPolicy::Bounded,
            "omitted policy keeps 0.7.1 semantics"
        );
    }

    #[test]
    fn parses_and_validates_persistent_restart_policy() {
        let parsed: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "gate1",
                "lifecycle": { "restart": { "policy": "persistent", "backoffScheduleMs": [1000, 2000], "stableAfterMs": 30000 } }
            }"#,
        )
        .unwrap();
        let restart = parsed.lifecycle.restart.clone().unwrap();
        assert_eq!(restart.policy, ProcessRestartPolicy::Persistent);
        assert_eq!(restart.backoff_schedule_ms, vec![1_000, 2_000]);
        assert_eq!(restart.stable_after_ms, 30_000);
        let defaults: ProcessConfig = serde_json::from_str(
            r#"{ "name": "gate2", "lifecycle": { "restart": { "policy": "persistent" } } }"#,
        )
        .unwrap();
        let defaulted = defaults.lifecycle.restart.unwrap();
        assert_eq!(
            defaulted.backoff_schedule_ms,
            vec![1_000, 5_000, 30_000, 120_000]
        );
        assert_eq!(defaulted.stable_after_ms, 600_000);
        assert!(
            serde_json::from_str::<ProcessConfig>(
                r#"{ "name": "x", "lifecycle": { "restart": { "policy": "forever" } } }"#
            )
            .is_err()
        );

        let validate = |schedule: Vec<u64>, stable_after_ms: u64| {
            let mut process = process(None);
            let mut restart = parsed.lifecycle.restart.clone().unwrap();
            restart.backoff_schedule_ms = schedule;
            restart.stable_after_ms = stable_after_ms;
            process.lifecycle.restart = Some(restart);
            validate_runtime_config(&RuntimeConfig {
                process,
                scenes: vec![scene("gate", 7201)],
                known_scenes: vec![],
            })
        };
        validate(vec![1_000, 5_000, 30_000, 120_000], 600_000).unwrap();
        for bad in [
            vec![],
            vec![999],
            vec![600_001],
            vec![5_000, 1_000],
            vec![1_000; 11],
        ] {
            assert!(
                validate(bad, 600_000)
                    .unwrap_err()
                    .to_string()
                    .contains("backoffScheduleMs")
            );
        }
        for bad in [9_999, 86_400_001] {
            assert!(
                validate(vec![1_000], bad)
                    .unwrap_err()
                    .to_string()
                    .contains("stableAfterMs")
            );
        }
    }

    #[test]
    fn parses_native_data_observability_config() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "observability": {
                    "nativeData": {
                        "debugScalarAccess": true,
                        "scalarAccessWarnThreshold": 2048
                    }
                }
            }"#,
        )
        .unwrap();
        let serialized = serde_json::to_value(process).unwrap();
        assert_eq!(
            serialized["observability"]["nativeData"]["debugScalarAccess"],
            true
        );
        assert_eq!(
            serialized["observability"]["nativeData"]["scalarAccessWarnThreshold"],
            2048
        );
    }

    #[test]
    fn parses_and_validates_trace_export_config() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "observability": {
                    "tracing": {
                        "enabled": true,
                        "sampleRate": 25,
                        "otlpEndpoint": "http://127.0.0.1:4318/v1/traces"
                    }
                }
            }"#,
        )
        .unwrap();
        let tracing = process
            .observability
            .as_ref()
            .unwrap()
            .tracing
            .as_ref()
            .unwrap();
        assert!(tracing.enabled);
        assert_eq!(tracing.sample_rate, 25);

        let valid = RuntimeConfig {
            process: process.clone(),
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&valid).is_ok());

        for (sample_rate, endpoint) in [(0, "http://127.0.0.1:4318"), (1, "udp://tempo:4318")] {
            let mut invalid = process.clone();
            let tracing = invalid
                .observability
                .as_mut()
                .unwrap()
                .tracing
                .as_mut()
                .unwrap();
            tracing.sample_rate = sample_rate;
            tracing.otlp_endpoint = endpoint.to_string();
            let config = RuntimeConfig {
                process: invalid,
                scenes: vec![scene("map", 7100)],
                known_scenes: vec![],
            };
            assert!(validate_runtime_config(&config).is_err());
        }
    }

    #[test]
    fn rejects_legacy_root_native_data_config() {
        let error = serde_json::from_str::<ProcessConfig>(
            r#"{
                "name": "map1",
                "nativeData": {
                    "debugScalarAccess": true
                }
            }"#,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("nativeData"));
    }

    #[test]
    fn rejects_zero_native_data_warn_threshold() {
        let process: ProcessConfig = serde_json::from_str(
            r#"{
                "name": "map1",
                "observability": {
                    "nativeData": {
                        "scalarAccessWarnThreshold": 0
                    }
                }
            }"#,
        )
        .unwrap();
        let config = RuntimeConfig {
            process,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn rejects_invalid_game_update_config() {
        let mut process = process(None);
        process.game.fixed_update_ms = 0;
        let config = RuntimeConfig {
            process,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn rejects_invalid_process_identity() {
        let mut zero_origin = process(None);
        zero_origin.identity.origin_server_id = 0;
        let config = RuntimeConfig {
            process: zero_origin,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());

        let mut high_worker = process(None);
        high_worker.identity.worker_id = 128;
        let config = RuntimeConfig {
            process: high_worker,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn global_id_ranges_require_explicit_mode_and_dbproxy() {
        let legacy: ProcessIdentityConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.allocation, GlobalIdAllocation::LocalDevelopment);
        assert!(
            serde_json::from_str::<ProcessIdentityConfig>(r#"{"allocation":"automatic"}"#).is_err()
        );
        let process: ProcessConfig =
            serde_json::from_str(r#"{"name":"ids","identity":{"allocation":"dbproxy"}}"#).unwrap();
        let config = RuntimeConfig {
            process,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(
            validate_runtime_config(&config)
                .unwrap_err()
                .to_string()
                .contains("requires process.persistence.dbProxy")
        );
        let process: ProcessConfig = serde_json::from_str(r#"{"name":"ids","identity":{"allocation":"dbproxy"},"persistence":{"dbProxy":{"endpoint":"127.0.0.1:7800","authTokenEnv":"TEST_ID_TOKEN"}}}"#).unwrap();
        let config = RuntimeConfig {
            process,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        validate_runtime_config(&config).unwrap();
        assert_eq!(
            serde_json::to_value(&config).unwrap()["process"]["identity"]["allocation"],
            "dbproxy"
        );
    }

    #[test]
    fn rejects_invalid_stop_timeout() {
        let mut process = process(None);
        process.lifecycle.stop_timeout_ms = 99;
        let config = RuntimeConfig {
            process,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn rejects_invalid_hotfix_reload_timeout() {
        let mut process = process(None);
        process.lifecycle.hotfix_reload_timeout_ms = 99;
        let config = RuntimeConfig {
            process,
            scenes: vec![scene("map", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn rejects_remote_inspector_without_explicit_opt_in() {
        let mut process = process(Some(9231));
        process.debug.as_mut().unwrap().inspector_ip = "0.0.0.0".to_string();
        let config = RuntimeConfig {
            process,
            scenes: vec![scene("log", 7100)],
            known_scenes: vec![],
        };
        assert!(validate_runtime_config(&config).is_err());
    }

    #[test]
    fn crash_diagnostics_default_off_and_parse_camel_case_fields() {
        let omitted: ProcessConfig = serde_json::from_str(r#"{"name":"map1"}"#).unwrap();
        assert_eq!(omitted.diagnostics.crash, CrashDiagnosticsConfig::default());
        assert!(!omitted.diagnostics.crash.enabled);
        assert_eq!(omitted.diagnostics.crash.directory, None);
        assert_eq!(omitted.diagnostics.crash.recent_log_lines, 200);
        assert_eq!(omitted.diagnostics.crash.max_reports, 50);
        assert_eq!(omitted.diagnostics.crash.max_dumps, 5);
        assert!(!omitted.diagnostics.crash.mini_dump && !omitted.diagnostics.crash.core_dump);

        let explicit: ProcessConfig = serde_json::from_str(
            r#"{"name":"map1","diagnostics":{"crash":{"enabled":true,"directory":"var/crash",
                "recentLogLines":2000,"miniDump":true,"coreDump":true,"maxReports":7,"maxDumps":2}}}"#,
        )
        .unwrap();
        let crash = &explicit.diagnostics.crash;
        assert!(crash.enabled && crash.mini_dump && crash.core_dump);
        assert_eq!(crash.directory.as_deref(), Some("var/crash"));
        assert_eq!(
            (crash.recent_log_lines, crash.max_reports, crash.max_dumps),
            (2000, 7, 2)
        );
        // 宿主专用：目录不投影给业务 V8。 / Host-only: the directory never reaches business V8.
        let projected = serde_json::to_value(&explicit).unwrap();
        assert!(projected.get("diagnostics").is_none(), "{projected}");

        for invalid in [
            r#"{"name":"m","diagnostics":{"crash":{"enable":true}}}"#,
            r#"{"name":"m","diagnostics":{"heap":{}}}"#,
        ] {
            assert!(
                serde_json::from_str::<ProcessConfig>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn crash_diagnostics_ranges_are_validated_even_when_disabled() {
        let accepts = |crash: CrashDiagnosticsConfig| {
            let mut process = process(None);
            process.diagnostics.crash = crash;
            validate_runtime_config(&RuntimeConfig {
                process,
                scenes: vec![scene("map", 7100)],
                known_scenes: vec![],
            })
        };
        let base = CrashDiagnosticsConfig::default();
        assert!(accepts(base.clone()).is_ok());
        assert!(
            accepts(CrashDiagnosticsConfig {
                recent_log_lines: 0,
                max_reports: MAX_CRASH_REPORTS,
                max_dumps: MAX_CRASH_DUMPS,
                ..base.clone()
            })
            .is_ok()
        );
        for (invalid, field) in [
            (
                CrashDiagnosticsConfig {
                    recent_log_lines: MAX_CRASH_RECENT_LOG_LINES + 1,
                    ..base.clone()
                },
                "recentLogLines",
            ),
            (
                CrashDiagnosticsConfig {
                    max_reports: 0,
                    ..base.clone()
                },
                "maxReports",
            ),
            (
                CrashDiagnosticsConfig {
                    max_reports: MAX_CRASH_REPORTS + 1,
                    ..base.clone()
                },
                "maxReports",
            ),
            (
                CrashDiagnosticsConfig {
                    max_dumps: 0,
                    ..base.clone()
                },
                "maxDumps",
            ),
            (
                CrashDiagnosticsConfig {
                    directory: Some("  ".to_string()),
                    ..base.clone()
                },
                "directory",
            ),
            (
                CrashDiagnosticsConfig {
                    directory: Some(" crash".to_string()),
                    ..base.clone()
                },
                "directory",
            ),
        ] {
            let error = accepts(invalid).unwrap_err().to_string();
            assert!(error.contains(field), "{field}: {error}");
        }
    }

    #[test]
    fn validates_scene_external_wire_codec_cold_config_and_defaults() {
        // 省略时默认解析为 tiangz-v1 v1 零拷贝透传，兼容全部既有配置。
        let default_scene = scene("gate_default", 7201);
        let resolved = default_scene.resolved_external_wire_codec().unwrap();
        assert!(resolved.is_zero_copy_passthrough());
        validate_runtime_config(&RuntimeConfig {
            process: process(None),
            scenes: vec![default_scene],
            known_scenes: vec![],
        })
        .unwrap();

        // 合法外部逻辑消息编解码器与显式 outer/tcp 自定义增量分帧编解码器通过校验。
        let mut outer_ws = scene("gate_ws_custom", 7202);
        outer_ws.protocol = EndpointProtocol::WebSocket;
        outer_ws.audience = EndpointAudience::Outer;
        outer_ws.external_wire_codec = Some(
            serde_json::from_value(serde_json::json!({
                "codecId": "external-envelope-v1",
                "version": 1,
                "maxPendingRpcs": 64,
                "pendingRpcTimeoutMs": 5000,
                "maxExpansionRatio": 4
            }))
            .unwrap(),
        );
        let mut outer_tcp_custom = scene("gate_tcp_framer", 7203);
        outer_tcp_custom.protocol = EndpointProtocol::Tcp;
        outer_tcp_custom.audience = EndpointAudience::Outer;
        outer_tcp_custom.external_wire_codec = Some(
            serde_json::from_value(serde_json::json!({
                "codecId": "custom-tcp-frame-v1",
                "version": 1,
                "maxPartialFrameBytes": 65536,
                "partialFrameTimeoutMs": 2000
            }))
            .unwrap(),
        );
        validate_runtime_config(&RuntimeConfig {
            process: process(None),
            scenes: vec![outer_ws, outer_tcp_custom],
            known_scenes: vec![],
        })
        .unwrap();

        // 拒绝：未注册 codec、inner 非默认 codec、非 outer/tcp 启用自定义 TCP 分帧、非法扩张比与零帧上限。
        let invalid_cases: Vec<(EndpointProtocol, EndpointAudience, serde_json::Value, &str)> = vec![
            (
                EndpointProtocol::Tcp,
                EndpointAudience::Outer,
                serde_json::json!({ "codecId": "not-registered", "version": 1 }),
                "unregistered",
            ),
            (
                EndpointProtocol::Tcp,
                EndpointAudience::Inner,
                serde_json::json!({ "codecId": "external-envelope-v1", "version": 1 }),
                "inner endpoint",
            ),
            (
                EndpointProtocol::Tcp,
                EndpointAudience::Inner,
                serde_json::json!({ "codecId": "tiangz-v1", "version": 1, "maxWireFrameBytes": 4096 }),
                "inner endpoint",
            ),
            (
                EndpointProtocol::Tcp,
                EndpointAudience::Inner,
                serde_json::json!({ "codecId": "tiangz-v1", "version": 1, "allowedMsgcodes": [10001] }),
                "inner endpoint",
            ),
            (
                EndpointProtocol::Auto,
                EndpointAudience::Outer,
                serde_json::json!({ "codecId": "custom-tcp-frame-v1", "version": 1 }),
                "does not support transport",
            ),
            (
                EndpointProtocol::Tcp,
                EndpointAudience::Mixed,
                serde_json::json!({ "codecId": "custom-tcp-frame-v1", "version": 1 }),
                "audience=outer and protocol=tcp",
            ),
            (
                EndpointProtocol::WebSocket,
                EndpointAudience::Outer,
                serde_json::json!({ "codecId": "external-envelope-v1", "version": 1, "maxExpansionRatio": 0 }),
                "maxExpansionRatio",
            ),
            (
                EndpointProtocol::Tcp,
                EndpointAudience::Outer,
                serde_json::json!({ "codecId": "external-envelope-v1", "version": 1, "maxWireFrameBytes": 0 }),
                "maxWireFrameBytes",
            ),
        ];
        for (protocol, audience, codec_json, expected) in invalid_cases {
            let mut invalid = scene("gate_bad", 7210);
            invalid.protocol = protocol;
            invalid.audience = audience;
            invalid.external_wire_codec = Some(serde_json::from_value(codec_json).unwrap());
            let err = validate_runtime_config(&RuntimeConfig {
                process: process(None),
                scenes: vec![invalid],
                known_scenes: vec![],
            })
            .unwrap_err();
            let full = format!("{err:#}");
            assert!(
                full.contains(expected),
                "expected '{expected}' in error: {full}"
            );
        }
    }
}
