# TiangZ AI 业务开发手册

> **当前事实文档（精简权威版）**：本文按主题维护 TiangZ 的业务开发流程、硬约束、v0.8 接入指南、验证矩阵与高频失败教训。完整历史编年日志已归档至 [AI 业务开发手册完整编年归档](../history/ai-business-manual-log.md)。架构契约见 [AI 项目上下文](project-context.md)，高优先级入口规则见 [AGENTS.md](../../AGENTS.md)，跨仓库便携规则总表见 [AI 技能开发约束](skill-development-contract.md)。
>
> **维护契约**：任何架构、目录边界、数据所有权、协议语义或业务开发流程的设计变更，必须在同一改动中同步更新本文与 [AI 项目上下文](project-context.md)。

---

## 1. 开工前自检与能力归属清单

1. **保留现场**：先执行 `git status --short`，不得擅自还原、删除或覆盖用户已有修改、未跟踪文件或本地配置；若用户说“讨论”“先看”或“先别改”，只检查不修改。
2. **需求分类**：明确改动属于业务模块、协议、游戏配置、客户端 SDK、框架 Core、Rust Runtime、生成器还是性能工具；新游戏应通过 `npm run project:create` 在独立工程开发，不在主仓库 `app/` 目录新增游戏代码。
3. **归属先行**：任何玩法或领域需求，先查 [领域设计模式总览](../patterns/README.md) 与 [能力归属表](../design/capability-ownership.md)，明确唯一所有者、Entity 形态、生命周期、Audience、同步语义与持久化归属，再查找 `app/model/domains/` 中稳定契约及目标游戏模块中最接近的样例。
4. **默认修改边界**：

| 路径 | 职责 | 业务需求默认是否修改 |
|---|---|---|
| 独立游戏工程 / 外置模块 `src/model` | 不可热更的 Scene、Entity、Component 状态与适配器 | 需要新增字段、类型、构造或组件形状时；改后重建重启 |
| 模块 `src/hotfix` | 可热更的 Handler、System 与领域方法实现 | 普通服务端行为需求默认修改；主工程 `app/hotfix/main.ts` 仅保留宿主入口 |
| 模块 `proto/` / `game_config/` | 模块自有协议锁与 Luban 游戏配置 | 新增消息或表结构时；不写入主工程 `proto/` |
| 模块 `native/` / `rust/` | 模块自有 Rust 权威数据原型与 Native Worker | 仅在性能/批量收益明确且用户同意后扩展；改后重建重启 |
| `app/model/domains/` | 跨游戏稳定领域契约 | 仅在多领域稳定语义经验证后才扩展 |
| `app/core/`、`src/`、`tools/` | TypeScript 框架、Rust Runtime 与工具链 | 默认不修改；能用现有能力表达时绝不新增 Core 抽象或 Rust 特例 |
| `app/generated/`、`src/generated/`、各客户端 `Generated` | 自动生成物 | **永远不手工修改**，改输入源后执行对应 codegen |

---

## 2. 业务代码形状、硬约束与持久化接入

### 2.1 调用链与生命周期

```text
协议 Handler（薄适配：校验与参数转换）
  -> Unit / Scene 领域方法（功能胶水）
      -> 一个或多个 Component（状态与领域能力）
```

- **简洁组合**：一个协议入口对应一个独立 Handler 文件（小型 `EntryScene` 可用方法装饰器）；Handler 可协调多个 Component，不新增只转发一次调用的 `Sink`、`Delegate`、`Manager` 或事件中转层。
- **Factory 与同步 `Awake`**：在 Factory 中调用 `AddComponent` 确定能力，数据库、RPC 等异步初始化由 Factory 在发布 Entity 前显式 `await`；`Awake` 必须严格同步，运行时用 `GetComponent` 访问必需能力。
- **Model vs Hotfix 禁区**：
  - Model 承载字段、构造、继承、身份与默认值（Developer Tools 禁止长期状态中出现显式 `any`、可选字段、基本类型与 `undefined` 联合、跨基本类型联合、`delete` 属性或 `as any` 赋值）；任何 Model 变动须完整构建并重启 Process。
  - Hotfix 行为类（`@hotfixFor`、`@systemFor`、`@rpcHandler`、`@messageHandler`、`@sessionRpcHandler`、`@unitRpcHandler`、`@entityExtensionHandler`）严禁声明实例字段、构造函数、静态初始化块或任何 ES `#private` 成员（规则 `tiangz.hotfix.private-identifier`，由 `tools/hotfix_class_rules.mjs` 与 `npm run verify:hotfix-boundary` 拦截）。
  - Hotfix 与 Luban 配置成对原子发布（`build:hotfix` / `build:game-config` 生成含 `releaseId`、`modelFingerprint`、`gameConfigHash` 的联合候选）；本地迭代用 `npm run dev` / `npm run dev:debug`，生产发布先原子分发候选再按 `npm run hotfix -- plan|apply|status|rollback` 操作（鉴权令牌仅放环境变量，不入日志）。
- **状态所有权与日志注释**：
  - 业务状态必须归属 Scene、Actor 或 Component，禁止模块级可变变量或全局单例。
  - 日志统一使用 `scene.logger` 或注入的 `Logger`（附带 `process/scene/mapId/unitId` 等字段），禁止新增 `console.log`。
  - 手写 `app/core`、`app/model`、`app/hotfix` 与 `src` 的公共/生命周期函数注释必须**中文在前、英文在后**（见 [代码注释约定](../reference/coding-conventions.md)），重点说明副作用、顺序、所有权与错误语义。

### 2.2 时间调度、Mailbox 与同步语义硬约束

- **严禁业务 `await` 时间**：游戏业务代码严禁调用 `await sleep`、`delay`、`TimerSystem.WaitAsync`、原生 `setTimeout` 或任何定时器 Promise / `.then` 包装（短延迟、零延迟无例外，构建与插件统一报 `tiangz.timer.time-wait-forbidden`）。所有延迟、倒计时、到期与周期任务必须拆分为“开始 / 到期 / 取消 / 恢复”，状态与截止时间存 Model，行为经所有者 `NewOnceTimer` / `NewRepeatedTimer` 方法名回调实现（详见 [Timer、Update 与 Action](../patterns/timer-update-and-action.md)）。
- **`TimerSystem.Cancel` 与 `InFlightCount`（v0.8）**：`TimerSystem.Cancel` 先从活动表与最小堆 `removeAt` 物理摘除并清空 `callback`/`onCancelled` 引用，再至多执行一次 `onCancelled`；`__update` 冻结本轮到期集合并在派发前核对身份；`InFlightCount` 计至回调与取消通知真实完成并阻塞 Hotfix 排空；`OnDestroy` 清理表与堆但不触发 `onCancelled`。`IUpdate` / `ILateUpdate` / `IFrameFlush` 与同步/否决事件处理器均禁止返回 Promise。
- **高并发 await 与 Mailbox 选型**：数据库、RPC、局部锁结果仍允许 `await`，但会 `await` DBProxy 或其他 Host 的高并发 Scene 不得与控制面注册/路由共用 `ordered` mailbox（否则整 Scene 串行拖垮控制面）；应改用 `unordered` mailbox + `scene.Locks.RunExclusive(domain, key, fn)` 按业务键串行，并在 `await` 返回后复核记录有效性。
- **状态复制语义**：`Snapshot` 用于进图/重连全量同步，`Delta`/`latest` 仅用于稳定 key 可覆盖状态，`Event`/`event` 用于技能、道具、掉落等不可静默覆盖事实；`Audience` 与 `BroadcastDescriptor` 严禁耦合。
- **帧边界、FFI 与安全门禁**：
  - 外部发送 `(1 MiB - 22B .. 1 MiB]` 单向 `actor-location` 帧时，追加 **22 字节** `ActorLocation` 信封头（`msgcode 2 + instanceId 8 + rpcId 4 + fenceToken 8`）会超 `MAX_SCENE_FRAME_LEN (1 MiB)`；转发与 `drainOrdered` 隔离非 `SystemErrCode.SceneOverloaded (1011)` 的同步异常防止单帧拖垮 V8，同时保留 `1011` 触发过载断链，不得放宽 `1 MiB` 上限或吞掉 `1011`。
  - Rust 代码受 `Cargo.toml` 的 `unsafe_code = "deny"` / `undocumented_unsafe_blocks = "deny"` 约束；启用 KCP 的 Rust 消费方注意 `tiangz_transport::kcp_wire::read_u32` 与 `read_u64` 返回 `Option`（防止越界 panic），传给 C 回调的对象须脱离 `Box` 独占引用并在 `Drop` 先销毁 C 句柄再回收；`Drop` 中 `Mutex` 锁一律用 `unwrap_or_else(|e| e.into_inner())` 防二次 panic。

### 2.3 持久化边界与写法语义

- 业务通过 Repository 与宿主绑定的 `@tiangz/dbproxy-sdk`（`v0.8.1`，替代未发布 `v0.8.0` 标签；迁移 `018`–`020` 无 DOWN 禁止直接降级回 `0.7.x`，开发库若应用过旧版 `018` 须清空重建）访问持久化，禁止直接连 Redis/PostgreSQL 或在 Component 内持有数据库客户端；`IsHostDbProxyAvailable` 仅说明宿主桥存在，不代表已配置或连通，持久模式须依据进程 `persistence.dbProxy` 配置，配置后故障必须暴露、严禁退回内存或重置资产。
- 跨重启全局唯一持久 ID 须显式配置 `identity.allocation = "dbproxy"`（启动领取持久 CAS 号段，耗尽同步失败不降级）；跨重试与故障切换保持同一幂等号；多记录原子提交使用 `HostDbProxyRecords.CommitRecords` 或事务接口，超时不等于已回滚。

### 持久化写法标记（2026-09-19）

`.native` 的 `@persistent` 实体可附加 `@queued` 或 `@transactional` 标记，由数据语义决定生成的受限仓库（无标记实体的生成物保持不变）：

| 标记 | 生成仓库 | 可用写入方法与语义 |
|---|---|---|
| 无标记 | `DbProxyEntityRepository` | `Save` / `SaveSnapshot`（CAS 版本校验），及 `TransactionWrite`（仅构造事务写项） |
| `@queued` | `DbProxyQueuedEntityRepository` | `Enqueue` / `EnqueueSnapshot`（单次发送不内部重试，无 revision 校验，按记录合并落库） |
| `@transactional` | `DbProxyTransactionalEntityRepository` | `TransactionWrite` / `TransactionWriteSnapshot`（交由 `HostDbProxyRecords.CommitRecords` 原子提交） |

- **互斥与确认边界**：同一记录只允许一种写法（严禁 `@queued` 与 CAS/事务混写同一记录，否则迟到排队值会无条件覆盖新数据）；`Enqueue` 确认级别由 DBProxy 部署 `backlog.enqueueAck` 决定（默认 `aof` 等本地 AOF 落盘，`memory` 仅确认 Redis 内存，两者均不代表 PG 已提交，经济与强一致资产严禁用 `@queued`）。
- **连接池参数**：宿主可配置 `persistence.dbProxy.queuedClientPoolSize`（`0..64`，默认 `0` 共用，大于 `0` 为排队写专用连接）与 `persistence.dbProxy.maxInFlightPerConnection`（`1..4096`，默认 `64`，同记录/操作/交易按到达顺序执行）。更换已有数据的写法前必须停写并排空积压；详见 [历史归档原文](../history/ai-business-manual-log.md#持久化写法标记2026-09-19)。

---

## 3. 外置游戏模块与协议/配置开发

- **模块接入与依赖方向**：
  - 使用 `npm run modules:create` / `project:create` 创建模块与工程（含 Rust 扩展追加 `--with-rust`），通过 `tiangz.module.json`、`defineGameModule`、显式 Model/Hotfix loader 接入；向既有 Entity 贡献 Component 只能在发布前的 Factory 边界同步使用 `entityExtensionHandler`/`applyEntityExtensions`。
  - Hotfix 仅通过 `#tiangz/model` 与已声明直接依赖的 `#tiangz/modules/<id>` 导入类型；Model 仅通过 `#tiangz/core`（`app/core/public.ts`）导入 Core；修改分层入口后必跑 `npm run verify:domain-boundaries` 与 `npm run verify:hotfix-boundary`。
- **真实 Model 导出预检（`module_model_export_probe`）**：
  - 独立工程 `check` 与 `npm run modules:check-exports -- --modules-dir <目录> --json` 会拉起有界期限子进程执行 `tools/module_model_export_probe.mjs`，加载真实 Model 并通过 `sealGameModules` 校验导出形状（允许 `Set`/`Map` 实例字段）。
  - 探针固定输出结构化 `status`（`"passed"` / `"failed"` / `"unavailable"` / `"timed-out"` / `"aborted"`）与 `diagnostics`，Native 仅安装显式拒绝执行的声明桥（抛出 `tiangz.model.check-unavailable`），绝不伪造 Native 返回值，也不允许外层用退出码掩盖 `unavailable` 或超时；不要在未信任工作区或实时静态诊断中隐式执行。
- **协议与锁纪律**：
  - **C / S 协议严格分离**：客户端 C 协议禁止用于进程间 Inner RPC，即使字段完全一致也必须声明 S 协议生成内部 descriptor，严禁放宽 `validate_frame_access`；系统错误码 `< 10000`，业务错误码 `>= 10000`，`29995..29999` 为 Core 内部信封保留号。
  - 变更主工程 proto 须先说明契约影响再显式执行 `npm run codegen:proto:update-lock`；模块自有协议走模块 `protocol-update`（开发期改字段类型可用 `--dev-regen-schema-lock`，发布门禁下拒绝）；协议分支合并后即使 Git 无冲突，也必须在最终树跑协议 `--check` 与客户端 SDK 同步校验，防合并撞号。
- **Luban 游戏配置生成**：
  - 修改 `game_config/Datas` 源表后运行 `npm run modules:codegen-config`（CI 加 `--check`）。自 `0.7.12` 起服务端与客户端 `schema.ts` 均使用去注释模板并通过 Luban 插件目标 `tiangz-typescript-json` 将单模板上限提升至 `8,388,608` 字符（生成前检查 `...` 截断与 TS 语法，失败不覆盖产物）；不要手工修补截断生成物或改收录的官方 Luban 目录。

---

## 4. Native 数据、Native Worker v2 与 `V8ThreadToken<'op>` 开发指南

- **何时下沉 Rust**：普通业务默认先用 TS Component；仅当实体规模、每帧扫描频率或批量编码有明确性能指标收益并经用户同意后，才新增 `.native` 原型。`@hot`/`@cold` 仅对每 Tick 连续扫描的最小字段集标热；数据流严格固定为 `TS -> generated Fast Op -> Rust Store`，禁止 Rust 回调 TS 读取权威状态；业务只经 `NativeXxxRef` 与粗粒度 op 访问，不保存裸池索引。
- **`V8ThreadToken<'op>` 与异步回写规则（v0.8）**：
  - 所有读写 V8 线程局部实体存储的 Rust 同步 op 必须通过 `tiangz_transport::v8_thread_token::with_v8_op_token(&OpState, |token| ...)` 取得 `!Send + !Sync`、不变 `'op` 的 `V8ThreadToken<'op>`，并经 `V8ThreadLocalCell<T>` 访问（强制 `token.verify()`、检测同线程重入并按 `V8IsolateInstanceId` 隔离）。
  - 禁止在 Worker 线程绕过凭证直触 TLS（独立线程的原生 TLS 是空副本）；异步 Worker 计算结果回到 V8 线程写回权威实体前，必须经 `EntityWritebackGuard::new(handle_gen, biz_ver).verify(actual_gen, actual_ver)` 核对，显式处理 `HandleGenerationMismatch` 与 `BusinessVersionMismatch`；预检 isolate 不得与主 isolate 在同线程重叠。
- **Native Worker v2 二进制 ABI（v0.8）**：
  - 模块 `.native` 中使用 `worker <name> { @opId(N) op <fn>(...): <ret>; }` 声明二进制计算 op（需 `@tiangz/native-language-core v0.18.0`），宿主生成并绑定 `op_native_worker_submit_binary` / `op_native_worker_await_binary` / `op_native_worker_cancel_binary` / `op_native_worker_release_binary`（12B 小端 v2 帧头 / 22B 黄金向量）；旧字符串 `op_native_worker_call` 保持兼容。
  - 撤单处理 `CancelAck` 三态：`Removed`（`"removed"`，排队中立即摘链、释放槽位与输入预算、零执行）、`Requested`（`"requested"`，执行中置位协作标志，计算闭包应在检查点轮询 `WorkerContext::is_cancelled()` 并返回 `WorkerErrorCode::Cancelled`）或 `TooLate`（`"tooLate"`）。
  - 预算与生命周期：执行前先按 `max_output_bytes` 预留输出额度并在合法输出后 `OutputByteLease::shrink_to` 退还差额；`GuardedBinaryDelivery` / `GuardedTextDelivery` 在 `ToV8` 交付瞬间按原 `worker_idx` 精准归还；`PendingWorkBreakdown`（配合 `UndeliveredToken`）无重叠计量在途工作。
  - Worker 是 Process 级共享资源，多个 Scene 共用容量与不可逆 `drain`（必须明确唯一所有者）；丢弃 Promise 不取消已准入计算，业务必须 `await`；热更屏障会等待计算与 V8 交付完成；清单、Rust 源码或 ABI 变动必须完整重建并重启 Process（详见 [模块 Native 专用计算线程](../design/native-workers.md)）。

---

## 5. 跨机资源租约栅栏与 Gate `externalWireCodec` 接入指南

### 5.1 跨机资源租约栅栏（v0.8）

- **发送侧封装**：跨 Scene / Actor 调用受租约保护的资源时，在 `SceneCallOptions.resourceLease` 或 `ActorLocationTarget.resourceLease` 传入 `ResourceLeaseCredential`，Core 自动封装 `InternalFrameMsgCode.ResourceLease (29995)`（业务 `.proto` 禁用 `29995`；与 `Trace = 29996` 最多叠放 2 层，禁止重复嵌套）。
- **接收侧二次核验与能力校验**：
  - 节点能力通过构造期只读 `EntrySceneOptions.runtimeCapabilities` 固定（默认 `["resourceLeaseFenceV1"]`），运行期仅可经 `getRuntimeCapabilities()` / `hasRuntimeCapability()` 只读查询；目标节点或 Gate 缺失 `resourceLeaseFenceV1` 时必须经 `RequireResourceLeaseFenceCapability` 抛出 `SystemErrCode.CapabilityUnsupported (1019)`，严禁静默降级。
  - 跨异步恢复后或实际产生外部/存储副作用前，必须调用 `EntryScene.requireResourceLease(credential, { requireInstalledFloor })` 二次核验，陈旧代次统一抛出 `SystemErrCode.ResourceLeaseFenceRejected (1018)`。
- **下界清理与 Gate 就绪屏障**：
  - `ResourceEpochFenceTable` 为每 Scene/Gate 独占实例，**严禁按 TTL 淘汰下界**。备份恢复触发 `RotateAuthorityEra` 后调用 `EntryScene.advanceResourceAuthorityEra(tenantId, newAuthorityEra)`（内部调用 `AdvanceAuthorityEra` 清理旧 era 支配项并清洗队列旧 era 下行）；彻底退役资源在确认无同代竞争者后显式调用 `ForgetFloor(key)`（绝不回退 `tenantEraFloors`）。
  - Gate 接管时调用 `installGateLeaseFloor(credential)`：返回 `ready: true` 保证 TS 侧 `#outboundReliable`/`#outboundLatest` 旧代可覆盖下行已清空且后续不再放行，但调用前已交接给 Rust `ConnectionWriter` / `OutboundSpills` 的至多一批残留帧不撤回，客户端须按资源/地图代次丢弃兜底。
  - 已提交不可丢失业务事实通过 `sendClientFrameWithLease` / `sendClientFrameManyWithLease` 携带 `GateEgressLeaseTag.committedFactEventId`（同 `authorityEra` 接管期间放行并按 `16384` 上限 FIFO 去重）。

### 5.2 Gate `externalWireCodec` 配置与客户端对接（v0.8）

- **冷配置规则**：在外部 Scene listener 配置 `externalWireCodec`（改动须重启 Process），内置 4 种受信任 Rust 实现：`tiangz-v1`（默认零拷贝）、`external-envelope-v1`（6B `"XE"`）、`custom-tcp-frame-v1`（10B `"TZCF"` 自定义增量分帧）、`session-stateful-v1`（14B `"XS"` 每连接 XOR 掩码，不进入 `BroadcastEncodeCache`）。
- **准入硬限制**：`audience=inner` 严禁配置非默认 codec；`custom-tcp-frame-v1` 强制 `audience=outer` 且 `protocol=tcp`（不适用于 `auto`/`websocket`/`kcp`/`mixed`）；解码后仍受 `validate_frame_access(External)`、`allowedMsgcodes`、`maxExpansionRatio`、`maxParseSteps`、`maxPendingRpcs`、`maxPartialFrameBytes` 与 `partialFrameTimeoutMs` 约束。
- **客户端同步**：四端 SDK 默认沿用 `tiangz-v1`；启用自定义 codec 须同步客户端线格式实现，对接示例见 `tests/runtime/external_wire_codec_client_roundtrip.spec.ts`（`npm run test:external-wire-codec-roundtrip`）与 [传输协议参考](../reference/transport-backend.md#端点级外部线协议编解码器externalwirecodec)。

---

## 6. 验证矩阵与质量门禁

`check`、`verify:quick`、`verify` 由统一矩阵运行器顺序执行各隔离步骤并输出 `dist/test-results/<profile>.json` 与 JUnit XML。每步均有有限期限与独立进程树，**超时、中止或子进程清理失败都不是通过**，中止后未开始步骤记为 `skipped`。

| 修改面 | 最少验证命令 |
|---|---|
| 文档与 AI 规则 | `npm run verify:doc-links`、`npm run verify:no-local-traces`、`npm run verify:design-rule-sync`、`npm run test:ai-assistants`、`git diff --check` |
| 纯 TS 业务 / Hotfix 行为 | `npm run typecheck`、`npm run build:hotfix`、`npm run test:hotfix`、`npm run verify:hotfix-boundary` |
| Model 字段、模块清单或分层入口 | `npm run build`、`npm run modules:validate`、`npm run modules:typecheck`、`npm run modules:check-exports`、`npm run verify:domain-boundaries`（并重启 Process） |
| Core API 或注释/生成物 | `node tools/verify_core_api.mjs --strict-lock`、`npm run verify:comments`、`npm run verify:codegen` |
| Proto / 协议锁 / 四端 SDK | `npm run codegen`、`npm run test:protocol-locks`、`npm run test:client-sdk-distribution`、`npm run test:client-sdk-native` |
| Native 数据 / Worker / Rust 宿主 | `npm run build:runtime:debug`、`cargo fmt --all -- --check`、`node tools/run_cargo.mjs clippy --all-targets --features kcp -- -D warnings`、`node tools/run_cargo.mjs test --all-targets --features kcp`、`npm run test:module-native-runtime` |
| 异常边界与跨语言回归 | `npm run test:audit-regressions`（按 `executedPassed`/`staticOnly`/`skipped`/`failed` 四态汇报）、`npm run test:matrix-runner` |
| 一般合并前质量门 | `npm run check` / `npm run verify:quick` |
| 协议、跨进程、Mailbox、背压、热更屏障 | `npm run verify`（验证前先用 `npm run build:runtime:debug` 更新宿主二进制） |

- **长稳与真实库授权规则**：长稳、高并发压测、故障演练及真实 PostgreSQL/Redis 写测会长时间占用机器或修改隔离存储，**未经用户明确授权不得启动**；最终回复必须说明修改文件、codegen 情况、实际执行命令及未执行验证。

---

## 失败教训与复测流程

遇到任何有复用价值的失败，必须在同轮按固定结构沉淀到本节或专题文档，并同步 [AI 项目上下文](project-context.md)，不得只留在聊天或临时日志中：

> **必填记录模板**：`现象` → `真实原因与分类（夹具错误 / 环境问题 / 框架缺陷）` → `正确做法` → `禁止的绕过方式` → `复测命令` → `证据与未验证边界`。

### 高频活跃教训速查

| 现象与分类 | 根因与正确做法 | 禁止绕过与复测入口 |
|---|---|---|
| C 协议用于 Inner RPC 被 `validate_frame_access` 拒绝（夹具/业务错误） | descriptor 绑定协议身份而非仅 payload 形状；即使字段相同也必须声明 S 协议生成内部 descriptor | 禁放宽访问校验或手写 opcode；复测 `npm run test:hotfix-faults` / 模块协议 `--check` |
| `IsHostDbProxyAvailable` 为真却报未配置数据库（业务错误） | 该函数只表示宿主桥存在，不代表进程配置或连通；须读取进程 `persistence.dbProxy` 决定持久模式，故障必须暴露 | 禁 `catch` 后静默退回内存或初始化空资产；分别验证短断连恢复、持续不可达与丢 ACK 幂等 |
| 空闲 Process 中 async Handler/DBProxy/Worker 回包多等 ~60ms（框架缺陷，已修） | 异步 op 完成未 `host_wake` 且 Update 后未补跑微任务；新增跨线程宿主异步 op 须先发送结果再 `host_wake` | 禁靠缩 `idle_tick` 或让 Update `block_on` 掩盖（会卡住 V8）；见 [异步结果唤醒](../design/async-result-wake.md) |
| FFI 回调从裸指针构造 `&mut` 触发 UB（框架缺陷，已修） | 稳定 `Box` 仅保证地址与生命期，外部仍有共享引用时同线程也不能强造 `&mut`；改用 `Cell`/`RefCell` | 禁 `unsafe` 强转或删指标掩盖；Rust 统一遵守 `unsafe_code = "deny"` 与双语 `// SAFETY:` |
| Hotfix 行为类声明 ES `#private` 运行期报错（契约违规） | 热更仅复制 `prototype` 描述符，目标 Model 实例缺少私有品牌槽；由 `tools/hotfix_class_rules.mjs` 静态拦截 | 禁跳过 boundary 检查；复测 `npm run verify:hotfix-boundary` 与 `tests/unit/audit_guardrails_and_hygiene.test.ts` |
| Native Worker `maxOutputBytes` 漏拦业务错误字符串（框架缺陷，已修） | 原实现仅检查 `Ok(String)`；须同时约束成功与业务错误 UTF-8 字节，超限替换固定诊断且不截断 UTF-8 | 禁把成功路径测试当错误覆盖或按字符截断；复测 `npm run test:module-native-runtime` |
| Luban 单模板 `schema.ts` 超 1,048,576 字符静默截断报 `TS1005`（生成器缺陷，已修） | Scriban 默认 `LimitToString` 为 1M；现改用去注释模板与 Luban 插件目标 `tiangz-typescript-json`（上限 8M）并在发布前校验 `...` 与语法 | 禁手补生成物、设上限为 0 或改收录的官方 Luban 目录；复测 `node tools/module_game_config_limit_self_test.mjs` |
| 新 worktree `npm ci --ignore-scripts` 缺 Git 依赖入口（环境准备错误） | 跳过 `prepare` 导致 `@tiangz/native-language-core`/`developer-tools-core`/`dbproxy-sdk` 缺失 dist；执行正常 `npm ci --no-audit --no-fund` | 禁从旧 worktree 拷 `dist`/`Generated` 或把类型改 `any`；复测 `npm run codegen` + `npm run check` |
| 文档写入内网地址/本机路径导致 `verify:no-local-traces` 失败，或顺手更新落后 `public-api.lock.json`（门禁/证据风险） | 公共文档只留仓库相对路径、PR 号与 Git origin；更新 API 锁前先做 AST 差异评审区分既有漂移 | 禁加扫描白名单或拿旧二进制/缓存结果冒充当前通过；复测 `npm run verify:no-local-traces` 与 `node tools/verify_core_api.mjs --strict-lock` |
| 公共文档链接 `.git/info/exclude` 文件，或依赖 Rust 宿主的测试留在 `tests/**/*.test.ts` 导致无 Rust 的 `coverage` CI 失败（门禁/夹具错误，已修） | `verify:doc-links` 须用 `git ls-files --exclude-standard` + `git check-ignore` 本地拦截 `[gitignored-target]`；拉起 `target/debug/TiangZ` 的 Vitest 用例须放在 `tests/runtime/*.spec.ts` 并接入 `npm run verify`（`TiangZ-Examples@v0.7.3` coverage 硬编码匹配 `tests/**/*.test.ts`） | 禁删本地 exclude 文件或在 `coverage` 中静默跳过；复测 `npm run verify:doc-links`、`npm run test:unit` 与 `npm run test:external-wire-codec-roundtrip` |

### 0.7 首批运行时修复与构建环境（2026-09-25）

本节保留仍持续影响日常研发与 Windows/CI 复测的核心教训（完整取证与首轮日志见 [历史归档原文](../history/ai-business-manual-log.md#07-首批运行时修复与构建环境2026-09-25) 与 [首批验收记录](../history/v0.7/v0.7-batch1-acceptance.md)）：

- **运行时与夹具边界**：异步 Timer 回调在途计数 `InFlightCount` 必须保持至真实结算并阻塞 Hotfix；重复 Timer 周期计算需修正浮点减法下估防止同刻重触；RPC `reserveRpcId` 后的编码与信封操作必须在同一 `try/finally` 释放；Auto 协议探测/HTTP/内部认证共享 5000ms 总期限且分片不重置。
- **Windows Rust 构建环境**：Cargo 缓存与 `target` 跨盘时 V8 `build.rs` 建符号链接可能报 Win32 1314（在私有 target 建指向锁定 V8 源码的目录联接或使用同盘 `CARGO_TARGET_DIR`，不改第三方源码）；MSVC 构建前须在当前子进程清除冲突的 `CC=gcc`/`CXX=g++` 防 `mimalloc` 触发 LNK1143（既有 LNK4098 告警须如实披露，不宣称零告警）。
- **调试宿主与日志污染**：`cargo test --bin TiangZ` 不产出 `target/debug/TiangZ.exe`，运行含真实宿主的矩阵前必须执行 `npm run build:runtime:debug`（不得借用旧二进制）；外部 `RUST_LOG=warn` 会遮蔽 `tiangz::hotfix` 的 INFO 完成事件，热更故障与开发测试子进程须显式设为 `warn,tiangz::hotfix=info`，不得放宽 3000ms 热更窗口。
