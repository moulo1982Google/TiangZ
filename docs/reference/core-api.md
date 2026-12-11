# Core API 参考

业务代码统一从`app/core/public.ts`导入本页API，不得依赖Core实现文件的深层路径。Stable、Experimental、Internal和Generated分级及变更流程见[公共API与版本稳定性](api-stability.md)。

## ProcessRuntime

- 一个 OS Process 创建一个实例。
- 按配置创建多个 EntryScene。
- 根据 Rust 事件元数据中的 `sceneIndex` 分发连接帧。
- 本地 Scene call/send 直接路由；远程调用交给 Host Op。
- 汇总全部 Scene outbound 和 metrics。
- 每次 Runtime Pump 依次推进 Time/Timer、Scene mailbox、固定 Game.Update，最后汇总同一 Pump 产生的 outbound。

## Singleton 与时间系统

- Core 单例通过强类型静态属性访问，例如 `TimeSystem.Instance`、`TimerSystem.Instance`、`Game.Instance`。
- `TimeSystem.FrameTime/DeltaTime`：V8 单调时钟及本次 Runtime Pump 间隔，适合耗时和游戏定时。
- `TimeSystem.ServerNow`：Unix 毫秒墙上时间，适合日期、活动开放时间和日志。
- `TimeSystem.ServerDeadlineAfter/RemainingServerTime/IsServerDeadlineReached`：处理需要持久化的Unix截止时间。
- `TimeSystem.FixedTime/FixedDeltaTime/FrameCount`：当前固定游戏帧时间、固定步长和累计帧数。

`Singleton/SingletonRegistry`是Core管理`TimeSystem/Game`等进程基础设施的内部机制，不向普通业务开放注册和销毁入口。业务状态应归属Scene、Actor或Component；未来若出现确实跨全部EntryScene共享的业务状态，再单独设计不暴露宿主销毁权的窄API。

## TimerSystem 与 IUpdate

- `TimerSystem.NewOnceTimer(delayMs, callback)`：创建一次性游戏定时器。
- `TimerSystem.NewRepeatedTimer(intervalMs, callback)`：创建重复游戏定时器；Process 卡顿时只触发一次并跳过过期周期，不突发补齐。
- `TimerSystem.Cancel(timerId, reason)`：先从活动 `timers` 表与最小堆物理摘除（`removeAt` 维护 `heapIndex` 一致性）并清空 `callback`/`onCancelled` 引用，再至多投递一次取消回调；长延迟定时器取消后不再滞留堆节点与闭包引用。`__update` 先弹出并冻结本轮到期集合，派发前按 `timers.get(id) === timer` 核对身份；`InFlightCount` 统计所有已触发但尚未完成的回调（含排队中的 Actor 回调与取消通知），销毁所有者不会提前清零；`OnDestroy` 仅清理活动表与堆引用，不触发 `onCancelled`。
- `TimerSystem.WaitAsync(delayMs)`：兼容的游戏时钟等待能力，**禁止游戏业务调用**（2026-09-17 硬约束）；仅供受控基础设施/测试使用，不是 Rust/Tokio IO 超时。业务延迟必须使用所有者 `NewOnceTimer/NewRepeatedTimer` 方法名回调，不能用 Promise 或 `.then` 包装绕过，见[时间调度规则](../patterns/timer-update-and-action.md)。
- `TimerSystem.ServerTime()`：返回当前Unix毫秒；框架不提供`TimerComponent`同类型别名。
- Component 实现同步 `Update(): void`、`LateUpdate(): void` 或 `FrameFlush(): void` 后，会在 `AddComponent` 成功时自动注册，在 `RemoveComponent`/销毁时自动注销。每个固定逻辑帧严格按 `Update -> LateUpdate -> FrameFlush` 执行，三个阶段都禁止返回 Promise。
- `Component.NewOnceTimer(delayMs, methodName, args, { onCancelled })` / `NewRepeatedTimer(...)`：参数原样传回；业务主动取消时以`(args, context)`调用取消方法。定时器随组件销毁静默清理，触发时按方法名解析当前Hotfix prototype。
- `Actor.NewOnceTimer(delayMs, methodName)` / `NewRepeatedTimer(intervalMs, methodName)`：触发后先进入Actor自己的mailbox并解析当前方法；ordered Actor忙碌时排队，Actor销毁时自动取消。

`IUpdate.Update()` 不允许返回 Promise。需要异步串行语义时使用消息或 Actor 定时器，让它进入 mailbox；不要在每帧 Update 内堆积未完成的异步任务。

## ID、协程锁、Scene事件与后台任务

- 每个Entity都有业务`Id`和本次生命周期`InstanceId`；只持久化需要长期存在的`Id`，永远不保存`InstanceId`。
- `GlobalIdSystem.Next()`生成可合服的63位`bigint`持久ID；JSON边界转十进制字符串，protobuf使用`uint64`。
- `scene.Locks.RunExclusive(domain, key, callback)`只在当前Scene/Process内按业务键串行；无竞争时同步进入回调，已占用时才异步等待。跨Process先路由到唯一所有者。
- `scene.Events.Publish(syncDescriptor, event)`同步发布当前Scene的事后通知；失败监听器会记录并继续。
- `scene.Events.Check(vetoDescriptor, event)`同步运行操作前否决链并返回第一个非放行错误码。
- `defineSyncEvent/defineVetoEvent`定义稳定事件描述；`@syncEventHandler/@vetoEventHandler`按稳定`id`注册Hotfix监听器。所有Event Handler都禁止异步。
- `scene.Tasks.Spawn(name, body)`启动调用方不等待的短任务，异常统一记录并纳入Hotfix排空；`Cancel(id)`只发送协作取消信号。0.7 候选保留每 Scope 256 项并限制每 Process 总计 4096 项，超限同步抛 `RpcError(SceneOverloaded)`。取消/Scene 销毁后仍占用至实际结束，准入同步失败撤回当次额度，见[任务容量契约](../history/v0.7/v0.7-scene-task-capacity.md)。这不约束任意业务 Promise 或全部 mailbox。

完整约束和示例见[运行时基础能力](../design/runtime-foundations.md)。

## StateReplicationSystem

- `Add(source)`：注册一个具名的编码状态来源；同名来源会被拒绝。
- `source.Peek()`：返回 `itemCount/frame/Ack`，Peek 不允许提前清除 Dirty。
- `FrameFlush()`：取得当前 Audience，把所有非空 Delta 交给 `BroadcastHub` 的 latest single-flight 通道。
- 只有发送成功才调用 `Ack()`；发送失败保留 Dirty，下一帧重新 Peek。
- Snapshot 和 Event 不注册为状态来源：Snapshot 直接定向发送完整值，Event 使用 `BroadcastHub` 的 event 描述符可靠排队。

## EntryScene

- `self: SceneConfig`：当前入口 Scene 地址。
- `scenes: SceneMessageHelper`：Scene 发现与 call/send。
- `SpawnChildScene/DespawnChildScene`：只管理当前EntryScene命名空间下的动态子Scene；销毁前仍由业务完成AOI、玩家和Unit清理。
- `RunLocalActorMailbox(actor, body)`：让已经解析出的本地ActorUnit操作进入其真实mailbox，实例被替换时明确失败；不能代替Location或跨进程路由。
- `mailbox`：`ordered` 或 `unordered`，默认 ordered。
- `sendClient(connectionId, descriptor, message)`：向客户端连接推送消息。
- `onClientReceive(connectionId)`：客户端帧进入Scene mailbox时的轻量连接活动钩子；禁止I/O和业务分发。
- `onClientSendQueued(connectionIds)`：出站帧进入宿主队列时的观测钩子；不代表写入成功，也不能用于存活续期。
- `consumeClientControlFrame(connectionId, frame)`：在协议Handler和Session mailbox之前同步消费连接控制帧；只允许心跳等O(1)连接状态更新，返回`true`会跳过Registry，禁止承载业务消息或异步逻辑。
- `EntrySceneOptions.runtimeCapabilities`：仅在构造期声明本节点只读能力（默认 `["resourceLeaseFenceV1"]`），运行期通过 `getRuntimeCapabilities()`/`hasRuntimeCapability(cap)` 只读查询，不提供运行期可变修改入口。
- `installGateLeaseFloor` / `advanceResourceAuthorityEra` / `verifyResourceLease` / `requireResourceLease` / `sendClientFrameWithLease`：跨机资源租约下界安装、异步恢复后二次核验与 Gate 出站过滤入口（详见[RPC与Actor正确性](rpc-actor-correctness.md#跨机资源租约栅栏gate-就绪屏障与只读能力声明)）。
- EntryScene 也继承 `Entity`，可使用 `AddComponent/GetComponent/RemoveComponent` 组织业务能力。

## 装饰器

- `@entryScene(name?)`：注册 EntryScene；省略时去掉类名末尾 `Scene`。
- `@rpc(descriptor)`：绑定 RPC Handler。
- `@message(descriptor)`：绑定单向 Message Handler。
- `@rpcHandler(SceneType, descriptor)`：把独立 Handler class 绑定到指定 EntryScene 的 RPC。
- `@messageHandler(SceneType, descriptor)`：把独立 Handler class 绑定到指定 EntryScene 的单向消息。
- `@sessionRpcHandler(SceneType, descriptor)` / `@sessionMessageHandler(...)`：绑定客户端连接消息，Handler 直接取得 Session。
- `@unitRpcHandler(ActorUnitType, descriptor)` / `@unitMessageHandler(...)`：绑定可路由ActorUnit消息，Handler直接取得目标ActorUnit；普通Unit不能注册。
- `@httpHandler(SceneType, method, path)`：把独立 Handler class 绑定到指定 EntryScene 的 HTTP 路由（方法 + 路径精确匹配），需要 Scene 配置 `http` 端口；配合 `jsonResponse`、`HttpError` 使用，见[配置参考](config-and-protocol.md#scene-http-入口)。
- `@scene/@actor/@component`：注册Scene、Actor与Component元数据。Session基类声明unordered，PlayerUnit等权威Actor显式声明ordered；Actor子类继承最近的基类mailbox声明。
- `@systemFor(ModelType)`：声明必需的Hotfix业务System；公开方法由codegen合并到Model类型，受保护的`Awake/OnDestroy`参与生命周期。System不能声明字段、构造或静态成员。
- `@hotfixFor(ModelType)`：兼容旧版可选方法补丁；新业务默认使用`@systemFor`，因为它会校验每个generation都提供完整System。

`@rpc/@message`方法装饰器继续兼容小型Scene。业务增长后优先使用独立Handler class；Scene、Session、ActorUnit三类Handler分别表达目标身份。相同目标类型、相同msgcode重复绑定会在启动前抛错。

## SceneMessageHelper

- `one(type)`：返回唯一实例，否则抛 `SceneNotFound/AmbiguousScene`。
- `optionalOne(type)`：允许不存在，但不允许多个。
- `many(type)`：返回全部实例。
- `byName(name)`：按实例名查找。
- `call/callOne/callOptionalOne`：RPC。
- `send/sendOne`：单向消息。
- `callActor/sendActor`：已知目标 EntryScene 与 InstanceId 时直接发送 Actor 消息。

`ProcessHost`、`Singleton/SingletonRegistry`与`InstanceIdSystem`属于Core Internal，不再从稳定入口导出。内部Scene通讯使用`SceneMessageHelper`和生成descriptor；Session/ActorUnit消息由类型化Handler自动进入目标mailbox。普通Unit由所属Component直接调用，不存在消息旁路。Runtime不再提供`@handler("字符串")`、`ProcessHost.call/send`。

## Unit 与 UnitComponent

- `Unit`是统一地图实体基类，默认没有Mailbox和Actor路由；怪物、NPC和批量更新对象直接继承它。
- `ActorUnit extends Unit`显式增加Mailbox能力；PlayerUnit继承ActorUnit并声明`@actor({ mailbox: "ordered" })`。
- `Unit.Id/UnitId`是业务ID；所有Unit都有生命周期`InstanceId`，但只有ActorUnit的InstanceId可以作为Actor地址。
- `Unit.Parent` 指向所在地图的 `UnitComponent`。
- `Unit.DomainScene()` 直接取得所在动态 MapScene。
- `UnitComponent.Create/Get/Remove/GetAll` 按 UnitId 管理地图全部 Unit。
- Unit销毁必须经过UnitComponent：普通Unit同步移除所有权和Root，ActorUnit还会同步移除Actor路由与Mailbox。
- `MailBoxComponent` 挂在每个 Actor 上，当前支持 ordered/unordered。

## Entity 与 Component

- `EntryScene`、动态 `Scene` 和 `Actor` 都继承 `Entity`，可以持有多个不同类型的 Component。
- `AddComponent(Type, ...awakeArgs)`：创建组件并同步调用 `Awake`；参数由 Component 的元组泛型约束，同类型只允许一个实例。
- `GetComponent(Type)`：获取必需组件，不存在时抛错。
- `TryGetComponent(Type)/HasComponent(Type)`：查询可选组件。
- `RemoveComponent(Type)`：移除组件并执行其 `OnDestroy()`。
- `despawnActor` 会销毁 Actor 的全部组件；业务层不直接调用内部 `__dispose()`。
- 所有业务组件统一继承 `Component`。挂载目标由 `entryScene.AddComponent(...)`、`mapScene.AddComponent(...)` 或 `unit.AddComponent(...)` 决定。
- Component 通过 `GetParent<T>()` 取得直接宿主，通过 `DomainScene<T>()` 取得所属动态 Scene；不提供按宿主拆分的 Component Context。
- EntryScene 的协议 Handler 绑定在 Scene 类型上，再通过 `scene.GetComponent(...)` 协调一个或多个组件；组件本身不承担网络路由注册。
- Component `Awake` 只做同步初始化；异步加载由业务 Factory 编排。
- Component 实现 `Update(): void` 即自动参加固定游戏帧，不需要手工维护 Update 列表。
- Component 自有定时器在组件销毁时自动取消；挂在 Actor 上的组件定时器还会遵循 Actor mailbox。

## Entity迁移事务

- `CommitPreparedTransfer(options)`：同步执行Capture、Prepare和Commit；Commit完成前失败时调用Rollback销毁不可见候选。该函数不销毁源Entity，源端清理由业务在提交点之后执行。
- `TransferStagingRegistry`：为跨进程Prepare/Commit/Abort保存有界、可重试的目标端状态；重复Commit不重复发布，迟到Abort不能撤销已提交对象。
- `SweepExpired`：回滚超时Prepare并清理完成态幂等记录；宿主停止时还必须调用`Dispose`清理未提交候选。

普通Component开发不直接使用这两个API。它们只供MapHost、动态副本协调器等真正拥有Entity迁移事务的稳定Model组件使用；迁移组件仍通过`@transferable + ITransfer`声明自己的值状态。

## ChildEntity

- `ChildEntity`表示由Component唯一拥有、没有mailbox的本地实体，适用于Item、Buff和具有独立生命周期的Quest/Achievement实例。
- `Component.AddChild(Type, id, ...awakeArgs)`创建子Entity，同步调用Awake，并在成功前完成Parent、DomainScene、InstanceId和EntityRoot注册；Awake失败会完整回滚。
- `GetChild/TryGetChild`按业务Id执行O(1)查询；`GetChildren(Type)`返回稳定数组快照；`RemoveChild`同步移除所有权与Root并级联销毁。
- ChildEntity不能接收网络消息，不进入Actor路由。它的Timer挂在Actor所有权链下时复用该Actor mailbox，并在自身或父Component销毁时自动取消。
- 高频集合不能每帧调用`GetChildren`或扫描`EntityRoot`。所属Component应维护dirty集合、到期堆或Rust紧凑索引，再生成Snapshot/Delta/Event。

精确泛型签名以`app/core/public.ts`及其引用的类型定义为准。新增公共API时显式更新API锁，并同步更新本文档、教程和两份AI交接文档。
