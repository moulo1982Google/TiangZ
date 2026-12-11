import type { MaybePromise } from "../async";
import { Singleton, SingletonRegistry } from "./Singleton";
import { TimeSystem } from "./TimeSystem";
import { CoreLogger } from "../logging/Logger";
import {
  InstanceIdSystem,
  type TimerId,
} from "./IdSystem";

export type TimerCallback = () => MaybePromise<void>;
export type { TimerId } from "./IdSystem";

export type TimerCancelReason =
  | "manual"
  | "replaced"
  | "owner-disposed"
  | "process-stopped"
  | (string & {});

export interface TimerCancelledContext {
  readonly timerId: TimerId;
  readonly reason: TimerCancelReason;
  readonly cancelledAt: number;
}

export interface TimerOptions {
  readonly onCancelled?: (context: TimerCancelledContext) => MaybePromise<void>;
}

interface TimerEntry {
  id: TimerId;
  dueTime: number;
  intervalMs: number;
  callback?: TimerCallback;
  onCancelled?: (context: TimerCancelledContext) => MaybePromise<void>;
  heapIndex: number;
}

export class TimerSystem extends Singleton {
  /** 运行时引导已安装定时器服务时返回实例。 / Returns the process timer service after runtime bootstrap installs it. */
  static TryGetInstance(): TimerSystem | undefined {
    return SingletonRegistry.TryGet(TimerSystem);
  }

  private readonly timers = new Map<TimerId, TimerEntry>();
  private readonly heap: TimerEntry[] = [];
  private inFlightCount = 0;

  static get Instance(): TimerSystem {
    return SingletonRegistry.Get(TimerSystem);
  }

  /**
   * 返回当前服务器Unix毫秒时间；适合协议时间戳、活动截止时间和日志，不用于驱动游戏Tick。
   * Returns the current server Unix time in milliseconds for protocol timestamps,
   * persisted deadlines, and logs; do not use it to drive game ticks.
   */
  static ServerTime(): number {
    return TimeSystem.Instance.ServerNow;
  }

  /** 添加一次性游戏时间定时器；零延迟表示下一次定时器 Update，不会重入执行。 / Adds a one-shot game-time timer; zero delay means the next timer update, not reentrant execution. */
  NewOnceTimer(
    delayMs: number,
    callback: TimerCallback,
    options: TimerOptions = {},
  ): TimerId {
    return this.add(delayMs, 0, callback, options);
  }

  /** 添加固定间隔游戏定时器；跳过错过的重复次数，避免回调风暴。 / Adds a fixed-interval game timer and skips missed repetitions instead of producing a callback storm. */
  NewRepeatedTimer(
    intervalMs: number,
    callback: TimerCallback,
    options: TimerOptions = {},
  ): TimerId {
    if (!Number.isFinite(intervalMs) || intervalMs <= 0) {
      throw new Error(`timer interval must be greater than 0: ${intervalMs}`);
    }
    return this.add(intervalMs, intervalMs, callback, options);
  }

  /**
   * 立即把活动Timer标记为取消、从最小堆物理摘除，并至多投递一次取消通知。
   * 对Actor所有者而言，通知仍需经过其mailbox；立即指状态切换与堆摘除不等待原到期时间。
   *
   * Immediately marks an active timer as cancelled, physically removes it from
   * the min-heap, and emits at most one cancellation notification. Actor-owned
   * notifications still enter the mailbox; immediate refers to state transition
   * and heap removal rather than bypassing order.
   */
  Cancel(
    timerId: TimerId,
    reason: TimerCancelReason = "manual",
    notify = true,
  ): boolean {
    const timer = this.timers.get(timerId);
    if (!timer) return false;
    this.timers.delete(timerId);
    if (timer.heapIndex >= 0) {
      removeAt(this.heap, timer.heapIndex);
    }
    const id = timer.id;
    const onCancelled = notify ? timer.onCancelled : undefined;
    timer.callback = undefined;
    timer.onCancelled = undefined;
    if (onCancelled) {
      this.invokeCancellation(id, onCancelled, reason);
    }
    return true;
  }

  /** 返回按游戏时间完成的 Promise；不可用于墙钟 I/O 超时。 / Returns a Promise completed by game time; do not use it for wall-clock I/O deadlines. */
  WaitAsync(delayMs: number): Promise<void> {
    return new Promise((resolve) => {
      this.NewOnceTimer(delayMs, resolve);
    });
  }

  get Count(): number {
    return this.timers.size;
  }

  /** 返回已触发但尚未完成的回调数，包括排队中的 Actor 回调和取消通知；销毁所有者不提前释放。 / Counts triggered callbacks until settlement, including queued Actor callbacks and cancellation notifications; owner disposal does not release them early. */
  get InFlightCount(): number {
    return this.inFlightCount;
  }

  __update(now: number): void {
    // 先冻结本轮到期集合；回调中新建的 Timer 留给下一轮，且不会挡住原有到期项。
    // Freeze due candidates before invoking callbacks so new timers wait for the next update.
    const due: TimerEntry[] = [];
    while (this.heap.length > 0) {
      const timer = this.heap[0];
      if (timer.dueTime > now) break;
      this.pop();
      if (this.timers.get(timer.id) === timer) due.push(timer);
    }
    for (const timer of due) {
      if (this.timers.get(timer.id) !== timer) continue;

      const timerId = timer.id;
      const callback = timer.callback;
      if (timer.intervalMs === 0) {
        this.timers.delete(timerId);
        timer.callback = undefined;
        timer.onCancelled = undefined;
      }
      if (callback) {
        this.invoke(timerId, callback);
      }

      if (timer.intervalMs > 0 && this.timers.get(timerId) === timer) {
        const missed = Math.floor(Math.max(0, now - timer.dueTime) / timer.intervalMs);
        timer.dueTime += (missed + 1) * timer.intervalMs;
        // 浮点减法可能把整周期低估为 8.999…；仍需保证下次触发严格晚于本轮。
        // Floating-point subtraction can undercount whole periods; keep the next deadline after this update.
        if (timer.dueTime <= now) timer.dueTime += timer.intervalMs;
        this.push(timer);
      }
    }
  }

  protected override OnDestroy(): void {
    for (const timer of this.timers.values()) {
      timer.heapIndex = -1;
      timer.callback = undefined;
      timer.onCancelled = undefined;
    }
    for (const timer of this.heap) {
      timer.heapIndex = -1;
      timer.callback = undefined;
      timer.onCancelled = undefined;
    }
    this.timers.clear();
    this.heap.length = 0;
  }

  private add(
    delayMs: number,
    intervalMs: number,
    callback: TimerCallback,
    options: TimerOptions,
  ): TimerId {
    if (!Number.isFinite(delayMs) || delayMs < 0) {
      throw new Error(`timer delay must not be negative: ${delayMs}`);
    }
    if (typeof callback !== "function") throw new Error("timer callback must be a function");

    const timer: TimerEntry = {
      id: InstanceIdSystem.Instance.NextTimerId(),
      dueTime: TimeSystem.Instance.FrameTime + delayMs,
      intervalMs,
      callback,
      onCancelled: options.onCancelled,
      heapIndex: -1,
    };
    this.timers.set(timer.id, timer);
    this.push(timer);
    return timer.id;
  }

  private invoke(timerId: TimerId, callback: TimerCallback): void {
    try {
      const result = callback();
      if (isPromiseLike(result)) {
        this.inFlightCount++;
        void Promise.resolve(result).catch((error) => {
          CoreLogger.error("async timer failed", { timerId, error });
        }).finally(() => {
          this.inFlightCount--;
        });
      }
    } catch (error) {
      CoreLogger.error("timer failed", { timerId, error });
    }
  }

  private invokeCancellation(
    timerId: TimerId,
    onCancelled: NonNullable<TimerOptions["onCancelled"]>,
    reason: TimerCancelReason,
  ): void {
    try {
      const result = onCancelled({
        timerId,
        reason,
        cancelledAt: TimeSystem.Instance.FrameTime,
      });
      if (isPromiseLike(result)) {
        this.inFlightCount++;
        void Promise.resolve(result).catch((error) => {
          CoreLogger.error("async timer cancellation failed", {
            timerId,
            reason,
            error,
          });
        }).finally(() => {
          this.inFlightCount--;
        });
      }
    } catch (error) {
      CoreLogger.error("timer cancellation failed", {
        timerId,
        reason,
        error,
      });
    }
  }

  private push(timer: TimerEntry): void {
    const index = this.heap.length;
    this.heap.push(timer);
    siftUp(this.heap, index, timer);
  }

  private pop(): TimerEntry | undefined {
    return removeAt(this.heap, 0);
  }
}

/** 从最小堆指定下标物理摘除节点并维护 heapIndex 不变式。 / Physically removes the node at index from the min-heap while preserving heapIndex invariants. */
function removeAt(heap: TimerEntry[], index: number): TimerEntry | undefined {
  if (index < 0 || index >= heap.length) return undefined;
  const removed = heap[index];
  const last = heap.pop()!;
  removed.heapIndex = -1;
  if (index === heap.length) return removed;

  if (index > 0 && last.dueTime < heap[(index - 1) >>> 1].dueTime) {
    siftUp(heap, index, last);
  } else {
    siftDown(heap, index, last);
  }
  return removed;
}

/** 将节点沿父链上浮至合法位置并同步更新移动节点的 heapIndex。 / Sifts a node up to restore min-heap order and keeps heapIndex updated for every moved node. */
function siftUp(heap: TimerEntry[], index: number, timer: TimerEntry): void {
  while (index > 0) {
    const parentIndex = (index - 1) >>> 1;
    const parent = heap[parentIndex];
    if (parent.dueTime <= timer.dueTime) break;
    heap[index] = parent;
    parent.heapIndex = index;
    index = parentIndex;
  }
  heap[index] = timer;
  timer.heapIndex = index;
}

/** 将节点沿较小子链下沉至合法位置并同步更新移动节点的 heapIndex。 / Sifts a node down to restore min-heap order and keeps heapIndex updated for every moved node. */
function siftDown(heap: TimerEntry[], index: number, timer: TimerEntry): void {
  const length = heap.length;
  while (true) {
    const left = index * 2 + 1;
    if (left >= length) break;
    const right = left + 1;
    const childIndex = right < length && heap[right].dueTime < heap[left].dueTime
      ? right
      : left;
    const child = heap[childIndex];
    if (child.dueTime >= timer.dueTime) break;
    heap[index] = child;
    child.heapIndex = index;
    index = childIndex;
  }
  heap[index] = timer;
  timer.heapIndex = index;
}

function isPromiseLike(value: unknown): value is PromiseLike<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    "then" in value &&
    typeof value.then === "function"
  );
}
