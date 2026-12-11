# TiangZ 历史阶段与迭代归档

本目录保存已结束阶段的设计草稿、验收记录与阶段计划，仅作历史溯源参考；其中关于“一 Service 一 V8”或早期版本的描述不代表当前架构。现行架构、规范与命令以 [docs/README.md](../README.md)、[CHANGELOG.md](../../CHANGELOG.md) 与 [AGENTS.md](../../AGENTS.md) 为准。

## AI 编年上下文与业务开发日志（截至 2026-12-11）

以下两份归档完整保留了原 `docs/ai/project-context.md` 与 `docs/ai/business-development-manual.md` 的编年演进原文（仅顶部增加 1 行归档头并修正同级相对链接，正文零删减）；日常协作请优先阅读精简后的现行文档 [AI 项目上下文](../ai/project-context.md) 与 [AI 业务开发手册](../ai/business-development-manual.md)。

- [AI 项目上下文完整编年归档](ai-context-log.md)
- [AI 业务开发手册完整编年归档](ai-business-manual-log.md)

## 早期阶段计划与验收（Phase 1 / Phase 2）

- [Phase 1.9 验收说明](phase1_9_acceptance.md)
- [Phase 1.10 验收说明](phase1_10_acceptance.md)
- [Phase 2 细化计划](phase2_plan.md)
- [Phase 2.8 工程化收口计划](phase2_8_plan.md)
- [TypeScript Client SDK 计划](client_sdk_plan.md)
- [Rust Allocator 对比测试](allocator_benchmark.md)
- [AI 助手学习笔记 —— 从 TiangZ 项目中学到的架构与工程经验](ai-learnings.md)

## v0.7 演进批次与长稳专题记录（`v0.7/`，共 49 份）

- [TiangZ 0.7 设计稿：可靠性、通用边界与可维护性](v0.7/v0.7-design.md)
- [0.7 夜间实施进度](v0.7/v0.7-progress.md)
- [0.7 本地候选冻结](v0.7/v0.7-release-candidate.md)
- [0.6.5 与 0.7 的源码对齐](v0.7/v0.7-merge-0.6.5.md)
- [0.7 首批实现与验收记录](v0.7/v0.7-batch1-acceptance.md)
- [0.7 第二批契约与夜间实施记录](v0.7/v0.7-batch2-contracts.md)
- [2000 人单服连续 30 天：前置条件与验收设计](v0.7/v0.7-30-day-soak-prerequisites.md)
- [0.7 Actor mailbox 准入容量](v0.7/v0.7-actor-mailbox-capacity.md)
- [0.7 连接编号在分配入口遵守协议宽度](v0.7/v0.7-connection-id-admission.md)
- [0.7 EntryScene 连接记账的克制拆分](v0.7/v0.7-connection-state-split.md)
- [0.7 控制入站共享名额](v0.7/v0.7-control-ingress.md)
- [0.7 当前 DBProxy Rust SDK 联合验收](v0.7/v0.7-dbproxy-sdk-candidate-integration.md)
- [0.7 原生期限句柄的长期使用](v0.7/v0.7-deadline-handles.md)
- [0.7 Model / Hotfix / Stable 依赖方向](v0.7/v0.7-dependency-rules.md)
- [0.7 EntryScene 纯拆分记录](v0.7/v0.7-entry-scene-split.md)
- [0.7 Host backing store 所有权与观测](v0.7/v0.7-host-backing-store.md)
- [0.7 调用期限资源所有权](v0.7/v0.7-host-deadlines.md)
- [0.7 Host 入站打包批次](v0.7/v0.7-host-event-batches.md)
- [0.7 Host 事件驻留预算](v0.7/v0.7-host-event-budget.md)
- [0.7 远程 Host 操作的共享准入](v0.7/v0.7-host-operation-admission.md)
- [0.7 Hotfix 行为类检查收敛](v0.7/v0.7-hotfix-contracts.md)
- [0.7 已解码入站帧预算](v0.7/v0.7-ingress-buffers.md)
- [0.7 持续负载与故障注入联合长稳](v0.7/v0.7-joint-soak.md)
- [0.7 KCP 可靠缓存预算](v0.7/v0.7-kcp-buffers.md)
- [0.7 连接断开后的迟到响应](v0.7/v0.7-late-responses.md)
- [0.7 Linux 完整游戏矩阵](v0.7/v0.7-linux-game-validation.md)
- [0.7 Linux 原生运行验收](v0.7/v0.7-linux-native-validation.md)
- [0.7 本地 Scene 调用准入](v0.7/v0.7-local-scene-capacity.md)
- [0.7 长稳期间的整机内存观察](v0.7/v0.7-machine-memory-observation.md)
- [0.7 TS mailbox 引用与销毁生命周期](v0.7/v0.7-mailbox-lifetime.md)
- [G2 地图部署迁移契约](v0.7/v0.7-map-deployment.md)
- [0.7 验证矩阵期限与子进程所有权](v0.7/v0.7-matrix-lifecycle.md)
- [外置模块实时检查接线](v0.7/v0.7-module-live-checks.md)
- [0.7 Native Core 候选联合验收](v0.7/v0.7-native-candidate-integration.md)
- [0.7 Native Scene 批次的共享元数据额度](v0.7/v0.7-native-scene-batches.md)
- [0.7 可观测性纯拆分](v0.7/v0.7-observability-split.md)
- [0.7 插件兼容候选记录](v0.7/v0.7-plugin-compatibility.md)
- [0.7 共享 Program 契约检查](v0.7/v0.7-program-contracts.md)
- [0.7 排队写确认档位与插件说明](v0.7/v0.7-queued-ack-contract.md)
- [0.7 远程 Host 操作的排队期限](v0.7/v0.7-remote-operation-deadlines.md)
- [G3 最小房间消费方](v0.7/v0.7-room-consumer.md)
- [0.7 Scene Spawn 准入失败的原子性](v0.7/v0.7-scene-task-admission.md)
- [0.7 Spawn 的进程总量准入](v0.7/v0.7-scene-task-capacity.md)
- [0.7 动态 Scene 后台任务销毁契约](v0.7/v0.7-scene-task-disposal.md)
- [0.7 停机期限的独立资源](v0.7/v0.7-shutdown-deadline.md)
- [长稳控制进程内存与完整报告](v0.7/v0.7-soak-control-memory.md)
- [0.7 联合长稳中断取证与完整 24 小时复跑](v0.7/v0.7-soak-interruption-recovery.md)
- [0.7 TS mailbox 所有权盘点](v0.7/v0.7-ts-mailbox-audit.md)
- [0.7 V8 构造上下文](v0.7/v0.7-v8-runtime-context.md)
