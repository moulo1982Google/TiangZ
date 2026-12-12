# v0.8.0

TiangZ 套件 0.8.0 正式版（2026-12-11）：在 `0.7.15` 稳定基线上完整落地 v0.8 五大架构演进工作流与三步文档整理及 `verify:doc-links` 静态门禁，并将固定依赖升级至 `TiangZ-DBProxy v0.8.1`（`a4221f8`，替代已推送但未发布 GitHub Release 的 `v0.8.0` 标签）与 `@tiangz/native-language-core v0.18.0`（`0ebf292`）。

宿主 `--version` 取自 `Cargo.toml`，现为 `0.8.0`。本版包含 Rust 运行时、`app/core`（Stable Core API 扩展至 **236 个导出**，严格锁签名 `20a21ac5b59a`）以及 DBProxy/Native Language 依赖升级；升级后必须**重新编译宿主二进制、重新生成运行时启动包并重启 Process**。四端游戏客户端 SDK 默认外部线协议（`tiangz-v1`）保持向后兼容。

## 套件内各仓库标签

| 仓库 | 标签 | 版本 | 相对 0.7.15 套件 |
|---|---|---|---|
| TiangZ | `v0.8.0` | 0.8.0 | v0.8 五大架构演进、三步文档重组与 `verify:doc-links` 门禁，锁定 DBProxy `v0.8.1` 与 NLC `v0.18.0` |
| TiangZ-DBProxy | `v0.8.1` | 0.8.1 | 迁移 `018`–`020`、生产者水位线、冷热归档存储 API、`LeaseAuthority` 与清理任务（替代未发布 GitHub Release 的 `v0.8.0` 标签） |
| tiangz-native-language | `v0.18.0` | Core 0.18.0 / VSIX 0.17.0 | 新增 `.native` `worker` 异步二进制语法、v2 编解码生成与 22B 黄金向量校验 |
| tiangz-developer-tools | `v0.16.6` | Core 0.16.6 / VSIX 0.16.6 | 无改动 |
| TiangZ-Examples | `v0.7.3` | 0.7.3 | 暂沿用（下游引用 `EntryScene.setRuntimeCapabilities` 的开发夹具将在后续 Examples 波次同步迁移至 `EntrySceneOptions.runtimeCapabilities`） |

## 依赖变更

| 依赖 | 原来 | 现在 | 说明 |
|---|---|---|---|
| DBProxy Rust 客户端（`tiangz-dbproxy-client/core/protocol`） | `v0.7.8`（`0e168f82`） | `v0.8.1`（`a4221f83`） | 同步 DBProxy v0.8 协议 v2（27 类 RPC、能力协商、生产者水位线、租约控制面与同事务 fencing），保留 8 个历史指纹兼容 |
| `@tiangz/dbproxy-sdk` | `v0.7.8`（`0e168f82`） | `v0.8.1`（`a4221f83`） | 同步 TypeScript SDK 生产者水位线与租约控制面接口 |
| `@tiangz/native-language-core` | `v0.17.3`（`70440fe7`） | `v0.18.0`（`0ebf292b`） | 接入二进制 Worker `.native` 语法校验、TS/Rust v2 代码生成（`generateNativeWorkerFiles`） |
| `@tiangz/developer-tools-core` | `v0.16.6` | 不变 | — |

## 核心演进与变更

### 1. TimerSystem 物理堆摘除与在途排空收口

- `app/core/runtime/TimerSystem.ts`（`24799c55`）为每个 `TimerEntry` 维护精确 `heapIndex`；`TimerSystem.Cancel` 严格先从活动表删除、调用 `removeAt` 从最小堆物理摘除节点并清零 `callback`/`onCancelled` 引用，再至多执行一次取消回调，消除长延迟定时器取消后的堆滞留与闭包内存占用。
- `__update(now)` 先弹出并冻结本轮全部到期节点，逐项派发前二次校验活动身份，重复定时器按跳过周期修正浮点减法边界；`InFlightCount` 准确统计全部未完成同步/异步回调与取消通知以阻塞 Hotfix 排空；`OnDestroy` 清理堆与表且不触发 `onCancelled`。详见 [Timer、Update 与 Action](../patterns/timer-update-and-action.md)。

### 2. Native Worker v2 二进制 ABI、三态撤单、两级 RAII 预算与 `V8ThreadToken<'op>`

- **二进制 v2 ABI 与三态撤单**（`6b9ef8e4`、`31590484`、`2ebc4ab1`）：保留旧字符串入口 `op_native_worker_call` 100% 兼容，新增 4 个二进制 Deno Host Ops（`op_native_worker_{submit,await,cancel,release}_binary`）、12 字节小端 v2 帧头（`[version=2][flags][op_id][payload_bytes]`，配套 22 字节黄金向量）、定长槽位与 `slotGeneration` 退役防护，以及三态撤单 `CancelAck`（`removed` 锁内立即摘链零执行、`requested` 协作取消标志 `WorkerContext::is_cancelled()`、`tooLate`）。
- **两级 RAII 预算与精准归还**（`P2-A1`、`P2-A2`、`P2-A3`）：实现进程级（默认 `64 MiB` / `16384` 待交付 / `DELIVERY_FIXED_OVERHEAD_BYTES = 64`）与单 Worker 两级有界预算；执行计算闭包前先按 `max_output_bytes` 预留输出峰值额度，合法返回后经 `OutputByteLease::shrink_to(output.len())` 退还差额；`GuardedBinaryDelivery` / `GuardedTextDelivery` 直接实现 `deno_core::ToV8`，携带原 `worker_idx` 在真实交付 V8 或运行时销毁 Drop 时精确归还预算；`PendingWorkBreakdown` 配合 `UndeliveredToken` 无重叠计量 `queued`/`running`/`awaiting_delivery`/`active_drains`/`stopping_threads`。
- **代码生成与 V8↔Rust 互操作**：接入 `@tiangz/native-language-core` `v0.18.0` 二进制 Worker 代码生成与模块 Rust 构建桥接，实跑真实构建并执行的 `module-native-acceptance` 互操作闭环。详见 [模块 Native 专用计算线程](../design/native-workers.md)。
- **`V8ThreadToken<'op>` 与单一库真源收敛**（`b981c0ca`）：将 `V8ThreadToken<'op>`（`!Send + !Sync`、不变 `'op`、配套 `compile_fail` doctest）、`V8IsolateBinding`、`V8ThreadLocalCell<T>` 与 `EntityWritebackGuard` 收敛至唯一库 crate `tiangz_transport`（`src/transport_lib.rs`），保证宿主二进制与外置模块 Native crate 共享单一活动 isolate 表与 TLS 槽。详见 [Rust 权威实体数据](../design/native-entity-storage.md#v8-线程所有权与-v8threadtokenv08)。

### 3. DBProxy `v0.8.1` 能力接入（替代未发布标签 `v0.8.0`）

- 同步锁定 [TiangZ-DBProxy v0.8.1](https://github.com/moulo1982Google/TiangZ-DBProxy/releases/tag/v0.8.1)（Rust 客户端三包与 `@tiangz/dbproxy-sdk`，提交 `a4221f832c174f29ecdf389d9e8e0ba743670bc4`）：
  - **生产者幂等回执水位线（`producer_watermark_v1`，迁移 `018`）**：7 类 RPC、`tz:ps:v1:` 保留前缀、`dbproxy_producer_sealed_epochs` 按代持久封口与有界保留清理 `P1-N1`（`producer_sealed_epoch_purge.sql`，`storage.producerSealedEpochRetentionSecs` 默认 7 天）、`stream_era` 与 `RotateProducerStreamEra` 回档隔离；
  - **不可变追加事实冷热归档存储 API（迁移 `019`）**：`PostgresSnapshotStore` 五阶段状态机（`open → sealed → copied → verified → detached`）、跨冷热永久唯一索引、事务内二次冷副本完整性校验、透明冷读与旧表回填（服务端 RPC / 独立 CLI / `CommitRecords` 切换归入后续里程碑 `P2-B1`、`P2-B2`）；
  - **跨机器租约控制面 `LeaseAuthority`（`lease_fencing_v1`，迁移 `020`）**：6 类租约 RPC、两段式 `pending → active` 租约、受保护写同事务 `LeaseFenceToken` 校验、只读/失主 fail-closed、独立纯 PostgreSQL 二进制 `tiangz-lease-authority`，以及双二进制共用的 `dbproxy_lease_requests` 有界保留清理 `P1-B1`（`lease_request_purge.sql`）；
  - **能力-持久性绑定与向后兼容**：`MemoryBackend` 默认关闭新能力宣告、`postgresRedis` 默认开启并可配置开关灰度关闭；精确向后兼容含 `v0.7.8` 在内的 8 个历史协议指纹。

### 4. Gate 端点级外部线协议编解码器（`externalWireCodec`）与 `outer/tcp` 增量分帧器

- 外部 Scene listener 新增冷配置 `externalWireCodec`（`29f481e8`、`2ebc4ab1`，变更须重启 Process），内置 4 种受信任 Rust 编解码器：`tiangz-v1`（默认零拷贝）、`external-envelope-v1`（6B `"XE"`）、`custom-tcp-frame-v1`（仅 `outer/tcp`，10B `"TZCF"` 自定义增量分帧）与 `session-stateful-v1`（14B `"XS"` 每连接 XOR 掩码，永不进入广播复用缓存）。
- `audience=inner` 启动期禁止配置非默认 codec；增量分帧器强制 `consumed > 0`、`maxPartialFrameBytes`、仅完整帧边界重置的 `partialFrameTimeoutMs` 与 `BufferBudget` 实时记账；`RpcCorrelationTable` 绑定连接 `session_generation` 剥离并防偷带 field 90；`BroadcastEncodeCache` 仅对多收件人、无 `rpcId` 且允许共享编码的帧复用。
- 新增 `tests/unit/external_wire_codec_client_roundtrip.test.ts`（`P2-A8`），以兼容 Node TCP 客户端直连真实 `TiangZ` Gate（`custom-tcp-frame-v1`）验证分片 64 位外部 `rpcId` 往返、服务端推送、断连与 Prometheus 活跃连接/出入站缓冲预算归零。详见 [传输协议与 I/O Backend](../reference/transport-backend.md#端点级外部线协议编解码器externalwirecodec)。

### 5. 跨机资源租约栅栏（`ResourceLease 29995`）、Gate 就绪屏障与只读能力声明

- 新增 `InternalFrameMsgCode.ResourceLease = 29995` v1 信封（`2afd21fb`、`2ebc4ab1`：28B 固定头 + 4 段 UTF-8 身份字段 + 内嵌帧，与 `Trace = 29996` 最多叠放 2 层且禁止重复嵌套），Rust/TS Inner TCP 自动校验解包；新增错误码 `SystemErrCode.ResourceLeaseFenceRejected (1018)` 与 `SystemErrCode.CapabilityUnsupported (1019)`。
- `ResourceEpochFenceTable` 为每 Scene/Gate 独占实例且严禁按 TTL 淘汰；新增 `AdvanceAuthorityEra` 支配清理旧 era 条目与 `ForgetFloor(key)` 显式清理退役资源且永不回退 `tenantEraFloors`（`P2-A4`）。
- `EntryScene.installGateLeaseFloor(credential)` 原子安装下界并清洗 TS 侧 `#outboundReliable`/`#outboundLatest` 中该资源的旧代可覆盖下行，返回 `GateLeaseFloorReadyReceipt { ready: true }`（已交接给 Rust `ConnectionWriter`/`OutboundSpills` 的至多一批残留帧不撤回，由客户端按代次丢弃兜底）；已提交不可丢失业务事实携带 `committedFactEventId`（上限 `16384` 有界 FIFO 去重）放行。
- 移除运行期可变 `EntryScene.setRuntimeCapabilities()`，改为构造期只读 `EntrySceneOptions.runtimeCapabilities`（默认 `["resourceLeaseFenceV1"]`）与只读查询 `getRuntimeCapabilities()` / `hasRuntimeCapability()`（`P2-A6`）；同步收口 `tools/module_model_export_probe.mjs` 仅接受结构化 `tiangz.model.check-unavailable` 信号（`P2-A7`）。详见 [配置与协议参考](../reference/config-and-protocol.md#core-保留内部信封internalframemsgcode) 与 [RPC 与 Actor 正确性](../reference/rpc-actor-correctness.md#跨机资源租约栅栏gate-就绪屏障与只读能力声明)。

### 6. 三步文档重组与 `verify:doc-links` 静态门禁

- **Step 1（`3741d04f`）**：修复全仓失效链接，新增 `tools/verify_doc_links.mjs`（`npm run verify:doc-links`）并接入 `verify:fast` / `check` / `verify:quick` / `verify`，同步 v0.8 运行时与参考文档。
- **Step 2（`2a0662b7`）**：将历史 v0.7 阶段与旧计划/验收文档归档至 `docs/history/`，全部发布说明统一收纳至 `docs/releases/` 并建立索引 [docs/releases/README.md](README.md)，补齐 [docs/README.md](../README.md) 总目录。
- **Step 3（`5acf7130`、`51339a35`）**：将 [AI 项目上下文](../ai/project-context.md) 与 [AI 业务开发手册](../ai/business-development-manual.md) 重构为按主题维护的精简当前事实权威版（均严格控制 `<= 30,720` UTF-8 字节），完整历史编年日志归档至 `docs/history/ai-context-log.md` 与 `docs/history/ai-business-manual-log.md`。

## 兼容性与升级迁移说明

- **宿主二进制、运行时启动包与模块引擎版本窗**：必须重新编译宿主二进制、重新生成运行时启动包并在部署时重启 Process；`--version` 现为 `0.8.0`。随次版本号升至 `0.8.0`，本仓库内 11 份模块自测夹具与 `docs/design/external-game-modules.md` 示例清单的引擎版本窗同步由 `[0.7.0, 0.8.0)` 迁移为 `[0.8.0, 0.9.0)`（遵循 `0.7.0` 发布的 `ffba8f78` 惯例；外部游戏模块的宿主版本范围仍须逐个验证后独立迁移，引擎不自动放宽声明）。
- **Stable Core API（`app/core/public-api.lock.json`）**：`schemaVersion: 3`，锁定 **236 个 Stable exports**，严格锁签名 **`20a21ac5b59a`**（较 `0.7.15` 的 212 个导出新增 v0.8 租约栅栏、Gate 就绪屏障与只读 `EntrySceneOptions` 导出；移除此前开发期曾短暂存在的可变 `EntryScene.setRuntimeCapabilities`，下游夹具若引用须改为构造期 `EntrySceneOptions { runtimeCapabilities: [...] }`）。
- **四端游戏客户端 SDK**：默认 `tiangz-v1` 线协议与四端 SDK 保持兼容；仅当外部 listener 配置非默认 `externalWireCodec` 时须同步客户端线格式实现。
- **DBProxy `v0.8.1`（替代未发布标签 `v0.8.0`）与迁移 `018`–`020`**：
  - `TiangZ-DBProxy v0.8.1` 相对已推送但未发布 GitHub Release 的标签 `v0.8.0` 仅修复 3 处测试/示例遗留的硬编码表数（`18 -> 28`）与迁移数（`15 -> 20`）断言，运行时、存储、协议与 SQL 零改动。
  - **⚠️ 迁移 `018` 开发库原地更新重置提示**：凡应用过 `v0.8` 发布前旧版 `018_producer_watermarks.sql` 的开发或本机测试库，升级启动前必须先清空/重建数据库，否则启动主键与索引校验明确拒绝启动。
  - **⚠️ 迁移 `018`–`020` 无 DOWN 迁移 — 禁止直接降级回 `0.7.x`（两条已核实破坏路径）**：
    1. 迁移 `019` 在 `dbproxy_fact_archive_index(operation_id)` 与 `dbproxy_append_fact_hot_entries(operation_id)` 上声明的外键未带 `ON DELETE`（默认 `NO ACTION`），会阻断 `0.7.x` 退休清理的批量 `DELETE`；
    2. 旧版 `0.7.x` 退休 SQL 缺少 `NOT LIKE 'tz:ps:v1:%'` 排除条件，会按 TTL 删去生产者流 `dbproxy_operation_claims` 占位行并破坏跨事务种类冲突保护。
  - **DBProxy 真实 PostgreSQL 18.6 验收**：冻结代码提交 `2fc9bad`（`RunId = v08_pg_accept_20261211_final`，隔离一次性 `postgres:18.6-bookworm` 容器）完成 **15/15 PASS** 全量真库集成验收，并完成 `P1-N1`（`producer_sealed_epoch_purge.sql` exit `101`）与 `P1-B1`（`lease_request_purge.sql` exit `101`）两项负向 SQL 证伪。

## 遗留与后续

### TiangZ 非阻断后续项（`P2-N1`–`P2-N3`）

完整复审上下文见 [TiangZ v0.8 演进与 Wave R1-A 复审收口验收证据](../testing/v0.8-evolution-verification-20261211.md#53-非阻断遗留与后续跟踪项p2-n1--p2-n3)：

1. **`P2-N1`（待后续代码波次跟进）— 二进制 Worker 预算下界未在启动/生成期强制校验**：`Registry::new_with_binary` 与 `tools/module_native.mjs` 当前未强制 `max_in_flight_bytes >= max_input_bytes + max_output_bytes + 64`（`DELIVERY_FIXED_OVERHEAD_BYTES`），显式配置过紧时可能在进入闭包前即以 `OutputTooLarge` 结算且零执行；后续补充启动/生成期下界校验并评估为预算不足未执行分配独立可重试错误码。
2. **`P2-N2`（文档前置条件已补齐；代码校验待后续波次跟进）— `external_wire_codec_client_roundtrip.test.ts` 未校验调试宿主二进制指纹**：当前仅校验 `target/debug/TiangZ[.exe]` 存在，文档已补齐“改 Rust 后先执行 `npm run build:runtime:debug`”前置说明，后续代码波次补充 `--version` / 构建指纹一致性核对。
3. **`P2-N3`（已于 `51339a35` 纯文档修订关闭）**：验收证据文档 §1 过期未提交措辞已更新为真实提交序列，并在 §5.2 明确区分独立复评实跑项与实现者自报项。

### DBProxy 非阻断后续项（`P2-N2`–`P2-N6`）与后续里程碑

1. **`P2-N2`**：`storage.leaseRequestRetentionSecs` 与 `--lease-request-retention-secs` 下限当前为 `1s`，尚未加 `>= 3600s`（`MAX_LEASE_TTL_MS`）硬护栏。
2. **`P2-N3`**：`dbproxy_lease_requests` 与 `dbproxy_producer_sealed_epochs` 清理截止点使用进程 `SystemTime::now()`，与 PostgreSQL `clock_timestamp()` 写入列跨时钟源比较（依赖主机 NTP 与宽裕保留期）。
3. **`P2-N4`**：租约权威后端 `supports_lease_fencing()` 硬编码返回 `true`（`tiangz-lease-authority --memory` 虽无持久化仍宣告 `lease_fencing_v1`，运维手册已明示禁止生产使用）。
4. **`P2-N5`**：`ProducerStreamEraStale` 与 `ProducerOwnerEpochStale` 共用 `ErrorCode::ProducerFenced (2008)`，仅以错误消息区分。
5. **`P2-N6`**：归档摘除事务内冷存校验与 PG `COMMIT` 间存在外部对象存储残窗（生产冷存须开启 WORM / Object Lock / 只读保护并保留可随时 `reattach_archive_partition` 的独立冷副本）。
6. **后续里程碑范围**：DBProxy 侧 `P2-B1`（`CommitRecords` 切换至归档表）、`P2-B2`（归档服务端 RPC 与独立运维 CLI）、`P2-B6`（`LoadMultiTransaction` 跨查生产者流回执）、`P2-B7`（业务调用方接入 `lease_fences`）。

### 流程与模型归属如实登记

- **第 1 轮独立高风险返修复评**：TiangZ（`2ebc4ab1`）与 DBProxy（`64bba09`）均由 `Claude Fable 5.1`（`gds-reviewer-critical`、`high` 档、独立只读上下文）执行返修复评（TiangZ 结论为“可合并，0 P0/0 P1”；DBProxy 结论为“修复 `P1-N1` 后可合并”，`P1-N1` 已在 `2fc9bad` 落地并通过真实 PG 18.6 负向 SQL 证伪）。
- **早期波次自报模型如实说明**：前期实现与波次冷审记录中自报的 `Gemini 4 Neon (XHigh)` 与 `Gemini 4 Carbon (High)` 无法仅凭 git 元数据外部核验，且自报的 `XHigh` 档位与项目 2026-12-01 起取消 `xhigh` 强度的规则存在冲突；本发布说明按事实以**不可核实（自报）**如实留痕，不将其宣称为已外部核验的异模型证明。

## 验证

以下验证在 Windows x64（`rustc 1.97.1`、`cargo 1.97.1`、`Node.js v24.21.0`、`npm 11.19.0`）上于锁定远端标签（DBProxy `v0.8.1` `a4221f83`、`@tiangz/native-language-core` `v0.18.0` `0ebf292b`）后的发布工作树顺序执行，零跳过、零失败：

- **版本、API 锁、文档、生成物与依赖审计门禁**：
  - `TIANGZ_LOCK_VERSIONS=1 npm run verify:version` 与 `npm run verify:version -- --strict`：`project version verified: 0.8.0 (release lock enabled)`
  - `node tools/verify_core_api.mjs --strict-lock`：`236 stable exports, signature=20a21ac5b59a, no boundary violations (release lock enabled)`
  - `npm run verify:doc-links`：**218** 个 Markdown 文件，**0** 个失效或非法链接
  - `npm run verify:no-local-traces`：**941** 个 Git 候选文件通过
  - `npm run verify:design-rule-sync`：**29** 条规则、**7** 份文档已同步；`npm run verify:comments`：通过；`npm run verify:codegen`：**7** 个生成器校验通过
  - AI 精简当前事实文档体积校验：`docs/ai/project-context.md` = **27,197** UTF-8 字节、`docs/ai/business-development-manual.md` = **26,734** UTF-8 字节（均严格 `<= 30,720` 字节）
  - `npm run audit:dependencies`：`passed; npm=0, cargo=0, excepted=0`
  - `cargo audit`：**0** vulnerabilities（扫描 391 个 crate 依赖；8 条允许警告：1 `unmaintained` `paste`、2 `unsound` `rustix`/`tokio`、5 `yanked`）
  - `git diff --check`：通过
- **全量发布验证矩阵（`TIANGZ_LOCK_VERSIONS=1 CARGO_BUILD_JOBS=2 npm run verify`）**：**9/9** 步骤通过（0 failed，0 skipped，耗时 1,509.6s；使用 `CARGO_BUILD_JOBS=2` 限制本机并发 `rustc`/`link.exe` 内存提交峰值，避免 Windows `os error 1455` 页面文件上限）：
  - `build runtime`：通过（`target/debug/TiangZ.exe --version` 输出 `TiangZ 0.8.0`；注：Windows MSVC 链接保留既有 `LNK4098` 提示）
  - `verify:quick`：**44/44** 步骤通过（含 `check` **9/9**、`test:unit` **65 文件 / 322 用例**通过、`test:client-sdk-native` C# 6/6 + C++ 3/3 + Godot 3/3 共 **12/12** 通过、`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 与 `--features kcp` 零告警、`cargo test --all-targets` **400/400** 通过、`cargo test --lib --test audit_regressions_lib --features kcp` **44/44** 通过）
  - `test:module-host`、`test:game-project`、`test:game-project-dev`、`test:hotfix-load`、`test:hotfix-faults`：全部通过
  - `test:module-native-runtime`：通过（含 `module_native_dependencies.test.mjs` 6/6、`module_native_self_test.mjs --rust` 真实构建并实跑 `two module legacy + binary v2 Native V8 runtime acceptance passed`、`module_release_self_test.mjs` 与 `native_worker_lifecycle_self_test.mjs`）
  - `test:module-native-scaffold-runtime`：通过（真实 Rust 组合宿主编译、RPC 与优雅停机）
- **补充回归与文档测试**：
  - `node tools/run_cargo.mjs test --doc --locked -j 2`：**8/8** 通过（1 项正向 + 7 项 `V8ThreadToken`/`V8IsolateOwnerGuard` `compile_fail` 负向类型守卫）
  - `npm run test:audit-regressions`：**38/38** 真机实跑通过（`38 passed (executed), 0 static-only, 0 skipped, 0 failed / 38 total`）
  - `npm run test:module-install`：通过
- **未在本地 Windows 发布预检执行的项**：Linux `io_uring` 后端实测、长稳/大规模压测及跨仓 `TiangZ-Examples` 联调（远端 Linux/Windows CI 以发版标签工作流为准；DBProxy 真实 PostgreSQL 18.6 15/15 集成验收详见上述 `2fc9bad` / `v0.8.1` 证据）。
