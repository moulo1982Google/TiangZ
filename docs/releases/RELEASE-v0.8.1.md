# v0.8.1

TiangZ 套件 0.8.1 正式版（2026-12-12）：替代已推送但未发布 GitHub Release 的 `v0.8.0` 标签（`e614df08`，保留原标签不动），修复 `v0.8.0` 推送后触发的两项 GitHub Actions CI 阻断问题，完整承接 `v0.8` 全部五大架构演进、三步文档重组与依赖升级（`TiangZ-DBProxy v0.8.1` `a4221f8`、`@tiangz/native-language-core v0.18.0` `0ebf292`）。

宿主 `--version` 取自 `Cargo.toml`，现为 `0.8.1`。相对 `v0.8.0`，本版**不修改任何 Rust 运行时、`app/core`、协议锁、Stable Core API（维持 236 个导出，严格锁签名 `20a21ac5b59a`）、四端游戏客户端 SDK 或远端依赖锁定**；仅加固文档链接门禁并将依赖真实调试宿主的线协议往返测试与纯 Node 单元/覆盖率测试解耦。从 `0.7.x` 或 `0.8.0` 升级后必须**重新编译宿主二进制、重新生成运行时启动包并重启 Process**。

完整的 v0.8 五大架构演进技术细目、DBProxy 迁移 `018`–`020` 不可逆回退限制与历史复审登记一并见 [RELEASE-v0.8.0.md](RELEASE-v0.8.0.md)。

## 套件内各仓库标签

| 仓库 | 标签 | 版本 | 相对 0.7.15 套件 |
|---|---|---|---|
| TiangZ | `v0.8.1` | 0.8.1 | 承接未发 Release 的 `v0.8.0` 全部 v0.8 架构演进与文档重组，修复 CI 门禁与纯 Node 覆盖率测试归属，锁定 DBProxy `v0.8.1` 与 NLC `v0.18.0` |
| TiangZ-DBProxy | `v0.8.1` | 0.8.1 | 迁移 `018`–`020`、生产者水位线、冷热归档存储 API、`LeaseAuthority` 与清理任务（替代未发布 GitHub Release 的 `v0.8.0` 标签） |
| tiangz-native-language | `v0.18.0` | Core 0.18.0 / VSIX 0.17.0 | 新增 `.native` `worker` 异步二进制语法、v2 编解码生成与 22B 黄金向量校验 |
| tiangz-developer-tools | `v0.16.6` | Core 0.16.6 / VSIX 0.16.6 | 无改动 |
| TiangZ-Examples | `v0.7.3` | 0.7.3 | 暂沿用（下游引用 `EntryScene.setRuntimeCapabilities` 的开发夹具将在后续 Examples 波次同步迁移至 `EntrySceneOptions.runtimeCapabilities`） |

## 相对 `v0.8.0` 的 CI 修复

1. **移除 `.git/info/exclude` 本地文件链接并加固 `verify:doc-links`（`docs/README.md`、`tools/verify_doc_links.mjs`）**：
   - `v0.8.0` 的 `docs/README.md` 链接了两份通过 `.git/info/exclude` 仅保存在本地磁盘的外审归档文档，导致干净 CI 检出下 `verify` 与 `coverage/rust` 的 `verify:doc-links` 均因目标缺失而失败。
   - 本版移除 `docs/README.md` 中这两行失效入口（保留本地磁盘文件不删除），并加固 `tools/verify_doc_links.mjs`：在 Git 工作树内通过 `git ls-files --cached --others --exclude-standard -z` 收集待扫描 Markdown 文件（自动跳过 `.gitignore` 与 `.git/info/exclude` 匹配项，同时保留开发期尚未 `git add` 的新建文档），并在扫描后以单次批量 `git check-ignore -z --stdin` 拦截任何指向 `.gitignore` 或 `.git/info/exclude` 的本地链接目标（以 `[gitignored-target]` 报错退出），在推送前即于本机阻断同类泄漏。
2. **将真实宿主往返测试与纯 Node 单元/覆盖率套件解耦（`tests/runtime/external_wire_codec_client_roundtrip.spec.ts`、`tests/runtime/vitest.config.ts`、`tests/tsconfig.json`、`package.json`、`tools/run_test_matrix.mjs`）**：
   - `.github/workflows/coverage.yml` 的纯 Node `coverage` 任务（无 Rust 工具链，不构建 `target/debug/TiangZ`）通过 `tools/integration_coverage.mjs` 加载 `TiangZ-Examples@v0.7.3/vitest.config.ts`，其 `test.include` 固定匹配全部 `tests/**/*.test.ts`，导致原先位于 `tests/unit/external_wire_codec_client_roundtrip.test.ts` 的真实宿主测试在纯 Node 覆盖率任务中因缺少 `target/debug/TiangZ` 失败。
   - 本版将该测试迁至 `tests/runtime/external_wire_codec_client_roundtrip.spec.ts`（采用 `.spec.ts` 与专用 `tests/runtime/vitest.config.ts`，天然避开根 `vitest.config.ts` 与不可变 `TiangZ-Examples@v0.7.3` 的 `tests/**/*.test.ts` 匹配），纳入 `tests/tsconfig.json` 类型检查，新增 `npm run test:external-wire-codec-roundtrip` 并接入 `tools/run_test_matrix.mjs` 的 `full` 矩阵（排在 `build runtime` 与 `test:module-host` 之后，确保 Win/Linux `verify` 与 `coverage/rust` `llvm-cov` 均实跑覆盖），同时更新相关文档中的路径说明。

## v0.8 完整核心演进摘要（同 `v0.8.0`）

1. **TimerSystem 物理堆摘除与在途排空收口**（`app/core/runtime/TimerSystem.ts`）：`TimerEntry` 维护精确 `heapIndex`，`Cancel` 先删活动表、经 `removeAt` 物理摘除并清零闭包引用再至多通知一次；`__update` 冻结到期快照并修正重复定时器浮点边界；`InFlightCount` 计至回调与取消通知真实完成并阻塞 Hotfix 排空。详见 [Timer、Update 与 Action](../patterns/timer-update-and-action.md)。
2. **Native Worker v2 二进制 ABI、三态撤单、两级 RAII 预算与 `V8ThreadToken<'op>`**（`src/native_worker.rs`、`src/v8_thread_token.rs`、`src/transport_lib.rs`）：保留旧字符串入口兼容，新增 4 个二进制 Host Ops 与 12B 小端 v2 帧头（22B 黄金向量）、定长槽位代次退役、三态撤单 `CancelAck`（`removed`/`requested`/`tooLate`）、进程与单 Worker 两级 RAII 预算与按原 `worker_idx` 交付归还、`PendingWorkBreakdown` 去重分项、模块二进制 Worker 代码生成，以及收敛至 `tiangz_transport` 单一库真源的 `!Send + !Sync` `V8ThreadToken<'op>` 与 `EntityWritebackGuard`。详见 [模块 Native 专用计算线程](../design/native-workers.md) 与 [Rust 权威实体数据](../design/native-entity-storage.md#v8-线程所有权与-v8threadtokenv08)。
3. **DBProxy `v0.8.1` 能力接入**：锁定 [TiangZ-DBProxy v0.8.1](https://github.com/moulo1982Google/TiangZ-DBProxy/releases/tag/v0.8.1)（`a4221f83`），接入生产者幂等回执水位线（`producer_watermark_v1`，迁移 `018`）、不可变追加事实冷热归档存储 API（迁移 `019`）与跨机租约控制面 `LeaseAuthority`（`lease_fencing_v1`，迁移 `020`），精确向后兼容含 `v0.7.8` 在内的 8 个历史协议指纹。
4. **Gate 端点级外部线协议编解码器（`externalWireCodec`）与 `outer/tcp` 增量分帧器**（`src/external_wire_codec.rs`、`src/config.rs`）：支持 `tiangz-v1`（默认零拷贝）、`external-envelope-v1`、`custom-tcp-frame-v1`（仅 `outer/tcp`）与 `session-stateful-v1` 四种受信任实现；`audience=inner` 禁配非默认 codec；内置 `RpcCorrelationTable` 与 `BroadcastEncodeCache`，并由 `tests/runtime/external_wire_codec_client_roundtrip.spec.ts` 完成真实 TCP 端到端验证。详见 [传输协议与 I/O Backend](../reference/transport-backend.md#端点级外部线协议编解码器externalwirecodec)。
5. **跨机资源租约栅栏（`ResourceLease 29995`）、Gate 就绪屏障与只读能力声明**（`app/core/process/ResourceLeaseFence.ts`、`InternalFrameProtocol.ts`、`EntryScene.ts`、`src/transport.rs`）：新增 `ResourceLease = 29995` v1 信封与 `ResourceLeaseFenceRejected (1018)` / `CapabilityUnsupported (1019)`、`AdvanceAuthorityEra` / `ForgetFloor`、`installGateLeaseFloor` 就绪屏障与已提交事实 FIFO 去重（上限 `16384`），以及构造期只读 `EntrySceneOptions.runtimeCapabilities`。详见 [配置与协议参考](../reference/config-and-protocol.md#core-保留内部信封internalframemsgcode) 与 [RPC 与 Actor 正确性](../reference/rpc-actor-correctness.md#跨机资源租约栅栏gate-就绪屏障与只读能力声明)。
6. **三步文档重组与 `verify:doc-links` 静态门禁**：历史阶段与旧发布说明归档至 `docs/history/` 与 `docs/releases/`，[AI 项目上下文](../ai/project-context.md) 与 [AI 业务开发手册](../ai/business-development-manual.md) 精简为 `<= 30,720` UTF-8 字节的当前事实权威版。

## 依赖与兼容性提醒

| 依赖 | 锁定版本 / 提交 | 说明 |
|---|---|---|
| DBProxy Rust 客户端（`tiangz-dbproxy-client/core/protocol`） | `v0.8.1`（`a4221f83`） | 同 `0.8.0`，保留 8 个历史协议指纹兼容 |
| `@tiangz/dbproxy-sdk` | `v0.8.1`（`a4221f83`） | 同 `0.8.0` |
| `@tiangz/native-language-core` | `v0.18.0`（`0ebf292b`） | 同 `0.8.0` |
| `@tiangz/developer-tools-core` | `v0.16.6` | 同 `0.8.0` |

- **升级与重启**：宿主 `--version` 为 `0.8.1`，升级后须重新编译宿主二进制、重新生成运行时启动包并重启 Process；本仓库内 11 份模块自测夹具与示例清单的引擎版本窗保持 `[0.8.0, 0.9.0)`（已兼容 `0.8.1`）。
- **Stable Core API**：`app/core/public-api.lock.json` 保持 `schemaVersion: 3`、**236 个 Stable exports**、严格锁签名 **`20a21ac5b59a`**；四端游戏客户端 SDK 默认 `tiangz-v1` 线格式保持兼容。
- **DBProxy 迁移 `018`–`020` 不可逆提醒**：迁移 `018`–`020` 无 DOWN 迁移，**禁止直接降级回 `0.7.x`**；曾应用过发布前旧版 `018_producer_watermarks.sql` 的开发/本机测试库升级前须清空重建（细节见 [RELEASE-v0.8.0.md](RELEASE-v0.8.0.md#兼容性与升级迁移说明)）。
- **非阻断后续跟踪项**：TiangZ `P2-N1`/`P2-N2` 与 DBProxy `P2-N2`–`P2-N6` 及流程登记均承继自 [RELEASE-v0.8.0.md](RELEASE-v0.8.0.md#遗留与后续)。

## 验证

以下验证在 Windows x64（`rustc 1.97.1`、`cargo 1.97.1`、`Node.js v24.21.0`、`npm 11.19.0`）上针对 `0.8.1` 发布工作树顺序执行，零跳过、零失败：

- **版本、API 锁、文档、生成物与类型检查门禁**：
  - `TIANGZ_LOCK_VERSIONS=1 npm run verify:version` 与 `npm run verify:version -- --strict`：`project version verified: 0.8.1 (release lock enabled)`
  - `node tools/verify_core_api.mjs --strict-lock`：`236 stable exports, signature=20a21ac5b59a, no boundary violations (release lock enabled)`
  - `npm run verify:doc-links`：**217** 个 Markdown 文件，**0** 个失效或非法链接（负向证伪：在保留 `docs/README.md:12-13` 指向 `.git/info/exclude` 文件时实跑以退出码 `1` 准确拦截 2 处 `[gitignored-target]` 并跳过 2 份被忽略 Markdown）
  - `npm run verify:no-local-traces`：**944** 个 Git 候选文件通过
  - `npm run verify:design-rule-sync`：**29** 条规则、**7** 份文档已同步；`npm run verify:comments`：通过；`npm run verify:codegen`：**7** 个生成器校验通过
  - `npm run test:matrix-runner`：`6/6` + `test matrix runner self-test passed`；`npx tsc --noEmit -p tests/tsconfig.json`：通过（含 `tests/runtime/external_wire_codec_client_roundtrip.spec.ts` 与 `tests/runtime/vitest.config.ts`）
  - AI 精简当前事实文档体积校验：`docs/ai/project-context.md` = **27,465** UTF-8 字节、`docs/ai/business-development-manual.md` = **27,445** UTF-8 字节（均严格 `<= 30,720` 字节）
  - `git diff --check`：通过
- **纯 Node 单测与真实宿主线协议往返测试**：
  - `npm run test:unit`：**64 文件 / 321 用例**通过（纯 Node，不含 `external_wire_codec_client_roundtrip`，不依赖 `target/debug/TiangZ`）
  - `npm run build:runtime:debug`（`target/debug/TiangZ.exe --version` 输出 `TiangZ 0.8.1`；保留既有 MSVC `LNK4098` 提示）与 `npm run test:external-wire-codec-roundtrip`：**1 文件 / 1 用例**通过
- **快速全量门禁（`TIANGZ_LOCK_VERSIONS=1 CARGO_BUILD_JOBS=1 npm run verify:quick`）**：**44/44** 步骤通过（0 failed，0 skipped；本机 Windows 使用 `CARGO_BUILD_JOBS=1` 避免并发 `rustc` 触发页面文件上限 `os error 1455`），含 `check` **9/9**、`test:unit` **64 文件 / 321 用例**、`test:client-sdk-native`（C#/C++/Godot 回归）、`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`（默认与 `--features kcp` 零告警）、`cargo test --all-targets` **400/400**、`cargo test --lib --test audit_regressions_lib --features kcp` **44/44**。
- **未在本轮 `0.8.1` 重复本地执行的项**：长耗时端到端运行时矩阵（`test:game-project`、`test:game-project-dev`、`test:hotfix-load`、`test:hotfix-faults`、`test:module-native-runtime`、`test:module-native-scaffold-runtime`）、`cargo test --doc`、`test:audit-regressions`、`npm run audit:dependencies` 与 `cargo audit` 已在运行时源码与依赖完全一致的 `e614df08`（`v0.8.0`）全量通过（见 [RELEASE-v0.8.0.md](RELEASE-v0.8.0.md#验证)）；完整 Windows + Ubuntu `verify` 与 `coverage`（含纯 Node `TiangZ-Examples@v0.7.3` 覆盖率及 Linux Rust `llvm-cov`）由推送后 GitHub Actions 自动执行。Linux `io_uring`、长稳压测与跨仓 `TiangZ-Examples` 联调未在本地 Windows 执行。
