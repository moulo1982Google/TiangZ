> 本轮发布：`v0.8.1`（2026-12-12，替代已推送但未发布 GitHub Release 的 `v0.8.0` 标签）：在 `v0.8.0` 完整落地 v0.8 五大架构演进（Timer 物理堆摘除与在途排空、Native Worker v2 二进制 ABI / 三态撤单 / 两级 RAII 预算 / `V8ThreadToken<'op>`、Gate 端点级 `externalWireCodec` 4 种编解码器与 `outer/tcp` 增量分帧器、跨机资源租约栅栏 `ResourceLease (29995)` / Gate 下行就绪屏障 / 构造期只读 `EntrySceneOptions.runtimeCapabilities`、三步文档重组与 `verify:doc-links` 门禁）并锁定 `TiangZ-DBProxy v0.8.1`（`a4221f8`）与 `@tiangz/native-language-core v0.18.0`（`0ebf292`）的基础上，修复两项 CI 阻断问题（清除 `docs/README.md` 中 `.git/info/exclude` 本地链接并加固 `verify:doc-links` 拦截 gitignored 目标；将依赖真实调试宿主的 `external_wire_codec_client_roundtrip` 迁至 `tests/runtime/external_wire_codec_client_roundtrip.spec.ts` 并接入 `npm run verify`，使纯 Node `test:unit` 与 `coverage` 工作流不再依赖 Rust 二进制）。Stable Core API（`app/core/public-api.lock.json`）保持 **236 个导出**（签名 `20a21ac5b59a`）；升级后须重建宿主二进制、重新生成启动包并重启 Process。见 [RELEASE-v0.8.1.md](docs/releases/RELEASE-v0.8.1.md)。

# TiangZ
[![verify](https://github.com/moulo1982Google/TiangZ/actions/workflows/verify.yml/badge.svg?branch=main)](https://github.com/moulo1982Google/TiangZ/actions/workflows/verify.yml)
[![security](https://github.com/moulo1982Google/TiangZ/actions/workflows/security.yml/badge.svg?branch=main)](https://github.com/moulo1982Google/TiangZ/actions/workflows/security.yml)
[![starter](https://github.com/moulo1982Google/TiangZ/actions/workflows/starter.yml/badge.svg?branch=main)](https://github.com/moulo1982Google/TiangZ/actions/workflows/starter.yml)
[![codecov](https://codecov.io/gh/moulo1982Google/TiangZ/branch/main/graph/badge.svg)](https://codecov.io/gh/moulo1982Google/TiangZ)
[![tag](https://img.shields.io/github/v/tag/moulo1982Google/TiangZ?label=tag&sort=semver)](https://github.com/moulo1982Google/TiangZ/tags)
[![license](https://img.shields.io/github/license/moulo1982Google/TiangZ?label=license)](LICENSE)

TiangZ 是 Rust Runtime + TypeScript 的模块化游戏服务端框架。当前版本为 `0.8.1`（2026-12-12 正式版，替代未发布 GitHub Release 的 `v0.8.0` 标签）；上一正式版 `v0.7.15` 于 2026-12-08 发布。

MMORPG 不再是内置宿主：服务端模块、协议、配置、Native 游戏数据与六个客户端都在同级 TiangZ-Examples。TiangZ-ModuleGame 和 TiangZ-WoW335 显式依赖该 MMORPG 模块；SLG 不需要安装它。

Hotfix 与 Luban 配置现在作为一个完整候选发布，在每个 Process 的现有帧间安全点原子切换，失败保留旧的整套版本。候选独立预检后主动暂停新业务入口，默认3秒窗口内排空，超时放弃候选并恢复服务，不修改RPC超时。首次升级此加载机制需要完整构建并重启；后续使用 `build:hotfix`（`build:game-config` 为同义入口）生成联合候选。操作、回滚和限制见[热更设计](docs/design/typescript-hot-reload.md)，复测步骤和实际结果见[主动暂停验收记录](docs/design/hotfix-pause-acceptance-20260917.md)。

## 新手从这里开始

```powershell
npm install
npm run project:create -- --path ../MyGame --id org.example.game
```

随后打开 MyGame，按生成的 README 运行 doctor、build 和 smoke。工程自带计数器 RPC 示例，不需要 MMORPG、数据库或客户端编辑器。

VS Code Developer Tools 提供创建、检查和导航入口；不安装插件也能使用相同的宿主命令。详见[模块入门工程](docs/tutorials/module-starter.md)。

### AI 插件（Antigravity）

如果使用 Antigravity，可直接安装官方 AI 插件：

```powershell
agy plugin install https://github.com/moulo1982Google/TiangZ-AI-Plugins/tree/main/tiangz-game-backend-antigravity
```

安装后，当你想新建后端游戏时，AI 会先确认保存路径与模块模式并自动拉取最新稳定版 `TiangZ`、初始化工程和跑通 `smoke`，同时随包提供只读设计顾问 MCP 与开发规范技能。[TiangZ-AI-Plugins](https://github.com/moulo1982Google/TiangZ-AI-Plugins) 仓库还同时维护 Codex、Claude Code 与 Cindy 插件包。

## 看代码

| 目录 | 内容 |
| --- | --- |
| app/core | Entity、Scene、Actor、Component、mailbox、协议路由、模块装载等框架 |
| app/model/domains | 可复用的稳定领域契约，不装配游戏规则 |
| app/model/public.ts | 宿主 Model 的稳定入口；不导出 MMORPG 类型 |
| src | Rust 网络、Process、V8、Inspector、持久化传输与通用导航能力 |
| modules | 外置模块安装位置；引擎默认不安装游戏模块 |
| tools | 模块脚手架、生成、构建、检查与宿主维护 |
| client_sdk | 通用客户端 SDK 与空宿主协议产物；不包含 Demo 业务 |
| tests | 框架测试 |
| configs | 部署目录约定说明；具体实例配置归游戏工程 |
| app/generated、src/generated | 生成物，不手改 |

一个 OS Process 只有一个 V8 和一条 TS 业务线程；它可以承载多个 Scene。玩家等 Actor 通过 InstanceId 定位并进入 mailbox，不通过遍历地图寻找。Model 定义稳定类型和状态，Hotfix 实现行为；Model、协议和 Native 变化需要重建并重启。

模块可通过 `native.workers` 声明专用 Rust 计算线程，提供有界字符串（v1）与二进制帧（v2，含三态撤单与两级 RAII 预算）输入/输出和 Promise facade。它是 Process 级资源，多个 Scene 共用容量与不可逆 drain；热更和停机会等待已准入计算及 V8 结果交付。使用边界见 [Native worker](docs/design/native-workers.md)，0.6.5 与 0.7 的整合记录见 [源码对齐](docs/history/v0.7/v0.7-merge-0.6.5.md)。

## 使用 MMORPG 示例

在同级 TiangZ-Examples 执行：

```powershell
npm install
npm run server:build
npm run server:native-build
npm run test:runtime
```

最后一条会启动隔离的临时进程，验证真实注册、登录、进图和退出链路，不连接现有数据库。日常启动使用 server:start；客户端 SDK 通过 codegen:sdk、sdk:sync 显式生成和分发。

示例入口见[TiangZ-Examples](https://github.com/moulo1982Google/TiangZ-Examples/blob/8610c231517f322dad818961c79348ffdd672f16/README.md)，拆分边界与迁移说明见[示例拆分](docs/design/example-extraction.md)。旧内置宿主的性能/故障脚本作为历史资料迁出，不再列为引擎 npm 入口；不能将历史性能结果当作本次拆分后的容量验收。

## 模块开发规则

- 使用 tiangz.module.json 声明 Model、Hotfix、公开 API、协议、配置、Native 和直接依赖。
- Core 能力从 #tiangz/core，宿主契约从 #tiangz/model，模块自身从 #tiangz/module，依赖模块从 #tiangz/modules/<id> 导入。
- 默认且唯一受支持的宿主模式为 modules；旧 --host-profile demo 会明确报错，不静默回退。
- 不把游戏规则放进 Core，不跨仓深层导入，不手改生成代码和协议锁。
- 同步进程初始化与采样通过模块 processServices 接入；资源根通过可选 Native configureProjectRoot 接入。
- MMORPG 领域 System 的方法声明由 codegen:module-systems 生成在模块内；通用领域契约不会要求空宿主安装 MMORPG System。

完整说明见[外置模块](docs/design/external-game-modules.md)、[能力归属](docs/design/capability-ownership.md)和[API 稳定性](docs/reference/api-stability.md)。

## 验证

```powershell
npm run verify:quick
npm run test:game-project
npm run test:game-project-dev
```

框架检查不再运行 Demo 部署、游戏性能和数据库故障脚本。联合覆盖率仍保持原门槛，由 npm run test:unit:coverage 调用同级 Examples 的游戏场景；仅框架单测使用 test:unit。

发布前另执行 verify:release，严格检查版本和生成锁。大规模压测、长稳、真实数据库故障与客户端编辑器构建不属于普通快速检查。

## 相关资料

- [开发命令](docs/reference/commands.md)
- [AI 项目上下文](docs/ai/project-context.md)
- [业务开发手册](docs/ai/business-development-manual.md)
- [版本记录](CHANGELOG.md)
- [历史性能基线](PERFORMANCE.md)
- [TiangZ-DBProxy](https://github.com/moulo1982Google/TiangZ-DBProxy/blob/v0.8.1/README.md)：独立通用持久化服务，不识别游戏规则

架构借鉴 ET 的 Scene/Actor/Entity/Component 模型与 Skynet 的消息隔离思想。采用 Apache-2.0 许可。
