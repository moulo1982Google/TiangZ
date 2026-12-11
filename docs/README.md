# TiangZ 文档

## AI 协作与开发规则

- 根目录 [`AGENTS.md`](../AGENTS.md)：编码 AI 必须先读的高优先级规则。
- [AI 项目上下文](ai/project-context.md)：架构演进、关键决策、当前状态、性能事实和明确暂缓事项。
- [AI 业务开发手册](ai/business-development-manual.md)：业务需求的默认修改边界、实现配方、禁区和验证矩阵。
- [AI 技能开发约束入口](ai/skill-development-contract.md)：便携技能与跨仓库开发规则总表。
- [Codex、Claude 与 Cindy 技能交付](ai/assistant-packages.md)：三端 AI 技能包构建与分发说明。
- [AI 开发判断场景](ai/development-guardrails-scenarios.md)：典型架构与持久化判断案例。
- [外网七日测试：首次分析与后续对比基线](ai/external-7d-analysis-baseline-20260917.md)：外网七日测试基线与证据索引。
- [TiangZ v0.7.12 全仓异常深度审计核验意见](ai/external-v0.7.12-exception-audit-review-20261204.md)：异常边界外部审计核验。
- [TiangZ v0.7.12 异常边界修复代码审查](ai/v0.7.12-exception-fixes-code-review-20261204.md)：异常边界修复复审记录。
- [AI 开发规则、工程检查与领域复用设计](design/development-guardrails/README.md)：插件、检查工具与游戏复用总设计。
  - [实施计划](design/development-guardrails/implementation-plan.md)
  - [验收矩阵与反例](design/development-guardrails/validation-matrix.md)
  - [完整设计实施交付记录](design/development-guardrails/delivery-report.md)

## 学习手册与入门

0. [5分钟跑通 TiangZ](tutorials/00-quickstart.md)
1. [架构与快速启动](tutorials/01-architecture-and-quickstart.md)
2. [TypeScript 与第一个入口 Scene](tutorials/02-typescript-and-scene.md)
3. [protobuf、RPC 与客户端 Push](tutorials/03-protocol-rpc-and-push.md)
4. [Scene 通信、Mailbox、Actor 与 Component](tutorials/04-scene-mailbox-and-actor.md)
5. [登录、Gate、地图与 Cocos 链路](tutorials/05-game-chain-and-client.md)
6. [调试、测试与部署](tutorials/06-debug-test-and-deploy.md)
7. [客户端传输协议与 Cocos Native](tutorials/07-client-transport-and-native.md)
8. [Rust Entity 与 TS Handle 代码生成](tutorials/08-native-entity-codegen.md)
9. [NumericComponent、定时器与状态广播](tutorials/09-numeric-component-and-broadcast.md)
10. [Luban游戏配置](tutorials/10-game-config.md)
11. [地图实例与动态副本](tutorials/11-map-instance-and-dungeon.md)
12. [Rust业务模块](tutorials/12-rust-business-modules.md)
13. [NavMesh3D离线资源与Rust查询](tutorials/13-navmesh3d.md)
14. [Unreal Engine 5.4.4客户端](tutorials/14-unreal-engine-client.md)
15. [Godot 4.7.1客户端](tutorials/15-godot-client.md)
16. [怪物模块](tutorials/16-monster-module.md)
17. [用道具驱动 Action 与 Buff](tutorials/17-action-and-buff.md) / [Unity 2022.3 C#客户端](tutorials/17-unity-client.md)
18. [配置化技能](tutorials/18-configured-skill.md)
19. [DBProxy玩家快照持久化](tutorials/19-dbproxy-player-persistence.md)
20. [Starter MMORPG](tutorials/20-starter-mmorpg.md)
21. [外网500玩家七日故障演练](tutorials/21-external-chaos-drill.md)

- [从零读懂模块开发](tutorials/module-starter.md)
- [业务开发清单](guides/business-cookbook.md)
- [TypeScript 调试](typescript_debugging.md)

## 领域设计模式

- [TiangZ 领域设计模式总览](patterns/README.md)
- [所有权与对象形态](patterns/ownership-and-entity.md)
- [可见范围（Audience）](patterns/audience.md)
- [状态同步](patterns/state-replication.md)
- [生命周期与持久化](patterns/lifecycle-and-persistence.md)
- [Timer、Update 与 Action](patterns/timer-update-and-action.md)
- [TypeScript 与 Rust 数据位置](patterns/data-placement.md)
- [模块接入、合并与执行验证](patterns/development-validation.md)

## 开发参考与安全策略

- [配置与协议参考](reference/config-and-protocol.md)
- [传输协议与 I/O Backend](reference/transport-backend.md)
- [Core API 参考](reference/core-api.md)
- [公共 API 与版本稳定性](reference/api-stability.md)
- [RPC 与 Actor 正确性](reference/rpc-actor-correctness.md)
- [生命周期与玩家下线](reference/lifecycle.md)
- [常用命令参考](reference/commands.md)
- [代码注释约定](reference/coding-conventions.md)
- [可观测性与链路耗时（含 Prometheus 与 Grafana）](reference/observability.md)
- [故障注入测试](reference/fault-injection.md)
- [故障排查](reference/troubleshooting.md)
- [依赖与许可证策略](security/dependency-policy.md)

## 架构与长期专题设计

### 运行时、热更与模块化基础

- [运行时维护者指南](design/maintainer-guide.md)
- [TiangZ 能力归属与领域拆分](design/capability-ownership.md)
- [运行时基础能力：ID、时间、Timer、协程锁与Scene事件](design/runtime-foundations.md)
- [Veto Event与后台任务设计](design/veto-events-and-spawn.md)
- [Unit与ActorUnit边界](design/unit-actor-boundary.md)
- [Process 级 TypeScript 热更设计](design/typescript-hot-reload.md)
- [异步结果唤醒与回包补取](design/async-result-wake.md)
- [Rust 权威实体数据（含 V8ThreadToken）](design/native-entity-storage.md)
- [模块 Native 专用计算线程](design/native-workers.md)
- [崩溃诊断](design/crash-diagnostics.md)
- [Watcher 持续重启策略（0.7.2）](design/watcher-restart-policy.md)
- [开发锁残留清理](design/dev-lock-stale-cleanup.md)
- [外置游戏模块](design/external-game-modules.md)
- [外置模块宿主缺口与准入](design/external-module-host-admission.md)
- [模块化能力推进与验收](design/module-completion-plan.md)
- [模块开发体验：框架工具与插件分工](design/module-developer-experience.md)
- [示例拆分（2026-09-16）](design/example-extraction.md)
- [模块化主线整合（2026-09-15）](design/mainline-integration-20260915.md)
- [Phase 4 前框架成熟度审计](design/framework-readiness-audit.md)
- [主动暂停与 Hotfix/config 联合加载验收（2026-09-17）](design/hotfix-pause-acceptance-20260917.md)
- [热更故障补测与复跑（2026-09-17）](design/hotfix-fault-acceptance-20260917.md)

### 路由、迁移、持久化与多租户

- [Gate 断线重连与最终下线](design/gate-reconnect.md)
- [Location 与玩家 Actor 路由](design/location-routing.md)
- [Entity 地图迁移](design/entity-transfer.md)
- [通用持久化集成与领域边界](design/generic-persistence-integration.md)
- [记录事务与 Outbox 消费闭环](design/record-outbox-consumer.md)
- [持久身份与 DBProxy 号段](design/global-id-ranges.md)
- [租户、区服与合服边界（2026-09-16）](design/tenant-realm-foundation.md)
- [角色目录扩展（Character catalog extensions）](design/character-catalog-extensions.md)

### 空间世界与 MMORPG 领域参考设计

- [地图空间与3D坐标契约](design/spatial-world.md)
- [AOI完整设计与函数调用关系](design/aoi-architecture.md)
- [移动预测与快照插值](design/movement-prediction.md)
- [公共地图分线](design/public-map-channels.md)
- [私有动态地图准入](design/private-map-admission.md)
- [Spawn Selection 运行时](design/spawn-selection.md)
- [固定更新桶与自动平A设计](design/auto-attack-and-fixed-update.md)
- [战斗伤害与效果管线](design/combat-damage-pipeline.md)
- [Action与Buff设计](design/action-buff.md)
- [技能与施法系统设计](design/skill-system.md)
- [掉落、任务物品与尸体拾取](design/loot-and-task-items.md)
- [任务系统设计](design/quest-system.md)
- [金币与 NPC 商店](design/currency-and-npc-shop.md)
- [玩家交易设计](design/player-trade.md)
- [MMORPG 队伍目录](design/party-directory.md)

## Starter 与验收/诊断报告

- [Starter MMORPG 纵向切片验收矩阵](starter/acceptance-matrix.md)
- [OP-05 真实业务压测报告](starter/op05-real-business-load.md)
- [TiangZ v0.8 演进与 Wave R1-A 复审收口验收证据（2026-12-11）](testing/v0.8-evolution-verification-20261211.md)
- [TCP 原生任务隔离诊断（2026-09-30）](testing/tcp-task-diagnostics.md)
- [示例独立与依赖迁移验收（2026-09-16）](testing/example-extraction-20260916.md)
- [DBProxy 号段验收记录（2026-09-16）](testing/global-id-ranges-20260916.md)
- [Rust 模块脚手架验收（2026-09-16）](testing/rust-module-scaffold-20260916.md)
- [租户与合服基础验收（2026-09-16）](testing/tenant-realm-foundation-20260916.md)
- [换机续接入口（2026-09-07）](testing/handoff-2026-09-07.md)
- [DBProxy 尾延迟归因（2026-09-07）](testing/latency-attribution.md)
- [本机精确回归与低内存故障验证](testing/local-fault-validation.md)
- [2026-09-06 夜间故障验证](testing/night-validation-20260906.md)

## 路线图、变更与归档

- [路线图](roadmap.md)
- [历史开发日志（停更于 2026-09-28）](development-log.md)
- [发行说明归档（`docs/releases/`）](releases/README.md)
- [历史阶段与 v0.7 演进归档（`docs/history/`）](history/README.md)
- 根目录 [`CHANGELOG.md`](../CHANGELOG.md) / [`PERFORMANCE.md`](../PERFORMANCE.md)
