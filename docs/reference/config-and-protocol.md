# 配置与协议参考

本页的`RuntimeConfig`描述机器、Process、Scene、端口和运行参数。策划维护的道具、地图、玩家基础数值位于`game_config/`，由Luban生成，不能写进Runtime JSON。完整流程见[游戏配置教程](../tutorials/10-game-config.md)。

## RuntimeConfig

| 字段 | 类型 | 含义 |
|---|---|---|
| `process` | `ProcessConfig` | 当前 OS 进程/V8 |
| `scenes` | `SceneConfig[]` | 当前进程实际启动的入口 Scene，至少一个 |
| `knownScenes` | `SceneConfig[]` | 路由目录；省略或为空时默认等于 `scenes` |
| `knownSceneFiles` | `string[]` | 相对当前配置文件的共享稳定路由目录；Rust启动时合并并校验冲突 |

Runtime配置使用严格字段校验。根对象、`process`和各嵌套配置出现未知字段时会拒绝启动，因此`hotfixReloadTimoutMs`一类拼写错误不会静默退回默认值。TS业务看到的`ProcessConfig`只是宿主投影；完整JSON契约以本页、配置Schema和`src/config.rs`为准。

## ProcessConfig

`process.persistence.eventStream` 可选配置 Redis 消费组：`redisUrlEnv`、`stream`、`group`、`consumer`、`claimIdleMs` 均必填。前四项限 1–128 个 ASCII 字母、数字或 `_ : . -`，回收时间为 1000–600000 ms。配置不投影给 TS，凭据只从 Rust 环境变量读取；未配置时消费接口不可用。该接口每次最多交付 16 条，I/O 超时 3 秒，需要业务事务成功后显式 ACK。详见[持久事件消费](../design/record-outbox-consumer.md)。

| 字段 | 类型 | 含义 |
|---|---|---|
| `name` | string | Process 唯一名称，也作为 ProcessHost ID |
| `environment` | string? | 部署环境：`development`、`test`、`staging`、`production`，缺省 `development`，其他取值拒绝启动。宿主投影给 TS 的 `ProcessRuntimeInfo.Instance.Environment`，并在健康端口 `/runtime-identity` 返回；框架不解释它，按环境切换的行为由业务决定。生产配置应显式填写，部署工具应核对它与部署规格一致（0.6.2） |
| `identity` | object? | 全局持久ID来源身份；包含`originServerId`和`workerId` |
| `logging` | object? | 日志级别、格式和输出目标；默认 INFO 文本控制台 |
| `network` | object? | 操作系统 I/O Backend；默认 `epoll`，Linux 可实验性选择 `io-uring` |
| `game` | object? | 固定 Game.Update 与掉帧补偿策略，默认 20Hz |
| `scheduling` | object? | Process 事件批处理与空闲 Tick 策略，默认 `adaptive` |
| `lifecycle` | object? | 进程优雅停机配置；默认最多等待 10000ms |
| `persistence` | object? | Process持久化连接；当前可选配置独立DBProxy |
| `dataPacks` | object? | 宿主启动期运行时数据包发现与大小限制；路径不投影给TS业务 |
| `observability` | object? | 延迟采样、健康检查、分布式追踪和Native Store诊断配置 |
| `debug` | object? | 该 V8 的 Inspector 配置 |
| `diagnostics` | object? | 宿主专用诊断；目前只有 `crash`（崩溃报告、最近日志、V8 OOM、MiniDump/core、Watcher 退出记录），默认关闭；不投影给 TS 业务（未发布） |

`debug` 支持 `inspectorIp`、`inspectorPort`、`breakOnStart`、`allowRemote`。

`diagnostics.crash` 默认关闭，旧配置行为不变：

```json
{
  "diagnostics": {
    "crash": {
      "enabled": true,
      "directory": "crash",
      "recentLogLines": 200,
      "miniDump": false,
      "coreDump": false,
      "maxReports": 50,
      "maxDumps": 5
    }
  }
}
```

- `enabled`：默认 `false`。环境变量 `TIANGZ_CRASH_DIAGNOSTICS=on|off` 优先于本字段（空值视为未设置，其他取值拒绝启动）。
- `directory`：省略时为日志目录同级的 `crash`；相对路径以工程根目录为基准，与 `logging.file.directory` 相同；不能为空、不能有前后空白；启用时建不出来则拒绝启动。
- `recentLogLines`：0–2000，默认 200；0 表示不保留最近日志但仍写报告。
- `miniDump`（仅 Windows）、`coreDump`（仅 Linux/Unix）：默认 `false`；core 写到哪里由宿主机 `kernel.core_pattern` 决定，Docker 需 `--ulimit core=-1`。
- `maxReports`：1–10000，默认 50；`maxDumps`：1–1000，默认 5。按进程名分别计数，多个 Process 共用目录时互不删除对方的报告。
- 未知字段、越界取值在加载配置时拒绝启动，即使 `enabled` 为 `false`。
- 自测变量 `TIANGZ_CRASH_SELF_TEST` 只在配置**显式**写了 `environment` 且为 `development`/`test` 时生效；其他环境或省略 `environment` 时设置了会拒绝启动；生产勿设。

报告格式、平台差异、限制与验证见[崩溃诊断](../design/crash-diagnostics.md)。

`dataPacks`用于在代码模块之外装入只读运行时资料：

```json
{
  "dataPacks": {
    "sources": ["../content-packs"],
    "maxPackBytes": 16777216,
    "maxTotalBytes": 268435456
  }
}
```

- `sources`最多256项，可以指向单个`runtime.pack.json`或目录；相对路径以当前Process配置文件所在目录解析，目录会确定性递归扫描固定文件名，符号链接被拒绝。
- `maxPackBytes`限制单个文件，范围1 KiB到256 MiB，默认16 MiB；`maxTotalBytes`限制当前Process全部数据包，必须不小于单包限制且不超过1 GiB，默认256 MiB。
- 每份信封严格包含`formatVersion/id/ownerModuleId/contentHash/source/payload`，未知字段、重复ID、非法SHA-256、未安装所有者或ID越出所有者命名空间都会阻止启动。宿主计算的`fileHash`只在投影给TS时追加。
- source路径是宿主部署信息，不进入TS的`ProcessConfig`；TS只能从Stable `RuntimeDataPackRegistry`读取已经校验、深冻结的数据包。数据包变更不支持热更，需要重启Process。
- `RuntimeDataPack`只定义部署信封，不定义payload业务schema。外置模块可在`tiangz.module.json.gameConfig`声明自己的Luban工程，通过`npm run modules:codegen-config -- --module-root <目录>`生成强类型`Tables`、聚合数据和schema/data/source指纹；模块负责解码并投影到中立领域Profile。来源数据库导入JSON不能跳过这一步直接作为运行时业务对象。

`persistence.dbProxy`显式启用独立DBProxy：

```json
{
  "persistence": {
    "dbProxy": {
      "endpoint": "127.0.0.1:7800",
      "failoverEndpoints": ["127.0.0.1:7801"],
      "authTokenEnv": "TIANGZ_DBPROXY_AUTH_TOKEN",
      "clientPoolSize": 4,
      "queuedClientPoolSize": 2,
      "maxInFlightPerConnection": 64,
      "connectTimeoutMs": 5000,
      "requestTimeoutMs": 5000,
      "maxFrameBytes": 8388608
    }
  }
}
```

- `endpoint`：DBProxy内网TCP地址，不应填写客户端公网地址。
- `failoverEndpoints`：可选的有序备用内网地址；首地址仍由`endpoint`指定。网络不可用时Rust客户端按顺序切换，并保留原`requestId/operationId`重试；业务拒绝、Revision冲突、鉴权失败和协议不匹配不会换节点。旧配置也兼容别名`endpoints`，新配置统一使用`failoverEndpoints`。
- `authTokenEnv`：保存令牌的环境变量名；JSON中禁止填写令牌值，默认`TIANGZ_DBPROXY_AUTH_TOKEN`。
- `clientPoolSize`：当前Process的Rust连接池大小，范围1到64。
- `queuedClientPoolSize`：排队写（`@queued`/`EnqueueSnapshot`）专用连接数，范围0到64，默认0表示与其他请求共用`clientPoolSize`连接。大于0时排队写只走这些连接，读取、直接写入和事务不会排在排队写后面；总连接数为两者之和，计入DBProxy的`server.maxConnections`。同一记录只允许一种写法，排队写与直接写不保证跨连接顺序。
- `maxInFlightPerConnection`：每条连接同时发出未回的请求上限，范围1到4096，默认64；超出在本进程排队。同一连接上涉及同一记录、操作或交易的请求由DBProxy按发送顺序执行，其余并发，所以一个慢请求不会挡住其他玩家的请求。应不大于DBProxy的`server.maxInFlightPerConnection`。
- `connectTimeoutMs/requestTimeoutMs`：连接和单RPC超时，范围100到120000毫秒。
- `maxFrameBytes`：协议帧上限，范围1 KiB到64 MiB，必须与DBProxy一致。

省略该配置时，Demo使用内存Repository并保持日常开发无数据库依赖。该配置不可热更；启用后缺少令牌、握手失败或连接失败都会明确阻止持久化调用，不会静默回退到内存。完整运行和恢复流程见[DBProxy玩家快照持久化](../tutorials/19-dbproxy-player-persistence.md)。

`identity.originServerId`范围为1到16383，表示永久来源服；上线后不得修改或复用。`identity.workerId`范围为0到127，表示同一来源服内生成持久ID的Process。Watcher会加载整套`StartMachine`并拒绝重复组合；直接启动单进程配置时由运维保证唯一。详细布局见[运行时基础能力](../design/runtime-foundations.md)。

`observability.health` 可选配置独立的进程健康检查端点：

```json
{
  "observability": {
    "health": {
      "ip": "127.0.0.1",
      "port": 7600,
      "staleAfterMs": 15000
    }
  }
}
```

- `GET /live`：V8 业务线程仍存活时返回 HTTP 200；线程退出后返回 503。
- `GET /ready`：全部业务端点绑定成功、全部 TS Scene 完成 `onStart/onReady`，并且 V8 Runtime 心跳未超过 `staleAfterMs` 时返回 HTTP 200；启动中、停机中、Runtime 退出或业务线程停止推进时返回 503。
- 未配置 `health` 时不启动 HTTP 监听。每个拆分进程应配置不同端口，健康端口不得与该进程的 Scene 或 Inspector 端口冲突。

`staleAfterMs` 默认 `15000`，应至少覆盖两个 5 秒指标采样周期。单机 Docker Desktop 可以继续绑定 `127.0.0.1`；远程 Prometheus 抓取时必须绑定机器管理 IP 或 `0.0.0.0`，并通过防火墙只允许监控网段访问。`StartMachine.json` 写远程 `innerIp` 但 Process 仍绑定 loopback 时，Target 生成器会拒绝生成错误配置。

健康检查继续表达生命周期状态；`/metrics` 提供基础生命周期指标，不承载业务级依赖状态，也不能代替业务级健康策略。

`observability.tracing`可选配置跨Process Trace导出：

```json
{
  "observability": {
    "tracing": {
      "enabled": true,
      "sampleRate": 10,
      "otlpEndpoint": "http://127.0.0.1:4318/v1/traces"
    }
  }
}
```

`sampleRate`表示每N条根链路采样一条Span，范围为1到1000000；默认100。`otlpEndpoint`必须是完整的HTTP或HTTPS OTLP trace路径。该配置不可热更；Core通过内部Trace Envelope传播上下文，不改变业务Protobuf与客户端SDK。完整观测栈和验收方式见[可观测性与链路耗时](observability.md)。

正式Hotfix操作入口通过生命周期配置显式启用：

```json
{
  "lifecycle": {
    "hotfixReloadTimeoutMs": 3000,
    "hotfixOperations": {
      "authTokenEnv": "TIANGZ_HOTFIX_ADMIN_TOKEN"
    }
  }
}
```

启用后必须同时配置`observability.health`，并在Process环境中提供非空令牌；缺少令牌会阻止启动。管理路由为`GET /admin/hotfix/status`、`POST /admin/hotfix/apply`和`POST /admin/hotfix/rollback`，只接受回环来源与Bearer令牌。健康端口仍可按监控需要绑定管理地址或通配地址，但Hotfix管理请求不能从远端进入；运维应登录目标机器运行`npm run hotfix`，不得把这些路由交给Nginx或公网负载均衡。

`logging` 支持：

```json
{
  "level": "info",
  "format": "json",
  "console": true,
  "filter": "TiangZ=info,tokio=warn",
  "file": {
    "enabled": true,
    "directory": "logs",
    "rotation": "daily"
  }
}
```

- `level`：`trace/debug/info/warn/error`，默认 `info`。
- `format`：开发使用 `pretty`，生产建议使用一行一个事件的 `json`。
- `console`：是否输出到 stdout，默认开启。
- `filter`：可选的 `tracing-subscriber` 过滤表达式；环境变量 `RUST_LOG` 的优先级更高。若配置为 `debug` 却看不到 INFO/DEBUG，请先检查操作系统是否预设了 `RUST_LOG=warn` 等覆盖值。
- `file`：可选的非阻塞滚动文件输出；相对目录以工程根目录为基准，轮转支持 `hourly/daily/never`。

控制台和文件都使用有界非阻塞队列。队列耗尽时普通日志允许丢弃，保护网络和游戏线程；因此普通 Logger 不能用于充值、货币、道具发放等可靠审计记录。

当 `level`、`filter` 或 `RUST_LOG` 是单一日志级别时，Runtime 会把最低级别同步给 V8，TS 在字段合并和序列化之前直接过滤。复杂 target filter 无法用单个级别精确表达，TS 会保守放行，再由 Rust `tracing` 完成最终过滤。

`network` 支持 `ioBackend`、`uringEntries` 和 `uringReadBufferBytes`。`ioBackend` 只决定 epoll/io_uring，不决定 TCP/WebSocket。io_uring 的约束、构建方法和性能验收见 [传输与 I/O 分层](transport-backend.md)。

`game` 支持：

```json
{
  "fixedUpdateMs": 50,
  "maxCatchUpSteps": 2
}
```

- `fixedUpdateMs`：业务 `Game.Update` 固定间隔，默认 50ms，即 20Hz；范围为 1 到 10000ms。
- `maxCatchUpSteps`：Process 短暂停顿后单次 Pump 最多补跑多少帧，默认 2，范围为 1 到 100。超出的旧帧会计入 `skippedFixedUpdates`，不会形成死亡螺旋。

`lifecycle.stopTimeoutMs` 控制 TS `onStop`、玩家保存等停机工作的最长等待时间，默认 `10000`，允许范围为 `100` 到 `120000`。超时会让进程以错误退出，不能静默假装保存成功。

`lifecycle.hotfixReloadTimeoutMs`控制候选独立线程预检完成后的主动暂停预算，默认`3000`（3秒），范围为`100`到`120000`。新业务暂缓投递，在途完成通知继续处理；预留最多100ms（不超过10%）给同步提交，排空超时或内部请求暂存达到128条则放弃热更并恢复旧版本。该期限不能中断同步求值或提交，不是端到端停顿硬上限；RPC超时不随此项改变。已有显式配置优先，新机制需重建Rust/Model并重启。完成通道、过载和客户端超时边界见[热更设计](../design/typescript-hot-reload.md)。

`lifecycle.restart`是仅由Watcher消费的可选监管策略。省略时子进程退出会触发整组失败收束；配置`maxAttempts/windowMs/backoffMs`后（默认`policy: "bounded"`），Watcher只在预算内重启该进程，预算耗尽仍关闭整组；`policy: "persistent"`（0.7.2）按`backoffScheduleMs`退避表一直重试、稳定运行`stableAfterMs`后计数清零，只隔离该进程，永不因它关闭整组。自动重启不是数据恢复开关：只有具备持久化、所有权代次和路由恢复契约的进程才应启用。

`observability.nativeData` 只控制 Rust 权威实体数据的诊断输出：

```json
{
  "observability": {
    "nativeData": {
      "debugScalarAccess": true,
      "scalarAccessWarnThreshold": 10000
    }
  }
}
```

- `debugScalarAccess`：采样窗口内标量 Get/Set 达到阈值时输出警告。
- `scalarAccessWarnThreshold`：标量访问日志提醒阈值，必须大于 0；仅在开启 `debugScalarAccess` 时观测，不会限流或阻止 fast op。

Rust Core使用强类型`NativeDataObservabilityConfig`负责字段默认值、未知字段拒绝和阈值校验，再把只读配置投影交给TS记录告警。旧的根级`process.nativeData`会被明确拒绝，不能与新路径并存。Unit 始终存放在 Rust Arena，Handler、Actor mailbox、Audience 决策和业务 Component 组合仍留在 TS。

`scheduling` 支持：

```json
{
  "mode": "adaptive",
  "idleTickMs": 50,
  "maxEventsPerUpdate": 512,
  "coalesceMicros": 250,
  "eventQueueCapacity": 4096
}
```

- `mode`：`low-latency`、`throughput` 或 `adaptive`。
- `idleTickMs`：没有网络事件时 Runtime Pump 的最长等待时间，必须大于 0。Rust 实际等待取它与 `fixedUpdateMs` 的较小值，保证固定帧和游戏定时器不会被饿住。
- `maxEventsPerUpdate`：单次注入 V8 的事件上限，范围为 1 到 4096。
- `coalesceMicros`：高负载下允许的微秒级聚合窗口，最大 10000；低延迟模式默认 0。
- `eventQueueCapacity`：Rust 到单 V8 业务线程的有界事件队列容量，默认 4096，允许 64 到 65536。生产环境通常保留默认值；小容量主要用于确定性背压验收，增大它只能吸收突发，不能解决消费者长期慢于生产者的问题。

这些字段都可省略并使用模式默认值。TS仍有入站积压时，Rust暂缓注入新的data批次，并把每轮control注入限制为128条，为TS保留排空旧队列的能力；新事件继续停留在有界`eventQueueCapacity`中接受背压，而不是在V8里无限积压。生产配置应按同一业务负载比较固定Tick、吞吐和p95/p99后再覆盖默认值。

## SceneConfig

| 字段 | 类型 | 含义 |
|---|---|---|
| `name` | string | Scene 实例唯一名 |
| `sceneType` | string | `@entryScene()` 注册类型 |
| `innerIp` | string | 服务间通信地址；旧配置的 `ip` 仍可读取，但新配置应使用 `innerIp` |
| `bindIp` | string? | 本机监听地址；省略时使用 `innerIp`。外网由 Nginx 代理时填写 `127.0.0.1`；只有服务直接暴露公网端口时才考虑 `0.0.0.0` |
| `outerIp` | string? | 客户端连接地址，IP 或域名（0.7 RC1 之后，供 Nginx 等以域名证书终止 TLS）；不含协议、端口和路径，进程不监听它。LoginMgr/Login/Gate 返回该地址，省略时使用 `innerIp` |
| `outerPort` | u16? | 客户端连接端口；省略时使用 `port`。Nginx 或云 NAT 场景下通常与 `port` 不同 |
| `port` | u16 | TiangZ 实际监听及内网通信端口；可以和 `outerPort` 不同 |
| `protocol` | `auto`、`tcp`、`websocket`、`kcp`? | Endpoint 传输协议；默认 `auto`，KCP 需使用 `--features kcp` 构建 |
| `audience` | `mixed`、`inner`、`outer`? | Endpoint 面向的连接类型；默认 `mixed`，KCP 必须显式选择 `inner` 或 `outer` |
| `staticMapIds` | `u32[]`? | 仅MapHost使用；启动时通过统一CreateMap创建的静态地图配置ID |
| `acceptDynamicMaps` | bool? | 仅MapHost使用；是否注册到MapManager并接受动态实例，默认false |
| `http` | object? | 可选的独立 HTTP 端口，请求进入本 Scene 的 `httpHandler`；不影响 `port` 上的游戏连接与内部通信，见下方“Scene HTTP 入口” |
| `externalWireCodec` | object? | 可选的外部线协议编解码器冷配置，默认 `tiangz-v1`；仅允许外部连接，禁止在 `audience=inner` 配置非默认实现，详见[传输协议与 I/O Backend](transport-backend.md#端点级外部线协议编解码器externalwirecodec) |

同一进程内 Scene name 和 endpoint 必须唯一。Inspector 和健康检查端口都不能与任何 Scene 端口或 HTTP 端口冲突。

### Scene HTTP 入口

面向工具、运维和简单查询接口（例如返回 Login 地址），不承载游戏帧协议，也不是纯 HTTP 游戏的通用网关。

| 字段 | 类型 | 含义 |
|---|---|---|
| `port` | u16 | HTTP 监听端口，必须与本 Scene 的 `port` 以及其他监听不同 |
| `bindIp` | string? | 监听地址；省略时使用 Scene 的 `bindIp`/`innerIp` |
| `maxBodyBytes` | usize? | 请求体上限，默认 65536，最大 1048576；超出返回 413 |
| `requestTimeoutMs` | u64? | 读取请求体与等待 Handler 回复共享的期限，默认 10000，范围 100..120000；读体超时返回 408 并关闭连接，Handler 等待超时返回 504，迟到的回复被丢弃 |
| `maxInFlight` | usize? | 同时在处理和排队的请求上限，默认 256，最大 4096；超出返回 503 |
| `maxConnections` | usize? | 同时存活的连接上限（含 keep-alive 空闲和未发完请求头的连接），默认取 1024 与 `maxInFlight` 中较大者，范围 `maxInFlight`..16384；满额时新连接被立即关闭，不创建处理任务 |
| `authTokenEnv` | string? | 设置后每个请求必须带 `Authorization: Bearer <令牌>`，否则返回 401。令牌从该环境变量读取，变量缺失时拒绝启动；令牌只在 Rust 比对，转发给 TS 的请求不含 Authorization 头 |
| `corsAllowOrigins` | string[]? | 允许跨域的来源，`"*"` 或 `scheme://host[:port]`；为空时不输出跨域头。`OPTIONS` 预检由宿主直接回答，不进入 TS |

```json
{
  "name": "login_mgr",
  "sceneType": "LoginMgr",
  "innerIp": "127.0.0.1",
  "port": 7000,
  "http": { "port": 7080, "corsAllowOrigins": ["*"] }
}
```

处理流程：Rust（hyper，HTTP/1.1）读取请求并完成鉴权、限长和并发检查，然后把请求作为数据入口事件放进目标 Scene 的 mailbox，与协议消息遵循相同的 ordered/unordered 语义；进程队列或宿主事件字节预算不足时立即返回 503。TS 按“方法 + 路径”精确匹配 `httpHandler`；找不到路径返回 404，路径存在但方法不对返回 405 和 `Allow` 头。Handler 抛出 `HttpError` 时返回其状态码，其他异常记录日志并返回 500，不向调用方泄露异常内容。所有响应默认带 `Cache-Control: no-store`。当前不支持 HTTPS（由 Nginx 等反向代理终止）、路径参数、流式请求/响应和 WebSocket 升级。进程未就绪（启动中、停机中，或业务线程心跳超过 `staleAfterMs`）时直接返回 503，不进入 TS；停机时先停止接收新请求；已进入 Scene 的请求继续等待真实结果（在 `lifecycle.stopTimeoutMs` 排空期限前留出写回时间），连接按该期限有界排空。已经开始的业务不会因调用方超时或断开而取消，并发名额保留到业务真实完成；排队期间已过期的请求不执行 Handler。

状态码约定，供调用方决定能否重试：503 表示请求没有执行（未就绪、busy、队列满、停机拒绝，或排队节点被丢弃，响应体分别为 `not ready`、`busy`、`overloaded`、`stopping`、`not executed`），可以安全重试；504 表示等待结束时结果未知（`handler timeout` 或 `result unknown`），Handler 可能已经执行，非幂等接口不能直接重试，应由业务提供幂等键或查询接口；Handler 执行后没有交回回复时返回 500。监听在非回环地址且未设置 `authTokenEnv` 时，启动日志会告警；返回 Login 地址这类公开接口可以忽略，工具与运维接口应配置令牌。单个连接任务 panic 只记录错误并关闭该连接，不会停止进程。每条连接都有期限：请求头（含 keep-alive 空闲）10 秒内必须发完，回复写出连续 10 秒无进展即断开，请求头远超 64 KiB 时返回 431；连接名额随连接关闭释放。HTTP 请求号由 HTTP 入口独立分配并在 u32 内回绕，不占用游戏连接号。

监听地址、服务间地址和客户端地址是三个不同概念，不能把 `0.0.0.0` 写入 `knownScenes`、MapHost Endpoint 或登录响应。云服务器的公网 IP 通常是云厂商的 EIP/NAT，不会出现在虚机的 `ip addr` 中，因此必须通过部署配置显式填写，不要在 Runtime 中自动猜测公网 IP。

外网演示的登录链路如下：

```text
前端写死 LoginMgr 公网 IP:port
  -> LoginMgr.GetLoginServiceAddr()
     -> 返回 Login 配置中的 outerIp/outerPort
  -> Login.Login()
     -> 返回 Gate 配置中的 outerIp/outerPort
  -> Gate / MapHost
```

云服务器配置示例：

```json
{
  "scenes": [
    {
      "name": "login_1",
      "sceneType": "Login",
      "innerIp": "192.0.2.5",
      "bindIp": "0.0.0.0",
      "outerIp": "203.0.113.10",
      "port": 7001,
      "outerPort": 7001,
      "audience": "mixed"
    },
    {
      "name": "gate_1",
      "sceneType": "Gate",
      "innerIp": "192.0.2.5",
      "bindIp": "0.0.0.0",
      "outerIp": "203.0.113.10",
      "port": 7201,
      "outerPort": 7201,
      "audience": "mixed"
    }
  ]
}
```

`knownScenes` 中登记 `innerIp`，用于 Login、Gate、Location、MapHost 等服务间调用；`outerIp/outerPort` 需要同时出现在 LoginMgr 能看到的 Login 路由和 Login 能看到的 Gate 路由中。若公网端口经过映射，使用 `outerPort`，内网 `port` 保持服务实际监听端口。

`staticMapIds`只写在实际启动该MapHost的`scenes`条目，`knownScenes`中的路由副本不重复填写。静态地图实例号等于配置号；动态副本不进入Runtime JSON。部署一个单例`MapManager` Scene，并把它加入各MapHost的`knownScenes`；MapHost会主动注册，MapManager不需要在配置中预先列出MapHost。当前本地配置让`MapManager`与`LoginMgr`共享`mgr` Process，但两者是独立EntryScene，后续可直接拆Process。

进程配置可使用`knownSceneFiles`引用一个或多个共享目录，路径相对当前进程配置文件解析：

```json
{
  "knownSceneFiles": ["known-scenes.json"],
  "knownScenes": []
}
```

共享文件格式为`{"knownScenes": [...]}`。启动器按“本进程scenes、共享文件、本地knownScenes追加项”合并；同名同内网路由自动去重，缺失的`outerIp/outerPort`会从另一份描述补齐，双方都填写但不一致时拒绝启动；同名异路由或同内网地址异名直接拒绝启动。该机制只减少稳定启动目录的复制，不提供运行期服务发现。动态MapHost由MapManager注册并通过Location Endpoint路由，不应写入共享文件。

`auto` 用于当前同一端口兼容内部 TCP 和浏览器 WebSocket。只接受 Native/内部连接的 Scene 可以显式使用 `tcp`；只接受浏览器连接且不会承接内部 TCP 的 Endpoint 才能显式使用 `websocket`。未来支持一个 Scene 配置多个 Endpoint 后，Gate 才能分别显式暴露 Native TCP、WebSocket 和 KCP 端口，并取消生产配置对协议探测的依赖。

`audience` 与 `protocol` 是不同概念：前者决定这是服务器内网连接还是客户端外网连接，后者决定使用 TCP、WebSocket 还是 KCP。现有 TCP `mixed` Endpoint 在握手后仍会得到连接级 `ConnectionKind::Internal/External`；KCP 参数必须在会话创建时确定，因此不允许使用 `mixed`。当前 KCP 仅开放 `outer`，`inner` 会在配置校验阶段明确报错。

旧字段 `network.backend`、`scene.transport` 以及旧值 `raw` 暂时仍可读取，分别映射到 `ioBackend`、`protocol` 和 `tcp`。序列化与新文档只使用新名称。

## StartMachine

`machines[].innerIp` 匹配本机地址，`machines[].processes` 列出要启动的进程配置。每个配置文件仍只创建一个 Process/V8。

Watcher在启动子进程前读取所有机器引用的Process配置，并全局检查`process.identity`冲突。即使远端机器不由当前Watcher启动，它的配置也必须存在且可读取，避免跨机器复用ID生成槽位。

## 网络帧

```text
[length: u32 BE][msgcode: u16 BE][protobuf payload]
```

`length` 不进入 TS。RPC 的 `rpcId/error/message` 属于 protobuf payload，不是公共帧头。普通 Message 不要求 `rpcId`。

Outer TCP/WebSocket 只允许客户端消息号；Inner TCP 握手后只允许内部消息号。当前 Demo 的消息号范围由 proto 文件名起始 ID 和定义顺序生成。

### Core 保留内部信封（`InternalFrameMsgCode`）

业务 `.proto` 禁止占用以下 Core 保留消息号（定义于 `app/core/process/InternalFrameProtocol.ts` 与 `src/transport.rs`）：

| 名称 | msgcode | 用途与固定头 |
|---|---:|---|
| `ResourceLease` | `29995` | 跨机资源租约版本化信封（v1 固定头 28 字节 + 4 段 UTF-8 身份字段 + 内嵌帧） |
| `Trace` | `29996` | 分布式追踪上下文信封（固定头 27 字节：`msgcode 2 + traceId 16 + spanId 8 + flags 1`） |
| `ActorLocationBatch` | `29997` | 单向 ActorLocation 批量转发信封（固定头 6 字节，每条目 20 字节头） |
| `ActorLocation` | `29999` | 单帧 ActorLocation 路由信封（固定头 22 字节：`msgcode 2 + instanceId 8 + rpcId 4 + fenceToken 8`） |

#### `ResourceLease (29995)` v1 精确字节布局

| 偏移 | 长度 | 类型与字节序 | 字段与校验约束 |
|---|---:|---|---|
| `0..2` | 2 | `u16 BE` | `msgCode = 29995` |
| `2` | 1 | `u8` | `version = 1`（`RESOURCE_LEASE_ENVELOPE_VERSION`，其余版本拒绝） |
| `3` | 1 | `u8` | `flags = 0`（非零拒绝） |
| `4..12` | 8 | `u64 LE` | `authorityEra`（范围 `1..=i64::MAX`） |
| `12..20` | 8 | `u64 LE` | `epoch`（范围 `1..=i64::MAX`） |
| `20..22` | 2 | `u16 BE` | `tenantIdLength`（`1..=64` 字节） |
| `22..24` | 2 | `u16 BE` | `resourceTypeLength`（`1..=128` 字节） |
| `24..26` | 2 | `u16 BE` | `resourceIdLength`（`1..=256` 字节） |
| `26..28` | 2 | `u16 BE` | `ownerInstanceLength`（`1..=256` 字节） |
| `28..payloadOffset` | 变长 | UTF-8 | 依次存放 `tenantId`、`resourceType`、`resourceId`、`ownerInstance`（均不可为空、不可纯空白、不可含 `\0`） |
| `payloadOffset..` | `>= 2` | 内嵌帧 | 原始内部帧（整帧总长上限 `1 MiB` / `MAX_SCENE_FRAME_LEN`） |

- **嵌套与 Inner TCP 解包约束**：外层装饰信封最多叠放 **2 层**（`MAX_INNER_ENVELOPE_LAYERS = 2`），允许 `Trace (29996)` 与 `ResourceLease (29995)` 按任意顺序组合；单帧内禁止重复嵌套 `ResourceLease`（单层守卫 `seen_resource_lease`）或重复嵌套 `Trace`。Rust Inner TCP（`src/transport.rs` 的 `unwrap_resource_lease_envelope` / `extract_rpc_id` / `metric_msgcode`）在多路复用关联与指标采样前自动校验并剥离 `ResourceLease`/`Trace`，保留内层 `ActorLocation (29999)` 或业务 protobuf 字段 90 `rpcId` 路由。

### 系统错误码（`SystemErrCode`）

系统错误码位于 `< 10000` 区间（定义于 `app/core/protocol/SystemErrCode.ts`），业务错误码从 `10000` 起分配：

| 错误码 | 枚举名 | 语义 |
|---:|---|---|
| `0` | `Success` | 成功 |
| `1001`–`1010` | `MalformedFrame`..`RpcIdMismatch` | 帧格式、未知消息号、未注册 Handler、编解码失败、Handler 异常、Scene 路由或 `rpcId` 校验失败 |
| `1011` | `SceneOverloaded` | Scene/Actor/Process 准入、Host 事件预算或 Spawn 配额过载 |
| `1012`–`1016` | `ActorLocationNotFound`..`LocationUnavailable` | ActorLocation 路由、Session、迁移中或 Location 目录冲突/不可用 |
| `1017` | `ActorLocationFenceRejected` | 单实体 ActorLocation fencing token 过期拒绝 |
| `1018` | `ResourceLeaseFenceRejected` | 跨机资源租约代次校验失败：旧 `authorityEra`、旧 `epoch`、同代 `ownerInstance` 冲突、试图回退本地单调下界，或启用 `requireInstalledFloor: true` 时缺失下界 |
| `1019` | `CapabilityUnsupported` | 目标节点或 Gate 未声明所需运行时能力（如 `resourceLeaseFenceV1`），拒绝承接受保护资源或处理 `29995` 帧，严禁静默降级 |

## 业务代码扫描

`codegen.config.json`的`serverBundles.sceneSearchRoots`控制Model EntryScene扫描根目录，`handlerSearchRoots`控制Hotfix Handler，`patchSearchRoots`控制`@systemFor`业务System与兼容期`@hotfixFor`补丁。默认分别是`app/model`与`app/hotfix`；增加平级游戏时，把两层对应根目录加入数组即可，不登记Scene、Handler、System或补丁总表。
