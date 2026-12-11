# RPC与Actor正确性

本文记录Phase 3.10.2冻结的调用、错误和生命周期语义。业务开发者通常只需要使用生成descriptor、`SceneMessageHelper`以及Session/ActorUnit Handler；普通Unit不拥有mailbox，不得手工管理`rpcId`或绕过路由。

## RPC不变量

| 场景 | 保证 |
| --- | --- |
| 本地Scene调用 | 与远程调用使用同一protobuf帧和Response校验，仍进入目标mailbox |
| 远程Scene调用 | 一条持久TCP连接按payload中的`rpcId`多路复用，不发生队头阻塞 |
| `rpcId`分配 | `1..uint32::MAX`循环分配，尚未完成的id不会被复用 |
| 显式timeout | 远程调用由Rust transport计时；本地调用传入`timeoutMs`时由Host timer计时 |
| 迟到或重复Response | 已无等待者的Response被忽略并计入`late_responses`，不能完成另一个调用 |
| 连接断开 | 该连接上的全部pending RPC立即失败，`pending_calls`归零 |
| Process停机 | TS bridge拒绝全部pending Host操作并清空尚未提交队列；后续completion按迟到事件忽略 |
| Response校验 | response msgcode、payload `rpcId`和`error`依次校验，任一不匹配都不能作为成功返回 |

默认本地调用不额外创建timer，避免为每次进程内调用增加Host op。只有业务显式传入`{ timeoutMs }`时才启用本地deadline。远程调用继续使用默认5000ms timeout。

`send`不是简化版RPC。它不创建Response等待者：本地成功表示消息已被目标mailbox接受，远程成功表示已进入传输发送路径；后续Handler异常只写结构化日志和指标。

## Actor不变量

- `ordered` Actor在Handler跨越`await`期间保持mailbox所有权，后续消息排队，不允许同mailbox同步`call`自己。
- `unordered` Actor允许并行处理和自调用；一个Handler失败只拒绝对应调用，不阻塞其他消息。
- Actor路由同时校验`sceneId`、业务`actorId`和`instanceId`。相同业务id重建后，旧引用永久失效。
- Actor销毁会取消其定时器、拒绝队列中的call，并使正在`await`的旧实例不能再向调用者返回成功。
- JavaScript Promise本身无法强制终止。Actor销毁后，已进入Handler的异步函数可能继续运行到下一个检查点，因此业务异步代码不得在`await`后无条件操作外部资源；需要时检查`IsDisposed`或重新验证权威句柄。

## 错误语义

- RPC找不到Handler、解码失败或框架异常：记录系统错误，并用原`rpcId`返回对应Response，系统错误码小于10000（完整枚举见[配置与协议参考](config-and-protocol.md#系统错误码systemerrcode)）。
- 跨机资源租约校验失败返回 `SystemErrCode.ResourceLeaseFenceRejected (1018)`；节点或 Gate 缺少 `resourceLeaseFenceV1` 能力时返回 `SystemErrCode.CapabilityUnsupported (1019)`，不得静默降级。
- RPC业务拒绝：返回业务错误码，业务错误码从10000开始。
- 单向Message失败：记录日志和指标，返回值始终为空，不生成通用`ErrorResponse`。
- ActorLocation RPC路由失败：Gate使用请求descriptor生成错误Response；ActorLocation Message路由失败只记录错误。

## 跨机资源租约栅栏、Gate 就绪屏障与只读能力声明

- **`ResourceEpochFenceTable` 容量与清理边界**：每个 `EntryScene`、Gate 或目录组件各自拥有独立实例（禁止全局可变单例）。因下界单调性是防脑裂的正确性前提，不能按 TTL 盲目淘汰，内存增长上界等于该 Scene 生命期内曾受租约保护的不同 `(tenantId, resourceType, resourceId)` 资源总数（外加 `tenantEraFloors` 中的不同 `tenantId` 数）。
  - 备份恢复触发 `AdvanceAuthorityEra(tenantId, newAuthorityEra)` 时，推进租户级 `authorityEra` 下界并同步删除 `floors` 中已被完全支配的旧代记录（`floor.authorityEra < newAuthorityEra`），返回清理数量且不改变任何判定结果。
  - 资源生命周期彻底结束且确认不会再有同代竞争者时，可显式调用 `ForgetFloor(key)` 删除该资源的单条 `floors` 记录；该操作绝不削弱或回退 `tenantEraFloors`。
- **Gate 就绪屏障（`installGateLeaseFloor` `ready: true` 语义）**：
  - `installGateLeaseFloor(credential)` 原子安装新 `(authorityEra, epoch)` 下界，并立即清空 TS 侧 `#outboundReliable` 与 `#outboundLatest` 中该资源的旧代可覆盖下行（`purgeStaleOutboundForResource`），随后返回 `GateLeaseFloorReadyReceipt { ..., drainedStaleOutboundCount, ready: true }`；排空写出前 `drainOutbound()` 再次执行 `filterOutboundByLeaseFence` 复核。
  - **边界说明**：`ready: true` 表示 TS 侧 Scene 出站队列已完成清洗并立即可用，后续旧代可覆盖下行不会再离开 Scene；但调用前已经移交给 Rust `ConnectionWriter` / `OutboundSpills` 的批次不会被撤回，底层写队列中最多可能残留一批已交接的旧代帧，由客户端按地图/资源代次去重或丢弃兜底。
  - **已提交业务事实（`committedFactEventId`）**：通过 `sendClientFrameWithLease` / `sendClientFrameManyWithLease` 携带 `GateEgressLeaseTag.committedFactEventId` 的已提交持久事实在同 `authorityEra` 接管期间不被覆盖拦截（仍拒绝 `stale_authority_era` 与 `invalid_credential`），并由上限 `16384`（`EntryScene.MAX_DELIVERED_COMMITTED_FACT_IDS`）的 FIFO 去重集合保证有界去重投递。
- **构造期只读能力声明（`EntrySceneOptions.runtimeCapabilities`）**：`EntryScene` 构造时通过只读 `EntrySceneOptions.runtimeCapabilities` 固定本节点能力集（缺省为 `["resourceLeaseFenceV1"]`），运行期不可修改（仅暴露只读 `getRuntimeCapabilities()` 与 `hasRuntimeCapability(capability)`），避免业务模块在运行中关闭租约栅栏能力。

## 验证

```powershell
npm run test:actor
npm run test:protocol
npm run test:rpc-actor-correctness
cargo test --bin TiangZ transport::tests
```

`npm run verify:quick`已包含RPC/Actor专项测试和全部Rust transport单元测试。完整`npm run verify`继续覆盖真实Runtime、拆分进程mailbox一致性、背压和Watcher停机。
