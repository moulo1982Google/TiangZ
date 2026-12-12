# TiangZ AI 项目上下文

> **当前事实文档（精简权威版）**：本文按主题维护 TiangZ 引擎的现行架构、运行时契约、协议与模块边界。历史阶段演进与逐日记录已完整归档至 [AI 项目上下文完整编年归档](../history/ai-context-log.md)。高优先级协作规则见 [AGENTS.md](../../AGENTS.md)，业务实现与验证流程见 [AI 业务开发手册](business-development-manual.md)。
>
> **维护契约**：任何架构、目录边界、数据所有权、协议语义或业务开发流程的设计变更，必须在同一改动中同步更新本文与 [AI 业务开发手册](business-development-manual.md)。

---

## 1. 架构分层与运行时模型

TiangZ 是面向多人在线游戏服务端的 **Rust/Tokio + deno_core/V8 + TypeScript** 运行时，主仓库只承载引擎与跨游戏稳定契约，不再内置具体游戏示例（MMORPG、SLG、Bench 均位于同级 `TiangZ-Examples` 仓库）。

```text
Machine
  -> OS Process（一个 V8 Isolate、一个 TS 业务线程）
      -> EntryScene（配置启动的顶层业务边界，持有端口/协议路由/只读能力集）
          -> Scene（动态地图、副本等业务容器）
              -> Unit / ActorUnit（玩家、怪物、NPC 等消息目标）
                  -> Component / ChildEntity（状态与领域能力）
```

- **Rust/Tokio 与 TypeScript 职责分工**：
  - **Rust/Tokio**（`src/`）：负责 TCP/WebSocket/Auto/KCP 网络监听与连接、增量分帧与外部线协议编解码、跨进程 Inner TCP 多路复用、有界内存背压、宿主 op、健康与崩溃诊断（`process.diagnostics.crash`）、Watcher 持续重启策略（`process.lifecycle.restart.policy: "persistent"`）及 Rust 权威实体数据与 Native Worker 专用计算线程。
  - **TypeScript**（`app/core/`、`app/model/domains/`、各外置游戏模块）：负责 Scene、Actor、Component、Handler、业务编排、状态同步和持久仓储调用。
- **路由与 Mailbox 语义**：
  - 单 Process 可托管多个 `EntryScene`；同进程路由直接进入目标 mailbox，跨进程走 Inner TCP，业务代码不感知本地或远程差异。
  - Actor 通过 `InstanceId` 直接定位并进入自身 mailbox，禁止收到消息后遍历地图查找实体。
  - `ordered` mailbox 跨 `await` 仍保证同一 Scene/Actor 串行执行；`unordered` 允许异步重叠但不获得多线程 CPU 并行。会 `await` DBProxy 或远端 Host 的高并发 Scene 应使用 `unordered` mailbox 配合 `scene.Locks.RunExclusive`（按账号/领主等键串行），避免控制面注册与心跳排队超时。
  - 宿主异步 op 完成后先发送 `oneshot` 再调用 `host_wake` 唤醒空闲主循环，Update 后存在在途异步任务时补跑微任务再取回包，消除空闲 Process 额外等待 1 个 idle tick 的延迟（见 [异步结果唤醒](../design/async-result-wake.md)）。
- **有界容量与背压基线**：
  - 连接写队列与在途 Inner 包共享出站 `BufferBudget`；已解码入站帧走独立入站预算；Host 入站打包单批上限 `64 MiB`；远程未提交批次上限 `65536` 操作 / `64 MiB`。
  - 本地 `EntryScene` 与 `Actor` mailbox 均为每目标 `4096` / 每 `ProcessHost` `16384`；`scene.Tasks.Spawn` 为每 Scope `256` / 每 `ProcessHost` `4096`，过载同步抛出 `RpcError(SystemErrCode.SceneOverloaded)`。
  - Process 停机持有独立 Isolate 级预留期限句柄，与普通调用及远程批次隔离。
- **能力归属与外置游戏模块**：
  - `app/core` 仅承载通用运行时语义；`app/model/domains` 提供跨游戏稳定领域契约（`action`、`buff`、`currency`、`item`、`numeric`、`quest`、`reward`）；AOI、MapHost、NavMesh、怪物、NPC、技能与地图空间规则留在具体游戏模块（见 [能力归属表](../design/capability-ownership.md)）。
  - 宿主默认且唯一支持 `--host-profile modules`，`app/model/public.ts` 不导出游戏业务类型。外置模块通过 `tiangz.module.json`、`defineGameModule`、Stable 入口、只读 `RuntimeDataPackRegistry` 及 Factory 边界的同步 `entityExtensionHandler`/`applyEntityExtensions` 接入，完整契约见 [外置游戏模块](../design/external-game-modules.md)。

---

## 2. Model / Hotfix 硬边界与 Stable Core API

- **不可热更的 Model 层**：随 Process 启动加载一次，运行期不提供 Model reload API。承载实例字段、构造函数、继承关系、状态默认值、Scene/Entity/Component 身份、公开 System 签名、协议、空间模式与 Native schema；任何变更必须完整构建并重启 Process，不设计在线字段 migration 旁路。
- **可热更的 Hotfix 层**：只承载方法实现与 Handler 绑定。`@hotfixFor`、`@systemFor`、`@rpcHandler`、`@messageHandler`、`@sessionRpcHandler`、`@unitRpcHandler`、`@entityExtensionHandler` 等行为类禁止声明实例字段、构造函数、静态初始化块或任何 ES `#private` 成员（规则 `tiangz.hotfix.private-identifier`，因热更仅复制 `prototype` 描述符，私有品牌槽在既有 Model 实例上必报运行期错）。
- **Hotfix 与 Luban 配置联合原子发布**：
  - `build:hotfix` / `build:game-config` 输出含 `modelFingerprint`、`gameConfigHash`、`releaseId` 的完整配对候选；热更不改变协议锁、Stable Core API、Native schema 或 Model 源码指纹，不兼容时强制拒绝。
  - 在线切换在独立 OS 线程（`"hotfix-preflight"`）预检后进入主动短暂停窗口（`process.lifecycle.hotfixReloadTimeoutMs` 默认 `3000ms`，内部请求暂存上限 `128`），等待在途异步任务、Timer 回调、Native Worker 与 V8 交付排空后帧间原子提交，超时或失败自动回滚旧版（见 [TypeScript 热更设计](../design/typescript-hot-reload.md)）。
- **Stable Core API 与依赖方向**：
  - `app/core/public.ts` 与 `app/core/public-api.lock.json`（`schemaVersion: 3`，锁定 **236 个 Stable exports** 及完整可达 `.d.ts` 声明图）构成唯一 Stable API 边界；其余 `app/core/*` 路径默认为 Internal。
  - Hotfix 代码只允许通过 `#tiangz/model`（及显式声明依赖的 `#tiangz/modules/<id>`）导入稳定类型，禁止深层导入 `app/core` 或 `app/model`；Model 代码只允许从 `app/core/public.ts`（`#tiangz/core`）导入 Core 能力。
- **全仓静态门禁与 FFI 安全契约**：
  - `Cargo.toml` 强制 `[lints.rust]`（`unsafe_code = "deny"`、`unsafe_op_in_unsafe_fn = "deny"`）与 `[lints.clippy]`（`undocumented_unsafe_blocks = "deny"`、`missing_safety_doc = "deny"`），仅在真实 FFI/OS 边界局部 `#[allow(unsafe_code)]` 并配双语 `// SAFETY:`。
  - `tsconfig.json` 强制 `strict`、`isolatedModules`、`noImplicitOverride`、`noFallthroughCasesInSwitch`、`noImplicitReturns`（有意不启用 `verbatimModuleSyntax` 以保持声明锁与下游模块兼容）。
  - `src/kcp_wire.rs`（`tiangz_transport::kcp_wire`）的 `read_u32`/`read_u64` 返回 `Option` 防越界 panic；`src/kcp.rs` 使用 `Box::into_raw` + `NonNull` 脱离 `noalias` 并在 `Drop` 先 `ikcp_release` 再回收；`src/native/navmesh_shim.cpp` 全部 `extern "C"` 入口 `try/catch`、`set_error` 无堆分配 `noexcept` 且寻路用栈数组 `corridor[256]` 零堆分配。

---

## 3. 协议、线帧、异常隔离与状态同步契约

- **标准网络帧与 `rpcId`**：
  - 默认线帧固定为 `[length: u32 BE][msgcode: u16 BE][protobuf payload]`，`MAX_SCENE_FRAME_LEN = 1 MiB`。
  - `rpcId` 属于 `IRequest`/`IResponse` protobuf payload（field 90），不属于公共帧头；业务只使用生成的 descriptor 和强类型 Client，不手写 msgcode 或编解码。
- **Core 保留内部信封（`InternalFrameMsgCode`）**：
  - 定义于 `app/core/process/InternalFrameProtocol.ts` 与 `src/transport.rs`，业务 `.proto` 禁止占用：
    - `ResourceLease = 29995`：跨机资源租约版本化信封（v1 固定头 28B + 4 段 UTF-8 身份字段 + 内嵌帧）。
    - `Trace = 29996`：分布式追踪上下文信封（固定头 27B：`msgcode 2 + traceId 16 + spanId 8 + flags 1`）。
    - `ActorLocationBatch = 29997`：单向批量路由信封（固定头 6B + 每条目 20B 头）。
    - `ActorLocation = 29999`：单帧 Actor 路由信封（固定头 **22 字节**：`msgcode 2 + instanceId 8 + rpcId 4 + fenceToken 8`；Rust `14` 字节仅为路由前缀）。
- **1 MiB 信封边界与有序 Mailbox 单帧隔离**：
  - 当外部发送 `(1 MiB - 22B .. 1 MiB]` 的单向 `actor-location` 帧时，追加 **22 字节** `ActorLocation` 信封头后将超过 `MAX_SCENE_FRAME_LEN (1 MiB)`。`EntryScene.dispatchActorLocationFrame` 捕获包装与发送中的同步异常：对 `SystemErrCode.SceneOverloaded (1011)` 继续抛出以保持过载断链语义，其余同步错误走 `reportSystemError` 并返回 `undefined`，消除远程单帧拖垮 V8 线程的 DoS 向量。
  - `EntryScene.drainOrdered` 在 `started === true`（已通过准入）后隔离单帧同步异常，释放准入、计入帧预算、记录 `ordered handler failed` 并继续排空后续帧；`finishActorTransfer` 逐帧隔离回放失败；`BroadcastHub` 用显式 `succeeded` 布尔标志、双参 `.then(onOk, onErr)`、迭代排空防爆栈及多子批 `Promise.allSettled` 保序释放 `inFlight`；`EntityTransfer` 对 `Rollback` 强制同步校验且失败项保留 `rollbackFailed` 阻断迟到 `Commit`/`Prepare`。
- **内外协议身份隔离与错误码空间**：
  - 客户端 C 协议严禁复用于进程间 Inner RPC；即使 payload 相同也必须声明模块 S 协议生成内部 descriptor，不得放宽 `validate_frame_access`。
  - 系统错误码 `SystemErrCode` 位于 `< 10000`（`0` 成功、`1001..1016` 帧/解码/路由/过载/Location、`1017` `ActorLocationFenceRejected`、`1018` `ResourceLeaseFenceRejected`、`1019` `CapabilityUnsupported`）；业务错误码从 `10000` 起分配。
- **状态复制与广播语义**：
  - `Snapshot` 用于进入、重连与主动全量同步；`Delta`/`latest`（`defineLatestBroadcast`）仅用于相同稳定 key 可覆盖状态；`Event`/`event`（`defineEventBroadcast`）用于技能、道具、掉落等不可静默覆盖的事实。
  - `Audience`（发给谁）与 `BroadcastDescriptor`（如何排队与合并）严格解耦，不得耦合。

---

## 4. TimerSystem 物理堆摘除与时间调度（v0.8）

`app/core/runtime/TimerSystem.ts` 在 v0.8 完成了索引最小堆的物理摘除与在途生命周期收口：

- **物理摘除与调用顺序**：每个 `TimerEntry` 维护精确 `heapIndex`；`TimerSystem.Cancel(timerId, reason, notify)` 严格先从活动 `timers` Map 删除、通过 `removeAt(this.heap, timer.heapIndex)` 物理摘除堆节点并清空 `callback` 与 `onCancelled` 引用，再至多调用一次 `onCancelled`。长延迟定时器取消后不再滞留堆节点或闭包内存。
- **冻结到期快照与浮点周期防重触**：`__update(now)` 先将所有 `dueTime <= now` 节点弹出并冻结为本轮列表，逐项派发前二次校验 `this.timers.get(timer.id) === timer`（支持回调中取消同轮后续定时器，新建零延迟定时器留待下一轮）；重复定时器按 `missed` 跳过过期周期并修正浮点减法边界，保证下次到期严格晚于 `now`。
- **在途排空计数（`InFlightCount`）**：`TimerSystem.InFlightCount` 统计全部已触发但尚未完成的同步/异步回调与取消通知（含已入队尚未执行完的 Actor 回调）；销毁所有者不会提前清零该计数，确保 Hotfix 排空屏障等待真实完成。
- **`OnDestroy` 语义**：进程销毁调用 `TimerSystem.OnDestroy()` 时，仅重置 `heapIndex = -1`、清空 `callback`/`onCancelled` 引用并清空 `timers` Map 与堆数组，**不触发** `onCancelled`。
- **业务时间等待硬约束**：游戏业务严禁 `await sleep/delay/TimerSystem.WaitAsync` 或任何原生 timer / Promise 包装（短延迟、零延迟无例外，工具链报错 `tiangz.timer.time-wait-forbidden`）；所有延迟、倒计时、到期与周期逻辑必须经由所有者 `NewOnceTimer`/`NewRepeatedTimer` 方法名回调实现（见 [时间调度模式](../patterns/timer-update-and-action.md)）。

---

## 5. Native Worker v2 二进制 ABI 与 `V8ThreadToken<'op>`（v0.8）

### 5.1 Native Worker v2 二进制 ABI（`src/native_worker.rs`）

在保留旧字符串入口 `op_native_worker_call`（`maxOutputBytes` 同时约束成功与业务错误 UTF-8 字节，超限替换固定诊断）100% 兼容的前提下，v0.8 新增高性能二进制 v2 异步计算契约：

- **Deno Host Ops**：
  - `op_native_worker_submit_binary(name, input: Uint8Array) -> TaskHandle`：同步准入并返回 `{ hostInstanceId, workerId, slotIndex, slotGeneration }`；定长槽位代次触达 `max_slot_generation`（默认 `u32::MAX`）后永久退役，杜绝旧句柄误取消新任务。
  - `op_native_worker_await_binary(handle) -> Promise<Uint8Array>`：等待并取回二进制响应帧。
  - `op_native_worker_cancel_binary(handle) -> "removed" | "requested" | "tooLate"`：发起三态撤单。
  - `op_native_worker_release_binary(handle) -> boolean`：主动放弃句柄（若仍排队会触发撤单并归还交付预算）。
  - 共享 `op_native_worker_drain(name)` 与 `op_native_worker_stats(name)`。
- **12 字节小端 v2 帧头与 22 字节黄金向量**：
  - 布局：`[version: u16 LE (=2)][flags: u16 LE (0=request, 1=response)][op_id: u32 LE][payload_bytes: u32 LE][payload]`；解码器强制校验版本、方向、`op_id`、乘法溢出与精确总长（拒绝截断与尾随字节）。
  - 22 字节黄金向量（`opId = 7`, `count = 2`, `data = [0xAA, 0xBB]`）：`02 00 00 00 07 00 00 00 0A 00 00 00 02 00 00 00 02 00 00 00 AA BB`。
- **三态撤单语义（`CancelAck`）**：
  - `Removed`（`"removed"`）：任务尚在 `Queued` 队列，锁内立即摘链结算槽位、锁外释放输入载荷与输入预算，**零执行**计算闭包并向等待者返回 `[CANCELLED]`。
  - `Requested`（`"requested"`）：任务已进入 `Running`，仅置位共享协作取消标志（`WorkerContext::is_cancelled()`），业务在检查点响应退出，宿主不强制杀线程。
  - `TooLate`（`"tooLate"`）：槽位空闲/退役、已结算或句柄身份/代次不匹配。
- **两级 RAII 预算与按原 Worker 精准交付归还**：
  - 进程共享默认预算 `ProcessBudgetConfig`：`max_in_flight_bytes = 64 MiB`、`max_pending_deliveries = 16384`（每条交付另计 `DELIVERY_FIXED_OVERHEAD_BYTES = 64` 字节），同时叠加单 Worker 配额。
  - 输入在 V8 线程先预留后复制，闭包消费完或排队撤单后立即释放；输出在执行计算前先按 `max_output_bytes` 预留（不足则不调用闭包直接 `[OUTPUT_TOO_LARGE]`），合法输出后立即调用 `OutputByteLease::shrink_to(output.len())` 退还差额。
  - `GuardedBinaryDelivery`（携带绑定 `worker_idx` 的 `DeliveredBudgetGuard`，含 `DeliveryLease`、`OutputByteLease`、`UndeliveredToken`）与 `GuardedTextDelivery`（携带 `UndeliveredToken`）在 `ToV8::to_v8` 真正交付 V8 后（或运行时销毁 Drop 时）精确归还到原 Worker，杜绝多 Worker 交错完成导致的预算错配。
- **无重叠在途分项与不可逆 `drain`**：
  - `PendingWorkBreakdown`（配合 `UndeliveredToken` RAII）无重叠拆分五项：`queued`、`running`、`awaiting_delivery`、`active_drains`、`stopping_threads`。
  - `drain` 不可逆（先关准入再等待 `pending == 0` 与 OS 线程退出），并影响同一 Process 中共用该 Worker 的全部 Scene；`JobGuard` 与 `WorkerExitGuard` 双重守护保证二次 panic 退栈也能排空队列并唤醒 `host_wake` 与 `changed`，避免热更或停机死等（详见 [模块 Native 专用计算线程](../design/native-workers.md)）。

### 5.2 `V8ThreadToken<'op>` 与单一 `tiangz_transport` 收敛（`src/v8_thread_token.rs`）

- **单一库 crate 收敛**：`V8ThreadToken`、全局活动 isolate 表（`ACTIVE_ISOLATES`）、单调代次分配器与 TLS 槽统一定义于唯一库 crate `tiangz_transport`（`src/transport_lib.rs`），宿主二进制与所有外置模块 Native crate 共享同一符号，杜绝多份静态表导致隔离失效。
- **编译期与运行期双重守卫**：
  - `V8ThreadToken<'op>` 内含 `PhantomData<(Cell<&'op ()>, Rc<()>)>`，强制 `!Send + !Sync`、封闭构造与不变 `'op`（配套 `compile_fail` doctest）；同步 op 经 `with_v8_op_token(&OpState, |token| ...)` 校验 `ThreadId` 与活动实例代次后借出凭证（可 `reborrow()`）。
  - `V8IsolateBinding`（持有 `!Send + !Sync` 的 `V8IsolateOwnerGuard`）随 `JsRuntime` 创建存入 `OpState`，Drop 按精确 `V8IsolateInstanceId` 注销；同线程重叠登记返回 `AlreadyRegistered`，跨线程返回 `WrongThread`。
  - `V8ThreadLocalCell<T>`（`const fn new()`）强制所有读写传入 `&V8ThreadToken<'_>` 并执行 `token.verify()`，检测重入借用（`ReentrantBorrow`）并按 `V8IsolateInstanceId` 隔离数据，同线程重建 isolate 自动丢弃旧代残留。
  - `EntityWritebackGuard` 用于异步 Worker 回到 V8 线程写回权威实体前核对句柄代次与业务版本，区分 `HandleGenerationMismatch` 与 `BusinessVersionMismatch`。
  - Preflight Isolate 边界：启动预检（`create_preflight_runtime`）置于显式作用域块内并在主 `create_runtime` 前析构；运行期热更预检始终在独立 `"hotfix-preflight"` OS 线程运行（详见 [Rust 权威实体数据](../design/native-entity-storage.md#v8-线程所有权与-v8threadtokenv08)）。

---

## 6. 跨机资源租约栅栏、Gate 就绪屏障与只读能力声明（v0.8）

定义于 `app/core/process/ResourceLeaseFence.ts`、`app/core/process/InternalFrameProtocol.ts`、`app/core/process/EntryScene.ts` 与 `src/transport.rs`：

- **`ResourceLease (29995)` v1 精确信封**：
  - 固定头 **28 字节**：`msgCode u16 BE (29995)` + `version u8 (=1)` + `flags u8 (=0)` + `authorityEra u64 LE (1..=i64::MAX)` + `epoch u64 LE (1..=i64::MAX)` + 4×`u16 BE` UTF-8 长度（`tenantId <= 64B`、`resourceType <= 128B`、`resourceId <= 256B`、`ownerInstance <= 256B`，均非空非空白不含 `\0`）+ 4 段 UTF-8 文本 + 内嵌帧（`>= 2B`，整帧上限 `1 MiB`）。
  - 嵌套守卫：与 `Trace (29996)` 最多叠放 **2 层**（`MAX_INNER_ENVELOPE_LAYERS = 2`），单帧禁止重复嵌套 `ResourceLease`（`seen_resource_lease`）或重复嵌套 `Trace`。Rust 与 TS Inner TCP 在路由与指标采样前自动校验解包，并保留内层 `ActorLocation (29999)` 与 protobuf field 90 `rpcId` 多路复用。
- **错误码与拒绝降级契约**：
  - `SystemErrCode.ResourceLeaseFenceRejected (1018)`：旧 `authorityEra`、旧 `epoch`、同代 `ownerInstance` 冲突、试图回退本地单调下界，或启用 `requireInstalledFloor: true` 时缺下界（入站早拒、Actor mailbox 入口、`requireResourceLease` 异步二次核验与 Gate 出站过滤统一遵循）。
  - `SystemErrCode.CapabilityUnsupported (1019)`：目标节点或 Gate 未声明 `resourceLeaseFenceV1` 时显式拒绝，严禁静默降级。
- **`ResourceEpochFenceTable` 容量与清理边界**：
  - 每个 `EntryScene`、Gate 或目录组件独占实例（禁止全局可变单例）。因单调下界用于防脑裂，严禁按 TTL 淘汰；内存增长上界 = Scene 生命期内曾受保护的不同 `(tenantId, resourceType, resourceId)` 资源数 + `tenantEraFloors` 中不同 `tenantId` 数。
  - 备份恢复调用 `AdvanceAuthorityEra(tenantId, newAuthorityEra)`（`EntryScene.advanceResourceAuthorityEra`）推进租户 `authorityEra` 下界并同步删除已被支配的旧代 `floors`（`authorityEra < newAuthorityEra`），返回清理数且判定语义不变。
  - 彻底退役且确认无同代竞争者的资源可显式调用 `ForgetFloor(key)` 删除单条 `floors` 记录，绝不削弱或回退 `tenantEraFloors`。
- **Gate 就绪屏障与已提交业务事实**：
  - `EntryScene.installGateLeaseFloor(credential)` 原子安装下界并清空 TS 侧 `#outboundReliable`/`#outboundLatest` 中该资源的旧代可覆盖下行，返回 `GateLeaseFloorReadyReceipt { ..., drainedStaleOutboundCount, ready: true }`；`drainOutbound()` 写出前再次复核。
  - **边界**：`ready: true` 保证 TS 队列已完成清洗，后续旧代可覆盖下行不再离开 Scene；但调用前已交接给 Rust `ConnectionWriter`/`OutboundSpills` 的至多一批残留帧不撤回，由客户端按地图/资源代次丢弃兜底。
  - 携带 `GateEgressLeaseTag.committedFactEventId` 的已提交持久事实（`sendClientFrameWithLease` / `sendClientFrameManyWithLease`）在同 `authorityEra` 接管期间不被覆盖拦截（仍拒旧 `authorityEra`），并由上限 **`16384`**（`EntryScene.MAX_DELIVERED_COMMITTED_FACT_IDS`）的 FIFO 集合有界去重。
- **构造期只读能力声明**：`EntrySceneOptions.runtimeCapabilities` 仅在构造时设置（默认 `["resourceLeaseFenceV1"]`），运行期不可修改，仅提供 `getRuntimeCapabilities()` / `hasRuntimeCapability()` 只读查询（详见 [配置与协议参考](../reference/config-and-protocol.md#core-保留内部信封internalframemsgcode) 与 [RPC 与 Actor 正确性](../reference/rpc-actor-correctness.md#跨机资源租约栅栏gate-就绪屏障与只读能力声明)）。

---

## 7. 端点级外部线协议编解码器（`externalWireCodec`，v0.8）

外部 Scene listener 支持冷配置 `externalWireCodec`（`src/config.rs`、`src/external_wire_codec.rs`），缺省为 `tiangz-v1` v1 既有零拷贝路径，保持全部既有配置与四端 SDK 100% 兼容；变更须重启 Process：

| `codecId` | 支持传输 | TCP 外层分帧 | 广播复用 | 线格式要点 |
|---|---|---|---|---|
| `tiangz-v1` | `auto`/`tcp`/`websocket`/`kcp` | 标准 4B BE 长度头 | 是 | 默认零拷贝透传 `[msgcode: u16 BE][protobuf]` |
| `external-envelope-v1` | `auto`/`tcp`/`websocket`/`kcp` | 标准 4B BE 长度头 | 是 | 6B 头 `"XE"` + `ver=1` + `flags`（`0x01` 外部 64 位 RPC ID / `0x02` 零游程展开）+ `u16 LE msgcode` |
| `custom-tcp-frame-v1` | **仅 `outer/tcp`** | 自定义增量分帧（无 4B BE 头） | 是 | 10B 头 `"TZCF"` + `ver=1` + `flags` + `u32 LE body_len` + `u16 LE msgcode` |
| `session-stateful-v1` | `auto`/`tcp`/`websocket`/`kcp` | 标准 4B BE 长度头 | **否** | 14B 头 `"XS"` + `session_tag`/`seq` XOR 掩码（仅允许 `0x01`） |

- **安全与访问边界**：`audience=inner` 启动期禁止配置非默认 codec 且运行期永远绕过；启用 `custom-tcp-frame-v1` 强制 `audience=outer` 且 `protocol=tcp`；增量分帧器强制 `consumed > 0`、`maxPartialFrameBytes`、仅在完整帧边界重置的 `partialFrameTimeoutMs`（不随滴灌续期）及 `BufferBudget` 实时记账；解码产出标准内部帧后仍走 `validate_frame_access(External)` 与 `validate_outer_msgcode`。
- **关联表与广播缓存**：`RpcCorrelationTable` 绑定连接 `session_generation`，有界管理 `maxPendingRpcs`/`pendingRpcTimeoutMs`、剥离并防偷带 field 90，迟到回复返回 `DropExpiredRpc` 静默丢弃；`BroadcastEncodeCache` 仅在多收件人、无 `rpcId`、`shareable_broadcast_encoding == true` 且指纹一致时复用编码并持有出站预算（`session-stateful-v1` 永不复用）。详见 [传输协议与 I/O Backend](../reference/transport-backend.md#端点级外部线协议编解码器externalwirecodec)。

---

## 8. 仓库布局、依赖基线与权威参考入口

### 8.1 版本与工具链基线

- **引擎正式基线**：`0.8.1`（2026-12-12，`package.json` / `Cargo.toml`，替代已推送但未发布 GitHub Release 的 `v0.8.0` 标签，发布说明见 [RELEASE-v0.8.1.md](../releases/RELEASE-v0.8.1.md)，Stable Core API 锁 236 个导出，签名 `20a21ac5b59a`）；完整落地上述 `v0.8` 全部运行时、协议与文档门禁能力，并将 `verify:doc-links`（拦截 `[gitignored-target]`）与真实宿主测试 `tests/runtime/external_wire_codec_client_roundtrip.spec.ts`（独立于纯 Node `tests/**/*.test.ts`）纳入正式门禁。
- **核心依赖锁定**：Rust `deno_core = 0.412`、`serde_json = 1.0.157`（修复 `RUSTSEC-2026-0649`/`0650`）；DBProxy 客户端（`tiangz-dbproxy-{client,core,protocol}`）与 `@tiangz/dbproxy-sdk` 固定套件 tag `v0.8.1`（`a4221f8`，替代未发布 GitHub Release 的 `v0.8.0` 标签，引入迁移 `018`–`020`、`producer_watermark_v1`、`lease_fencing_v1` 与冷热归档存储 API，无 DOWN 迁移禁止直接降级回 `0.7.x`）；`@tiangz/native-language-core = v0.18.0`（`0ebf292`）；`@tiangz/developer-tools-core = v0.16.6`；Node `24.x` / npm `11.x` / TypeScript `6.0` / Vitest `5.0` / esbuild `0.28`。
- **明确暂缓方向**：Wasm 与 Rhai 仅作未来候选，当前不接入、不建兼容层；跨机器多 Process 热更尚无分布式 Prepare/Commit；客户端自动容量推荐未纳入 Core。

### 8.2 主仓库目录所有权

| 路径 | 职责与所有权 |
|---|---|
| `src/` | Rust/Tokio 运行时、网络、背压、KCP、Native Worker、`tiangz_transport`（`src/transport_lib.rs`）与宿主入口 |
| `app/core/` | TypeScript 运行时核心；`app/core/public.ts` 与 `public-api.lock.json`（236 Stable exports）定义 Stable 边界 |
| `app/model/domains/` | 跨游戏稳定领域契约（`action/buff/currency/item/numeric/quest/reward`） |
| `app/model/public.ts` / `app/hotfix/main.ts` | 纯模块宿主 Stable 导出与最小宿主入口（不装配具体游戏业务） |
| `client_sdk/` | 四端官方客户端 SDK：`typescript/`、`csharp/`、`cpp/`、`godot/` |
| `proto/` / `app/generated/` / `src/generated/` | 主工程基础协议锁与自动生成物（永远不手工修改） |
| `tools/` / `tests/` | 代码生成、边界检查、AI 助手构建、测试矩阵（`check`/`quick`/`full`）与单元/回归套件 |
| `modules/` | 构建期发现的外置游戏模块安装点（游戏模块源码留在独立仓库或同级 `TiangZ-Examples`） |
| `docs/` | 教程、领域模式、API/协议参考、专题设计、发布记录与 `docs/history/` 历史归档 |

### 8.3 权威参考入口

- [AI 业务开发手册](business-development-manual.md) · [AI 技能开发约束](skill-development-contract.md) · [三端 AI 助手交付说明](assistant-packages.md)
- [能力归属表](../design/capability-ownership.md) · [运行时维护者指南](../design/maintainer-guide.md) · [外置游戏模块](../design/external-game-modules.md) · [地图空间契约](../design/spatial-world.md)
- [配置与协议参考](../reference/config-and-protocol.md) · [传输协议与 I/O Backend](../reference/transport-backend.md) · [Core API 参考](../reference/core-api.md) · [RPC 与 Actor 正确性](../reference/rpc-actor-correctness.md) · [公共 API 与版本稳定性](../reference/api-stability.md) · [常用命令参考](../reference/commands.md)
- [Rust 权威实体数据（含 `V8ThreadToken`）](../design/native-entity-storage.md) · [模块 Native 专用计算线程](../design/native-workers.md) · [TypeScript 热更设计](../design/typescript-hot-reload.md)
- [历史编年上下文归档](../history/ai-context-log.md) · [历史归档索引](../history/README.md)
