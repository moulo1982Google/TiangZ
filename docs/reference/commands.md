# 常用命令参考

> 2026-09-17：Hotfix 与 Luban 配置改为完整配对发布、帧间原子提交。`build:hotfix` / `build:game-config` 均输出联合候选；`reload` 和本机 `hotfix plan/apply/status/rollback` 操作整套，`reload-config` 仅作联合加载别名。Hotfix manifest 包含 gameConfigHash/releaseId，配置单改也改变 bundleVersion。现有 pendingAsync/pendingIngress 安全条件保留；等待期间仍推进主循环。Model/schema/冷数据变化仍重启，客户端和持久业务状态不随发布回滚。旧的两条独立在线切换说明已被取代；首次使用须重建宿主与 Model 并重启。详细流程以 docs/design/typescript-hot-reload.md 的联合发布章节为准。

## 新游戏

```powershell
npm run project:create -- --path ../MyGame --id org.example.game
```

随后在 MyGame 使用 doctor、setup、check、build、host-build、start、smoke、inspect、dev。dev 监听现有 Hotfix 行为并发布候选；Model/协议/模块声明变化要求重建重启，不在线迁移字段。

插件的创建与检查入口调用同一组宿主工具。模块系统以 tiangz.project.json 和 tiangz.module.json 为事实，不靠 Demo 目录猜测。

`node <声明宿主>/tools/game_project.mjs check --project <工程> --json` 输出单份分阶段报告。源字节/实际解析包身份与清单 graphHash 分开记录；验证阶段 testCount 不适用。首个失败、中止或 unavailable 后剩余阶段 skipped，无 Native 模块单列 not-applicable。人类与 JSON 模式使用相同期限和有界输出；真实 Model/Native 编译与 Native 运算、服务、数据库、目标客户端分别报告。

## 引擎维护

热更一小时持续负载（先取得测试授权）：`node tools/hotfix_load_soak.mjs --seconds 3600 --clients 500 --reload-seconds 600 --requests-per-second 2`。先构建匹配宿主并运行完整回归；报告留在脚本打印的 `temp/hotfix-load-*`，不连接现有数据库。边界与判定见[热更设计](../design/typescript-hot-reload.md#持续负载与换机复测)。

持久 ID 隔离验收：`node tools/global_id_runtime_self_test.mjs`。需先构建 TiangZ 与同级 DBProxy 的 debug 二进制；只启动自有内存后端与临时进程，不连接现有数据库。生产切换见[号段配置与恢复约束](../design/global-id-ranges.md)。

合服只读规划：`node tools/realm_merge_plan.mjs --catalog <目录.json> --request <请求.json> --policy <模块策略.json>`。目录/请求为格式 v2，策略为格式 v1；输出不是可执行迁移。开发者职责见[租户与区服边界](../design/tenant-realm-foundation.md)。

| 命令 | 作用 |
| --- | --- |
| codegen | 引擎通用生成物 |
| build | 默认 modules 宿主的 TS 和初始配置包 |
| build:hotfix / build:game-config | 完整 Hotfix + 配置的不可变联合候选，不重建 Model |
| hotfix -- plan/apply/status/rollback | 本机显式启用管理入口的 Process：检查、提交、查询、整套回滚 |
| test:hotfix-load | 独立本机20客户端短测：主动暂停超时恢复、配对拒绝/切换/回滚与序号核验 |
| test:hotfix-faults | 双进程、500排队请求、内部暂存满、断线/停机故障矩阵；默认不连接DB，真实存储需显式选择，见[复跑说明](../design/hotfix-fault-acceptance-20260917.md) |
| build:runtime:debug | 不带游戏 Native 的 Rust 宿主 |
| modules:link -- --source <模块> --modules-dir <目录> --name <名称> | 安装外部模块根 |
| modules:prepare -- --modules-dir <目录> | 编辑器路径与声明发现 |
| modules:typecheck -- --modules-dir <目录> | 检查模块类型和直接依赖 |
| modules:check-exports -- --modules-dir <目录> --json | 真实 Model 登记/导出预检；不验证 Native 运算或启动服务 |
| test:module-model-exports | 导出合法/非法值、Native 拒绝执行、期限/收尾与检查顺序 |
| test:module-protocol-merge | 真实 Git 无冲突合并撞号、正式检查与失败不改写 |
| test:ai-assistants | AI 维护源生成/规则引用/重复与缺失反例；不是安装或模型行为评估 |
| codegen:module-protocol | 模块自有 protobuf/SDK |
| codegen:module-config | 模块自有 Luban 配置 |
| codegen:module-native | 模块自有 Native 接口 |
| codegen:module-systems -- --module <id> --modules-dir <目录> | 模块 System 方法声明与 bootstrap |
| build:module-native -- --modules-dir <目录> | 含所选 Native 模块的独立二进制 |
| modules:inspect -- --modules-dir <目录> --json | 结构导航，供终端和插件共用 |
| verify:quick | 框架快速矩阵，不含固定拓扑游戏测试 |
| test:game-project、test:game-project-dev | 中立脚手架真实启动/热更验收 |
| release:suite-docs | 为一次套件发布生成四份通用附件（suite-release-manifest.json、DEPENDENCY-AUDIT.md、POST-RELEASE-TEST-PLAN.md、SHA256SUMS）：提交、树、CI 运行、依赖审计结果和附件哈希都在运行时从 git、GitHub CLI（需要已登录的 `gh`，或用 `GH_BIN` 指定）和实际文件读取；`--config` 的格式见 `tools/release/suite-release.example.json` |
| test:release-suite-docs | 上述生成器的单元测试（临时 git 仓库、假的 GitHub 接口与假的 npm audit） |
| test:unit:coverage | 调用 Examples 的联合覆盖率，保持原 Core 门槛；多出的参数原样交给 vitest（CI 用 `-- --coverage.reporter=lcov` 生成 Codecov 报告） |
| verify:release | 发布前严格检查版本、协议与 API 锁 |

上表命令均使用 npm run。完整当前脚本清单以根 package.json 为准。旧 --host-profile demo 已移除，默认 modules；不通过兼容别名偷偷装配 MMORPG。

`npm run verify` 先构建普通 Rust 宿主，再执行 quick 与运行时用例，共 9 步。选择 Cargo feature 时，在同一命令环境设置 `TIANGZ_VERIFY_CARGO_FEATURES`，例如 PowerShell 的 `$env:TIANGZ_VERIFY_CARGO_FEATURES='kcp'`；构建、Clippy、Rust 测试和嵌套矩阵均继承该选择。未设置时使用默认 features。`node tools/run_test_matrix.mjs --plan full` 只展示执行计划。`dist/test-results/full.json` 记录实际普通宿主 SHA256 与 feature 选择；组合 Native 宿主另有独立构建身份，不由这个哈希代替。

矩阵每步有独立期限：普通检查 5 分钟，Rust/Native 构建与嵌套 check 30 分钟，嵌套 quick 90 分钟。`TIANGZ_VERIFY_TIMEOUT_SCALE` 可设 0.1..100 的倍率，`--plan` 显示实际毫秒。超时回收所属进程树后继续；Ctrl+C/SIGTERM 中止整轮并将后续标为 skipped，JSON/JUnit 仍保留结果。若回收失败则不启动后续步骤。Windows 使用随仓库 PowerShell Job Object 辅助器，Linux 使用进程组及父级 IPC 生命周期；见[矩阵期限](../history/v0.7/v0.7-matrix-lifecycle.md)。

配套组件生成：module:new-component -- --project ../MyGame --module org.example.game --name Inventory --feature inventory --dry-run；去掉 dry-run 才写入。生成器不替开发者决定组件所有者。

## MMORPG / 客户端示例

在同级 TiangZ-Examples 使用：

```powershell
npm run server:build
npm run server:native-build
npm run codegen:sdk
npm run sdk:sync
npm run check
npm test
npm run test:native
npm run test:runtime
```

server:start 启动原有本地端口配置；test:runtime 则启动随机端口的隔离内存进程，不操作既有服务。hello 会构建并启动服务，不是只读检查。

verify:server-assets 验证部署和可观测性资产。历史长稳/故障工具不再作为引擎的日常命令，见 Examples/legacy/README.md。

Cocos 编辑器构建、真实数据库验收、生产发布与大规模压测需要明确选择对应工程和环境，不包含在普通快速检查内。

## 部署根

运行 TiangZ 时传 --runtime-root=<游戏目录> 和游戏配置；该目录包含 dist/ 与 configs/。显式路径无效直接失败，不回退主工程。Native 模块资源也相对此根解析；二进制、Model、Hotfix、配置包及所需地图资源必须成套部署。
# Rust 模块脚手架（2026-09-16）

在宿主执行 `npm run project:create -- --path ../MyRustGame --id org.example.game --with-rust` 创建含 TS/Rust 调用示例的教学工程；`npm run modules:create -- --path ../MyModules/native --id org.example.native --with-rust` 只创建模块输入。参见生成的 RUST.md。

在教学工程执行 setup → host-build → build → smoke（均为 npm run 命令）；check 包含 Cargo check，start 使用匹配的组合二进制，dev 暂不支持 Native。`npm run test:module-native-scaffold` 验证脚手架/生成/TS 构建与拒绝路径；`npm run test:module-native-scaffold-runtime` 额外编译组合宿主并运行真实 RPC、正常停机与过期二进制拒绝。测试只使用自身临时工程，不访问数据库。
