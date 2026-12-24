# TiangZ AI 协作入口

本文件是进入 TiangZ 仓库的 AI 编码助手必须先读的规则。它只保存高优先级约束；完整架构背景见 [AI 项目上下文](docs/ai/project-context.md)，业务开发流程见 [AI 业务开发手册](docs/ai/business-development-manual.md)。

## 开始工作前

1. 执行 `git status --short`，保留用户已有修改、未跟踪文件和本地配置，不得擅自还原、删除或覆盖。
2. 先判断请求属于业务、协议、客户端、框架、Rust Runtime、生成器还是性能工具。
3. 业务需求先查 `docs/patterns` 和 [能力归属表](docs/design/capability-ownership.md)，明确所有者、Entity形态、生命周期、Audience和同步语义，再查找 `app/model/domains` 中可复用的稳定契约，以及 `../TiangZ-Examples/modules/mmorpg/src/model`、`../TiangZ-Examples/modules/mmorpg/src/hotfix` 中最接近的领域适配实现。
4. 当前事实的可信顺序是：运行中的代码与测试 > `README.md`、`docs/tutorials`、`docs/reference`、`docs/design/maintainer-guide.md` > `docs/roadmap.md` > 历史 `phase*_plan/acceptance` 和旧性能报告。
5. 用户说“讨论”“先看”或“先别改”时，只检查和说明，不修改文件。
6. 遇到有复用价值的失败，必须在同轮把“现象、真实原因、正确做法、禁止的绕过方式、复测命令和证据”写入AI开发文档，并同步上下文入口；区分夹具错误、环境问题和框架缺陷，不能只留在聊天或临时日志中。先读[失败教训与复测流程](docs/ai/business-development-manual.md#失败教训与复测流程)，避免上下文丢失后重复犯错。

## 架构世界观

```text
Machine
  -> OS Process（一个 V8、一个 TS 业务线程）
      -> EntryScene（配置启动的顶层业务边界）
          -> Scene（动态地图、副本等业务容器）
              -> Unit/Actor（玩家、怪物、NPC 等消息目标）
                  -> Component（状态与领域能力）
```

- Rust/Tokio负责网络、分帧、背压、跨进程连接、宿主能力和Rust权威实体数据。
- TypeScript负责Scene、Actor、Component、Handler和业务编排；其中Model定义稳定状态，只有Hotfix行为允许在线替换。
- 一个Process内可以启动多个EntryScene；同进程调用进入目标mailbox，跨进程调用走Inner TCP，业务代码不判断本地或远程。
- Actor通过`InstanceId`直接定位并进入自己的mailbox。不得收到玩家消息后遍历地图寻找玩家。
- `ordered` mailbox在Handler跨越`await`时仍保持同一Actor/Scene串行；`unordered`允许异步重叠，但不会获得多线程CPU并行。

## 默认修改边界

| 路径 | 职责 | 业务需求默认是否修改 |
|---|---|---|
| `app/model/domains` | 跨游戏可复用的稳定领域契约、ChildEntity和Component容器 | 只有多个领域的稳定语义已经验证后才扩展 |
| `../TiangZ-Examples/modules/mmorpg/src/model` | MMORPG不可热更的Scene、Entity、Component状态和适配器 | 需要新增MMORPG状态或类型时；修改后必须重启Process |
| 模块的 `src/hotfix` | 可热更的Handler和领域方法实现 | 普通服务端行为需求默认修改；主工程 `app/hotfix` 仅保留宿主入口 |
| 模块的 `proto` | 模块自有协议与锁 | 需要新业务消息时；不要写入主工程协议目录 |
| 同级 `TiangZ-Examples/clients` | 独立客户端示例、资源和客户端检查 | 需要客户端行为时；不在主工程重建 client_demo |
| 游戏工程的 `configs` | Process/Scene部署配置 | 需要新增实例或环境时；主工程不携带示例拓扑 |
| 模块的 `native`/`native_data` | 模块自有Rust权威数据原型与Native op声明 | 只有明确的数据下沉需求时，以模块清单声明的路径为准 |
| `../TiangZ-Examples/modules/mmorpg/rust/src/game` | 不可热更的Rust游戏业务模块 | 用户明确选择Rust实现且收益成立时 |
| `app/core` | TypeScript框架 | 默认不修改 |
| `src` | Rust Runtime、网络和宿主 | 默认不修改 |
| `tools` | codegen、检查和维护工具 | 默认不修改 |
| `app/generated`、`src/generated`、客户端`Generated` | 自动生成物 | 永远不手工修改 |
| `modules/` | 构建期发现的外置游戏模块安装点 | 领域源码留在独立模块；不得借模块反向修改Core |

如果业务可以通过现有Scene、Actor、Component、协议和广播能力完成，不得为了该业务新增Core抽象或Rust特殊分支。确实缺少通用能力时，先说明现有机制为什么无法表达、影响范围和最小扩展方案，再修改框架。

当前MMORPG示例不是Core的定义：`app/model/domains`是跨游戏的稳定契约层，`../TiangZ-Examples/modules/mmorpg/src/model`、`../TiangZ-Examples/modules/mmorpg/src/hotfix`和`../TiangZ-Examples/modules/mmorpg/rust/src/game`是具体领域层；AOI、MapHost、NavMesh、怪物、NPC、目标选择和地图技能调度必须留在MMORPG领域。`app/core`只承载运行时语义。修改分层入口后运行`npm run verify:domain-boundaries`，不要用新的转发层绕过边界。详细规则见[能力归属表](docs/design/capability-ownership.md)。

外置游戏模块只通过`tiangz.module.json`、`defineGameModule`、Stable Model/Core入口和显式Model/Hotfix loader接入。给现有Entity贡献Component时，只能在发布前的Factory边界使用强类型`entityExtensionHandler/applyEntityExtensions`；装配器不得异步，也不能代替Entity/Component生命周期。Core可以拥有发现、依赖图、装载与兼容指纹，不能拥有具体模块的协议、地图、职业、技能、任务或内容数据。模块不得携带自动执行的Shell/SQL安装脚本；完整规则见[外置游戏模块](docs/design/external-game-modules.md)。

Developer Tools的设计向导、`@tiangz`、`tiangz-design`和MCP只能提供设计建议。AI解释不能覆盖确定性规则，也不能替代代码、项目检查、生成锁与测试。

Hotfix只能通过`#tiangz/model`取得Model与Core的稳定类型，禁止深层导入`app/model`或`app/core`。Model业务代码只能从`app/core/public.ts`导入Core能力；`app/model/main.ts`是宿主启动桥接例外，不是业务代码模板，Bench代码仍必须走Stable入口。`app/core/public.ts`及`public-api.lock.json`定义Stable API；其他Core路径默认是Internal。公共API分级和变更流程见[公共API与版本稳定性](docs/reference/api-stability.md)。

## Model与Hotfix硬边界

- `app/model`随Process启动加载一次，运行中没有Model reload API，也不得新增这种入口。
- Model承载实例字段、构造、继承、状态默认值、Scene/Entity/Component身份和稳定方法形状；任何修改都必须完整构建、部署并重启Process。
- Hotfix只承载方法实现和Handler绑定。`@hotfixFor(ModelType)`实现类不得声明字段、构造函数、静态初始化块或改变继承关系。
- 热更不得改变协议锁、Stable Core API、Native schema或Model源码指纹；兼容性不符时必须拒绝，不提供强制跳过参数。
- 不为在线热更设计字段migration。需要字段迁移说明Model已经改变，应走版本化部署、数据兼容和Process重启。
- 当前热更事务基础支持候选预检、暂存、prototype/Handler提交和失败回滚；生产操作入口及重复在线切换验收未完成前，不宣称“替换文件即可在线生效”。

## 业务代码形状

推荐调用链：

```text
协议 Handler（薄适配）
  -> Unit/Scene 领域方法（功能胶水）
      -> 一个或多个 Component（状态和领域能力）
```

- 一个协议入口一个独立Handler文件；小型EntryScene可继续使用方法装饰器。
- Handler可协调多个Component，不要求绑定到单一Component。
- 不增加只转发一次调用的`Sink`、`Delegate`、`Manager`或事件层。
- 在Factory中使用`AddComponent`确定Entity能力；运行时使用`GetComponent`访问必需能力。
- `Awake`必须同步。数据库、RPC等异步初始化由Factory在发布Entity前显式等待。
- 游戏业务代码严禁通过 `await sleep/delay/TimerSystem.WaitAsync` 等等待时间，短延迟、零延迟也不例外；不得用原生计时器、Promise 包装或 `.then` 绕过。延迟、倒计时、到期和周期事件必须使用所有者的 `NewOnceTimer/NewRepeatedTimer` 与方法名回调。数据库、RPC、锁等结果等待仍允许，详见[时间调度硬约束](docs/patterns/timer-update-and-action.md)。
- 业务日志使用注入的`Logger`或`scene.logger`，不得新增`console.log`。
- 业务状态归属Scene、Actor或Component；不得用模块级可变变量或全局单例替代正确所有权。

## 协议与状态同步

- 网络帧固定为`[length:u32 BE][msgcode:u16 BE][protobuf payload]`。
- `rpcId`属于`IRequest/IResponse` payload，不属于公共帧头，业务代码不手工处理。
- RPC使用生成的descriptor和强类型Client，不手写msgcode、codec或请求响应关联表。
- 客户端C协议不能直接用于进程间Inner RPC；模块须声明S协议并生成内部descriptor，即使payload相同也不能复用外部协议身份。不得关闭传输访问校验来让夹具通过。
- Snapshot用于进入、重连和主动全量同步；Delta用于可覆盖状态；Event用于技能、道具、掉落等不可丢失事实。
- `latest`只用于相同稳定key可覆盖的状态；`event`不得静默覆盖。
- Audience决定“发给谁”，descriptor决定“如何排队和合并”，两者不得耦合。
- 修改proto后不要静默更新opcode/schema锁。新增或变更协议必须在说明契约影响后显式执行`npm run codegen:proto:update-lock`。

## Rust权威数据

- 当前跨帧高频Entity数据可存放在Rust实体存储中，TS只持有generation handle。
- “Rust Arena”在本项目中指Rust侧集中管理Entity的存储，不是业务开发者需要直接操作的特殊语言功能。
- 普通业务数据默认先使用TS Component。只有数据量、访问频率、批量编码或热更状态所有权存在明确收益，并且用户同意后，才增加`.native`原型或Native op。
- 数据下沉后固定为`TS -> generated Fast Op -> Rust Entity Store`；Rust不得回调TS读取权威状态。
- 不在Update中默认逐实体逐字段跨边界扫描；需要批量处理时设计粗粒度op。但标量getter/setter仍是允许的API，由开发者根据指标决定是否使用。
- Rust游戏业务只放`src/game/<domain>`；`../TiangZ-Examples/modules/mmorpg/rust/src/native_data.rs`保留框架Store和受控访问边界，不继续承载Buff、战斗等业务实现。
- Unit/Session/Scene Handler即使由Rust实现业务算法，也必须先经过TS路由与mailbox；只有Ping、握手等明确的基础设施控制帧可以在Rust网络入口消费。

## 代码和文档约定

- 手写`app/core`、`app/model`、`app/hotfix`和`src`函数注释遵循[代码注释约定](docs/reference/coding-conventions.md)：中文在前、英文在后，重点说明副作用、生命周期、顺序和错误语义。
- 新增文档以中文为主；公共术语可保留英文对照。
- 任何架构、目录边界、数据所有权、协议语义或业务开发流程的设计变更，都必须在同一改动中同步更新[AI项目上下文](docs/ai/project-context.md)和[AI业务开发手册](docs/ai/business-development-manual.md)。不能只改代码或只更新其中一份。
- 不修改Generated文件；修改其输入后运行codegen。
- 不做无关重构，不改无关性能参数，不清理用户文件。
- 模块 `native.workers` 是 Process 级固定资源；多个 Scene 共用容量与不可逆 drain，必须明确唯一所有者。丢弃 Promise 不取消计算，热更须等待计算与 V8 交付；清单、Rust 源码和 ABI 变化须重建并重启。见[Native worker](docs/design/native-workers.md)。
- 长稳和大规模性能测试会长时间占用机器，未经用户明确许可不运行。

## 最低验证

```powershell
# 普通业务和文档之外的代码修改
npm run verify:quick

# 协议、进程通信、mailbox、背压或生命周期边界
npm run verify
```

小范围业务修改可以先执行针对性测试，具体矩阵见[AI业务开发手册](docs/ai/business-development-manual.md)。最终回复必须说明修改文件、codegen情况、实际执行的验证以及未执行的验证。

## 当前技术方向

- TypeScript是默认主业务语言；性能敏感且规则稳定的领域可显式选择`../TiangZ-Examples/modules/mmorpg/rust/src/game`中的Rust模块，但修改后必须重新编译并重启Process。
- Wasm只作为未来重计算模块的候选，例如确定性战斗核心；当前不接入。
- Rhai只作为未来脚本后端候选；当前不为它增加兼容层。
- 当前正式版本为 `0.8.2`（2026-12-24：开发依赖安全补丁，通过 `npm audit fix` 将 `package-lock.json` 中的 `vite` 从 `8.3.5` 升级至 `8.4.6` 并同步更新 `rolldown` 等传递开发依赖，修复 `GHSA-p4f5-76q4-ffq7` 使 `security` / `audit:dependencies` 恢复全绿；运行时代码、协议锁、Stable Core API `236` 导出 / 签名 `20a21ac5b59a`、四端客户端 SDK 与 DBProxy `v0.8.1` / `@tiangz/native-language-core v0.18.0` 依赖均同 `0.8.1`，宿主 `--version` 升至 `0.8.2` 需重建宿主并重启 Process），发布身份见 [docs/releases/RELEASE-v0.8.2.md](docs/releases/RELEASE-v0.8.2.md)；上一正式版本 `0.8.1`（2026-12-12，替代已推送但未发布 GitHub Release 的 `v0.8.0` 标签：修复 `docs/README.md` 链接 `.git/info/exclude` 本地文件问题并加固 `tools/verify_doc_links.mjs` 跳过被忽略 Markdown 且以 `[gitignored-target]` 拦截指向 `.gitignore`/`.git/info/exclude` 的链接；将依赖真实调试宿主的 `external_wire_codec_client_roundtrip` 迁至 `tests/runtime/external_wire_codec_client_roundtrip.spec.ts` 并通过 `npm run test:external-wire-codec-roundtrip` 接入 `npm run verify`，保证纯 Node `test:unit` 与 `coverage` 任务无需 Rust 二进制；运行时代码、协议、Stable Core API `236` 导出 / 签名 `20a21ac5b59a` 与 DBProxy `v0.8.1` / `@tiangz/native-language-core v0.18.0` 依赖均同 `0.8.0`，宿主 `--version` 升至 `0.8.1` 需重建宿主并重启 Process），发布身份见 [docs/releases/RELEASE-v0.8.1.md](docs/releases/RELEASE-v0.8.1.md)；前序未发 Release 标签 `0.8.0`（2026-12-11：落地 Timer 物理堆摘除、Native Worker v2 二进制 ABI / 三态撤单 / 两级 RAII 预算 / `V8ThreadToken<'op>`、Gate 端点级 `externalWireCodec` 与 `outer/tcp` 增量分帧、跨机 `ResourceLease (29995)` 栅栏 / Gate 下行就绪屏障 / 构造期只读 `EntrySceneOptions.runtimeCapabilities`、三步文档重组与 `verify:doc-links` 门禁），发布说明见 [docs/releases/RELEASE-v0.8.0.md](docs/releases/RELEASE-v0.8.0.md)；上一正式版本 `0.7.15`（2026-12-08：DBProxy 客户端与 SDK 升级到 `v0.7.8`，并升级 `serde_json` 至 `1.0.157` 修复 `RUSTSEC-2026-0649`/`0650`；`public-api.lock.json`、既有协议锁与游戏客户端 SDK 不变；需重建宿主并重启 Process），发布身份见 docs/releases/RELEASE-v0.7.15.md；上一正式版本 `0.7.14`（2026-12-06：DBProxy 客户端与 SDK 升级到 `v0.7.7`，合入客户端备用节点语义、帧活性、输入契约与 TS SDK 防御性拷贝/校验加固；`public-api.lock.json`、既有协议锁与游戏客户端 SDK 不变；需重建宿主并重启 Process），发布身份见 docs/releases/RELEASE-v0.7.14.md；上一正式版本 `0.7.13`（2026-12-04：全仓异常隔离、Rust/C++ FFI 与 KCP 边界、四端客户端 SDK（TS/C#/C++/Godot）及静态门禁与跨语言 38 项回归套件加固；`public-api.lock.json` 与既有协议锁逐字节不变；涉及 Rust 宿主、`app/core` 与四端 SDK，需重建宿主并重新同步客户端 SDK），发布身份见 docs/releases/RELEASE-v0.7.13.md；上一正式版本 `0.7.12`（2026-12-04：模块游戏配置生成器改用 TiangZ 的 Luban 插件代码目标，单模板输出上限从 1,048,576 提高到 8,388,608 字符，现有生成物逐字节不变，不需要重新生成；只改生成工具，Rust 运行时行为、协议与 Stable API 不变，宿主 `--version` 变化需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.12.md；上一正式版本 `0.7.11`（2026-11-27：模块游戏配置生成器的客户端目标也改用去注释块模板，已有模块需重新生成客户端配置并重建客户端；Rust 依赖安全补丁 quinn-proto/quinn-udp/url；Rust 运行时行为、协议与 Stable API 不变，需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.11.md；上一正式版本 `0.7.10`（2026-11-24：模块游戏配置生成修正，服务端 `schema.ts` 改用去注释块模板并在发布前检查 Luban 单模板输出截断；已有模块需重新生成配置并重启 Process；Rust 运行时、协议与 Stable API 不变，需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.10.md；上一正式版本 `0.7.9`（2026-11-02：套件内依赖对齐最新标签，DBProxy 客户端与 SDK `v0.7.6`、Native Language Core `v0.17.3`；服务端运行时行为、协议与 Stable API 不变，需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.9.md；上一正式版本 `0.7.8`（2026-11-02：Developer Tools Core 固定版本升到 `v0.16.6`（依赖安全补丁，规则不变），套件内工具仓库与 Examples 各发补丁版；服务端运行时行为、协议与 Stable API 不变，需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.8.md；上一正式版本 `0.7.7`（2026-11-01：客户端 SDK 远端关闭时保留已入队的 RPC 回复，C# 远端关闭改由 `Update()` 处理；rustls-webpki 等依赖安全补丁；服务端运行时行为、协议与 Stable API 不变，需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.7.md；再上一版 `0.7.6`（2026-10-16：崩溃诊断 `process.diagnostics.crash`，默认关闭，开启后 panic、V8 内存耗尽、Windows 未处理异常与 Watcher 子进程退出会留下报告；运行时行为、协议与 Stable API 不变，需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.6.md；再上一版 `0.7.5`（2026-10-15：DBProxy 依赖升到 `v0.7.3`，可识别 `OPERATION_EXPIRED`；套件发布附件生成器；Runtime 行为与 Stable API 不变，需重建宿主），发布身份见 docs/releases/RELEASE-v0.7.5.md；再之前 `0.7.4`（2026-10-13：真实 Model 导出预检、合并后协议撞号检查、检查阶段结果与身份、AI 开发规则与设计工具 0.16.3、quinn-proto 安全补丁）见 docs/releases/RELEASE-v0.7.4.md；再之前 `0.7.3`（2026-10-11：开发锁残留时自动清除，只改工具）见 docs/releases/RELEASE-v0.7.3.md；再之前 `0.7.2`（2026-10-11：Watcher 持续重启策略、补跑微任务进入 Tokio 上下文、GC 统计修正、deno_core 0.412）见 docs/releases/RELEASE-v0.7.2.md；再上一版 `0.7.1`（2026-10-08，修补 0.7.0）见 docs/releases/RELEASE-v0.7.1.md；之前的候选 `v0.7.0-rc1` 见 [候选冻结](docs/history/v0.7/v0.7-release-candidate.md)。以后的缺陷按 0.8.x 小版本修补。上一正式版本为 `0.6.5`（2026-09-30）；原 `0.6.0-alpha.0` 为历史开发号。0.6.5整合后的源码须独立验证，不继承旧引擎制品或DBProxy长稳资格，见[源码对齐](docs/history/v0.7/v0.7-merge-0.6.5.md)。
- DBProxy 依赖固定套件 tag `v0.8.1`（替代已推送但未发布 GitHub Release 的 `v0.8.0` 标签；Rust 客户端三个包与 TypeScript SDK，向后精确兼容含 `v0.7.8` 在内的 8 个历史协议指纹，新增 `producer_watermark_v1`、`lease_fencing_v1`、冷热归档存储 API 与迁移 `018`–`020`，迁移无 DOWN 禁止直接降级回 `0.7.x`），`@tiangz/native-language-core` 固定套件 tag `v0.18.0`，Cargo/npm 锁记录真实提交。正式获取使用远端套件 tag，发布准备期间的本地 URL 映射不得进入全局配置或提交锁文件。需要同时改两边时，把 `.cargo/config.toml.example` 复制为 `.cargo/config.toml`，它把依赖指向同级 `../TiangZ-DBProxy`；该文件不进仓库，启用后本地构建会把 `Cargo.lock` 改写成路径依赖，这种改动不要提交。DBProxy 改动合入并发 tag 后，再更新本仓库的 tag 与锁。`v0.3.10`质量门和`0.4.0`空间契约是历史里程碑；Rust AOI、NavMesh3D运行时和Cocos3D/UE/Unity/Godot演示均已落地，地图空间继续遵循[地图空间与3D坐标契约](docs/design/spatial-world.md)。模块宿主版本范围须逐个验证后迁移，不能自动放宽其他游戏声明。
