import { afterEach, describe, expect, test, vi } from "vitest";
import { Logger } from "../../app/core/logging/Logger";
import { ActorLocationEnvelopeHeaderBytes } from "../../app/core/process/ActorLocation";
import { EntryScene } from "../../app/core/process/EntryScene";
import { ProcessRuntime } from "../../app/core/process/ProcessRuntime";
import { entryScene } from "../../app/core/process/registry";
import { SceneCallContext } from "../../app/core/process/context";
import type { LocalSceneRouter, RuntimeEntrySceneConfig, SceneConfig } from "../../app/core/process/types";
import { BinaryWriter } from "../../app/core/protocol/binary";
import { defineMessage, type Codec, type IRequest, type IResponse } from "../../app/core/protocol/message";
import { packFrame, ProtocolRegistry } from "../../app/core/protocol/registry";
import { defineRpc } from "../../app/core/protocol/rpc";
import { RpcError } from "../../app/core/protocol/RpcError";
import { SystemErrCode } from "../../app/core/protocol/SystemErrCode";
import { ProcessHost } from "../../app/core/runtime/host";
import { actor } from "../../app/core/runtime/metadata";
import { ActorUnit } from "../../app/core/runtime/Unit";
import { captureHostLogs } from "./helpers/capture_host_logs";

// 仅夹具使用的边界 Codec；真实业务仍走生成协议。 / Boundary-only fixture codec; real gameplay uses generated protocols.
const jsonCodec = <T>(): Codec<T> => ({
  encode: (value) => new TextEncoder().encode(JSON.stringify(value)),
  decode: (bytes) => (bytes.length ? JSON.parse(new TextDecoder().decode(bytes)) : {}) as T,
});

const rawBytesCodec: Codec<{ data: Uint8Array }> = {
  encode: (value) => value.data,
  decode: (bytes) => ({ data: bytes }),
};

interface PingReq extends IRequest {
  seq: number;
}
interface PingResp extends IResponse {
  seq: number;
}

const LocalPing = defineRpc({
  name: "Batch1.LocalPing",
  requestCode: 61800,
  responseCode: 61801,
  requestCodec: jsonCodec<PingReq>(),
  responseCodec: jsonCodec<PingResp>(),
});

const ActorOneWay = defineMessage({
  name: "Batch1.ActorOneWay",
  msgcode: 61802,
  codec: rawBytesCodec,
  routing: "actor-location",
  duringTransfer: "queue",
});

const ActorLatest = defineMessage({
  name: "Batch1.ActorLatest",
  msgcode: 61803,
  codec: rawBytesCodec,
  routing: "actor-location",
  forwarding: "latest",
});

const ActorQueuedRpc = defineRpc({
  name: "Batch1.ActorQueuedRpc",
  requestCode: 61804,
  responseCode: 61805,
  requestCodec: {
    encode: (value: PingReq) => {
      const w = new BinaryWriter();
      w.uint32(1, value.seq);
      w.uint32(90, value.rpcId);
      return w.finish();
    },
    decode: (bytes) => {
      const text = bytes.length;
      return { seq: text, rpcId: 0 };
    },
  },
  responseCodec: {
    encode: (value: PingResp) => {
      const w = new BinaryWriter();
      w.uint32(1, value.seq);
      w.uint32(90, value.rpcId);
      w.uint32(91, value.error);
      if (value.message !== undefined) w.string(92, value.message);
      return w.finish();
    },
    decode: jsonCodec<PingResp>().decode,
  },
  routing: "actor-location",
  duringTransfer: "queue",
});

const SimpleRpc = defineRpc({
  name: "Batch1.SimpleRpc",
  requestCode: 61806,
  responseCode: 61807,
  requestCodec: jsonCodec<PingReq>(),
  responseCodec: jsonCodec<PingResp>(),
});

const SimpleMessage = defineMessage({
  name: "Batch1.SimpleMessage",
  msgcode: 61808,
  codec: jsonCodec<{ seq: number }>(),
});

@actor({ mailbox: "ordered" })
class TargetActor extends ActorUnit {}

let activeGate: IsolationGateScene;
let activeMap: IsolationMapScene;

@entryScene("Batch1IsolationGate")
class IsolationGateScene extends EntryScene {
  readonly handledPings: number[] = [];
  readonly closedConnections: number[] = [];
  throwRawOnSeq: number | undefined;

  constructor(config: RuntimeEntrySceneConfig) {
    super(
      config,
      [LocalPing, ActorQueuedRpc, SimpleRpc],
      [ActorOneWay, ActorLatest, SimpleMessage],
    );
  }

  protected override onStart(): void {
    activeGate = this;
  }

  protected override disconnectClient(connectionId: number): void {
    this.closedConnections.push(connectionId);
  }

  protected override onClientReceive(connectionId: number): void {
    if (this.throwRawOnSeq !== undefined && connectionId === this.throwRawOnSeq) {
      throw new Error(`injected sync ingress crash on conn ${connectionId}`);
    }
  }

  bindRemoteActor(connectionId: number, remoteScene: SceneConfig, instanceId = 101): void {
    this.actorLocations.bindConnection(connectionId, { scene: remoteScene, instanceId });
  }

  startTransfer(connectionId: number): void {
    this.beginActorTransfer(connectionId);
  }

  completeTransfer(connectionId: number): void {
    this.finishActorTransfer(connectionId);
  }

  protected override registerHandlers(): void {
    this.registry.register(LocalPing.requestCode, {
      responseCode: LocalPing.responseCode,
      decode: LocalPing.requestCodec.decode,
      encode: LocalPing.responseCodec.encode,
      handle: (req) => {
        this.handledPings.push(req.seq);
        return { rpcId: req.rpcId, error: 0, seq: req.seq };
      },
    });
  }
}

@entryScene("Batch1UnorderedIsolationGate")
class UnorderedIsolationGateScene extends IsolationGateScene {
  protected override readonly mailbox = "unordered" as const;
}

@entryScene("Batch1IsolationMap")
class IsolationMapScene extends EntryScene {
  actor!: TargetActor;
  readonly receivedOneWaySizes: number[] = [];

  constructor(config: RuntimeEntrySceneConfig) {
    super(config, [LocalPing, ActorQueuedRpc], [ActorOneWay, ActorLatest]);
  }

  protected override onStart(): void {
    activeMap = this;
    this.actor = this.SpawnActor(1, TargetActor);
  }

  protected override registerHandlers(): void {
    this.registry.register(LocalPing.requestCode, {
      responseCode: LocalPing.responseCode,
      decode: LocalPing.requestCodec.decode,
      encode: LocalPing.responseCodec.encode,
      handle: (req) => ({ rpcId: req.rpcId, error: 0, seq: req.seq }),
    });
    this.registry.registerMessage(ActorOneWay.msgcode, {
      decode: ActorOneWay.codec.decode,
      handle: (msg) => {
        this.receivedOneWaySizes.push(msg.data.length);
      },
    });
  }
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("T-P0-2 EntryScene runtime isolation", () => {
  test("F-15 / T-P0-2: client one-way actor-location frame in (1 MiB - 22B .. 1 MiB] fails cleanly without crashing ordered drain", async () => {
    const capture = captureHostLogs();
    const gateConfig: SceneConfig = {
      name: "gate-iso",
      sceneType: "Batch1IsolationGate",
      innerIp: "127.0.0.1",
      port: 22101,
    };
    const remoteMapConfig: SceneConfig = {
      name: "remote-map",
      sceneType: "Batch1IsolationMap",
      innerIp: "127.0.0.2",
      port: 22102,
    };
    const runtime = new ProcessRuntime({
      process: { name: "p0-2-oversize" },
      scenes: [gateConfig],
      knownScenes: [gateConfig, remoteMapConfig],
      tickMs: 50,
    });
    await runtime.start();
    try {
      // Frame length is 1 MiB - 20B (valid client frame <= 1 MiB), which becomes 1 MiB + 2B after the 22B ActorLocation envelope header.
      expect(ActorLocationEnvelopeHeaderBytes).toBe(22);
      const nearLimitPayload = new Uint8Array(1_048_576 - 22);
      const nearLimitFrame = packFrame(ActorOneWay.msgcode, nearLimitPayload);
      expect(nearLimitFrame.length).toBe(1_048_576 - 20);

      activeGate.bindRemoteActor(10, remoteMapConfig, 77);
      const followUpPing = packFrame(
        LocalPing.requestCode,
        LocalPing.requestCodec.encode({ rpcId: 5, seq: 42 }),
      );

      runtime.pushHostFrame(0, 10, nearLimitFrame);
      runtime.pushHostFrame(0, 11, followUpPing);

      const update = await runtime.update(true, true);
      expect(activeGate.handledPings).toEqual([42]);
      expect(activeGate.closedConnections).toEqual([]);
      expect(update.outbound).toHaveLength(1);
      expect(LocalPing.responseCodec.decode(update.outbound[0]!.frame.subarray(2))).toMatchObject({
        rpcId: 5,
        error: 0,
        seq: 42,
      });
      expect(update.metrics[0]!.systemErrors).toBe(1);
      expect(
        capture.logs.some(
          (entry) =>
            entry.message === "protocol error" &&
            entry.attributes.errorCode === SystemErrCode.SceneCallFailed &&
            String(entry.attributes.detail).includes("actor location send failed"),
        ),
      ).toBe(true);
    } finally {
      capture.restore();
      await runtime.stop();
    }
  });

  test("T-P0-2: dispatchActorLocationFrame preserves synchronous 1011 SceneOverloaded to close external client connection", async () => {
    const gateConfig: SceneConfig = {
      name: "gate-ovl",
      sceneType: "Batch1IsolationGate",
      innerIp: "127.0.0.1",
      port: 22103,
    };
    const remoteMapConfig: SceneConfig = {
      name: "remote-ovl",
      sceneType: "Batch1IsolationMap",
      innerIp: "127.0.0.2",
      port: 22104,
    };
    const runtime = new ProcessRuntime({
      process: { name: "p0-2-overload" },
      scenes: [gateConfig],
      knownScenes: [gateConfig, remoteMapConfig],
      tickMs: 50,
    });
    await runtime.start();
    try {
      activeGate.bindRemoteActor(20, remoteMapConfig, 88);
      const ctx = Reflect.get(activeGate, "ctx") as SceneCallContext;
      vi.spyOn(ctx, "sendFrame").mockImplementation(() => {
        throw new RpcError(SystemErrCode.SceneOverloaded, "simulated overload");
      });

      const oneWay = packFrame(ActorOneWay.msgcode, new Uint8Array([1, 2, 3]));
      const ping = packFrame(
        LocalPing.requestCode,
        LocalPing.requestCodec.encode({ rpcId: 9, seq: 99 }),
      );
      runtime.pushHostFrame(0, 20, oneWay);
      runtime.pushHostFrame(0, 21, ping);

      const update = await runtime.update(true, true);
      expect(activeGate.closedConnections).toEqual([20]);
      expect(activeGate.handledPings).toEqual([99]);
      expect(update.outbound).toHaveLength(1);
    } finally {
      await runtime.stop();
    }
  });

  test("T-P0-2: drainOrdered logs and continues draining subsequent frames after a synchronous throw once started, while respecting frame budget", async () => {
    const capture = captureHostLogs();
    const gateConfig: SceneConfig = {
      name: "gate-drain",
      sceneType: "Batch1IsolationGate",
      innerIp: "127.0.0.1",
      port: 22105,
    };
    const runtime = new ProcessRuntime({
      process: { name: "p0-2-drain" },
      scenes: [gateConfig],
      knownScenes: [gateConfig],
      tickMs: 50,
    });
    await runtime.start();
    try {
      activeGate.throwRawOnSeq = 100;
      const ping = (seq: number) =>
        packFrame(LocalPing.requestCode, LocalPing.requestCodec.encode({ rpcId: seq, seq }));

      runtime.pushHostFrame(0, 100, ping(1));
      runtime.pushHostFrame(0, 101, ping(2));
      runtime.pushHostFrame(0, 102, ping(3));

      // Budget of 2 consumes crashing frame #1 and healthy frame #2, leaving frame #3 for next pump.
      const processedFirst = activeGate.__pumpMailbox(2);
      expect(processedFirst).toBe(2);
      expect(activeGate.handledPings).toEqual([2]);
      expect(
        capture.logs.some(
          (entry) =>
            entry.message === "ordered handler failed" &&
            entry.attributes.scene === "gate-drain" &&
            (entry.attributes.error as { message?: string })?.message?.includes(
              "injected sync ingress crash on conn 100",
            ),
        ),
      ).toBe(true);

      const processedSecond = activeGate.__pumpMailbox(2);
      expect(processedSecond).toBe(1);
      expect(activeGate.handledPings).toEqual([2, 3]);
    } finally {
      capture.restore();
      await runtime.stop();
    }
  });

  test("T-P0-2: flushLatestActorLocationFrames does not increment forwarded/batches when synchronous sendFrame throws", async () => {
    const capture = captureHostLogs();
    const gateConfig: SceneConfig = {
      name: "gate-latest",
      sceneType: "Batch1IsolationGate",
      innerIp: "127.0.0.1",
      port: 22106,
    };
    const remoteMapConfig: SceneConfig = {
      name: "remote-latest",
      sceneType: "Batch1IsolationMap",
      innerIp: "127.0.0.2",
      port: 22107,
    };
    const runtime = new ProcessRuntime({
      process: { name: "p0-2-latest" },
      scenes: [gateConfig],
      knownScenes: [gateConfig, remoteMapConfig],
      tickMs: 50,
    });
    await runtime.start();
    let nowSpy: ReturnType<typeof vi.spyOn> | undefined;
    try {
      activeGate.bindRemoteActor(30, remoteMapConfig, 55);
      const ctx = Reflect.get(activeGate, "ctx") as SceneCallContext;
      vi.spyOn(ctx, "sendFrame").mockImplementation(() => {
        throw new RpcError(SystemErrCode.SceneCallFailed, "sync send failure");
      });

      const baseNow = performance.now();
      nowSpy = vi.spyOn(performance, "now").mockReturnValue(baseNow);
      runtime.pushHostFrame(0, 30, packFrame(ActorLatest.msgcode, new Uint8Array([1, 2, 3, 4])));
      await runtime.update(false, true);

      // Advance past LATEST_ACTOR_FORWARD_WINDOW_MS (20ms) to force flush.
      nowSpy.mockReturnValue(baseNow + 30);
      const update = await runtime.update(true, true);
      const metric = update.metrics[0]!.customMetrics?.find(
        (item) => item.name === "actor_latest_forward",
      );
      expect(metric?.values).toMatchObject({
        forwarded_total: 0,
        batches_total: 0,
        failed_batches_total: 1,
        failed_frames_total: 1,
      });
    } finally {
      nowSpy?.mockRestore();
      capture.restore();
      await runtime.stop();
    }
  });
});

describe("T-P1-2 finishActorTransfer per-item isolation", () => {
  test("T-P1-2: a synchronous throw on one queued transfer frame settles it and still drains remaining frames in order", async () => {
    const capture = captureHostLogs();
    const gateConfig: SceneConfig = {
      name: "gate-xfer",
      sceneType: "Batch1UnorderedIsolationGate",
      innerIp: "127.0.0.1",
      port: 22108,
    };
    const mapConfig: SceneConfig = {
      name: "map-xfer",
      sceneType: "Batch1IsolationMap",
      innerIp: "127.0.0.1",
      port: 22109,
    };
    const runtime = new ProcessRuntime({
      process: { name: "p1-2-transfer" },
      scenes: [gateConfig, mapConfig],
      knownScenes: [gateConfig, mapConfig],
      tickMs: 50,
    });
    await runtime.start();
    try {
      activeGate.bindRemoteActor(40, mapConfig, activeMap.actor.InstanceId);
      activeGate.startTransfer(40);

      // Queue: [one-way #1 (will throw 1011 synchronously), RPC #2 (will throw sync), one-way #3 (must succeed)]
      const oneWay1 = packFrame(ActorOneWay.msgcode, new Uint8Array([1]));
      const rpc2 = packFrame(
        ActorQueuedRpc.requestCode,
        ActorQueuedRpc.requestCodec.encode({ rpcId: 77, seq: 2 }),
      );
      const oneWay3 = packFrame(ActorOneWay.msgcode, new Uint8Array([1, 2, 3]));

      runtime.pushHostFrame(0, 40, oneWay1);
      runtime.pushHostFrame(0, 40, rpc2);
      runtime.pushHostFrame(0, 40, oneWay3);
      await runtime.update(false, true);

      const ctx = Reflect.get(activeGate, "ctx") as SceneCallContext;
      const originalSend = ctx.sendFrame.bind(ctx);
      let sendCalls = 0;
      vi.spyOn(ctx, "sendFrame").mockImplementation((target, frame, opts) => {
        sendCalls += 1;
        if (sendCalls === 1) {
          throw new RpcError(SystemErrCode.SceneOverloaded, "first queued one-way overloaded");
        }
        return originalSend(target, frame, opts);
      });
      vi.spyOn(ctx, "callActorFrame").mockImplementation(() => {
        throw new RpcError(SystemErrCode.SceneCallFailed, "second queued rpc threw synchronously");
      });

      expect(() => activeGate.completeTransfer(40)).not.toThrow();
      for (let i = 0; i < 10; i++) await Promise.resolve();

      const update = await runtime.update(true, true);
      // One-way #3 still reached ctx.sendFrame after #1 and #2 both threw synchronously.
      expect(sendCalls).toBe(2);
      // Queued RPC #2 settled cleanly with an error response frame instead of hanging forever.
      expect(update.outbound).toHaveLength(1);
      expect(update.metrics[0]!.systemErrors).toBeGreaterThanOrEqual(2);
    } finally {
      capture.restore();
      await runtime.stop();
    }
  });
});

describe("T-P1-4 SceneCallContext error code preservation and cause chaining", () => {
  test("T-P1-4: preserves SceneNotFound (1008) and SceneOverloaded (1011) and attaches cause when wrapping other errors", async () => {
    const selfScene: SceneConfig = {
      name: "caller",
      sceneType: "Caller",
      innerIp: "127.0.0.1",
      port: 22120,
    };
    const targetScene: SceneConfig = {
      name: "target",
      sceneType: "Target",
      innerIp: "127.0.0.1",
      port: 22121,
    };

    let nextError: unknown = new RpcError(SystemErrCode.SceneNotFound, "scene disposed: target");
    const router: LocalSceneRouter = {
      hasLocalScene: () => true,
      callLocalScene: async () => {
        throw nextError;
      },
      sendLocalScene: () => {
        throw nextError;
      },
    };
    const ctx = new SceneCallContext(
      {
        process: { name: "p1-4" },
        self: selfScene,
        knownScenes: [selfScene, targetScene],
        tickMs: 50,
        processHost: new ProcessHost("p1-4"),
        localRouter: router,
      },
      router,
    );
    const frame = packFrame(SimpleMessage.msgcode, new Uint8Array([1]));

    // 1. Preserve SceneNotFound (1008)
    await expect(ctx.callFrame(targetScene, frame)).rejects.toMatchObject({
      code: SystemErrCode.SceneNotFound,
      message: "scene disposed: target",
    });
    expect(() => ctx.sendFrame(targetScene, frame)).toThrow(
      expect.objectContaining({ code: SystemErrCode.SceneNotFound }),
    );

    // 2. Preserve SceneOverloaded (1011)
    nextError = new RpcError(SystemErrCode.SceneOverloaded, "local overload");
    await expect(ctx.callFrame(targetScene, frame)).rejects.toMatchObject({
      code: SystemErrCode.SceneOverloaded,
    });
    expect(() => ctx.sendFrame(targetScene, frame)).toThrow(
      expect.objectContaining({ code: SystemErrCode.SceneOverloaded }),
    );

    // 3. Wrap non-RpcError into RpcError(SceneCallFailed) with cause attached
    const rawFailure = new Error("transport broke");
    nextError = rawFailure;
    let caughtCall: unknown;
    try {
      await ctx.callFrame(targetScene, frame);
    } catch (error) {
      caughtCall = error;
    }
    expect(caughtCall).toBeInstanceOf(RpcError);
    expect((caughtCall as RpcError).code).toBe(SystemErrCode.SceneCallFailed);
    expect((caughtCall as Error & { cause?: unknown }).cause).toBe(rawFailure);

    let caughtSend: unknown;
    try {
      ctx.sendFrame(targetScene, frame);
    } catch (error) {
      caughtSend = error;
    }
    expect(caughtSend).toBeInstanceOf(RpcError);
    expect((caughtSend as RpcError).code).toBe(SystemErrCode.SceneCallFailed);
    expect((caughtSend as Error & { cause?: unknown }).cause).toBe(rawFailure);
  });
});

describe("T-P0-1 ProtocolRegistry full error logging and Logger serialization", () => {
  test("T-P0-1: ProtocolRegistry preserves wire response.message while logging full Error object on system/decode/one-way failures", async () => {
    const capture = captureHostLogs();
    try {
      const registry = new ProtocolRegistry();
      const logger = new Logger("test:protocol", { category: "framework" });

      const rootCause = new Error("db socket reset");
      const handlerFailure = new Error("sensitive db detail", { cause: rootCause });
      registry.register(SimpleRpc.requestCode, {
        responseCode: SimpleRpc.responseCode,
        decode: SimpleRpc.requestCodec.decode,
        encode: SimpleRpc.responseCodec.encode,
        handle: (req) => {
          if (req.seq === 1) throw handlerFailure;
          throw new RpcError(10001, "business rejection");
        },
      });
      registry.registerMessage(SimpleMessage.msgcode, {
        decode: SimpleMessage.codec.decode,
        handle: () => {
          throw new Error("one-way boom");
        },
      });

      // System error RPC: wire message is unchanged, structured log includes full error + cause + stack.
      const rpcFrame = packFrame(
        SimpleRpc.requestCode,
        SimpleRpc.requestCodec.encode({ rpcId: 12, seq: 1 }),
      );
      const replyFrame = await registry.handle(rpcFrame, { logger });
      expect(replyFrame).toBeDefined();
      const decoded = SimpleRpc.responseCodec.decode(replyFrame!.subarray(2));
      expect(decoded).toMatchObject({
        rpcId: 12,
        error: SystemErrCode.HandlerFailed,
        message: "sensitive db detail",
      });

      const rpcLog = capture.logs.find(
        (entry) => entry.message === "protocol error" && entry.attributes.rpcId === 12,
      );
      expect(rpcLog).toBeDefined();
      expect(rpcLog!.attributes.errorCode).toBe(SystemErrCode.HandlerFailed);
      expect(rpcLog!.attributes.detail).toBe("sensitive db detail");
      expect(rpcLog!.attributes.error).toMatchObject({
        name: "Error",
        message: "sensitive db detail",
        cause: {
          name: "Error",
          message: "db socket reset",
        },
      });
      expect(typeof (rpcLog!.attributes.error as { stack?: string }).stack).toBe("string");

      // Business error (>= 10000): wire message unchanged, not logged as system error.
      const bizFrame = packFrame(
        SimpleRpc.requestCode,
        SimpleRpc.requestCodec.encode({ rpcId: 13, seq: 2 }),
      );
      const bizReply = await registry.handle(bizFrame, { logger });
      expect(SimpleRpc.responseCodec.decode(bizReply!.subarray(2))).toMatchObject({
        rpcId: 13,
        error: 10001,
        message: "business rejection",
      });
      expect(capture.logs.some((entry) => entry.attributes.rpcId === 13)).toBe(false);

      // One-way handler error logs full error object.
      const msgFrame = packFrame(SimpleMessage.msgcode, SimpleMessage.codec.encode({ seq: 1 }));
      await registry.handle(msgFrame, { logger });
      const msgLog = capture.logs.find(
        (entry) =>
          entry.message === "protocol error" &&
          entry.attributes.msgcode === SimpleMessage.msgcode,
      );
      expect(msgLog?.attributes.error).toMatchObject({
        name: "Error",
        message: "one-way boom",
      });

      // RPC and one-way decode failures also log full error object.
      const badRpcFrame = packFrame(SimpleRpc.requestCode, new TextEncoder().encode("{bad-json"));
      const badRpcReply = await registry.handle(badRpcFrame, { logger });
      expect(badRpcReply).toBeDefined();
      expect(
        capture.logs.some(
          (entry) =>
            entry.message === "protocol error" &&
            entry.attributes.errorCode === SystemErrCode.DecodeFailed &&
            entry.attributes.msgcode === SimpleRpc.requestCode &&
            (entry.attributes.error as { name?: string })?.name === "SyntaxError",
        ),
      ).toBe(true);

      const badMsgFrame = packFrame(SimpleMessage.msgcode, new TextEncoder().encode("{bad-json"));
      await registry.handle(badMsgFrame, { logger });
      expect(
        capture.logs.some(
          (entry) =>
            entry.message === "protocol error" &&
            entry.attributes.errorCode === SystemErrCode.DecodeFailed &&
            entry.attributes.msgcode === SimpleMessage.msgcode &&
            (entry.attributes.error as { name?: string })?.name === "SyntaxError",
        ),
      ).toBe(true);
    } finally {
      capture.restore();
    }
  });

  test("T-P0-1 / F-07: Logger serializes Error code, nested cause, AggregateError, circular plain objects, shared DAGs, and depth limit of 4", () => {
    const capture = captureHostLogs();
    try {
      const logger = new Logger("test:logger", { category: "framework" });

      // 1. Cycle protection (self-cycle + mutual cycle + plain-object back-ref)
      const selfCycle = new Error("self") as Error & { cause?: unknown };
      selfCycle.cause = selfCycle;
      logger.error("self-cycle", { error: selfCycle });
      expect(capture.logs.at(-1)?.attributes.error).toMatchObject({
        name: "Error",
        message: "self",
        cause: "[Circular]",
      });

      const objBackRef = new Error("obj-back") as Error & { cause?: unknown };
      objBackRef.cause = { back: objBackRef };
      logger.error("obj-back", { error: objBackRef });
      expect(capture.logs.at(-1)?.attributes.error).toMatchObject({
        name: "Error",
        message: "obj-back",
        cause: { back: "[Circular]" },
      });

      // 2. Depth bound (max 4 levels: depth 0, 1, 2, 3 serialized; depth 4 truncated)
      const e5 = new Error("level-5");
      const e4 = new Error("level-4", { cause: e5 });
      const e3 = new Error("level-3", { cause: e4 });
      const e2 = new Error("level-2", { cause: e3 });
      const e1 = new Error("level-1", { cause: e2 });
      const e0 = new Error("level-0", { cause: e1 });
      logger.error("deep-chain", { error: e0 });
      expect(capture.logs.at(-1)?.attributes.error).toMatchObject({
        message: "level-0",
        cause: {
          message: "level-1",
          cause: {
            message: "level-2",
            cause: {
              message: "level-3",
              cause: "[Truncated]",
            },
          },
        },
      });

      // 3. Error.code (string & number) + AggregateError bounded to 16 items
      const manyErrors = Array.from({ length: 20 }, (_, idx) => {
        const item = new Error(`err-${idx}`) as Error & { code?: number | string };
        item.code = idx === 0 ? "E_CUSTOM" : idx;
        return item;
      });
      const agg = new AggregateError(manyErrors, "many failures");
      logger.error("aggregate", { error: agg });
      const aggOut = capture.logs.at(-1)?.attributes.error as {
        name: string;
        message: string;
        errors: Array<{ message: string; code?: string | number }>;
        truncatedErrors?: number;
      };
      expect(aggOut.name).toBe("AggregateError");
      expect(aggOut.errors).toHaveLength(16);
      expect(aggOut.errors[0]).toMatchObject({ message: "err-0", code: "E_CUSTOM" });
      expect(aggOut.errors[1]).toMatchObject({ message: "err-1", code: 1 });
      expect(aggOut.truncatedErrors).toBe(4);

      // 4. RpcError code + cause
      const rpcErr = new RpcError(SystemErrCode.SceneCallFailed, "rpc boom");
      Object.defineProperty(rpcErr, "cause", { value: new Error("root"), configurable: true });
      logger.error("rpc-err", { error: rpcErr });
      expect(capture.logs.at(-1)?.attributes.error).toMatchObject({
        name: "RpcError",
        code: SystemErrCode.SceneCallFailed,
        message: "rpc boom",
        cause: { message: "root" },
      });

      // 5. F-07(a): Circular plain object & array inside Error.cause and log fields preserve sibling metadata without serializationError
      const circularObj: Record<string, unknown> = { label: "ctx", count: 9n };
      circularObj.self = circularObj;
      const circularArr: unknown[] = ["head"];
      circularArr.push(circularArr);
      const errWithCircularCause = new Error("cause-has-cycle", {
        cause: { obj: circularObj, arr: circularArr },
      });
      logger.error("circular-fields", {
        scene: "map-7",
        traceId: "trace-circular",
        error: errWithCircularCause,
        payload: circularObj,
      });
      const circularEntry = capture.logs.at(-1)?.attributes;
      expect(circularEntry?.serializationError).toBeUndefined();
      expect(circularEntry?.scene).toBe("map-7");
      expect(circularEntry?.traceId).toBe("trace-circular");
      expect(circularEntry?.error).toMatchObject({
        name: "Error",
        message: "cause-has-cycle",
        cause: {
          obj: { label: "ctx", count: "9", self: "[Circular]" },
          arr: ["head", "[Circular]"],
        },
      });
      expect(circularEntry?.payload).toEqual({
        label: "ctx",
        count: "9",
        self: "[Circular]",
      });

      // 6. F-07(b): Shared non-circular DAG references serialize in full on every branch
      const sharedErr = new Error("shared-timeout");
      const sharedMeta = { retryable: true, attempt: 2 };
      const retryAgg = new AggregateError([sharedErr, sharedErr], "retries");
      logger.error("shared-dag", {
        error: retryAgg,
        first: sharedErr,
        second: sharedErr,
        metaA: sharedMeta,
        metaB: sharedMeta,
      });
      const dagEntry = capture.logs.at(-1)?.attributes;
      expect(dagEntry?.error).toMatchObject({
        name: "AggregateError",
        message: "retries",
        errors: [
          { name: "Error", message: "shared-timeout" },
          { name: "Error", message: "shared-timeout" },
        ],
      });
      expect(dagEntry?.first).toMatchObject({ name: "Error", message: "shared-timeout" });
      expect(dagEntry?.second).toMatchObject({ name: "Error", message: "shared-timeout" });
      expect(dagEntry?.metaA).toEqual({ retryable: true, attempt: 2 });
      expect(dagEntry?.metaB).toEqual({ retryable: true, attempt: 2 });

      // 7. F-07(c): Plain-object wrappers inside Error.cause cannot reset MAX_ERROR_DEPTH (4)
      const wrapped4 = new Error("wrapped-4");
      const wrapped3 = new Error("wrapped-3", { cause: { inner: wrapped4 } });
      const wrapped2 = new Error("wrapped-2", { cause: { inner: wrapped3 } });
      const wrapped1 = new Error("wrapped-1", { cause: { inner: wrapped2 } });
      const wrapped0 = new Error("wrapped-0", { cause: { inner: wrapped1 } });
      logger.error("wrapped-error-depth", { error: wrapped0 });
      expect(capture.logs.at(-1)?.attributes.error).toMatchObject({
        message: "wrapped-0",
        cause: {
          inner: {
            message: "wrapped-1",
            cause: {
              inner: {
                message: "wrapped-2",
                cause: {
                  inner: {
                    message: "wrapped-3",
                    cause: {
                      inner: "[Truncated]",
                    },
                  },
                },
              },
            },
          },
        },
      });

      // 8. General deep plain-object nesting is bounded by MAX_OBJECT_DEPTH (12) while normal built-ins serialize safely
      let deep: Record<string, unknown> = { leaf: "ok" };
      for (let i = 0; i < 15; i += 1) deep = { next: deep };
      const stamp = new Date("2026-12-04T00:00:00.000Z");
      logger.error("deep-object-and-builtins", {
        deep,
        stamp,
        bytes: new Uint8Array([1, 2]),
        normal: { a: { b: { c: 3 } } },
      });
      const builtInEntry = capture.logs.at(-1)?.attributes;
      expect(builtInEntry?.serializationError).toBeUndefined();
      expect(builtInEntry?.stamp).toBe("2026-12-04T00:00:00.000Z");
      expect(builtInEntry?.bytes).toEqual({ "0": 1, "1": 2 });
      expect(builtInEntry?.normal).toEqual({ a: { b: { c: 3 } } });
      let cursor: unknown = builtInEntry?.deep;
      let steps = 0;
      while (cursor && typeof cursor === "object" && "next" in cursor) {
        cursor = (cursor as { next: unknown }).next;
        steps += 1;
      }
      expect(cursor).toBe("[Truncated]");
      expect(steps).toBeLessThanOrEqual(12);
    } finally {
      capture.restore();
    }
  });

  test("F-07 / P2-2: Logger passes property key to toJSON(key) and traverses objects whose toJSON returns this", () => {
    const capture = captureHostLogs();
    try {
      const logger = new Logger("test:logger-tojson", { category: "framework" });

      const selfReturning = {
        value: 7,
        nested: { count: 9n },
        toJSON() {
          return this;
        },
      };
      const keyObserver = {
        tag: {
          toJSON(key: string) {
            return { receivedKey: key };
          },
        },
        items: [
          {
            toJSON(key: string) {
              return `idx:${key}`;
            },
          },
        ],
      };
      const cyclicSelfReturning: Record<string, unknown> = {
        label: "loop",
        toJSON() {
          return this;
        },
      };
      cyclicSelfReturning.self = cyclicSelfReturning;

      logger.error("tojson-semantics", {
        selfReturning,
        keyObserver,
        cyclicSelfReturning,
        error: new Error("cause-tojson", {
          cause: {
            toJSON(key: string) {
              return { causeKey: key };
            },
          },
        }),
      });

      const entry = capture.logs.at(-1)?.attributes;
      expect(entry?.serializationError).toBeUndefined();
      // Matches standard JSON.stringify(selfReturning): fields preserved without false "[Circular]".
      expect(entry?.selfReturning).toEqual({
        value: 7,
        nested: { count: "9" },
      });
      expect(entry?.keyObserver).toEqual({
        tag: { receivedKey: "tag" },
        items: ["idx:0"],
      });
      expect(entry?.cyclicSelfReturning).toEqual({
        label: "loop",
        self: "[Circular]",
      });
      expect(entry?.error).toMatchObject({
        message: "cause-tojson",
        cause: { causeKey: "cause" },
      });
    } finally {
      capture.restore();
    }
  });
});
