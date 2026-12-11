# 模块 Native 专用计算线程

2026-09-30：模块同步 Native op 不变。新增显式 `native.workers` 清单，每项声明 name、capacity（含运行中的任务）、maxInputBytes、maxOutputBytes。每项在一个 Process 中拥有一个专用 FIFO 线程；模块导出 `native_data::worker_<name>(String) -> Result<String, String>`，禁止访问 V8 或回调 TS。此阶段仅提供字符串粗粒度边界，不修改独立 Native 语言的语法。

生成的 Model facade 返回 Promise，并提供 stats 与不可逆 drain。**传统字符串 v1 入口（`op_native_worker_call`）**保留与既有模块 100% 兼容：超时或丢弃 Promise 不取消已准入计算，也不提前释放容量。过载、输入过大、停止接单显式拒绝；计算错误和 panic 返回失败，不能冒充业务结果。0.7整合时补齐错误输出边界：`maxOutputBytes`按UTF-8字节约束计算函数的成功字符串和业务错误字符串，超限替换为固定的宿主诊断；panic等固定诊断保持原分类，不携带超限原文。固定诊断有常量长度，不承诺小于每个业务输出配置。上限不限制计算函数内部内存。

## v0.8 二进制 v2 ABI、三态撤单与两级 RAII 预算

v0.8 在保留上述字符串 v1 入口的同时，在 `src/native_worker.rs` 新增二进制 v2 异步计算契约（`BinaryWorkerSpec`）：

- **Deno Host Ops**：
  - `op_native_worker_submit_binary(name, input: Uint8Array) -> TaskHandle`：同步准入并返回含 `{ hostInstanceId, workerId, slotIndex, slotGeneration }` 的句柄；句柄绑定的定长槽位在代次触达 `max_slot_generation`（默认 `u32::MAX`）时永久退役，杜绝旧句柄误取消新任务。
  - `op_native_worker_await_binary(handle) -> Promise<Uint8Array>`：等待并取回二进制响应帧（通过 `GuardedBinaryDelivery` 在 `ToV8::to_v8` 交付瞬间精准释放预算）。
  - `op_native_worker_cancel_binary(handle) -> "removed" | "requested" | "tooLate"`：发起三态撤单（`CancelAck`）。
  - `op_native_worker_release_binary(handle) -> boolean`：主动放弃句柄（若仍排队会触发撤单并立即归还交付预算）。
  - 共享 `op_native_worker_drain(name)`（不可逆停单并排空至线程退出）与 `op_native_worker_stats(name)`。
- **12 字节小端 v2 二进制帧（`BinaryFrameHeader`）**：
  - 布局：`[version: u16 LE (=2)][flags: u16 LE (0=request, 1=response)][op_id: u32 LE][payload_bytes: u32 LE][payload: payload_bytes B]`。
  - 解码器（`decode_frame` / `BinaryFrameReader`）强制校验版本号、请求/响应方向、`op_id` 匹配、乘法溢出与精确字节长度（拒绝截断或尾随字节）。
  - **22 字节黄金向量**（`opId = 7`、`count = 2`、`data = [0xAA, 0xBB]`）：
    ```text
    02 00 00 00 07 00 00 00 0A 00 00 00 02 00 00 00 02 00 00 00 AA BB
    ```
- **三态撤单语义（`CancelAck`）**：
  - `Removed`（`"removed"`）：目标任务尚在 FIFO 队列中（`Queued`）；在队列锁内摘链并结算槽位，锁外立即释放输入载荷与输入字节租约，**零执行**计算闭包并向等待者返回 `[CANCELLED]`。
  - `Requested`（`"requested"`）：目标任务已在 Worker 线程执行（`Running`）；仅置位共享协作取消标志（`WorkerContext::is_cancelled()`），业务计算在安全检查点检测到后可返回 `WorkerErrorCode::Cancelled`；宿主不强制杀线程。
  - `TooLate`（`"tooLate"`）：槽位已空闲/退役、已完成结算，或 `hostInstanceId`/`workerId`/`slotGeneration` 不匹配。
- **两级 RAII 预算与精确 per-worker 交付释放**：
  - 进程级默认共享预算 `ProcessBudgetConfig`：`max_in_flight_bytes = 64 MiB`、`max_pending_deliveries = 16384`（每条待交付结果另计 `DELIVERY_FIXED_OVERHEAD_BYTES = 64` 字节）；同时受各 Worker 自身 `max_in_flight_bytes` 与 `max_pending_deliveries` 约束。
  - **配置下界约束与后续校验**：显式配置二进制 Worker 预算时应满足 `max_in_flight_bytes >= max_input_bytes + max_output_bytes + 64`（`DELIVERY_FIXED_OVERHEAD_BYTES`），避免任务在持有输入租约时因 `max_output_bytes` 预留失败而直接以 `OutputTooLarge` 结算且零执行；启动期与生成期强制校验已作为非阻断后续项（P2-N1）登记于 [v0.8 演进验收证据](../testing/v0.8-evolution-verification-20261211.md)。
  - **输入预留**：V8 线程先校验长度并预留输入字节租约再复制字节；计算闭包消费完输入后立即释放输入租约（排队撤单则在摘链后锁外释放）。
  - **输出先预留后收缩**：运行计算闭包前先按 `max_output_bytes` 预留输出峰值额度（`try_reserve_output`）；若剩余预算不足，计算闭包**不会被调用**并直接返回 `[OUTPUT_TOO_LARGE]`。计算返回合法响应帧后立即调用 `OutputByteLease::shrink_to(output.len())` 退还差额；计算出错、超限或 panic 时由 RAII 立即归还全部预留。
  - **精确 per-worker 交付归还**：二进制结果经 `GuardedBinaryDelivery` 携带绑定具体 `worker_idx` 的 `DeliveredBudgetGuard`（内含 `DeliveryLease`、`OutputByteLease`、`UndeliveredToken`），字符串结果经 `GuardedTextDelivery` 携带 `UndeliveredToken`；两者均在 `ToV8::to_v8` 把值真正交付 V8 后（或运行时销毁 Drop 时）精确归还到原 Worker，消除了跨 Worker 交错完成时的 FIFO 配对错位。
- **无重叠在途分项（`PendingWorkBreakdown`）与不可逆 `drain`**：
  - `PendingWorkBreakdown` 严格拆分互斥的五项：`queued`（队列中）、`running`（执行中）、`awaiting_delivery`（已脱离计算槽但尚未交付 V8，由 `UndeliveredToken` RAII 计数）、`active_drains`（在途 `op_native_worker_drain`）与 `stopping_threads`（已关准入尚未退出的 OS 线程），不再对队列/交付重复计数。
  - `drain` 不可逆：先 `stop_admission()`，再按先注册通知后判零的方式等待 `pending == 0` 并等待 OS 线程退出。`JobGuard` 与 `WorkerExitGuard` 保证即便发生二次 panic 退栈也能排空剩余队列（回报 `[WORKER_TERMINATED]`/`[COMPUTATION_PANICKED]`）并唤醒宿主，防止热更或停机死等。

Runtime 拥有 worker 与在途计数；Hotfix 提交额外等待所有 Native 计算完成，停止时先关闭 Native 准入并继续驱动 Promise 直至排空。业务必须 await，不能用 detached Promise 绕过 Scene.Tasks；运行时计数仍覆盖请求超时后的计算。停机超时沿用宿主失败退出，不声称可以安全强制取消任意 Rust 函数。

模块名、worker 清单、Rust 源码进入已有 Native 构建指纹。worker 名称不能改变在线 Hotfix 身份。drain 只关闭指定 worker 的准入，不退出整个进程，但会影响同一 Process 中使用它的所有 Scene。独立多进程扩容仍通过 Scene RPC，框架不含战斗规则。

2026-10-08：worker 交出结果后会叫醒空闲的 Process 主循环，结果不再等到下一个 idle tick（见[异步结果唤醒](async-result-wake.md)）。计算函数运行在专用线程，不能读写 V8 线程的实体存储：实体存储是线程局部变量，在 worker 线程访问不会报错，而是看到一份空数据。输入须在 V8 线程用同步 op 序列化成字符串，await 回来后再在 V8 线程写回；写回前数据可能已被其他 Handler、固定帧或实体销毁改变，需检查句柄代次或版本，或只用于输入一次、结果一次的自包含计算。ordered mailbox 下等待期间该 Actor 的后续消息排队，V8 不阻塞但该 Actor 变慢。

每个 worker 是 Process 级资源；多个 Scene 共用同名 worker 时也共用容量与不可逆 drain，业务必须明确唯一所有者。交付计数依赖 Deno op metrics 的 V8 交付事件，Rust Future 完成不能释放屏障；宿主泵与微任务检查点后才允许提交。

下段验证属于0.6.5上游提交的历史证据，不证明整合后的0.7制品已通过。0.7保留拆分后的Process、健康指标与连接RAII边界，独立验证结果见[源码对齐](../history/v0.7/v0.7-merge-0.6.5.md)。

已验证：交付修复后的 `npm run verify:release` 完整矩阵 8/8（quick 32/32），Rust 123/123；另跑新加入矩阵的 `node tools/native_worker_lifecycle_self_test.mjs`，真实进程的活跃 worker 阻止 Hotfix 提交，释放后完成；停机先完成已接收计算再退出，worker-only 模块也真实编译通过。真实游戏单进程 8 份冻结报告、8 个并发计算、其他 Scene RPC、业务 drain/stop 和 Process 正常退出通过。提交 528203f 的 Windows/Linux verify（含新增生命周期用例和发布打包）、starter、security 均通过，CI 证据见 native-workers-ci.json；发布元数据只更新文档。没有运行容量长稳，不将这些测试称为生产吞吐验证。

生命周期夹具初次用 2.5 秒轮询判断 worker 准入，但宿主指标固定 5 秒采样，因此误判；清理关闭连接又暴露了夹具未立即接住 pending Promise 的问题。修正为 Rust 线程写入专用临时 started/done 标记，确认真正进入计算后才发送热更/停机；不改变生产采样间隔或屏障。三轮日志和首次失败保留在证据归档，最终输出为 native worker lifecycle passed。
