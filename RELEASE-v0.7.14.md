# v0.7.14

TiangZ 套件 0.7.14 正式版：将固定依赖的 `TiangZ-DBProxy` Rust 客户端三包（`tiangz-dbproxy-client`、`tiangz-dbproxy-core`、`tiangz-dbproxy-protocol`）与 TypeScript SDK（`@tiangz/dbproxy-sdk`）从 `v0.7.6` 对齐升级到 `v0.7.7`（`bf029d71`）。wire 协议格式、协议指纹、Stable Core API（`app/core/public-api.lock.json`，212 个导出）与四端游戏客户端 SDK 源码均不变。

宿主 `--version` 取自 `Cargo.toml`，现为 `0.7.14`。由于 Rust 宿主与 TypeScript 运行时依赖了新版 DBProxy 客户端与 SDK，升级后须重新编译宿主、重新生成启动包并重启 Process；游戏客户端本身（C#/C++/Godot/TS SDK）在本版无源码变化。

## 套件内各仓库标签

| 仓库 | 标签 | 版本 | 相对 0.7.13 套件 |
|---|---|---|---|
| TiangZ | `v0.7.14` | 0.7.14 | 对齐 `TiangZ-DBProxy v0.7.7` |
| TiangZ-DBProxy | `v0.7.7` | 0.7.7 | `v0.7.6` 全仓审计加固收口（客户端/SDK/服务端/存储） |
| TiangZ-Examples | `v0.7.3` | 0.7.3 | 无改动 |
| tiangz-developer-tools | `v0.16.6` | Core 0.16.6 / VSIX 0.16.6 | 无改动 |
| tiangz-native-language | `v0.17.3` | Core 0.17.3 / VSIX 0.16.5 | 无改动 |

## 依赖变更

| 依赖 | 原来 | 现在 | 说明 |
|---|---|---|---|
| DBProxy Rust 客户端（`tiangz-dbproxy-client/core/protocol`） | `v0.7.6`（`96d0f074`） | `v0.7.7`（`bf029d71`） | 多节点游标与预算切分、`first_may_have_sent` 备用节点错误收敛、单调帧活性、有界取消安全 `SnapshotFlushQueue`、持久化文本 NUL 与 `> i64::MAX` 校验 |
| `@tiangz/dbproxy-sdk` | `v0.7.6`（`96d0f074`） | `v0.7.7`（`bf029d71`） | 二进制视图防御性深拷贝、`ApplyTradeTransaction` UTF-8 字节序校验、孤立 UTF-16 代理项拒绝、响应身份与 disposition/期望版本校验 |
| `@tiangz/developer-tools-core` | `v0.16.6` | 不变 | — |
| `@tiangz/native-language-core` | `v0.17.3` | 不变 | — |

## 升级影响

- **宿主与运行时**：必须重编宿主二进制并重新构建运行时启动包，部署时重启 Process。因 `@tiangz/dbproxy-sdk@0.7.7` 新增 `save` 返回版本号须等于 `expectedRevision + 1n` 的校验，同步对齐 `tests/unit/dbproxy_request_budget.test.ts` 夹具 mock 返回值；生产代码（`src/`、`app/core/`）无接口或逻辑改动。
- **DBProxy 协议与数据库迁移**：`TiangZ-DBProxy v0.7.7` 保持 wire 协议、协议指纹及数据库迁移 017 不变；0.7.0–0.7.6 与 0.7.7 互相兼容。
- **游戏客户端 SDK**：四端客户端 SDK 在 0.7.13 → 0.7.14 无变化；若下游从 0.7.12 及更早版本跨版本同步，需一并同步 0.7.13 的客户端 SDK 修复。
- **工具校验预检**：为 `tools/test_step_job.ps1` 增加基于 `v1:` + C# 源码 SHA-256 的本机 DLL 缓存（`%LOCALAPPDATA%\TiangZ\cache\test-step-job`，保留内存编译回退），消除 Windows 下每次调用步骤包装器约 `30.5s` 的 `Add-Type` 重复编译开销；同时将 `tools/check_module_model_exports.mjs` 的默认 `timeoutMs` 从 `30_000` 提高到 `120_000`（保留 `--timeout-ms` 覆盖），给大型模块与首次冷编译留足余量。

## 验证

- **静态门禁与构建（Windows x64，`TIANGZ_LOCK_VERSIONS=1`）**：
  - `npm run verify:version`、`npm run verify:codegen`、`npm run verify:dependency-policy`、`npm run verify:no-local-traces`、`npm run verify:comments`、`npm run verify:design-rule-sync`、`npm run verify:runtime-contracts`、`npm run verify:hotfix-boundary`、`npm run verify:domain-boundaries`、`npm run verify:core-api`（212 stable exports，signature=`9f6da82c6b9c` + 2 tests）、`npm run test:unit:typecheck`、`npm run build`：全部通过。
  - `npm run audit:dependencies`：通过（`npm=0, cargo=0, excepted=0`）。
  - `npm run test:module-model-exports`：**35 项全部通过**（`tools/module_model_exports_self_test.mjs` 与 `tools/game_project_check.test.mjs`，实测 `tools/test_step_job.ps1` 冷调用 `30,527ms` → 热缓存 `401ms`，整套耗时 `34.98s`）。
  - `npm run test:matrix-runner`：**6 项全部通过**（`8.11s`）。
  - `npm run test:unit`：**63 个测试文件、304 项全部通过**（`0 failed`，已对齐 `tests/unit/dbproxy_request_budget.test.ts` 的 `expectedRevision + 1n` mock）。
- **Rust 增量与集成校验（`-j 2`）**：
  - `cargo fmt --all -- --check`：通过。
  - `cargo clippy --all-targets -j 2 -- -D warnings`：通过（0 警告）。
  - `cargo test --lib -j 2`：**9 passed; 0 failed; 0 ignored**。
  - `cargo test --bin TiangZ -j 2`：**313 passed; 0 failed; 0 ignored**（后续随 `--tests` 并发运行时 2 项 `crash_diagnostics` 子进程延迟 panic 用例受并发编译负载抖动失败，单独 `--bin TiangZ crash_diagnostics -- --test-threads=1` 复跑 **33 passed; 0 failed**）。
  - `cargo test --test '*' -j 2`（`audit_regressions_lib`、`crash_diagnostics`、`host_backing_store_ownership`、`inspector_debug`）：**11 passed; 0 failed; 0 ignored**。
- **发布提交与远端 CI（`3985c489` / 标签 `v0.7.14`，2026-12-07）**：提交 `3985c4895b6ad2c870162a6384f412edb14e9759` 已推送 `main` 并打附注标签 `v0.7.14`（树 `d4e335c5ade3b40cfcd26024d40923b5bbcffa6c`）；GitHub 标签 CI `verify` `47748141288`（Windows/Linux + `release:package`，两份制品共 17 项均含 `VERSION.json=0.7.14`）、`starter` `47748141333`、`security` `47748141437` 与分支 CI `verify` `47748136028`、`security` `47748136034`、`starter` `47748136072`、`coverage` `47748136005` 全数 `success`，并已发布 GitHub Release `v0.7.14`（Latest，含双平台压缩包、`tiangz-dbproxy-sdk-0.7.7.tgz`、`tiangz-native-language-core-0.17.3.tgz` 与套件附件共 8 项，SHA-256 与 `SHA256SUMS` 一致）；本轮未运行无限制长稳或大规模性能压测，下游 `GouDaoSanGuo_Server` 与 `TiangZ-Examples` 客户端同步按各自工作线推进。
