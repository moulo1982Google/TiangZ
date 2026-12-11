# 可观测性与链路耗时

Runtime 每 5 秒输出一次进程和 Scene 指标。Scene 快照也只在这个采样点生成和 JSON 序列化，普通 Tick 不承担 metrics JSON 开销。链路耗时在 TypeScript Core 内聚合为直方图，只输出统计结果，不逐条打印消息。

## Metrics、Logs 与 Traces（3.10.4）

这是用于本机调试和拆分 Process 部署的最小监控栈。每个 TiangZ Process 独立暴露 `/metrics`，Prometheus 负责抓取全部实际运行的 Process；Alloy采集JSON文件日志写入Loki；Process通过OTLP HTTP把采样Span写入Tempo；Grafana统一查询三类信号。不要在业务层新增 Observer Scene 来转发指标；它会引入单点、额外队列和错误的指标归属。

Linux外网测试使用独立的`tools/observability/production`部署包（位于 `TiangZ-Examples`）：在本机栈基础上增加Alertmanager、Node Exporter、PostgreSQL Exporter和Redis Exporter；抓取10个TiangZ Process与两个DBProxy；Prometheus、Loki和Tempo保留14天，覆盖七日演练及其复盘窗口；所有管理端口只绑定宿主机回环，Grafana通过现有Nginx HTTPS的`/grafana/`开放认证入口。具体密钥与部署步骤见[生产测试观测栈](https://github.com/moulo1982Google/TiangZ-Examples/blob/8610c231517f322dad818961c79348ffdd672f16/tools/observability/production/README.md)。

### 启动

Watcher 拆分部署（默认读取 `configs/local/cluster/StartMachine.json`）：

```powershell
npm run observability:up
```

`all-in-one.json` 单进程调试：

```powershell
npm run observability:up:single
```

### 启动 TiangZ 并验证

1. 新开终端启动与监控目标一致的服务端：

```powershell
cargo run --bin TiangZ -- configs/local/cluster/StartMachine.json
```

2. 验证一个实际 Process 健康端口（例如 Map 的 7606）：

```powershell
iwr http://127.0.0.1:7606/metrics
iwr http://127.0.0.1:7606/live
```

3. 打开 Prometheus targets 页面确认抓取到 UP：

`http://127.0.0.1:9090/targets`

确认 `State: UP` 后，打开面板看曲线：

`http://127.0.0.1:3001/d/tiangz-process-overview/tiangz-process-overview`

### 停止

```powershell
cd tools/observability
docker compose down
```

清理数据卷时可用：

```powershell
cd tools/observability
docker compose down -v --remove-orphans
```

### 访问入口

- Prometheus：`http://127.0.0.1:9090`
- Prometheus 告警：`http://127.0.0.1:9090/alerts`
- Loki：`http://127.0.0.1:3100/ready`
- Tempo：`http://127.0.0.1:3200/ready`
- Alloy：`http://127.0.0.1:12345`
- Grafana：`http://127.0.0.1:3001`
  - 默认账号：`admin`
  - 默认密码：`admin`

### Dashboard 核心字段

- Process：就绪状态、CPU、RSS、V8 Heap、当前连接数和网络吞吐。
- Scene：处理吞吐、Mailbox 当前队列、异步在途和 Handler/Update 耗时。
- 延迟：通过标准 Prometheus Histogram 计算 P50/P95/P99，可跨 Process 聚合。
- 背压：Rust 队列占用率、等待次数、慢连接断开和 Inner RPC pending/错误率。
- 游戏循环：Fixed Update 跳帧、V8 GC、Native 编码吞吐和 Map 广播队列。

`tiangz_process_cpu_percent` 使用“单个逻辑核心为 100%”的进程口径，多线程 Host 在多个核心同时工作时可以超过 100%；它不是任务管理器中除以整机核心数后的总机百分比。

### TiangZ 已暴露的指标（部分）

- `/live`、`/ready`、`/metrics`（可通过 `process.observability.health.port` 配置）
- `tiangz_process_live`、`tiangz_process_ready`、`tiangz_process_uptime_seconds`
- `tiangz_process_runtime_fresh`、`tiangz_process_runtime_heartbeat_age_seconds`：识别健康 HTTP 可响应但 V8 业务线程已经卡住的假存活。
- `tiangz_transport_inner_pending_calls`：内网 RPC 待返回调用
- `tiangz_transport_inner_overload_rejections`：transport 队列过载拒绝数
- `tiangz_transport_inner_overload_rejections_by_route_total`：按 msgcode、source、target、traffic（call/send）和 queue stage 细分的过载拒绝
- `tiangz_transport_inner_timed_out_calls`：跨进程 RPC 超时
- `tiangz_transport_inner_timeouts_by_route_total`：按 msgcode、source、target、traffic 和 queue stage 细分的超时
- `tiangz_transport_inner_disconnected_calls`：连接断开丢弃数
- `tiangz_http_requests_in_flight`、`tiangz_http_requests_detached`、`tiangz_http_oldest_detached_seconds`：仅配置了 Scene `http` 的进程输出。前者是占用执行名额（排队或执行中）的 HTTP 请求数；detached 是调用方已超时、断开或停机但业务仍占名额的请求数，及其中最久的时长。detached 持续不为 0 且时长增长，说明有 Handler 的 Promise 一直不结束，名额只能等它结束或重启进程才归还；此时 busy 拒绝也会按 Scene 限频打印告警。
- `tiangz_scene_*`：按进程/Scene 聚合的处理与错误计数
- `tiangz_native_live_units`：Rust Arena 中在线 Unit 数
- `tiangz_native_encoded_bytes_total`：Native snapshot 下发累计字节
- `tiangz_navigation_assets`：当前Process中仍被MapInstance持有的共享NavMesh资产数
- `tiangz_navigation_worlds`：当前Process中的MapInstance专属NavMesh查询上下文数

### 目标端口生成

`tools/observability/prometheus/targets.yml` 由 `npm run observability:update-targets` 自动生成（`observability:up` 会先执行）。生成器读取 `StartMachine.json` 中实际部署的 Process，不扫描整个配置目录，因此不会把互斥的压测、KCP、io_uring 和单进程配置同时当作在线 Target。

如需监控其他启动入口，可显式生成：

```powershell
node tools/observability/generate_prom_targets.mjs --startup configs/local/all-in-one.json --local-host host.docker.internal
```

`--local-host` 只替换 `127.*`、`localhost` 和 `::1`；远程机器仍使用 `StartMachine.json` 中的 `innerIp`。`host.docker.internal` 在 Docker Desktop 下映射宿主机。

生成器先写同目录临时文件并校验，再原子替换 `targets.yml`，避免 Prometheus 读到半截 YAML。Compose 只读挂载整个 `prometheus/` 目录而不是单独挂载该文件，保证 Linux/Docker 下原子替换后容器能看到新 inode。修改 `StartMachine.json`、Process 清单或健康端口后，必须重新执行 `npm run observability:update-targets`；`observability:up` 会自动执行这一步。远程机器不得把健康端口只绑定到 loopback，否则生成器会直接报错。

机器 CPU、整机内存、磁盘和网卡不属于 TiangZ Process 指标。正式部署时应在每台机器安装一个 `node_exporter`（Linux）或 `windows_exporter`（Windows），避免把机器指标重复挂在每个游戏进程上。

`all-in-one.json`、`cluster/gate-1.json`和`cluster/map-1.json`默认开启 `sampleRate=10` 的延迟采样，用于本地 Dashboard。性能基线配置默认不开启延迟采样；对比压测时必须保持两轮的采样设置一致。

## 健康检查

可在 `process.observability.health` 配置独立 HTTP 端口：

- `/live` 回答 Runtime 线程是否仍未退出；它不会因为一次心跳过期就宣告进程死亡。
- `/ready` 只有在业务端点绑定完成、全部 TS Scene 通过启动屏障、进程未进入停机且 Runtime 心跳未过期时才返回成功。
- `/metrics` 返回 Prometheus 文本格式的生命周期指标：`tiangz_process_live`、`tiangz_process_ready`、`tiangz_process_uptime_seconds`。

Runtime 每次发布 5 秒观测快照时刷新心跳，默认超过 `15000ms` 即撤销 ready。心跳只能由 V8 业务线程刷新，健康 HTTP 线程不会代刷，因此 `Game.Update` 或事件循环卡死能够被发现。

探针使用 HTTP 200/503 或文本快照，不执行数据库或其他远程依赖调用，因此不会把探针流量带入业务 mailbox。`/metrics` 已覆盖 Process、Scene、游戏循环、NativeData、Inner Transport 和延迟 Histogram；结构化日志用于保留带上下文的离散事件，二者职责不同。

## 结构化日志与分布式追踪

Rust 使用 `tracing` 作为统一日志门面；TypeScript 的 `Logger` 通过 deno_core op 进入同一出口。开发环境默认输出易读文本；需要Loki关联时，在`process.logging`中选择JSON和滚动文件，由Alloy采集到Loki。拆分进程本地配置已经采用这一模式。

业务代码优先使用 Scene/Actor 上下文中已经绑定好的 Logger：

```ts
this.ctx.logger.info("玩家进入地图", { account, unitId, mapId });
this.ctx.logger.error("使用道具失败", { unitId, itemId, error });
```

固定字段包括 `process/scene/sceneType/actorId/connectionId/rpcId/msgcode/requestId/unitId/traceId/spanId`，其他业务字段会进入 `attributes`。协议分发时会自动绑定连接、Actor、协议和Trace上下文，Handler直接使用`context.logger`，不需要手工传递链路ID。`requestId`仍是业务请求或幂等标识；`traceId`用于跨Process诊断，二者不能互相替代。`Error`会保留名称、消息和堆栈。旧的`console.log/error`仍可用并会进入统一出口，但缺少Scene/Actor绑定字段，只用于兼容旧代码。

可在`process.observability.tracing`配置Trace导出：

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

- `sampleRate=10`表示每10条根链路采样1条Span，范围为1到1000000；`1`用于确定性故障验收，不应直接照搬到高流量生产环境。
- 开启Tracing后，每条进入Core链路都会获得固定宽度`traceId/spanId`并写入结构化日志；只有命中采样的Span会导出到Tempo。
- 跨Scene和ActorLocation调用由Core内部Trace Envelope传播上下文。该外壳不属于业务Protobuf，不生成客户端SDK，也不能由业务Handler直接构造或解析。
- `trace_id/span_id`在Loki中属于structured metadata，不是索引label。玩家ID、请求ID和Trace ID都禁止成为Prometheus或Loki的高基数标签。
- 导出器失败只影响诊断信号，不改变RPC、消息或业务事务结果；Span批量导出在V8业务线程之外执行。

Grafana Explore中选择Loki后，可以点击日志的`TraceID`进入Tempo；在Tempo中也可以反查同一Span时间窗口内的日志。真实故障验收命令为：

```powershell
npm run test:observability:faults
```

它会真实停止Gate和动态副本MapHost，验证故障事件进入Loki，并要求至少一条Tempo Trace跨两个TiangZ服务。该命令只面向本地测试拓扑，不应连接生产数据库或生产进程。

Inner Transport 的 route 维度来自协议帧的 msgcode、发送方、目标方、调用/单向流量类别以及队列阶段（`manager_queue`、`connection_queue`、`call_writer_queue`、`send_writer_queue`、`target_ingress_queue`，超时还包括 `before_send`、`connection`、`pending_call`）。`target_ingress_queue`表示目标Process的控制流保留队列已满，宿主已按原rpcId立即拒绝，不应同时增长同一次调用的timeout。为避免异常路由造成指标基数无限增长，每个进程最多保留 4096 个维度组合；超过上限的新组合只计入总量，不创建新的标签序列。

Process `queueStages`保留按事件语义划分的`frame/completion/disconnect/shutdown`，并额外提供按物理入口队列划分的`control_ingress/data_ingress`。默认总容量按1:3保留给控制与数据，二者深度相加等于聚合`queueDepth`；定位广播洪峰时应同时比较两类入口深度和各自backpressure等待，不能仅凭聚合队列判断RPC是否被广播阻塞。

声明`forwarding=latest`的ActorLocation单向输入另有Scene自定义指标`actor_latest_forward`：`queued_total`是Gate收到的输入，`coalesced_total`是等待窗口内被新值覆盖的旧输入，`forwarded_total`是最终送往目标Actor mailbox的条目，`batches_total`是实际跨进程批量帧；`pending_frames`观察当前等待量，`failed_batches_total/failed_frames_total/dropped_total`必须保持为0。该指标按Scene输出，跨Gate容量报告会先按Process求和，再汇总全部Gate。

TS Logger 会在合并字段和 JSON 序列化之前检查最低日志级别，关闭的低级别日志不会跨 deno_core op。简单的 `level`、`RUST_LOG=info` 等配置可精确预过滤；复杂的 target filter 会保守地允许 TS 日志进入 Rust，再由 `tracing` 做最终过滤，避免错误丢弃本应开启的 target。

日志分类：

- `framework`：Runtime、协议、网络、mailbox、定时器和生命周期错误。
- `business`：登录、地图、道具等普通业务诊断。
- `application`：尚未绑定上下文的兼容输出。

禁止记录密码、Token 和完整网络载荷。当前普通日志是可丢弃的诊断通道，可靠审计日志尚未实现。

链路耗时默认关闭，因为它会调用时钟并维护直方图，CPU Profile 时会污染热点。需要诊断链路分段时，在进程配置中显式开启：

```json
{
  "process": {
    "name": "all",
    "observability": {
      "latency": {
        "enabled": true,
        "sampleRate": 1
      }
    }
  }
}
```

`sampleRate` 表示每 N 次记录 1 次。压测定位阶段建议先用 `10` 或 `100`，需要精确分位数时再改成 `1`。

## Scene 指标

日志格式：

```text
[metrics:gate1] scene=gate_1 type=Gate processed=... failed=... ts_queue=... rust_queue=... handler_ms=...
```

字段含义：

- `processed`：该 EntryScene 已处理的 frame 数。
- `failed`：框架失败总数，包括未捕获异常、系统错误、解码失败、缺 Handler 和单向消息 Handler 异常；业务正常拒绝不计入。
- `protocol_successes`：RPC 或单向消息成功完成次数。
- `business_errors`：错误码大于等于 10000 的业务拒绝次数。
- `system_errors`：错误码小于 10000 的框架错误总数；包含下面三个细分类。
- `decode_errors/handler_not_found/message_handler_failures`：协议解码、缺 Handler、单向消息 Handler 异常的细分次数。
- `ts_queue`：当前 TS 入站队列长度。
- `ts_max_queue`：该进程启动以来 TS 入站队列峰值。
- `rust_queue`：Rust 到 V8 的进程事件队列当前长度。
- `rust_max_queue`：Rust 进程事件队列峰值。
- `backpressure`：Rust 入站队列满后等待次数。
- `slow_disconnects`：下行队列超过限制后被断开的慢连接数。
- `handler_ms/max_handler_ms/total_handler_ms`：EntryScene frame 处理耗时。

业务自定义指标通过 `CustomMetricSnapshot` 投影。`values` 中未声明类型的字段按 Gauge 导出；进程生命周期累计值必须在 `kinds` 中声明为 `counter`：

```ts
return {
  name: "map_broadcast",
  values: { pending_units: pending, sent_frames_total: sent },
  kinds: { sent_frames_total: "counter" },
};
```

Gauge 使用 `tiangz_scene_custom_metric_gauge`，Counter 使用 `tiangz_scene_custom_metric_total`。不要根据字段名后缀猜类型，也不要把会回退或每帧重置的值标为 Counter。

玩家路由和副本恢复使用七组低基数指标：`location_directory`观察玩家路由与丢失地图回退，`actor_transfer_barrier`观察Gate迁移屏障，`gate_takeover`记录跨Gate接管，`actor_location_fence`记录旧epoch拒绝，`map_manager_lease`记录宿主租约和丢失副本，`map_instance_directory`记录动态路由续租与过期，`dynamic_map_fallback`记录安全地图回退结果。它们均不使用account、UnitId或connectionId标签。

进图链路新增两组低基数自定义指标。`map_entry`汇总MapHost请求、在途峰值、端到端耗时、ID分配、Player创建、Location注册/确认和MapReady发送；`map_broadcast`中的`player_entry_*`与`aoi_delta_*`记录Admission排队、Attach、初始Snapshot对象数、AOI Delta批次、接收者和逻辑实体投递量。指标只带Process、Scene、name和key，不得增加account、UnitId或connectionId标签。

Snapshot指标故意不在TS中二次protobuf编码，因此`player_entry_snapshot_items_total`表示权威对象条数，不表示字节。比较实际网络成本时，同时查看`tiangz_process_transport_write_bytes_total`和Gate的`tiangz_process_outbound_logical_bytes_total`；容量工具会在进图A/B报告中计算这些生命周期Counter的增量。

## 告警规则

`tools/observability/prometheus/rules/tiangz.yml` 已覆盖 Target down、Process 未就绪、Runtime 心跳过期、Rust 队列 70%/90%、背压、Inner RPC 失败、Gate接管失败、系统错误、缺 Handler、Update 跳帧、日志丢弃和 Handler P99 超预算。规则判定可在 Prometheus `/alerts` 查看。

本地开发Compose只计算规则，不启动Alertmanager。Linux生产测试包已经接入Alertmanager，具备分组、抑制、Resolved状态以及DBProxy、宿主机、PostgreSQL和Redis规则；默认接收器只在Alertmanager/Grafana内保留状态。向第三方发送通知时必须使用`alertmanager-webhook.yml + secrets/webhook-url`，URL不得写入Git、Compose或日志。最终通知渠道的账号、密钥和值班人归部署环境所有。

修改 Dashboard、Target 生成器或告警规则后执行：

```powershell
npm run verify:observability
```

该命令检查拆分/单进程 Target、Dashboard 生成漂移、面板 ID/refId、规则接线、Prometheus 指标格式、心跳语义、Histogram 结构和 Native Counter 单调性。安装 Docker 时，还应使用仓库固定的 Prometheus 镜像执行 `promtool check config`。

## Transport Backend 指标

`[process-metrics]` 同时输出：

- `transport_read_ops/read_frames/read_bytes`：累计 Backend 接收批次、拆出的逻辑帧和网络字节；
- `transport_write_ops/write_frames/write_bytes`：累计 Backend 发送批次、写出的逻辑帧和网络字节。

用 `read_frames / read_ops` 和 `write_frames / write_ops` 可以观察 Backend 的实际批量度。这里的 `op` 不是严格的系统调用计数；`read_exact` 或 `write_all` 内部仍可能执行多次 I/O。io_uring 的价值来自一个异步批次摊销多个逻辑帧，因此不能只比较消息吞吐；还应同时比较该比值、CPU、P95/P99、错误率与背压。

## Game.Update 与定时器指标

0.7 候选额外提供 Process Spawn 额度的四条 Prometheus 序列，只使用固定 `process` 标签：`tiangz_scene_tasks_in_flight`（包括已销毁 owner 的未完成任务）、`tiangz_scene_tasks_capacity`（4096）、`tiangz_scene_tasks_max_in_flight`（成功接受高水位）和 counter `tiangz_scene_tasks_rejected_total`（仅 Process 总额度拒绝，不含每 Scope 256 上限）。指标按既有观测周期发布；取消不提前减在途数，注册失败回滚且不增成功高水位。它们只描述 Spawn，不是所有 TS 任务或堆内存的指标，详见[容量验收](../history/v0.7/v0.7-scene-task-capacity.md)。

日志格式：

```text
[game-metrics] process=map1 fixed_update_ms=50 frame_count=... skipped_fixed_updates=... update_targets=... update_calls=... update_failures=... timers=... coroutine_lock_waiters=... coroutine_lock_timeouts=...
```

- `frame_count`：启动后执行的固定 Game.Update 帧数。
- `skipped_fixed_updates`：暂停或过载后因超过 `maxCatchUpSteps` 而主动跳过的旧帧数；稳定运行时应保持不变。
- `update_targets`：当前自动注册的 IUpdate Component 数。
- `update_calls/update_failures`：累计 Update 调用数和异常数。
- `timers`：当前存活游戏定时器数，可用于发现生命周期泄漏。
- `coroutine_lock_waiters`：当前等待Process内协程锁的调用数；持续增长通常表示热点业务键或持锁时间过长。
- `coroutine_lock_timeouts`：累计锁等待超时数；Prometheus名称为`tiangz_coroutine_lock_timeouts_total`。

## Map 移动广播指标

MapHost 每 5 秒随 Scene 快照输出每张地图的广播状态：

```text
[custom-metrics:map1] scene=map_1 type=MapHost name=map_broadcast timestamp_ms=... map_id=1 in_flight=1 pending_units=... coalesced_frames_total=...
```

移动广播采用每Gate single-flight：同一`descriptor + audience + Gate`同时最多执行一个发送，慢Gate不会阻塞其他Gate。广播在途期间产生的新状态进入该Gate待发区；同一个Unit多次更新只保留最终帧。被覆盖发布的Promise会以“由新状态接管”完成，不继续堆积到最终网络发送结束。

关键字段：

- `in_flight/in_flight_units`：当前是否有广播在途，以及该批包含的 Unit 数。
- `pending_units`：当前待发区中的 Unit 数。持续增长表示下行速度低于状态产生速度。
- `max_pending_units`：广播在途期间待发区的历史峰值，不包含能够立即发送的正常批次。
- `max_in_flight_units`：实际广播批次包含的 Unit 数历史峰值。
- `queued_frames_total`：进入广播调度器的原始移动帧数。
- `coalesced_frames_total`：被同一 Unit 更新覆盖的旧帧数；这是主动丢弃过时状态，不是网络丢包。
- `superseded_publishes_total`：待发latest版本被更新版本接管后提前完成的发布次数，用于识别慢Gate造成的Promise积压是否已经被覆盖吸收。
- `latest_capacity_rejections_total`：每Gate latest频道触发item、bytes或age上限的累计次数；必须保持为0，非0表示状态链路已经无法在有界时间内收敛。
- `sent_frames_total`：实际进入广播批次的最新状态数。
- `broadcasts_started_total/broadcasts_completed_total`：开始和完成的广播批次数。
- `broadcast_failures_total`：广播 Promise 失败数；失败不会停止后续批次。
- `last/max/total_duration_ms`：广播 Promise 从调用到完成的耗时。
- `last/max/total_queue_wait_ms`：一批状态从进入空待发区到真正开始广播的等待时间。

容量测试会把这些字段自动汇总到报告的“Map 广播 single-flight”表格。重点观察`pending`是否长期存在、`superseded/s`是否随Gate数出现拐点、capacity rejects是否为0，以及广播/排队尾延迟是否持续上升。

容量报告另以`map_broadcast.update_count_total`计算真正执行的Map业务Update/s，并与`tiangz_game_fixed_update_ms`、`tiangz_game_frame_count_total`和`tiangz_game_skipped_fixed_updates_total`并列展示。Map Update是同步回调；两种频率一起下降时应检查固定帧之前的Scene mailbox、V8 microtask和跳帧计数，不能用较低CPU解释为容量余量。

## NativeData 指标

使用 Rust 权威实体数据时，每 5 秒输出：

```text
[native-data-metrics] process=map1 scalar_gets=... scalar_sets=... batch_calls=... live_entities=... live_units=... encoded_frames=... encoded_items=... encoded_bytes=...
```

- `scalar_gets/scalar_sets`：TS 通过点状 fast op 访问 Rust Unit 数据的次数；热循环中持续偏高通常说明批量 API 可能更划算。该指标只观测，不限流、不拒绝调用，也不改变业务行为。
- `batch_calls`：NativeData 地图批量调用次数；Numeric 的 Owner/Combat/Static 三类策略在一次共享遍历中生成，但每类路由编码仍按自己的最终受众独立计数。
- `live_entities`：Rust generation Arena 中全部存活实体数，用于发现 Item 等非 Unit 实体泄漏。
- `live_units`：Rust Arena 中存活 Unit 数；玩家全部离开后应回到 0。
- `encoded_frames/encoded_items/encoded_bytes`：Rust 直接 protobuf 投影的帧数、Unit 数和唯一帧字节数；逻辑下行还要乘以收件人数。
- `tiangz_native_numeric_changes_total{numeric_type}`：该NumericType在Rust权威存储中的真实变化次数，不等于客户端发送次数。
- `tiangz_native_numeric_encoded_records_total{numeric_type}`：进入最终受众分组并编码的Numeric记录数；latest合并和发布频率都会降低它。
- `tiangz_native_numeric_recipient_deliveries_total{numeric_type}`：记录乘以最终收件人数后的逻辑投递次数，用于直接定位某个NumericType的AOI扇出。
- `tiangz_native_numeric_logical_bytes_total{numeric_type}`：不含Gate外壳的Numeric条目逻辑投递字节；与唯一编码字节不是同一口径。
- `connection_ingress.dropped_frames_after_disconnect_total`：控制队列中的Disconnect越过旧数据帧后，被EntryScene短期墓碑丢弃的残留客户端帧。少量值可出现在批量断线或压测清理阶段；持续增长则要检查客户端断线风暴和数据入口积压。
- 0.7 候选的 `connection_ingress.dropped_responses_after_disconnect_total` 是来源断开后未再排入出站队列的迟到响应计数；它不代表业务操作未执行或事务回滚。`connected_async_sources` 为仍连接且有异步入站等待的来源索引数，包含异步单向 Handler，不是全部在途任务数；断线移除索引，真实任务仍参与热更排空。`connection_id_cache_entries` 为连接 ID 编码缓存条目数。三者沿用 Scene 固定标签，不引入连接 ID 标签，见[迟到响应契约](../history/v0.7/v0.7-late-responses.md)。
- `tiangz_aoi_candidate_relations/tiangz_aoi_visible_relations`：空间候选关系与业务过滤后的最终可见关系，均为当前值 Gauge。
- `tiangz_aoi_lingering_relations`：仅因为已经 Enter、尚未越过 Detach 而继续保留的迟滞关系。它持续接近 `visible_relations` 时，表示地图正在承受密集人群跨 Grid 的迟滞维护压力。
- `tiangz_aoi_rejected_relations`：被阵营、隐身、位面等业务过滤器拒绝的空间关系。它是当前拒绝数量，不是累计过滤次数。

`lingering_relations` 高不等于错误，但其维护成本近似“跨 Grid 次数 × 附近候选人数”。分析 AOI 性能时必须同时观察 `tiangz_aoi_relocations_total`、Map CPU、Frame 队列深度和 Movement 分段耗时；不能只看可见人数。

## 链路耗时

日志格式：

```text
[latency:gate1] scene=gate_1 type=Gate name=protocol.handler msgcode=11001 count=10000 avg_ms=0.032 p50_ms=0.050 p95_ms=0.100 p99_ms=0.250 max_ms=1.200
```

当前采集项：

- `ingress.queue`：frame 进入 TS 入站队列后，到被 EntryScene 取出处理前的等待时间。
- `frame.total`：EntryScene 处理单个 frame 的总耗时，包含路由、协议、Handler、返回帧生成。
- `protocol.decode`：protobuf payload 解码耗时。
- `protocol.handler`：业务 Handler 耗时；异步 Handler 统计到 Promise 完成。
- `protocol.encode`：response protobuf 编码耗时。
- `scene.call.local`：同进程 EntryScene RPC 调用耗时。
- `scene.call.remote`：跨进程 EntryScene RPC 调用耗时，包含 Inner TCP 往返和目标处理。
- `scene.send.local`：同进程单向消息投递耗时。
- `scene.send.remote`：跨进程单向消息投递耗时。

`msgcode=-` 表示该指标不绑定单个协议号，例如入站队列等待。其他指标会尽量带上请求 `msgcode`，方便区分登录、移动、探针等消息。

### Prometheus 关键指标

- `tiangz_transport_inner_pending_calls`：内网 RPC 等待队列长度，持续上升说明跨进程调用比返回慢。
- `tiangz_transport_inner_overload_rejections`：内网 transport 队列满导致新调用被直接拒绝，说明需要提升 `process.observability.remoteTransportQueue` 或拆分热点进程。
- `tiangz_transport_inner_timed_out_calls`：跨进程调用超时，常见于目标进程阻塞或对端连接异常。
- `tiangz_transport_inner_disconnected_calls`：在链路断开时丢弃的调用数量，和 `disconnects` 联动可定位网络抖动。
- `tiangz_native_encoded_bytes_total`：Native snapshot 下发编码字节，通常比 TS 下发在高并发场景更直观体现下行压力。
- `tiangz_native_numeric_recipient_deliveries_total`：按`numeric_type`查看Numeric逻辑扇出；排查恢复类数值时应比较`rate(changes)`与`rate(recipient_deliveries)`，不要只看聚合`encoded_items`。
- Numeric 三类latest源共享脏字典遍历，但不共享待ACK结果；排查下行时如果某一类发送失败，只应看到该类dirty保留，不能把其他类的ACK当作清除依据。
- `tiangz_scene_latency_ms_bucket`：标准 Histogram bucket；Grafana 使用 `histogram_quantile()` 计算可聚合的 P50/P95/P99。
- `tiangz_game_config_info{data_fingerprint="..."}`：该 Process 当前生效的完整配置 manifest SHA-256，包含模块配置（2026-09-17 联合加载机制起，不再仅为宿主 server/client 数据哈希）。多 Process 可比较标签；Hotfix 的 `bundleVersion` 同时绑定代码与此配置身份，客户端版本需独立查询。
- `tiangz_game_config_reload_successes_total` / `tiangz_game_config_reload_failures_total`：配置数据在线切换成功和拒绝次数。
- `tiangz_game_config_commit_ms` / `tiangz_game_config_reload_total_ms`：最近一次成功切换在V8内提交和从收到命令到完成的总耗时。

## 使用方式

压测时先看客户端端到端 p95/p99，再对照服务端日志：

```text
客户端 p99 高，protocol.handler 不高，ingress.queue 高：TS mailbox 或入站队列拥塞。
客户端 p99 高，scene.call.remote 高：跨进程 Inner TCP 或目标进程处理慢。
protocol.decode/encode 高：protobuf 编解码或 payload 结构需要优化。
protocol.handler 高：业务 Handler 本身慢。
rust_queue/backpressure 高：Rust 到 V8 事件队列成为瓶颈。
slow_disconnects 增长：客户端下行消费慢或广播过量。
```

这些指标是第一版工程诊断口径。所有带 `_total` 的 NativeData 和 Runtime Counter 都是进程生命周期累计值，不会因 5 秒快照而清零；区间速率统一交给 Prometheus 的 `rate()`/`increase()` 计算。

## TypeScript CPU 火焰图

链路耗时只能回答“慢在哪个阶段”，CPU Profile 用来回答“哪个函数占 CPU”。Runtime 配置中开启 `process.debug` 后，可以通过 V8 Inspector 采样并生成 `.cpuprofile`。

采集火焰图时建议关闭 `process.observability.latency`，避免 `nowMs`、`LatencyRecorder.record`、直方图快照出现在热点里：

```powershell
npm run profile:ts -- --port 9231 --duration 30 --out perf/results/map_150.cpuprofile
```

推荐流程：

1. 使用带 sourcemap 的 bundle 构建，便于把热点定位回 TS 源码：

   ```powershell
   npm run build:debug
   cargo build --release --bin TiangZ
   target\release\TiangZ.exe configs/local/all-in-one.json
   ```

2. 另开终端启动 CPU 采样：

   ```powershell
   npm run profile:ts -- --port 9231 --duration 30 --out perf/results/all.cpuprofile
   ```

3. 第三个终端启动压测：

   ```powershell
   node dist/full_chain_load_test.cjs --host 127.0.0.1 --manager-port 7000 --players 150 --warmup 3 --duration 30 --move-rate 2
   ```

`.cpuprofile` 可以用 Chrome DevTools 的 Performance 面板加载，也可以用 <https://www.speedscope.app/> 打开。分析时先看 `Self Time` 高的函数；`Total Time` 高但 `Self Time` 低通常说明它只是调用链入口。

注意：

- CPU Profile 采样本身有开销，结果用于找热点，不作为正式吞吐指标。
- sourcemap/debug bundle 可能影响绝对性能；对比优化前后时保持同一构建模式。
- split 模式每个 Process 都需要单独 Inspector 端口和单独 `.cpuprofile`。

Process bridge 的累计计数包括 `inbound_frames`、`host_completions`、`disconnects`、`runtime_updates`、`runtime_events` 和 `max_runtime_batch`。当 Rust queue 有流量而 TS `processed` 不增长时，用这些值判断问题位于网络接收、completion 洪峰、V8 注入还是 TS mailbox；单向 Message 正常情况下不会增加 `host_completions`。

Host 入站字节批次指标为 `tiangz_process_host_event_batch_limit_bytes`（固定 64 MiB）、`tiangz_process_host_event_batch_max_bytes`（含头部的实际交付高水位，含停机 completion）和 `tiangz_process_host_event_batch_splits_total`（因字节不足提前结束批次的次数）。只有 Process 固定标签，不附加 connection/operation ID。拆批数不是拒绝数；增长表示字节上限先于事件数上限生效。它们不表示仍被 TS 视图引用的所有批次数量或 RSS。

`runtime_events / runtime_updates` 可近似观察实际批量度。该值过低且 CPU 偏高，通常表示 V8 update 调用太频繁；该值很高且 `ingress.queue`、客户端 p95/p99 上升，则说明批次或聚合窗口过大。调度模式和覆盖字段见“配置与协议参考”。

`[process-metrics]` 中的 `dropped_logs` 是当前进程控制台与文件非阻塞队列累计丢弃的日志行数。正常运行应保持为 0；持续增长说明日志生产速度超过输出能力，应降低日志级别、限制重复错误或提高采集端吞吐，不能改为阻塞游戏线程来掩盖问题。

外网长稳配置会用 target filter 阻止 `tiangz::metrics` 和 `tiangz::latency` 的周期累计摘要重复落入十份进程日志；这不会关闭 `/metrics` Histogram，也不会改变 latency/trace 的采样。容量与尾延迟以 Prometheus 14 天序列为准，文件日志保留业务事件、警告、错误和可关联的采样上下文。故障演练另把 systemd、容器、epoch、故障动作和最终对账复制到单轮证据目录，不能靠无限增长的运行时明细替代验收时间线。
