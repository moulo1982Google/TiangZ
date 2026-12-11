# v0.7.12

TiangZ 套件 0.7.12 正式版：模块游戏配置生成器改用 TiangZ 自己的 Luban 插件代码目标，把 Luban 4.10.2 的 Scriban 单模板输出上限从 1,048,576 提高到 8,388,608 字符。只改生成工具；Rust 运行时行为、协议、Stable API 导出、TypeScript 类型、客户端 SDK 与依赖都和 0.7.11 相同。

宿主 `--version` 取自 `Cargo.toml`，现为 0.7.12。`tools/game_project.mjs`、`dev_runtime.mjs` 等启动器会核对宿主版本与 `package.json`，因此用这些入口的工程升级后需要重建宿主。

## 套件内各仓库标签

| 仓库 | 标签 | 版本 | 相对 0.7.11 套件 |
|---|---|---|---|
| TiangZ | `v0.7.12` | 0.7.12 | 模块游戏配置生成器改用 Luban 插件代码目标 |
| TiangZ-DBProxy | `v0.7.6` | 0.7.6 | 无改动；宿主仍固定依赖 `v0.7.6` |
| TiangZ-Examples | `v0.7.3` | 0.7.3 | 无改动 |
| tiangz-developer-tools | `v0.16.6` | Core 0.16.6 / VSIX 0.16.6 | 无改动 |
| tiangz-native-language | `v0.17.3` | Core 0.17.3 / VSIX 0.16.5 | 无改动 |

## 模块游戏配置：Luban 单模板输出上限提高到 8,388,608 字符

Luban 4.10.2 自带的 Scriban 7 把单个模板的渲染结果限制为 `TemplateContext.LimitToString`（默认 1,048,576 字符，Luban 没有覆盖），超出时静默截成上限长度加 `...`，Luban 仍以 0 退出。0.7.10、0.7.11 先把两端 `schema.ts` 换成去注释块模板争取余量，但这只是延后，配置表继续增加仍会再次撞上。

- 新增 TiangZ 自己的 Luban 插件代码目标 `tiangz-typescript-json`（`tools/third_party/luban/plugins/tiangz-typescript-json`），走 Luban 官方插件机制，不改收录的 Luban 4.10.2：继承官方 `typescript-json`，模板目录相同（含 `--customTemplateDir` 覆盖），只把 `TemplateContext.LimitToString` 显式设为 8,388,608。
- `codegen_module_game_config` 每次把收录的 Luban 复制到暂存目录再放入插件，用 `dotnet exec --additional-deps` 运行暂存目录里的 `Luban.dll`（`tools/luban_plugin.mjs`）；收录目录保持原样。超出新上限时仍会截断，由原有的截断与语法检查拒绝；90% 告警线随新上限计算。
- 插件 DLL 预构建入库，`plugin.json` 登记源文件与 DLL 的 SHA-256；`tools/build_luban_plugin.mjs` 负责重建与核对（需要 .NET 8 SDK）；生成器与 CI 只需 .NET 8 Runtime。生成器在运行前核对插件与登记一致，不一致就拒绝运行。
- 自测 `module_game_config_limit_self_test`：插件目标与官方目标在 20 张表夹具上逐字节相同；170 张表（超过官方上限）官方目标截断、插件目标两端完整生成并通过严格类型检查；只客户端或两端超过 8,388,608 时整次生成失败且两端已发布产物不变；插件与生成器的上限常量一致。原来“170 张表必须失败”的断言随上限变化改为必须成功。

## 升级影响

- 低于 1,048,576 字符的现有生成物逐字节不变，`schemaFingerprint` 不变，不需要重新生成、重启 Process 或重建客户端。
- 本机需要 .NET 8 Runtime（原来就需要，用来运行 Luban）。
- 直接调用收录的官方 `Luban.dll` 自行生成或比对 `schema.ts` 的下游脚本，在生成物超过 1,048,576 字符后会截断；应改用 `stageLubanWithPlugin` 与 `-c tiangz-typescript-json`。
- 宿主版本号变化，使用启动器版本核对的工程需重建宿主。

## 验证

- 本地（Windows，发布分支 `release/v0.7.12`，基于 `v0.7.11` 的合并提交 `5b218aee`）：`verify:quick` 中不依赖 Rust 构建的全部 npm 与 node 步骤逐项串行通过（含 `test:game-modules`、`verify:codegen`、`verify:version`（发布锁 `TIANGZ_LOCK_VERSIONS=1`）、`test:ai-assistants`），插件登记核对（`build_luban_plugin.mjs --check`）通过。`--rebuild-check` 报“不同”，原因是 .NET SDK 把当前提交号写进程序集的 InformationalVersion（已知限制，已写入 `tools/third_party/luban/README.md`）；把 `SourceRevisionId` 固定为入库 DLL 里记录的提交号 `f0bb48c55098bf1a1e23017cefce9c136a68672e` 重建后，与入库 DLL 逐字节相同（SHA-256 `c0b637ab…8cf`，SDK 8.0.428），说明入库 DLL 就是当前插件源码的构建结果。
- 本次未执行：cargo fmt/clippy/test 与 `check` 的宿主构建阶段（未改 Rust 源码，只有 `Cargo.toml` 与 `Cargo.lock` 里的版本号）、`npm run audit:dependencies`（依赖与 0.7.11 相同，发布时由套件文档工具另行审计，漏洞数 0）、长稳与性能测量。以上为发布前的本地验证记录；2026-12-04 已推送 main 与标签 `v0.7.12`，标签上的 `verify`（Windows、Linux）、`starter`、`security` 与 main 上的 `coverage` 等 GitHub CI 均 success，并已发布 GitHub Release（Latest）。
