(function () {
  "use strict";

  // This plugin deliberately keeps a small, dependency-free copy of the
  // TiangZ design knowledge so the .cindy package is portable by itself.
  // All tools are read-only: they do not access the network or edit files.
  var DESIGN_RULES = [
    rule("model.export-shape", "真实Model导出", "按选定宿主真实加载规则检查导出值；冻结Set/Map仍非法，实例字段可用。声明桥只验证导出形状，不证明Native运算或进程启动。", "docs/patterns/development-validation.md"),
    rule("protocol.post-merge", "合并后检查协议", "合并协议分支后无论Git是否冲突，都在最终树运行宿主协议检查与声明SDK同步检查；不默改已发布编号、手编生成物或回收墓碑。", "docs/patterns/development-validation.md"),
    rule("persistence.no-change-identity", "无变化操作身份", "先原字节恢复pending，再遵守操作指纹和历史回执契约；值相同不等于操作相同。查询失败不当未提交，不强制每个no-op持久写入。", "docs/patterns/development-validation.md"),
    rule("persistence.domain-integration", "领域接入覆盖", "新增领域明确codec/加载/校验/规划/写入/回执/恢复/视图/副作用及不适用项，复用既有原子路径；登记完整不证明经济规则或幂等。", "docs/patterns/development-validation.md"),
    rule("validation.target-execution", "目标实际执行", "跨端推算共享参数，以真实权威样本驱动真实客户端；源测试、构建、目标运行分别报告。平台差异核对实际产物，未执行不算通过。", "docs/patterns/development-validation.md"),
    rule("ownership.single-owner", "唯一所有者", "每个运行时对象只有一个直接所有者，集合增删经过所有者Component。", "docs/patterns/ownership-and-entity.md"),
    rule("entity.actor-target", "Actor消息目标", "只有需要mailbox和网络寻址的Scene、Session、Unit成为Actor目标。", "docs/patterns/ownership-and-entity.md"),
    rule("entity.local-child", "本地子Entity", "有稳定身份和独立生命周期、但不接收网络消息的对象使用ChildEntity。", "docs/patterns/ownership-and-entity.md"),
    rule("entity.value-state", "值状态", "没有独立身份的数据使用字段、Map、数组、Set或Numeric。", "docs/patterns/ownership-and-entity.md"),
    rule("audience.self", "本人受众", "玩家私有状态只发送给拥有者连接。", "docs/patterns/audience.md"),
    rule("audience.party", "队伍受众", "只向符合业务条件的队伍成员发送必要摘要。", "docs/patterns/audience.md"),
    rule("audience.aoi", "AOI受众", "地图外观或战斗事实发送给当前AOI观察者。", "docs/patterns/audience.md"),
    rule("audience.global", "全局受众", "全服事件经过专门广播或订阅边界。", "docs/patterns/audience.md"),
    rule("sync.snapshot", "全量快照", "登录、重连、进入AOI时发送观察者有权看到的完整当前状态。", "docs/patterns/state-replication.md"),
    rule("sync.latest", "可覆盖状态", "连续变化只需最终值时使用Latest/Delta并在帧尾合并。", "docs/patterns/state-replication.md"),
    rule("sync.event", "不可覆盖事件", "每次发生都不可丢时使用Event立即可靠排队。", "docs/patterns/state-replication.md"),
    rule("sync.none", "无网络同步", "纯服务端过程不产生网络同步，结果由被修改领域自行同步。", "docs/patterns/state-replication.md"),
    rule("lifecycle.owner-cascade", "所有权级联", "所有者销毁时自动销毁子Entity、组件、Timer和Native handle。", "docs/patterns/lifecycle-and-persistence.md"),
    rule("lifecycle.active-instance", "活动实例", "只为当前存在且有行为的实例创建ChildEntity。", "docs/patterns/lifecycle-and-persistence.md"),
    rule("persistence.record", "持久化记录", "数据库记录与运行时Entity、协议Snapshot使用不同类型。", "docs/patterns/lifecycle-and-persistence.md"),
    rule("persistence.stable-id", "稳定持久化身份", "持久化业务ID和时间戳，不保存InstanceId或TimerId。", "docs/patterns/lifecycle-and-persistence.md"),
    rule("execution.update", "固定帧更新", "每个固定逻辑帧必须执行的连续逻辑使用Update。", "docs/patterns/timer-update-and-action.md"),
    rule("execution.timer", "稀疏Timer", "游戏业务禁止await时间（含短/零延迟、原生定时器和Promise绕过）；使用所有者方法名Timer，持久化任务与截止时间，恢复不重复扣费。DB/RPC结果等待仍允许。", "docs/patterns/timer-update-and-action.md"),
    rule("module.ownership", "模块归属", "TiangZ是宿主；SLG/MMORPG业务在Examples或外置模块。Model持有状态，Hotfix只放行为，Handler薄适配；不将业务塞回Core。依赖方向复用dependency ruleset 1，类型导入/别名也检查，动态未证明只给warning；Model走Core public，启动/生成ABI仅精确例外，公共模块API须声明直接依赖。路径按平台身份比较，生成锁和实际LSP另验。", "docs/ai/skill-development-contract.md"),
    rule("execution.pump-vs-update", "运行循环不是模拟帧", "按实际注册代码区分RPC、Timer、固定Update与出站队列；SLG不因框架存在帧尾队列就已经具备状态广播。", "docs/ai/skill-development-contract.md"),
    rule("protocol.inner-identity", "内外协议身份", "C协议不能用于Inner RPC，字段相同也需生成S descriptor；不关闭访问校验、不手改协议锁和SDK。", "docs/ai/business-development-manual.md"),
    rule("persistence.no-fallback", "数据库故障不降级", "IsHostDbProxyAvailable仅表示宿主桥存在，不表示进程配置或连接就绪；配置数据库后故障不可回退内存或重置资产。", "docs/ai/business-development-manual.md"),
    rule("persistence.unknown-result", "结果未知重试", "丢ACK保留原操作号与完整事务（含随机结果）重试；多记录一致性使用事务，批量保存不等于原子成功。", "docs/ai/skill-development-contract.md"),
    rule("persistence.operation-budget", "操作共享期限", "在当前SDK/Host已实现预算时，读取、迁移、编码、退避和同ID同字节重试共用期限；Promise.race不代表物理I/O取消，超时不代表写入回滚。", "docs/ai/skill-development-contract.md"),
    rule("lifecycle.in-flight-owner", "在途所有权", "Timer取消或owner销毁不代表异步回调结束；热更等待真实收敛，包括本地Actor和unordered Scene，不能只数网络/Spawn。Scene注销后仍跟踪未结束Spawn，真实完成主动释放；watchdog句柄绑定原服务，迟到清理不操作新Runtime同号资源。Spawn同步准入失败只撤回新record，不执行body，原异常保持；Timer注册成功后才一起发布owner/句柄和成功高水位，其他Scope不受影响。销毁立即终结未执行节点，在途调用到真实完成才归还。出队清槽、空闲池有界不等于任务/字节额度。移除句柄不代表Socket/任务释放，验收检查资源归位。", "docs/ai/skill-development-contract.md"),
    rule("lifecycle.spawn-capacity", "Spawn总量准入", "0.7候选保留每Scope256项，原ProcessHost合计最多4096项，超限同步SceneOverloaded。未开始、取消和owner销毁后的真实在途任务仍占额度；同步失败回滚、成功后才增高水位，迟到完成只归还原Host。不创建无限等待或自动重试；固定Process拒绝指标只统计总额度。不是全部mailbox、任意Promise或堆字节上限。", "docs/history/v0.7/v0.7-scene-task-capacity.md"),
    rule("lifecycle.actor-capacity", "Actor任务准入", "0.7候选每Actor最多4096、原ProcessHost合计16384项排队与真实运行调用，RPC/void、ordered/unordered共用；超限在执行前同步1011，先查Actor再查Process。销毁只释放未执行队列，运行任务直到实际结束归还原所有者。单向过载须保留类型/指标，网络关闭仍有效的原物理来源、本地同步准入返回错误；异步错误绑定原来源，不能关闭同号新连接。外壳不能误报坏包；部分批次仍观察已接受任务。send接受不等于最终送达，不自动重放。固定Process指标区分两级拒绝；不代表Scene mailbox或V8堆字节有界。", "docs/history/v0.7/v0.7-actor-mailbox-capacity.md"),
    rule("lifecycle.local-scene-capacity", "本地Scene准入", "0.7候选每EntryScene4096、原ProcessHost16384项本地call/send，排队与实际执行共计。先检查存活再查Scene/Process，公开call/send保留1011；busy void返回不是完成，配额挂实际节点。销毁只立即释放未执行项，旧异步完成只归还原所有者。网络入站/Disconnect/Host completion走各自路径，不能借本地额度释放或越过ordered顺序。Actor与Scene嵌套可同时占两类名额，不能相加冒充唯一请求数或堆字节预算。", "docs/history/v0.7/v0.7-local-scene-capacity.md"),
    rule("lifecycle.call-deadline", "调用期限资源", "本地RPC先预留当前isolate原生绝对期限，不占远程批次槽；到宿主刷新仍未完成才启动原生waiter。此前完成的调用同步关闭资源，已启动waiter真实退出后才返回；延后注册失败不能撤销已执行目标。保留旧参数/错误转换。调用超时不取消业务，mailbox名额、ordered顺序和热更仍等实际完成。内部期限不能替代游戏TimerSystem；停机需独立定义期限准入失败路径，不能因满额跳过stop。", "docs/history/v0.7/v0.7-host-deadlines.md"),
    rule("lifecycle.shutdown-deadline", "停机专用期限", "每isolate独立预留1个停机期限，不竞争普通调用或远程批次；并发stop共用清理和结果。快速结束同步关闭，已启动waiter真实退出后返回。创建异常仍执行/观察清理，双重失败均保留，异常回退由原Rust外层drain期限兜底。超时不等于业务取消，stop钩子的RPC仍走普通准入，专用资源不供游戏定时。", "docs/history/v0.7/v0.7-shutdown-deadline.md"),
    rule("lifecycle.deadline-handles", "期限句柄所有权", "内部期限由原isolate专属表持有，不消耗Deno通用编号；安全整数Number不可截断为uint32、持久化或跨isolate传递。编号不复用，普通与停机各自独立，耗尽明确拒绝并归还本次预留，不能回绕覆盖旧句柄。关闭/Runtime清理请求取消，实际waiter最后引用才归还。验证真实V8、超uint32/最后安全整数与Runtime清理，live归零不能证明编号长期安全。", "docs/history/v0.7/v0.7-deadline-handles.md"),
    rule("lifecycle.connection-response", "断线迟到响应", "来源断开而Scene仍存活时，原Promise按真实结束排空，但不能再排队迟到响应或回填连接ID缓存。等待绑定来源失效状态，不依赖短期墓碑寿命；最后释放核对状态身份，保留同号新等待和其他连接。未回包不代表业务或事务未执行，不自动重放事实；来源指标不冒充任务计数。", "docs/history/v0.7/v0.7-late-responses.md"),
    rule("routing.optional-directory", "按需逻辑目录", "已持有Actor地址时直接路由；LocationDirectory是可选逻辑所有者目录，不是地图坐标或MMORPG必装服务。MapHost/AOI留在领域模块。", "docs/design/capability-ownership.md"),
    rule("compatibility.package-identity", "独立版本身份", "框架0.7不改变各插件的版本序列；分别核对Core、VSIX、AI清单和宿主实际依赖，同名类型不能替代当前Host声明身份。", "docs/ai/skill-development-contract.md"),
    rule("validation.program-contracts", "共享类型契约", "生命周期/Timer/Hotfix使用共享Program ruleset 2与当前Host的TS API/Core/生成声明。Hotfix字段、构造和static禁令只认当前Core装饰器；同名业务函数不是证据，缺类型环境的稳定导入候选仅报未证明warning。模块Host按声明选Hotfix范围。默认参数接受undefined，动态warning只是未证明。普通tsc不自动接入；模块实时检查仅由受信任工作区的已保存声明选择Host worker，配置未保存或环境不可用须明确提示，不能替代生成锁和完整构建。", "docs/history/v0.7/v0.7-program-contracts.md"),
    rule("deployment.module-owned", "模块部署配置", "地图实例部署归MMORPG模块，经runtime.pack.json信封与模块校验；声明包漏实例或新旧显式值冲突必须失败，修改后重建重启。简单房间可直接连接Scene，无需Location/MapHost。", "docs/history/v0.7/v0.7-map-deployment.md"),
    rule("transport.budget-scope", "字节预算范围", "Writer与主动Inner Host共享出站额度，复制前预留、最后引用释放、排队不续期。入站额度仅覆盖已解码Rust帧及等待/热更延后，控制通知不占。KCP另限C缓存、ACK扩容峰值和输出引用，纯ACK满额度仍可回收；callback失败必须终结对应Session，不能静默丢可靠数据。按真实所有者验证，三项均不代表全进程、V8/TS mailbox或其他副本内存上限。", "docs/reference/transport-backend.md"),
    rule("transport.host-event-batch", "Host批次副本", "Rust向V8交付另限含头部64 MiB单批，复制前检查，满批先Update再续。控制/数据各最多暂存一条原事件，保留FIFO、ingress守卫和深度，退回恢复公平计数；数据积压/停机时完成通知继续流动。拆批不截断结果、不伪造业务过载，非法单事件复制前明确失败。单批上限不代表TS backing buffer总量、completion总量或RSS；需真实Process/V8证据。", "docs/history/v0.7/v0.7-host-event-batches.md"),
    rule("transport.host-operation-admission", "远程共享准入", "0.7候选call/send/sleep共用未提交65536项与含头64 MiB成本，业务帧遵循2..1048576字节格式。先检查再建路由/等待者，容量拒绝保留1011，只拒绝新项。回复名额跨提交保留；借用帧不得修改，flush发现长度变化只终结本项。排队、回复与原生包按各自所有权回收并用固定Process指标观测；send接受不等于可靠送达或允许重放，也不代表V8堆、全部远程在途或原生排队期限有界。", "docs/history/v0.7/v0.7-host-operation-admission.md"),
    rule("transport.remote-deadline", "远程排队期限", "接受已编码帧后用Host共享单调毫秒，采样时刻与剩余时间覆盖打包、复制、排队和实际传输，保留uint32转换与共享准入。未开始call/send到期不等网络槽，Host sleep不占网络槽，不能伤及其他接受项。物理传输持有原数据到实际结束；超时不撤回对端业务，控制背压/TS忙碌仍可延迟通知，不是严格实时保证。内部时钟不供游戏定时，桥接改变须重建重启。", "docs/history/v0.7/v0.7-remote-operation-deadlines.md"),
    rule("transport.native-scene-batches", "Native批次元数据", "每Process共享65536个Scene批次保留槽，复制/分配前整批准入，整批Future和容器销毁才归还；部分完成不提前减数，取消/失败释放原所有者。满额明确拒绝新批，完成通道保留背压，不丢旧完成或重放单向事实。区分槽/峰值/容量/拒绝批次，不能当活跃RPC、物理传输或RSS上限；本地/停机期限与入站控制独立。", "docs/history/v0.7/v0.7-native-scene-batches.md"),
    rule("transport.connection-identifiers", "连接编号宽度", "各backend共用原子入口分配1..u32::MAX，Process生命周期内不复用。最后合法号仍可传输，耗尽在登记/发布前明确失败并走既有endpoint监督，不能取低位、回绕或放宽Host/TS桥。KCP线上local_conn另有避碰，不等于Host编号已合法。有限边界测试不冒充海量连接或完整故障转移。", "docs/history/v0.7/v0.7-connection-id-admission.md"),
    rule("runtime.control-ingress", "控制入站所有权", "每Process共享65536项未开始Inner RPC/Disconnect，守卫从Native入队保留到实际V8/TS节点开始或销毁后单次确认；搬入忙碌mailbox不归还。RPC明确1011，断线在原连接清理中等待，completion/Shutdown不占额度。聚合确认先验证，只适用于数量槽；旧Model缺入口应启动失败，接收器/isolate退出回收原所有者，不能把数量称为TS字节或对象内存。", "docs/history/v0.7/v0.7-control-ingress.md"),
    rule("runtime.host-backing-store", "Host缓冲区存活", "原Process账本随整块Host packed Box安全转交V8，子视图仍持有整块，最后Native/V8引用或GC实际回收才减计数。观测不是总堆、泄漏证明或硬额度，不含业务复制/其他op，不能在请求完成或控制确认时提前释放。满额策略另行保证completion进展，不伪装已执行为未准入；生产不因指标强制GC，当前安全API不适用V8 sandbox。", "docs/history/v0.7/v0.7-host-backing-store.md"),
    rule("runtime.host-event-admission", "Host事件驻留准入", "数据/回复执行前预留，批次失败先回滚再拒绝，不执行其中任何项；已执行回复使用原预留交付，确定长度只缩减。守卫随混合批次直到最后Native/V8引用释放，GC未回收继续计费。Disconnect另有独立backing额度并沿用原清理期限；控制开始确认不是backing释放。新调用满额1011，不重放旧事实、不在打包时拒绝已执行结果、不强制GC。逻辑驻留不是RSS，截断文本也须释放原Native大容量。", "docs/history/v0.7/v0.7-host-event-budget.md"),
    rule("transport.io-uring-lifetime", "io-uring实际资源", "Future丢弃不等于内核I/O或FD释放。握手关闭守卫成功后转交writer，错误/取消shutdown，正常路径先排空；listener保留pending accept，收割连接不能遗弃它，停机在原总预算内shutdown并消费结果。真实超时Socket、恢复连接和控制通知堵塞须在listener仍活着时验证，计数归零、条件编译或ring创建不代替实际后端。", "docs/history/v0.7/v0.7-linux-native-validation.md"),
    rule("persistence.readonly-capacity", "只读容量观测", "dbproxy_capacity只读catalog/分区字节，可选服务器时间扫描有期限；未知估算、缺表与超时不报零，业务时间不授权TTL删除。Outbox消费inbox与投影同事务后ACK，短测不等于长稳。", "docs/ai/skill-development-contract.md"),
    rule("hotfix.atomic-config", "原子发布", "当前保持单Hotfix包与配置进程内原子切换，沿用帧间切换和主动暂停入口、默认3000ms窗口；超时恢复旧版。不是全Pod同时切换，也不保证任何30秒RPC都不超时；Model/协议/Native变化须重建重启。", "docs/design/typescript-hot-reload.md"),
    rule("sync.durable-fact", "事实与持久保证", "latest只覆盖可替代当前状态，抽卡/扣费/结算事实不能静默覆盖；可靠网络队列不等于持久exactly-once。", "docs/patterns/state-replication.md"),
    rule("validation.evidence", "证据与授权", "分别报告单测、假存储、真实RPC、真实DB恢复、UI和长稳；故障原因及复测留档，Rust重建前旧结果不能算给新版。矩阵每步有限期限并拥有进程树，超时/中止/未回收不是通过，中止后未运行记skipped。记录Cargo features及实际宿主身份；编译路径须重新编译复测，不能只靠缓存。故障/清库/长稳只在用户授权范围执行。", "docs/ai/business-development-manual.md"),
    rule("execution.coalesced-timer", "合并Timer", "同一所有者下大量定时对象使用最近到期Timer统一调度。", "docs/patterns/timer-update-and-action.md"),
    rule("execution.action-delegation", "Action领域委托", "Action修改哪个领域，就调用哪个领域能力并复用其同步机制。", "docs/patterns/timer-update-and-action.md"),
    rule("data.ts-default", "TypeScript优先", "普通业务状态和行为默认留在Model/Hotfix TypeScript。", "docs/patterns/data-placement.md"),
    rule("data.native-measure-first", "Native先测量", "只有实测收益支持时才把高频权威数据下沉Rust。", "docs/patterns/data-placement.md"),
    rule("data.coarse-op", "粗粒度Native操作", "TS与Rust之间使用粗粒度批处理，避免Update中逐对象逐字段往返。", "docs/patterns/data-placement.md"),
    rule("data.generated-boundary", "生成边界", "Native Ref、Rust Pool和FastOp由codegen生成，业务不手写桥代码。", "docs/patterns/data-placement.md")
  ];

  var RULES_BY_ID = Object.create(null);
  DESIGN_RULES.forEach(function (item) { RULES_BY_ID[item.id] = item; });

  var ARCHETYPE_KEYWORDS = {
    item: ["item", "道具", "背包", "装备"],
    buff: ["buff", "状态效果", "光环"],
    quest: ["quest", "任务", "主线", "支线"],
    achievement: ["achievement", "成就"],
    numeric: ["numeric", "数值", "属性", "血量"]
  };

  var ENVIRONMENT_REQUIREMENTS = {
    summary: "本工具不读取本机文件或网络，不宣称已经探测工作版本。按目标worktree的清单、锁和已安装依赖核对版本；框架0.7升级目标不是插件版本号。游戏示例在TiangZ-Examples；Docker用于需要的容器/存储验证，不是技能运行前提。",
    versionStatus: "not-probed",
    repositories: [
      {
        name: "TiangZ",
        url: "https://github.com/moulo1982Google/TiangZ.git",
        workingVersion: null,
        versionSources: ["Cargo.toml", "package.json", "Cargo.lock", "package-lock.json"],
        note: "读取用户选定worktree；本地候选依赖的通过结果不能冒充默认npm ci或发布标签验证。"
      },
      {
        name: "TiangZ Native Language",
        url: "https://github.com/moulo1982Google/tiangz-native-language.git",
        note: "以当前检出的package.json与扩展清单为准，Core与VS Code扩展可能分开记版本；从同一兼容源码构建，不声明未核验的最新发布版本。"
      },
      {
        name: "TiangZ Developer Tools",
        url: "https://github.com/moulo1982Google/tiangz-developer-tools.git",
        note: "分别核对Core/VSIX清单及宿主安装依赖；复用确定性CLI/LS规则，AI建议不替代编译和检查。"
      },
      {
        name: "TiangZ DBProxy",
        url: "https://github.com/moulo1982Google/TiangZ-DBProxy.git",
        workingPackageVersion: null,
        versionSources: ["Cargo.toml", "package.json", "sdk/typescript/src/index.ts"],
        note: "与所选TiangZ宿主实际依赖配套；发布tag、本地候选和工作分支分别记录，不能靠目录名推断兼容。"
      }
    ],
    prerequisites: {
      node: "TiangZ 主工程要求 Node.js 24.x；其他工具以各自 engines 为准",
      rust: "Rust 1.97.1；TiangZ 仓库的 rust-toolchain.toml 会固定该 toolchain，并要求 rustfmt/clippy",
      vscode: "VS Code 1.91 或更高版本（安装 Native Language 扩展时）",
      git: "用于下载 TiangZ、Native Language 和 DBProxy 源码",
      docker: "仅在启动本地 PostgreSQL/Redis/Prometheus/Grafana 或执行真实持久化/故障演练时需要 Docker Desktop"
    },
    dockerDecision: {
      designAssistant: false,
      nativeLanguageEditorAndCodegen: false,
      mainTiangzMemoryBackend: false,
      dbproxyPersistentLocalStack: true,
      dbproxyStorageAndFaultTests: true,
      explanation: "只做设计、语言解析、代码生成或不依赖外部数据库的 MemoryBackend 开发时可以不装 Docker。要验证 DBProxy 的 PostgreSQL、Redis、AOF、缓存修复、Outbox 或重启恢复时需要 Docker。"
    },
    setupCommands: {
      nativeLanguage: [
        "git clone https://github.com/moulo1982Google/tiangz-native-language.git",
        "cd tiangz-native-language",
        "npm install",
        "npm run check",
        "npm run package:extension"
      ],
      mainTiangzWithoutDocker: [
        "cd TiangZ",
        "npm install",
        "npm run build",
        "# 游戏启动改用TiangZ-Examples目标包README，主工程不再自带示例all-in-one配置"
      ],
      dbproxyWithDocker: [
        "cd TiangZ-DBProxy",
        "docker compose --env-file deploy/local/.env -f deploy/local/docker-compose.yml up -d",
        "powershell -ExecutionPolicy Bypass -File tools/run_local.ps1"
      ]
    },
    cautions: [
      "不要为了安装 Native Language 扩展而先安装 Docker。",
      "DBProxy 的 down -v 会删除本地开发数据卷，必须由用户明确确认后才能执行。",
      "本地默认数据库、Redis 凭据和 DBProxy token 只适用于回环开发，不能复制到生产环境。",
      "版本信息来自仓库当前开发状态；正式发布前应重新检查 tag、CHANGELOG 和 toolchain 文件。"
    ],
    sourceEvidence: [
      "TiangZ/README.md",
      "TiangZ/rust-toolchain.toml",
      "tiangz-native-language/README.md",
      "tiangz-native-language/package.json",
      "tiangz-native-language/CHANGELOG.md",
      "TiangZ-DBProxy/deploy/local/README.md"
    ]
  };

  function rule(id, title, recommendation, document) {
    return { id: id, title: title, recommendation: recommendation, document: document };
  }

  function inferSystemArchetype(text) {
    var normalized = String(text || "").toLocaleLowerCase();
    var names = Object.keys(ARCHETYPE_KEYWORDS);
    for (var i = 0; i < names.length; i += 1) {
      var archetype = names[i];
      var keywords = ARCHETYPE_KEYWORDS[archetype];
      for (var j = 0; j < keywords.length; j += 1) {
        if (normalized.indexOf(keywords[j]) >= 0) return archetype;
      }
    }
    return "custom";
  }

  function recommendSystemDesign(request) {
    var result;
    switch (request.archetype) {
      case "item": result = itemRecommendation(request.name); break;
      case "buff": result = buffRecommendation(request.name); break;
      case "quest": result = questRecommendation(request.name); break;
      case "achievement": result = achievementRecommendation(request.name); break;
      case "numeric": result = numericRecommendation(request.name); break;
      case "custom": result = customRecommendation(request); break;
      default: throw new Error("archetype 必须是 item、buff、quest、achievement、numeric 或 custom");
    }
    result.ruleIds = unique(result.ruleIds.concat(["model.export-shape", "protocol.post-merge", "validation.target-execution"],
      request.persistent === false ? [] : ["persistence.no-change-identity", "persistence.domain-integration"]));
    result.documents = unique(result.ruleIds.map(function (id) { return RULES_BY_ID[id].document; }));
    return result;
  }

  function formatDesignRecommendation(result) {
    var lines = ["# " + result.title, "", result.summary, "", "## 核心决定", ""];
    result.decisions.forEach(function (item) {
      lines.push("- **" + item.label + "**：" + item.value + "。" + item.reason);
    });
    lines.push("", "## 生命周期", "");
    result.lifecycle.forEach(function (item, index) { lines.push((index + 1) + ". " + item); });
    lines.push("", "## 同步与受众", "");
    result.synchronization.forEach(function (item) { lines.push("- " + item); });
    lines.push("", "## 推荐落点", "");
    result.implementation.forEach(function (item) { lines.push("- " + item); });
    lines.push("", "## 避免", "");
    result.avoid.forEach(function (item) { lines.push("- " + item); });
    lines.push("", "## 依据", "");
    result.ruleIds.forEach(function (id) {
      var item = RULES_BY_ID[id];
      if (item) lines.push("- `" + item.id + "`：" + item.recommendation);
    });
    lines.push("", "相关文档（相对 TiangZ 文档目录）：");
    result.documents.forEach(function (document) { lines.push("- " + document); });
    return lines.join("\n");
  }

  function itemRecommendation(name) {
    return recommendation("item", name || "Item系统", "道具是玩家拥有的独立实例；集合变化由ItemComponent协调，单件道具规则留在Item。", [
      decision("所有者", "PlayerUnit.ItemComponent", "背包是玩家聚合边界。"),
      decision("运行时对象", "Item ChildEntity", "道具有稳定ItemId和独立创建、销毁、强化等生命周期。"),
      decision("默认受众", "Self", "库存默认是玩家私有数据。"),
      decision("同步", "Snapshot + Event", "登录发送快照，使用、获得、删除等事实不可覆盖。"),
      decision("数据位置", "先TypeScript；有实测批处理收益时使用Native", "ChildEntity不自动意味着Rust下沉。")
    ], [
      "创建或加载时由ItemComponent.AddChild创建Item。",
      "使用、拆分、合并和转移由ItemComponent统一校验。",
      "删除时RemoveChild，Core级联释放Timer与Native handle。"
    ], [
      "登录或重连向本人发送背包Snapshot。",
      "获得、消耗、删除和交易结果使用不可覆盖Event。",
      "装备外观若对他人可见，由外观系统向AOI广播，不公开完整背包。"
    ], [
      "Model定义Item、ItemComponent和稳定字段。",
      "Hotfix的ItemSystem实现单件规则，ItemComponentSystem实现集合规则。",
      "Handler只做协议适配并调用ItemComponent领域方法。"
    ], [
      "公开可变Map或NativeItemRef给Handler。",
      "把每件道具做成Actor或网络消息目标。",
      "因为当前Item样例使用Native就让所有道具系统强制下沉Rust。"
    ], ["ownership.single-owner", "entity.local-child", "audience.self", "sync.snapshot", "sync.event", "data.native-measure-first"]);
  }

  function buffRecommendation(name) {
    return recommendation("buff", name || "Buff系统", "Buff是Unit拥有的本地生命周期实例；创建和删除广播，Tick只执行Action。", [
      decision("所有者", "Unit.BuffComponent", "玩家、怪物和NPC使用同一Buff组合能力。"),
      decision("运行时对象", "Buff ChildEntity", "每个Buff有来源、层数、起止时间和独立生命周期，但不需要mailbox。"),
      decision("默认受众", "AOI", "Buff图标和可见战斗状态通常需要周围观察者知道。"),
      decision("同步", "BuffAdded/BuffRemoved Event + Unit Snapshot", "Buff本身不是每Tick变化的复制状态。"),
      decision("Tick", "执行Action，不广播Buff", "Numeric、Move等结果由对应领域已有机制同步。")
    ], [
      "AddChild创建Buff并向当前AOI发送BuffAdded。",
      "Timer到点调用Buff Action；大量Buff由BuffComponent合并调度。",
      "到期、驱散或覆盖时RemoveChild并发送BuffRemoved。"
    ], [
      "观察者进入AOI时，Buff列表随Unit整体Snapshot发送。",
      "观察者离开AOI时只删除Unit，不逐个发送BuffRemoved。",
      "Buff Tick不产生Buff dirty或剩余时间Delta。"
    ], [
      "Model定义Buff、BuffComponent和持久化字段。",
      "Hotfix实现Buff Action与BuffComponent集合规则。",
      "客户端根据开始/结束时间自行显示剩余时间。"
    ], [
      "每Tick广播Buff剩余时间。",
      "扫描EntityRoot收集Buff。",
      "因为Buff对AOI可见就给每个Buff创建mailbox。"
    ], ["ownership.single-owner", "entity.local-child", "audience.aoi", "sync.event", "sync.snapshot", "sync.none", "execution.action-delegation", "execution.coalesced-timer"]);
  }

  function questRecommendation(name) {
    return recommendation("quest", name || "Quest系统", "QuestComponent只持有进行中Quest；完成后删除实例并记录稳定配置ID。", [
      decision("所有者", "PlayerUnit.QuestComponent", "任务状态属于玩家聚合。"),
      decision("运行时对象", "Active Quest ChildEntity", "只有进行中的任务具有进度和生命周期。"),
      decision("完成记录", "Set/Bitmap<QuestConfigId>", "历史完成事实不需要保留运行时Entity。"),
      decision("默认受众", "Self；共享任务可选Party", "任务默认私有，队友只需要共享摘要。"),
      decision("同步", "本人进度通知 + 登录Snapshot + Party摘要", "任务变化低频，不需要通用dirty mask。")
    ], [
      "QuestComponent初始可以没有Quest子Entity。",
      "接受任务时AddChild创建活动Quest。",
      "完成时统一结算奖励、记录配置ID、RemoveChild并发送完成通知。",
      "放弃任务只RemoveChild，不写入完成集合。"
    ], [
      "进度变化默认只通知任务拥有者。",
      "共享任务只向附近Party成员发送必要摘要。",
      "队友进入AOI时，共享摘要可随Unit整体Snapshot发送；普通观察者不包含Quest。",
      "离开AOI时只删除Unit。"
    ], [
      "不可重复任务可用配置ID作为Quest Id。",
      "允许并存的重复任务使用独立实例ID，并单独保存configId。",
      "登录或重连向本人发送活动任务和已完成摘要。"
    ], [
      "为每个历史已完成任务保留空Quest Entity。",
      "把完整Quest广播给地图AOI或所有队友。",
      "在Handler中分别修改奖励、完成集合和活动Quest，破坏领域原子性。"
    ], ["ownership.single-owner", "entity.local-child", "lifecycle.active-instance", "persistence.stable-id", "audience.self", "audience.party", "sync.snapshot", "sync.event"]);
  }

  function achievementRecommendation(name) {
    return recommendation("achievement", name || "Achievement系统", "AchievementComponent拥有活动进度；是否创建ChildEntity取决于是否存在独立实例生命周期。", [
      decision("所有者", "PlayerUnit.AchievementComponent", "成就进度是玩家私有状态。"),
      decision("对象形态", "默认Map状态；复杂活动成就使用ChildEntity", "大量静态配置进度不应无条件创建对象。"),
      decision("默认受众", "Self", "他人通常只看展示栏摘要。"),
      decision("同步", "登录Snapshot + 进度/完成通知", "完成事实不可丢，普通进度可按业务节流。")
    ], [
      "首次产生进度时创建状态或活动实例。",
      "完成时记录配置ID和完成时间，并清理不再需要的活动实例。",
      "展示栏从已完成记录选择摘要，不泄漏完整进度。"
    ], [
      "本人收到进度和完成通知。",
      "公开展示只同步选中的成就摘要。"
    ], [
      "先使用TypeScript Map/Set；只有独立计时、重复实例等需求时使用ChildEntity。",
      "完成历史保存稳定配置ID和时间戳。"
    ], [
      "为配置表中的每个成就预创建Entity。",
      "向AOI广播玩家完整成就集合。"
    ], ["ownership.single-owner", "entity.value-state", "entity.local-child", "audience.self", "sync.snapshot", "sync.event", "data.ts-default"]);
  }

  function numericRecommendation(name) {
    return recommendation("numeric", name || "Numeric系统", "Numeric是Unit上的整数键值状态，不为每个数值创建Entity。", [
      decision("所有者", "Unit.NumericComponent", "属性共同组成Unit权威数值状态。"),
      decision("对象形态", "NumericType -> number字典", "数值没有独立身份和生命周期。"),
      decision("同步", "dirty latest + FrameFlush", "同帧多次修改只需要最终值。"),
      decision("受众", "由Numeric类型决定Self或AOI", "私有货币与公开HP不能使用同一固定受众。")
    ], [
      "Unit创建时挂载NumericComponent。",
      "领域Action通过Numeric API修改值并自动置dirty。",
      "帧尾按NumericType合并并在成功排队后Ack。"
    ], [
      "登录和进入视野发送观察者有权看到的Snapshot。",
      "变化使用latest Delta，不为每次加减发送Event。"
    ], [
      "使用稳定整数NumericType。",
      "公开与私有Numeric在生成Audience时过滤。"
    ], [
      "每个属性创建一个Entity。",
      "同帧每次加减都立即广播。"
    ], ["entity.value-state", "sync.latest", "sync.snapshot", "data.native-measure-first"]);
  }

  function customRecommendation(request) {
    var owner = request.owner || "player";
    var identity = request.independentIdentity === true;
    var lifecycle = request.independentLifecycle === undefined ? identity : request.independentLifecycle === true;
    var networkTarget = request.networkTarget === true;
    var audiences = unique(request.audiences && request.audiences.length ? request.audiences : ["self"]);
    var semantics = request.changeSemantics || "event";
    var frequency = request.changeFrequency || "low";
    var rules = ["ownership.single-owner", "data.ts-default"];
    var objectShape = networkTarget
      ? "Scene、Session或Unit中的一种明确Actor目标"
      : identity && lifecycle
        ? "所属Component下的ChildEntity"
        : "所属Component内部字段、Map、数组或Set";
    rules.push(networkTarget ? "entity.actor-target" : identity && lifecycle ? "entity.local-child" : "entity.value-state");
    audiences.forEach(function (audience) { if (audience !== "none") rules.push("audience." + audience); });
    rules.push("sync." + semantics);
    return recommendation("custom", request.name || "自定义业务系统", "这是根据当前答案生成的初步设计；业务事实不明确时应先确认所有权和受众，再生成代码。", [
      decision("所有者", ownerLabel(owner), "所有状态变化必须从一个明确聚合边界进入。"),
      decision("对象形态", objectShape, networkTarget ? "该对象需要独立消息串行与寻址。" : identity && lifecycle ? "它有独立身份和生命周期但不需要网络路由。" : "它不需要额外Entity身份。"),
      decision("变化语义", semanticsLabel(semantics), "由连续变化能否覆盖决定。"),
      decision("频率", frequencyLabel(frequency), "频率用于决定是否帧尾合并和是否值得性能测量。"),
      decision("持久化", request.persistent === false ? "不持久化" : "保存稳定业务字段", "绝不保存InstanceId和TimerId。")
    ], [
      "由所有者创建和删除状态。",
      lifecycle ? "所有者销毁时级联清理对象、Timer和句柄。" : "状态随所属Component生命周期存在。",
      request.persistent === false ? "重启后从业务默认值重建。" : "加载持久化记录后重建运行时对象。"
    ], synchronizationFor(audiences, semantics), [
      "Model保存稳定类型、字段和所有权结构。",
      "Hotfix保存Handler、流程编排和领域方法。",
      frequency === "high" ? "先建立业务基准，再决定是否使用Native或Rust批处理。" : "默认留在TypeScript，不提前下沉Rust。"
    ], [
      "没有明确受众就广播给AOI或全服。",
      "仅因为对象有多个实例就给它创建mailbox。",
      "绕过所有者Component直接修改集合。"
    ], unique(rules));
  }

  function decision(label, value, reason) {
    return { label: label, value: value, reason: reason };
  }

  function recommendation(archetype, title, summary, decisions, lifecycle, synchronization, implementation, avoid, ruleIds) {
    var documents = unique(ruleIds.map(function (id) { return RULES_BY_ID[id] && RULES_BY_ID[id].document; }).filter(Boolean));
    return {
      version: 1,
      archetype: archetype,
      title: title,
      summary: summary,
      decisions: decisions,
      lifecycle: lifecycle,
      synchronization: synchronization,
      implementation: implementation,
      avoid: avoid,
      ruleIds: unique(ruleIds),
      documents: documents
    };
  }

  function ownerLabel(owner) {
    return ({
      player: "PlayerUnit上的业务Component",
      map: "MapScene上的业务Component",
      scene: "EntryScene上的业务Component",
      session: "Session上的连接Component"
    })[owner] || "明确的业务聚合Component";
  }

  function semanticsLabel(value) {
    return ({ none: "不产生网络同步", latest: "可覆盖Latest/Delta", event: "不可覆盖Event" })[value] || "不可覆盖Event";
  }

  function frequencyLabel(value) {
    return ({ low: "低频，直接领域通知", medium: "中频，按语义决定合并", high: "高频，必须建立基准并批处理" })[value] || "低频，直接领域通知";
  }

  function synchronizationFor(audiences, semantics) {
    if (semantics === "none" || audiences.indexOf("none") >= 0) {
      return ["该过程不直接产生网络同步；由被修改领域自行决定。"];
    }
    var labels = { self: "本人", party: "队伍", aoi: "AOI", global: "全局", none: "无" };
    var audienceText = audiences.map(function (item) { return labels[item] || item; }).join("、");
    return [
      "变化发送给：" + audienceText + "。",
      semantics === "latest" ? "同一key连续变化在帧尾合并，只发送最终状态。" : "每次变化都是不可覆盖事实，使用Event可靠排队。",
      "登录、重连或新观察关系建立时，按权限提供Snapshot。"
    ];
  }

  function unique(values) {
    return values.filter(function (value, index) { return values.indexOf(value) === index; });
  }

  function objectArgs(msg) {
    var args = msg && (msg.args || msg.arguments || {});
    if (typeof args === "string") {
      try { args = JSON.parse(args); } catch (_) { throw new Error("工具参数不是有效 JSON"); }
    }
    if (!args || typeof args !== "object" || Array.isArray(args)) throw new Error("工具参数必须是对象");
    return args;
  }

  function requiredText(args, key) {
    if (typeof args[key] !== "string" || !args[key].trim()) throw new Error(key + " 必须是非空字符串");
    return args[key].trim();
  }

  function validateRecommendationArgs(args) {
    var archetypes = ["item", "buff", "quest", "achievement", "numeric", "custom"];
    if (typeof args.archetype !== "string" || archetypes.indexOf(args.archetype) < 0) {
      throw new Error("archetype 必须是 item、buff、quest、achievement、numeric 或 custom");
    }
    if (args.owner !== undefined && ["player", "map", "scene", "session"].indexOf(args.owner) < 0) {
      throw new Error("owner 必须是 player、map、scene 或 session");
    }
    if (args.audiences !== undefined) {
      if (!Array.isArray(args.audiences)) throw new Error("audiences 必须是数组");
      var audienceValues = ["self", "party", "aoi", "global", "none"];
      args.audiences.forEach(function (item) {
        if (audienceValues.indexOf(item) < 0) throw new Error("audiences 包含未知受众：" + item);
      });
    }
    if (args.changeSemantics !== undefined && ["none", "latest", "event"].indexOf(args.changeSemantics) < 0) {
      throw new Error("changeSemantics 必须是 none、latest 或 event");
    }
    if (args.changeFrequency !== undefined && ["low", "medium", "high"].indexOf(args.changeFrequency) < 0) {
      throw new Error("changeFrequency 必须是 low、medium 或 high");
    }
    ["independentIdentity", "independentLifecycle", "networkTarget", "persistent"].forEach(function (key) {
      if (args[key] !== undefined && typeof args[key] !== "boolean") throw new Error(key + " 必须是布尔值");
    });
    return args;
  }

  function dispatch(tool, args) {
    if (tool === "list_design_rules") {
      return { count: DESIGN_RULES.length, rules: DESIGN_RULES };
    }
    if (tool === "get_environment_requirements") {
      return ENVIRONMENT_REQUIREMENTS;
    }
    if (tool === "infer_system_archetype") {
      var text = requiredText(args, "text");
      return { text: text, archetype: inferSystemArchetype(text) };
    }
    if (tool === "recommend_system_design") {
      var request = validateRecommendationArgs(args);
      var result = recommendSystemDesign(request);
      return { recommendation: result, markdown: formatDesignRecommendation(result) };
    }
    throw new Error("未知工具：" + tool);
  }

  cindy.onHostMessage(async function (msg) {
    if (!msg || msg.type !== "tool-call") return;
    try {
      var result = dispatch(msg.tool, objectArgs(msg));
      await cindy.send({ type: "tool-result", callId: msg.callId, ok: true, result: result });
    } catch (error) {
      await cindy.send({
        type: "tool-result",
        callId: msg.callId,
        ok: false,
        error: error && error.message ? error.message : String(error)
      });
    }
  });
})();
