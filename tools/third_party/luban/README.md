# Luban

本目录固定收录Luban官方CLI，用于从Excel生成TiangZ游戏配置。

- 版本：`4.10.2`
- 上游提交：`332018b42be100dfc3e2bc77b7647e79851bb861`
- 上游仓库：<https://github.com/focus-creative-games/luban>
- 许可证：MIT
- 运行要求：.NET SDK/Runtime 8.0或更高版本

生成器统一运行本目录收录的`4.10.2/Luban.dll`（0.7.12 起先复制到暂存目录并加入下面的 TiangZ 插件，见文末一节）。不要单独替换目录中的DLL；升级时必须整体替换、记录新版本和提交，并重新执行游戏配置生成、客户端SDK检查和Runtime冒烟。


## 去注释模板与输出上限

Luban 4.10.2 自带的 Scriban 7 对单个模板的渲染结果有 `TemplateContext.LimitToString` 上限（默认 1,048,576 字符，Luban 没有覆盖）。`typescript-json` 目标把全部枚举、结构和表写进一个 `schema.ts`，渲染结果超过上限时会被静默截成前 1,048,576 字符再接 `...`，而 Luban 仍以 0 退出。

- `server-templates/typescript-json/schema.sbn` 由 4.10.2 官方 `Templates/typescript-json/schema.sbn` 删除全部 `comment` 注释块得到，其余逐字相同（MIT 许可同上）。`tools/codegen_module_game_config.mjs` 给服务端与客户端目标都传 `--customTemplateDir server-templates`（0.7.10 只给服务端，0.7.11 起客户端也用；目录名为兼容下游脚本保留不改），两端生成物都不带注释块，字段含义以表格定义为准。
- 生成器在发布前检查每个 `schema.ts`：以 `...` 结尾或 TypeScript 语法诊断不为零即失败，不覆盖已有产物；长度达到上限的 90% 时在标准错误输出告警并给出剩余字符数。
- 升级 Luban 时，用新版官方模板重新删除注释块生成这份副本，并重新执行 `node tools/module_game_config_limit_self_test.mjs`；若新版本已解除或改变上限，同步修改生成器里的上限常量与本说明。

## TiangZ 插件代码目标 `tiangz-typescript-json`（0.7.12 起）

`plugins/tiangz-typescript-json/` 是 TiangZ 自己的 Luban 插件（Apache-2.0，不属于上游收录内容），走 Luban 官方插件机制，不改上面 `4.10.2/` 里的任何文件：

- 代码目标 `tiangz-typescript-json` 继承官方 `TypescriptJsonCodeTarget`，`TemplateDir` 仍是 `typescript-json`（官方模板或 `--customTemplateDir` 给的去注释模板照常生效），只在 `OnCreateTemplateContext` 里先调基类、再把 `TemplateContext.LimitToString` 设为 **8,388,608**。上限保持显式：超出时 Scriban 照旧截断并接 `...`，由生成器的截断检查拒绝。低于官方上限时输出与官方 `typescript-json` 逐字节相同（自测核对）。
- 加载方式：Luban 只扫描 `Luban.dll` 所在目录里文件名含 `Luban` 的 DLL，并且要求程序集登记在 .NET 宿主的依赖清单里。所以 `tools/luban_plugin.mjs` 的 `stageLubanWithPlugin` 每次把 `4.10.2/` 复制到调用方的暂存目录（约 5.5 MB），放入 `Luban.TiangZ.dll` 与 `Luban.TiangZ.deps.json`，再用 `dotnet exec --additional-deps <暂存>/Luban.TiangZ.deps.json <暂存>/Luban.dll` 运行。只把 DLL 放进目录而不登记，任何一次 Luban 调用都会以 `Could not load file or assembly` 失败。
- 直接调用收录的官方 `4.10.2/Luban.dll` 不受插件影响，仍是 1,048,576 上限；下游自行调用 Luban 比对生成物的脚本应改用 `stageLubanWithPlugin` 与 `-c tiangz-typescript-json`，否则超过官方上限后会把截断误报为结构变化。
- DLL 预构建入库（.NET SDK 8.0.428，确定性构建），`plugin.json` 登记 DLL 与源文件的 SHA-256；生成器运行前核对，不一致时拒绝运行。改源码后执行 `node tools/build_luban_plugin.mjs`（需要 .NET 8 SDK）重建并重写登记；`--check` 只核哈希（不需要 SDK），`--rebuild-check` 在临时目录重建并逐字节比较（结果依赖 SDK 版本；另外 .NET SDK 会把当前 git 提交号写进程序集的 InformationalVersion，所以在入库 DLL 之后的任何提交上该检查都会报“不同”——已知限制，不代表 DLL 与源码不一致：给 `dotnet build` 加 `-p:SourceRevisionId=<入库 DLL 里记录的提交号>` 后重建与入库 DLL 逐字节相同，0.7.12 发布时核对过，入库 DLL 记录的提交号是 `f0bb48c55098bf1a1e23017cefce9c136a68672e`）。CI 不构建插件。
- 升级 Luban 时要重新验证插件：5.x 的 `SimpleLauncher` 改为 `PipelineScope`，插件扫描位置变了；Scriban 7.5 起另有 `OutputLimit` 与 `OnOutputLimit`，届时可改用它们。
