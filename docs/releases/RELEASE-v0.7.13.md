# v0.7.13

TiangZ 套件 0.7.13 正式版：面向运行时异常隔离、Rust/C++ FFI 与 KCP 边界、四端客户端 SDK（TypeScript、C#、C++、Godot）及静态门禁的深度审计收口版本，并随版本交付 38 项跨语言 1 对 1 回归测试套件。Stable Core API（`app/core/public-api.lock.json`，212 个导出）与既有协议锁保持逐字节不变。

宿主 `--version` 取自 `Cargo.toml`，现为 `0.7.13`。本版同时修改了 Rust 宿主与 `app/core`、以及四端客户端 SDK 源码：升级后须重新构建宿主、重新生成启动包并重启 Process；客户端工程须重新同步 SDK 副本并重建客户端。

## 套件内各仓库标签

| 仓库 | 标签 | 版本 | 相对 0.7.12 套件 |
|---|---|---|---|
| TiangZ | `v0.7.13` | 0.7.13 | 核心运行时异常隔离、FFI/KCP 安全、四端 SDK 加固与跨语言回归门禁 |
| TiangZ-DBProxy | `v0.7.6` | 0.7.6 | 无改动；宿主仍固定依赖 `v0.7.6` |
| TiangZ-Examples | `v0.7.3` | 0.7.3 | 沿用；如需本版客户端 SDK 修复可另行执行 `sdk:sync` |
| tiangz-developer-tools | `v0.16.6` | Core 0.16.6 / VSIX 0.16.6 | 无改动 |
| tiangz-native-language | `v0.17.3` | Core 0.17.3 / VSIX 0.16.5 | 无改动 |

## 主要变更

### TypeScript 核心运行时与边界隔离（`app/core`）

- `EntryScene.dispatchActorLocationFrame` 捕获并隔离 `(1 MiB - 22B .. 1 MiB]` 边界下因追加 22 字节 `ActorLocation` 信封头触发的同步抛错；`drainOrdered` 与 `finishActorTransfer` 逐帧隔离非过载同步异常，同时保留 `SystemErrCode.SceneOverloaded (1011)` 断链语义。
- `ProtocolRegistry` 仅通过私有辅助参数向 `Logger` 透传 `error?: unknown`，保持全部公开签名不变；`Logger` 改用祖先栈 `Set<object>` 检测循环引用并支持 `toJSON(key)`，保留非环共享 DAG 对象完整输出。
- `BroadcastHub` 传递显式成功布尔值防止无参 `Promise.reject()` 误判成功，使用两参 `.then(onOk, onErr)` 防止重入，将 `pump` 同步错误推进改为循环迭代避免深队列递归爆栈，并在多子批异步拒绝或后批同步抛错时以 `Promise.allSettled` 等待其余在途分支落定后再释放 `inFlight`。
- `EntityTransfer` 对 `Rollback` 返回值同样强制同步校验；`Dispose()` 与 `SweepExpired()` 保留失败条目并以 `AggregateError` 汇总多项清理异常。

### Rust 宿主、Native Worker、KCP 与 C++ NavMesh FFI（`src/`、`build.rs`）

- `src/native/navmesh_shim.cpp` 显式引入 `<exception>` 与 `<string_view>`，所有 `extern "C"` 入口统一 `try/catch` 并使用无堆分配 `noexcept` 错误写入；`tz_navmesh_find_path` 改用栈缓冲 `corridor[256]`；`build.rs` 将第一方 C++ shim 与第三方 Recast/Detour 库分靶编译以保持第一方零告警。
- `src/native_worker.rs` 使用单一 `JobGuard` `Drop` 结算成功/失败/panic 并在 unwind 时触发不可逆 drain 恢复、保持健康指标无毒化；`ConnectionWriters` 与 `HttpPendingRequests` 兼容毒化 `Mutex` 恢复。
- `src/kcp.rs`、`src/kcp_client.rs` 与 `src/kcp_wire.rs` 修复会话关闭/销毁顺序与溢出前置检查，并统一 `read_u32` / `read_u64` 的 `Option` 边界契约。
- `Cargo.toml` 默认拒绝未加说明的 `unsafe` 块与 `unsafe_op_in_unsafe_fn`。

### 四端客户端 SDK（`client_sdk/`）

- **TypeScript SDK**：`NativeTransport.close` 在 `try/finally` 中取消挂起连接；`RpcSocket` 同步发送抛错时立即清理 pending 与计时器。
- **C# SDK**：`RpcSocket.ConnectAsync` 采用单飞共享连接握手并消除并发 `Close()` 状态回生与句柄泄漏；`SendFrameAsync` 拆分等待令牌与 IO 令牌；`PendingCall` 移除锁外 `Cancellation` 竞态字段；无法关联的损坏帧停用错误猜测，仅上报 `HandlerError`。
- **C++ SDK**：`RpcSocket::ExpireRequests` 先取快照再回调、`Close` 传递传输错误、`~RpcSocket()` 保持 `noexcept` 隔离。
- **Godot GDScript SDK**：`proto_reader.gd` 与 `codegen_godot_client_sdk.mjs` 修复负数/溢出 varint 与截断包校验，损坏应答返回 `error=1004` 并向父级解码传播 `{}` 失败契约。

### 静态门禁与跨语言回归套件（`tools/`、`tests/`）

- `tsconfig.json` 开启 `isolatedModules`、`noImplicitOverride` 等严格控制流检查；`@hotfixFor` 静态规则与模块编译器禁止 ES `#private` 成员，且 `runModuleCompiler`、`verifyModuleBridge`、`dependencyDiagnostics` 与 `game_module_catalog` 对齐真实路径以兼容 Windows 8.3 短路径（如 `RUNNER~1`）及目录别名。
- `tools/build_module_native.mjs` 改为同时比对 `v8` 原始与规范化根盘符后再决定是否预建 `gn_root` 目录联接，修复 `.cargo` 经目录联接跨盘时 Windows 构建触发 `1314` 符号链接权限失败；`tools/client_sdk_native_self_test.mjs` 将 Windows 下 MSVC `cl.exe` 编译放入局部 Win32 Job，避免 `vctip` 遥测残留触发矩阵误报。
- 新增 `npm run test:audit-regressions` 38 项跨语言回归校验入口（区分真机实跑 `executedPassed`、静态检查 `staticOnly`、工具链跳过 `skipped` 与 `failed`），并在 `verify:quick` 中接入 C#/C++/Godot 原生回归与 `--features kcp` 测试；Ubuntu CI 自动缓存并装配 headless Godot 4.4 实跑。

## 升级影响

- **宿主二进制**：`Cargo.toml`、`src/`、`build.rs` 与 `app/core` 均有变更，升级后须重新构建宿主与启动包并重启 Process。
- **客户端工程**：C#、C++、Godot 与 TypeScript 客户端 SDK 均有修复，升级后须同步各端 SDK 副本并重新构建客户端。
- **兼容性**：`app/core/public-api.lock.json` 与既有协议锁逐字节不变；模块业务无需修改协议定义。

## 验证

- **远端前置提交（`159f833d`，Windows/Ubuntu 双平台 CI）**：`verify`（`windows-latest` 与 `ubuntu-latest`，含 Ubuntu 无头 Godot 4.4 实跑与 `release:package`）、`coverage`、`starter`、`security` 全数 `success`。
- **本地 `0.7.13` 发布候选（Windows x64，当前工作区）**：
  - `npm run audit:dependencies`：通过（`npm=0, cargo=0, excepted=0`）。
  - `npm run verify:release`（开启 `TIANGZ_LOCK_VERSIONS=1`）：`9` 步中的 `build runtime`、`test:module-host`、`test:game-project`、`test:game-project-dev`、`test:hotfix-load`、`test:hotfix-faults`、`test:module-native-runtime` 与 `test:module-native-scaffold-runtime` 全部通过（首次构建 `module-native` 时因 `.cargo` 跨盘目录联接暴露的 `tools/build_module_native.mjs` 问题与 `test:client-sdk-native` 的 MSVC `vctip` 残留问题均已修正）；第 `2/9` 步 `verify:quick` 内 `test:module-extensions` 当轮遇 Node V8 偶发断点退出（`Cannot add property parent, object is not extensible`），随后单独复跑 `npm run test:module-extensions` 通过，并以 `$env:TIANGZ_LOCK_VERSIONS='1'; npm run verify:quick` 全量复测通过（**`43/43 passed, 0 failed, 0 skipped`**，含 `check 8/8`、C#/C++/Godot 原生回归与 `--features kcp`）。
  - `npm run test:audit-regressions -- --verbose`（修改窗口期已验证；最后调整仅限 `tools/build_module_native.mjs` 与 `tools/client_sdk_native_self_test.mjs`，而 `test:client-sdk-native` 已在最新 `verify:quick 43/43` 中重跑通过）：`38 passed (executed), 0 static-only, 0 skipped, 0 failed / 38 total`。
  - `npm run release:package`（本机因 `%USERPROFILE%\.cargo` 跨盘且未开开发者模式，按 `docs/reference/troubleshooting.md` 预先在 `target/release/gn_root` 建目录联接后执行）：通过，产出制品目录 `dist/release/TiangZ-0.7.13-win32-x64-release-0f4c78a89599d727`，二进制版本探针通过。
- **发布提交与远端 CI（`19d0bda0` / 标签 `v0.7.13`，2026-12-05）**：提交 `19d0bda09537d79d1b0c25381cfcbbfd7cb42ac1` 已推送 `main` 并打附注标签 `v0.7.13`；GitHub `verify` `47497607400`（`windows-latest` 与 `ubuntu-latest`，含无头 Godot 4.4 实跑与 `release:package`）、`coverage` `47497607421`、`starter` `47497607402` 与 `security` `47497607375` 全数 `success`，并已发布 GitHub Release（Latest，含双平台压缩包与套件发布附件）；本轮未运行无限制长稳或大规模性能压测，下游 `TiangZ-Examples` 客户端副本同步另行推进。
