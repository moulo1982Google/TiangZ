//! 实现 Rust 所有权与 I/O 到单 V8 业务线程之间的窄二进制桥。 / Implements the narrow binary bridge between Rust ownership/I/O and the single V8 business thread.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::process::control_ingress::PublishedControls;
use crate::transport::MAX_SCENE_FRAME_LEN;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use deno_core::error::AnyError;
use deno_core::{
    FsModuleLoader, JsBuffer, JsRuntime, ModuleSpecifier, OpState, PollEventLoopOptions,
    RuntimeOptions, op2, v8,
};
use deno_error::JsErrorBox;
use event_buffer::{HostEventBuffer, HostEventPayload};
use tiangz_transport::buffer_budget::BufferBudget;
use tokio::runtime::Handle;

mod deadlines;
pub(crate) mod event_admission;
pub(crate) mod event_buffer;
pub(crate) mod scene_operations;

#[cfg(test)]
mod scene_operations_tests;

/// 一次推进最多轮询事件循环的轮数；每轮之间让 tokio 运行已就绪任务，但从不挂起等待计时器。
/// Max event-loop polls per pump; tokio runs ready tasks between rounds but never parks on a timer.
const HOST_EVENT_LOOP_PUMP_ROUNDS: usize = 2;
const HOST_OUTBOUND_MAX_TARGETS: usize = 4096;
const HOST_OUTBOUND_MAX_BATCHES: usize = 65_536;
const HOST_OUTBOUND_MAX_PACKED_LEN: usize = 64 * 1024 * 1024;
const HOST_SCENE_MAX_ROUTES: usize = 4096;
const HOST_SCENE_MAX_OPERATIONS: usize = 65_536;
const HOST_SCENE_OPERATION_META_BYTES: usize = 17;

thread_local! {
    static NEXT_HOST_EVENT_BATCH: RefCell<Option<HostEventPayload>> = const { RefCell::new(None) };
    static OUTBOUND_BINARY_BATCHES: RefCell<Vec<BinaryOutboundBatch>> = const { RefCell::new(Vec::new()) };
    static CLOSE_CONNECTION_REQUESTS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static HOST_SCENE_ROUTES: RefCell<Vec<HostSceneRoute>> = const { RefCell::new(Vec::new()) };
    static HOST_SCENE_RUNTIME: RefCell<Option<Handle>> = const { RefCell::new(None) };
    static HOST_SCENE_COMPLETION_SINK: RefCell<Option<HostSceneCompletionSink>> = const { RefCell::new(None) };
    static HOST_SCENE_BUFFERS: RefCell<Option<Arc<BufferBudget>>> = const { RefCell::new(None) };
    static HOST_SCENE_BATCHES: RefCell<Option<Arc<scene_operations::BatchAdmission>>> = const { RefCell::new(None) };
    static HOST_EVENT_ADMISSION: RefCell<Option<Arc<event_admission::EventAdmission>>> = const { RefCell::new(None) };
}

#[derive(Debug)]
pub struct BinaryOutboundBatch {
    pub connection_ids: Vec<u64>,
    pub frame: Bytes,
}

#[derive(Debug)]
pub struct HostSceneCompletion {
    pub(crate) backing_reservation: Option<event_admission::DataEventReservation>,
    pub operation_id: u32,
    pub result: std::result::Result<Vec<u8>, String>,
}

pub type HostSceneCompletionSink =
    Arc<dyn Fn(HostSceneCompletion) -> std::result::Result<(), HostSceneCompletion> + Send + Sync>;

pub struct JsEntrypoints {
    start_process: v8::Global<v8::Function>,
    stop_process: v8::Global<v8::Function>,
    update: v8::Global<v8::Function>,
    dispatch_host_events: v8::Global<v8::Function>,
    take_released_controls: v8::Global<v8::Function>,
    begin_hotfix: v8::Global<v8::Function>,
    commit_hotfix: v8::Global<v8::Function>,
    abort_hotfix: v8::Global<v8::Function>,
}

#[derive(Clone, Debug)]
struct HostSceneRoute {
    source_name: String,
    target_name: String,
    target_ip: String,
    target_port: u16,
}

#[derive(Debug)]
struct HostSceneOperation {
    backing_reservation: Option<event_admission::DataEventReservation>,
    operation_id: u32,
    route: Option<HostSceneRoute>,
    kind: u8,
    timeout_ms: u32,
    frame: Bytes,
}

/// 安装 V8 host op 使用的 Tokio Handle 与完成事件接收端。
///
/// 这是单个运行时的进程级状态，必须在任何 TS Scene call/send op 执行前配置。
/// 进程运行期间不支持重新配置，否则完成事件可能被路由到错误队列。
///
/// Installs the Tokio handle and completion sink used by V8 host ops.
///
/// This is process-global state for one runtime and must be configured before
/// any TS Scene call/send op executes. Reconfiguration while a process is live
/// would route completions to the wrong queue and is unsupported.
pub(crate) fn configure_host_scene_bridge(
    runtime: Handle,
    completion_sink: HostSceneCompletionSink,
    buffers: Arc<BufferBudget>,
    batches: Arc<scene_operations::BatchAdmission>,
    events: Arc<event_admission::EventAdmission>,
) {
    HOST_SCENE_ROUTES.with(|slot| slot.borrow_mut().clear());
    HOST_SCENE_RUNTIME.with(|slot| *slot.borrow_mut() = Some(runtime));
    HOST_SCENE_COMPLETION_SINK.with(|slot| *slot.borrow_mut() = Some(completion_sink));
    HOST_SCENE_BUFFERS.with(|slot| *slot.borrow_mut() = Some(buffers));
    HOST_SCENE_BATCHES.with(|slot| *slot.borrow_mut() = Some(batches));
    HOST_EVENT_ADMISSION.with(|slot| *slot.borrow_mut() = Some(events));
}

/// 复制前预留整包；所有切片和排队/在途引用释放后才归还。 / Reserves before copying and releases only after every queued or in-flight slice is dropped.
fn reserve_scene_packet(packet: &[u8], budget: &Arc<BufferBudget>) -> Result<Bytes> {
    if !(4..=HOST_OUTBOUND_MAX_PACKED_LEN).contains(&packet.len()) {
        bail!("invalid packed scene operation length: {}", packet.len());
    }
    budget
        .try_copy_bytes(packet)
        .context("[scene-overloaded] process outbound byte budget is full")
}

#[op2(nofast)]
fn op_host_log(
    level: u32,
    #[string] source_target: String,
    #[string] category: String,
    #[string] message: String,
    #[string] attributes: String,
) {
    let parsed_attributes = serde_json::from_str::<serde_json::Value>(&attributes).ok();
    let trace_id = parsed_attributes
        .as_ref()
        .and_then(|value| value.get("traceId"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let span_id = parsed_attributes
        .as_ref()
        .and_then(|value| value.get("spanId"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let process = crate::logging::process_name();
    let service_name = format!("tiangz-{process}");
    macro_rules! emit {
        ($macro:ident) => {
            tracing::$macro!(
                target: "tiangz::typescript",
                process,
                service_name = %service_name,
                source_target = %source_target,
                category = %category,
                trace_id,
                span_id,
                attributes = %attributes,
                "{message}"
            )
        };
    }
    match level {
        0 => emit!(trace),
        1 => emit!(debug),
        2 => emit!(info),
        3 => emit!(warn),
        _ => emit!(error),
    }
}

#[op2]
async fn op_host_sleep(ms: u32) {
    tokio::time::sleep(Duration::from_millis(ms as u64)).await;
}

#[op2]
fn op_host_take_event_batch(state: &mut OpState) -> Result<HostEventBuffer, JsErrorBox> {
    let payload = NEXT_HOST_EVENT_BATCH.with(|slot| slot.borrow_mut().take().unwrap_or_default());
    if !payload.reservations.is_empty() {
        state
            .try_borrow_mut::<PublishedControls>()
            .ok_or_else(|| {
                JsErrorBox::generic("control ingress owner is not installed in this isolate")
            })?
            .publish(payload.reservations);
    }
    Ok(HostEventBuffer {
        bytes: payload.bytes,
        stats: payload.backing_stats,
        reservations: payload.backing_reservations,
    })
}

#[op2]
fn op_host_push_outbound(connection_id: u32, #[buffer] frame: JsBuffer) -> Result<(), JsErrorBox> {
    push_outbound_batch(vec![connection_id as u64], frame)
}

#[op2]
fn op_host_push_outbound_batch(
    #[buffer] connection_id_bytes: JsBuffer,
    #[buffer] frame: JsBuffer,
) -> Result<(), JsErrorBox> {
    let connection_ids = decode_connection_ids(&connection_id_bytes)
        .map_err(|error| JsErrorBox::generic(error.to_string()))?;
    push_outbound_batch(connection_ids, frame)
}

#[op2]
fn op_host_push_outbound_packed(#[buffer] packed: JsBuffer) -> Result<(), JsErrorBox> {
    let batches = decode_packed_outbound(Bytes::from(packed.to_vec()))
        .map_err(|error| JsErrorBox::generic(error.to_string()))?;
    OUTBOUND_BINARY_BATCHES.with(|slot| slot.borrow_mut().extend(batches));
    Ok(())
}

#[op2(fast)]
fn op_host_close_connection(connection_id: u32) -> Result<(), JsErrorBox> {
    if connection_id == 0 {
        return Err(JsErrorBox::generic(
            "connection id must be greater than zero",
        ));
    }
    CLOSE_CONNECTION_REQUESTS.with(|slot| slot.borrow_mut().push(connection_id as u64));
    Ok(())
}

/// 消费 TS 在本次宿主 Update 中发出的连接关闭请求。 / Drains connection-close requests emitted by TS during the current host update.
pub fn take_close_connection_requests() -> Vec<u64> {
    CLOSE_CONNECTION_REQUESTS.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

#[op2(nofast)]
fn op_host_register_scene_route(
    #[string] source_name: String,
    #[string] target_name: String,
    #[string] target_ip: String,
    target_port: u16,
) -> Result<u32, JsErrorBox> {
    if source_name.is_empty() || target_name.is_empty() || target_ip.is_empty() || target_port == 0
    {
        return Err(JsErrorBox::generic("invalid host scene route"));
    }
    if source_name == target_name {
        return Err(JsErrorBox::generic(format!(
            "scene {source_name} cannot synchronously call itself"
        )));
    }
    HOST_SCENE_ROUTES.with(|slot| {
        let mut routes = slot.borrow_mut();
        if routes.len() >= HOST_SCENE_MAX_ROUTES {
            return Err(JsErrorBox::generic("host scene route limit reached"));
        }
        routes.push(HostSceneRoute {
            source_name,
            target_name,
            target_ip,
            target_port,
        });
        Ok(routes.len() as u32)
    })
}

#[op2]
fn op_host_submit_scene_operations(
    #[buffer] packed: JsBuffer,
    sampled_at_ms: f64,
) -> Result<u32, JsErrorBox> {
    let buffers = HOST_SCENE_BUFFERS
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| JsErrorBox::generic("host scene buffer budget is not configured"))?;
    let operation_count = packed_scene_operation_count(&packed)
        .map_err(|error| JsErrorBox::generic(error.to_string()))?;
    let batches = HOST_SCENE_BATCHES
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| JsErrorBox::generic("host scene batch admission is not configured"))?;
    let reservation = batches.try_reserve(operation_count).ok_or_else(|| {
        JsErrorBox::generic("[scene-overloaded] host scene batch slot capacity reached")
    })?;
    let packet = reserve_scene_packet(&packed, &buffers)
        .map_err(|error| JsErrorBox::generic(error.to_string()))?;
    let mut operations = decode_packed_scene_operations(packet)
        .map_err(|error| JsErrorBox::generic(error.to_string()))?;
    let events = HOST_EVENT_ADMISSION
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| JsErrorBox::generic("host event admission is not configured"))?;
    reserve_scene_completions(&mut operations, &events)?;
    let submitted_at = scene_operations::submitted_at(sampled_at_ms)?;
    let runtime = HOST_SCENE_RUNTIME
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| JsErrorBox::generic("host scene runtime is not configured"))?;
    let completion_sink = HOST_SCENE_COMPLETION_SINK
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| JsErrorBox::generic("host scene completion sink is not configured"))?;

    runtime.spawn(async move {
        let _reservation = reservation;
        scene_operations::run(operations, completion_sink, submitted_at).await;
    });
    Ok(operation_count as u32)
}

/// 全批预留成功才允许执行，失败丢弃本批所有守卫。 / Allows execution only after whole-batch reservation; rejection drops every guard in this batch.
fn reserve_scene_completions(
    operations: &mut [HostSceneOperation],
    events: &event_admission::EventAdmission,
) -> Result<(), JsErrorBox> {
    for operation in operations.iter_mut() {
        if operation.kind != 2 {
            let payload = if operation.kind == 3 {
                0
            } else {
                MAX_SCENE_FRAME_LEN
            };
            let Some(reservation) = events.try_reserve(payload) else {
                for operation in operations.iter_mut() {
                    operation.backing_reservation = None;
                }
                return Err(JsErrorBox::generic(
                    "[scene-overloaded] host event byte budget is full",
                ));
            };
            operation.backing_reservation = Some(reservation);
        }
    }
    Ok(())
}

/// 只返回传输共享的单调毫秒，不依赖部署墙钟。 / Returns shared transport monotonic milliseconds independently of the deployment wall clock.
#[op2(fast)]
fn op_host_scene_now_ms() -> f64 {
    scene_operations::now_ms()
}

fn push_outbound_batch(connection_ids: Vec<u64>, frame: JsBuffer) -> Result<(), JsErrorBox> {
    if connection_ids.is_empty() {
        return Err(JsErrorBox::generic("outbound batch has no targets"));
    }
    if connection_ids.len() > HOST_OUTBOUND_MAX_TARGETS {
        return Err(JsErrorBox::generic(format!(
            "outbound batch has too many targets: {}",
            connection_ids.len()
        )));
    }
    if !(2..=MAX_SCENE_FRAME_LEN).contains(&frame.len()) {
        return Err(JsErrorBox::generic(format!(
            "invalid outbound frame length: {}",
            frame.len()
        )));
    }

    OUTBOUND_BINARY_BATCHES.with(|slot| {
        slot.borrow_mut().push(BinaryOutboundBatch {
            connection_ids,
            frame: Bytes::from(frame.to_vec()),
        });
    });
    Ok(())
}

fn decode_connection_ids(bytes: &[u8]) -> Result<Vec<u64>> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        bail!("connection id buffer must contain uint32 little-endian values");
    }
    let count = bytes.len() / 4;
    if count > HOST_OUTBOUND_MAX_TARGETS {
        bail!("outbound batch has too many targets: {count}");
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()) as u64)
        .collect())
}

fn decode_packed_outbound(packet: Bytes) -> Result<Vec<BinaryOutboundBatch>> {
    if !(4..=HOST_OUTBOUND_MAX_PACKED_LEN).contains(&packet.len()) {
        bail!("invalid packed outbound length: {}", packet.len());
    }

    let mut offset = 0;
    let batch_count = read_packed_u32(&packet, &mut offset)? as usize;
    if batch_count == 0 || batch_count > HOST_OUTBOUND_MAX_BATCHES {
        bail!("invalid packed outbound batch count: {batch_count}");
    }

    let mut batches = Vec::with_capacity(batch_count);
    for _ in 0..batch_count {
        let target_count = read_packed_u32(&packet, &mut offset)? as usize;
        if target_count == 0 || target_count > HOST_OUTBOUND_MAX_TARGETS {
            bail!("invalid packed outbound target count: {target_count}");
        }
        let target_bytes = target_count
            .checked_mul(4)
            .context("packed outbound target byte count overflow")?;
        let target_end = offset
            .checked_add(target_bytes)
            .filter(|end| *end <= packet.len())
            .context("truncated packed outbound connection ids")?;
        let connection_ids = packet[offset..target_end]
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()) as u64)
            .collect();
        offset = target_end;

        let frame_len = read_packed_u32(&packet, &mut offset)? as usize;
        if !(2..=MAX_SCENE_FRAME_LEN).contains(&frame_len) {
            bail!("invalid packed outbound frame length: {frame_len}");
        }
        let frame_end = offset
            .checked_add(frame_len)
            .filter(|end| *end <= packet.len())
            .context("truncated packed outbound frame")?;
        let frame = packet.slice(offset..frame_end);
        offset = frame_end;
        batches.push(BinaryOutboundBatch {
            connection_ids,
            frame,
        });
    }

    if offset != packet.len() {
        bail!(
            "packed outbound has {} trailing bytes",
            packet.len() - offset
        );
    }
    Ok(batches)
}

fn read_packed_u32(packet: &[u8], offset: &mut usize) -> Result<u32> {
    let end = offset
        .checked_add(4)
        .filter(|end| *end <= packet.len())
        .context("truncated packed outbound uint32")?;
    let value = u32::from_le_bytes(packet[*offset..end].try_into().unwrap());
    *offset = end;
    Ok(value)
}

/// 复制和元数据分配前校验批头，不能由伪造条数触发大 Vec。 / Validates framing before copying or metadata allocation, preventing forged counts from allocating large vectors.
fn packed_scene_operation_count(packet: &[u8]) -> Result<usize> {
    if !(4..=HOST_OUTBOUND_MAX_PACKED_LEN).contains(&packet.len()) {
        bail!("invalid packed scene operation length: {}", packet.len());
    }
    let mut offset = 0;
    let operation_count = read_packed_u32(packet, &mut offset)? as usize;
    if operation_count == 0 || operation_count > HOST_SCENE_MAX_OPERATIONS {
        bail!("invalid host scene operation count: {operation_count}");
    }
    if packet.len() - 4 < operation_count * HOST_SCENE_OPERATION_META_BYTES {
        bail!("truncated host scene operation metadata");
    }
    Ok(operation_count)
}

/// 解码已经预留的原包，失败释放原数据，不提交部分操作。 / Decodes an admitted packet, releasing its data on failure without submitting partial operations.
fn decode_packed_scene_operations(packet: Bytes) -> Result<Vec<HostSceneOperation>> {
    let operation_count = packed_scene_operation_count(&packet)?;
    let mut offset = 4;
    let routes = HOST_SCENE_ROUTES.with(|slot| slot.borrow().clone());
    let mut operations = Vec::with_capacity(operation_count);
    for _ in 0..operation_count {
        if packet.len().saturating_sub(offset) < HOST_SCENE_OPERATION_META_BYTES {
            bail!("truncated host scene operation metadata");
        }
        let operation_id = read_packed_u32(&packet, &mut offset)?;
        let route_id = read_packed_u32(&packet, &mut offset)? as usize;
        let kind = packet[offset];
        offset += 1;
        let timeout_ms = read_packed_u32(&packet, &mut offset)?;
        let frame_len = read_packed_u32(&packet, &mut offset)? as usize;
        if !(1..=3).contains(&kind) || (operation_id == 0 && kind != 2) {
            bail!("invalid host scene operation id or kind");
        }
        let route = if kind == 3 {
            if route_id != 0 || frame_len != 0 {
                bail!("host sleep operation cannot contain route or frame");
            }
            None
        } else {
            Some(
                route_id
                    .checked_sub(1)
                    .and_then(|index| routes.get(index))
                    .cloned()
                    .context("unknown host scene route")?,
            )
        };
        if kind != 3 && !(2..=MAX_SCENE_FRAME_LEN).contains(&frame_len) {
            bail!("invalid host scene frame length: {frame_len}");
        }
        let frame_end = offset
            .checked_add(frame_len)
            .filter(|end| *end <= packet.len())
            .context("truncated host scene frame")?;
        operations.push(HostSceneOperation {
            backing_reservation: None,
            operation_id,
            route,
            kind,
            timeout_ms,
            frame: packet.slice(offset..frame_end),
        });
        offset = frame_end;
    }
    if offset != packet.len() {
        bail!("packed host scene operations have trailing bytes");
    }
    Ok(operations)
}

deno_core::extension!(
    ets_runtime_host,
    ops = [
        op_host_log,
        op_host_sleep,
        op_host_take_event_batch,
        op_host_push_outbound,
        op_host_push_outbound_batch,
        op_host_push_outbound_packed,
        op_host_close_connection,
        op_host_register_scene_route,
        op_host_submit_scene_operations,
        op_host_scene_now_ms,
        deadlines::op_host_create_deadline,
        deadlines::op_host_create_shutdown_deadline,
        deadlines::op_host_wait_deadline,
        deadlines::op_host_cancel_deadline,
        crate::telemetry::op_host_start_trace_span,
        crate::telemetry::op_host_end_trace_span
    ],
    state = |state| {
        state.put(deadlines::DeadlineBudget::default());
        state.put(deadlines::ShutdownDeadlineBudget::default());
        state.put(deadlines::DeadlineTable::default());
    },
);

/// 在调用者的 Tokio 上下文中创建 V8；其定时器驱动须活过 isolate，不加载业务代码。 / Creates V8 in the caller's Tokio context, whose timer driver must outlive the isolate; no business code is loaded.
pub fn create_runtime(inspector: bool, host_log_min_level: u8) -> Result<JsRuntime, AnyError> {
    create_runtime_with_workers(inspector, host_log_min_level, true)
}

/// 预检只验证候选，不启动模块计算线程。 / Preflight validates candidates without starting module compute threads.
pub fn create_preflight_runtime(host_log_min_level: u8) -> Result<JsRuntime, AnyError> {
    create_runtime_with_workers(false, host_log_min_level, false)
}

/// 正式宿主才拥有 Native worker；预检调用显式拒绝。 / Only the live host owns workers; preflight calls are explicitly rejected.
fn create_runtime_with_workers(
    inspector: bool,
    host_log_min_level: u8,
    workers: bool,
) -> Result<JsRuntime, AnyError> {
    Handle::try_current().context("V8 creation requires an entered Tokio runtime context")?;
    let isolate_binding =
        tiangz_transport::v8_thread_token::V8IsolateBinding::register_current_thread()
            .context("failed to register V8 isolate thread ownership")?;
    let mut extensions = vec![
        ets_runtime_host::init(),
        crate::dbproxy::init(),
        crate::event_stream::init(),
        crate::secure_random::init(),
        crate::http_endpoint::init(),
        crate::native_worker::native_workers::init(),
    ];
    extensions.extend(crate::module_native::extensions());
    let workers = if workers {
        crate::native_worker::Registry::new_with_binary(
            crate::module_native::workers(),
            crate::module_native::binary_workers(),
            crate::native_worker::ProcessBudgetConfig::default(),
        )?
    } else {
        crate::native_worker::Registry::new(vec![])?
    };
    let mut runtime = JsRuntime::new(RuntimeOptions {
        extensions,
        inspector,
        module_loader: Some(Rc::new(FsModuleLoader)),
        op_metrics_factory_fn: Some(workers.delivery_metrics()),
        ..Default::default()
    });

    runtime.op_state().borrow_mut().put(workers);
    runtime.op_state().borrow_mut().put(isolate_binding);
    runtime.execute_script(
        "ets-runtime:bootstrap.js",
        r#"
        const core = globalThis.Deno.core;
        const u32 = (value, name) => {
          if (!Number.isInteger(value) || value < 0 || value > 0xffff_ffff) {
            throw new RangeError(`${name} must be uint32`);
          }
          return value;
        };
        const deadlineId = (value) => {
          if (!Number.isSafeInteger(value) || value < 0) {
            throw new RangeError("deadline id must be a non-negative safe integer");
          }
          return value;
        };
        const stringify = (value) => {
          if (typeof value === "string") return value;
          if (value instanceof Error) return value.stack || value.message;
          try {
            return JSON.stringify(value, (_, nested) =>
              typeof nested === "bigint" ? nested.toString() : nested);
          } catch (_) {
            return String(value);
          }
        };
        globalThis.__hostLog = (level, target, category, message, attributes = "{}") => {
          if (level < (globalThis.__hostLogMinLevel ?? 0)) return;
          core.ops.op_host_log(
            u32(level, "level"),
            String(target),
            String(category),
            String(message),
            String(attributes),
          );
        };
        globalThis.__hostSleep = (ms) => core.ops.op_host_sleep(u32(ms, "ms"));
        globalThis.__hostCreateDeadline = (ms) => core.ops.op_host_create_deadline(u32(ms, "ms"));
        globalThis.__hostCreateShutdownDeadline = (ms) => core.ops.op_host_create_shutdown_deadline(u32(ms, "ms"));
        globalThis.__hostWaitDeadline = (id) => core.ops.op_host_wait_deadline(deadlineId(id));
        globalThis.__hostCancelDeadline = (id) => core.ops.op_host_cancel_deadline(deadlineId(id));
        globalThis.__hostTakeEventBatch = () => core.ops.op_host_take_event_batch();
        globalThis.__hostPushOutbound = (connectionId, frame) =>
          core.ops.op_host_push_outbound(u32(connectionId, "connectionId"), frame);
        globalThis.__hostPushOutboundBatch = (connectionIdBytes, frame) =>
          core.ops.op_host_push_outbound_batch(connectionIdBytes, frame);
        globalThis.__hostPushOutboundPacked = (packed) =>
          core.ops.op_host_push_outbound_packed(packed);
        globalThis.__hostCloseConnection = (connectionId) =>
          core.ops.op_host_close_connection(u32(connectionId, "connectionId"));
        globalThis.__hostRegisterSceneRoute = (sourceName, targetName, targetIp, targetPort) =>
          core.ops.op_host_register_scene_route(
            String(sourceName), String(targetName), String(targetIp), u32(targetPort, "targetPort"),
          );
        globalThis.__hostSceneNowMs = () => core.ops.op_host_scene_now_ms();
        globalThis.__hostSubmitSceneOperations = (packed, sampledAtMs) =>
          core.ops.op_host_submit_scene_operations(packed, Number(sampledAtMs));
        globalThis.__hostSetPromiseHooks = (init, before, after, resolve) =>
          core.setPromiseHooks(init, before, after, resolve);
        globalThis.__hostStartTraceSpan = (name, kind, parentTraceId, parentSpanId, attributes) =>
          core.ops.op_host_start_trace_span(
            String(name), String(kind), String(parentTraceId), String(parentSpanId), String(attributes),
          );
        globalThis.__hostEndTraceSpan = (handle, failed, detail) =>
          core.ops.op_host_end_trace_span(u32(handle, "trace handle"), Boolean(failed), String(detail));
        globalThis.__etsDispatchHostEvents = () =>
          globalThis.__etsPushHostEventsBinary(globalThis.__hostTakeEventBatch());
        const consoleWrite = (level, args) => {
          if (level < (globalThis.__hostLogMinLevel ?? 0)) return;
          __hostLog(level, "console", "application", args.map(stringify).join(" "));
        };
        globalThis.console = {
          trace: (...args) => consoleWrite(0, args),
          debug: (...args) => consoleWrite(1, args),
          log: (...args) => consoleWrite(2, args),
          info: (...args) => consoleWrite(2, args),
          warn: (...args) => consoleWrite(3, args),
          error: (...args) => consoleWrite(4, args),
        };
        "#,
    )?;
    runtime.execute_script(
        "ets-runtime:logging-config.js",
        format!("globalThis.__hostLogMinLevel = {host_log_min_level};"),
    )?;
    runtime.execute_script(
        "ets-runtime:dbproxy-ops.js",
        crate::dbproxy::BOOTSTRAP_SOURCE,
    )?;
    runtime.execute_script(
        "ets-runtime:event-stream.js",
        crate::event_stream::BOOTSTRAP_SOURCE,
    )?;
    runtime.execute_script(
        "ets-runtime:secure-random.js",
        crate::secure_random::BOOTSTRAP_SOURCE,
    )?;
    runtime.execute_script(
        "ets-runtime:http-endpoint.js",
        crate::http_endpoint::BOOTSTRAP_SOURCE,
    )?;
    for &(name, source) in crate::module_native::bootstraps() {
        runtime.execute_script(name.to_string(), source)?;
    }
    runtime.execute_script(
        "ets-runtime:module-native-identity.js",
        format!(
            "Object.defineProperty(globalThis, '__tiangzModuleNativeFingerprint', {{ value: {:?}, writable: false, configurable: false }});",
            crate::module_native::FINGERPRINT,
        ),
    )?;

    Ok(runtime)
}

/// 一次性解析并缓存必需的 JS 全局入口，避免每帧求值脚本。 / Resolves and caches required global JS entrypoints once to avoid per-tick script evaluation.
pub fn load_js_entrypoints(runtime: &mut JsRuntime) -> Result<JsEntrypoints> {
    Ok(JsEntrypoints {
        start_process: get_global_function(runtime, "__etsStartProcess")?,
        stop_process: get_global_function(runtime, "__etsStopProcess")?,
        update: get_global_function(runtime, "__etsUpdateBinary")?,
        dispatch_host_events: get_global_function(runtime, "__etsDispatchHostEvents")?,
        take_released_controls: get_global_function(runtime, "__etsTakeReleasedControlIngress")?,
        begin_hotfix: get_global_function(runtime, "__etsBeginHotfix")?,
        commit_hotfix: get_global_function(runtime, "__etsCommitHotfix")?,
        abort_hotfix: get_global_function(runtime, "__etsAbortHotfix")?,
    })
}

/// 加载并执行一个 ESM 根模块；Model 使用 main，Hotfix generation 使用 side module。 / Loads and evaluates an ESM root; Model is main while Hotfix generations are side modules.
pub fn load_es_module(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    specifier: &ModuleSpecifier,
    main: bool,
) -> Result<()> {
    let _guard = js_event_loop.enter();
    js_event_loop.block_on(async {
        let module_id = if main {
            runtime.load_main_es_module(specifier).await
        } else {
            runtime.load_side_es_module(specifier).await
        }
        .with_context(|| format!("failed to load ES module {specifier}"))?;
        let evaluation = runtime.mod_evaluate(module_id);
        runtime
            .run_event_loop(PollEventLoopOptions::default())
            .await
            .with_context(|| format!("failed to run ES module {specifier}"))?;
        evaluation
            .await
            .with_context(|| format!("failed to evaluate ES module {specifier}"))?;
        Ok(())
    })
}

/// 打开 TS Hotfix 暂存区；调用后只允许加载候选模块，不能投递业务帧。 / Opens TS Hotfix staging; only candidate evaluation is allowed until commit or abort.
pub fn call_js_begin_hotfix(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    entrypoints: &JsEntrypoints,
    manifest_json: &str,
) -> Result<String> {
    let arg = v8_string_arg(runtime, manifest_json)?;
    call_js_function_string(js_event_loop, runtime, &entrypoints.begin_hotfix, &[arg])
}

/// 原子提交已经完成模块求值的 Hotfix 候选。 / Atomically commits a fully evaluated Hotfix candidate.
pub fn call_js_commit_hotfix(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    entrypoints: &JsEntrypoints,
) -> Result<String> {
    call_js_function_string(js_event_loop, runtime, &entrypoints.commit_hotfix, &[])
}

/// 候选加载失败时清空 TS 暂存区，避免污染下一次尝试。 / Clears TS staging after candidate failure so the next attempt starts cleanly.
pub fn call_js_abort_hotfix(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    entrypoints: &JsEntrypoints,
    reason: &str,
) -> Result<String> {
    let arg = v8_string_arg(runtime, reason)?;
    call_js_function_string(js_event_loop, runtime, &entrypoints.abort_hotfix, &[arg])
}

fn get_global_function(
    runtime: &mut JsRuntime,
    function_name: &str,
) -> Result<v8::Global<v8::Function>> {
    deno_core::scope!(scope, runtime);
    let key = v8::String::new(scope, function_name)
        .with_context(|| format!("failed to allocate JS function name: {function_name}"))?;
    let value = scope
        .get_current_context()
        .global(scope)
        .get(scope, key.into())
        .with_context(|| format!("JS entrypoint not found: {function_name}"))?;
    let function = v8::Local::<v8::Function>::try_from(value)
        .map_err(|_| anyhow::anyhow!("JS entrypoint is not a function: {function_name}"))?;
    Ok(v8::Global::new(scope, function))
}

fn v8_string_arg(runtime: &mut JsRuntime, value: &str) -> Result<v8::Global<v8::Value>> {
    deno_core::scope!(scope, runtime);
    let value = v8::String::new(scope, value).context("failed to allocate JS string argument")?;
    let value: v8::Local<v8::Value> = value.into();
    Ok(v8::Global::new(scope, value))
}

fn v8_bool_arg(runtime: &mut JsRuntime, value: bool) -> v8::Global<v8::Value> {
    deno_core::scope!(scope, runtime);
    let value: v8::Local<v8::Value> = v8::Boolean::new(scope, value).into();
    v8::Global::new(scope, value)
}

fn call_js_function_string(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    function: &v8::Global<v8::Function>,
    args: &[v8::Global<v8::Value>],
) -> Result<String> {
    let _guard = js_event_loop.enter();
    #[allow(
        deprecated,
        reason = "deno_core provides this combined call/event-loop helper"
    )]
    let value = js_event_loop
        .block_on(runtime.call_with_args_and_await(function, args))
        .context("failed to call cached JS entrypoint")?;
    deno_core::scope!(scope, runtime);
    let value = value.open(scope);
    let value = value
        .to_string(scope)
        .context("JS entrypoint result cannot be converted to string")?;
    Ok(value.to_rust_string_lossy(scope))
}

/// 启动 TS ProcessRuntime，并返回面向运维的启动信息。 / Starts the TS ProcessRuntime and returns its operator-facing startup message.
pub fn call_js_start_process(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    entrypoints: &JsEntrypoints,
    config_json: &str,
) -> Result<String> {
    validate_global_id_bootstrap(runtime, config_json)?;
    let arg = v8_string_arg(runtime, config_json)?;
    call_js_function_string(js_event_loop, runtime, &entrypoints.start_process, &[arg])
}

/// 拒绝让旧Model静默忽略已启用的号段配置；标记不是对不可信业务代码的沙箱。 / Rejects old Model bundles that ignore range mode; this marker is not a sandbox for untrusted game code.
fn validate_global_id_bootstrap(runtime: &mut JsRuntime, config_json: &str) -> Result<()> {
    let config: serde_json::Value = serde_json::from_str(config_json)?;
    if config
        .pointer("/process/identity/allocation")
        .and_then(|value| value.as_str())
        != Some("dbproxy")
    {
        return Ok(());
    }
    let supported = runtime.execute_script(
        "tiangz:global-id-capability",
        "globalThis.__tiangzGlobalIdRangesVersion === 1",
    )?;
    deno_core::scope!(scope, runtime);
    if !supported.open(scope).boolean_value(scope) {
        anyhow::bail!(
            "DBProxy global id mode requires rebuilt Model with range bootstrap v1; legacy bundles are refused"
        );
    }
    Ok(())
}

/// 启动TS停机并保留Promise；调用方继续投递宿主完成事件，禁止同步等待停止的事件队列。 / Starts TS shutdown and retains its Promise while the caller continues delivering host completions.
pub fn call_js_stop_process(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    entrypoints: &JsEntrypoints,
) -> Result<v8::Global<v8::Value>> {
    let _guard = js_event_loop.enter();
    deno_core::scope!(scope, runtime);
    let function = entrypoints.stop_process.open(scope);
    let receiver = v8::undefined(scope).into();
    let result = function
        .call(scope, receiver, &[])
        .context("failed to begin JS shutdown")?;
    if let Ok(promise) = v8::Local::<v8::Promise>::try_from(result) {
        promise.mark_as_handled();
    }
    Ok(v8::Global::new(scope, result))
}

/// 观察停机结果而不阻塞V8线程；拒绝结果向Watcher报告失败。 / Polls shutdown without blocking V8 and propagates rejection to the Watcher.
pub fn poll_js_stop_process(
    runtime: &mut JsRuntime,
    pending: &v8::Global<v8::Value>,
) -> Result<Option<String>> {
    deno_core::scope!(scope, runtime);
    let value = v8::Local::new(scope, pending);
    let value = if let Ok(promise) = v8::Local::<v8::Promise>::try_from(value) {
        match promise.state() {
            v8::PromiseState::Pending => return Ok(None),
            v8::PromiseState::Rejected => anyhow::bail!(
                "JS shutdown rejected: {}",
                promise.result(scope).to_rust_string_lossy(scope)
            ),
            v8::PromiseState::Fulfilled => promise.result(scope),
        }
    } else {
        value
    };
    Ok(Some(value.to_rust_string_lossy(scope)))
}

/// 将一批打包入站数据传给 TS，Rust 不解码 protobuf。 / Transfers one packed ingress batch into TS without decoding protobuf in Rust.
pub fn call_js_push_host_events(
    runtime: &mut JsRuntime,
    entrypoints: &JsEntrypoints,
    packed_events: HostEventPayload,
) -> Result<()> {
    // JS 未取走或异常退出也要销毁未发布批次；不能遗留在线程本地槽位。 / Drop unpublished batches even when JS never takes them or throws.
    struct ClearPendingBatch;
    impl Drop for ClearPendingBatch {
        fn drop(&mut self) {
            NEXT_HOST_EVENT_BATCH.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }
    let _clear_pending = ClearPendingBatch;
    NEXT_HOST_EVENT_BATCH.with(|slot| {
        *slot.borrow_mut() = Some(packed_events);
    });
    deno_core::scope!(scope, runtime);
    let function = entrypoints.dispatch_host_events.open(scope);
    let receiver = v8::undefined(scope).into();
    function
        .call(scope, receiver, &[])
        .context("failed to push host events to JS")?;
    Ok(())
}

/// 执行一次 TS Update，并解析打包出站批次供传输层扇出。 / Executes one TS update and decodes its packed outbound batches for transport fan-out.
pub fn call_js_update_binary(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
    entrypoints: &JsEntrypoints,
    sample_metrics: bool,
    hotfix_draining: bool,
) -> Result<(String, Vec<BinaryOutboundBatch>)> {
    OUTBOUND_BINARY_BATCHES.with(|slot| slot.borrow_mut().clear());
    let arg = v8_bool_arg(runtime, sample_metrics);
    let draining_arg = v8_bool_arg(runtime, hotfix_draining);
    let metrics_json = call_js_function_string(
        js_event_loop,
        runtime,
        &entrypoints.update,
        &[arg, draining_arg],
    )?;
    release_control_ingress(runtime, entrypoints)?;
    let outbound = OUTBOUND_BINARY_BATCHES.with(|slot| slot.borrow_mut().drain(..).collect());
    Ok((metrics_json, outbound))
}

/// 同步确认只能释放本 isolate 已发布的同质数量槽，错误按既有 Process 监督退出。 / Synchronous acknowledgements release only this isolate's published count slots; invalid values fail the Process through existing supervision.
fn release_control_ingress(runtime: &mut JsRuntime, entrypoints: &JsEntrypoints) -> Result<()> {
    let count = {
        deno_core::scope!(scope, runtime);
        let function = entrypoints.take_released_controls.open(scope);
        let receiver = v8::undefined(scope).into();
        let result = function
            .call(scope, receiver, &[])
            .context("failed to acknowledge control ingress")?;
        v8::Local::<v8::Number>::try_from(result)
            .map_err(|_| anyhow::anyhow!("control ingress acknowledgement must be a number"))?
            .value()
    };
    let state = runtime.op_state();
    let mut state = state.borrow_mut();
    if let Some(published) = state.try_borrow_mut::<PublishedControls>() {
        published.release(count)
    } else if count == 0.0 {
        Ok(())
    } else {
        bail!("control ingress acknowledgement has no isolate owner")
    }
}

/// 有界推进待完成 JS Promise：最多 `HOST_EVENT_LOOP_PUMP_ROUNDS` 轮，未完成的 op 留给后续轮次，绝不在 V8 线程等待。
/// 旧实现用 1ms 超时，只要有未完成 op 就等满预算；Windows 计时精度约 15.6ms，实测每轮约 16ms，期间同进程请求只能排队。
/// 异步结果完成后由 `host_wake` 叫醒主循环，因此不需要在这里等待。
/// Advances pending JS promises for at most `HOST_EVENT_LOOP_PUMP_ROUNDS` polls, leaving unfinished ops for later and never
/// waiting on the V8 thread. The old 1ms timeout waited out its budget whenever an op was pending; with Windows' ~15.6ms
/// timer granularity that measured ~16ms per pump while other requests queued. `host_wake` wakes the loop when results land.
pub fn pump_js_event_loop_once(
    js_event_loop: &tokio::runtime::Runtime,
    runtime: &mut JsRuntime,
) -> Result<()> {
    let _guard = js_event_loop.enter();
    let mut rounds = 1;
    let result = js_event_loop
        .block_on(std::future::poll_fn(|cx| {
            match runtime.poll_event_loop(cx, PollEventLoopOptions::default()) {
                std::task::Poll::Pending if rounds < HOST_EVENT_LOOP_PUMP_ROUNDS => {
                    // 自唤醒：tokio 先运行已就绪任务（含 deno 的 op 推进任务），立即再轮询，不挂起。
                    // Self-wake: tokio runs ready tasks (including deno's op driver) and repolls at once without parking.
                    rounds += 1;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
                std::task::Poll::Pending => std::task::Poll::Ready(Ok(())),
                ready => ready,
            }
        }))
        .map_err(|error| anyhow::Error::from(error).context("failed to pump JS event loop"));
    runtime.v8_isolate().perform_microtask_checkpoint();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v8_creation_without_tokio_context_returns_error_before_isolate_initialization() {
        assert!(Handle::try_current().is_err());
        let error = create_runtime(false, 0)
            .err()
            .expect("missing Tokio context must fail before creating the V8 isolate");
        assert!(error.to_string().contains("Tokio runtime context"));
        assert_eq!(
            tiangz_transport::v8_thread_token::current_v8_isolate_instance(),
            None
        );
    }

    #[test]
    fn host_runtime_registers_v8_thread_token_rejects_overlap_and_increments_on_recreate() {
        use tiangz_transport::v8_thread_token::{
            V8ThreadTokenError, current_v8_isolate_instance, with_v8_op_token, with_v8_thread_token,
        };

        let event_loop = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = event_loop.enter();
        assert_eq!(current_v8_isolate_instance(), None);

        // 1) 预检与正式运行时在同一线程顺序创建：前者 drop 后自动注销，后者获得严格递增的新代次。
        // 1) Sequential preflight and live runtimes on the same thread: drop unregisters the first and increments the next id.
        let preflight_id = {
            let preflight = create_preflight_runtime(0).unwrap();
            let state = preflight.op_state();
            let borrowed = state.borrow();
            let id = with_v8_op_token(&borrowed, |token| token.instance_id()).unwrap();
            assert_eq!(current_v8_isolate_instance(), Some(id));
            // 同一线程存在活动 isolate 时，禁止重叠创建第二个运行时。
            // Overlapping runtime creation on the same thread must fail cleanly without leaking registration.
            let overlap = create_runtime(false, 0)
                .err()
                .expect("overlapping JsRuntime on same thread must be rejected");
            assert!(
                overlap
                    .chain()
                    .any(|cause| cause.to_string().contains("already owns active V8 isolate"))
            );
            assert_eq!(current_v8_isolate_instance(), Some(id));
            id
        };
        assert_eq!(current_v8_isolate_instance(), None);
        assert_eq!(
            with_v8_thread_token(preflight_id, |_| ()),
            Err(V8ThreadTokenError::NotRegistered)
        );

        let live_id = {
            let live = create_runtime(false, 0).unwrap();
            let state = live.op_state();
            let borrowed = state.borrow();
            let id = with_v8_op_token(&borrowed, |token| token.instance_id()).unwrap();
            assert!(id > preflight_id);
            assert_eq!(
                with_v8_thread_token(preflight_id, |_| ()),
                Err(V8ThreadTokenError::InstanceMismatch {
                    expected: preflight_id,
                    actual: id,
                })
            );
            id
        };
        assert!(live_id > preflight_id);
        assert_eq!(current_v8_isolate_instance(), None);
    }

    #[tokio::test]
    async fn v8_scene_submit_rejects_over_budget_before_decoding_or_spawning() {
        let mut runtime = create_runtime(false, 0).unwrap();
        let budget = BufferBudget::new(3);
        HOST_SCENE_BUFFERS.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&budget)));
        let batches = scene_operations::BatchAdmission::new();
        HOST_SCENE_BATCHES.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&batches)));
        runtime.execute_script("test:scene-budget.js", r#"
            let error;
            const invalid = new Uint8Array(21); invalid[0] = 1; invalid[4] = 1; invalid[12] = 4;
            try { globalThis.__hostSubmitSceneOperations(invalid); } catch (value) { error = value; }
            if (!String(error).includes('[scene-overloaded] process outbound byte budget is full')) throw new Error('budget was not checked before decode/spawn: ' + error);
        "#).unwrap();
        assert_eq!(budget.snapshot().used_bytes, 0);
        assert_eq!(budget.snapshot().rejections, 1);
        assert_eq!(batches.snapshot().reserved_slots, 0);
        let admitted = BufferBudget::new(4);
        HOST_SCENE_BUFFERS.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&admitted)));
        runtime.execute_script("test:scene-decode.js", r#"
            let failure;
            try { globalThis.__hostSubmitSceneOperations(new Uint8Array(4)); } catch (value) { failure = value; }
            if (!String(failure).includes('invalid host scene operation count')) throw new Error('invalid packet was not decoded after admission: ' + failure);
        "#).unwrap();
        assert_eq!(admitted.snapshot().used_bytes, 0);
        HOST_SCENE_BUFFERS.with(|slot| *slot.borrow_mut() = None);
        HOST_SCENE_BATCHES.with(|slot| *slot.borrow_mut() = None);
    }

    #[test]
    fn scene_packet_budget_is_shared_by_operations_and_released_on_decode_failure() {
        HOST_SCENE_ROUTES.with(|slot| {
            slot.borrow_mut().push(HostSceneRoute {
                source_name: "source".into(),
                target_name: "target".into(),
                target_ip: "127.0.0.1".into(),
                target_port: 1,
            })
        });
        let mut packet = 2_u32.to_le_bytes().to_vec();
        for _ in 0..2 {
            packet.extend_from_slice(&0_u32.to_le_bytes());
            packet.extend_from_slice(&1_u32.to_le_bytes());
            packet.push(2);
            packet.extend_from_slice(&1000_u32.to_le_bytes());
            packet.extend_from_slice(&2_u32.to_le_bytes());
            packet.extend_from_slice(&[0x4e, 0x21]);
        }
        let budget = BufferBudget::new(packet.len());
        let mut operations =
            decode_packed_scene_operations(reserve_scene_packet(&packet, &budget).unwrap())
                .unwrap();
        assert_eq!(budget.snapshot().used_bytes, packet.len() as u64);
        assert!(
            reserve_scene_packet(&packet, &budget)
                .unwrap_err()
                .to_string()
                .contains("[scene-overloaded]")
        );
        drop(operations.remove(0));
        assert_eq!(budget.snapshot().used_bytes, packet.len() as u64);
        let last = operations[0].frame.clone();
        drop(operations);
        assert_eq!(budget.snapshot().used_bytes, packet.len() as u64);
        drop(last);
        assert_eq!(budget.snapshot().used_bytes, 0);
        assert!(
            decode_packed_scene_operations(reserve_scene_packet(&[0; 4], &budget).unwrap())
                .is_err()
        );
        assert_eq!(budget.snapshot().used_bytes, 0);
        assert!(
            decode_packed_scene_operations(reserve_scene_packet(&packet, &budget).unwrap()).is_ok()
        );
        assert_eq!(budget.snapshot().used_bytes, 0);
        HOST_SCENE_ROUTES.with(|slot| slot.borrow_mut().clear());
    }

    #[tokio::test]
    async fn business_v8_gets_frozen_secure_random_bridge() {
        let mut runtime = create_runtime(false, 0).unwrap();
        runtime
            .execute_script(
                "test:secure-random.js",
                r#"
                const bridge = globalThis.__hostSecureRandom;
                const a = new Uint8Array(32), b = new Uint8Array(32);
                bridge.fill(a); bridge.fill(b);
                if (a.every(v => v === 0) || a.every((v, i) => v === b[i])) throw new Error("not random");
                bridge.fill(new Uint8Array(0));
                let oversized = false;
                try { bridge.fill(new Uint8Array(65537)); } catch { oversized = true; }
                if (!oversized) throw new Error("oversized request accepted");
                globalThis.__hostSecureRandom = null;
                if (globalThis.__hostSecureRandom !== bridge || !Object.isFrozen(bridge)) throw new Error("bridge is mutable");
                try { Deno.core.ops.op_host_secure_random_fill = t => t.fill(0); } catch {}
                const c = new Uint8Array(32);
                bridge.fill(c);
                if (c.every(v => v === 0)) throw new Error("bridge was redirected through Deno.core.ops");
                "#,
            )
            .unwrap();
    }

    #[test]
    fn shutdown_promise_waits_for_host_completion_and_reports_rejection() {
        let event_loop = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = event_loop.enter();
        let mut runtime = create_runtime(false, 0).unwrap();
        runtime.execute_script("test:shutdown.js", r#"
          for (const name of ['__etsStartProcess','__etsUpdateBinary','__etsDispatchHostEvents',
            '__etsBeginHotfix','__etsCommitHotfix','__etsAbortHotfix','__etsInstallGameConfig']) globalThis[name]=()=>'';
          globalThis.__etsStopProcess=()=>new Promise((resolve,reject)=>{globalThis.finishStop=resolve;globalThis.failStop=reject;});
          globalThis.__etsTakeReleasedControlIngress=()=>0;
        "#).unwrap();
        let entrypoints = load_js_entrypoints(&mut runtime).unwrap();
        let pending = call_js_stop_process(&event_loop, &mut runtime, &entrypoints).unwrap();
        pump_js_event_loop_once(&event_loop, &mut runtime).unwrap();
        assert!(
            poll_js_stop_process(&mut runtime, &pending)
                .unwrap()
                .is_none()
        );
        runtime
            .execute_script("test:finish.js", "finishStop('stopped')")
            .unwrap();
        pump_js_event_loop_once(&event_loop, &mut runtime).unwrap();
        assert_eq!(
            poll_js_stop_process(&mut runtime, &pending).unwrap(),
            Some("stopped".into())
        );
        let failed = call_js_stop_process(&event_loop, &mut runtime, &entrypoints).unwrap();
        runtime
            .execute_script("test:fail.js", "failStop(new Error('save failed'))")
            .unwrap();
        pump_js_event_loop_once(&event_loop, &mut runtime).unwrap();
        assert!(
            poll_js_stop_process(&mut runtime, &failed)
                .unwrap_err()
                .to_string()
                .contains("save failed")
        );
    }

    #[tokio::test]
    async fn dbproxy_global_ids_refuse_legacy_model_bootstrap() {
        let mut runtime = create_runtime(false, 0).unwrap();
        let config = r#"{"process":{"identity":{"allocation":"dbproxy"}}}"#;
        validate_global_id_bootstrap(&mut runtime, "{}").unwrap();
        assert!(validate_global_id_bootstrap(&mut runtime, config).is_err());
        runtime
            .execute_script(
                "test:id-capability",
                "globalThis.__tiangzGlobalIdRangesVersion = 0",
            )
            .unwrap();
        assert!(validate_global_id_bootstrap(&mut runtime, config).is_err());
        runtime
            .execute_script(
                "test:id-capability-v1",
                "globalThis.__tiangzGlobalIdRangesVersion = 1",
            )
            .unwrap();
        validate_global_id_bootstrap(&mut runtime, config).unwrap();
    }

    #[test]
    fn console_filters_before_formatting_arguments() {
        let event_loop = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = event_loop.enter();
        let mut runtime = create_runtime(false, 3).unwrap();
        runtime
            .execute_script(
                "test:console-log-filter.js",
                r#"
                let formatted = 0;
                const expensive = { toJSON() { formatted += 1; return "value"; } };
                console.debug("disabled", expensive);
                if (formatted !== 0) throw new Error("disabled console log was formatted");
                "#,
            )
            .unwrap();
    }

    // 有未完成异步 op 时一次推进不能等待计时器：旧实现等满 1ms 预算，Windows 上实测约 16ms/次。
    // A pump must not wait on a timer while an async op is pending: the old 1ms budget measured ~16ms per pump on Windows.
    #[test]
    fn pump_does_not_wait_while_async_op_is_pending() {
        let event_loop = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut runtime = {
            let _guard = event_loop.enter();
            create_runtime(false, 0).unwrap()
        };
        {
            let _guard = event_loop.enter();
            runtime
                .execute_script(
                    "test:pending-host-op.js",
                    "globalThis.__pendingHostOp = __hostSleep(60000);",
                )
                .unwrap();
        }
        let started = std::time::Instant::now();
        for _ in 0..50 {
            pump_js_event_loop_once(&event_loop, &mut runtime).unwrap();
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(30),
            "50 pumps with a pending op took {elapsed:?}"
        );
    }

    #[test]
    fn incremental_event_loop_pump_completes_async_host_ops() {
        let event_loop = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut runtime = {
            let _guard = event_loop.enter();
            create_runtime(false, 0).unwrap()
        };
        {
            let _guard = event_loop.enter();
            runtime
                .execute_script(
                    "test:async-host-op.js",
                    r#"
                    globalThis.__asyncHostOpDone = false;
                    __hostSleep(1).then(() => { globalThis.__asyncHostOpDone = true; });
                    "#,
                )
                .unwrap();
        }
        for _ in 0..20 {
            pump_js_event_loop_once(&event_loop, &mut runtime).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        runtime
            .execute_script(
                "test:async-host-op-result.js",
                r#"if (!globalThis.__asyncHostOpDone) throw new Error("async host op was not pumped");"#,
            )
            .unwrap();
    }

    #[test]
    fn decodes_little_endian_connection_ids() {
        let bytes = [1, 0, 0, 0, 0x78, 0x56, 0x34, 0x12];
        assert_eq!(decode_connection_ids(&bytes).unwrap(), vec![1, 0x1234_5678]);
    }

    #[test]
    fn rejects_invalid_connection_id_buffer() {
        assert!(decode_connection_ids(&[]).is_err());
        assert!(decode_connection_ids(&[1, 2, 3]).is_err());
    }

    #[test]
    fn decodes_packed_outbound_with_shared_backing_bytes() {
        let packed = vec![
            2, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 10, 11, 1, 0, 0, 0, 3, 0,
            0, 0, 3, 0, 0, 0, 20, 21, 22,
        ];
        let batches = decode_packed_outbound(Bytes::from(packed)).unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].connection_ids, vec![1, 2]);
        assert_eq!(&batches[0].frame[..], &[10, 11]);
        assert_eq!(batches[1].connection_ids, vec![3]);
        assert_eq!(&batches[1].frame[..], &[20, 21, 22]);
    }

    #[test]
    fn rejects_truncated_or_trailing_packed_outbound() {
        assert!(decode_packed_outbound(Bytes::from_static(&[1, 0, 0, 0])).is_err());
        assert!(decode_packed_outbound(Bytes::from_static(&[0, 0, 0, 0])).is_err());
        assert!(decode_packed_outbound(Bytes::from_static(&[1, 0, 0, 0, 0])).is_err());
    }
}
