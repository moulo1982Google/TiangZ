import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { CoreLogger } from "../../app/core/logging/Logger";
import { ProcessRuntime } from "../../app/core/process/ProcessRuntime";
import { Actor, Scene } from "../../app/core/runtime/entities";
import { InitializeGameSingletons } from "../../app/core/runtime/Game";
import { ProcessHost } from "../../app/core/runtime/host";
import { SingletonRegistry } from "../../app/core/runtime/Singleton";
import { TimerSystem, type TimerCancelledContext, type TimerId } from "../../app/core/runtime/TimerSystem";
import { TimeSystem } from "../../app/core/runtime/TimeSystem";

interface InternalTimerEntry {
  id: TimerId;
  dueTime: number;
  intervalMs: number;
  callback?: () => unknown;
  onCancelled?: (context: TimerCancelledContext) => unknown;
  heapIndex: number;
}

interface InternalTimerSystem {
  timers: Map<TimerId, InternalTimerEntry>;
  heap: InternalTimerEntry[];
}

function inspectTimers(system: TimerSystem): InternalTimerSystem {
  return system as unknown as InternalTimerSystem;
}

function assertHeapInvariants(system: TimerSystem): void {
  const { timers, heap } = inspectTimers(system);
  expect(system.Count).toBe(timers.size);
  expect(heap.length).toBe(timers.size);
  for (let i = 0; i < heap.length; i++) {
    const entry = heap[i];
    if (!Object.is(entry.heapIndex, i)) {
      expect(entry.heapIndex).toBe(i);
    }
    if (timers.get(entry.id) !== entry) {
      expect(timers.get(entry.id)).toBe(entry);
    }
    if (i > 0) {
      const parent = heap[(i - 1) >>> 1];
      if (!(parent.dueTime <= entry.dueTime)) {
        expect(parent.dueTime).toBeLessThanOrEqual(entry.dueTime);
      }
    }
  }
  for (const entry of timers.values()) {
    if (
      !(entry.heapIndex >= 0 && entry.heapIndex < heap.length) ||
      heap[entry.heapIndex] !== entry
    ) {
      expect(entry.heapIndex).toBeGreaterThanOrEqual(0);
      expect(entry.heapIndex).toBeLessThan(heap.length);
      expect(heap[entry.heapIndex]).toBe(entry);
    }
  }
}

function createMulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

class CancelTestScene extends Scene {}

class BusyCancelActor extends Actor {
  readonly events: string[] = [];
  gate: Promise<void> = Promise.resolve();
  async Hold(): Promise<void> {
    this.events.push("hold-start");
    await this.gate;
    this.events.push("hold-end");
  }
  OnTimerCancelled(_args: unknown, context: TimerCancelledContext): void {
    this.events.push(`cancelled:${context.reason}`);
  }
  OnTimerFired(): void {
    this.events.push("fired");
  }
}

beforeEach(() => {
  InitializeGameSingletons();
  TimeSystem.Instance.__update(Math.ceil(TimeSystem.Instance.FrameTime), Date.now());
});
afterEach(() => {
  vi.restoreAllMocks();
  SingletonRegistry.DestroyAll();
});

test("timers created inside a callback wait for the next update without blocking existing due timers", () => {
  const timers = TimerSystem.Instance;
  const now = TimeSystem.Instance.FrameTime;
  const calls: string[] = [];
  timers.NewOnceTimer(0, () => {
    calls.push("first");
    timers.NewOnceTimer(0, () => {
      calls.push("next");
      timers.NewOnceTimer(0, () => { calls.push("last"); });
    });
  });
  timers.NewOnceTimer(1, () => { calls.push("already-due"); });
  timers.__update(now + 1);
  expect(calls).toEqual(["first", "already-due"]);
  timers.__update(now + 1);
  expect(calls).toEqual(["first", "already-due", "next"]);
  timers.__update(now + 1);
  expect(calls).toEqual(["first", "already-due", "next", "last"]);
  expect(timers.Count).toBe(0);
});

test("cancellation still removes a due candidate and a newly registered timer immediately", () => {
  const timers = TimerSystem.Instance;
  const now = TimeSystem.Instance.FrameTime;
  const calls: string[] = [];
  timers.NewOnceTimer(0, () => {
    expect(timers.Cancel(later)).toBe(true);
    const nested = timers.NewOnceTimer(0, () => { calls.push("nested"); });
    expect(timers.Cancel(nested)).toBe(true);
    calls.push("first");
  });
  const later = timers.NewOnceTimer(1, () => { calls.push("cancelled"); });
  timers.__update(now + 1);
  timers.__update(now + 1);
  expect(calls).toEqual(["first"]);
  expect(timers.Count).toBe(0);
});

test("same-deadline timers all execute and repeated timers skip missed periods and can cancel themselves", () => {
  const timers = TimerSystem.Instance;
  const now = TimeSystem.Instance.FrameTime;
  const calls: number[] = [];
  for (let index = 0; index < 3; index++) {
    timers.NewOnceTimer(0, () => { calls.push(index); });
  }
  let repeats = 0;
  const repeated = timers.NewRepeatedTimer(10, () => {
    if (++repeats === 2) timers.Cancel(repeated);
  });
  timers.__update(now + 100);
  expect(calls.sort()).toEqual([0, 1, 2]);
  expect(repeats).toBe(1);
  timers.__update(now + 109);
  expect(repeats).toBe(1);
  timers.__update(now + 110);
  timers.__update(now + 1_000);
  expect(repeats).toBe(2);
  expect(timers.Count).toBe(0);
});

test("fractional frame times do not leave a repeated timer due again in the same period", () => {
  const timers = TimerSystem.Instance;
  vi.spyOn(TimeSystem.Instance, "FrameTime", "get").mockReturnValue(28.003);
  let calls = 0;
  timers.NewRepeatedTimer(10, () => { calls++; });
  timers.__update(128.003);
  expect(calls).toBe(1);
  timers.__update(128.003);
  timers.__update(138);
  expect(calls).toBe(1);
  timers.__update(138.003);
  expect(calls).toBe(2);
  assertHeapInvariants(timers);
});

test("cancelling a far-future timer physically removes it from the heap and clears callback references", () => {
  const timers = TimerSystem.Instance;
  const internal = inspectTimers(timers);
  let cancelledCount = 0;
  let inCancelCallbackVerified = false;
  let inCancelCallbackError: unknown;
  let entry!: InternalTimerEntry;
  const id = timers.NewOnceTimer(3_600_000, () => undefined, {
    onCancelled: () => {
      cancelledCount++;
      try {
        expect(entry.heapIndex).toBe(-1);
        expect(entry.callback).toBeUndefined();
        expect(entry.onCancelled).toBeUndefined();
        inCancelCallbackVerified = true;
      } catch (error) {
        inCancelCallbackError = error;
        throw error;
      }
    },
  });
  entry = internal.timers.get(id)!;
  expect(entry).toBeDefined();
  expect(entry.heapIndex).toBe(0);
  expect(entry.callback).toBeTypeOf("function");
  expect(entry.onCancelled).toBeTypeOf("function");
  expect(internal.heap.length).toBe(1);

  expect(timers.Cancel(id, "manual", true)).toBe(true);
  if (inCancelCallbackError) throw inCancelCallbackError;
  expect(inCancelCallbackVerified).toBe(true);
  expect(cancelledCount).toBe(1);
  expect(timers.Count).toBe(0);
  expect(internal.heap.length).toBe(0);
  expect(entry.heapIndex).toBe(-1);
  expect(entry.callback).toBeUndefined();
  expect(entry.onCancelled).toBeUndefined();
  expect(timers.Cancel(id)).toBe(false);
  expect(cancelledCount).toBe(1);
  assertHeapInvariants(timers);
});

test("cancelling heap root, middle (siftUp and siftDown), and last element preserves heap invariants", () => {
  const timers = TimerSystem.Instance;
  const internal = inspectTimers(timers);

  // Build a deterministic heap where:
  //   index 0: 10
  //   index 1: 100, index 2: 20
  //   index 3: 110, index 4: 120, index 5: 30, index 6: 40
  //   index 7: 130, index 8: 140, index 9: 150, index 10: 160, index 11: 35
  // Removing index 3 (110) replaces it with last (35 < parent 100) -> exercises siftUp.
  // Removing index 2 (20) replaces it with last (160 > child 30) -> exercises siftDown.
  const delays = [10, 100, 20, 110, 120, 30, 40, 130, 140, 150, 160, 35];
  const entries = new Map<number, { id: TimerId; entry: InternalTimerEntry }>();
  for (const delay of delays) {
    const id = timers.NewOnceTimer(delay, () => undefined, { onCancelled: () => undefined });
    entries.set(delay, { id, entry: internal.timers.get(id)! });
  }
  assertHeapInvariants(timers);

  // 1) Middle removal exercising siftUp (110 replaced by last 35, which is < parent 100)
  const siftUpTarget = entries.get(110)!;
  expect(siftUpTarget.entry.heapIndex).toBeGreaterThan(0);
  expect(siftUpTarget.entry.heapIndex).toBeLessThan(internal.heap.length - 1);
  expect(timers.Cancel(siftUpTarget.id, "manual", false)).toBe(true);
  expect(siftUpTarget.entry.heapIndex).toBe(-1);
  expect(siftUpTarget.entry.callback).toBeUndefined();
  expect(siftUpTarget.entry.onCancelled).toBeUndefined();
  expect(internal.heap.includes(siftUpTarget.entry)).toBe(false);
  assertHeapInvariants(timers);

  // 2) Middle removal exercising siftDown (20 replaced by current last >= parent 10 and > child)
  const siftDownTarget = entries.get(20)!;
  expect(siftDownTarget.entry.heapIndex).toBeGreaterThan(0);
  expect(siftDownTarget.entry.heapIndex).toBeLessThan(internal.heap.length - 1);
  expect(timers.Cancel(siftDownTarget.id)).toBe(true);
  expect(siftDownTarget.entry.heapIndex).toBe(-1);
  expect(siftDownTarget.entry.callback).toBeUndefined();
  expect(siftDownTarget.entry.onCancelled).toBeUndefined();
  expect(internal.heap.includes(siftDownTarget.entry)).toBe(false);
  assertHeapInvariants(timers);

  // 3) Root removal (index 0)
  const rootEntry = internal.heap[0];
  expect(timers.Cancel(rootEntry.id)).toBe(true);
  expect(rootEntry.heapIndex).toBe(-1);
  expect(rootEntry.callback).toBeUndefined();
  expect(rootEntry.onCancelled).toBeUndefined();
  expect(internal.heap.includes(rootEntry)).toBe(false);
  assertHeapInvariants(timers);

  // 4) Last-element removal (index === heap.length - 1)
  const lastEntry = internal.heap[internal.heap.length - 1];
  expect(timers.Cancel(lastEntry.id)).toBe(true);
  expect(lastEntry.heapIndex).toBe(-1);
  expect(lastEntry.callback).toBeUndefined();
  expect(lastEntry.onCancelled).toBeUndefined();
  expect(internal.heap.includes(lastEntry)).toBe(false);
  assertHeapInvariants(timers);

  // Cancel remaining nodes until empty
  for (const id of [...internal.timers.keys()]) {
    expect(timers.Cancel(id)).toBe(true);
    assertHeapInvariants(timers);
  }
  expect(timers.Count).toBe(0);
  expect(internal.heap.length).toBe(0);
});

test("same-batch cancellation, self-cancelling repeated timer, and one-shot completion clear references cleanly", () => {
  const timers = TimerSystem.Instance;
  const internal = inspectTimers(timers);
  const now = TimeSystem.Instance.FrameTime;
  const calls: string[] = [];
  const inCallbackErrors: unknown[] = [];
  let firstCallbackVerified = false;
  let peerCancelVerified = false;
  let repeatCancelVerified = false;

  let peerId = 0 as TimerId;
  let farId = 0 as TimerId;
  let selfRepeatId = 0 as TimerId;
  let firstEntry!: InternalTimerEntry;
  let peerEntry!: InternalTimerEntry;
  let repeatEntry!: InternalTimerEntry;

  const firstId = timers.NewOnceTimer(0, () => {
    try {
      expect(firstEntry.heapIndex).toBe(-1);
      expect(firstEntry.callback).toBeUndefined();
      expect(firstEntry.onCancelled).toBeUndefined();
      firstCallbackVerified = true;
    } catch (error) {
      inCallbackErrors.push(error);
      throw error;
    }
    calls.push("first");
    expect(timers.Cancel(peerId, "replaced")).toBe(true);
    expect(timers.Cancel(farId, "manual", false)).toBe(true);
    timers.NewOnceTimer(0, () => { calls.push("deferred-next-tick"); });
  }, {
    onCancelled: () => { calls.push("first-must-not-cancel"); },
  });
  peerId = timers.NewOnceTimer(1, () => { calls.push("peer-must-not-run"); }, {
    onCancelled: (ctx) => {
      try {
        expect(peerEntry.heapIndex).toBe(-1);
        expect(peerEntry.callback).toBeUndefined();
        expect(peerEntry.onCancelled).toBeUndefined();
        peerCancelVerified = true;
      } catch (error) {
        inCallbackErrors.push(error);
        throw error;
      }
      calls.push(`peer-cancelled:${ctx.reason}`);
    },
  });
  farId = timers.NewOnceTimer(3_600_000, () => { calls.push("far-must-not-run"); }, {
    onCancelled: () => { calls.push("far-silent-must-not-run"); },
  });
  selfRepeatId = timers.NewRepeatedTimer(1, () => {
    calls.push("repeat-once");
    expect(timers.Cancel(selfRepeatId, "manual")).toBe(true);
  }, {
    onCancelled: () => {
      try {
        expect(repeatEntry.heapIndex).toBe(-1);
        expect(repeatEntry.callback).toBeUndefined();
        expect(repeatEntry.onCancelled).toBeUndefined();
        repeatCancelVerified = true;
      } catch (error) {
        inCallbackErrors.push(error);
        throw error;
      }
      calls.push("repeat-cancelled");
    },
  });

  firstEntry = internal.timers.get(firstId)!;
  peerEntry = internal.timers.get(peerId)!;
  const farEntry = internal.timers.get(farId)!;
  repeatEntry = internal.timers.get(selfRepeatId)!;
  expect(firstEntry.callback).toBeTypeOf("function");
  expect(firstEntry.onCancelled).toBeTypeOf("function");
  expect(peerEntry.callback).toBeTypeOf("function");
  expect(peerEntry.onCancelled).toBeTypeOf("function");
  expect(repeatEntry.callback).toBeTypeOf("function");
  expect(repeatEntry.onCancelled).toBeTypeOf("function");

  timers.__update(now + 1);
  if (inCallbackErrors.length > 0) throw inCallbackErrors[0];
  expect(firstCallbackVerified).toBe(true);
  expect(peerCancelVerified).toBe(true);
  expect(repeatCancelVerified).toBe(true);
  expect(calls).toEqual(["first", "peer-cancelled:replaced", "repeat-once", "repeat-cancelled"]);
  expect(firstEntry.callback).toBeUndefined();
  expect(firstEntry.onCancelled).toBeUndefined();
  expect(peerEntry.callback).toBeUndefined();
  expect(peerEntry.onCancelled).toBeUndefined();
  expect(farEntry.callback).toBeUndefined();
  expect(farEntry.onCancelled).toBeUndefined();
  expect(repeatEntry.callback).toBeUndefined();
  expect(repeatEntry.onCancelled).toBeUndefined();
  expect(repeatEntry.heapIndex).toBe(-1);
  expect(timers.Count).toBe(1);
  assertHeapInvariants(timers);

  timers.__update(now + 1);
  expect(calls).toEqual([
    "first",
    "peer-cancelled:replaced",
    "repeat-once",
    "repeat-cancelled",
    "deferred-next-tick",
  ]);
  expect(timers.Count).toBe(0);
  assertHeapInvariants(timers);
});

test("reentrant cancel, sync throw, and rejected promise in onCancelled preserve at-most-once notification and InFlightCount", async () => {
  const timers = TimerSystem.Instance;
  const internal = inspectTimers(timers);
  const log = vi.spyOn(CoreLogger, "error").mockImplementation(() => undefined);

  // Reentrant cancel inside onCancelled
  let reentrantCalls = 0;
  let reentrantId = 0 as TimerId;
  reentrantId = timers.NewOnceTimer(60_000, () => undefined, {
    onCancelled: () => {
      reentrantCalls++;
      expect(internal.heap.length).toBe(0);
      expect(timers.Cancel(reentrantId)).toBe(false);
    },
  });
  expect(timers.Cancel(reentrantId)).toBe(true);
  expect(reentrantCalls).toBe(1);
  expect(timers.InFlightCount).toBe(0);
  assertHeapInvariants(timers);

  // Sync throw inside onCancelled
  const syncThrowId = timers.NewOnceTimer(60_000, () => undefined, {
    onCancelled: () => { throw new Error("sync cancel boom"); },
  });
  expect(timers.Cancel(syncThrowId)).toBe(true);
  expect(timers.Count).toBe(0);
  expect(timers.InFlightCount).toBe(0);
  expect(log).toHaveBeenCalledTimes(1);
  assertHeapInvariants(timers);

  // Rejected Promise inside onCancelled
  let rejectCancel!: (error: Error) => void;
  const asyncRejectId = timers.NewOnceTimer(60_000, () => undefined, {
    onCancelled: () => new Promise<void>((_, reject) => { rejectCancel = reject; }),
  });
  expect(timers.Cancel(asyncRejectId, "replaced")).toBe(true);
  expect(timers.Count).toBe(0);
  expect(internal.heap.length).toBe(0);
  expect(timers.InFlightCount).toBe(1);
  rejectCancel(new Error("async cancel boom"));
  for (let i = 0; i < 10; i++) await Promise.resolve();
  expect(timers.InFlightCount).toBe(0);
  expect(log).toHaveBeenCalledTimes(2);
  assertHeapInvariants(timers);
});

test("Actor mailbox busy or disposed preserves cancellation ordering, heap cleanup, and InFlightCount baseline", async () => {
  SingletonRegistry.DestroyAll();
  const runtime = new ProcessRuntime({ process: { name: "timer-actor-cancel" }, scenes: [], knownScenes: [], tickMs: 50 });
  await runtime.start();
  const host = (runtime as unknown as { processHost: ProcessHost }).processHost;
  const scene = host.spawnScene("dynamic", CancelTestScene, { sceneType: "CancelTestScene" });
  const actor = scene.SpawnActor("busy-actor", BusyCancelActor);
  let releaseHold!: () => void;
  actor.gate = new Promise<void>((resolve) => { releaseHold = resolve; });
  try {
    const timers = TimerSystem.Instance;
    const internal = inspectTimers(timers);

    // Occupy actor mailbox with a pending timer callback
    actor.NewOnceTimer(0, "Hold");
    const farId = actor.NewOnceTimer(3_600_000, "OnTimerFired", undefined, { onCancelled: "OnTimerCancelled" });
    timers.__update(TimeSystem.Instance.FrameTime);
    expect(actor.events).toEqual(["hold-start"]);
    expect(timers.InFlightCount).toBe(1);

    // Cancel while actor mailbox is busy: physically removed from heap immediately, notification queued in mailbox
    expect(actor.CancelTimer(farId, "manual")).toBe(true);
    expect(timers.Count).toBe(0);
    expect(internal.heap.length).toBe(0);
    expect(timers.InFlightCount).toBe(2);
    expect(actor.events).toEqual(["hold-start"]);

    releaseHold();
    for (let i = 0; i < 20; i++) await runtime.update(false, true);
    expect(actor.events).toEqual(["hold-start", "hold-end", "cancelled:manual"]);
    expect(timers.InFlightCount).toBe(0);
    assertHeapInvariants(timers);

    // Dispose idle actor with far-future timers: heap physically emptied, no OnTimerCancelled, and late CancelTimer returns false
    const eventsBeforeDispose = [...actor.events];
    const disposedTimerId = actor.NewOnceTimer(3_600_000, "OnTimerFired", undefined, {
      onCancelled: "OnTimerCancelled",
    });
    const disposedEntry = internal.timers.get(disposedTimerId)!;
    expect(internal.heap.length).toBe(1);
    expect(scene.DespawnActor("busy-actor")).toBe(true);
    for (let i = 0; i < 20; i++) await runtime.update(false, true);
    expect(actor.events).toEqual(eventsBeforeDispose);
    expect(actor.CancelTimer(disposedTimerId)).toBe(false);
    expect(disposedEntry.heapIndex).toBe(-1);
    expect(disposedEntry.callback).toBeUndefined();
    expect(disposedEntry.onCancelled).toBeUndefined();
    expect(timers.Count).toBe(0);
    expect(internal.heap.length).toBe(0);
    expect(timers.InFlightCount).toBe(0);
    assertHeapInvariants(timers);
  } finally {
    releaseHold();
    for (let i = 0; i < 10; i++) await Promise.resolve();
    await runtime.stop();
  }
});

test("Actor disposed while mailbox is busy rejects queued cancellation notification and restores InFlightCount", async () => {
  SingletonRegistry.DestroyAll();
  const logError = vi.spyOn(CoreLogger, "error").mockImplementation(() => undefined);
  const runtime = new ProcessRuntime({ process: { name: "timer-actor-busy-dispose" }, scenes: [], knownScenes: [], tickMs: 50 });
  await runtime.start();
  const host = (runtime as unknown as { processHost: ProcessHost }).processHost;
  const scene = host.spawnScene("dynamic", CancelTestScene, { sceneType: "CancelTestScene" });
  const actor = scene.SpawnActor("busy-dispose-actor", BusyCancelActor);
  let releaseHold!: () => void;
  actor.gate = new Promise<void>((resolve) => { releaseHold = resolve; });
  try {
    const timers = TimerSystem.Instance;
    const internal = inspectTimers(timers);

    // Occupy actor mailbox with a pending Hold timer callback (InFlightCount === 1)
    const holdId = actor.NewOnceTimer(0, "Hold");
    const farId = actor.NewOnceTimer(3_600_000, "OnTimerFired", undefined, { onCancelled: "OnTimerCancelled" });
    timers.__update(TimeSystem.Instance.FrameTime);
    expect(actor.events).toEqual(["hold-start"]);
    expect(timers.InFlightCount).toBe(1);

    // Cancel while mailbox is busy: physically removed from heap immediately, cancellation queued (InFlightCount === 2)
    expect(actor.CancelTimer(farId, "manual")).toBe(true);
    expect(timers.Count).toBe(0);
    expect(internal.heap.length).toBe(0);
    expect(timers.InFlightCount).toBe(2);
    expect(actor.events).toEqual(["hold-start"]);

    // Despawn actor before releaseHold(): queued cancellation rejects and logs error without running OnTimerCancelled
    expect(scene.DespawnActor("busy-dispose-actor")).toBe(true);
    for (let i = 0; i < 10; i++) await Promise.resolve();
    expect(logError).toHaveBeenCalledTimes(1);
    expect(logError).toHaveBeenCalledWith(
      "async timer cancellation failed",
      expect.objectContaining({
        timerId: farId,
        reason: "manual",
      }),
    );
    expect(actor.events).toEqual(["hold-start"]);
    expect(actor.events.filter((event) => event.startsWith("cancelled:"))).toHaveLength(0);
    expect(timers.InFlightCount).toBe(1);
    expect(timers.Count).toBe(0);
    expect(internal.heap.length).toBe(0);
    assertHeapInvariants(timers);

    // Release Hold and advance runtime updates: Hold finishes with despawn error, OnTimerCancelled never ran, InFlightCount returns to 0
    releaseHold();
    for (let i = 0; i < 20; i++) await runtime.update(false, true);
    expect(actor.events).toEqual(["hold-start", "hold-end"]);
    expect(actor.events.filter((event) => event.startsWith("cancelled:"))).toHaveLength(0);
    expect(logError.mock.calls.filter(([message]) => message === "async timer cancellation failed")).toHaveLength(1);
    expect(logError).toHaveBeenCalledWith(
      "async timer failed",
      expect.objectContaining({
        timerId: holdId,
      }),
    );
    expect(timers.InFlightCount).toBe(0);
    expect(timers.Count).toBe(0);
    expect(internal.heap.length).toBe(0);
    assertHeapInvariants(timers);
  } finally {
    releaseHold();
    for (let i = 0; i < 10; i++) await Promise.resolve();
    await runtime.stop();
  }
});

test("OnDestroy empties timers and heap, clears entry callback references, and does not trigger onCancelled", () => {
  const timers = TimerSystem.Instance;
  const internal = inspectTimers(timers);
  let cancelled = 0;
  const aId = timers.NewOnceTimer(60_000, () => undefined, { onCancelled: () => { cancelled++; } });
  const bId = timers.NewRepeatedTimer(100, () => undefined, { onCancelled: () => { cancelled++; } });
  const aEntry = internal.timers.get(aId)!;
  const bEntry = internal.timers.get(bId)!;

  SingletonRegistry.DestroyAll();
  expect(cancelled).toBe(0);
  expect(internal.timers.size).toBe(0);
  expect(internal.heap.length).toBe(0);
  expect(aEntry.heapIndex).toBe(-1);
  expect(aEntry.callback).toBeUndefined();
  expect(aEntry.onCancelled).toBeUndefined();
  expect(bEntry.heapIndex).toBe(-1);
  expect(bEntry.callback).toBeUndefined();
  expect(bEntry.onCancelled).toBeUndefined();
});

test("seeded randomized operations match reference model and repeated far-future cancellations leave heap empty", () => {
  const timers = TimerSystem.Instance;
  const internal = inspectTimers(timers);
  const rand = createMulberry32(0x5eed1234);

  // Phase 1: multi-depth far-future cancellation churn alongside active near-term timers
  let phase1Now = Math.ceil(TimeSystem.Instance.FrameTime);
  TimeSystem.Instance.__update(phase1Now, Date.now());

  const nearRepeatedIds: TimerId[] = [];
  let nearRepeatedFires = 0;
  for (let i = 0; i < 8; i++) {
    nearRepeatedIds.push(
      timers.NewRepeatedTimer(10 + i * 5, () => {
        nearRepeatedFires++;
      }),
    );
  }

  let nearOnceFires = 0;
  let farCancelledNotified = 0;
  let farCancelledExpected = 0;
  let farMustNotFire = 0;
  const waveCount = 4;
  const nearOncePerWave = 3;
  const farPerWave = 300;

  for (let wave = 0; wave < waveCount; wave++) {
    for (let i = 0; i < nearOncePerWave; i++) {
      timers.NewOnceTimer(10 + i * 15, () => {
        nearOnceFires++;
      });
    }

    const farIds: TimerId[] = [];
    for (let i = 0; i < farPerWave; i++) {
      const delay = 3_600_000 + Math.floor(rand() * 3_600_000);
      const id = timers.NewOnceTimer(delay, () => {
        farMustNotFire++;
      }, {
        onCancelled: () => {
          farCancelledNotified++;
        },
      });
      farIds.push(id);
    }
    expect(internal.heap.length).toBe(internal.timers.size);
    expect(internal.heap.length).toBe(nearRepeatedIds.length + nearOncePerWave + farPerWave);
    assertHeapInvariants(timers);

    // Seeded Fisher-Yates shuffle to cancel far-future nodes in arbitrary heap order
    for (let i = farIds.length - 1; i > 0; i--) {
      const j = Math.floor(rand() * (i + 1));
      const tmp = farIds[i];
      farIds[i] = farIds[j];
      farIds[j] = tmp;
    }

    for (let i = 0; i < farIds.length; i++) {
      const targetId = farIds[i];
      const entry = internal.timers.get(targetId)!;
      const notify = i % 2 === 0;
      expect(timers.Cancel(targetId, "manual", notify)).toBe(true);
      if (notify) farCancelledExpected++;
      expect(entry.heapIndex).toBe(-1);
      expect(entry.callback).toBeUndefined();
      expect(entry.onCancelled).toBeUndefined();
      assertHeapInvariants(timers);

      if ((i + 1) % 25 === 0) {
        phase1Now += 10;
        TimeSystem.Instance.__update(phase1Now, Date.now());
        timers.__update(phase1Now);
        assertHeapInvariants(timers);
      }
    }

    // Idle checkpoint after cancelling all far-future timers in this wave
    expect(timers.Count).toBe(nearRepeatedIds.length);
    expect(internal.heap.length).toBe(internal.timers.size);
    assertHeapInvariants(timers);
  }

  expect(farMustNotFire).toBe(0);
  expect(farCancelledNotified).toBe(farCancelledExpected);
  expect(nearOnceFires).toBe(waveCount * nearOncePerWave);
  expect(nearRepeatedFires).toBeGreaterThan(0);

  for (const id of nearRepeatedIds) {
    expect(timers.Cancel(id, "manual", false)).toBe(true);
    assertHeapInvariants(timers);
  }
  expect(timers.Count).toBe(0);
  expect(internal.heap.length).toBe(0);
  expect(internal.heap.length).toBe(internal.timers.size);
  assertHeapInvariants(timers);

  // Phase 2: seeded differential check against a simple Map reference model
  interface RefEntry {
    id: TimerId;
    dueTime: number;
    intervalMs: number;
    hasNotify: boolean;
  }
  const ref = new Map<TimerId, RefEntry>();
  let now = Math.ceil(TimeSystem.Instance.FrameTime);
  TimeSystem.Instance.__update(now, Date.now());

  let firedActual: Array<{ id: TimerId; dueTime: number }> = [];
  let cancelActual = 0;
  let cancelExpected = 0;

  for (let step = 0; step < 1_000; step++) {
    const roll = rand();
    if (roll < 0.45) {
      const isRepeated = rand() < 0.35;
      const delay = isRepeated ? 1 + Math.floor(rand() * 30) : Math.floor(rand() * 50);
      const expectedDue = now + delay;
      const notify = rand() < 0.5;
      let id = 0 as TimerId;
      const cb = () => {
        firedActual.push({ id, dueTime: actualEntry.dueTime });
      };
      const options = notify ? { onCancelled: () => { cancelActual++; } } : {};
      id = isRepeated
        ? timers.NewRepeatedTimer(delay, cb, options)
        : timers.NewOnceTimer(delay, cb, options);
      const actualEntry = internal.timers.get(id)!;
      expect(actualEntry).toBeDefined();
      ref.set(id, { id, dueTime: expectedDue, intervalMs: isRepeated ? delay : 0, hasNotify: notify });
    } else if (roll < 0.80 && ref.size > 0) {
      const ids = [...ref.keys()];
      const targetId = ids[Math.floor(rand() * ids.length)];
      const refEntry = ref.get(targetId)!;
      const entry = internal.timers.get(targetId)!;
      const notifyArg = rand() < 0.7;
      expect(timers.Cancel(targetId, "manual", notifyArg)).toBe(true);
      expect(entry.heapIndex).toBe(-1);
      expect(entry.callback).toBeUndefined();
      expect(entry.onCancelled).toBeUndefined();
      ref.delete(targetId);
      if (refEntry.hasNotify && notifyArg) cancelExpected++;
    } else {
      now += Math.floor(rand() * 25);
      TimeSystem.Instance.__update(now, Date.now());
      const expectedDue = [...ref.values()]
        .filter((item) => item.dueTime <= now)
        .map((item) => ({ id: item.id, dueTime: item.dueTime }))
        .sort((a, b) => Number(a.id) - Number(b.id));

      firedActual = [];
      timers.__update(now);

      // Update reference model with the same missed-period rule
      for (const item of expectedDue) {
        const entry = ref.get(item.id)!;
        if (entry.intervalMs === 0) {
          ref.delete(item.id);
        } else {
          const missed = Math.floor(Math.max(0, now - entry.dueTime) / entry.intervalMs);
          entry.dueTime += (missed + 1) * entry.intervalMs;
          if (entry.dueTime <= now) entry.dueTime += entry.intervalMs;
        }
      }

      const sortedActual = [...firedActual].sort((a, b) => Number(a.id) - Number(b.id));
      expect(sortedActual).toEqual(expectedDue);
    }

    expect(cancelActual).toBe(cancelExpected);
    expect(timers.Count).toBe(ref.size);
    for (const [itemId, refItem] of ref) {
      expect(internal.timers.get(itemId)?.dueTime).toBe(refItem.dueTime);
    }
    assertHeapInvariants(timers);
  }
});
