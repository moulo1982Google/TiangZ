# v0.7.15

TiangZ 套件 0.7.15 正式版：将固定依赖的 `TiangZ-DBProxy` Rust 客户端三包（`tiangz-dbproxy-client`、`tiangz-dbproxy-core`、`tiangz-dbproxy-protocol`）与 TypeScript SDK（`@tiangz/dbproxy-sdk`）从 `v0.7.7` 对齐升级到 `v0.7.8`（`0e168f8`），并同步将主仓库 `Cargo.lock` 中的 `serde_json` 从 `1.0.151` 升级至 `1.0.157`，修复 `RUSTSEC-2026-0649` 与 `RUSTSEC-2026-0650` 安全公告。wire 协议格式、协议指纹、Stable Core API（`app/core/public-api.lock.json`，212 个导出）与四端游戏客户端 SDK 源码均不变。

宿主 `--version` 取自 `Cargo.toml`，现为 `0.7.15`。由于版本与依赖锁变化，升级后须重新编译宿主、重新生成启动包并重启 Process；游戏客户端本身（C#/C++/Godot/TS SDK）在本版无源码变化。

## 套件内各仓库标签

| 仓库 | 标签 | 版本 | 相对 0.7.14 套件 |
|---|---|---|---|
| TiangZ | `v0.7.15` | 0.7.15 | 对齐 `TiangZ-DBProxy v0.7.8` 并升级 `serde_json` 至 `1.0.157` |
| TiangZ-DBProxy | `v0.7.8` | 0.7.8 | `Cargo.lock` 升级 `serde_json` 至 `1.0.157`（修复 `RUSTSEC-2026-0649`/`0650`） |
| TiangZ-Examples | `v0.7.3` | 0.7.3 | 无改动 |
| tiangz-developer-tools | `v0.16.6` | Core 0.16.6 / VSIX 0.16.6 | 无改动 |
| tiangz-native-language | `v0.17.3` | Core 0.17.3 / VSIX 0.16.5 | 无改动 |

## 依赖变更

| 依赖 | 原来 | 现在 | 说明 |
|---|---|---|---|
| DBProxy Rust 客户端（`tiangz-dbproxy-client/core/protocol`） | `v0.7.7`（`bf029d71`） | `v0.7.8`（`0e168f8`） | 对齐 DBProxy `v0.7.8` 安全依赖更新，客户端代码不变 |
| `@tiangz/dbproxy-sdk` | `v0.7.7`（`bf029d71`） | `v0.7.8`（`0e168f8`） | 对齐 DBProxy `v0.7.8` 安全依赖更新，SDK 代码不变 |
| `serde_json`（`Cargo.lock`） | `1.0.151` | `1.0.157` | 修复 `RUSTSEC-2026-0649`、`RUSTSEC-2026-0650`（新增传递依赖 `foldhash v0.2.0`） |
| `@tiangz/developer-tools-core` | `v0.16.6` | 不变 | — |
| `@tiangz/native-language-core` | `v0.17.3` | 不变 | — |

## 升级影响

- **宿主与运行时**：必须重编宿主二进制并重新构建运行时启动包，部署时重启 Process；生产代码（`src/`、`app/core/`）无接口或逻辑改动。
- **DBProxy 协议与数据库迁移**：`TiangZ-DBProxy v0.7.8` 保持 wire 协议、协议指纹及数据库迁移 017 不变；0.7.0–0.7.7 与 0.7.8 互相兼容。
- **游戏客户端 SDK**：四端客户端 SDK 在 0.7.14 → 0.7.15 无变化。

## 验证

- **静态门禁、依赖审计与构建（Windows x64，`TIANGZ_LOCK_VERSIONS=1`）**：
  - `npm run verify:quick`、`npm run audit:dependencies`、`cargo audit`、`cargo fmt --all -- --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --lib --locked`、`npm run test:unit`。
