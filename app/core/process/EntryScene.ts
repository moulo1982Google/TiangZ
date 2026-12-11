import {
  decodeHttpRequest, getSceneHttpHandlerBindings, HttpError, jsonResponse,
  sendHttpError, sendHttpResponse, isHttpRequestPending, discardHttpRequest,
  type HttpRequest, type HttpResponse,
} from "./httpHandlers";
import { EntrySceneConnections, packConnectionIds, type AsyncIngressSource } from "./EntrySceneConnections";
import {
  getKnownMessageDescriptors,
  getMessageBindings,
  type AnyMessageDescriptor,
  type IMessage,
  type IRequest,
  type IResponse,
  type MessageDescriptor,
} from "../protocol/message";
import { isPromiseLike, type MaybePromise } from "../async";
import {
  packFrame,
  ProtocolContext,
  ProtocolRegistry,
  type ProtocolOutcome,
} from "../protocol/registry";
import {
  AnyRpcDescriptor,
  getKnownRpcDescriptors,
  getRpcBindings,
  RpcDescriptor,
} from "../protocol/rpc";
import { Scene, type ActorRuntimeEntity } from "../runtime/entities";
import { SceneContext } from "../runtime/contexts";
import { ProcessHost } from "../runtime/host";
import { Session, SessionComponent } from "../runtime/Session";
import { ActorUnit, Unit } from "../runtime/Unit";
import { readU16BE } from "../protocol/binary";
import { SystemErrCode } from "../protocol/SystemErrCode";
import { RpcError } from "../protocol/RpcError";
import type {
  ActorAwakeArgs,
  ActorCtor,
  SceneCtor,
} from "../runtime/types";
import {
  LatencyRecorder,
  nowMs,
} from "../metrics/latency";
import { SceneCallContext } from "./context";
import { decodeTraceEnvelope, TraceEnvelopeMsgCode } from "./TraceEnvelope";
import {
  decodeResourceLeaseEnvelope,
  RESOURCE_LEASE_FENCE_CAPABILITY,
  ResourceEpochFenceTable,
  ResourceLeaseEnvelopeMsgCode,
  type GateEgressLeaseTag,
  type GateLeaseFloorReadyReceipt,
  type ResourceEpochFloorRecord,
  type ResourceFenceCheckResult,
  type ResourceLeaseCredential,
  type ResourceLeaseKey,
} from "./ResourceLeaseFence";
import { RunWithTraceContext } from "../telemetry/TraceContext";
import { SceneMessageHelper } from "./SceneMessageHelper";
import {
  type ActorLocationTarget,
  ActorLocationDirectory,
  ActorLocationBatchEnvelopeMsgCode,
  ActorLocationEnvelopeMsgCode,
  encodeActorLocationBatchEnvelope,
  encodeActorLocationEnvelope,
  decodeActorLocationEnvelope,
  forEachActorLocationBatchEntry,
} from "./ActorLocation";
import {
  getSceneMessageHandlerBindings,
  getSceneRpcHandlerBindings,
} from "./sceneHandlers";
import {
  getUnitMessageHandlerBindings,
  getUnitRpcHandlerBindings,
} from "./unitHandlers";
import {
  getSessionMessageHandlerBindings,
  getSessionRpcHandlerBindings,
} from "./sessionHandlers";
import type { Logger } from "../logging/Logger";

import type {
  CustomMetricSnapshot,
  MailboxMetricsSnapshot,
  OutboundBatch,
  ProcessConfig,
  RuntimeEntrySceneConfig,
  SceneConfig,
  SceneMailboxType,
  SceneMetricsSnapshot,
  SceneUpdateResult,
} from "./types";

type ClientFrameDelivery = "reliable" | "latest";

type QueuedOutboundBatch = OutboundBatch & {
  readonly leaseTag?: GateEgressLeaseTag;
};

type QueuedEvent =
  | { kind: "http"; controlPending: boolean; requestId: number; payload: Uint8Array; queuedAtMs: number; }
  | {
      kind: "frame";
      controlPending: boolean;
      connectionId: number;
      frame: Uint8Array;
      queuedAtMs: number;
    }
  | {
      kind: "disconnect";
      controlPending: boolean;
      connectionId: number;
      queuedAtMs: number;
    };

interface MailboxTask<T = unknown> {
  run?: () => MaybePromise<T>;
  resolve?: (value: T | PromiseLike<T>) => void;
  reject?: (reason?: unknown) => void;
  oneWay?: boolean;
  releaseAdmission?: () => void;
}

interface QueuedActorFrame {
  readonly frame: Uint8Array;
  readonly context: ProtocolContext;
  readonly msgcode: number;
  readonly rpcDescriptor?: AnyRpcDescriptor;
  readonly messageDescriptor?: AnyMessageDescriptor;
  resolve?: (value: Uint8Array | undefined) => void;
}

interface ActorTransferBuffer {
  readonly frames: QueuedActorFrame[];
  bytes: number;
  readonly expiresAtMs: number;
  expired: boolean;
}

interface PendingLatestActorLocationFrame {
  target: SceneConfig;
  instanceId: number;
  fenceToken?: bigint;
  resourceLease?: ResourceLeaseCredential;
  frame: Uint8Array;
}

// 由 EntryScene 的 static 块赋值；必须声明在类之前，避免暂时性死区。 / Assigned by the EntryScene static block; declared before the class to avoid the TDZ.
let readEntrySceneInternals: (scene: EntryScene) => EntrySceneInternals;

/** EntryScene 构造期只读选项；能力声明仅在构造时确定，运行期不可变以防模块代码动态关闭安全能力。 / Construction-time immutable options for EntryScene so runtime callers cannot disable safety capabilities. */
export interface EntrySceneOptions {
  readonly runtimeCapabilities?: readonly string[];
}

export abstract class EntryScene extends Scene {
  private static readonly MAX_RECYCLED_MAILBOX_TASKS = 64;
  private static readonly MAX_UNORDERED_IN_FLIGHT = 4096;
  private static readonly MAX_CONSECUTIVE_DATA_INGRESS = 8;
  private static readonly MAX_TRANSFER_FRAMES_PER_CONNECTION = 64;
  private static readonly MAX_TRANSFER_BYTES_PER_CONNECTION = 256 * 1024;
  private static readonly MAX_TRANSFER_WAIT_MS = 3_000;
  private static readonly LATEST_ACTOR_FORWARD_WINDOW_MS = 20;
  private static readonly MAX_DELIVERED_COMMITTED_FACT_IDS = 16_384;
  protected readonly registry: ProtocolRegistry;
  readonly #actorRegistry: ProtocolRegistry;
  protected readonly ctx: SceneCallContext;
  readonly scenes: SceneMessageHelper;
  readonly #processHost: ProcessHost;
  protected readonly actorLocations = new ActorLocationDirectory();
  readonly #resourceLeaseFences = new ResourceEpochFenceTable();
  readonly #runtimeCapabilities = new Set<string>([RESOURCE_LEASE_FENCE_CAPABILITY]);
  readonly #deliveredCommittedFactIds = new Set<string>();
  #resourceLeaseIngressRejections = 0;
  #resourceLeaseAsyncRejections = 0;
  #resourceLeaseOutboundDropped = 0;
  #resourceLeaseCommittedFactsDelivered = 0;
  #resourceLeaseCommittedFactsDeduplicated = 0;
  protected readonly mailbox: SceneMailboxType = "ordered";
  readonly #httpRoutes = new Map<string, (request: HttpRequest) => MaybePromise<HttpResponse>>();
  readonly #httpMethodsByPath = new Map<string, string[]>();
  readonly #controlIngress: (QueuedEvent | undefined)[] = [];
  #controlIngressHead = 0;
  readonly #dataIngress: (QueuedEvent | undefined)[] = [];
  #dataIngressHead = 0;
  #consecutiveDataIngress = 0;
  readonly #outboundControl: OutboundBatch[] = [];
  readonly #outboundReliable: QueuedOutboundBatch[] = [];
  readonly #outboundLatest: QueuedOutboundBatch[] = [];
  /** 去重并保留请求顺序，随本 Scene 的出站帧交付关闭。 / Deduplicates close requests in order and delivers them with this Scene's outbound frames. */
  readonly #pendingCloses = new Set<number>();
  #outboundReliableEnqueued = 0;
  #outboundLatestEnqueued = 0;
  readonly #outboundLaneDepths = {
    control: 0,
    reliable: 0,
    latest: 0,
    total: 0,
    maxControl: 0,
    maxReliable: 0,
    maxLatest: 0,
    maxTotal: 0,
  };
  #mailboxTaskHead = 0;
  readonly #recycledMailboxTasks: MailboxTask[] = [];
  readonly #mailboxMetrics = {
    fastPathCalls: 0,
    queuedCalls: 0,
    asyncCalls: 0,
    oneWayFastPathCalls: 0,
    oneWayQueuedCalls: 0,
    oneWayAsyncCalls: 0,
    queuedDepth: 0,
    maxQueuedDepth: 0,
  };
  readonly #connections = new EntrySceneConnections();
  readonly #actorTransferBuffers = new Map<number, ActorTransferBuffer>();
  readonly #actorTransferMetrics = {
    started: 0,
    completed: 0,
    cancelled: 0,
    timedOut: 0,
    enqueued: 0,
    rejected: 0,
    dropped: 0,
    overloaded: 0,
  };
  readonly #latestActorLocationFrames = new Map<
    number,
    Map<number, PendingLatestActorLocationFrame>
  >();
  #latestActorLocationFrameCount = 0;
  #actorLocationFenceRejections = 0;
  #latestActorLocationFlushAtMs: number | undefined;
  readonly #latestActorLocationMetrics = {
    queued: 0,
    coalesced: 0,
    forwarded: 0,
    batches: 0,
    failedBatches: 0,
    failedFrames: 0,
    dropped: 0,
  };
  readonly #unorderedTasks = new Set<Promise<void>>();
  #orderedTask: Promise<void> | undefined;
  #mailboxBusy = false;
  #mailboxClosed = false;
  #mailboxInFlight = 0;
  #localMailboxPendingCount = 0;
  readonly #mailboxTasks: (MailboxTask | undefined)[] = [];
  readonly #metrics = {
    processedFrames: 0,
    failedFrames: 0,
    protocolSuccesses: 0,
    businessErrors: 0,
    systemErrors: 0,
    decodeErrors: 0,
    handlerNotFound: 0,
    messageHandlerFailures: 0,
    maxIngressQueueLength: 0,
    lastIngressPumpFrames: 0,
    lastIngressPumpCostMs: 0,
    lastUpdateCostMs: 0,
    lastHandlerCostMs: 0,
    maxHandlerCostMs: 0,
    totalHandlerCostMs: 0,
    maxAsyncInFlight: 0,
  };
  readonly #latencies: LatencyRecorder;
  readonly #knownRpcsByCode = new Map<number, AnyRpcDescriptor>();
  readonly #knownMessagesByCode = new Map<number, AnyMessageDescriptor>();
  readonly #registeredRpcHandlers = new Map<number, string>();
  readonly #registeredMessageHandlers = new Map<number, string>();
  #lifecycleState: "created" | "started" | "ready" | "stopping" | "stopped" = "created";
  #stopPromise: Promise<void> | undefined;
  #sessionComponent: SessionComponent | undefined;

  static {
    // 内部状态用 ES 私有字段，业务子类同名字段不会与之冲突；引擎测试经此只读入口观察。
    // Internal state uses ES private fields so same-named subclass fields cannot collide; engine tests observe it here.
    readEntrySceneInternals = scene => ({
      get actorRegistry() { return scene.#actorRegistry; },
      get controlIngress() { return scene.#controlIngress; },
      get dataIngress() { return scene.#dataIngress; },
      get recycledMailboxTasks() { return scene.#recycledMailboxTasks; },
      get connections() { return scene.#connections; },
      get actorTransferBuffers() { return scene.#actorTransferBuffers; },
      get unorderedTasks() { return scene.#unorderedTasks; },
      get orderedTask() { return scene.#orderedTask; },
      get mailboxTasks() { return scene.#mailboxTasks; },
    });
  }

  constructor(
    protected readonly config: RuntimeEntrySceneConfig,
    knownRpcs: readonly AnyRpcDescriptor[] = getKnownRpcDescriptors(),
    knownMessages: readonly AnyMessageDescriptor[] = getKnownMessageDescriptors(),
    options?: EntrySceneOptions,
  ) {
    super(new SceneContext(config.processHost, {
      processId: config.process.name,
      sceneId: config.self.name,
      sceneType: config.self.sceneType,
    }));
    if (options?.runtimeCapabilities !== undefined) {
      this.#runtimeCapabilities.clear();
      for (const capability of options.runtimeCapabilities) {
        const normalized = capability.trim();
        if (normalized.length > 0) this.#runtimeCapabilities.add(normalized);
      }
    }
    this.#latencies = new LatencyRecorder(config.process.observability?.latency);
    const latencyMetrics = this.#latencies.enabled ? this.#latencies : undefined;
    this.ctx = new SceneCallContext(config, config.localRouter, latencyMetrics);
    this.scenes = new SceneMessageHelper(this.ctx);
    this.#processHost = config.processHost;
    this.registry = new ProtocolRegistry(
      (message) => this.ctx.logger.error("protocol error", { detail: message }),
      latencyMetrics,
      (outcome) => this.recordProtocolOutcome(outcome),
    );
    this.#actorRegistry = new ProtocolRegistry(
      (message) => this.ctx.logger.error("actor protocol error", { detail: message }),
      latencyMetrics,
      (outcome) => this.recordProtocolOutcome(outcome),
    );
    for (const descriptor of knownRpcs) {
      this.#knownRpcsByCode.set(descriptor.requestCode, descriptor);
      this.registry.registerKnownRpc(descriptor);
      this.#actorRegistry.registerKnownRpc(descriptor);
    }
    for (const descriptor of knownMessages) {
      this.#knownMessagesByCode.set(descriptor.msgcode, descriptor);
      this.registry.registerKnownMessage(descriptor);
      this.#actorRegistry.registerKnownMessage(descriptor);
    }
  }

  /** Scene 挂入 ProcessHost 后注册协议；禁止在构造期间调用，以免子类字段尚未初始化。 / Registers protocols after ProcessHost attachment; never call during construction before subclass fields initialize. */
  __initializeRuntime(): void {
    const hasSessionHandlers =
      getSessionRpcHandlerBindings(this.constructor).length > 0 ||
      getSessionMessageHandlerBindings(this.constructor).length > 0;
    if (hasSessionHandlers) {
      this.#sessionComponent = this.AddComponent(SessionComponent);
    }
    this.registerDecoratedRpcHandlers();
    this.registerDecoratedMessageHandlers();
    this.registerExternalRpcHandlers();
    this.registerHttpHandlers();
    this.registerExternalMessageHandlers();
    this.registerSessionRpcHandlers();
    this.registerSessionMessageHandlers();
    this.registerUnitRpcHandlers();
    this.registerUnitMessageHandlers();
    this.registerHandlers();
  }

  /** 返回配置要求的 Mailbox 类型，由 ProcessHost 创建唯一 MailBoxComponent。 / Returns the configured mailbox type used by ProcessHost to create the sole MailBoxComponent. */
  __mailboxType(): SceneMailboxType {
    return this.mailbox;
  }

  /** 首次收到 Session Handler 消息时创建连接实体；有额外状态的 Scene 可覆盖 Session 类型。 / Creates the connection entity on its first Session-handler message; Scenes with stateful sessions may override its type. */
  protected createSession(connectionId: number): Session<any[]> {
    return this.addSession(connectionId, Session);
  }

  /** 供有状态连接类型复用 Core 的创建与索引事务；业务不要直接调用 ProcessHost。 / Lets stateful connection types reuse Core's create/index transaction; business code must not call ProcessHost directly. */
  protected addSession<T extends Session<any[]>>(
    connectionId: number,
    ctor: ActorCtor<T>,
    ...awakeArgs: ActorAwakeArgs<T>
  ): T {
    return this.requireSessionComponent().Create(connectionId, ctor, ...awakeArgs);
  }

  /** 查询已存在的连接 Session；不会因普通 Scene 消息而隐式创建。 / Finds an existing connection Session without creating one for ordinary Scene messages. */
  protected getSession<T extends Session<any[]> = Session<any[]>>(
    connectionId: number,
  ): T | undefined {
    return this.requireSessionComponent().Get<T>(connectionId);
  }

  /** 返回当前连接 Session 的稳定快照，遍历期间允许断线移除。 / Returns a stable Session snapshot so disconnects may remove entries during iteration. */
  protected getSessions<T extends Session<any[]> = Session<any[]>>(): readonly T[] {
    return this.requireSessionComponent().GetAll<T>();
  }

  private getOrCreateSession(connectionId: number): Session<any[]> {
    return this.getSession(connectionId) ?? this.createSession(connectionId);
  }

  private requireSessionComponent(): SessionComponent {
    if (!this.#sessionComponent) {
      throw new Error(`scene ${this.self.name} SessionComponent is not initialized`);
    }
    return this.#sessionComponent;
  }

  get self(): SceneConfig {
    return this.config.self;
  }

  override get logger(): Logger {
    return this.ctx.logger;
  }

  /** 生成面向运维的启动摘要；子类可追加拓扑信息。 / Produces an operator-facing startup summary; subclasses may append topology details. */
  startupMessage(): string {
    return `[${this.self.name}] ${this.self.sceneType} scene started at ${this.self.bindIp ?? this.self.innerIp}:${this.self.port}`;
  }

  /** 在 ready 前获取 Scene 资源；失败会中止进程启动。 / Acquires Scene resources before readiness; failure aborts process startup. */
  protected onStart(): MaybePromise<void> {}

  /**
   * 客户端帧进入本 Scene mailbox 时触发；连接域可在这里记录入站活跃时间。
   * 该钩子发生在协议解析前，不应执行 I/O、业务分发或可能抛错的校验。
   *
   * Invoked when a client frame enters this Scene mailbox. Connection domains
   * may record inbound activity here. It runs before protocol decoding and must
   * not perform I/O, business dispatch, or validation that may throw.
   */
  protected onClientReceive(_connectionId: number): void {}

  /**
   * 在业务Handler和Session mailbox之前消费极轻量的连接控制帧。
   * 返回true时该帧不会进入协议Registry；实现只能做O(1)连接状态更新，禁止业务逻辑、异步调用或响应编码。
   * 该入口用于心跳等必须在长业务RPC等待期间继续生效的控制消息，普通消息必须返回false。
   *
   * Consumes lightweight connection-control frames before business handlers and session mailboxes.
   * Returning true bypasses the protocol registry. Implementations must remain O(1)
   * and synchronous, with no business work, async calls, or response encoding.
   * Ordinary frames must return false.
   */
  protected consumeClientControlFrame(
    _connectionId: number,
    _frame: Uint8Array,
  ): boolean {
    return false;
  }

  /**
   * 客户端帧写入宿主出站队列时触发；它表示“已排队”，不表示网络写入成功。
   * 该时间只适合可观测性，不得用于延长客户端存活期限。
   *
   * Invoked when client frames enter the host outbound queue. It means queued,
   * not successfully written to the network, and must never extend liveness.
   */
  protected onClientSendQueued(_connectionIds: readonly number[]): void {}

  /**
   * 可覆盖状态进入宿主出站队列时触发；默认不做逐连接观测，避免高频状态扇出重复访问会话表。
   * 需要观测 latest 流量时应维护聚合计数，不能在这里执行逐连接业务逻辑。
   *
   * Invoked for replaceable state queued to the host. The default avoids
   * per-connection bookkeeping on high-frequency fan-out. Overrides should
   * maintain aggregate counters rather than perform per-connection business work.
   */
  protected onClientLatestFrameQueued(_connectionIds: readonly number[]): void {}

  /** 导出Gate迁移屏障的有界队列和累计结果，不包含连接ID等高基数标签。 / Exports bounded Gate transfer queues and cumulative outcomes without high-cardinality connection labels. */
  protected actorTransferMetricSnapshot(): CustomMetricSnapshot {
    let queuedFrames = 0;
    let queuedBytes = 0;
    for (const buffer of this.#actorTransferBuffers.values()) {
      queuedFrames += buffer.frames.length;
      queuedBytes += buffer.bytes;
    }
    return {
      name: "actor_transfer_barrier",
      values: {
        active: this.#actorTransferBuffers.size,
        queued_frames: queuedFrames,
        queued_bytes: queuedBytes,
        started_total: this.#actorTransferMetrics.started,
        completed_total: this.#actorTransferMetrics.completed,
        cancelled_total: this.#actorTransferMetrics.cancelled,
        timed_out_total: this.#actorTransferMetrics.timedOut,
        enqueued_total: this.#actorTransferMetrics.enqueued,
        rejected_total: this.#actorTransferMetrics.rejected,
        dropped_total: this.#actorTransferMetrics.dropped,
        overloaded_total: this.#actorTransferMetrics.overloaded,
      },
      kinds: {
        started_total: "counter",
        completed_total: "counter",
        cancelled_total: "counter",
        timed_out_total: "counter",
        enqueued_total: "counter",
        rejected_total: "counter",
        dropped_total: "counter",
        overloaded_total: "counter",
      },
    };
  }

  /** 导出可覆盖Actor转发的聚合效果和失败数；不包含连接或Actor高基数标签。 / Exports replaceable Actor-forwarding aggregation and failures without connection or Actor labels. */
  protected actorLatestForwardMetricSnapshot(): CustomMetricSnapshot {
    return {
      name: "actor_latest_forward",
      values: {
        pending_frames: this.#latestActorLocationFrameCount,
        queued_total: this.#latestActorLocationMetrics.queued,
        coalesced_total: this.#latestActorLocationMetrics.coalesced,
        forwarded_total: this.#latestActorLocationMetrics.forwarded,
        batches_total: this.#latestActorLocationMetrics.batches,
        failed_batches_total: this.#latestActorLocationMetrics.failedBatches,
        failed_frames_total: this.#latestActorLocationMetrics.failedFrames,
        dropped_total: this.#latestActorLocationMetrics.dropped,
      },
      kinds: {
        queued_total: "counter",
        coalesced_total: "counter",
        forwarded_total: "counter",
        batches_total: "counter",
        failed_batches_total: "counter",
        failed_frames_total: "counter",
        dropped_total: "counter",
      },
    };
  }

  /**
   * 在Actor迁移前建立Gate侧投递屏障；重复调用不会清空已排队消息。
   * 只有连接入口Scene应调用它，Location和Map不得持有客户端原始帧。
   *
   * Opens a Gate-side delivery barrier before Actor migration. Repeated calls
   * retain queued frames. Only connection-entry Scenes may invoke it; Location
   * and Map must never own raw client frames.
   */
  protected beginActorTransfer(connectionId: number): void {
    this.requireMailboxAlive();
    if (!this.#actorTransferBuffers.has(connectionId)) {
      this.#actorTransferBuffers.set(connectionId, {
        frames: [],
        bytes: 0,
        expiresAtMs: nowMs() + EntryScene.MAX_TRANSFER_WAIT_MS,
        expired: false,
      });
      this.#actorTransferMetrics.started += 1;
    }
  }

  /**
   * 在Gate绑定新Actor后按原到达顺序释放队列。
   * RPC继续使用原rpcId；单向消息失败只记录日志，不能伪造Response。
   *
   * Releases queued frames in arrival order after Gate binds the new Actor.
   * RPCs keep their original rpcId; one-way failures are logged without fake responses.
   */
  protected finishActorTransfer(connectionId: number): void {
    const buffer = this.#actorTransferBuffers.get(connectionId);
    if (!buffer) return;
    this.#actorTransferBuffers.delete(connectionId);
    this.#actorTransferMetrics.completed += 1;
    for (const item of buffer.frames) {
      let result: MaybePromise<Uint8Array | undefined>;
      try {
        result = this.dispatchActorLocationFrame(
          connectionId,
          item.frame,
          item.context,
          item.rpcDescriptor,
          item.messageDescriptor,
        );
      } catch (error) {
        if (item.resolve) {
          item.resolve(this.registry.routingErrorResponse(
            item.frame,
            error instanceof RpcError ? error.code : SystemErrCode.SceneCallFailed,
            `queued actor call failed: ${errorText(error)}`,
            item.context,
          ));
        } else {
          this.registry.reportSystemError(
            error instanceof RpcError ? error.code : SystemErrCode.SceneCallFailed,
            `queued actor message failed: ${errorText(error)}`,
            item.context,
          );
        }
        continue;
      }
      if (item.resolve) {
        Promise.resolve(result).then(item.resolve, (error) => {
          item.resolve?.(this.registry.routingErrorResponse(
            item.frame,
            error instanceof RpcError ? error.code : SystemErrCode.SceneCallFailed,
            `queued actor call failed: ${errorText(error)}`,
            item.context,
          ));
        });
      } else if (isPromiseLike(result)) {
        void Promise.resolve(result).catch((error) => {
          this.ctx.logger.error("queued actor message failed", {
            connectionId,
            msgcode: item.msgcode,
            error,
          });
        });
      }
    }
  }

  /** 连接关闭时拒绝未执行RPC并丢弃单向消息，避免悬挂Promise。 / Rejects unexecuted RPCs and drops one-way messages when the connection closes. */
  protected cancelActorTransfer(connectionId: number): void {
    this.dropLatestActorLocationFrames(connectionId);
    const buffer = this.#actorTransferBuffers.get(connectionId);
    if (!buffer) return;
    this.#actorTransferBuffers.delete(connectionId);
    this.#actorTransferMetrics.cancelled += 1;
    for (const item of buffer.frames) {
      item.resolve?.(this.registry.routingErrorResponse(
        item.frame,
        SystemErrCode.SessionNotFound,
        "client disconnected during actor transfer",
        item.context,
      ));
    }
  }

  /** 所有本地 Scene start 完成后执行，此时才可使用跨 Scene 依赖。 / Runs after every local Scene started, so cross-Scene dependencies may now be used. */
  protected onReady(): MaybePromise<void> {}

  /** 刷新并释放 Scene 资源；必须幂等，且耗时受进程 stopTimeoutMs 限制。 / Flushes Scene resources; it must be idempotent and bounded by process stopTimeoutMs. */
  protected onStop(): MaybePromise<void> {}

  async __startLifecycle(): Promise<void> {
    if (this.#lifecycleState !== "created") {
      throw new Error(`scene ${this.self.name} cannot start from ${this.#lifecycleState}`);
    }
    await this.onStart();
    this.#lifecycleState = "started";
  }

  async __readyLifecycle(): Promise<void> {
    if (this.#lifecycleState !== "started") {
      throw new Error(`scene ${this.self.name} cannot become ready from ${this.#lifecycleState}`);
    }
    await this.onReady();
    this.#lifecycleState = "ready";
  }

  __stopLifecycle(): Promise<void> {
    this.#stopPromise ??= this.stopLifecycle();
    return this.#stopPromise;
  }

  private async stopLifecycle(): Promise<void> {
    if (this.#lifecycleState === "stopped") return;
    if (this.#lifecycleState === "created") {
      this.#lifecycleState = "stopped";
      return;
    }
    this.#lifecycleState = "stopping";
    try {
      await this.onStop();
    } finally {
      this.#lifecycleState = "stopped";
    }
  }

  __disposeRuntime(): void {
    if (this.#pendingCloses.size > 0 && typeof hostCloseConnection === "function") {
      for (const connectionId of this.drainCloses()) hostCloseConnection(connectionId);
    }
    this.__dispose();
  }

  /** 先关闭准入并终结待执行节点；在途 Promise 仍等待真实完成，最后级联析构。 / Closes admission and queued work before disposal; active promises retain their real completion lifetime. */
  override __dispose(): void {
    if (this.#mailboxClosed) return;
    this.#mailboxClosed = true;
    try { this.discardQueuedWork(); }
    finally { super.__dispose(); }
  }

  /** 终结尚未执行的框架节点并断开载荷引用，不取消正在运行的业务。 / Settles unexecuted framework nodes and drops payload references without cancelling running business work. */
  private discardQueuedWork(): void {
    const error = new RpcError(SystemErrCode.SceneNotFound, `scene disposed: ${this.self.name}`);
    let droppedOneWay = 0;
    let task: MailboxTask | undefined;
    while ((task = this.dequeueMailboxTask())) {
      if (task.reject) task.reject(error);
      else droppedOneWay += 1;
      this.recycleMailboxTask(task);
    }
    this.#recycledMailboxTasks.length = 0;
    const droppedIngress = this.ingressLength;
    for (let index = this.#controlIngressHead; index < this.#controlIngress.length; index += 1) {
      const item = this.#controlIngress[index];
      if (item) this.releaseControlIngress(item);
    }
    this.#controlIngress.length = 0;
    for (let index = this.#dataIngressHead; index < this.#dataIngress.length; index += 1) {
      const item = this.#dataIngress[index];
      if (item?.kind === "http") discardHttpRequest(item.requestId, false);
    }
    this.#dataIngress.length = 0;
    this.#controlIngressHead = this.#dataIngressHead = 0;
    this.#outboundControl.length = this.#outboundReliable.length = this.#outboundLatest.length = 0;
    this.#connections.clear();
    this.#resourceLeaseFences.Clear();
    this.#deliveredCommittedFactIds.clear();
    this.dropLatestActorLocationFrames();
    // 整个 Scene 退出时无需为失效连接编码回复；唤醒框架等待后由关闭身份拒绝迟到结果。 / On Scene disposal, wake framework waits without encoding replies for dead connections.
    for (const buffer of this.#actorTransferBuffers.values()) {
      this.#actorTransferMetrics.cancelled += 1;
      for (const item of buffer.frames) item.resolve?.(undefined);
      buffer.frames.length = 0;
      buffer.bytes = 0;
    }
    this.#actorTransferBuffers.clear();
    if (droppedOneWay || droppedIngress) {
      this.ctx.logger.warn("scene disposal discarded unexecuted work", { droppedOneWay, droppedIngress });
    }
  }

  pushHostFrame(connectionId: number, frame: Uint8Array): void {
    if (this.#mailboxClosed) return;
    if (this.#connections.isDisconnectedFrame(connectionId)) {
      this.#connections.droppedFramesAfterDisconnect += 1;
      return;
    }
    const early = this.tryEarlyRejectResourceLease(frame, { connectionId });
    if (early.rejected) return;
    this.enqueueIngress({
      kind: "frame",
      controlPending: false,
      connectionId,
      frame,
      queuedAtMs: this.#latencies.enabled ? nowMs() : 0,
    }, false);
  }

  pushHostControlFrame(connectionId: number, frame: Uint8Array): void {
    if (this.#mailboxClosed) { this.#processHost.__releaseControlIngress(); return; }
    if (this.#connections.isDisconnectedFrame(connectionId)) {
      this.#connections.droppedFramesAfterDisconnect += 1;
      this.#processHost.__releaseControlIngress();
      return;
    }
    const early = this.tryEarlyRejectResourceLease(frame, { connectionId });
    if (early.rejected) {
      this.#processHost.__releaseControlIngress();
      this.enqueueResponse(connectionId, early.response);
      return;
    }
    this.enqueueIngress({
      kind: "frame",
      controlPending: true,
      connectionId,
      frame,
      queuedAtMs: this.#latencies.enabled ? nowMs() : 0,
    }, true);
  }

  pushHostDisconnect(connectionId: number): void {
    if (this.#mailboxClosed) { this.#processHost.__releaseControlIngress(); return; }
    this.#connections.markDisconnected(connectionId);
    this.enqueueIngress({
      kind: "disconnect",
      controlPending: true,
      connectionId,
      queuedAtMs: this.#latencies.enabled ? nowMs() : 0,
    }, true);
  }

  pushHostHttpRequest(requestId: number, payload: Uint8Array): void {
    if (this.#mailboxClosed) { discardHttpRequest(requestId, false); return; }
    this.enqueueIngress({
      kind: "http",
      controlPending: false,
      requestId,
      payload,
      queuedAtMs: this.#latencies.enabled ? nowMs() : 0,
    }, false);
  }

  private enqueueIngress(event: QueuedEvent, control: boolean): void {
    (control ? this.#controlIngress : this.#dataIngress).push(event);
    this.#metrics.maxIngressQueueLength = Math.max(
      this.#metrics.maxIngressQueueLength,
      this.ingressLength,
    );
  }

  /** 每次进程 Update 消费有界入站队列，并返回打包后的出站任务。 / Drains bounded ingress and returns packed outbound work once per process update. */
  update(maxFrames = 512, includeMetrics = true): SceneUpdateResult {
    const startedAt = nowMs();
    this.__pumpMailbox(maxFrames);
    return this.__completeUpdate(startedAt, includeMetrics);
  }

  __pumpMailbox(maxFrames = 512): number {
    if (this.#mailboxClosed) return 0;
    this.expireActorTransfers(nowMs());
    const startedAt = nowMs();
    const processed = this.mailbox === "unordered"
      ? this.drainUnordered(maxFrames)
      : this.drainOrdered(maxFrames);
    this.#metrics.lastIngressPumpFrames = processed;
    this.#metrics.lastIngressPumpCostMs = nowMs() - startedAt;
    return processed;
  }

  __completeUpdate(startedAt: number, includeMetrics = true): SceneUpdateResult {
    return this.completeUpdate(startedAt, includeMetrics);
  }

  /** 返回本 Scene 是否已排空到可原子切换 Hotfix 的状态。 / Reports whether this Scene is fully drained for an atomic Hotfix switch. */
  __canCommitHotfix(): boolean {
    return this.ingressLength === 0 &&
      this.#latestActorLocationFrameCount === 0 &&
      this.#unorderedTasks.size === 0 &&
      this.#orderedTask === undefined &&
      this.#mailboxInFlight === 0 &&
      this.Tasks.InFlightCount === 0 &&
      !this.#mailboxBusy &&
      this.mailboxTaskLength() === 0;
  }

  /** 注册显式 Handler；生成的装饰器绑定会单独安装。 / Registers explicit handlers; generated decorator bindings are installed separately. */
  protected registerHandlers(): void {}

  /** 构造进程内唯一的子 Scene id，不向业务暴露分隔符约定。 / Builds a process-unique child Scene id without exposing the separator contract. */
  private childSceneId(localId: string): string {
    return `${this.self.name}/${localId}`;
  }

  /**
   * 在当前EntryScene命名空间创建动态子Scene；业务不接触ProcessHost全局容器。
   * Creates a dynamic child Scene inside this EntryScene namespace without
   * exposing the process-wide ProcessHost container to business code.
   */
  SpawnChildScene<T extends Scene>(localId: string, ctor: SceneCtor<T>): T {
    return this.#processHost.spawnScene(this.childSceneId(localId), ctor);
  }

  /** 销毁当前EntryScene拥有的动态子Scene；调用前仍须完成领域清理。 / Despawns an owned child Scene after domain cleanup has completed. */
  DespawnChildScene(localId: string): boolean {
    return this.#processHost.despawnScene(this.childSceneId(localId));
  }

  /**
   * 让已经解析出的本地Actor操作进入其真实mailbox；不能替代Location或跨进程路由。
   * Runs an operation for an already resolved local Actor through its actual
   * mailbox; this cannot replace Location or cross-process routing.
   */
  RunLocalActorMailbox<TActor extends ActorUnit<any[]>, TResult>(
    actor: TActor,
    body: (current: TActor) => MaybePromise<TResult>,
  ): MaybePromise<TResult> {
    return this.#processHost.runActorMailbox(actor.InstanceId, (current) => {
      if (current !== actor) {
        throw new Error(`actor instance changed: ${actor.InstanceId}`);
      }
      return body(actor);
    });
  }

  /** 在本 Scene mailbox 内处理断线；这里禁止无上限重试。 / Handles connection loss inside this Scene's mailbox; avoid unbounded retries here. */
  protected onDisconnect(_connectionId: number): MaybePromise<void> {}

  /** 关闭随下一次出站排空交付，先提交已排队通知；调用方应先清理会话，传输失败仍可能丢帧。 / Delivers close after queued outbound notices at the next drain; clear session state first, as transport failure can still lose frames. */
  protected disconnectClient(connectionId: number): void {
    if (!Number.isInteger(connectionId) || connectionId <= 0) {
      throw new Error(`invalid connection id: ${connectionId}`);
    }
    this.#pendingCloses.add(connectionId);
  }

  /** 为一个客户端连接编码并入队一条 protobuf 消息。 / Encodes and queues one protobuf message for one client connection. */
  protected sendClient<TMessage extends IMessage>(
    connectionId: number,
    descriptor: MessageDescriptor<TMessage>,
    message: TMessage,
  ): void {
    this.sendClientFrame(
      connectionId,
      packFrame(descriptor.msgcode, descriptor.codec.encode(message)),
    );
  }

  /** 只编码一次，再将不可变帧扇出到多个客户端连接。 / Encodes once and fans the immutable frame out to many client connections. */
  protected sendClientMany<TMessage extends IMessage>(
    connectionIds: readonly number[],
    descriptor: MessageDescriptor<TMessage>,
    message: TMessage,
  ): void {
    if (connectionIds.length === 0) return;

    const frame = packFrame(descriptor.msgcode, descriptor.codec.encode(message));
    this.sendClientFrameMany(connectionIds, frame);
  }

  /** 只向一个连接入队已编码帧，复用连接ID字节缓存。 / Queues one encoded frame for one connection while reusing the cached connection-id bytes. */
  private sendClientFrame(
    connectionId: number,
    frame: Uint8Array,
    delivery: ClientFrameDelivery = "reliable",
  ): void {
    this.requireMailboxAlive();
    if (delivery === "latest") this.onClientLatestFrameQueued([connectionId]);
    else this.onClientSendQueued([connectionId]);
    this.outboundQueue(delivery).push({
      connectionIdBytes: this.#connections.packConnectionId(connectionId),
      frame,
    });
  }

  /** 将已编码帧入队；调用后不得再修改该帧。 / Queues an already encoded frame; callers must not mutate it after this call. */
  protected sendClientFrameMany(
    connectionIds: readonly number[],
    frame: Uint8Array,
    delivery: ClientFrameDelivery = "reliable",
  ): void {
    this.requireMailboxAlive();
    if (connectionIds.length === 0) return;
    if (connectionIds.length === 1) {
      this.sendClientFrame(connectionIds[0]!, frame, delivery);
      return;
    }
    if (delivery === "latest") this.onClientLatestFrameQueued(connectionIds);
    else this.onClientSendQueued(connectionIds);
    this.outboundQueue(delivery).push({
      connectionIdBytes: packConnectionIds(connectionIds),
      frame,
    });
  }

  /** 查询本节点声明的只读运行时能力列表。 / Returns the read-only runtime capability identifiers advertised by this node. */
  getRuntimeCapabilities(): readonly string[] {
    return [...this.#runtimeCapabilities];
  }

  /** 检查本节点是否支持指定运行时能力。 / Returns true if this node advertises the given runtime capability. */
  hasRuntimeCapability(capability: string): boolean {
    return this.#runtimeCapabilities.has(capability);
  }

  /** 返回本 Scene 独占的跨机资源代次下界表。 / Returns the instance-owned cross-machine resource epoch floor table. */
  protected get resourceLeaseFences(): ResourceEpochFenceTable {
    return this.#resourceLeaseFences;
  }

  /**
   * Gate 接管就绪屏障：原子安装新的 `(authorityEra, epoch)` 下界并立即清空发送队列中旧代可覆盖下行，
   * 确认停止旧代可覆盖下行后才返回就绪回执；缺失 `resourceLeaseFenceV1` 能力时显式拒绝。
   *
   * Gate takeover readiness barrier: atomically installs the new `(authorityEra, epoch)` floor,
   * purges queued stale replaceable downlink, and returns a readiness receipt; rejects when
   * `resourceLeaseFenceV1` capability is missing.
   */
  installGateLeaseFloor(
    credential: ResourceLeaseCredential,
    nowMs = Date.now(),
  ): GateLeaseFloorReadyReceipt {
    this.requireResourceLeaseFenceCapability();
    const floor = this.#resourceLeaseFences.InstallFloor(credential, nowMs);
    const drainedStaleOutboundCount =
      this.purgeStaleOutboundForResource(credential) +
      this.purgeStaleOutboundForResource(credential, true);
    return {
      tenantId: floor.tenantId,
      resourceType: floor.resourceType,
      resourceId: floor.resourceId,
      authorityEra: floor.authorityEra,
      minEpoch: floor.minEpoch,
      activeOwnerInstance: floor.activeOwnerInstance,
      drainedStaleOutboundCount,
      ready: true,
    };
  }

  /**
   * 备份恢复触发 `RotateAuthorityEra` 后推进租户级 `authorityEra` 下界，并清空发送队列中所有旧 era 下行（含被回滚时间线的旧 era 事实）。
   * Advances this node's tenant-wide `authorityEra` floor after backup restore and purges all queued old-era downlink (including obsolete-era facts).
   */
  advanceResourceAuthorityEra(tenantId: string, newAuthorityEra: bigint): number {
    this.requireResourceLeaseFenceCapability();
    const superseded = this.#resourceLeaseFences.AdvanceAuthorityEra(tenantId, newAuthorityEra);
    this.purgeStaleOutboundForTenantEra(tenantId, newAuthorityEra, false);
    this.purgeStaleOutboundForTenantEra(tenantId, newAuthorityEra, true);
    return superseded;
  }

  /** 核对租约凭证是否仍满足本节点当前代次下界。 / Checks whether a lease credential still satisfies this node's installed floors. */
  verifyResourceLease(
    credential: ResourceLeaseCredential,
    options?: { readonly requireInstalledFloor?: boolean },
  ): ResourceFenceCheckResult {
    return this.#resourceLeaseFences.CheckFence(credential, options);
  }

  /**
   * 异步恢复后或实际产生外部/存储副作用前强制二次核对租约代次；失效时计数并抛出 `ResourceLeaseFenceRejected`。
   * Secondary lease verification after async resumption or before side effects; increments rejection metrics and throws `ResourceLeaseFenceRejected` when stale.
   */
  requireResourceLease(
    credential: ResourceLeaseCredential,
    options?: { readonly requireInstalledFloor?: boolean },
  ): void {
    const check = this.#resourceLeaseFences.CheckFence(credential, options);
    if (check.allowed) return;
    this.#resourceLeaseAsyncRejections += 1;
    throw new RpcError(
      SystemErrCode.ResourceLeaseFenceRejected,
      `resource lease fenced after resumption for ${credential.resourceType}/${credential.resourceId}: ${check.reason}`,
    );
  }

  /** 查询单个资源当前已安装的代次下界记录。 / Returns the installed floor record for one resource, if present. */
  getResourceLeaseFloor(key: ResourceLeaseKey): ResourceEpochFloorRecord | undefined {
    return this.#resourceLeaseFences.GetFloor(key);
  }

  /**
   * 携带跨机资源租约标签向单连接入队客户端帧；普通/可覆盖下行先核对代次并在排空写出前二次复核，
   * 携带 `committedFactEventId` 的已提交业务事实在接管期间不被拦截且按事件号去重投递。
   *
   * Queues a lease-tagged client frame for one connection: ordinary/replaceable frames are fenced
   * on enqueue and again at drain time, while committed durable facts carrying `committedFactEventId`
   * survive handover with at-most-once deduplication.
   */
  sendClientFrameWithLease(
    connectionId: number,
    frame: Uint8Array,
    leaseTag: GateEgressLeaseTag,
    delivery: ClientFrameDelivery = "reliable",
  ): boolean {
    return this.sendClientFrameManyWithLease([connectionId], frame, leaseTag, delivery);
  }

  /**
   * 携带跨机资源租约标签向多个连接扇出客户端帧。
   * Fans out a lease-tagged encoded client frame to multiple client connections.
   */
  sendClientFrameManyWithLease(
    connectionIds: readonly number[],
    frame: Uint8Array,
    leaseTag: GateEgressLeaseTag,
    delivery: ClientFrameDelivery = "reliable",
  ): boolean {
    this.requireMailboxAlive();
    this.requireResourceLeaseFenceCapability();
    if (connectionIds.length === 0) return false;

    if (leaseTag.committedFactEventId !== undefined) {
      if (
        typeof leaseTag.committedFactEventId !== "string" ||
        leaseTag.committedFactEventId.trim().length === 0 ||
        leaseTag.committedFactEventId.includes("\0")
      ) {
        throw new Error("committedFactEventId must be non-empty without NUL when specified");
      }
      const factCheck = this.#resourceLeaseFences.CheckFence(leaseTag.lease);
      if (
        !factCheck.allowed &&
        (factCheck.reason === "invalid_credential" || factCheck.reason === "stale_authority_era")
      ) {
        this.#resourceLeaseOutboundDropped += 1;
        return false;
      }
      const dedupKey = formatCommittedFactDedupKey(leaseTag.lease, leaseTag.committedFactEventId);
      if (this.#deliveredCommittedFactIds.has(dedupKey)) {
        this.#resourceLeaseCommittedFactsDeduplicated += 1;
        return false;
      }
      this.recordDeliveredCommittedFactId(dedupKey);
      this.#resourceLeaseCommittedFactsDelivered += 1;
      const connectionIdBytes = connectionIds.length === 1
        ? this.#connections.packConnectionId(connectionIds[0]!)
        : packConnectionIds(connectionIds);
      this.onClientSendQueued(connectionIds);
      this.outboundQueue("reliable").push({
        connectionIdBytes,
        frame,
        leaseTag,
      });
      return true;
    }

    const check = this.#resourceLeaseFences.CheckFence(leaseTag.lease);
    if (!check.allowed) {
      this.#resourceLeaseOutboundDropped += 1;
      return false;
    }
    const connectionIdBytes = connectionIds.length === 1
      ? this.#connections.packConnectionId(connectionIds[0]!)
      : packConnectionIds(connectionIds);
    if (delivery === "latest") this.onClientLatestFrameQueued(connectionIds);
    else this.onClientSendQueued(connectionIds);
    this.outboundQueue(delivery).push({
      connectionIdBytes,
      frame,
      leaseTag,
    });
    return true;
  }

  /** 按正常 mailbox 与协议分发语义路由本地 call；旧代 ResourceLease 信封在入 mailbox 前早拒绝。 / Routes a local call through normal mailbox dispatch, rejecting stale ResourceLease envelopes before mailbox admission. */
  dispatchLocalCall(frame: Uint8Array): Promise<Uint8Array> {
    let release: (() => void) | undefined;
    try {
      this.requireMailboxAlive();
      const early = this.tryEarlyRejectResourceLease(frame, {});
      if (early.rejected) {
        return early.response ? Promise.resolve(early.response) : Promise.reject(early.error);
      }
      release = this.admitLocalMailboxCall();
      const result = this.dispatchMailbox(() => this.handleFrame(frame), release);
      return Promise.resolve(result).then((response) => {
        if (!response) throw new Error(`scene ${this.self.name} returned no RPC response`);
        return response;
      });
    } catch (error) { release?.(); return Promise.reject(error); }
  }

  /** 路由本地单向帧，不创建响应完成项；旧代 ResourceLease 信封在入 mailbox 前早拒绝。 / Routes a local one-way frame without a response promise, rejecting stale ResourceLease envelopes before mailbox admission. */
  dispatchLocalSend(frame: Uint8Array): MaybePromise<void> {
    this.requireMailboxAlive();
    const early = this.tryEarlyRejectResourceLease(frame, {});
    if (early.rejected) return undefined;
    const release = this.admitLocalMailboxCall();
    try { return this.dispatchMailboxVoid(() => this.handleFrame(frame), release); }
    catch (error) { release(); throw error; }
  }

  /** 本地名额由实际调用持有；快速失败可重复回滚，排队 void 的返回不能提前归还。 / The actual call owns local admission; rollback is idempotent and a queued void return cannot release it early. */
  private admitLocalMailboxCall(): () => void {
    this.requireMailboxAlive();
    const releaseHost = this.#processHost.__admitLocalSceneMailbox(this.self.name, this.#localMailboxPendingCount);
    this.#localMailboxPendingCount += 1;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.#localMailboxPendingCount -= 1;
      releaseHost();
    };
  }

  /** 返回当前Scene mailbox热路径计数；监控读取不会改变队列。 / Returns Scene mailbox hot-path counters without changing the queue. */
  mailboxMetricsSnapshot(): MailboxMetricsSnapshot {
    return { ...this.#mailboxMetrics, queuedDepth: this.mailboxTaskLength() };
  }

  /** 返回当前时点快照，不重置累计计数器。 / Returns a point-in-time snapshot without resetting cumulative counters. */
  metricsSnapshot(): SceneMetricsSnapshot {
    const asyncInFlight = this.#unorderedTasks.size +
      (this.#orderedTask ? 1 : 0) +
      this.Tasks.InFlightCount;
    this.#metrics.maxAsyncInFlight = Math.max(
      this.#metrics.maxAsyncInFlight,
      asyncInFlight,
      this.Tasks.MaxInFlightCount,
    );
    return {
      scene: this.self.name,
      sceneType: this.self.sceneType,
      processedFrames: this.#metrics.processedFrames,
      failedFrames: this.#metrics.failedFrames,
      protocolSuccesses: this.#metrics.protocolSuccesses,
      businessErrors: this.#metrics.businessErrors,
      systemErrors: this.#metrics.systemErrors,
      decodeErrors: this.#metrics.decodeErrors,
      handlerNotFound: this.#metrics.handlerNotFound,
      messageHandlerFailures: this.#metrics.messageHandlerFailures,
      ingressQueueLength: this.ingressLength,
      maxIngressQueueLength: this.#metrics.maxIngressQueueLength,
      lastIngressPumpFrames: this.#metrics.lastIngressPumpFrames,
      lastIngressPumpCostMs: this.#metrics.lastIngressPumpCostMs,
      lastUpdateCostMs: this.#metrics.lastUpdateCostMs,
      lastHandlerCostMs: this.#metrics.lastHandlerCostMs,
      maxHandlerCostMs: this.#metrics.maxHandlerCostMs,
      totalHandlerCostMs: this.#metrics.totalHandlerCostMs,
      asyncInFlight,
      maxAsyncInFlight: this.#metrics.maxAsyncInFlight,
      mailbox: this.mailboxMetricsSnapshot(),
      latencies: this.#latencies.snapshot(),
      customMetrics: [
        this.actorLatestForwardMetricSnapshot(),
        {
          name: "outbound_lanes",
          values: {
            outbound_control_depth: this.#outboundLaneDepths.control,
            outbound_reliable_depth: this.#outboundLaneDepths.reliable,
            outbound_latest_depth: this.#outboundLaneDepths.latest,
            outbound_total_depth: this.#outboundLaneDepths.total,
            outbound_control_depth_max: this.#outboundLaneDepths.maxControl,
            outbound_reliable_depth_max: this.#outboundLaneDepths.maxReliable,
            outbound_latest_depth_max: this.#outboundLaneDepths.maxLatest,
            outbound_total_depth_max: this.#outboundLaneDepths.maxTotal,
            outbound_reliable_enqueued_total: this.#outboundReliableEnqueued,
            outbound_latest_enqueued_total: this.#outboundLatestEnqueued,
          },
          kinds: {
            outbound_control_depth: "gauge",
            outbound_reliable_depth: "gauge",
            outbound_latest_depth: "gauge",
            outbound_total_depth: "gauge",
            outbound_control_depth_max: "gauge",
            outbound_reliable_depth_max: "gauge",
            outbound_latest_depth_max: "gauge",
            outbound_total_depth_max: "gauge",
            outbound_reliable_enqueued_total: "counter",
            outbound_latest_enqueued_total: "counter",
          },
        },
        this.#connections.metricsSnapshot(),
        {
          name: "actor_location_fence",
          values: {
            rejected_total: this.#actorLocationFenceRejections,
          },
          kinds: {
            rejected_total: "counter",
          },
        },
        {
          name: "resource_lease_fence",
          values: {
            tracked_resources: this.#resourceLeaseFences.MetricsSnapshot().trackedResources,
            tracked_tenants: this.#resourceLeaseFences.MetricsSnapshot().trackedTenants,
            floors_installed_total: this.#resourceLeaseFences.MetricsSnapshot().floorsInstalledTotal,
            era_advances_total: this.#resourceLeaseFences.MetricsSnapshot().eraAdvancesTotal,
            ingress_rejected_total: this.#resourceLeaseIngressRejections,
            async_rejected_total: this.#resourceLeaseAsyncRejections,
            outbound_dropped_total: this.#resourceLeaseOutboundDropped,
            committed_facts_delivered_total: this.#resourceLeaseCommittedFactsDelivered,
            committed_facts_deduplicated_total: this.#resourceLeaseCommittedFactsDeduplicated,
          },
          kinds: {
            tracked_resources: "gauge",
            tracked_tenants: "gauge",
            floors_installed_total: "counter",
            era_advances_total: "counter",
            ingress_rejected_total: "counter",
            async_rejected_total: "counter",
            outbound_dropped_total: "counter",
            committed_facts_delivered_total: "counter",
            committed_facts_deduplicated_total: "counter",
          },
        },
      ],
    };
  }

  private drainOutbound(): OutboundBatch[] {
    const controlDepth = this.#outboundControl.length;
    const reliableDepth = this.#outboundReliable.length;
    const latestDepth = this.#outboundLatest.length;
    const totalDepth = controlDepth + reliableDepth + latestDepth;
    this.#outboundLaneDepths.control = controlDepth;
    this.#outboundLaneDepths.reliable = reliableDepth;
    this.#outboundLaneDepths.latest = latestDepth;
    this.#outboundLaneDepths.total = totalDepth;
    this.#outboundLaneDepths.maxControl = Math.max(this.#outboundLaneDepths.maxControl, controlDepth);
    this.#outboundLaneDepths.maxReliable = Math.max(this.#outboundLaneDepths.maxReliable, reliableDepth);
    this.#outboundLaneDepths.maxLatest = Math.max(this.#outboundLaneDepths.maxLatest, latestDepth);
    this.#outboundLaneDepths.maxTotal = Math.max(this.#outboundLaneDepths.maxTotal, totalDepth);
    const control = this.#outboundControl.splice(0, this.#outboundControl.length);
    const reliable = this.filterOutboundByLeaseFence(
      this.#outboundReliable.splice(0, this.#outboundReliable.length),
    );
    const latest = this.filterOutboundByLeaseFence(
      this.#outboundLatest.splice(0, this.#outboundLatest.length),
    );
    if (reliable.length === 0 && latest.length === 0) return control;
    control.push(...reliable, ...latest);
    return control;
  }

  /** 空队列共用只读值，关闭请求仅交付一次。 / Shares an immutable empty value and hands each close request out once. */
  private drainCloses(): readonly number[] {
    if (this.#pendingCloses.size === 0) return NO_CLOSES;
    const closes = [...this.#pendingCloses];
    this.#pendingCloses.clear();
    return closes;
  }

  private outboundQueue(delivery: ClientFrameDelivery): QueuedOutboundBatch[] {
    if (delivery === "latest") {
      this.#outboundLatestEnqueued += 1;
      return this.#outboundLatest;
    }
    this.#outboundReliableEnqueued += 1;
    return this.#outboundReliable;
  }

  private get ingressLength(): number {
    return this.#controlIngress.length - this.#controlIngressHead +
      this.#dataIngress.length - this.#dataIngressHead;
  }

  private dequeueIngress(): QueuedEvent | undefined {
    const controlAvailable = this.#controlIngressHead < this.#controlIngress.length;
    const dataAvailable = this.#dataIngressHead < this.#dataIngress.length;
    if (!controlAvailable && !dataAvailable) return undefined;
    if (controlAvailable && (!dataAvailable || this.#consecutiveDataIngress >= EntryScene.MAX_CONSECUTIVE_DATA_INGRESS)) {
      this.#consecutiveDataIngress = 0;
      const item = this.#controlIngress[this.#controlIngressHead]!;
      this.#controlIngressHead = releaseIngressSlot(this.#controlIngress, this.#controlIngressHead);
      return item;
    }
    this.#consecutiveDataIngress += 1;
    const item = this.#dataIngress[this.#dataIngressHead]!;
    this.#dataIngressHead = releaseIngressSlot(this.#dataIngress, this.#dataIngressHead);
    return item;
  }

  private completeUpdate(startedAt: number, includeMetrics: boolean): SceneUpdateResult {
    this.flushLatestActorLocationFrames();
    this.#metrics.lastUpdateCostMs = nowMs() - startedAt;
    return {
      outbound: this.drainOutbound(),
      closes: this.drainCloses(),
      metrics: includeMetrics ? this.metricsSnapshot() : undefined,
      pendingAsync: this.#orderedTask !== undefined ||
        this.#unorderedTasks.size > 0 ||
        this.#mailboxInFlight > 0 || this.#mailboxBusy || this.mailboxTaskLength() > 0 ||
        this.Tasks.InFlightCount > 0,
      pendingIngress: this.ingressLength > 0,
    };
  }

  private drainOrdered(maxFrames: number): number {
    if (this.#orderedTask) return 0;
    let processed = 0;
    while (
      this.ingressLength > 0 &&
      processed < maxFrames
    ) {
      const item = this.dequeueIngress()!;
      // 将确认转交实际 mailbox 节点；回收回调不捕获整个入站帧，普通数据不创建确认。 / Transfers acknowledgement to the actual mailbox node without capturing the ingress frame or allocating a data receipt.
      const acknowledge = item.controlPending ? this.#processHost.__controlIngressAcknowledgement() : undefined;
      // mailbox 关闭时节点可能未执行就被回收；按是否已开始如实告知 HTTP 调用方（503 或 500）。
      // A closing mailbox may recycle the node unexecuted; tell the HTTP caller truthfully (503 vs 500).
      let started = false;
      const release = item.kind === "http" ? () => discardHttpRequest(item.requestId, started) : acknowledge;
      item.controlPending = false;
      let result: MaybePromise<void>;
      try {
        result = this.dispatchMailbox(() => { started = true; acknowledge?.(); return this.processIngress(item); }, release);
      } catch (error) {
        release?.();
        if (!started) throw error;
        processed += 1;
        this.ctx.logger.error("ordered handler failed", { scene: this.self.name, error });
        continue;
      }
      processed += 1;
      if (isPromiseLike(result)) {
        let task: Promise<void>;
        task = Promise.resolve(result)
          .catch((error) => {
            this.ctx.logger.error("ordered handler failed", { scene: this.self.name, error });
          })
          .finally(() => {
            if (this.#orderedTask === task) this.#orderedTask = undefined;
          });
        this.#orderedTask = task;
        break;
      }
    }
    return processed;
  }

  private drainUnordered(maxFrames: number): number {
    let processed = 0;
    while (
      this.ingressLength > 0 &&
      processed < maxFrames &&
      this.#unorderedTasks.size < EntryScene.MAX_UNORDERED_IN_FLIGHT
    ) {
      const item = this.dequeueIngress()!;
      // 节点已开始执行；只有没有回复时才会以 500 结束。 / The node has started; it ends with 500 only if it never replied.
      const release = item.kind === "http" ? () => discardHttpRequest(item.requestId, true) : undefined;
      try {
        const result = this.processIngress(item);
        if (isPromiseLike(result)) {
          let task: Promise<void>;
          task = Promise.resolve(result)
            .catch((error) => {
              this.ctx.logger.error("unordered handler failed", { error });
            })
            .finally(() => {
              release?.();
              this.#unorderedTasks.delete(task);
            });
          this.#unorderedTasks.add(task);
          this.#metrics.maxAsyncInFlight = Math.max(
            this.#metrics.maxAsyncInFlight,
            this.#unorderedTasks.size,
          );
        } else {
          release?.();
        }
      } catch (error) {
        release?.();
        this.ctx.logger.error("unordered handler failed", { error });
      }
      processed += 1;
    }
    return processed;
  }

  private dispatchMailbox<T>(run: () => MaybePromise<T>, release?: () => void): MaybePromise<T> {
    this.requireMailboxAlive();
    if (this.mailbox === "unordered") {
      this.#mailboxMetrics.fastPathCalls += 1;
      const result = this.executeMailboxTask(run, release);
      if (isPromiseLike(result)) this.#mailboxMetrics.asyncCalls += 1;
      return result;
    }
    if (this.#mailboxBusy) {
      this.#mailboxMetrics.queuedCalls += 1;
      return new Promise<T>((resolve, reject) => {
        this.enqueueMailboxTask(
          run as () => MaybePromise<unknown>,
          resolve as (value: unknown) => void,
          reject,
          false,
          release,
        );
      });
    }
    this.#mailboxMetrics.fastPathCalls += 1;
    this.#mailboxBusy = true;
    return this.runMailboxTask(run, false, release);
  }

  /**
   * 场景单向消息的Mailbox路径；忙时只排队，不创建完成Promise。
   * 如果当前Handler本身异步，仍返回它的异步结果供上层记录错误。
   *
   * One-way Scene mailbox path; a busy mailbox queues without a completion
   * Promise. If the current handler is async, its result is still returned so
   * the caller can observe and log the failure.
   */
  private dispatchMailboxVoid(run: () => MaybePromise<unknown>, release?: () => void): MaybePromise<void> {
    this.requireMailboxAlive();
    if (this.mailbox === "unordered") {
      this.#mailboxMetrics.oneWayFastPathCalls += 1;
      const result = this.executeMailboxTask(run, release);
      if (isPromiseLike(result)) {
        this.#mailboxMetrics.oneWayAsyncCalls += 1;
        // unordered 透传已跟踪生命周期的结果，不进入串行队列。
        // Unordered passes through the lifetime-tracked result without entering the serial queue.
        return result as Promise<void>;
      }
      return undefined;
    }
    if (this.#mailboxBusy) {
      this.#mailboxMetrics.oneWayQueuedCalls += 1;
      this.enqueueMailboxTask(run, undefined, undefined, true, release);
      return undefined;
    }
    this.#mailboxMetrics.oneWayFastPathCalls += 1;
    this.#mailboxBusy = true;
    return this.runMailboxTask(run, true, release) as MaybePromise<void>;
  }

  private runMailboxTask<T>(
    run: () => MaybePromise<T>,
    oneWay = false,
    release?: () => void,
  ): MaybePromise<T> {
    try {
      const result = this.executeMailboxTask(run, release);
      if (isPromiseLike(result)) {
        if (oneWay) this.#mailboxMetrics.oneWayAsyncCalls += 1;
        else this.#mailboxMetrics.asyncCalls += 1;
      }
      if (isPromiseLike(result)) {
        return Promise.resolve(result).then(
          (value) => {
            this.finishMailboxTask();
            return value;
          },
          (error) => {
            this.finishMailboxTask();
            throw error;
          },
        );
      }
      this.finishMailboxTask();
      return result;
    } catch (error) {
      this.finishMailboxTask();
      throw error;
    }
  }

  private finishMailboxTask(): void {
    // 同步任务必须在循环中排空；递归调用会让长串同步消息耗尽V8调用栈。
    // Synchronous tasks drain in a loop; recursive completion would exhaust the V8 stack for a long queue.
    while (true) {
      const next = this.dequeueMailboxTask();
      if (!next) {
        this.#mailboxBusy = false;
        return;
      }
      try {
        const result = this.executeMailboxTask(next.run!);
        if (isPromiseLike(result)) {
          if (next.oneWay === true) this.#mailboxMetrics.oneWayAsyncCalls += 1;
          else this.#mailboxMetrics.asyncCalls += 1;
        }
        if (isPromiseLike(result)) {
          void Promise.resolve(result).then(
            (value) => {
              next.resolve?.(value);
              this.recycleMailboxTask(next);
              this.finishMailboxTask();
            },
            (error) => {
              if (next.reject) next.reject(error);
              else this.ctx.logger.error("one-way scene mailbox failed", { error });
              this.recycleMailboxTask(next);
              this.finishMailboxTask();
            },
          );
          return;
        }
        next.resolve?.(result);
        this.recycleMailboxTask(next);
      } catch (error) {
        if (next.reject) next.reject(error);
        else this.ctx.logger.error("one-way scene mailbox failed", { error });
        this.recycleMailboxTask(next);
      }
    }
  }

  private enqueueMailboxTask(
    run: () => MaybePromise<unknown>,
    resolve?: (value: unknown) => void,
    reject?: (reason?: unknown) => void,
    oneWay = false,
    releaseAdmission?: () => void,
  ): void {
    const task = this.#recycledMailboxTasks.pop() ?? { run };
    task.run = run;
    task.resolve = resolve;
    task.reject = reject;
    task.oneWay = oneWay;
    task.releaseAdmission = releaseAdmission;
    this.#mailboxTasks.push(task);
    this.#mailboxMetrics.queuedDepth += 1;
    this.#mailboxMetrics.maxQueuedDepth = Math.max(
      this.#mailboxMetrics.maxQueuedDepth,
      this.#mailboxMetrics.queuedDepth,
    );
  }

  private dequeueMailboxTask(): MailboxTask | undefined {
    if (this.#mailboxTaskHead >= this.#mailboxTasks.length) return undefined;
    const task = this.#mailboxTasks[this.#mailboxTaskHead];
    this.#mailboxTasks[this.#mailboxTaskHead++] = undefined;
    if (this.#mailboxTaskHead === this.#mailboxTasks.length) {
      this.#mailboxTasks.length = 0;
      this.#mailboxTaskHead = 0;
    } else if (
      this.#mailboxTaskHead >= 1024 &&
      this.#mailboxTaskHead * 2 >= this.#mailboxTasks.length
    ) {
      this.#mailboxTasks.splice(0, this.#mailboxTaskHead);
      this.#mailboxTaskHead = 0;
    }
    this.#mailboxMetrics.queuedDepth = Math.max(
      0,
      this.#mailboxMetrics.queuedDepth - 1,
    );
    return task;
  }

  private recycleMailboxTask(task: MailboxTask): void {
    const release = task.releaseAdmission;
    task.releaseAdmission = undefined;
    release?.();
    task.run = undefined;
    task.resolve = undefined;
    task.reject = undefined;
    task.oneWay = undefined;
    if (!this.#mailboxClosed && this.#recycledMailboxTasks.length < EntryScene.MAX_RECYCLED_MAILBOX_TASKS) {
      this.#recycledMailboxTasks.push(task);
    }
  }

  /** 只在实际业务完成时检查拥有者；销毁不伪造 Promise 已取消。 / Checks ownership at real completion; disposal does not pretend to cancel a business promise. */
  private executeMailboxTask<T>(run: () => MaybePromise<T>, release?: () => void): MaybePromise<T> {
    this.requireMailboxAlive();
    this.#mailboxInFlight += 1;
    let asynchronous = false;
    try {
      const result = run();
      if (isPromiseLike(result)) {
        asynchronous = true;
        return Promise.resolve(result)
          .then(value => { this.requireMailboxAlive(); return value; })
          .finally(() => { this.#mailboxInFlight -= 1; release?.(); });
      }
      this.requireMailboxAlive();
      return result;
    } finally {
      if (!asynchronous) { this.#mailboxInFlight -= 1; release?.(); }
    }
  }

  /** 已关闭 Scene 不接受新的本地工作，也不能返回迟到的成功结果。 / Closed Scenes reject new local work and late successful results. */
  private requireMailboxAlive(): void {
    if (this.#mailboxClosed || this.IsDisposed) {
      throw new RpcError(SystemErrCode.SceneNotFound, `scene disposed: ${this.self.name}`);
    }
  }

  private mailboxTaskLength(): number {
    return this.#mailboxTasks.length - this.#mailboxTaskHead;
  }

  /** 搬入忙碌 mailbox 不算开始；节点销毁和最终回收重复经过这里也只能确认一次。 / Moving into a busy mailbox is not a start; discard and later recycling acknowledge at most once. */
  private releaseControlIngress(item: QueuedEvent): void {
    if (!item.controlPending) return;
    item.controlPending = false;
    this.#processHost.__releaseControlIngress();
  }

  private processIngress(item: QueuedEvent): MaybePromise<void> {
    if (item.kind === "http") return this.processHttpRequest(item.requestId, item.payload);
    this.releaseControlIngress(item);
    if (this.#latencies.enabled) {
      this.#latencies.record("ingress.queue", nowMs() - item.queuedAtMs);
    }
    if (item.kind === "disconnect") {
      this.#connections.forgetConnectionId(item.connectionId);
      this.cancelActorTransfer(item.connectionId);
      try {
        const result = this.onDisconnect(item.connectionId);
        if (isPromiseLike(result)) {
          return Promise.resolve(result)
            .catch((error) => {
              this.ctx.logger.error("disconnect handler failed", {
                connectionId: item.connectionId,
                error,
              });
            })
            .finally(() => {
              this.#sessionComponent?.Remove(item.connectionId);
            });
        }
      } catch (error) {
        this.ctx.logger.error("disconnect handler failed", {
          connectionId: item.connectionId,
          error,
        });
      }
      this.#sessionComponent?.Remove(item.connectionId);
      return;
    }

    if (this.#connections.isDisconnectedFrame(item.connectionId)) {
      this.#connections.droppedFramesAfterDisconnect += 1;
      return;
    }

    this.onClientReceive(item.connectionId);
    if (this.consumeClientControlFrame(item.connectionId, item.frame)) return;
    let response: MaybePromise<Uint8Array | undefined>;
    try {
      response = this.handleFrame(item.frame, { connectionId: item.connectionId });
    } catch (error) {
      this.handleIngressFailure(item.connectionId, error);
      return;
    }
    if (isPromiseLike(response)) {
      const source = this.#connections.retainAsyncIngressSource(item.connectionId);
      return Promise.resolve(response)
        .then(
          value => { this.enqueueResponse(item.connectionId, value, source); },
          error => { this.handleIngressFailure(item.connectionId, error, source); },
        )
        .finally(() => this.#connections.releaseAsyncIngressSource(item.connectionId, source));
    }
    this.enqueueResponse(item.connectionId, response);
  }

  /** 仅关闭仍有效的原入站来源，不使用路由 context 或误关同号新连接；其他异常保持原路径。 / Closes only the valid original source, never a routing context or reused connection ID; other failures keep their existing path. */
  private handleIngressFailure(connectionId: number, error: unknown, source?: AsyncIngressSource): void {
    if (error instanceof RpcError && error.code === SystemErrCode.SceneOverloaded) {
      if (!this.#mailboxClosed && !source?.disconnected) this.disconnectClient(connectionId);
      return;
    }
    throw error;
  }

  private enqueueResponse(
    connectionId: number,
    response: Uint8Array | undefined,
    source?: AsyncIngressSource,
  ): void {
    if (!response || this.#mailboxClosed) return;
    if (source?.disconnected || (!source && this.#connections.isDisconnectedFrame(connectionId))) {
      this.#connections.droppedResponsesAfterDisconnect += 1;
      return;
    }
    this.onClientSendQueued([connectionId]);
    this.#outboundControl.push({
      connectionIdBytes: this.#connections.packConnectionId(connectionId),
      frame: response,
    });
  }

  private handleFrame(
    frame: Uint8Array,
    context: ProtocolContext = {},
  ): MaybePromise<Uint8Array | undefined> {
    const requestContext = context.logger
      ? context
      : { ...context, logger: this.logger };
    const startedAt = nowMs();
    const msgcode = this.#latencies.enabled && frame.length >= 2
      ? readU16BE(frame, 0)
      : undefined;
    try {
      const response = this.routeOrHandleFrame(frame, requestContext);
      if (isPromiseLike(response)) {
        return Promise.resolve(response).then(
          (value) => {
            this.completeHandler(startedAt, false);
            if (this.#latencies.enabled) {
              this.#latencies.record("frame.total", nowMs() - startedAt, msgcode);
            }
            return value;
          },
          (error) => {
            this.completeHandler(startedAt, true);
            if (this.#latencies.enabled) {
              this.#latencies.record("frame.total", nowMs() - startedAt, msgcode);
            }
            throw error;
          },
        );
      }
      this.completeHandler(startedAt, false);
      if (this.#latencies.enabled) {
        this.#latencies.record("frame.total", nowMs() - startedAt, msgcode);
      }
      return response;
    } catch (error) {
      this.completeHandler(startedAt, true);
      if (this.#latencies.enabled) {
        this.#latencies.record("frame.total", nowMs() - startedAt, msgcode);
      }
      throw error;
    }
  }

  private routeOrHandleFrame(
    frame: Uint8Array,
    context: ProtocolContext,
    seenTrace = false,
    seenResourceLease = false,
  ): MaybePromise<Uint8Array | undefined> {
    if (frame.length < 2) return this.registry.handle(frame, context);

    const msgcode = readU16BE(frame, 0);
    if (msgcode === TraceEnvelopeMsgCode) {
      if (seenTrace) {
        this.registry.reportSystemError(
          SystemErrCode.MalformedFrame,
          "duplicate trace envelope is not allowed",
          context,
        );
        return undefined;
      }
      try {
        const envelope = decodeTraceEnvelope(frame);
        const tracedContext: ProtocolContext = {
          ...context,
          traceId: envelope.context.traceId,
          spanId: envelope.context.spanId,
          traceSampled: envelope.context.sampled,
          logger: context.logger?.child({
            traceId: envelope.context.traceId,
            spanId: envelope.context.spanId,
          }),
        };
        return RunWithTraceContext(envelope.context, () =>
          this.routeOrHandleFrame(envelope.frame, tracedContext, true, seenResourceLease));
      } catch (error) {
        if (error instanceof RpcError && error.code === SystemErrCode.SceneOverloaded) throw error;
        this.registry.reportSystemError(
          SystemErrCode.MalformedFrame,
          `invalid trace envelope: ${errorText(error)}`,
          context,
        );
        return undefined;
      }
    }
    if (msgcode === ResourceLeaseEnvelopeMsgCode) {
      if (seenResourceLease || context.resourceLease !== undefined) {
        this.registry.reportSystemError(
          SystemErrCode.MalformedFrame,
          "duplicate resource lease envelope is not allowed",
          context,
        );
        return undefined;
      }
      if (!this.#runtimeCapabilities.has(RESOURCE_LEASE_FENCE_CAPABILITY)) {
        this.#resourceLeaseIngressRejections += 1;
        return this.rejectResourceLeaseOuter(
          frame,
          SystemErrCode.CapabilityUnsupported,
          `scene ${this.self.name} does not support ${RESOURCE_LEASE_FENCE_CAPABILITY}`,
          context,
          seenTrace,
        );
      }
      try {
        const envelope = decodeResourceLeaseEnvelope(frame);
        const credential: ResourceLeaseCredential = {
          tenantId: envelope.tenantId,
          resourceType: envelope.resourceType,
          resourceId: envelope.resourceId,
          authorityEra: envelope.authorityEra,
          epoch: envelope.epoch,
          ownerInstance: envelope.ownerInstance,
        };
        const check = this.#resourceLeaseFences.CheckFence(credential);
        if (!check.allowed) {
          this.#resourceLeaseIngressRejections += 1;
          return this.buildResourceLeaseErrorResponse(
            envelope.frame,
            SystemErrCode.ResourceLeaseFenceRejected,
            `resource lease fenced for ${credential.resourceType}/${credential.resourceId}: ${check.reason}`,
            context,
            seenTrace,
          );
        }
        return this.routeOrHandleFrame(
          envelope.frame,
          {
            ...context,
            resourceLease: credential,
          },
          seenTrace,
          true,
        );
      } catch (error) {
        if (error instanceof RpcError && error.code === SystemErrCode.SceneOverloaded) throw error;
        this.registry.reportSystemError(
          SystemErrCode.MalformedFrame,
          `invalid resource lease envelope: ${errorText(error)}`,
          context,
        );
        return undefined;
      }
    }
    if (msgcode === ActorLocationEnvelopeMsgCode) {
      try {
        const envelope = decodeActorLocationEnvelope(frame);
        return this.#actorRegistry.handle(envelope.frame, {
          actorInstanceId: envelope.instanceId,
          actorLocationFenceToken: envelope.fenceToken,
          resourceLease: context.resourceLease,
          traceId: context.traceId,
          spanId: context.spanId,
          traceSampled: context.traceSampled,
          logger: context.logger,
        });
      } catch (error) {
        if (error instanceof RpcError && error.code === SystemErrCode.SceneOverloaded) throw error;
        this.registry.reportSystemError(
          SystemErrCode.MalformedFrame,
          `invalid actor location envelope: ${errorText(error)}`,
          context,
        );
        return undefined;
      }
    }

    if (msgcode === ActorLocationBatchEnvelopeMsgCode) {
      try {
        return this.dispatchActorLocationBatch(frame, context);
      } catch (error) {
        if (error instanceof RpcError && error.code === SystemErrCode.SceneOverloaded) throw error;
        this.registry.reportSystemError(
          SystemErrCode.MalformedFrame,
          `invalid actor location batch envelope: ${errorText(error)}`,
          context,
        );
        return undefined;
      }
    }

    if (context.connectionId === undefined || context.actorInstanceId !== undefined) {
      return this.registry.handle(frame, context);
    }

    const rpcDescriptor = this.#knownRpcsByCode.get(msgcode);
    const messageDescriptor = this.#knownMessagesByCode.get(msgcode);
    if (
      rpcDescriptor?.routing !== "actor-location" &&
      messageDescriptor?.routing !== "actor-location"
    ) {
      return this.registry.handle(frame, context);
    }

    const transfer = this.#actorTransferBuffers.get(context.connectionId);
    if (transfer) {
      if (transfer.expired) {
        if (rpcDescriptor) this.#actorTransferMetrics.rejected += 1;
        else this.#actorTransferMetrics.dropped += 1;
        return rpcDescriptor
          ? this.registry.routingErrorResponse(
            frame,
            SystemErrCode.ActorTransferring,
            "actor transfer barrier timed out",
            context,
          )
          : undefined;
      }
      const policy = rpcDescriptor?.duringTransfer ??
        messageDescriptor?.duringTransfer ??
        (rpcDescriptor ? "reject" : "drop");
      if (policy === "reject" || (rpcDescriptor && (policy === "drop" || policy === "latest"))) {
        this.#actorTransferMetrics.rejected += 1;
        return this.registry.routingErrorResponse(
          frame,
          SystemErrCode.ActorTransferring,
          "actor is transferring",
          context,
        );
      }
      if (policy === "drop") {
        this.#actorTransferMetrics.dropped += 1;
        return undefined;
      }
      if (policy === "latest") {
        const index = transfer.frames.findIndex(
          (item) => item.msgcode === msgcode && item.resolve === undefined,
        );
        const queued: QueuedActorFrame = { frame, context, msgcode, messageDescriptor };
        if (index >= 0) {
          const nextBytes = transfer.bytes + frame.byteLength - transfer.frames[index].frame.byteLength;
          if (nextBytes > EntryScene.MAX_TRANSFER_BYTES_PER_CONNECTION) {
            this.#actorTransferMetrics.overloaded += 1;
            this.registry.reportSystemError(
              SystemErrCode.SceneOverloaded,
              `actor transfer queue is full for connection ${context.connectionId}`,
              context,
            );
          } else {
            transfer.bytes = nextBytes;
            transfer.frames[index] = queued;
            this.#actorTransferMetrics.enqueued += 1;
          }
        } else if (!this.tryReserveTransferFrame(transfer, frame.byteLength)) {
          this.#actorTransferMetrics.overloaded += 1;
          this.registry.reportSystemError(
            SystemErrCode.SceneOverloaded,
            `actor transfer queue is full for connection ${context.connectionId}`,
            context,
          );
        } else {
          transfer.frames.push(queued);
          this.#actorTransferMetrics.enqueued += 1;
        }
        return undefined;
      }
      if (!this.tryReserveTransferFrame(transfer, frame.byteLength)) {
        this.#actorTransferMetrics.overloaded += 1;
        return this.registry.routingErrorResponse(
          frame,
          SystemErrCode.SceneOverloaded,
          "actor transfer queue is full",
          context,
        );
      }
      if (!rpcDescriptor) {
        transfer.frames.push({ frame, context, msgcode, messageDescriptor });
        this.#actorTransferMetrics.enqueued += 1;
        return undefined;
      }
      return new Promise<Uint8Array | undefined>((resolve) => {
        transfer.frames.push({ frame, context, msgcode, rpcDescriptor, resolve });
        this.#actorTransferMetrics.enqueued += 1;
      });
    }

    return this.dispatchActorLocationFrame(
      context.connectionId,
      frame,
      context,
      rpcDescriptor,
      messageDescriptor,
    );
  }

  private dispatchActorLocationFrame(
    connectionId: number,
    frame: Uint8Array,
    context: ProtocolContext,
    rpcDescriptor?: AnyRpcDescriptor,
    messageDescriptor?: AnyMessageDescriptor,
  ): MaybePromise<Uint8Array | undefined> {
    const target = this.actorLocations.resolveConnection(connectionId);
    if (!target) {
      return this.registry.routingErrorResponse(
        frame,
        SystemErrCode.ActorLocationNotFound,
        `actor location is not bound for connection ${connectionId}`,
        context,
      );
    }

    if (rpcDescriptor) {
      return this.ctx.callActorFrame(
        target,
        frame,
        rpcDescriptor.responseCode,
      ).then(
        (response) => response,
        (error) => this.registry.routingErrorResponse(
          frame,
          error instanceof RpcError ? error.code : SystemErrCode.SceneCallFailed,
          `actor location call failed: ${errorText(error)}`,
          context,
        ),
      );
    }
    if (messageDescriptor?.forwarding === "latest") {
      this.queueLatestActorLocationFrame(
        connectionId,
        target,
        messageDescriptor.msgcode,
        frame,
      );
      return;
    }
    let result: MaybePromise<void>;
    try {
      const routedFrame = encodeActorLocationEnvelope({
        instanceId: target.instanceId,
        fenceToken: target.fenceToken,
        frame,
      });
      result = this.ctx.sendFrame(
        target.scene,
        routedFrame,
        target.resourceLease ? { resourceLease: target.resourceLease } : undefined,
      );
    } catch (error) {
      if (error instanceof RpcError && error.code === SystemErrCode.SceneOverloaded) {
        throw error;
      }
      this.registry.reportSystemError(
        error instanceof RpcError ? error.code : SystemErrCode.SceneCallFailed,
        `actor location send failed: ${errorText(error)}`,
        context,
      );
      return undefined;
    }
    if (!isPromiseLike(result)) return;
    return result.then(
      () => undefined,
      (error) => {
        this.registry.reportSystemError(
          error instanceof RpcError ? error.code : SystemErrCode.SceneCallFailed,
          `actor location send failed: ${errorText(error)}`,
          context,
        );
        return undefined;
      },
    );
  }

  private dispatchActorLocationBatch(
    frame: Uint8Array,
    context: ProtocolContext,
  ): MaybePromise<Uint8Array | undefined> {
    const pending: Promise<unknown>[] = [];
    try {
      forEachActorLocationBatchEntry(frame, (entry) => {
        const msgcode = readU16BE(entry.frame, 0);
        const descriptor = this.#knownMessagesByCode.get(msgcode);
        if (descriptor?.routing !== "actor-location" || descriptor.forwarding !== "latest") {
          throw new Error(`nested msgcode ${msgcode} is not a latest ActorLocation message`);
        }
        const result = this.#actorRegistry.handle(entry.frame, {
          actorInstanceId: entry.instanceId,
          actorLocationFenceToken: entry.fenceToken,
          resourceLease: context.resourceLease,
          traceId: context.traceId,
          spanId: context.spanId,
          traceSampled: context.traceSampled,
          logger: context.logger,
        });
        if (isPromiseLike(result)) pending.push(Promise.resolve(result));
      });
    } catch (error) {
      // 后续项同步拒绝不能使先前等待无人观察；Registry 已记录各项失败，真实任务仍由 Actor 持有。
      // A later synchronous rejection must not orphan earlier waits; Registry records failures and Actors retain actual tasks.
      void Promise.all(pending).catch(() => {});
      throw error;
    }
    if (pending.length === 0) return;
    return Promise.all(pending).then(() => undefined);
  }

  private queueLatestActorLocationFrame(
    connectionId: number,
    target: ActorLocationTarget,
    msgcode: number,
    frame: Uint8Array,
  ): void {
    this.requireMailboxAlive();
    const byMsgcode = this.#latestActorLocationFrames.get(connectionId) ?? new Map();
    const pending = byMsgcode.get(msgcode);
    if (pending) {
      pending.target = target.scene;
      pending.instanceId = target.instanceId;
      pending.fenceToken = target.fenceToken;
      pending.resourceLease = target.resourceLease;
      pending.frame = frame;
      this.#latestActorLocationMetrics.coalesced += 1;
    } else {
      byMsgcode.set(msgcode, {
        target: target.scene,
        instanceId: target.instanceId,
        fenceToken: target.fenceToken,
        resourceLease: target.resourceLease,
        frame,
      });
      this.#latestActorLocationFrameCount += 1;
    }
    this.#latestActorLocationFrames.set(connectionId, byMsgcode);
    this.#latestActorLocationFlushAtMs ??=
      nowMs() + EntryScene.LATEST_ACTOR_FORWARD_WINDOW_MS;
    this.#latestActorLocationMetrics.queued += 1;
  }

  /** 每轮按目标Scene与租约凭证分组形成内部批量帧；发送完成不参与Scene mailbox等待。 / Emits one inner batch per target Scene and lease credential per update without making the Scene mailbox await transport completion. */
  private flushLatestActorLocationFrames(): void {
    if (this.#latestActorLocationFrameCount === 0) return;
    if (
      this.#latestActorLocationFlushAtMs !== undefined &&
      nowMs() < this.#latestActorLocationFlushAtMs
    ) return;
    const byGroup = new Map<string, {
      target: SceneConfig;
      resourceLease?: ResourceLeaseCredential;
      entries: PendingLatestActorLocationFrame[];
    }>();
    for (const byMsgcode of this.#latestActorLocationFrames.values()) {
      for (const pending of byMsgcode.values()) {
        const groupKey = formatLatestBatchGroupKey(pending.target.name, pending.resourceLease);
        const group = byGroup.get(groupKey) ?? {
          target: pending.target,
          resourceLease: pending.resourceLease,
          entries: [],
        };
        group.entries.push(pending);
        byGroup.set(groupKey, group);
      }
    }
    this.#latestActorLocationFrames.clear();
    this.#latestActorLocationFrameCount = 0;
    this.#latestActorLocationFlushAtMs = undefined;

    for (const group of byGroup.values()) {
      const frameCount = group.entries.length;
      try {
        const batch = encodeActorLocationBatchEnvelope(group.entries);
        const delivery = this.ctx.sendFrame(
          group.target,
          batch,
          group.resourceLease ? { resourceLease: group.resourceLease } : undefined,
        );
        this.#latestActorLocationMetrics.forwarded += frameCount;
        this.#latestActorLocationMetrics.batches += 1;
        if (isPromiseLike(delivery)) {
          void Promise.resolve(delivery).catch((error) => {
            this.#latestActorLocationMetrics.failedBatches += 1;
            this.#latestActorLocationMetrics.failedFrames += frameCount;
            this.ctx.logger.error("latest actor batch forwarding failed", {
              target: group.target.name,
              frameCount,
              error,
            });
          });
        }
      } catch (error) {
        this.#latestActorLocationMetrics.failedBatches += 1;
        this.#latestActorLocationMetrics.failedFrames += frameCount;
        this.ctx.logger.error("latest actor batch forwarding failed", {
          target: group.target.name,
          frameCount,
          error,
        });
      }
    }
  }

  private dropLatestActorLocationFrames(connectionId?: number): void {
    if (connectionId !== undefined) {
      const pending = this.#latestActorLocationFrames.get(connectionId);
      if (!pending) return;
      this.#latestActorLocationFrames.delete(connectionId);
      this.#latestActorLocationFrameCount -= pending.size;
      this.#latestActorLocationMetrics.dropped += pending.size;
      if (this.#latestActorLocationFrameCount === 0) {
        this.#latestActorLocationFlushAtMs = undefined;
      }
      return;
    }
    this.#latestActorLocationMetrics.dropped += this.#latestActorLocationFrameCount;
    this.#latestActorLocationFrames.clear();
    this.#latestActorLocationFrameCount = 0;
    this.#latestActorLocationFlushAtMs = undefined;
  }

  private tryReserveTransferFrame(buffer: ActorTransferBuffer, bytes: number): boolean {
    if (
      buffer.frames.length >= EntryScene.MAX_TRANSFER_FRAMES_PER_CONNECTION ||
      buffer.bytes + bytes > EntryScene.MAX_TRANSFER_BYTES_PER_CONNECTION
    ) {
      return false;
    }
    buffer.bytes += bytes;
    return true;
  }

  private expireActorTransfers(currentTimeMs: number): void {
    for (const [connectionId, buffer] of this.#actorTransferBuffers) {
      if (buffer.expired || currentTimeMs < buffer.expiresAtMs) continue;
      buffer.expired = true;
      this.#actorTransferMetrics.timedOut += 1;
      for (const item of buffer.frames.splice(0)) {
        if (item.resolve) this.#actorTransferMetrics.rejected += 1;
        else this.#actorTransferMetrics.dropped += 1;
        item.resolve?.(this.registry.routingErrorResponse(
          item.frame,
          SystemErrCode.ActorTransferring,
          "actor transfer barrier timed out",
          item.context,
        ));
      }
      buffer.bytes = 0;
      this.ctx.logger.error("actor transfer barrier timed out", { connectionId });
    }
  }

  private completeHandler(startedAt: number, failed: boolean): void {
    const cost = nowMs() - startedAt;
    this.#metrics.processedFrames += 1;
    if (failed) this.#metrics.failedFrames += 1;
    this.#metrics.lastHandlerCostMs = cost;
    this.#metrics.maxHandlerCostMs = Math.max(
      this.#metrics.maxHandlerCostMs,
      cost,
    );
    this.#metrics.totalHandlerCostMs += cost;
  }

  private recordProtocolOutcome(outcome: ProtocolOutcome): void {
    switch (outcome.kind) {
      case "success":
        this.#metrics.protocolSuccesses += 1;
        return;
      case "business-error":
        this.#metrics.businessErrors += 1;
        return;
      case "decode-error":
        this.#metrics.decodeErrors += 1;
        break;
      case "handler-not-found":
        this.#metrics.handlerNotFound += 1;
        break;
      case "message-handler-failed":
        this.#metrics.messageHandlerFailures += 1;
        break;
      case "system-error":
        break;
    }
    this.#metrics.systemErrors += 1;
    this.#metrics.failedFrames += 1;
  }

  private registerDecoratedRpcHandlers(): void {
    for (const binding of getRpcBindings(this.constructor)) {
      const descriptor = binding.descriptor;
      const method = (this as unknown as Record<string, unknown>)[binding.method];
      if (typeof method !== "function") {
        throw new Error(`RPC handler is not a function: ${descriptor.name}`);
      }

      this.claimRpcHandler(descriptor.requestCode, binding.method);

      this.registry.register(descriptor.requestCode, {
        responseCode: descriptor.responseCode,
        decode: descriptor.requestCodec.decode,
        encode: descriptor.responseCodec.encode,
        handle: (request, context) => {
          const current = (this as unknown as Record<string, unknown>)[binding.method];
          if (typeof current !== "function") {
            throw new Error(`RPC handler is not a function: ${descriptor.name}`);
          }
          return current.call(this, request, context);
        },
      });
    }
  }

  private registerDecoratedMessageHandlers(): void {
    for (const binding of getMessageBindings(this.constructor)) {
      const descriptor = binding.descriptor;
      const method = (this as unknown as Record<string, unknown>)[binding.method];
      if (typeof method !== "function") {
        throw new Error(`Message handler is not a function: ${descriptor.name}`);
      }

      this.claimMessageHandler(descriptor.msgcode, binding.method);

      this.registry.registerMessage(descriptor.msgcode, {
        decode: descriptor.codec.decode,
        handle: (message, context) => {
          const current = (this as unknown as Record<string, unknown>)[binding.method];
          if (typeof current !== "function") {
            throw new Error(`Message handler is not a function: ${descriptor.name}`);
          }
          return current.call(this, message, context);
        },
      });
    }
  }

  private registerExternalRpcHandlers(): void {
    for (const binding of getSceneRpcHandlerBindings(this.constructor)) {
      let handlerCtor = binding.handlerCtor;
      let handler = new handlerCtor();
      const currentHandler = () => {
        if (handlerCtor !== binding.handlerCtor) {
          handlerCtor = binding.handlerCtor;
          handler = new handlerCtor();
        }
        return handler;
      };
      this.claimRpcHandler(binding.descriptor.requestCode, binding.handlerCtor.name);
      this.registry.register(binding.descriptor.requestCode, {
        responseCode: binding.descriptor.responseCode,
        decode: binding.descriptor.requestCodec.decode,
        encode: binding.descriptor.responseCodec.encode,
        handle: (request, context) => currentHandler().handle(this, request, context),
      });
    }
  }

  private registerExternalMessageHandlers(): void {
    for (const binding of getSceneMessageHandlerBindings(this.constructor)) {
      let handlerCtor = binding.handlerCtor;
      let handler = new handlerCtor();
      const currentHandler = () => {
        if (handlerCtor !== binding.handlerCtor) {
          handlerCtor = binding.handlerCtor;
          handler = new handlerCtor();
        }
        return handler;
      };
      this.claimMessageHandler(binding.descriptor.msgcode, binding.handlerCtor.name);
      this.registry.registerMessage(binding.descriptor.msgcode, {
        decode: binding.descriptor.codec.decode,
        handle: (message, context) => currentHandler().handle(this, message, context),
      });
    }
  }

  private registerSessionRpcHandlers(): void {
    for (const binding of getSessionRpcHandlerBindings(this.constructor)) {
      let handlerCtor = binding.handlerCtor;
      let handler = new handlerCtor();
      const currentHandler = () => {
        if (handlerCtor !== binding.handlerCtor) {
          handlerCtor = binding.handlerCtor;
          handler = new handlerCtor();
        }
        return handler;
      };
      this.claimRpcHandler(binding.descriptor.requestCode, binding.handlerCtor.name);
      this.registry.register(binding.descriptor.requestCode, {
        responseCode: binding.descriptor.responseCode,
        decode: binding.descriptor.requestCodec.decode,
        encode: binding.descriptor.responseCodec.encode,
        handle: (request, context) => {
          const connectionId = context.connectionId;
          if (connectionId === undefined) {
            throw new RpcError(
              SystemErrCode.SessionNotFound,
              `Session RPC requires a client connection: ${binding.descriptor.name}`,
            );
          }
          const session = this.getOrCreateSession(connectionId);
          return this.#processHost.runActorMailbox(session.InstanceId, (target) =>
            currentHandler().handle(this, target as Session<any[]>, request, context)
          );
        },
      });
    }
  }

  private registerSessionMessageHandlers(): void {
    for (const binding of getSessionMessageHandlerBindings(this.constructor)) {
      let handlerCtor = binding.handlerCtor;
      let handler = new handlerCtor();
      const currentHandler = () => {
        if (handlerCtor !== binding.handlerCtor) {
          handlerCtor = binding.handlerCtor;
          handler = new handlerCtor();
        }
        return handler;
      };
      this.claimMessageHandler(binding.descriptor.msgcode, binding.handlerCtor.name);
      this.registry.registerMessage(binding.descriptor.msgcode, {
        decode: binding.descriptor.codec.decode,
        handle: (message, context) => {
          const connectionId = context.connectionId;
          if (connectionId === undefined) {
            throw new RpcError(
              SystemErrCode.SessionNotFound,
              `Session message requires a client connection: ${binding.descriptor.name}`,
            );
          }
          const session = this.getOrCreateSession(connectionId);
          return this.#processHost.runActorMailboxVoid(session.InstanceId, (target) =>
            currentHandler().handle(this, target as Session<any[]>, message, context)
          );
        },
      });
    }
  }

  private registerUnitRpcHandlers(): void {
    const grouped = groupByCode(
      getUnitRpcHandlerBindings(),
      (binding) => binding.descriptor.requestCode,
    );
    for (const [msgcode, bindings] of grouped) {
      const descriptor = bindings[0].descriptor;
      const handlers = bindings.map((binding) => ({
        binding,
        handlerCtor: binding.handlerCtor,
        handler: new binding.handlerCtor(),
      }));
      const handlerByUnitCtor = new Map<Function, (typeof handlers)[number]>();
      this.#actorRegistry.register(msgcode, {
        responseCode: descriptor.responseCode,
        decode: descriptor.requestCodec.decode,
        encode: descriptor.responseCodec.encode,
        handle: (request, context) => {
          const instanceId = context.actorInstanceId;
          if (instanceId === undefined) {
            throw new RpcError(
              SystemErrCode.ActorLocationNotFound,
              `actor instance id is missing for msgcode ${msgcode}`,
            );
          }
          if (!this.#processHost.Root.Get(instanceId)) {
            throw new RpcError(
              SystemErrCode.ActorLocationNotFound,
              `actor instance not found: ${instanceId}`,
            );
          }
          return this.#processHost.runActorMailbox(instanceId, (actor) => {
            this.requireActorLocationFence(actor, context);
            this.requireActorResourceLeaseFence(context);
            const unitCtor = actor.constructor;
            let binding = handlerByUnitCtor.get(unitCtor);
            if (!binding) {
              binding = handlers.find((item) => actor instanceof item.binding.unitCtor);
              if (binding) handlerByUnitCtor.set(unitCtor, binding);
            }
            if (!binding) {
              throw new RpcError(
                SystemErrCode.HandlerNotFound,
                `Unit RPC handler not found: ${actor.constructor.name} msgcode ${msgcode}`,
              );
            }
            if (binding.handlerCtor !== binding.binding.handlerCtor) {
              binding.handlerCtor = binding.binding.handlerCtor;
              binding.handler = new binding.handlerCtor();
            }
            return binding.handler.handle(actor as unknown as Unit<any[]>, request, context);
          });
        },
      });
    }
  }

  private registerUnitMessageHandlers(): void {
    const grouped = groupByCode(
      getUnitMessageHandlerBindings(),
      (binding) => binding.descriptor.msgcode,
    );
    for (const [msgcode, bindings] of grouped) {
      const descriptor = bindings[0].descriptor;
      const handlers = bindings.map((binding) => ({
        binding,
        handlerCtor: binding.handlerCtor,
        handler: new binding.handlerCtor(),
      }));
      const handlerByUnitCtor = new Map<Function, (typeof handlers)[number]>();
      this.#actorRegistry.registerMessage(msgcode, {
        decode: descriptor.codec.decode,
        handle: (message, context) => {
          const instanceId = context.actorInstanceId;
          if (instanceId === undefined) {
            throw new RpcError(
              SystemErrCode.ActorLocationNotFound,
              `actor instance id is missing for msgcode ${msgcode}`,
            );
          }
          if (!this.#processHost.Root.Get(instanceId)) {
            throw new RpcError(
              SystemErrCode.ActorLocationNotFound,
              `actor instance not found: ${instanceId}`,
            );
          }
          return this.#processHost.runActorMailboxVoid(instanceId, (actor) => {
            this.requireActorLocationFence(actor, context);
            this.requireActorResourceLeaseFence(context);
            const unitCtor = actor.constructor;
            let binding = handlerByUnitCtor.get(unitCtor);
            if (!binding) {
              binding = handlers.find((item) => actor instanceof item.binding.unitCtor);
              if (binding) handlerByUnitCtor.set(unitCtor, binding);
            }
            if (!binding) {
              throw new RpcError(
                SystemErrCode.HandlerNotFound,
                `Unit message handler not found: ${actor.constructor.name} msgcode ${msgcode}`,
              );
            }
            if (binding.handlerCtor !== binding.binding.handlerCtor) {
              binding.handlerCtor = binding.binding.handlerCtor;
              binding.handler = new binding.handlerCtor();
            }
            return binding.handler.handle(actor as unknown as Unit<any[]>, message, context);
          });
        },
      });
    }
  }

  /** 在真实Actor mailbox内校验外部路由代次，避免接管后的旧Gate继续驱动业务。 / Validates an external route generation inside the real Actor mailbox so a stale Gate cannot drive gameplay after takeover. */
  private requireActorLocationFence(
    actor: ActorRuntimeEntity<any[]>,
    context: ProtocolContext,
  ): void {
    const token = context.actorLocationFenceToken;
    if (token === undefined) return;
    if (actor.__matchesActorLocationFenceToken(token)) return;
    this.#actorLocationFenceRejections += 1;
    throw new RpcError(
      SystemErrCode.ActorLocationFenceRejected,
      `actor location fence rejected for instance ${actor.InstanceId}`,
    );
  }

  /** 在真实 Actor mailbox 执行前二次核对已携带的跨机资源租约代次。 / Re-verifies an attached cross-machine resource lease right before executing inside the Actor mailbox. */
  private requireActorResourceLeaseFence(context: ProtocolContext): void {
    const lease = context.resourceLease;
    if (!lease) return;
    const check = this.#resourceLeaseFences.CheckFence(lease);
    if (check.allowed) return;
    this.#resourceLeaseIngressRejections += 1;
    throw new RpcError(
      SystemErrCode.ResourceLeaseFenceRejected,
      `resource lease fenced in actor mailbox for ${lease.resourceType}/${lease.resourceId}: ${check.reason}`,
    );
  }

  private requireResourceLeaseFenceCapability(): void {
    if (this.#runtimeCapabilities.has(RESOURCE_LEASE_FENCE_CAPABILITY)) return;
    throw new RpcError(
      SystemErrCode.CapabilityUnsupported,
      `scene ${this.self.name} does not support required capability ${RESOURCE_LEASE_FENCE_CAPABILITY}`,
    );
  }

  private recordDeliveredCommittedFactId(eventId: string): void {
    this.#deliveredCommittedFactIds.add(eventId);
    while (this.#deliveredCommittedFactIds.size > EntryScene.MAX_DELIVERED_COMMITTED_FACT_IDS) {
      const oldest = this.#deliveredCommittedFactIds.keys().next().value;
      if (oldest === undefined) break;
      this.#deliveredCommittedFactIds.delete(oldest);
    }
  }

  private purgeStaleOutboundForResource(
    credential: ResourceLeaseCredential,
    latestLane = false,
  ): number {
    const queue = latestLane ? this.#outboundLatest : this.#outboundReliable;
    let dropped = 0;
    let writeIndex = 0;
    for (let readIndex = 0; readIndex < queue.length; readIndex += 1) {
      const item = queue[readIndex]!;
      const tag = item.leaseTag;
      if (
        tag &&
        tag.lease.tenantId === credential.tenantId &&
        tag.lease.resourceType === credential.resourceType &&
        tag.lease.resourceId === credential.resourceId
      ) {
        const check = this.#resourceLeaseFences.CheckFence(tag.lease);
        if (
          !check.allowed &&
          (
            tag.committedFactEventId === undefined ||
            check.reason === "stale_authority_era" ||
            check.reason === "invalid_credential"
          )
        ) {
          dropped += 1;
          this.#resourceLeaseOutboundDropped += 1;
          continue;
        }
      }
      queue[writeIndex] = item;
      writeIndex += 1;
    }
    queue.length = writeIndex;
    return dropped;
  }

  private purgeStaleOutboundForTenantEra(
    tenantId: string,
    newAuthorityEra: bigint,
    latestLane: boolean,
  ): number {
    const queue = latestLane ? this.#outboundLatest : this.#outboundReliable;
    let dropped = 0;
    let writeIndex = 0;
    for (let readIndex = 0; readIndex < queue.length; readIndex += 1) {
      const item = queue[readIndex]!;
      const tag = item.leaseTag;
      if (
        tag &&
        tag.lease.tenantId === tenantId &&
        tag.lease.authorityEra < newAuthorityEra
      ) {
        dropped += 1;
        this.#resourceLeaseOutboundDropped += 1;
        continue;
      }
      queue[writeIndex] = item;
      writeIndex += 1;
    }
    queue.length = writeIndex;
    return dropped;
  }

  private filterOutboundByLeaseFence(batches: QueuedOutboundBatch[]): OutboundBatch[] {
    if (batches.length === 0) return [];
    const output: OutboundBatch[] = [];
    for (const batch of batches) {
      const tag = batch.leaseTag;
      if (tag) {
        const check = this.#resourceLeaseFences.CheckFence(tag.lease);
        if (
          !check.allowed &&
          (
            tag.committedFactEventId === undefined ||
            check.reason === "stale_authority_era" ||
            check.reason === "invalid_credential"
          )
        ) {
          this.#resourceLeaseOutboundDropped += 1;
          continue;
        }
      }
      output.push({
        connectionIdBytes: batch.connectionIdBytes,
        frame: batch.frame,
      });
    }
    return output;
  }

  private tryEarlyRejectResourceLease(
    frame: Uint8Array,
    context: ProtocolContext,
  ):
    | { readonly rejected: true; readonly response: Uint8Array | undefined; readonly error: RpcError }
    | { readonly rejected: false } {
    if (frame.byteLength < 2) return { rejected: false };
    let candidate = frame;
    let code = readU16BE(candidate, 0);
    let seenTrace = false;
    if (code === TraceEnvelopeMsgCode) {
      seenTrace = true;
      try {
        candidate = decodeTraceEnvelope(candidate).frame;
        if (candidate.byteLength < 2) return { rejected: false };
        code = readU16BE(candidate, 0);
      } catch {
        return { rejected: false };
      }
    }
    if (code !== ResourceLeaseEnvelopeMsgCode) return { rejected: false };
    if (!this.#runtimeCapabilities.has(RESOURCE_LEASE_FENCE_CAPABILITY)) {
      this.#resourceLeaseIngressRejections += 1;
      const message = `scene ${this.self.name} does not support ${RESOURCE_LEASE_FENCE_CAPABILITY}`;
      return {
        rejected: true,
        response: this.rejectResourceLeaseOuter(
          candidate,
          SystemErrCode.CapabilityUnsupported,
          message,
          context,
          seenTrace,
        ),
        error: new RpcError(SystemErrCode.CapabilityUnsupported, message),
      };
    }
    try {
      const envelope = decodeResourceLeaseEnvelope(candidate);
      const check = this.#resourceLeaseFences.CheckFence({
        tenantId: envelope.tenantId,
        resourceType: envelope.resourceType,
        resourceId: envelope.resourceId,
        authorityEra: envelope.authorityEra,
        epoch: envelope.epoch,
        ownerInstance: envelope.ownerInstance,
      });
      if (check.allowed) {
        return { rejected: false };
      }
      this.#resourceLeaseIngressRejections += 1;
      const message = `resource lease fenced for ${envelope.resourceType}/${envelope.resourceId}: ${check.reason}`;
      return {
        rejected: true,
        response: this.buildResourceLeaseErrorResponse(
          envelope.frame,
          SystemErrCode.ResourceLeaseFenceRejected,
          message,
          context,
          seenTrace,
        ),
        error: new RpcError(SystemErrCode.ResourceLeaseFenceRejected, message),
      };
    } catch {
      return { rejected: false };
    }
  }

  private rejectResourceLeaseOuter(
    frame: Uint8Array,
    code: number,
    message: string,
    context: ProtocolContext,
    seenTrace = false,
  ): Uint8Array | undefined {
    try {
      const envelope = decodeResourceLeaseEnvelope(frame);
      return this.buildResourceLeaseErrorResponse(envelope.frame, code, message, context, seenTrace);
    } catch {
      this.registry.reportSystemError(code, message, context);
      return undefined;
    }
  }

  private buildResourceLeaseErrorResponse(
    innerFrame: Uint8Array,
    code: number,
    message: string,
    context: ProtocolContext,
    seenTrace = false,
  ): Uint8Array | undefined {
    let targetFrame = innerFrame;
    if (!seenTrace && targetFrame.byteLength >= 2 && readU16BE(targetFrame, 0) === TraceEnvelopeMsgCode) {
      try {
        targetFrame = decodeTraceEnvelope(targetFrame).frame;
      } catch {
        this.registry.reportSystemError(code, message, context);
        return undefined;
      }
    }
    if (targetFrame.byteLength < 2) {
      this.registry.reportSystemError(code, message, context);
      return undefined;
    }
    const targetCode = readU16BE(targetFrame, 0);
    if (targetCode === TraceEnvelopeMsgCode || targetCode === ResourceLeaseEnvelopeMsgCode) {
      this.registry.reportSystemError(code, message, context);
      return undefined;
    }
    if (targetCode === ActorLocationBatchEnvelopeMsgCode) {
      this.registry.reportSystemError(code, message, context);
      return undefined;
    }
    if (targetCode === ActorLocationEnvelopeMsgCode) {
      try {
        const actorEnvelope = decodeActorLocationEnvelope(targetFrame);
        return this.#actorRegistry.routingErrorResponse(
          actorEnvelope.frame,
          code,
          message,
          { ...context, actorInstanceId: actorEnvelope.instanceId },
        );
      } catch {
        this.registry.reportSystemError(code, message, context);
        return undefined;
      }
    }
    return this.registry.routingErrorResponse(targetFrame, code, message, context);
  }

  private registerHttpHandlers(): void {
    const bindings = getSceneHttpHandlerBindings(this.constructor);
    for (const binding of bindings) {
      let handlerCtor = binding.handlerCtor;
      let handler = new handlerCtor();
      const currentHandler = () => {
        if (handlerCtor !== binding.handlerCtor) {
          handlerCtor = binding.handlerCtor;
          handler = new handlerCtor();
        }
        return handler;
      };
      const route = `${binding.method} ${binding.path}`;
      if (this.#httpRoutes.has(route)) {
        throw new Error(`duplicate HTTP handler for ${this.self.sceneType} ${route}`);
      }
      this.#httpRoutes.set(route, (request) => currentHandler().handle(this, request));
      const methods = this.#httpMethodsByPath.get(binding.path) ?? [];
      methods.push(binding.method);
      this.#httpMethodsByPath.set(binding.path, methods);
    }
    if (bindings.length > 0 && !this.self.http) {
      this.ctx.logger.warn("scene has HTTP handlers but no http port configured", {
        scene: this.self.name,
        routes: bindings.length,
      });
    }
  }

  /**
   * 解码并分发一个 HTTP 请求。路由不存在返回 404/405；HttpError 返回其状态；其他异常记录日志并返回 500。
   * Decodes and dispatches one HTTP request. Missing routes answer 404/405; HttpError answers its
   * status; any other failure is logged and answers 500.
   */
  private processHttpRequest(requestId: number, payload: Uint8Array): MaybePromise<void> {
    if (!isHttpRequestPending(requestId)) { discardHttpRequest(requestId, false); return; }
    let request: HttpRequest;
    try {
      request = decodeHttpRequest(payload);
    } catch (error) {
      this.ctx.logger.warn("invalid HTTP request payload", { httpRequestId: requestId, error });
      this.replyHttp(requestId, undefined, () => sendHttpError(requestId, 400, "bad request"));
      return;
    }
    const route = this.#httpRoutes.get(`${request.method} ${request.path}`);
    if (!route) {
      const allowed = this.#httpMethodsByPath.get(request.path);
      this.replyHttp(requestId, request, () => allowed
        ? sendHttpResponse(requestId, jsonResponse({ error: "method not allowed" }, 405, { allow: allowed.join(", ") }))
        : sendHttpError(requestId, 404, "not found"));
      return;
    }
    let result: MaybePromise<HttpResponse>;
    try {
      result = route(request);
    } catch (error) {
      this.failHttp(requestId, request, error);
      return;
    }
    if (isPromiseLike(result)) {
      return Promise.resolve(result).then(
        (response) => this.finishHttp(requestId, request, response),
        (error) => this.failHttp(requestId, request, error),
      );
    }
    this.finishHttp(requestId, request, result);
  }

  private finishHttp(requestId: number, request: HttpRequest, response: HttpResponse): void {
    try {
      this.replyHttp(requestId, request, () => sendHttpResponse(requestId, response));
    } catch (error) {
      this.ctx.logger.error("HTTP handler returned an invalid response", {
        method: request.method,
        path: request.path,
        error,
      });
      this.replyHttp(requestId, request, () => sendHttpError(requestId, 500, "internal error"));
    }
  }

  private failHttp(requestId: number, request: HttpRequest, error: unknown): void {
    if (error instanceof HttpError) {
      this.finishHttp(requestId, request, jsonResponse({ error: error.message }, error.status));
      return;
    }
    this.ctx.logger.error("HTTP handler failed", {
      method: request.method,
      path: request.path,
      error,
    });
    this.replyHttp(requestId, request, () => sendHttpError(requestId, 500, "internal error"));
  }

  private replyHttp(requestId: number, request: HttpRequest | undefined, send: () => boolean): void {
    if (!send()) {
      this.ctx.logger.warn("HTTP reply dropped because the request already timed out", {
        httpRequestId: requestId,
        method: request?.method,
        path: request?.path,
      });
    }
  }

  private claimRpcHandler(msgcode: number, owner: string): void {
    const existing = this.#registeredRpcHandlers.get(msgcode);
    if (existing) {
      throw new Error(
        `duplicate RPC handler for ${this.self.sceneType} msgcode ${msgcode}: ${existing}, ${owner}`,
      );
    }
    this.#registeredRpcHandlers.set(msgcode, owner);
  }

  private claimMessageHandler(msgcode: number, owner: string): void {
    const existing = this.#registeredMessageHandlers.get(msgcode);
    if (existing) {
      throw new Error(
        `duplicate message handler for ${this.self.sceneType} msgcode ${msgcode}: ${existing}, ${owner}`,
      );
    }
    this.#registeredMessageHandlers.set(msgcode, owner);
  }
}

const hostCloseConnection = (globalThis as typeof globalThis & {
  __hostCloseConnection: (connectionId: number) => void;
}).__hostCloseConnection;
const NO_CLOSES: readonly number[] = Object.freeze([]);

/** 引擎测试观察的 EntryScene 内部状态；不属于 Stable API。 / EntryScene internals observed by engine tests; not Stable API. */
export interface EntrySceneInternals {
  readonly actorRegistry: ProtocolRegistry;
  readonly controlIngress: readonly (QueuedEvent | undefined)[];
  readonly dataIngress: readonly (QueuedEvent | undefined)[];
  readonly recycledMailboxTasks: readonly MailboxTask[];
  readonly connections: EntrySceneConnections;
  readonly actorTransferBuffers: ReadonlyMap<number, ActorTransferBuffer>;
  readonly unorderedTasks: ReadonlySet<Promise<void>>;
  readonly orderedTask: Promise<void> | undefined;
  readonly mailboxTasks: readonly (MailboxTask | undefined)[];
}

/** 只供引擎自身测试使用，不从 public.ts 导出。 / For engine tests only; not exported from public.ts. */
export function entrySceneInternals(scene: EntryScene): EntrySceneInternals {
  return readEntrySceneInternals(scene);
}

/**
 * 释放已消费的入口槽位，必要时压缩数组，返回新的队首下标。帧切片可能引用整个 Host 批次，消费后不得等压缩才释放。
 * Releases a consumed ingress slot, compacts when needed and returns the new head index. A frame can retain a whole Host
 * batch, so the slot is cleared immediately rather than at compaction.
 */
function releaseIngressSlot(queue: (QueuedEvent | undefined)[], head: number): number {
  queue[head++] = undefined;
  if (head === queue.length) {
    queue.length = 0;
    return 0;
  }
  if (head >= 1024 && head * 2 >= queue.length) {
    queue.splice(0, head);
    return 0;
  }
  return head;
}

export type EntrySceneCtor = new (config: RuntimeEntrySceneConfig) => EntryScene;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function groupByCode<T>(
  items: readonly T[],
  getCode: (item: T) => number,
): Map<number, T[]> {
  const grouped = new Map<number, T[]>();
  for (const item of items) {
    const code = getCode(item);
    const values = grouped.get(code) ?? [];
    values.push(item);
    grouped.set(code, values);
  }
  return grouped;
}

function formatCommittedFactDedupKey(
  lease: ResourceLeaseCredential,
  eventId: string,
): string {
  return `${lease.tenantId.length}:${lease.tenantId}|${lease.resourceType.length}:${lease.resourceType}|${lease.resourceId.length}:${lease.resourceId}|${eventId.length}:${eventId}`;
}

function formatLatestBatchGroupKey(
  sceneName: string,
  lease: ResourceLeaseCredential | undefined,
): string {
  if (!lease) return `${sceneName.length}:${sceneName}|none`;
  return `${sceneName.length}:${sceneName}|${lease.tenantId.length}:${lease.tenantId}|${lease.resourceType.length}:${lease.resourceType}|${lease.resourceId.length}:${lease.resourceId}|${lease.authorityEra}:${lease.epoch}|${lease.ownerInstance.length}:${lease.ownerInstance}`;
}
