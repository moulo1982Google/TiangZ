import { afterEach, describe, expect, test, vi } from "vitest";
import { BroadcastHub } from "../../app/core/broadcast/BroadcastHub";
import { defineEventBroadcast, type BroadcastAudience, type BroadcastTransport } from "../../app/core/broadcast/types";
import { configureGameModuleServices, defineGameModule, sealGameModules } from "../../app/core/modules/GameModuleSystem";
import { MigrateVersionedEntityPayload, type VersionedEntityCodec } from "../../app/core/persistence/VersionedEntityRepository";
import { defineMessage, type Codec } from "../../app/core/protocol/message";
import { Component, Scene } from "../../app/core/runtime/entities";
import { CommitPreparedTransfer, TransferStagingRegistry } from "../../app/core/runtime/EntityTransfer";
import { InitializeGameSingletons } from "../../app/core/runtime/Game";
import { ProcessHost } from "../../app/core/runtime/host";
import { Singleton, SingletonRegistry } from "../../app/core/runtime/Singleton";
import { UpdateSystem, type IUpdate } from "../../app/core/runtime/UpdateSystem";

interface CapturedHostLog {
  level: number;
  target: string;
  category: string;
  message: string;
  attributes: Record<string, unknown>;
}

function captureHostLogs(): { logs: CapturedHostLog[]; restore: () => void } {
  const logs: CapturedHostLog[] = [];
  const globals = globalThis as typeof globalThis & {
    __hostLog?: (
      level: number,
      target: string,
      category: string,
      message: string,
      attributes: string,
    ) => void;
    __hostLogMinLevel?: number;
  };
  const prevLog = globals.__hostLog;
  const prevMin = globals.__hostLogMinLevel;
  globals.__hostLogMinLevel = 0;
  globals.__hostLog = (level, target, category, message, attributes) => {
    logs.push({
      level,
      target,
      category,
      message,
      attributes: JSON.parse(attributes) as Record<string, unknown>,
    });
  };
  return {
    logs,
    restore: () => {
      if (prevLog === undefined) delete globals.__hostLog;
      else globals.__hostLog = prevLog;
      if (prevMin === undefined) delete globals.__hostLogMinLevel;
      else globals.__hostLogMinLevel = prevMin;
    },
  };
}

function deferred() {
  let resolve!: () => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const jsonCodec = <T>(): Codec<T> => ({
  encode: (value) => new TextEncoder().encode(JSON.stringify(value)),
  decode: (bytes) => (bytes.length ? JSON.parse(new TextDecoder().decode(bytes)) : {}) as T,
});

const EventMsg = defineMessage({
  name: "Batch1Broadcast.Event",
  msgcode: 61900,
  codec: jsonCodec<{ id: number }>(),
});

const EventBroadcast = defineEventBroadcast<number, { id: number }>({
  name: "Batch1Broadcast.EventChannel",
  message: EventMsg,
  batchItems: false,
  makeMessage: (items) => ({ id: items[0]! }),
});

const audienceA: BroadcastAudience = {
  key: "map-1",
  routes: [{ route: "gate-1", recipientId: 1 }],
};

afterEach(() => {
  vi.restoreAllMocks();
});

describe("T-P1-1 BroadcastHub synchronous throw and callback isolation", () => {
  test("pump isolates synchronous Send throws, uses two-arg then, isolates throwing onError, and advances remaining queue", async () => {
    const capture = captureHostLogs();
    const sent: number[] = [];
    const gate1 = deferred();
    const onErrorCalls: unknown[] = [];

    let callCount = 0;
    const transport: BroadcastTransport = {
      Send: (_audience, frame) => {
        callCount += 1;
        const decoded = EventMsg.codec.decode(frame.subarray(2));
        if (callCount === 1) {
          sent.push(decoded.id);
          return gate1.promise;
        }
        if (callCount === 2) {
          throw new Error("sync transport throw on job 2");
        }
        sent.push(decoded.id);
        return Promise.resolve();
      },
    };

    const hub = new BroadcastHub(transport, {
      onError: (_name, error) => {
        onErrorCalls.push(error);
        throw new Error("diagnostic onError crashed");
      },
    });

    try {
      const p1 = hub.Publish(audienceA, EventBroadcast, 1);
      const p2 = hub.Publish(audienceA, EventBroadcast, 2);
      const p3 = hub.Publish(audienceA, EventBroadcast, 3);

      // Resolve job 1; complete(job1) triggers pump(job2) which throws synchronously,
      // then complete(job2) rejects p2 despite throwing onError, and pumps job 3!
      gate1.resolve();
      await expect(p1).resolves.toBeUndefined();
      await expect(p2).rejects.toThrow("sync transport throw on job 2");
      await expect(p3).resolves.toBeUndefined();

      expect(sent).toEqual([1, 3]);
      expect(onErrorCalls).toHaveLength(1);

      const snapshot = hub.Snapshot();
      expect(snapshot.inFlight).toBe(0);
      expect(snapshot.pendingItems).toBe(0);
      expect(snapshot.broadcastsStarted).toBe(3);
      expect(snapshot.broadcastsCompleted).toBe(2);
      expect(snapshot.broadcastFailures).toBe(1);
      // Empty channel was deleted even though onError threw.
      expect((Reflect.get(hub, "channels") as Map<string, unknown>).size).toBe(0);
      expect(
        capture.logs.some((entry) => entry.message === "broadcast onError callback failed"),
      ).toBe(true);
    } finally {
      hub.Dispose();
      capture.restore();
    }
  });

  test("pumpEncodedSnapshot isolates sync throws (including multi-batch mid-loop) and throwing onError", async () => {
    const capture = captureHostLogs();
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);

    const gate1 = deferred();
    let sendCalls = 0;
    const transport: BroadcastTransport = {
      Send: () => {
        sendCalls += 1;
        if (sendCalls === 1) return gate1.promise;
        if (sendCalls === 2) {
          // First batch of a 2-batch job returns a rejecting promise, second batch throws synchronously.
          return Promise.reject(new Error("earlier batch async failure"));
        }
        if (sendCalls === 3) {
          throw new Error("second batch sync failure");
        }
        return Promise.resolve();
      },
    };

    const hub = new BroadcastHub(transport, {
      onError: () => {
        throw new Error("encoded snapshot onError crashed");
      },
    });

    try {
      const frame = new Uint8Array([0x10, 0x20, 0x30]);
      const p1 = hub.PublishEncodedLatestBatches("map-enc", "Snapshot.Encoded", [
        { audience: audienceA, frame, itemCount: 1 },
      ]);
      const p2 = hub.PublishEncodedLatestBatches("map-enc", "Snapshot.Encoded", [
        { audience: audienceA, frame, itemCount: 1 },
        { audience: audienceA, frame, itemCount: 1 },
      ]);

      gate1.resolve();
      await expect(p1).resolves.toBeUndefined();
      await expect(p2).rejects.toThrow("second batch sync failure");

      // Allow microtasks to flush so any orphaned promise rejection would surface.
      for (let i = 0; i < 10; i++) await Promise.resolve();
      expect(unhandled).toEqual([]);

      // Subsequent snapshot on the same channel works cleanly and channel cleans up.
      const p3 = hub.PublishEncodedLatestBatches("map-enc", "Snapshot.Encoded", [
        { audience: audienceA, frame, itemCount: 1 },
      ]);
      await expect(p3).resolves.toBeUndefined();
      expect(hub.Snapshot().inFlight).toBe(0);
      expect((Reflect.get(hub, "channels") as Map<string, unknown>).size).toBe(0);
      expect(
        capture.logs.some((entry) => entry.message === "broadcast onError callback failed"),
      ).toBe(true);
    } finally {
      process.off("unhandledRejection", onUnhandled);
      hub.Dispose();
      capture.restore();
    }
  });

  test("SendMany and SendRouteFrames synchronous throws settle cleanly without wedging channel", async () => {
    const capture = captureHostLogs();
    let routeCalls = 0;
    let manyCalls = 0;
    const transport: BroadcastTransport = {
      Send: () => Promise.resolve(),
      SendMany: () => {
        manyCalls += 1;
        if (manyCalls === 1) throw new Error("sync SendMany failure");
        return Promise.resolve();
      },
      SendRouteFrames: () => {
        routeCalls += 1;
        if (routeCalls === 1) throw new Error("sync SendRouteFrames failure");
        return Promise.resolve();
      },
    };
    const hub = new BroadcastHub(transport);
    try {
      await expect(hub.Publish(audienceA, EventBroadcast, 10)).rejects.toThrow("sync SendMany failure");
      await expect(hub.Publish(audienceA, EventBroadcast, 11)).resolves.toBeUndefined();

      const frame = new Uint8Array([0x10, 0x20, 0x30]);
      await expect(
        hub.PublishEncodedLatestRouteFrames("map-route", "Snapshot.Route", [
          { route: "gate-1", frame, itemCount: 1 },
        ]),
      ).rejects.toThrow("sync SendRouteFrames failure");
      await expect(
        hub.PublishEncodedLatestRouteFrames("map-route", "Snapshot.Route", [
          { route: "gate-1", frame, itemCount: 1 },
        ]),
      ).resolves.toBeUndefined();

      expect(hub.Snapshot().inFlight).toBe(0);
      expect((Reflect.get(hub, "channels") as Map<string, unknown>).size).toBe(0);
    } finally {
      hub.Dispose();
      capture.restore();
    }
  });
});

describe("T-P1-3 TransferStagingRegistry, SingletonRegistry, and AddComponent rollback hardening", () => {
  test("TransferStagingRegistry.SweepExpired retains failed rollback record, rejects late Commit/Prepare, sweeps healthy records, and allows recovery", () => {
    let now = 1_000;
    const staging = new TransferStagingRegistry<{ id: string }>(8, () => now);
    let failRollbackA = true;
    let failRollbackB = true;
    let healthyRolledBack = 0;

    staging.Prepare("t-fail-a", "fp-a", () => ({ id: "a" }), () => {
      if (failRollbackA) throw new Error("rollback A failed");
    });
    staging.Prepare("t-healthy", "fp-h", () => ({ id: "h" }), () => {
      healthyRolledBack += 1;
    });
    staging.Prepare("t-fail-b", "fp-b", () => ({ id: "b" }), () => {
      if (failRollbackB) throw new Error("rollback B failed");
    });
    staging.Prepare("t-committed", "fp-c", () => ({ id: "c" }), () => undefined);
    staging.Commit("t-committed", () => "done");

    now += 100_000;

    // Two rollbacks fail: throws AggregateError, healthy prepared + expired committed are both swept,
    // failed records remain retained in staging and reject late Commit/Prepare reuse.
    let sweepErr: unknown;
    try {
      staging.SweepExpired(30_000, 60_000);
    } catch (error) {
      sweepErr = error;
    }
    expect(sweepErr).toBeInstanceOf(AggregateError);
    expect((sweepErr as AggregateError).errors).toHaveLength(2);
    expect(healthyRolledBack).toBe(1);
    expect(staging.Stage("t-healthy")).toBeUndefined();
    expect(staging.Stage("t-committed")).toBeUndefined();
    expect(staging.Stage("t-fail-a")).toBe("prepared");
    expect(staging.Stage("t-fail-b")).toBe("prepared");
    expect(staging.Snapshot().total).toBe(2);

    // Late Commit and Prepare reuse on rollbackFailed records MUST be rejected.
    expect(() => staging.Commit("t-fail-a", () => "publish")).toThrow(/rollback failure/);
    expect(() =>
      staging.Prepare("t-fail-a", "fp-a", () => ({ id: "a2" }), () => undefined),
    ).toThrow(/rollback failed/);

    // Recovery: A recovers via Abort(), B still fails single SweepExpired (rethrows single Error), then recovers on retry.
    failRollbackA = false;
    expect(staging.Abort("t-fail-a")).toBe(true);
    expect(staging.Stage("t-fail-a")).toBe("aborted");

    expect(() => staging.SweepExpired(30_000, 60_000)).toThrow("rollback B failed");
    expect(staging.Stage("t-fail-b")).toBe("prepared");

    failRollbackB = false;
    expect(staging.SweepExpired(30_000, 60_000)).toBe(1);
    expect(staging.Stage("t-fail-b")).toBeUndefined();
    staging.Dispose();
  });

  test("SingletonRegistry.DestroyAll destroys every remaining singleton in reverse order and aggregates errors", () => {
    const destroyed: string[] = [];
    class FirstSingleton extends Singleton {
      protected override OnDestroy(): void {
        destroyed.push("first");
      }
    }
    class SecondSingleton extends Singleton {
      protected override OnDestroy(): void {
        destroyed.push("second");
        throw new Error("second destroy failed");
      }
    }
    class ThirdSingleton extends Singleton {
      protected override OnDestroy(): void {
        destroyed.push("third");
        throw new Error("third destroy failed");
      }
    }

    SingletonRegistry.DestroyAll();
    SingletonRegistry.Add(FirstSingleton);
    SingletonRegistry.Add(SecondSingleton);
    SingletonRegistry.Add(ThirdSingleton);

    let thrown: unknown;
    try {
      SingletonRegistry.DestroyAll();
    } catch (error) {
      thrown = error;
    }
    expect(destroyed).toEqual(["third", "second", "first"]);
    expect(thrown).toBeInstanceOf(AggregateError);
    expect((thrown as AggregateError).errors.map((e) => (e as Error).message)).toEqual([
      "third destroy failed",
      "second destroy failed",
    ]);

    // Single failure rethrows the single error directly.
    destroyed.length = 0;
    SingletonRegistry.Add(FirstSingleton);
    SingletonRegistry.Add(SecondSingleton);
    expect(() => SingletonRegistry.DestroyAll()).toThrow("second destroy failed");
    expect(destroyed).toEqual(["second", "first"]);
  });

  test("Entity.AddComponent throws AggregateError preserving Awake root cause when rollback dispose also throws", () => {
    class TestScene extends Scene {}
    class DoubleFaultComponent extends Component {
      protected override Awake(): void {
        throw new Error("awake root failure");
      }
      protected override OnDestroy(): void {
        throw new Error("rollback destroy failure");
      }
    }

    InitializeGameSingletons();
    const host = new ProcessHost("p1-3-add-component");
    try {
      const scene = host.spawnScene("add-comp", TestScene, { sceneType: "TestScene" });
      let caught: unknown;
      try {
        scene.AddComponent(DoubleFaultComponent);
      } catch (error) {
        caught = error;
      }
      expect(caught).toBeInstanceOf(AggregateError);
      expect((caught as AggregateError).errors.map((e) => (e as Error).message)).toEqual([
        "awake root failure",
        "rollback destroy failure",
      ]);
      expect(scene.HasComponent(DoubleFaultComponent)).toBe(false);
    } finally {
      host.Dispose();
      SingletonRegistry.DestroyAll();
    }
  });
});

describe("T-P1-6 sync hook Promise rejection containment", () => {
  test("illegal rejecting Promises returned by sync hooks never leak unhandledRejection and are logged", async () => {
    const capture = captureHostLogs();
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);

    InitializeGameSingletons();
    try {
      // 1. UpdateSystem
      const badUpdater: IUpdate = {
        Update() {
          return Promise.reject(new Error("async update boom")) as unknown as void;
        },
      };
      UpdateSystem.Instance.Add(badUpdater);
      UpdateSystem.Instance.__update();
      UpdateSystem.Instance.Remove(badUpdater);

      // 2. CommitPreparedTransfer (Capture, Prepare, Commit)
      expect(() =>
        CommitPreparedTransfer({
          Capture: () => Promise.reject(new Error("async capture boom")),
          Prepare: () => ({}),
          Commit: () => undefined,
          Rollback: () => undefined,
        }),
      ).toThrow("entity transfer capture must be synchronous");

      expect(() =>
        CommitPreparedTransfer({
          Capture: () => 1,
          Prepare: () => Promise.reject(new Error("async prepare boom")),
          Commit: () => undefined,
          Rollback: () => undefined,
        }),
      ).toThrow("entity transfer prepare must be synchronous");

      expect(() =>
        CommitPreparedTransfer({
          Capture: () => 1,
          Prepare: () => ({ ok: true }),
          Commit: () => Promise.reject(new Error("async commit boom")) as unknown as void,
          Rollback: () => undefined,
        }),
      ).toThrow("entity transfer commit must be synchronous");

      // 3. TransferStagingRegistry (Prepare, Commit)
      const staging = new TransferStagingRegistry<{ id: number }>();
      expect(() =>
        staging.Prepare(
          "async-prep",
          "fp",
          () => Promise.reject(new Error("async staged prepare boom")) as unknown as { id: number },
          () => undefined,
        ),
      ).toThrow("transfer staging prepare must be synchronous");

      staging.Prepare("async-commit", "fp", () => ({ id: 1 }), () => undefined);
      expect(() =>
        staging.Commit(
          "async-commit",
          () => Promise.reject(new Error("async staged commit boom")),
        ),
      ).toThrow("transfer staging commit must be synchronous");
      staging.Dispose();

      // 4. GameModuleSystem.configureGameModuleServices
      defineGameModule({
        id: "org.batch1.sync-guard",
        version: "1.0.0",
        processServices: {
          configure: () => Promise.reject(new Error("async configure boom")) as unknown as void,
          takeMetrics: () => ({}),
        },
      });
      sealGameModules([{ id: "org.batch1.sync-guard", version: "1.0.0" }]);
      expect(() => configureGameModuleServices({ name: "sync-guard" })).toThrow(
        "module process configure must return void synchronously",
      );

      // 5. MigrateVersionedEntityPayload
      const codec: VersionedEntityCodec<Uint8Array, Uint8Array> = {
        recordNamespace: "batch1",
        schema: "batch1.item",
        schemaVersion: 2,
        migrations: [
          {
            fromVersion: 1,
            toVersion: 2,
            Migrate: () =>
              Promise.reject(new Error("async migration boom")) as unknown as Uint8Array,
          },
        ],
        Capture: (v) => v,
        Encode: (v) => v,
        Decode: (v) => v,
      };
      expect(() =>
        MigrateVersionedEntityPayload(codec, "batch1.item", 1, new Uint8Array([1, 2])),
      ).toThrow("entity schema migration must return Uint8Array synchronously");

      // Wait a few macrotasks/microtasks to confirm zero unhandled rejections surface.
      await new Promise((resolve) => setTimeout(resolve, 20));
      expect(unhandled).toEqual([]);
      const loggedMessages = capture.logs.map((entry) => entry.message);
      expect(loggedMessages).toContain("async update callback continued after rejection");
      expect(loggedMessages).toContain("async entity transfer hook continued after rejection");
      expect(loggedMessages).toContain("async module process configure continued after rejection");
      expect(loggedMessages).toContain("async entity schema migration continued after rejection");
    } finally {
      process.off("unhandledRejection", onUnhandled);
      SingletonRegistry.DestroyAll();
      capture.restore();
    }
  });
});
