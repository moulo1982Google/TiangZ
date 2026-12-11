import { describe, expect, test, vi } from "vitest";

const host = vi.hoisted(() => {
  const deadlines = new Set<number>();
  let nextDeadline = 1;
  const bridge = globalThis as Record<string, unknown>;
  bridge.__hostPushOutboundPacked = () => {};
  bridge.__hostCloseConnection = () => {};
  bridge.__hostCreateShutdownDeadline = () => {
    const id = nextDeadline++;
    deadlines.add(id);
    return id;
  };
  bridge.__hostCancelDeadline = (id: number) => {
    if (!deadlines.delete(id)) throw new Error("Unknown shutdown deadline");
  };
  return { deadlines };
});
vi.mock("../../app/core/persistence/PrepareGlobalIds", () => ({
  PrepareGlobalIds: vi.fn(async () => undefined),
}));

import { ProcessRuntime } from "../../app/core/process/ProcessRuntime";
import { entrySceneInternals } from "../../app/core/process/EntryScene";
import { encodeActorLocationEnvelope } from "../../app/core/process/ActorLocation";
import { encodeTraceEnvelope } from "../../app/core/process/TraceEnvelope";
import { ResourceLeaseEnvelopeLayout } from "../../app/core/process/InternalFrameProtocol";
import { packFrame } from "../../app/core/protocol/registry";
import { BinaryReader, BinaryWriter } from "../../app/core/protocol/binary";
import {
  ActorUnit,
  CompareResourceLeaseEpoch,
  decodeResourceLeaseEnvelope,
  encodeResourceLeaseEnvelope,
  EntryScene,
  entryScene,
  HasResourceLeaseFenceCapability,
  RequireResourceLeaseFenceCapability,
  RESOURCE_LEASE_ENVELOPE_VERSION,
  RESOURCE_LEASE_FENCE_CAPABILITY,
  ResourceEpochFenceTable,
  ResourceLeaseEnvelopeMsgCode,
  RpcError,
  rpcHandler,
  SystemErrCode,
  unitMessageHandler,
  unitRpcHandler,
  actor,
  type ActorLocationTarget,
  type IActorLocationRequest,
  type IActorLocationResponse,
  type IMessage,
  type IRequest,
  type IResponse,
  type MessageDescriptor,
  type ProtocolContext,
  type ResourceLeaseCredential,
  type RpcDescriptor,
  type RuntimeEntrySceneConfig,
  type SceneCallOptions,
  type SceneRpcHandler,
  type UnitMessageHandler,
  type UnitRpcHandler,
} from "../../app/core/public";

interface Deferred<T> {
  readonly promise: Promise<T>;
  resolve(value: T): void;
}

function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

interface LeasePingReq extends IRequest {
  value: number;
  suspend?: boolean;
}

interface LeasePingResp extends IResponse {
  value: number;
}

const leasePingReqCodec = {
  encode(msg: LeasePingReq): Uint8Array {
    const w = new BinaryWriter();
    w.uint32(1, msg.value);
    w.bool(2, msg.suspend);
    w.uint32(90, msg.rpcId);
    return w.finish();
  },
  decode(bytes: Uint8Array): LeasePingReq {
    const r = new BinaryReader(bytes);
    const msg: LeasePingReq = { value: 0 };
    while (!r.eof()) {
      const tag = r.tag();
      if (tag.fieldNo === 1) msg.value = r.uint32();
      else if (tag.fieldNo === 2) msg.suspend = r.bool();
      else if (tag.fieldNo === 90) msg.rpcId = r.uint32();
      else r.skip(tag.wireType);
    }
    return msg;
  },
};

const leasePingRespCodec = {
  encode(msg: LeasePingResp): Uint8Array {
    const w = new BinaryWriter();
    w.uint32(1, msg.value);
    w.uint32(90, msg.rpcId ?? 0);
    w.int32(91, msg.error ?? 0);
    w.string(92, msg.message ?? "");
    return w.finish();
  },
  decode(bytes: Uint8Array): LeasePingResp {
    const r = new BinaryReader(bytes);
    const msg: LeasePingResp = { value: 0 };
    while (!r.eof()) {
      const tag = r.tag();
      if (tag.fieldNo === 1) msg.value = r.uint32();
      else if (tag.fieldNo === 90) msg.rpcId = r.uint32();
      else if (tag.fieldNo === 91) msg.error = r.int32();
      else if (tag.fieldNo === 92) msg.message = r.string();
      else r.skip(tag.wireType);
    }
    return msg;
  },
};

const LeaseScenePingRpc: RpcDescriptor<LeasePingReq, LeasePingResp> = {
  name: "LeaseScenePingRpc",
  requestCode: 49_101,
  responseCode: 49_102,
  requestCodec: leasePingReqCodec,
  responseCodec: leasePingRespCodec,
};

interface ActorFenceReq extends IActorLocationRequest {
  value: number;
  suspend?: boolean;
}

interface ActorFenceResp extends IActorLocationResponse {
  value: number;
}

const LeaseActorPingRpc: RpcDescriptor<ActorFenceReq, ActorFenceResp> = {
  name: "LeaseActorPingRpc",
  requestCode: 49_103,
  responseCode: 49_104,
  requestCodec: leasePingReqCodec,
  responseCodec: leasePingRespCodec,
  routing: "actor-location",
};

interface ActorLatestMoveMsg extends IMessage {
  seq: number;
}

const actorLatestMoveCodec = {
  encode(msg: ActorLatestMoveMsg): Uint8Array {
    const w = new BinaryWriter();
    w.uint32(1, msg.seq);
    return w.finish();
  },
  decode(bytes: Uint8Array): ActorLatestMoveMsg {
    const r = new BinaryReader(bytes);
    const msg: ActorLatestMoveMsg = { seq: 0 };
    while (!r.eof()) {
      const tag = r.tag();
      if (tag.fieldNo === 1) msg.seq = r.uint32();
      else r.skip(tag.wireType);
    }
    return msg;
  },
};

const LeaseActorLatestMoveMsg: MessageDescriptor<ActorLatestMoveMsg> = {
  name: "LeaseActorLatestMoveMsg",
  msgcode: 49_105,
  codec: actorLatestMoveCodec,
  routing: "actor-location",
  forwarding: "latest",
};

@actor({ mailbox: "ordered" })
class LeaseTestActor extends ActorUnit {
  appliedValues: number[] = [];
  appliedLatestSeqs: number[] = [];
  pendingGate?: Deferred<void>;
  startedGate?: Deferred<void>;
  ownerScene?: LeaseFenceFixtureScene;
}

const scenes = new Map<string, LeaseFenceFixtureScene>();
const legacyScenes = new Map<string, LegacyCapabilityGateScene>();

@entryScene("LegacyCapabilityGateScene")
class LegacyCapabilityGateScene extends EntryScene {
  constructor(config: RuntimeEntrySceneConfig) {
    super(config, [LeaseScenePingRpc, LeaseActorPingRpc], [LeaseActorLatestMoveMsg], {
      runtimeCapabilities: [],
    });
  }

  protected override onStart(): void {
    legacyScenes.set(this.self.name, this);
  }
}

@entryScene("LeaseFenceUnorderedScene")
class LeaseFenceUnorderedScene extends EntryScene {
  protected override readonly mailbox = "unordered" as const;
  actor?: LeaseTestActor;

  protected override onStart(): void {
    unorderedScenes.set(this.self.name, this);
    this.actor = this.SpawnActor(1, LeaseTestActor);
    this.actor.ownerScene = this as unknown as LeaseFenceFixtureScene;
  }
}

const unorderedScenes = new Map<string, LeaseFenceUnorderedScene>();

@entryScene("LeaseFenceFixtureScene")
class LeaseFenceFixtureScene extends EntryScene {
  sceneApplied: number[] = [];
  sceneGate?: Deferred<void>;
  sceneStarted?: Deferred<void>;
  actor?: LeaseTestActor;

  constructor(config: RuntimeEntrySceneConfig) {
    super(config, [LeaseScenePingRpc, LeaseActorPingRpc], [LeaseActorLatestMoveMsg]);
  }

  protected override onStart(): void {
    scenes.set(this.self.name, this);
    this.actor = this.SpawnActor(1, LeaseTestActor);
    this.actor.ownerScene = this;
  }

  bindForwardTarget(connectionId: number, target: ActorLocationTarget): void {
    this.actorLocations.unbindConnection(connectionId);
    this.actorLocations.bindConnection(connectionId, target);
  }
}

@rpcHandler(LeaseFenceFixtureScene, LeaseScenePingRpc)
class LeaseScenePingHandler implements SceneRpcHandler<
  LeaseFenceFixtureScene,
  LeasePingReq,
  LeasePingResp
> {
  async handle(
    scene: LeaseFenceFixtureScene,
    request: LeasePingReq,
    context: ProtocolContext,
  ): Promise<LeasePingResp> {
    if (request.suspend && scene.sceneGate) {
      scene.sceneStarted?.resolve();
      await scene.sceneGate.promise;
    }
    if (context.resourceLease) {
      scene.requireResourceLease(context.resourceLease);
    }
    scene.sceneApplied.push(request.value);
    return { rpcId: request.rpcId, error: 0, message: "", value: request.value };
  }
}

@unitRpcHandler(LeaseTestActor, LeaseActorPingRpc)
class LeaseActorPingHandler implements UnitRpcHandler<
  LeaseTestActor,
  ActorFenceReq,
  ActorFenceResp
> {
  async handle(
    unit: LeaseTestActor,
    request: ActorFenceReq,
    context: ProtocolContext,
  ): Promise<ActorFenceResp> {
    if (request.suspend && unit.pendingGate) {
      unit.startedGate?.resolve();
      await unit.pendingGate.promise;
    }
    if (context.resourceLease && unit.ownerScene) {
      unit.ownerScene.requireResourceLease(context.resourceLease);
    }
    unit.appliedValues.push(request.value);
    return { rpcId: request.rpcId, error: 0, message: "", value: request.value };
  }
}

@unitMessageHandler(LeaseTestActor, LeaseActorLatestMoveMsg)
class LeaseActorLatestMoveHandler implements UnitMessageHandler<
  LeaseTestActor,
  ActorLatestMoveMsg
> {
  handle(unit: LeaseTestActor, message: ActorLatestMoveMsg): void {
    unit.appliedLatestSeqs.push(message.seq);
  }
}

function makeCredential(overrides: Partial<ResourceLeaseCredential> = {}): ResourceLeaseCredential {
  return {
    tenantId: "tenant-alpha",
    resourceType: "map_instance",
    resourceId: "dungeon-42",
    authorityEra: 1n,
    epoch: 1n,
    ownerInstance: "maphost-a#1",
    ...overrides,
  };
}

function makeSceneConfig(name: string, port: number) {
  return {
    name,
    sceneType: "LeaseFenceFixtureScene",
    ip: "127.0.0.1",
    innerIp: "127.0.0.1",
    port,
  };
}

function makeRuntime(name: string, port: number) {
  const cfg = makeSceneConfig(name, port);
  return new ProcessRuntime({
    process: { name },
    scenes: [cfg],
    knownScenes: [cfg],
    tickMs: 50,
  });
}

describe("ResourceLease (29995) envelope, monotonic floor, mailbox/async double-check, and Gate barrier", () => {
  test("encodes/decodes ResourceLease (29995) strictly and rejects malformed/truncated/oversized frames", () => {
    const inner = packFrame(LeaseScenePingRpc.requestCode, leasePingReqCodec.encode({ rpcId: 7, value: 99 }));
    const encoded = encodeResourceLeaseEnvelope({
      tenantId: "tenant-中文",
      resourceType: "map_instance",
      resourceId: "副本-01",
      authorityEra: 3n,
      epoch: 12n,
      ownerInstance: "map-host-2#boot-9",
      frame: inner,
    });
    expect(ResourceLeaseEnvelopeMsgCode).toBe(29_995);
    const decoded = decodeResourceLeaseEnvelope(encoded);
    expect(decoded.version).toBe(RESOURCE_LEASE_ENVELOPE_VERSION);
    expect(decoded.tenantId).toBe("tenant-中文");
    expect(decoded.resourceType).toBe("map_instance");
    expect(decoded.resourceId).toBe("副本-01");
    expect(decoded.authorityEra).toBe(3n);
    expect(decoded.epoch).toBe(12n);
    expect(decoded.ownerInstance).toBe("map-host-2#boot-9");
    expect(decoded.frame).toEqual(inner);

    // Default tenantId when omitted
    const defaulted = decodeResourceLeaseEnvelope(
      encodeResourceLeaseEnvelope({
        resourceType: "map_instance",
        resourceId: "r-1",
        authorityEra: 1n,
        epoch: 1n,
        ownerInstance: "owner-1",
        frame: Uint8Array.of(0x10, 0x20),
      }),
    );
    expect(defaulted.tenantId).toBe("default");

    // Reject bad version, bad flags, truncation, zero/overflow era/epoch, NUL, oversize
    const badVersion = Uint8Array.from(encoded);
    badVersion[ResourceLeaseEnvelopeLayout.versionOffset] = 9;
    expect(() => decodeResourceLeaseEnvelope(badVersion)).toThrow(/version/);

    const badFlags = Uint8Array.from(encoded);
    badFlags[ResourceLeaseEnvelopeLayout.flagsOffset] = 1;
    expect(() => decodeResourceLeaseEnvelope(badFlags)).toThrow(/flags/);

    expect(() => decodeResourceLeaseEnvelope(encoded.subarray(0, encoded.byteLength - inner.byteLength + 1))).toThrow(/truncated/);
    expect(() => decodeResourceLeaseEnvelope(Uint8Array.of(0x75, 0x2b, 1))).toThrow(/header/);
    expect(() =>
      encodeResourceLeaseEnvelope({
        resourceType: "map_instance",
        resourceId: "bad\0id",
        authorityEra: 1n,
        epoch: 1n,
        ownerInstance: "owner",
        frame: Uint8Array.of(1, 2),
      }),
    ).toThrow(/NUL/);
    expect(() =>
      encodeResourceLeaseEnvelope({
        resourceType: "map_instance",
        resourceId: "r-1",
        authorityEra: 0n,
        epoch: 1n,
        ownerInstance: "owner",
        frame: Uint8Array.of(1, 2),
      }),
    ).toThrow(/authorityEra/);
    expect(() =>
      encodeResourceLeaseEnvelope({
        resourceType: "map_instance",
        resourceId: "r-1",
        authorityEra: 1n,
        epoch: 0x8000_0000_0000_0000n,
        ownerInstance: "owner",
        frame: Uint8Array.of(1, 2),
      }),
    ).toThrow(/epoch/);
    expect(() =>
      encodeResourceLeaseEnvelope({
        resourceType: "map_instance",
        resourceId: "r-1",
        authorityEra: 1n,
        epoch: 1n,
        ownerInstance: "owner",
        frame: new Uint8Array(1024 * 1024),
      }),
    ).toThrow(/exceeds/);
  });

  test("ResourceEpochFenceTable enforces monotonic floors, prevents regression, and isolates era rotation", () => {
    expect(CompareResourceLeaseEpoch(1n, 5n, 2n, 1n)).toBe(-1);
    expect(CompareResourceLeaseEpoch(2n, 1n, 2n, 1n)).toBe(0);
    expect(CompareResourceLeaseEpoch(2n, 3n, 2n, 2n)).toBe(1);

    const table = new ResourceEpochFenceTable();
    const ep1 = makeCredential({ epoch: 1n, ownerInstance: "host-a#1" });
    const ep2 = makeCredential({ epoch: 2n, ownerInstance: "host-b#1" });

    expect(table.CheckFence(ep1, { requireInstalledFloor: true })).toEqual({
      allowed: false,
      reason: "no_floor",
    });

    // Install epoch 1 (idempotent reinstall succeeds; conflicting owner at same epoch fails)
    const installed1 = table.InstallFloor(ep1, 100);
    expect(installed1.minEpoch).toBe(1n);
    expect(table.InstallFloor(ep1, 200)).toBe(installed1);
    expect(() =>
      table.InstallFloor(makeCredential({ epoch: 1n, ownerInstance: "host-impostor#1" })),
    ).toThrow(RpcError);

    // Advance to epoch 2 -> epoch 1 cannot regress floor or pass fence
    table.InstallFloor(ep2, 300);
    expect(() => table.InstallFloor(ep1, 400)).toThrow(RpcError);
    expect(table.CheckFence(ep1).allowed).toBe(false);
    expect(table.CheckFence(ep1).reason).toBe("stale_epoch");
    expect(table.CheckFence(ep2).allowed).toBe(true);
    expect(table.CheckFence(makeCredential({ epoch: 2n, ownerInstance: "host-a#1" })).reason).toBe(
      "owner_mismatch",
    );

    // Rotate authorityEra to 2 -> all era=1 credentials (existing & unseen resources) immediately fenced
    // AND dominated era=1 floors are pruned from `floors` while other tenants stay intact!
    const otherTenant = makeCredential({
      tenantId: "tenant-beta",
      resourceId: "dungeon-99",
      authorityEra: 1n,
      epoch: 1n,
      ownerInstance: "host-beta#1",
    });
    table.InstallFloor(otherTenant, 350);
    expect(table.MetricsSnapshot().trackedResources).toBe(2);

    const superseded = table.AdvanceAuthorityEra("tenant-alpha", 2n);
    expect(superseded).toBe(1);
    expect(table.GetTenantAuthorityEraFloor("tenant-alpha")).toBe(2n);
    expect(table.GetFloor(ep2)).toBeUndefined(); // dominated era=1 floor pruned!
    expect(table.GetFloor(otherTenant)).toBeDefined(); // other tenant untouched!
    expect(table.MetricsSnapshot().trackedResources).toBe(1);
    expect(table.CheckFence(ep2).reason).toBe("stale_authority_era");
    expect(
      table.CheckFence(makeCredential({ resourceId: "unseen-map", authorityEra: 1n, epoch: 99n }))
        .reason,
    ).toBe("stale_authority_era");
    expect(() => table.AdvanceAuthorityEra("tenant-alpha", 1n)).toThrow(RpcError);

    // New era=2 credential installs cleanly; ForgetFloor removes retired resource floor without weakening tenantEraFloors!
    const era2 = makeCredential({ authorityEra: 2n, epoch: 3n, ownerInstance: "host-c#1" });
    table.InstallFloor(era2, 500);
    expect(table.CheckFence(era2).allowed).toBe(true);
    expect(table.MetricsSnapshot()).toEqual({
      trackedResources: 2,
      trackedTenants: 2,
      floorsInstalledTotal: 4,
      eraAdvancesTotal: 1,
      rejectedTotal: 3,
    });
    expect(table.ForgetFloor(era2)).toBe(true);
    expect(table.ForgetFloor(era2)).toBe(false);
    expect(table.GetFloor(era2)).toBeUndefined();
    expect(table.GetTenantAuthorityEraFloor("tenant-alpha")).toBe(2n);
    expect(table.CheckFence(ep2).reason).toBe("stale_authority_era");
    expect(() => table.ForgetFloor({ tenantId: "", resourceType: "map", resourceId: "1" })).toThrow();
  });

  test("EntryScene performs pre-mailbox early rejection and post-await secondary verification", async () => {
    const runtime = makeRuntime("lease-mailbox-scene", 12_101);
    await runtime.start();
    try {
      const scene = scenes.get("lease-mailbox-scene")!;
      const ep1 = makeCredential({ epoch: 1n, ownerInstance: "host-a#1" });
      const ep2 = makeCredential({ epoch: 2n, ownerInstance: "host-b#1" });
      scene.installGateLeaseFloor(ep1);

      // 1. Start an async RPC under valid epoch 1 that suspends inside the ordered Scene mailbox
      scene.sceneGate = createDeferred<void>();
      scene.sceneStarted = createDeferred<void>();
      const inflightFrame = encodeResourceLeaseEnvelope({
        ...ep1,
        frame: packFrame(
          LeaseScenePingRpc.requestCode,
          leasePingReqCodec.encode({ rpcId: 1, value: 101, suspend: true }),
        ),
      });
      const inflightPromise = scene.dispatchLocalCall(inflightFrame);
      await scene.sceneStarted.promise;

      // 2. Takeover installs epoch 2 while epoch-1 RPC is suspended inside mailbox
      scene.installGateLeaseFloor(ep2);

      // 3. Another stale epoch-1 RPC arrives WHILE mailbox is busy -> MUST reject immediately BEFORE mailbox admission!
      const earlyStaleFrame = encodeResourceLeaseEnvelope({
        ...ep1,
        frame: packFrame(
          LeaseScenePingRpc.requestCode,
          leasePingReqCodec.encode({ rpcId: 2, value: 202 }),
        ),
      });
      const earlyReplyBytes = await scene.dispatchLocalCall(earlyStaleFrame);
      const earlyReply = leasePingRespCodec.decode(earlyReplyBytes.subarray(2));
      expect(earlyReply.rpcId).toBe(2);
      expect(earlyReply.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);

      // 4. Resume the suspended epoch-1 RPC -> secondary requireResourceLease check rejects it before side effects!
      scene.sceneGate.resolve();
      const resumedReplyBytes = await inflightPromise;
      const resumedReply = leasePingRespCodec.decode(resumedReplyBytes.subarray(2));
      expect(resumedReply.rpcId).toBe(1);
      expect(resumedReply.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);
      expect(scene.sceneApplied).toEqual([]);

      // 5. Valid epoch-2 RPC wrapped inside Trace -> ResourceLease executes cleanly
      const validFrame = encodeTraceEnvelope(
        encodeResourceLeaseEnvelope({
          ...ep2,
          frame: packFrame(
            LeaseScenePingRpc.requestCode,
            leasePingReqCodec.encode({ rpcId: 3, value: 303 }),
          ),
        }),
        {
          traceId: "00112233445566778899aabbccddeeff",
          spanId: "0123456789abcdef",
          sampled: true,
        },
      );
      const okBytes = await scene.dispatchLocalCall(validFrame);
      const okReply = leasePingRespCodec.decode(okBytes.subarray(2));
      expect(okReply.error ?? 0).toBe(0);
      expect(okReply.value).toBe(303);
      expect(scene.sceneApplied).toEqual([303]);

      const metrics = scene.metricsSnapshot().customMetrics.find(
        (m) => m.name === "resource_lease_fence",
      );
      expect(metrics?.values.ingress_rejected_total).toBe(1);
      expect(metrics?.values.async_rejected_total).toBe(1);
    } finally {
      await runtime.stop();
    }
  });

  test("Gate floor barrier purges queued stale replaceable downlink, preserves/deduplicates committed facts, and rejects legacy nodes", async () => {
    expect(HasResourceLeaseFenceCapability([RESOURCE_LEASE_FENCE_CAPABILITY])).toBe(true);
    expect(HasResourceLeaseFenceCapability([])).toBe(false);
    expect(() =>
      RequireResourceLeaseFenceCapability({ nodeId: "legacy-gate-1", capabilities: [] }, "gate"),
    ).toThrow(RpcError);

    const runtime = makeRuntime("lease-gate-scene", 12_102);
    await runtime.start();
    try {
      const gate = scenes.get("lease-gate-scene")!;
      const ep1 = makeCredential({ epoch: 1n, ownerInstance: "host-a#1" });
      const ep2 = makeCredential({ epoch: 2n, ownerInstance: "host-b#1" });
      gate.installGateLeaseFloor(ep1);

      // Queue 2 replaceable epoch-1 frames (latest + reliable) AND 1 committed durable fact (+ duplicate retry)
      expect(
        gate.sendClientFrameWithLease(10, Uint8Array.of(0, 1, 11), { lease: ep1 }, "latest"),
      ).toBe(true);
      expect(
        gate.sendClientFrameWithLease(10, Uint8Array.of(0, 1, 12), { lease: ep1 }, "reliable"),
      ).toBe(true);
      expect(
        gate.sendClientFrameWithLease(
          10,
          Uint8Array.of(0, 2, 77),
          { lease: ep1, committedFactEventId: "outbox-fact-1" },
          "reliable",
        ),
      ).toBe(true);
      expect(
        gate.sendClientFrameWithLease(
          10,
          Uint8Array.of(0, 2, 77),
          { lease: ep1, committedFactEventId: "outbox-fact-1" },
          "reliable",
        ),
      ).toBe(false);

      // Install epoch 2 floor on Gate -> purges BOTH stale epoch-1 replaceable frames, keeps committed fact!
      const receipt = gate.installGateLeaseFloor(ep2);
      expect(receipt.ready).toBe(true);
      expect(receipt.minEpoch).toBe(2n);
      expect(receipt.drainedStaleOutboundCount).toBe(2);

      // Late epoch-1 replaceable send after floor install is immediately dropped
      expect(
        gate.sendClientFrameWithLease(10, Uint8Array.of(0, 1, 13), { lease: ep1 }, "latest"),
      ).toBe(false);

      // Valid epoch-2 frame is accepted
      expect(
        gate.sendClientFrameWithLease(10, Uint8Array.of(0, 1, 21), { lease: ep2 }, "latest"),
      ).toBe(true);

      const drained = await runtime.update(false);
      // Only committed fact (77) + epoch-2 frame (21) leave the Gate! Zero epoch-1 replaceable frames!
      expect(drained.outbound.map((b) => b.frame[2])).toEqual([77, 21]);

      // Advance authorityEra to 2 -> queued era=1 epoch-2 replaceable frame is purged too!
      expect(
        gate.sendClientFrameWithLease(10, Uint8Array.of(0, 1, 22), { lease: ep2 }, "latest"),
      ).toBe(true);
      expect(gate.advanceResourceAuthorityEra("tenant-alpha", 2n)).toBe(1);
      expect(
        gate.sendClientFrameWithLease(10, Uint8Array.of(0, 1, 23), { lease: ep2 }, "latest"),
      ).toBe(false);
      expect((await runtime.update(false)).outbound).toHaveLength(0);

      // EntryScene runtime capabilities are strictly immutable after construction (no public mutable setter!)
      expect("setRuntimeCapabilities" in gate).toBe(false);

      // Check metrics are strictly low-cardinality (zero resourceId/ownerInstance)
      const leaseMetric = gate.metricsSnapshot().customMetrics.find(
        (m) => m.name === "resource_lease_fence",
      );
      expect(leaseMetric?.values.outbound_dropped_total).toBe(5);
      expect(leaseMetric?.values.committed_facts_delivered_total).toBe(1);
      expect(leaseMetric?.values.committed_facts_deduplicated_total).toBe(1);
      expect(JSON.stringify(leaseMetric)).not.toContain("dungeon-42");
      expect(JSON.stringify(leaseMetric)).not.toContain("host-a#1");
    } finally {
      await runtime.stop();
    }

    // Legacy node constructed without resourceLeaseFenceV1 capability MUST fail closed with CapabilityUnsupported
    const legacyCfg = {
      name: "legacy-gate-scene",
      sceneType: "LegacyCapabilityGateScene",
      ip: "127.0.0.1",
      innerIp: "127.0.0.1",
      port: 12_119,
    };
    const legacyRuntime = new ProcessRuntime({
      process: { name: "legacy-gate-scene" },
      scenes: [legacyCfg],
      knownScenes: [legacyCfg],
      tickMs: 50,
    });
    await legacyRuntime.start();
    try {
      const legacyGate = legacyScenes.get("legacy-gate-scene")!;
      expect(legacyGate.getRuntimeCapabilities()).toEqual([]);
      expect(legacyGate.hasRuntimeCapability(RESOURCE_LEASE_FENCE_CAPABILITY)).toBe(false);
      expect(() =>
        legacyGate.installGateLeaseFloor(makeCredential({ authorityEra: 2n, epoch: 3n })),
      ).toThrow(RpcError);
      const rejectedByCap = await legacyGate.dispatchLocalCall(
        encodeResourceLeaseEnvelope({
          ...makeCredential({ authorityEra: 2n, epoch: 3n }),
          frame: packFrame(
            LeaseScenePingRpc.requestCode,
            leasePingReqCodec.encode({ rpcId: 8, value: 88 }),
          ),
        }),
      );
      const capResp = leasePingRespCodec.decode(rejectedByCap.subarray(2));
      expect(capResp.error).toBe(SystemErrCode.CapabilityUnsupported);
    } finally {
      await legacyRuntime.stop();
    }
  });

  test("preserves existing ActorLocation single-entity fence semantics alongside ResourceLease", async () => {
    const runtime = makeRuntime("lease-actor-scene", 12_103);
    await runtime.start();
    try {
      const scene = scenes.get("lease-actor-scene")!;
      const unit = scene.actor!;
      unit.__setActorLocationFenceToken(55n);

      const ep1 = makeCredential({ epoch: 1n, ownerInstance: "host-a#1" });
      const ep2 = makeCredential({ epoch: 2n, ownerInstance: "host-b#1" });
      scene.installGateLeaseFloor(ep1);

      // 1. Standalone ActorLocation fence still rejects wrong fenceToken with ActorLocationFenceRejected
      const badActorFence = encodeActorLocationEnvelope({
        instanceId: unit.InstanceId,
        rpcId: 11,
        fenceToken: 54n,
        frame: packFrame(
          LeaseActorPingRpc.requestCode,
          leasePingReqCodec.encode({ rpcId: 11, value: 1 }),
        ),
      });
      const badActorReply = leasePingRespCodec.decode(
        (await scene.dispatchLocalCall(badActorFence)).subarray(2),
      );
      expect(badActorReply.error).toBe(SystemErrCode.ActorLocationFenceRejected);

      // 2. ResourceLease wrapping ActorLocation validates BOTH fences; stale ResourceLease rejects before Actor execution
      const validCombined = encodeResourceLeaseEnvelope({
        ...ep1,
        frame: encodeActorLocationEnvelope({
          instanceId: unit.InstanceId,
          rpcId: 12,
          fenceToken: 55n,
          frame: packFrame(
            LeaseActorPingRpc.requestCode,
            leasePingReqCodec.encode({ rpcId: 12, value: 42 }),
          ),
        }),
      });
      const okCombined = leasePingRespCodec.decode(
        (await scene.dispatchLocalCall(validCombined)).subarray(2),
      );
      expect(okCombined.error ?? 0).toBe(0);
      expect(okCombined.value).toBe(42);

      // 3. Queue a second ResourceLease -> ActorLocation task inside Actor mailbox while first is suspended;
      //    takeover installs epoch 2 -> Actor mailbox re-verifies and rejects the queued epoch-1 task!
      unit.pendingGate = createDeferred<void>();
      unit.startedGate = createDeferred<void>();
      const firstActorCall = scene.dispatchLocalCall(
        encodeResourceLeaseEnvelope({
          ...ep1,
          frame: encodeActorLocationEnvelope({
            instanceId: unit.InstanceId,
            rpcId: 13,
            fenceToken: 55n,
            frame: packFrame(
              LeaseActorPingRpc.requestCode,
              leasePingReqCodec.encode({ rpcId: 13, value: 43, suspend: true }),
            ),
          }),
        }),
      );
      await unit.startedGate.promise;

      // Queued while epoch=1 is still valid -> enters Actor mailbox queue behind rpcId 13
      const queuedActorCall = scene.dispatchLocalCall(
        encodeResourceLeaseEnvelope({
          ...ep1,
          frame: encodeActorLocationEnvelope({
            instanceId: unit.InstanceId,
            rpcId: 14,
            fenceToken: 55n,
            frame: packFrame(
              LeaseActorPingRpc.requestCode,
              leasePingReqCodec.encode({ rpcId: 14, value: 44 }),
            ),
          }),
        }),
      );

      // Takeover advances floor to epoch 2 while rpcId 13 is suspended and rpcId 14 is queued in Actor mailbox
      scene.installGateLeaseFloor(ep2);
      unit.pendingGate.resolve();

      const firstActorResp = leasePingRespCodec.decode((await firstActorCall).subarray(2));
      const queuedActorResp = leasePingRespCodec.decode((await queuedActorCall).subarray(2));
      expect(firstActorResp.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);
      expect(queuedActorResp.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);
      expect(unit.appliedValues).toEqual([42]);
    } finally {
      await runtime.stop();
    }

    // 4. Unordered Scene: rpcId 22 enters Actor mailbox queue directly behind suspended rpcId 21;
    //    takeover installs ep2 while rpcId 22 is inside Actor mailbox -> rejected inside runActorMailbox!
    const unorderedCfg = {
      name: "lease-actor-unordered",
      sceneType: "LeaseFenceUnorderedScene",
      ip: "127.0.0.1",
      innerIp: "127.0.0.1",
      port: 12_104,
    };
    const unorderedRuntime = new ProcessRuntime({
      process: { name: "lease-actor-unordered" },
      scenes: [unorderedCfg],
      knownScenes: [unorderedCfg],
      tickMs: 50,
    });
    await unorderedRuntime.start();
    try {
      const scene = unorderedScenes.get("lease-actor-unordered")!;
      const unit = scene.actor!;
      unit.__setActorLocationFenceToken(77n);
      const ep1 = makeCredential({ epoch: 1n, ownerInstance: "host-a#1" });
      const ep2 = makeCredential({ epoch: 2n, ownerInstance: "host-b#1" });
      scene.installGateLeaseFloor(ep1);

      unit.pendingGate = createDeferred<void>();
      unit.startedGate = createDeferred<void>();
      const call21 = scene.dispatchLocalCall(
        encodeResourceLeaseEnvelope({
          ...ep1,
          frame: encodeActorLocationEnvelope({
            instanceId: unit.InstanceId,
            rpcId: 21,
            fenceToken: 77n,
            frame: packFrame(
              LeaseActorPingRpc.requestCode,
              leasePingReqCodec.encode({ rpcId: 21, value: 100, suspend: true }),
            ),
          }),
        }),
      );
      await unit.startedGate.promise;

      const call22 = scene.dispatchLocalCall(
        encodeResourceLeaseEnvelope({
          ...ep1,
          frame: encodeActorLocationEnvelope({
            instanceId: unit.InstanceId,
            rpcId: 22,
            fenceToken: 77n,
            frame: packFrame(
              LeaseActorPingRpc.requestCode,
              leasePingReqCodec.encode({ rpcId: 22, value: 101 }),
            ),
          }),
        }),
      );

      scene.installGateLeaseFloor(ep2);
      unit.pendingGate.resolve();

      const resp21 = leasePingRespCodec.decode((await call21).subarray(2));
      const resp22 = leasePingRespCodec.decode((await call22).subarray(2));
      expect(resp21.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);
      expect(resp22.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);
      expect(resp22.message).toContain("in actor mailbox");
      expect(unit.appliedValues).toEqual([]);
    } finally {
      await unorderedRuntime.stop();
    }
  });

  test("SceneMessageHelper & ActorLocationTarget propagate ResourceLease across Scene/Actor calls and latest forwarding", async () => {
    const gateCfg = {
      name: "lease-caller-gate",
      sceneType: "LeaseFenceFixtureScene",
      ip: "127.0.0.1",
      innerIp: "127.0.0.1",
      port: 12_110,
    };
    const hostCfg = {
      name: "lease-target-host",
      sceneType: "LeaseFenceFixtureScene",
      ip: "127.0.0.1",
      innerIp: "127.0.0.1",
      port: 12_111,
    };
    const runtime = new ProcessRuntime({
      process: { name: "lease-helper-routing" },
      scenes: [gateCfg, hostCfg],
      knownScenes: [gateCfg, hostCfg],
      tickMs: 50,
    });
    await runtime.start();
    try {
      const gate = scenes.get("lease-caller-gate")!;
      const targetHost = scenes.get("lease-target-host")!;
      const unit = targetHost.actor!;
      const ep1 = makeCredential({ epoch: 1n, ownerInstance: "host-a#1" });
      const ep2 = makeCredential({ epoch: 2n, ownerInstance: "host-b#1" });
      targetHost.installGateLeaseFloor(ep2);

      // 1. SceneMessageHelper.call with stale resourceLease fails with 1018; fresh ep2 succeeds
      const staleOpts: SceneCallOptions = { resourceLease: ep1 };
      await expect(
        gate.scenes.call(hostCfg, LeaseScenePingRpc, { value: 1 }, staleOpts),
      ).rejects.toMatchObject({ code: SystemErrCode.ResourceLeaseFenceRejected });
      const freshSceneResp = await gate.scenes.call(
        hostCfg,
        LeaseScenePingRpc,
        { value: 2 },
        { resourceLease: ep2 },
      );
      expect(freshSceneResp.value).toBe(2);
      expect(targetHost.sceneApplied).toEqual([2]);

      // 2. SceneMessageHelper.callActor via ActorLocationTarget.resourceLease
      const staleActorTarget: ActorLocationTarget = {
        instanceId: unit.InstanceId,
        scene: hostCfg,
        resourceLease: ep1,
      };
      await expect(
        gate.scenes.callActor(staleActorTarget, LeaseActorPingRpc, { value: 10 }),
      ).rejects.toMatchObject({ code: SystemErrCode.ResourceLeaseFenceRejected });

      // Conflicting credentials between target and options rejected fail-closed
      await expect(
        gate.scenes.callActor(staleActorTarget, LeaseActorPingRpc, { value: 11 }, { resourceLease: ep2 }),
      ).rejects.toMatchObject({ code: SystemErrCode.ResourceLeaseFenceRejected });

      const freshActorTarget: ActorLocationTarget = {
        instanceId: unit.InstanceId,
        scene: hostCfg,
        resourceLease: ep2,
      };
      const freshActorResp = await gate.scenes.callActor(freshActorTarget, LeaseActorPingRpc, { value: 12 });
      expect(freshActorResp.value).toBe(12);
      expect(unit.appliedValues).toEqual([12]);

      // 3. Gate latest-forwarding batches separately by resourceLease: stale batch dropped, fresh batch applied!
      gate.bindForwardTarget(201, staleActorTarget);
      gate.bindForwardTarget(202, freshActorTarget);
      gate.pushHostFrame(
        201,
        packFrame(LeaseActorLatestMoveMsg.msgcode, actorLatestMoveCodec.encode({ seq: 501 })),
      );
      gate.pushHostFrame(
        202,
        packFrame(LeaseActorLatestMoveMsg.msgcode, actorLatestMoveCodec.encode({ seq: 502 })),
      );
      await runtime.update(false);
      await new Promise((resolve) => setTimeout(resolve, 30));
      await runtime.update(false);
      expect(unit.appliedLatestSeqs).toEqual([502]);
    } finally {
      await runtime.stop();
    }
  });

  test("rejects nested/duplicate envelopes, handles ResourceLease->Trace symmetrically, and early-rejects remote host ingress before queueing", async () => {
    const sceneCfg = {
      name: "lease-remote-ingress",
      sceneType: "LeaseFenceFixtureScene",
      ip: "127.0.0.1",
      innerIp: "127.0.0.1",
      port: 12_112,
    };
    const runtime = new ProcessRuntime({
      process: { name: "lease-remote-ingress" },
      scenes: [sceneCfg],
      knownScenes: [sceneCfg],
      tickMs: 50,
    });
    await runtime.start();
    try {
      const scene = scenes.get("lease-remote-ingress")!;
      const ep1 = makeCredential({ resourceId: "dungeon-42", epoch: 1n, ownerInstance: "host-a#1" });
      const ep2 = makeCredential({ resourceId: "dungeon-42", epoch: 2n, ownerInstance: "host-b#1" });
      const otherResource = makeCredential({ resourceId: "unprotected-99", epoch: 1n, ownerInstance: "host-x#1" });
      scene.installGateLeaseFloor(ep2);

      // 1. Duplicate ResourceLease (valid outer -> inner otherResource) MUST NOT overwrite context.resourceLease or invoke handler!
      const innerBiz = packFrame(
        LeaseScenePingRpc.requestCode,
        leasePingReqCodec.encode({ rpcId: 30, value: 999 }),
      );
      const nestedLease = encodeResourceLeaseEnvelope({
        ...ep2,
        frame: encodeResourceLeaseEnvelope({
          ...otherResource,
          frame: innerBiz,
        }),
      });
      await expect(scene.dispatchLocalCall(nestedLease)).rejects.toThrow(/returned no RPC response/);
      expect(scene.sceneApplied).toEqual([]);

      // 2. Deeply nested Trace (100 layers) rejected cleanly without stack overflow
      let deepTrace = innerBiz;
      for (let i = 0; i < 100; i += 1) {
        deepTrace = encodeTraceEnvelope(deepTrace, {
          traceId: "0123456789abcdef0123456789abcdef",
          spanId: "0123456789abcdef",
          sampled: true,
        });
      }
      await expect(scene.dispatchLocalCall(deepTrace)).rejects.toThrow(/returned no RPC response/);
      expect(scene.sceneApplied).toEqual([]);

      // 3. Symmetric ResourceLease(stale) -> Trace -> RPC returns explicit RPC error 1018
      const tracedInner = encodeTraceEnvelope(
        packFrame(
          LeaseScenePingRpc.requestCode,
          leasePingReqCodec.encode({ rpcId: 31, value: 888 }),
        ),
        {
          traceId: "0123456789abcdef0123456789abcdef",
          spanId: "0123456789abcdef",
          sampled: true,
        },
      );
      const leaseThenTraceRespBytes = await scene.dispatchLocalCall(
        encodeResourceLeaseEnvelope({ ...ep1, frame: tracedInner }),
      );
      const leaseThenTraceResp = leasePingRespCodec.decode(leaseThenTraceRespBytes.subarray(2));
      expect(leaseThenTraceResp.rpcId).toBe(31);
      expect(leaseThenTraceResp.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);

      // 4. Remote ingress (pushHostControlFrame / pushHostFrame) early-rejects stale frames while ordered Scene is suspended mid-await!
      scene.sceneGate = createDeferred<void>();
      scene.sceneStarted = createDeferred<void>();
      const inFlight = scene.dispatchLocalCall(
        encodeResourceLeaseEnvelope({
          ...ep2,
          frame: packFrame(
            LeaseScenePingRpc.requestCode,
            leasePingReqCodec.encode({ rpcId: 32, value: 200, suspend: true }),
          ),
        }),
      );
      await scene.sceneStarted.promise;

      const internals = entrySceneInternals(scene);
      const staleControlFrame = encodeResourceLeaseEnvelope({
        ...ep1,
        frame: packFrame(
          LeaseScenePingRpc.requestCode,
          leasePingReqCodec.encode({ rpcId: 33, value: 333 }),
        ),
      });
      const staleDataFrame = encodeResourceLeaseEnvelope({
        ...ep1,
        frame: packFrame(LeaseActorLatestMoveMsg.msgcode, actorLatestMoveCodec.encode({ seq: 777 })),
      });
      scene.pushHostControlFrame(9001, staleControlFrame);
      scene.pushHostFrame(9002, staleDataFrame);

      // Neither stale remote frame entered ingress queues or mailboxTasks!
      expect(internals.controlIngress.length).toBe(0);
      expect(internals.dataIngress.length).toBe(0);
      expect(internals.mailboxTasks.length).toBe(0);

      // Control frame immediately queued an error response on outboundControl without waiting for the suspended handler!
      const drained = await runtime.update(false);
      expect(drained.outbound).toHaveLength(1);
      const remoteErrResp = leasePingRespCodec.decode(drained.outbound[0]!.frame.subarray(2));
      expect(remoteErrResp.rpcId).toBe(33);
      expect(remoteErrResp.error).toBe(SystemErrCode.ResourceLeaseFenceRejected);

      scene.sceneGate.resolve();
      const inFlightResp = leasePingRespCodec.decode((await inFlight).subarray(2));
      expect(inFlightResp.error ?? 0).toBe(0);
      expect(inFlightResp.value).toBe(200);
      expect(scene.sceneApplied).toEqual([200]);
    } finally {
      await runtime.stop();
    }
  });

  test("Gate enforces credential validity and authorityEra floor on committedFactEventId and isolates deduplication by tenant and resource", async () => {
    const gateCfg = {
      name: "lease-gate-fact-isolation",
      sceneType: "LeaseFenceFixtureScene",
      ip: "127.0.0.1",
      innerIp: "127.0.0.1",
      port: 12_113,
    };
    const runtime = new ProcessRuntime({
      process: { name: "lease-gate-fact-isolation" },
      scenes: [gateCfg],
      knownScenes: [gateCfg],
      tickMs: 50,
    });
    await runtime.start();
    try {
      const gate = scenes.get("lease-gate-fact-isolation")!;
      const tenantARes1Ep1 = makeCredential({
        tenantId: "tenant-a",
        resourceId: "dungeon-1",
        authorityEra: 1n,
        epoch: 1n,
        ownerInstance: "host-a#1",
      });
      const tenantARes1Ep2 = makeCredential({
        tenantId: "tenant-a",
        resourceId: "dungeon-1",
        authorityEra: 1n,
        epoch: 2n,
        ownerInstance: "host-b#1",
      });
      const tenantARes2Ep1 = makeCredential({
        tenantId: "tenant-a",
        resourceId: "dungeon-2",
        authorityEra: 1n,
        epoch: 1n,
        ownerInstance: "host-a#1",
      });
      const tenantBRes1Ep1 = makeCredential({
        tenantId: "tenant-b",
        resourceId: "dungeon-1",
        authorityEra: 1n,
        epoch: 1n,
        ownerInstance: "host-c#1",
      });

      gate.installGateLeaseFloor(tenantARes1Ep2);

      // 1. Invalid credential carrying committedFactEventId is rejected & dropped
      expect(
        gate.sendClientFrameWithLease(
          100,
          Uint8Array.of(0, 9, 1),
          {
            lease: { ...tenantARes1Ep1, authorityEra: 0n },
            committedFactEventId: "evt-invalid",
          },
        ),
      ).toBe(false);

      // 2. Same committedFactEventId across different resources & tenants is NOT mutually swallowed!
      //    Within same valid era (era=1), epoch=1 fact still delivers after epoch=2 floor.
      expect(
        gate.sendClientFrameWithLease(100, Uint8Array.of(0, 9, 11), {
          lease: tenantARes1Ep1,
          committedFactEventId: "evt-shared",
        }),
      ).toBe(true);
      // Duplicate within exact same (tenant-a, dungeon-1, evt-shared) is deduplicated
      expect(
        gate.sendClientFrameWithLease(100, Uint8Array.of(0, 9, 11), {
          lease: tenantARes1Ep1,
          committedFactEventId: "evt-shared",
        }),
      ).toBe(false);
      // Different resource (dungeon-2) with same eventId is accepted!
      expect(
        gate.sendClientFrameWithLease(100, Uint8Array.of(0, 9, 12), {
          lease: tenantARes2Ep1,
          committedFactEventId: "evt-shared",
        }),
      ).toBe(true);
      // Different tenant (tenant-b) with same resourceId & eventId is accepted!
      expect(
        gate.sendClientFrameWithLease(100, Uint8Array.of(0, 9, 13), {
          lease: tenantBRes1Ep1,
          committedFactEventId: "evt-shared",
        }),
      ).toBe(true);

      // 3. Backup restore rotates tenant-a to era=2 -> ALL queued era=1 committed facts for tenant-a are purged!
      //    tenant-b's era=1 fact remains intact!
      gate.advanceResourceAuthorityEra("tenant-a", 2n);

      // Late era=1 committed fact for tenant-a is rejected at enqueue time (no phantom timeline leakage!)
      expect(
        gate.sendClientFrameWithLease(100, Uint8Array.of(0, 9, 14), {
          lease: tenantARes1Ep2,
          committedFactEventId: "evt-phantom-era1",
        }),
      ).toBe(false);

      const drained = await runtime.update(false);
      expect(drained.outbound.map((b) => b.frame[2])).toEqual([13]);
    } finally {
      await runtime.stop();
    }
  });
});

void host;
