# v0.8.2

TiangZ 套件 0.8.2 正式版（2026-12-24）：开发依赖安全补丁版，修复 2026-12-21 `security` 定时工作流报告的 `vite` 严重安全公告 `GHSA-p4f5-76q4-ffq7`（Vite 网络暴露开发服务器远程代码执行），使 `npm run audit:dependencies` 与 `security` 工作流恢复全绿（`npm=0, cargo=0, excepted=0`）。

宿主 `--version` 取自 `Cargo.toml`，现为 `0.8.2`。相对 `v0.8.1`，本版**不修改任何 Rust 运行时、`app/core`、协议锁、Stable Core API（维持 236 个导出，严格锁签名 `20a21ac5b59a`）、四端游戏客户端 SDK、生产依赖或远端套件标签**；仅更新 `package-lock.json` 中 `vitest@5.0.5` 的传递开发依赖 `vite` 及其配套子依赖，并按版本发布流程同步 `Cargo.toml`/`Cargo.lock`/`package.json`/`package-lock.json`/`codegen.manifest.json` 与版本文档。升级后须**重新编译宿主二进制、重新生成运行时启动包并重启 Process**。

完整的 v0.8 五大架构演进技术细目、DBProxy 迁移 `018`–`020` 不可逆回退限制与历史复审登记见 [RELEASE-v0.8.1.md](RELEASE-v0.8.1.md) 与 [RELEASE-v0.8.0.md](RELEASE-v0.8.0.md)。

## 套件内各仓库标签

| 仓库 | 标签 | 版本 | 相对 0.8.1 套件 |
|---|---|---|---|
| TiangZ | `v0.8.2` | 0.8.2 | 修复 `vite` `GHSA-p4f5-76q4-ffq7` 依赖安全公告（`8.3.5` → `8.4.6`） |
| TiangZ-DBProxy | `v0.8.1` | 0.8.1 | 无改动 |
| tiangz-native-language | `v0.18.0` | Core 0.18.0 / VSIX 0.17.0 | 无改动 |
| tiangz-developer-tools | `v0.16.6` | Core 0.16.6 / VSIX 0.16.6 | 无改动 |
| TiangZ-Examples | `v0.7.3` | 0.7.3 | 无改动 |

## 依赖变更

| 依赖 | 原来 | 现在 | 说明 |
|---|---|---|---|
| `vite`（`package-lock.json`，传递开发依赖） | `8.3.5` | `8.4.6` | 修复 `GHSA-p4f5-76q4-ffq7`（Critical，影响 `8.3.0 - 8.3.6`）；由 `vitest@5.0.5` 引入，未修改 `package.json` 依赖声明 |
| `rolldown` 及全平台 `@rolldown/binding-*` | `1.2.16` | `1.6.0` | 随 `vite@8.4.6` 同步升级，保留 Linux/Windows/macOS/WASI 全部可选绑定 |
| `@rolldown/pluginutils` / `@oxc-project/types` | `1.0.1` / `0.156.0` | `1.1.2` / `0.164.0` | 随 `rolldown@1.6.0` 同步升级 |
| `postcss` / `source-map-js` | `8.5.32` / `1.2.2` | `8.5.35` / `1.3.0` | 随 `vite@8.4.6` 同步升级 |
| `napi-windows-process-start-time` | — | `0.1.0` | `vite@8.4.6` 新增的 Windows 可选开发依赖（无安装脚本） |
| DBProxy Rust 客户端（`tiangz-dbproxy-client/core/protocol`） | `v0.8.1`（`a4221f83`） | 不变 | 仅更新 `Cargo.lock` 根包 `TiangZ` 版本至 `0.8.2` |
| `@tiangz/dbproxy-sdk` | `v0.8.1`（`a4221f83`） | 不变 | — |
| `@tiangz/native-language-core` | `v0.18.0`（`0ebf292b`） | 不变 | — |
| `@tiangz/developer-tools-core` | `v0.16.6` | 不变 | — |

## 升级影响

- **宿主与运行时**：宿主 `--version` 升至 `0.8.2`，升级后须重新编译宿主二进制、重新生成运行时启动包并重启 Process；生产代码（`src/`、`app/core/`）无接口或逻辑改动。本仓库内模块自测夹具与示例清单的引擎版本窗保持 `[0.8.0, 0.9.0)`（已兼容 `0.8.2`）。
- **Stable Core API 与客户端 SDK**：`app/core/public-api.lock.json` 保持 `schemaVersion: 3`、**236 个 Stable exports**、严格锁签名 **`20a21ac5b59a`**；四端游戏客户端 SDK（C#/C++/Godot/TS）与既有协议锁逐字节不变，无需因本版重编游戏客户端。
- **DBProxy 迁移提醒**：沿用 `TiangZ-DBProxy v0.8.1`（迁移 `018`–`020` 无 DOWN 迁移，禁止直接降级回 `0.7.x`）。

## 验证

以下验证在 Windows x64（`rustc 1.97.1`、`cargo 1.97.1`、`cargo-audit 0.22.2`、`Node.js v24.21.0`、`npm 11.19.0`）上针对 `0.8.2` 发布工作树顺序执行，零跳过、零失败：

- **依赖安全审计与锁一致性**：
  - `npm run audit:dependencies`：`[dependency-audit] passed; npm=0, cargo=0, excepted=0`
  - `npm audit` 与 `npm audit --omit=dev`：均为 `found 0 vulnerabilities`；`cargo audit`：0 个漏洞（8 个既定允许告警，未新增例外）
  - `npm run verify:locks:warn`：4/4 全部通过（`protocol opcode/schema locks`、`Stable Core API lock`、`project version lock`、`npm dependency lock`）
  - `cargo metadata --locked --format-version 1`：通过
- **版本、API 锁、文档、生成物与类型检查门禁**：
  - `TIANGZ_LOCK_VERSIONS=1 npm run verify:version -- --strict`：`project version verified: 0.8.2 (release lock enabled)`
  - `node tools/verify_core_api.mjs --strict-lock`：`236 stable exports, signature=20a21ac5b59a, no boundary violations (release lock enabled)`
  - `npm run codegen:native-data` 与 `npm run verify:codegen`：**7** 个生成器校验通过
  - `npm run verify:doc-links`：**218** 个 Markdown 文件，**0** 个失效或非法链接；`npm run verify:no-local-traces`：**944** 个 Git 候选文件通过
  - AI 精简当前事实文档体积校验：`docs/ai/project-context.md` = **27,396** UTF-8 字节、`docs/ai/business-development-manual.md` = **27,445** UTF-8 字节（均严格 `<= 30,720` 字节）
  - `git diff --check`：通过
- **调试宿主、真实线协议往返与快速全量门禁**：
  - `npm run build:runtime:debug`（`target/debug/TiangZ.exe --version` 输出 `TiangZ 0.8.2`）与 `npm run test:external-wire-codec-roundtrip`：**1 文件 / 1 用例**通过
  - `TIANGZ_LOCK_VERSIONS=1 CARGO_BUILD_JOBS=1 npm run verify:quick`：**44/44** 步骤通过（0 failed，0 skipped，耗时 573.4s），含 `check` **9/9**、`test:unit` **64 文件 / 321 用例**、`check:project`（129 文件 0 错 0 警）、`test:client-sdk-native`（C#/C++/Godot 回归）、`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`（默认与 `--features kcp` 零告警）、`cargo test --all-targets` **400/400**、`cargo test --lib --test audit_regressions_lib --features kcp` **44/44**。
- **未在本机重复执行的项**：完整双平台（Windows + Ubuntu）`verify`（含长耗时端到端运行时矩阵与 `release:package`）、`starter`、`security` 与 `coverage`（纯 Node `TiangZ-Examples@v0.7.3` 联合覆盖率及 Linux Rust `llvm-cov`）由推送 `main` 与标签 `v0.8.2` 后由 GitHub Actions 自动执行；Linux `io_uring`、长稳压测与跨仓 `TiangZ-Examples` 联调未在本机 Windows 执行。
