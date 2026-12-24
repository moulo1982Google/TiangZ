# 版本记录

## 0.8.2 — 2026-12-24（正式版，标签 `v0.8.2`）

相对 0.8.1：开发依赖安全补丁版，修复 `security` 工作流（`npm run audit:dependencies`）报告的 `vite` 严重安全公告 `GHSA-p4f5-76q4-ffq7`（`npm=0, cargo=0, excepted=0`）。Rust/TypeScript 运行时源码、协议锁、Stable Core API（**236 个导出**，签名 `20a21ac5b59a`）、四端游戏客户端 SDK 以及远端套件依赖锁定（`TiangZ-DBProxy v0.8.1` `a4221f8`、`@tiangz/native-language-core v0.18.0` `0ebf292`、`@tiangz/developer-tools-core v0.16.6`）均无变更；宿主 `--version` 升至 `0.8.2`，升级后须重建宿主二进制、重新生成运行时启动包并重启 Process。完整发行说明见 [docs/releases/RELEASE-v0.8.2.md](docs/releases/RELEASE-v0.8.2.md)。

### 依赖安全修复

- **`vite` `8.3.5` → `8.4.6`（`package-lock.json`，`vitest@5.0.5` 传递开发依赖）：** 通过 `npm audit fix` 升级至修复版本，消除 `GHSA-p4f5-76q4-ffq7`（Vite 网络暴露开发服务器远程代码执行，Critical）；同步更新其传递开发依赖 `rolldown`（`1.2.16` → `1.6.0` 及其全平台 `@rolldown/binding-*` 可选包）、`@rolldown/pluginutils`（`1.0.1` → `1.1.2`）、`@oxc-project/types`（`0.156.0` → `0.164.0`）、`postcss`（`8.5.32` → `8.5.35`）、`source-map-js`（`1.2.2` → `1.3.0`）并新增 Windows 可选开发依赖 `napi-windows-process-start-time`（`0.1.0`）。生产依赖与 `Cargo.lock` 第三方 crate 均无变化；`codegen.manifest.json` 随 `package.json` 版本变更同步刷新。

## 0.8.1 — 2026-12-12（正式版，标签 `v0.8.1`，替代未发布标签 `v0.8.0`）

相对 0.8.0（已推送但未发布 GitHub Release 的标签 `v0.8.0`，保留原标签不动）：修复两项 GitHub Actions CI 阻断问题，运行时代码、协议锁、Stable Core API（**236 个导出**，签名 `20a21ac5b59a`）、四端客户端 SDK 与固定依赖（`TiangZ-DBProxy v0.8.1` `a4221f8`、`@tiangz/native-language-core v0.18.0` `0ebf292`）均无变更；宿主 `--version` 升至 `0.8.1`，升级后须重建宿主二进制、重新生成启动包并重启 Process。完整发行说明（含 v0.8 全部能力摘要与迁移约束）见 [docs/releases/RELEASE-v0.8.1.md](docs/releases/RELEASE-v0.8.1.md)。

### CI 与测试门禁修复

- **文档链接门禁（`docs/README.md`、`tools/verify_doc_links.mjs`）：** 移除 `docs/README.md` 对两份仅存于 `.git/info/exclude` 的本地外审归档文件的链接（保留本地磁盘文件不删除）；加固 `tools/verify_doc_links.mjs`，在 Git 仓库内改由 `git ls-files --cached --others --exclude-standard -z` 收集待扫描 Markdown（自动跳过被忽略文件），并在扫描后通过单次批量 `git check-ignore -z --stdin` 拦截指向 `.gitignore` 或 `.git/info/exclude` 的本地链接目标（报错 `[gitignored-target]`），在推送前即本地阻断此类断链泄漏。
- **纯 Node 单测/覆盖率与真实宿主测试解耦（`tests/runtime/external_wire_codec_client_roundtrip.spec.ts`、`tests/runtime/vitest.config.ts`、`tests/tsconfig.json`、`package.json`、`tools/run_test_matrix.mjs`）：** 将拉起 `target/debug/TiangZ` 的 `external_wire_codec_client_roundtrip` 测试迁出 `tests/unit/`（使用 `.spec.ts` 避开 `vitest.config.ts` 与 `TiangZ-Examples@v0.7.3` `coverage` 任务硬编码的 `tests/**/*.test.ts` 匹配），新增 `npm run test:external-wire-codec-roundtrip` 并接入 `tools/run_test_matrix.mjs` 的 `full` 矩阵（位于 `build runtime` 与 `test:module-host` 之后，覆盖 Win/Linux `verify` 与 Rust `llvm-cov`），同步纳入 `tests/tsconfig.json` 类型检查并更新相关文档引用。

## 0.8.0 — 2026-12-11（已推送标签 `v0.8.0`，未发布 GitHub Release，由 `v0.8.1` 替代）

相对 0.7.15：完整落地 v0.8 五大架构演进与三步文档重组及 `verify:doc-links` 静态门禁，固定依赖升级至 `TiangZ-DBProxy v0.8.1`（`a4221f8`，替代未发布 GitHub Release 的 `v0.8.0` 标签）与 `@tiangz/native-language-core v0.18.0`（`0ebf292`）。Stable Core API（`app/core/public-api.lock.json`）扩展至 **236 个导出**（签名 `20a21ac5b59a`）；宿主 `--version` 升至 `0.8.0`，升级后须重建宿主二进制、重新生成启动包并重启 Process。完整发行说明、DBProxy 迁移 `018`–`020` 不可逆回退限制与非阻断遗留清单见 [docs/releases/RELEASE-v0.8.0.md](docs/releases/RELEASE-v0.8.0.md)。

### 核心演进

- **TimerSystem 物理堆摘除与在途排空（`app/core/runtime/TimerSystem.ts`）：** `TimerEntry` 维护精确 `heapIndex`，`Cancel` 先删活动表并经 `removeAt` 物理摘除最小堆节点、清空 `callback`/`onCancelled` 引用再至多通知一次；`__update` 冻结到期快照并二次校验身份，修正重复定时器浮点边界；`InFlightCount` 计至回调与取消通知真实完成并阻塞 Hotfix 排空；`OnDestroy` 清理堆与表不触发 `onCancelled`。
- **Native Worker v2 二进制 ABI 与 `V8ThreadToken<'op>`（`src/native_worker.rs`、`src/v8_thread_token.rs`、`src/transport_lib.rs`）：** 在兼容旧字符串 `op_native_worker_call` 基础上新增二进制 v2 帧头（12B 小端 / 22B 黄金向量）与 4 个 Deno Host Ops、定长槽位代次退役防护、三态撤单 `CancelAck`（`removed`/`requested`/`tooLate`）、进程与单 Worker 两级 RAII 预算（计算前按 `max_output_bytes` 预留并在合法输出后 `shrink_to` 退还差额）、`GuardedBinaryDelivery`/`GuardedTextDelivery` 经 `ToV8` 精准按原 `worker_idx` 归还以及 `PendingWorkBreakdown` 去重在途分项；接入 `@tiangz/native-language-core v0.18.0` 模块二进制 Worker 代码生成与 V8↔Rust 互操作验收；将 `!Send + !Sync` 的 `V8ThreadToken<'op>`、`V8IsolateBinding`、`V8ThreadLocalCell<T>`、`EntityWritebackGuard` 收敛至唯一库 crate `tiangz_transport`。
- **Gate 端点级外部线协议编解码器与 `outer/tcp` 增量分帧器（`src/external_wire_codec.rs`、`src/config.rs`）：** 外部 listener 新增冷配置 `externalWireCodec`，内置 `tiangz-v1`（默认零拷贝）、`external-envelope-v1`（6B `"XE"`）、`custom-tcp-frame-v1`（仅 `outer/tcp`，10B `"TZCF"` 自定义增量分帧）与 `session-stateful-v1`（14B `"XS"` 每连接 XOR 掩码，不进广播缓存）；`audience=inner` 禁配非默认 codec；增量分帧器强制 `consumed > 0`、`maxPartialFrameBytes`、仅完整帧边界重置的 `partialFrameTimeoutMs` 与 `BufferBudget` 实时记账；新增兼容 Node TCP 客户端直连真实 Gate 的 `custom-tcp-frame-v1` 端到端往返测试。
- **跨机资源租约栅栏、Gate 就绪屏障与构造期只读能力声明（`app/core/process/ResourceLeaseFence.ts`、`InternalFrameProtocol.ts`、`EntryScene.ts`、`src/transport.rs`）：** 新增 `InternalFrameMsgCode.ResourceLease (29995)` v1 信封（28B 固定头 + 4 段 UTF-8 + 内嵌帧，与 `Trace 29996` 最多叠放 2 层）及错误码 `ResourceLeaseFenceRejected (1018)` / `CapabilityUnsupported (1019)`；`ResourceEpochFenceTable` 严禁 TTL 淘汰并支持 `AdvanceAuthorityEra` 支配清理与 `ForgetFloor(key)`；`installGateLeaseFloor` 原子安装下界并清洗 TS 旧代可覆盖下行（返回 `ready: true`，保留已提交 `committedFactEventId` 事实并按 `16384` 上限 FIFO 去重）；移除可变 `EntryScene.setRuntimeCapabilities()` 改为构造期只读 `EntrySceneOptions.runtimeCapabilities`；收口 `module_model_export_probe.mjs` 仅接受结构化 `tiangz.model.check-unavailable` 信号。
- **文档重组与静态门禁（`docs/`、`tools/verify_doc_links.mjs`）：** 完成三步文档整理（修复断链并新增 `verify:doc-links` 门禁；归档 v0.7/legacy 至 `docs/history/` 与发布说明至 `docs/releases/`；将 `docs/ai/project-context.md` 与 `docs/ai/business-development-manual.md` 精简为 `<= 30,720` UTF-8 字节的当前事实权威版）。

### 依赖与兼容性

- **`TiangZ-DBProxy` `v0.7.8` → `v0.8.1`（`a4221f8`，替代未发布标签 `v0.8.0`）：** 升级 Rust 客户端三包与 `@tiangz/dbproxy-sdk`，引入生产者幂等回执水位线与 `dbproxy_producer_sealed_epochs` 清理（迁移 `018`）、不可变追加事实冷热归档存储 API（迁移 `019`）、`LeaseAuthority` 与 `dbproxy_lease_requests` 清理（迁移 `020`），精确兼容含 `v0.7.8` 在内的 8 个历史协议指纹。迁移 `018`–`020` 无 DOWN 迁移且禁止直接降级回 `0.7.x`（迁移 `018` 开发库原地更新须清空重建；冻结提交 `2fc9bad` 已完成 15/15 真实 PG 18.6 验收 `RunId = v08_pg_accept_20261211_final`）。
- **`@tiangz/native-language-core` `v0.17.3` → `v0.18.0`（`0ebf292`）：** 新增 `.native` `worker` 异步二进制语法校验与 TS/Rust v2 代码生成。
- **升级影响：** 宿主 `--version` 升至 `0.8.0`，须重新编译宿主、重新生成运行时启动包并重启 Process；`app/core/public-api.lock.json` 锁定 **236 个 Stable exports**（签名 `20a21ac5b59a`）；四端客户端 SDK 默认 `tiangz-v1` 线格式保持兼容。

## 0.7.15 — 2026-12-08（正式版，标签 `v0.7.15`）

相对 0.7.14：将固定依赖的 `TiangZ-DBProxy` Rust 客户端与 TypeScript SDK 从 `v0.7.7` 升级到 `v0.7.8`（`0e168f8`），并同步将 `Cargo.lock` 中的 `serde_json` 从 `1.0.151` 升级至 `1.0.157`，修复 `RUSTSEC-2026-0649` 与 `RUSTSEC-2026-0650` 安全公告；wire 协议格式、协议指纹、Stable Core API（212 个导出）与四端游戏客户端 SDK 源码均不变。宿主 `--version` 升至 `0.7.15`，升级后须重建宿主并重启 Process。

### 依赖

- **`TiangZ-DBProxy` `v0.7.7` → `v0.7.8`（`0e168f8`）：**
  - DBProxy 自身 `Cargo.lock` 升级 `serde_json`（`1.0.151` → `1.0.157`），服务端、存储、Rust 客户端与 TypeScript SDK 无代码改动。
- **`serde_json` `1.0.151` → `1.0.157`（`Cargo.lock`）：**
  - 修复 `RUSTSEC-2026-0649` 与 `RUSTSEC-2026-0650` 安全公告（随依赖解析新增 `foldhash v0.2.0`）。
- **升级影响：** 宿主 `--version` 升至 `0.7.15`，须重新编译宿主、重新生成运行时包并重启 Process；四端游戏客户端 SDK（C#/C++/Godot/TS）与既有协议锁逐字节不变，无需因本版重编游戏客户端。

## 0.7.14 — 2026-12-06（正式版，标签 `v0.7.14`）

相对 0.7.13：将固定依赖的 `TiangZ-DBProxy` Rust 客户端与 TypeScript SDK 从 `v0.7.6` 升级到 `v0.7.7`（`bf029d71`）；wire 协议格式、协议指纹、Stable Core API（212 个导出）与四端游戏客户端 SDK 源码均不变。宿主依赖的 DBProxy 客户端与运行时绑定变化，升级后须重建宿主并重启 Process。

### 依赖

- **`TiangZ-DBProxy` `v0.7.6` → `v0.7.7`（`bf029d71`）：**
  - **Rust 客户端三包（`tiangz-dbproxy-client/core/protocol`）：** 多节点按两候选游标轮换并切分剩余请求预算；发帧前校验长度并维护单调帧计数活性；重连前记录 `first_may_have_sent`，仅对首次可能已发出的写请求将备用节点执行前拒绝/畸形响应收敛为首次连接错误（保留结果未知语义）；`SnapshotFlushQueue` 改为取消安全的先窥视后出队实现并增加默认 `65_536` 上限；core/protocol 增加 NUL 字节及 `> i64::MAX` 持久化字段校验。
  - **TypeScript SDK（`@tiangz/dbproxy-sdk`）：** Node `Buffer`/`Uint8Array` 延迟发送、重试与返回边界统一做防御性深拷贝；`ApplyTradeTransaction` 键与标识按确定性 UTF-8 字节序比较；拒绝孤立 UTF-16 代理项并支持增补字符；补齐响应身份、`Save`/`SaveMulti` disposition 与期望版本号递增校验。同步修正 `tests/unit/dbproxy_request_budget.test.ts` 夹具中未按 `expectedRevision + 1n` 返回的 mock 版本号（生产代码未改）。
- **工具（`tools/`）：** `test_step_job.ps1` 增加基于 `v1:` 与 C# 源码 SHA-256 的本机程序集 DLL 缓存（`%LOCALAPPDATA%\TiangZ\cache\test-step-job`），避免 Windows 下每次子步骤重复触发 `Add-Type`/`csc.exe` 约 30 秒编译开销，并保留只读/锁冲突时的内存编译兜底；同步将 `check_module_model_exports.mjs` 的 `model-exports` 默认超时从 `30_000ms` 放宽到 `120_000ms`（保留 `--timeout-ms` 参数覆盖与 300s 外层上限）。
- **升级影响：** 宿主 `--version` 升至 `0.7.14` 且 DBProxy 客户端依赖更新，须重新编译宿主、重新生成运行时包并重启 Process；四端游戏客户端 SDK（C#/C++/Godot/TS）与既有协议锁逐字节不变，无需因本版重编游戏客户端（若从 0.7.12 及更早版本跨版本升级，仍须同步 0.7.13 的客户端 SDK 改动）。

## 0.7.13 — 2026-12-04（正式版，标签 `v0.7.13`）

相对 0.7.12：全仓异常隔离、Rust/C++ FFI 与 KCP 边界、四端客户端 SDK（TS/C#/C++/Godot）及静态门禁与跨语言回归套件加固。Stable Core API（212 个导出）与既有协议锁保持逐字节不变；宿主与客户端 SDK 源码均有改动，升级后须重建宿主并重新同步客户端 SDK 副本。

### 变更

- **TS 运行时与核心组件隔离（`app/core`）：** `EntryScene` 单向 `actor-location` 帧捕获追加 22 字节信封头超 `MAX_SCENE_FRAME_LEN (1 MiB)` 的同步错误，`drainOrdered` 与转移回放 `finishActorTransfer` 逐帧隔离（保留 `1011` 过载断链）；`ProtocolRegistry` 通过私有参数记录完整 `Error` `cause`/`code` 日志而不改公开签名；`Logger` 改用祖先栈 `Set<object>` 检查循环引用并传 `toJSON(key)`，保留非环共享 DAG 对象输出；`BroadcastHub` 修正无参 `Promise.reject()`、两参 `.then` 防重入、`pump` 循环迭代退栈以及多子批异步等待 `Promise.allSettled`；`EntityTransfer` 强制 `Rollback` 同步并保留 `Dispose()` 失败记录与 `AggregateError`。
- **Rust 宿主与 C++ FFI（`src/`、`build.rs`）：** `navmesh_shim.cpp` 显式引入 `<exception>`、使用 `noexcept` 无堆分配错误写入与 `extern "C"` `try/catch`，`tz_navmesh_find_path` 改用栈缓冲 `corridor[256]`，`build.rs` 分靶编译第一方 shim 与第三方库并零告警；`ConnectionWriters` / `HttpPendingRequests` 兼容毒化锁恢复；`NativeWorker` 通过单一 `JobGuard` `Drop` 统一结算及 unwind 排空；`KcpSession`、`kcp_client` 超时溢出前置拦截与 `kcp_wire::read_u32/u64` `Option` 边界收紧；`Cargo.toml` 默认禁止未加说明的 `unsafe` 块及 `unsafe_op_in_unsafe_fn`。
- **四端客户端 SDK（`client_sdk/`）：** TS `NativeTransport.close` 用 `try/finally` 收口未完成连接并在 `RpcSocket` 同步发送抛错时清理 pending 与定时器；C# `RpcSocket` 增加 `ConnectAsync` 单飞防泄漏、`PendingCall` 取消竞态消除、`SendFrameAsync` 拆分连接令牌并在无法关联的损坏帧上停猜改报 `HandlerError`；C++ `RpcSocket` 改用超时快照回调、析构 `noexcept` 隔离与异常回调收口；Godot `proto_reader.gd` 与 `codegen_godot_client_sdk.mjs` 修复负 varint/溢出变长整数与截断校验，失败返回 `error=1004` 并向父级传递 `{}`。
- **静态门禁、模块编译与回归套件（`tools/`、`tests/`、`.github/workflows/verify.yml`）：** `tsconfig.json` 开启 `isolatedModules`、`noImplicitOverride` 等严格选项；`@hotfixFor` 静态规则与模块编译器禁止 ES `#private` 成员，`runModuleCompiler`/`verifyModuleBridge`/`dependencyDiagnostics`/`game_module_catalog` 修复 Windows 8.3 短路径（如 `RUNNER~1`）与路径别名导致漏检；`build_module_native.mjs` 同时核对 `v8` 原始与真实盘符以兼容 `.cargo` 跨盘目录联接；`client_sdk_native_self_test.mjs` 用局部 Win32 Job 隔离 MSVC 编译以回收 `vctip`；新增 38 项跨语言回归门禁（`npm run test:audit-regressions`，区分真机实跑/静态检查/跳过/失败四态），并将 C#、C++、Godot（Ubuntu CI 装配 headless Godot 4.4）及 `--features kcp` 检查接入 `verify:quick`。
- **升级影响：** 宿主 `--version` 升至 `0.7.13` 且运行时与 Native/KCP 源码有变更，须重新编译并重启 Process；使用 C#、C++、Godot、TS 客户端 SDK 的下游工程须重新同步 SDK 副本并重建客户端。

## 0.7.12 — 2026-12-04（正式版，标签 `v0.7.12`）

相对 0.7.11：只改模块游戏配置生成工具，放开 Luban 单模板输出上限。Rust 运行时、协议、Stable API 导出、TypeScript 类型、客户端 SDK 与依赖不变。宿主 `--version` 变为 0.7.12，使用启动器版本核对的工程需重建宿主。

### 变更

- **模块游戏配置：Luban 单模板输出上限从 1,048,576 提高到 8,388,608 字符。** 新增 TiangZ 自己的 Luban 插件代码目标 `tiangz-typescript-json`（`tools/third_party/luban/plugins/tiangz-typescript-json`，走 Luban 官方插件机制，不改收录的 Luban 4.10.2）：继承官方 `typescript-json`，模板目录相同，只把 Scriban `TemplateContext.LimitToString` 显式设为 8,388,608。`codegen_module_game_config` 每次把收录的 Luban 复制到暂存目录再放入插件，用 `dotnet exec --additional-deps` 运行（`tools/luban_plugin.mjs`）；上限常量随之改为 8,388,608，截断与语法检查保留作兜底，90% 告警线按新上限计算。插件 DLL 预构建入库，`plugin.json` 登记哈希，`tools/build_luban_plugin.mjs` 负责重建与核对（需要 .NET 8 SDK；生成器与 CI 只需 .NET 8 Runtime）。
- `module_game_config_limit_self_test`：插件目标与官方目标在 20 张表夹具上（官方模板与去注释模板两种）逐字节相同；170 张表（超过官方上限）两端完整生成并通过严格类型检查；只客户端或两端超过 8,388,608 时整次生成失败且两端已发布产物不变；插件与生成器的上限常量一致。原来“170 张表必须失败”的断言随上限变化改为必须成功。
- 升级影响：低于 1,048,576 字符的现有生成物逐字节不变，`schemaFingerprint` 不变，不需要重新生成、重启 Process 或重建客户端。直接调用收录的官方 `Luban.dll` 自行生成或比对 `schema.ts` 的下游脚本，在生成物超过 1,048,576 字符后会截断；应改用 `stageLubanWithPlugin` 与 `-c tiangz-typescript-json`。

## 0.7.11 — 2026-11-27（正式版，标签 `v0.7.11`）

相对 0.7.10：模块游戏配置生成器的客户端目标也改用去注释块模板；Rust 依赖安全补丁（0.7.10 的遗留）。Rust 运行时行为、协议、Stable API 导出、TypeScript 类型与客户端 SDK 不变。宿主 `--version` 变为 0.7.11，使用启动器版本核对的工程需重建宿主。

### 依赖

- **RustSec 安全补丁（0.7.10 遗留）。** `cargo update -p quinn-proto -p quinn-udp -p url`，`Cargo.lock` 只改 4 个包且都在原次版本内：`quinn-proto` 0.11.18 → 0.11.19（RUSTSEC-2026-0523、RUSTSEC-2026-0524）、`quinn-udp` 0.5.15 → 0.5.16（RUSTSEC-2026-0538）、`url` 2.5.8 → 2.5.9（RUSTSEC-2026-0592）、`form_urlencoded` 1.2.2 → 1.2.3。本地 `npm run audit:dependencies` 通过（npm=0、cargo=0）。

### 变更

- **模块游戏配置：客户端 `schema.ts` 也改用去注释块模板，与服务端一致。** 0.7.10 只给服务端目标换了模板，客户端目标仍用 Luban 官方带注释模板，注释块约占客户端 `schema.ts` 的两成多，客户端会比服务端先撞上 Luban 单模板 1,048,576 字符的输出上限。现在 `codegen_module_game_config` 对客户端目标同样传 `--customTemplateDir tools/third_party/luban/server-templates`（目录名不变）。一个约 1,600 个顶层声明的下游模块实测：客户端渲染结果从 948,815 字符降到 725,089 字符（剩余从 99,761 增到 323,487），顶层导出、类成员与去掉注释后的打印结果逐一相同；服务端产物逐字节不变。代价是客户端编辑器里不再有表、字段与枚举的注释悬停说明，字段含义以表格定义为准。
- `module_game_config_limit_self_test` 夹具增加客户端目标：140 张带注释的表在两个目标上都超过官方模板的上限，生成后两端都无注释块、完整且严格类型检查通过；只让客户端多出 30 张表时整次生成必须失败（报客户端截断），服务端与客户端已发布产物都不变。原自测“客户端保留注释”断言改为“客户端无注释块且仍导出表类型”。
- 升级影响：已有模块的客户端 `schema.ts` 只少了注释块（导出符号、类型与解码代码不变），但字节与客户端清单里的 `schemaFingerprint` 会变，升级后须重新运行配置生成并提交、重新构建客户端；服务端 `schema.ts`、`fingerprint.ts`、`server.json` 与清单不变，不需要重启 Process。直接调用 Luban 自行生成或比对客户端 `schema.ts` 的下游脚本，须同样给客户端目标加 `--customTemplateDir tools/third_party/luban/server-templates`，否则会把注释差异误报为结构变化。

## 0.7.10 — 2026-11-24（正式版，标签 `v0.7.10`）

相对 0.7.9：只修正模块游戏配置生成工具。Rust 运行时、协议、Stable API 导出、TypeScript 类型、客户端 SDK 与依赖不变。宿主 `--version` 变为 0.7.10，使用启动器版本核对的工程需重建宿主。

### 遗留

- `dependency-audit` 为红（main 自 2026-11-16 起即如此）：`quinn-proto` 0.11.18、`quinn-udp` 0.5.15、`url` 2.5.8 有新的 RustSec 公告。本版不改 `Cargo.lock`，补丁（试算只改这三个包与 `form_urlencoded`，均为同次版本内升级）留到 0.7.11，详见 docs/releases/RELEASE-v0.7.10.md。

### 修正

- **模块游戏配置：服务端 `schema.ts` 超过 Luban 单模板输出上限时不再被静默截断。** Luban 4.10.2 自带的 Scriban 7 把单个模板的渲染结果限制在 1,048,576 字符，超出后截断并接 `...`，Luban 与 `codegen_module_game_config` 仍以 0 退出，只有之后的 `tsc` 报语法错误。现在服务端目标改用删除了注释块的 `typescript-json` 模板（`tools/third_party/luban/server-templates`，其余与官方模板逐字相同），同样的表集合约少两成字符；生成器在发布前检查服务端与客户端的每个 `schema.ts`，以 `...` 结尾或 TypeScript 语法诊断不为零即失败且不覆盖已有产物，达到上限 90% 时在标准错误输出告警。客户端生成物不变。
- 升级影响：已有模块的服务端 `schema.ts` 只少了注释块（导出符号、类型与解码代码不变），但字节与 `schemaFingerprint` 会变，升级后须重新运行配置生成并提交，属于 Model 变化，部署需重启 Process；直接调用 Luban 自行比对服务端 `schema.ts` 的下游脚本须同样给服务端目标加 `--customTemplateDir tools/third_party/luban/server-templates`。

## 0.7.9 — 2026-11-02（正式版，标签 `v0.7.9`）

相对 0.7.8：只把套件内依赖对齐到各仓库最新标签。服务端运行时行为、协议、Stable API 导出、TypeScript 类型与客户端 SDK 不变。宿主 `--version` 变为 0.7.9，使用启动器版本核对的工程需重建宿主。

### 依赖

- **套件内依赖对齐到各仓库最新标签。** DBProxy 的 Rust 客户端三个包（`tiangz-dbproxy-client/core/protocol`）与 TypeScript SDK `@tiangz/dbproxy-sdk` 从 `v0.7.3` 改为 `v0.7.6`；`@tiangz/native-language-core` 从 `v0.17.2` 改为 `v0.17.3`（依赖安全补丁）。DBProxy 0.7.4–0.7.6 只改服务端，客户端与 SDK 代码与 0.7.3 相同，宿主行为不变。`Cargo.lock` 与 `package-lock.json` 只改这四个包的版本与提交；`codegen.manifest.json` 随 `package.json` 重新生成。Developer Tools Core（`v0.16.6`）与 coverage 用的 Examples（`v0.7.3`）已是最新。

## 0.7.8 — 2026-11-02（正式版，标签 `v0.7.8`）

相对 0.7.7：只改依赖与套件内其他仓库的版本。服务端运行时行为、协议、Stable API 导出、TypeScript 类型与客户端 SDK 不变。宿主 `--version` 变为 0.7.8，使用启动器版本核对的工程需重建宿主。DBProxy 依赖仍固定 `v0.7.3`。

### 依赖

- **Developer Tools Core `v0.16.3` → `v0.16.6`。** 新标签只升级依赖：`@modelcontextprotocol/server` 2.4.0、`zod` 4.6.7（并把这两个依赖的下限提高到修复版本，下游按自己的锁文件安装也不会解析到旧版本）。设计规则、依赖规则、Hotfix 类规则与 MCP/CLI 合同和 0.16.3 相同（`packages`、`extension/src`、`tools` 源码无差异）。本仓库锁文件里这两个包在 0.7.7 已是修复版本，这次只更新 Core 本身的解析提交。
- **coverage 工作流使用 TiangZ-Examples `v0.7.3`**（原 `v0.7.2`）：客户端 SDK 副本已同步到 0.7.7，并修了它自己的依赖公告。

## 0.7.7 — 2026-11-01（正式版，标签 `v0.7.7`）

相对 0.7.6：TypeScript 与 C# 客户端 SDK 的远端关闭顺序修正，依赖安全补丁。服务端运行时行为、协议、Stable API 导出与 TypeScript 类型不变；客户端 SDK 接口不变。宿主 `--version` 变为 0.7.7，使用启动器版本核对的工程需重建宿主。DBProxy 依赖仍固定 `v0.7.3`。

### 修正

- **TypeScript 客户端 SDK：远端关闭时不再丢掉已经收到的 RPC 回复。** 传输层先投递帧、后通知关闭，`RpcSocket` 原来在 `onclose` 时立即拒绝全部等待中的 RPC，回复帧虽已入队却在 `update()` 泵送时找不到等待者而被丢弃，调用方只看到“连接关闭”。实际后果之一：重连回复里服务端已换发的新凭证没被保存，下次用旧凭证重试被拒、玩家回到登录页。现在回复已在队列里的 RPC 留给 `update()` 按到达顺序交付，其余照旧立即拒绝；队列泵空后剩余的用关闭原因拒绝，原有超时不变；入站队列溢出与本地 `close()` 仍立即拒绝全部。调用方需要注意：`call()` 可能在连接已经是 `closed` 之后成功返回。帧、协议与 SDK 接口不变。
- **C# 客户端 SDK：远端关闭改由主线程 `Update()` 处理。** 原来接收线程收到关闭后直接 `Close()`：拒绝全部等待中的 RPC、清空入站队列（顶号通知等单向消息也一起丢掉），并在网络线程上触发 `Closed` 事件。现在接收线程只记下关闭原因，`Update()` 分发完关闭前收到的全部帧后再执行 `Close()`，`Closed` 事件在调用 `Update()` 的线程触发；与 C++ SDK 的行为一致。没有回复的 RPC 改为在下一次 `Update()` 时失败（原来立即失败），仍未调用 `Update()` 时由原有超时兜底。连接在没有关闭帧的情况下中断时，现在也会按远端关闭处理（原来接收循环静默退出、等待中的 RPC 只能超时）。

### 依赖

- **安全补丁（恢复定时 `dependency-audit`）。** 全部在原版本范围内升级，没有新增例外。Rust：`rustls-webpki` 0.103.15 → 0.103.16（RUSTSEC-2026-0382，可能接受已不受信任的 emSign 中间证书）、`webpki-root-certs` 1.0.9 → 1.0.11（RUSTSEC-2026-0383，移除 emSign ECC Root CA - G3），`Cargo.lock` 只改这两个包。npm：`@modelcontextprotocol/server`/`core` 2.0.0 → 2.4.0（经 Developer Tools Core 引入，三条高危）、`zod` 4.4.3 → 4.6.7、`vite` 8.2.2 → 8.3.5（含 launch-editor）、`vitest` 与 `@vitest/coverage-v8` 5.0.0 → 5.0.5（两者互相精确固定，`package.json` 范围改为 `^5.0.5`）。npm 与 cargo 审计均为 0 条。

## 0.7.6 — 2026-10-16（正式版，标签 `v0.7.6`）

相对 0.7.5：新增崩溃诊断（默认关闭）。运行时行为、协议、Stable API 导出与 TypeScript 类型不变（新增的配置只在宿主内使用，不投影给业务 V8）。宿主 `--version` 变为 0.7.6，使用启动器版本核对的工程需重建宿主。DBProxy 依赖仍固定 `v0.7.3`（同日发布的 DBProxy 0.7.4 只增加其服务端的同名能力，宿主客户端无需改）。

### 新增

- **崩溃诊断（默认关闭）。** 新配置 `process.diagnostics.crash`（`enabled`、`directory`、`recentLogLines`、`miniDump`、`coreDump`、`maxReports`、`maxDumps`），环境变量 `TIANGZ_CRASH_DIAGNOSTICS=on|off` 优先于配置。启用后：Rust panic 同步写报告（强制回溯、最近日志；每 10 秒最多一份，被限流的最后一份在运行线程或主线程致命退出时补写为 `deferred: true`）后再交给原钩子，退出码与 catch_unwind 行为不变；tracing 上增加有界的最近日志缓冲，补上非阻塞日志在硬崩溃时丢失的尾部；V8 内存耗尽、接近堆上限（只记录、不扩容）与致命错误写报告；Windows 未处理异常由预建写入线程写文本记录与可选 MiniDump；Linux 启动时放开 `RLIMIT_CORE`；Watcher 为子进程意外退出写记录（NTSTATUS 或信号与 core 标志解码、是否重启、同 pid 的报告文件）。崩溃目录按进程名限制文件数，Unix 上目录 0o700、文件 0o600。报告格式 `format_version: 1` 与 DBProxy 共用。自测变量 `TIANGZ_CRASH_SELF_TEST` 只在配置显式写明 development/test 环境时生效。Process 运行线程现命名为 `process-runtime`（只影响日志与报告中的线程名）；改用 `thread::Builder` 后，该线程创建失败从 panic（退出码 101）变为返回错误（退出码 1）。配置不投影给 TS，Stable API 不变；需重建宿主。release 构建的回溯没有行号（未改 release profile）。详见 [崩溃诊断](docs/design/crash-diagnostics.md)。

### 依赖

- 直接依赖新增 `windows-sys` 0.61.2（仅 Windows，Win32 调试/线程/文件特性）与 `libc` 0.2.189（仅 Unix）；两者原本已在依赖树中，`Cargo.lock` 只增加两条依赖边，没有新包。

## 0.7.5 — 2026-10-15（正式版，标签 `v0.7.5`）

相对 0.7.4：依赖的 DBProxy 从 `v0.7.0` 升到 `v0.7.3`，rustls 安全补丁；套件发布附件生成器、开源社区文件与 Codecov 覆盖率上传（TypeScript 与 Rust）。协议、配置字段与 Stable API 导出不变；Runtime 行为只修正一处延迟指标命名。宿主 `--version` 变为 0.7.5，使用启动器版本核对的工程需重建宿主。

### 依赖

- **DBProxy `v0.7.3`。** 宿主内置的 Rust 客户端（`tiangz-dbproxy-client/core/protocol`）与 TypeScript SDK `@tiangz/dbproxy-sdk` 都改为固定 `v0.7.3`。新增错误码 `DbProxyErrorCode.OperationExpired`（2007）：多记录事务回执超过服务端保留期（`storage.operationReceiptRetentionDays`，默认 30 天）被回收后，再查询或用原操作号提交得到它，表示结果未知、不能当成没执行过。宿主把错误码原值传给 TypeScript，因此业务现在能直接区分它；旧宿主收到的是 `Internal`。协议、读写语义与其他 SDK 接口不变；DBProxy 服务端 0.7.3 仍接受 0.7.0 客户端，服务端与宿主可以分别升级。服务端升级规则（同库实例一起升级、退休执行后不能回滚）见 DBProxy 的 `docs/releases/RELEASE-v0.7.3.md`。
- **rustls 0.23.45 → 0.23.46（安全补丁）。** 修复 RUSTSEC-2026-0346（客户端会话值的 `Debug` 输出泄露 TLS 密钥）、0347、0348、0349；锁文件只改这一个包。

### 修正

- **延迟指标名含 `#` 时不再被拆错。** `LatencyRecorder` 原来按“名字#msgcode”拼键、快照时再拆回：名字带 `#` 且无 msgcode 时得到错误的名字与 NaN，`"a#1"`（无 msgcode）与 `"a"`（msgcode 1）合并成同一指标。现在指标自己记住名字和 msgcode。框架内置指标名都不含 `#`，快照输出格式不变。

### 发布工具

- **套件发布通用附件生成器。** 新增 `npm run release:suite-docs`（`tools/release/suite_release_docs.mjs`）：按配置文件为一次套件发布生成清单、依赖审计、发布后测试执行单与 SHA256SUMS，哈希、提交、树、CI 运行和审计结果都从 git、GitHub CLI 与实际文件读取，缺附件或读不到 CI 运行时报错、不写出半成品；`tools/release/suite-release.example.json` 是配置示例，`npm run test:release-suite-docs` 是单元测试，并登记进快速测试矩阵。

### 社区文件

- **补齐开源社区文件。** 新增 `SECURITY.md`（通过 GitHub 私密漏洞报告提交，说明支持的版本）、`CONTRIBUTING.md`、`CODE_OF_CONDUCT.md`、Issue 模板（缺陷、功能建议，关闭空白 Issue）和 PR 模板。不改变任何运行行为。

### CI

- **代码覆盖率上传 Codecov。** 新增 `coverage` 工作流：框架自带测试加 TiangZ-Examples（`v0.7.2`）的外置游戏场景，沿用 `vitest.config.ts` 的原 Core 门槛，把 `lcov` 报告上传 Codecov（仓库密钥 `CODECOV_TOKEN`）；README 增加覆盖率徽章，`codecov.yml` 先把项目与补丁检查设为只提示。只统计 `app/core` 的 TypeScript，不含 Rust 运行时。`tools/integration_coverage.mjs` 把多出的命令行参数原样交给 vitest。本机合并运行 428 项通过，语句 80.62%、分支 72.64%、函数 86.45%、行 82.88%。
- **补低覆盖文件的单测。** `HostDbProxyTransport`（全部接口的转换、批量逐条错误、错误码原值透传含 2007、畸形 uint64 拒绝、请求期限校验）、协议编解码 `binary`、进程桥 `ProcessBootstrap`（宿主事件批次分发与截断/未知类型/多余字节报错）、`SceneMessageHelper`、`PrepareGlobalIds`、`LatencyRecorder`。`app/core` 行覆盖 82.88% → 约 85%。
- **Rust 运行时覆盖率。** `coverage` 工作流新增 `rust` 任务：用 `cargo llvm-cov show-env` 给构建加统计，把整个 `npm run verify` 跑一遍，Rust 单测和启动真实调试宿主的工具自测都计入；`src/bin` 压测工具与 `*_tests.rs` 不计入。Codecov 按 typescript / rust 两个标记分开显示。首次结果行覆盖 87.08%（19,810 行）。

## 0.7.4 — 2026-10-13（正式版，标签 `v0.7.4`）

相对 0.7.3：开发检查前移，并补充 AI 开发规则。Runtime 行为、协议、配置字段与 Stable API 导出不变；Model 导出校验失败时增加模块、导出路径等诊断上下文，合法与非法的判定不变。依赖 quinn-proto 升到 0.11.18（安全补丁）。宿主 `--version` 变为 0.7.4，使用启动器版本核对的工程需重建宿主。

### 新增

- **真实 Model 导出预检。** 游戏工程检查（`checkGameProject`，即工程的 `npm run check`）在类型检查之后，用真实 Core 的 `defineGameModule` 加载并校验模块 Model；冻结的 `Set`、类实例等非法导出在启动前失败，诊断为 `tiangz.model.invalid-export`。检查环境缺失时报 `tiangz.model.check-unavailable`，不当作通过。
- **合并后协议撞号检查。** 两个分支各自新增消息、Git 无冲突地合并出重复消息号时，协议生成检查会失败并给出冲突双方。
- **检查阶段结果与身份。** 工程检查逐阶段记录命令、起止时间、退出码、实际用例数与诊断，状态区分 passed、failed、unavailable、timed-out、aborted、skipped；unavailable 与 skipped 不算通过。
- **AI 开发规则。** 技能与 Cindy 补充 Model 导出、合并后协议检查、持久化无变化操作的身份、领域接线、目标端实际执行等规则；设计工具依赖升到 `tiangz-developer-tools` v0.16.3。

### 依赖

- quinn-proto 0.11.17 → 0.11.18（安全补丁）。Stable API 声明锁的内部声明图随诊断改动更新，Stable 导出不变。

## 0.7.3 — 2026-10-11（正式版，标签 `v0.7.3`）

相对 0.7.2：只改开发工具，开发锁残留时自动清除。Runtime、协议、配置字段与 Stable API 不变；Rust 源码未改，但宿主 `--version` 随包版本变为 0.7.3，使用启动器版本核对的工程需重建宿主。

### 修正

- **开发锁残留时自动清除。** `.tiangz-dev.lock` 原来发现锁就拒绝，命令被直接终止（例如 Windows 上关闭控制台窗口）后每次都要人工删锁。现在遇到已有锁时，只有确认记录的进程已退出才清除并继续，同时在 stderr 打印一行原锁的 PID、action 与 startedAt：PID 不存在，或该 PID 现属于锁写入之后才启动的进程（PID 被复用；Windows 用 CIM `CreationDate`，Linux 用 `/proc` 启动身份，macOS 等用 `ps -o lstart=`）。锁内容无法识别、来自其他主机、读不到进程信息时照旧拒绝。清除经 `.tiangz-dev.lock.takeover` 独占文件串行化并逐字节复核，并发命令只有一个接管；接管文件已存在时报错附带接管者的 PID/action/startedAt，无权限删除残留锁（`EACCES`/`EPERM`）时提示手动处理且不继续，连续被其他命令抢先时提示重试。墙钟在持锁进程启动后、写锁前大幅回拨，以及同名主机或容器共用工程目录，不在保证范围内，见设计文档。锁新增 `hostname`、`token`（Linux 另有 `processIdentity`）字段，旧格式锁仍可识别；释放只删除带自己 token 的锁。只判断记录的 Node 进程，不检查或停止其 Watcher/宿主子进程。设计见 `docs/design/dev-lock-stale-cleanup.md`；回归 `node --test tools/game_project_lock.test.mjs` 已列入 `verify:quick`。Runtime、协议与 Stable API 不变，不需要重建宿主。

## 0.7.2 — 2026-10-11（正式版，标签 `v0.7.2`）

相对 0.7.1：新增 Watcher 持续重启策略，修正两个宿主问题，deno_core 升到 0.412。协议与 Stable API 不变；新配置字段 `restart.policy` 只有 0.7.2 宿主认识。需重建宿主（游戏模块 Native crate 改为 `deno_core = "0.412"`）并重启。期间的内部候选 `v0.7.2-rc1`、`v0.7.2-rc2` 只做长稳，不发 GitHub 发布；苟道三国在 rc2 上完成 8 小时带数据库长稳（跳帧 0、错误 0、死信 0），Gate 原生内存缓慢增长待后续单独评估。

### 新增

- **Watcher 持续重启策略。** `process.lifecycle.restart.policy` 新增 `persistent`：子进程意外退出后按 `backoffScheduleMs`（默认 1/5/30/120 秒，最后一项重复）一直重试，重启后稳定运行 `stableAfterMs`（默认 10 分钟）连续计数清零；**只隔离该进程，永不因它停止整组**。默认 `bounded` 与 0.7.1 完全相同（预算耗尽仍整组失败收束）。需求来自苟道三国：部署机器内存不稳定，偶发崩溃须自动恢复且只影响该进程。0.7.1 宿主会拒绝含 `policy` 的配置，须与 0.7.2 宿主一起升级。设计见 `docs/design/watcher-restart-policy.md`。

### 修正

- **异步续体访问 DBProxy 不再中止宿主。** Process 主循环在有在途异步任务时补跑 V8 微任务（0.7.1 起，来自“异步结果唤醒空闲循环”），补跑前没有进入 JS 事件循环的 Tokio 上下文。续体在微任务里发起异步 op，deno_core 调用时立即轮询一次，需要 Tokio 定时器的 op（DBProxy 请求期限 `timeout_at`）panic：`there is no reactor running`；panic 发生在不能展开的 V8 回调里，进程直接中止。苟道三国带数据库的开发服务器登录读区服目录时稳定复现；内存模式不受影响。补跑改为在上下文内执行（`run_microtasks_in_event_loop`）；其余执行 JS 的入口已核对，宿主事件推送只入队或兑现 Promise，续体在已进入上下文的事件循环泵里运行。新增回归测试：微任务续体调用需要 Tokio 定时器的期限 op，修复前同样中止，修复后正常完成。DBProxy 期限语义不变。

### 依赖

- **deno_core 0.411 → 0.412。** 随之升级 deno_ops 0.288、serde_v8 0.321、deno_v8 0.4、deno_inspector_server 0.33；V8 仍为 150.4.0（预编译库可复用），deno_error 仍为 0.7.1（deno_core 固定）。0.412 主要是内存修正：错误堆栈的 source map 缓存改为有上限的 LRU（此前长期运行、抛错文件多时只增不减），op 声明表改为静态常量、共用上下文每个 realm 只存一份，内联 source map 改为用到时才解析，模块实例化后释放导入边与延迟加载模块的源码副本；编译缓存键改为按 UTF-16 精确计算，缓存后端出错时退回无缓存编译。TiangZ 只用标准 `extension!` 宏，无需改代码。tokio 补丁升级到 1.53.2（tokio-util 0.7.20、tokio-rustls 0.26.6）。游戏模块的 Native crate 须同步改为 `deno_core = "0.412"`（宿主会校验版本一致）。

### 修正（续）

- **V8 GC 统计不再违反 Rust 引用规则。** `flush_runtime_batch` 持有统计对象的共享引用时可能触发 V8 GC，GC 回调却从裸指针构造可变引用写入同一对象（0.6.4 起存在，同线程也不允许）。统计字段改为 `Cell`，回调只取共享引用；Box 与 isolate 的创建、注销、销毁顺序和指标名称不变。新增真实 V8 GC 回归测试（触发、收尾、注销后不再写入）。没有证据表明它与 2026-09 苟道三国登录长稳中的原生崩溃有关。

### 测试与工具

- 新增只在 Linux 测试中编译的 TCP 生命周期探针 `process::transport_diagnostics`（默认 ignored，显式运行）和 GDB 监视脚本 `tools/diagnostics/watch_tcp_state.py`，用于定位原生 TCP 任务异常；正式行为不变。记录见 `docs/testing/tcp-task-diagnostics.md`。

## 0.7.1 — 2026-10-08（正式版，标签 `v0.7.1`）

修补 0.7.0 发布时记录的问题。依赖：DBProxy `v0.7.0`（不变）、Developer Tools `v0.16.2`（Core 0.16.2）、Native Language `v0.17.2`（Core 0.17.2），两个工具仓库的开发与打包依赖审计已清零；AI 插件 0.3.1 用 Core 0.16.2 重新分发 MCP。协议、配置字段与 Stable API 不变；需重建宿主并重启。

### 修正

- **大批回包不再断开健康连接。** 一轮 Update 为同一连接产生的帧超过单连接写队列（4096 帧 / 4 MiB）时，宿主原来立即按“慢连接”关闭该连接。0.7.0 发布 CI 的热更故障矩阵中，65,536 个挂起 Inner RPC 同时完成即触发（host 日志 `closing slow connection ... frame queue is full`），读取正常的对端也被断开。现在剩余帧按原顺序暂存并计入进程出站预算，每轮先补交；只有暂存在写期限（`network.writeTimeoutMs`，默认 10 秒）内毫无进展、单连接暂存超过 16 MiB 或进程出站预算耗尽时才关闭。有暂存时 TS 请求的关闭等暂存交付后执行，保持“先帧后关闭”。新增指标 `tiangz_process_outbound_spills_total`、`tiangz_process_outbound_spilled_bytes`。
- **业务子类可以使用与引擎内部同名的字段。** 0.7 的 `EntryScene` 新增大量 TS `private` 字段（如 `connections`、`metrics`、`lifecycleState`），它们在运行时是普通属性并出现在 `.d.ts` 中：业务 Scene 声明同名字段会编译失败，绕过类型检查还会覆盖引擎状态（苟道三国升级 0.7.0 时 Gate 的 `connections` 不得不改名）。`EntryScene`、`Component`/`Entity`/`OwnedEntity`、`Unit`、`SessionComponent`、`EntityRoot` 的内部状态改为 ES `#` 私有字段，行为不变。

### 恢复：异步结果唤醒

- 0.7.0 撤回的异步结果唤醒重新合入（DBProxy、模块 Native worker、event_stream 的结果到达后立即叫醒主循环）。撤回原因即上面的断连问题：唤醒后回包集中在同一轮交出，更容易超过单连接写队列。出站暂存修复后，该场景在 Windows/Linux CI 的结果记入发布说明。

### 测试与工具

- 热更故障矩阵失败时把各宿主日志尾部写入 `temp/test-logs`，CI 失败制品带出 host 侧原因（本次即靠它定位到断连）。
- 新增 `tests/unit/subclass_field_names.test.ts`（在 0.7.0 上失败：“scene cannot start from business lifecycle”）与出站暂存的 Rust 单元测试（顺序交付、延后关闭、无进展关闭、单连接上限）。

## 0.7.0 — 2026-10-08（正式版，标签 `v0.7.0`）

在 `v0.7.0-rc1` 之上加入下列 Scene HTTP 与 outerIp 域名，直接发布为正式版（异步结果唤醒因 CI 发现断连问题未包含，见下）（不再发 rc2 的 GitHub 发布；已推送的底层仓库 `v0.7.0-rc2` 标签保留）。依赖改为固定标签：DBProxy `v0.7.0`（0.7.0，无代码改动）、Developer Tools `v0.16.1`（Core 0.16.1，含 HTTP Handler 热更规则，替代原先固定的 198afe8f 提交）、Native Language `v0.17.1`（Core 0.17.1，无代码改动）。两个工具仓库已有自己 2026-07 的旧 `v0.7.0` 标签，因此用各自版本号作标签。随包 AI 插件 0.3.0 用 Developer Core 0.16.1 重新构建 MCP。以后的缺陷按 0.7.x 小版本修补。

注意：宿主为正式版 0.7.0 后，引擎范围上限写 `0.7.0` 的模块（如 `[0.6.x, 0.7.0)`）不再被接受（预发行 0.7.0-rc* 按 semver 小于 0.7.0，所以以前能过）。需要在 0.7 上运行的模块请把范围改为 `[0.7.0, 0.8.0)` 等。本仓库测试夹具已同样调整。

非破坏性新增；已有配置、模块和业务代码无需修改。需求来自苟道三国登录改造（F4：生产环境用 HTTP 接口返回 Login 地址，以后工具类接口也会用到）。

### 新增

- Scene 配置 `http`：为 Scene 开一个独立 HTTP 端口，请求进入该 Scene 的 mailbox。Rust 负责请求体上限（默认 64 KiB）、读体与回复共享期限（默认 10 秒，分别返回 408/504）、并发上限（默认 256，返回 503）、可选 Bearer 令牌（令牌不进入 V8）和跨域预检。
- Stable API `httpHandler(SceneCtor, method, path)`、`HttpError`、`jsonResponse` 及类型 `HttpMethod`、`HttpRequest`、`HttpResponse`、`SceneHttpHandler`、`SceneHttpConfig`；Handler 可热更，路由精确匹配，缺失路径 404、方法不符 405。
- 新增直接依赖 `hyper`（http1/server）、`hyper-util`、`http-body-util`；均已在依赖树中，未引入新的第三方包。
- 连接准入与请求号隔离（评审修正）：新增 `http.maxConnections`（默认 max(1024, maxInFlight)，上限 16384），在创建连接任务前准入，名额覆盖连接整个生命周期，满额新连接立即关闭；回复写出连续 10 秒无进展断开，每连接读缓冲软上限 64 KiB。HTTP 请求号改由 HTTP 入口独立分配并在 u32 内回绕、跳过在途号，不再消耗游戏连接号（此前持续 HTTP 流量会耗尽连接号并使游戏端口停止接入）。
- 状态码与可观测性（评审修正）：503 只表示请求未执行、可安全重试；入队后结果未知（超时、停机）改为 504，排队节点被丢弃时如实返回 503，Handler 执行后无回复返回 500；停机时已入队请求继续等待真实结果直到排空期限前。新增 `tiangz_http_requests_in_flight`、`tiangz_http_requests_detached`、`tiangz_http_oldest_detached_seconds` 指标，busy 且名额被已离开调用方占用时限频告警；非回环地址未配置令牌时启动告警；单个连接任务 panic 只关闭该连接，不再停止进程。内部 op `op_host_http_discard` 增加 `executed` 参数（Stable API 不变）。

### 修正

- Scene `outerIp` 允许填写域名（需求来自苟道三国登录批 6B：正式网页由 Nginx 以域名证书终止 https/wss）。`outerIp` 只发给客户端、进程不监听，原先却要求能解析为 IP，填域名会启动失败。现在接受 IP 字面量或 DNS 主机名（标签为字母、数字、连字符，每段 1–63 字符，总长不超过 253，不以连字符开头或结尾，顶级标签不全为数字）；仍拒绝协议、端口、路径、空白和末尾点。`innerIp`、`bindIp` 仍必须是 IP。新增配置测试覆盖接受与拒绝情形；需重建宿主并重启。

### 验证

- Rust：配置校验（端口冲突、上限、跨域来源、未知字段）、回复校验（状态码、宿主管理的头、大小）、真实 HTTP 转发与回复、401/413/预检/跨域来源拒绝、令牌头不转发、超时 504 与迟到回复丢弃、令牌变量缺失拒绝启动；TS：请求解码、路由注册校验、同步与异步 Handler 经 ordered mailbox 顺序执行、404/405/400/403/500 映射；`test:module-host --runtime` 在真实进程中验证 200、401、404、405 与令牌不可见。

- 0.7 集成复测：Windows 默认功能集 full 9/9、quick 35/35、TS 234 项、Rust 全目标 284 项通过；新增读体超时、执行许可保留、入站预算、监听监督和停机回收覆盖。初次夹具编译失败及复测证据见 `docs/releases/RELEASE-v0.7.0-rc1.md`。

### 未包含：异步结果唤醒

- 异步结果唤醒（DBProxy/Native worker/event_stream 结果到达后立即叫醒主循环）曾合入 0.7 集成线，但发布 PR 的 Windows/Linux CI 在 `test:hotfix-faults` 的控制入口满额场景 4 次失败 3 次：一条 Inner 连接在 65,536 个挂起 RPC 放行后被 host 断开（夹具报 `control ingress producer closed unexpectedly`）。rc1 与 HTTP 集成提交 43db49b5 的 CI 没有出现。推测是唤醒后每次少量回包各自成批，单连接出站队列（按批计数）在慢机器上先满，被当成慢连接关闭；未取得 host 日志，尚未确认。为不带已知断连风险发布，0.7.0 用 `git revert` 撤回该合并及其测试修正，修好后进 0.7.x。

## 0.6.5 — 模块异步 Native worker（2026-09-30，标签 `v0.6.5`）

- 模块可声明专用 FIFO 计算线程与输入、输出、在途容量；生成 Promise、stats、drain 接口，原同步 Native op 不变。
- 计算不访问 V8；调用方超时不取消已接收任务。Hotfix 与停机屏障覆盖计算和 Promise 交付，预检不创建计算线程。
- 普通宿主与不同模块组合按 graphHash 隔离构建输出，避免同名 TiangZ 二进制污染缓存。
- 本地严格发布矩阵 8/8、Rust 123/123；提交 528203f 的 Windows/Linux verify 与发布打包、starter、security 均通过。实际游戏单进程 8 份冻结报告、并发 RPC 与业务排空通过，真实进程活跃 worker 的热更/停机验收通过。发布元数据提交仅更新文档，不改已验收的运行时代码。详细契约见 docs/design/native-workers.md。

## 0.6.4 — WebSocket 关闭握手修正（2026-09-29，标签 `v0.6.4`）

- v0.6.3 已修正 TS 出站帧与关闭请求的交付顺序，但 WebSocket 传输在排空后直接丢弃连接，未执行 Close 握手；客户端仍有迟到输入时，Windows 可返回 TCP reset，甚至使已排队的通知在客户端读取前丢失。
- Tokio WebSocket 后端改为排空应用帧后发送 Close；关闭期间继续读取并丢弃迟到应用输入，等对端 Close 后释放。握手与剩余写入共用 3 秒预算，超时回收写任务。TCP、KCP、TS API 和协议不变；需重建宿主并重启，不能 Hotfix。
- 新增 6 项真实 socket 回归测试：带迟到输入的通知顺序、多批排空、对端主动关闭（含 32 个独立连接的积压输出）、对端不确认关闭、非法文本帧清理。首项在修正前读取通知即报 Windows 10054，修正后通过。读写任务已推进到终止状态时正确回收，不把 `AlreadyClosed` 误报为排空失败；其余错误保留。正常关闭顺序不保证故障或超时下客户端必达。
- 修复提交 `52cef92` 的 Windows/Linux verify、security、starter 全过，本地完整矩阵 8/8、Rust 119/119，游戏重建宿主后 80/80 与完整冒烟通过。版本元数据更新后另跑严格发布门禁，发布标签只在验证通过后创建。早期失败和复测证据保留在 AI 业务手册。

## 0.6.3 — 2026-09-28（发布，标签 `v0.6.3`）

非破坏性修正版本；已有配置、模块和业务代码无需修改。需求来自苟道三国登录顶号：通知偶发丢失。

### 修正

- `disconnectClient` 的关闭请求不再立即交给宿主，而是随本 Scene 下一次出站排空、排在此前 `sendClient` 入队的帧之后交出。原来在 Scene 更新之后（如 RPC 续体）"先推送通知再断开"时，通知帧要等下一次更新才交给宿主，而关闭在本轮末尾就执行，通知会被丢（苟道三国顶号 smoke 偶发）。Rust 传输层（epoll、io_uring、KCP）关闭前排空已交付帧的保证不变，本次补齐 JS 层的顺序。
- `SceneUpdateResult` / `ProcessUpdateResult` 新增 `closes`；进程停机释放 Scene 时，尚未交出的关闭请求直接交给宿主。

### 验证

- 新增 `tests/unit/disconnect_after_outbound.test.ts`：Scene 排空后才请求的关闭仍随其前的帧交出并去重；多个 Scene 的关闭合并；停机时未交出的关闭直接交给宿主；宿主桥接先交付出站帧再关闭。其中 3 项在修正前的代码上失败。完整矩阵以 GitHub CI 为准。

## 0.6.2 — 2026-09-23（发布，标签 `v0.6.2`）

非破坏性小版本；已有配置、模块和业务代码无需修改。版本号在 `0.6.0` 之后直接取 `0.6.2`（与配套 DBProxy `v0.6.2` 对齐），未发布 `0.6.1`。需求来自苟道三国登录改造（按环境区分认证、不可猜测的一次性凭证、开发期修改模块协议字段）。

### 新增

- 进程配置 `process.environment`：`development | test | staging | production`，缺省 `development`，未知值拒绝启动；Stable API `ProcessRuntimeInfo` 供业务任意位置读取，健康端口 `/runtime-identity` 返回该值，启动日志打印。
- Stable API `SecureRandom`：由宿主 `getrandom` 提供操作系统安全随机数，提供 `Fill`、`Bytes`、`Hex`；源不可用时抛错，不退化为弱随机。
- 模块协议工具开发期参数 `--dev-regen-schema-lock`（`protocol-update --dev-regen-schema-lock`）：按当前 proto 重写 schema 锁，允许修改已有字段的类型、名称或编号；已删除字段与消息的编号保留为墓碑；发布成功后逐条列出破坏性变化；opcode 锁仍只追加；发布门禁下拒绝。

### 验证

- Rust：配置解析、健康端口运行身份、安全随机数（含真实 V8 冻结桥）单元测试；TS：`ProcessRuntimeInfo`、`SecureRandom` 单元测试；模块协议工具自测覆盖默认拒绝改类型、发布门禁拒绝、重写成功与差异输出、删除字段保留墓碑并拒绝异类型复用，且在 `TIANGZ_LOCK_VERSIONS=1` 下同样通过；`verify_core_api.mjs --strict-lock` 通过；`test:module-host` 以 `environment: staging` 真实启动并核对 `/runtime-identity`。完整矩阵以 GitHub CI 为准。

## 0.6.0 — 2026-09-20（发布，标签 `v0.6.0`）

在 `0.6.0-alpha.0` 开发预发布基础上完成本轮持久化能力并打标签；版本号去掉 alpha 后缀，模块声明的 `minVersion: 0.6.0-alpha.0` 仍然满足。配套 DBProxy 为 `v0.6.0`。

### 新增

- `.native` 持久化写法标记 `@queued`/`@transactional`（需 tiangz-native-language 0.17.0）：写法由数据语义决定，生成受限仓库；未加标记的实体生成文本逐字节不变。详见[持久化写法标记](docs/ai/business-development-manual.md#持久化写法标记2026-09-19)。
- `persistence.dbProxy.queuedClientPoolSize`（0..64，默认 0 与其他请求共用）：排队写使用专用连接，不与读取、直接写入争用。
- `persistence.dbProxy.maxInFlightPerConnection`（1..4096，默认 64）：每条 DBProxy 连接同时在途的请求上限；同一记录、操作或交易仍按发送顺序执行。
- 持久化写法长稳用例 `npm run soak:write-modes`：三种写法并行负载、七类故障注入与恢复、排空积压后直接查 PostgreSQL 对账；支持 `--players`（最多 500）、`--step-ms`、`--dbproxy-shards`、`--enqueue-ack`。

### 变更

- 排队写仓库只发送一次、不在内部重试：下一次排队写会取代它，重试只会在过载时放大负载。

### 验收

- 500 玩家过夜长稳（每人每种写法 60 秒一次）连续通过 7 轮七类故障，0 违例；收尾运行再完整通过 2 轮，普通写 28,522、排队写 32,755、事务 31,944 次确认，最终读取与 PostgreSQL 对账 0 问题。证据 `write-modes-run-2026-09-19T21-59-07-118Z`。
- `verify:quick` 32 项通过；写法长稳单测与 smoke 通过。

## 0.6.0-alpha.0 — 2026-09-15（开发预发布）

从 0.4.x 直接转入 0.6 模块化开发线；不补造 0.5 发布记录。本条记录开发基线，不代表已打标签、发布制品或完成正式发布验收。

### 当前能力

- 框架自有模块入门工程、统一开发命令、只读结构导航与组件配套创建，减少每个游戏重复脚本；Developer Tools 可复用宿主导航、诊断、向导和开发任务。模板是回环计数器教学工程，不是生产游戏。
- 模块源码开发模式复用共享 Watcher，已有行为保存后构建候选；Model/协议/声明变化提示重启，失败候选保留旧行为。构建结果带结构化不可变路径，支持含空格目录；类型检查输出边界错误行列和 JSON 诊断。

- 显式 `--host-profile modules` 提供不装配 MMORPG TS 示例/表数据的宿主，默认 demo 保持原行为。两者共享 Core ProcessBootstrap；脚手架、编辑器配置、类型检查和构建统一识别模式，模式切换要求重建重启。TS 模块可复用通用 Watcher；Rust 内置 Native ops 仍保留，不代表二进制裁剪。

- 外置游戏模块拥有自己的 Protobuf、协议锁、TypeScript/Godot SDK、公开 API、配置、持久化迁移和 Native 组合构建。
- 模块化主线已整合；历史整合范围与验收见[整合记录](docs/design/mainline-integration-20260915.md)，不能用历史验收代替当前工作区的发布检查。
- 开发工具支持模块编辑器路径准备、Model 桥接检查，以及协议输出保护、只读检查和失败回滚。游戏源码与生成输出留在独立游戏目录。
- 新建模块的宿主最低版本保留当前完整版本（含 alpha 等预发布标识），避免生成的模块拒绝创建它的宿主；脚手架自测覆盖该约束。
- 框架定位为通用游戏服务端，MMORPG 保持为领域示例；独立 SLG + Cocos Creator 3.8.8 正用于检验开发体验。

### 升级要求与边界

- 版本源是 Cargo.toml；npm 清单、依赖锁和 README 同步为 0.6.0-alpha.0。DBProxy 和游戏模块继续独立编号。
- 原有模块的 `<0.5.0` 宿主上限会拒绝本版本。必须逐个验证消费工程，再更新 tiangz.module.json；不能批量放宽未经验证的模块。
- 已确认 ModuleGame（expedition/wasteland）和 WoW335 仍声明旧宿主范围，本次保留不动；重新使用本主线构建前需要单独迁移。不切换它们现有运行服务。
- SLG 接入本开发基线，宿主范围设为 `[0.6.0-alpha.0, 0.7.0)`；这不是对未来全部 0.6 版本的兼容验收承诺。
- 重新生成并构建游戏制品、重新构建宿主并重启进程；不能依赖 Hotfix 切换宿主版本，也不能跳过协议和 Model 指纹。
- 本次编号不修改业务协议、Stable API 或 Native schema，也不自动更新这些契约的锁。正式发布仍需单独完成发布门禁。
- SLG 当前只读地图快照可用；登录、行军、采集与玩家持久化闭环尚未完成。

### 本次开发验证（2026-09-15）

- `node tools/verify_project_version.mjs --strict`、脚手架/模块目录自测、两个内置模块样例的目录校验及 `git diff --check` 通过。
- `npm.cmd run verify:quick` 执行了 codegen；内层 check 15/15，TypeScript 单测 217 项通过，Rust native-data 测试、模块回归、fmt 和 clippy 通过。最终 quick 报告为 25 通过、1 失败：最后的 `cargo test --all-targets` 等待 VS Code rust-analyzer 持有的构建锁，本次主动停止了自己的等待进程，未完成该项；没有终止编辑器进程。不能宣称快速回归全绿。
- SLG `npm.cmd run build`、`npm.cmd run smoke` 通过，新宿主实际报告 `0.6.0-alpha.0`，认证连接独立 DBProxy 并完成真实 WebSocket 地图快照 RPC。
- 未运行完整 `verify`、正式发布门禁、长稳或容量验收；模块 Godot 新工程运行检查因未设置 GODOT_BIN 跳过。未打标签、推送或发布。

## 历史基线

### 模块宿主分离验收 — 2026-09-16

- 本轮目标是完善 TiangZ 与通用开发流程，未修改 SLG 玩法或其他游戏部署。
- `npm.cmd run verify` 完整通过：quick 26/26、check 15/15、full 12/12，总耗时 1329613 ms；其中 Native 组合冷构建及验收约 542411 ms。
- 框架自有 `test:module-host` 验证独立模块真实启停、不装配 MMORPG 代码/内置表、内置 Scene 拒绝、示例类型误用拒绝、同模式 Hotfix 构建通过及跨模式拒绝；补充单独复验了配置篡改拒绝。
- 新增空宿主配置单测单独通过；原矩阵的 TypeScript 测试为 217 项。类型检查、领域边界、代码生成清单、版本一致性和 diff 检查通过。
- 执行了 codegen，未修改业务协议及其锁；未发布、推送或切换现有服务。Godot 新工程实际运行检查因未设置 GODOT_BIN 跳过；未另跑容量或长稳测试。MSVC 仍有既存 LNK4098 警告。

## 更早基线

- `0.4.0`：空间坐标与协议契约里程碑，后续 0.4.x 开发能力见现有设计和验收记录。
- `0.3.10`：框架能力的首个稳定基线。
