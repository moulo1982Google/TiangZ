import { readU16BE, utf8Decode, utf8Encode } from "../protocol/binary";
import { RpcError } from "../protocol/RpcError";
import { SystemErrCode } from "../protocol/SystemErrCode";
import {
  InternalFrameMsgCode,
  ResourceLeaseEnvelopeLayout,
} from "./InternalFrameProtocol";

/** 节点与 Gate 声明支持跨机资源租约下界校验与信封路由的能力标识。 / Capability identifier advertised by nodes and Gates supporting cross-machine resource lease fencing and envelope routing. */
export const RESOURCE_LEASE_FENCE_CAPABILITY = "resourceLeaseFenceV1";

/** 跨机资源租约内部信封保留消息号（29995）。 / Reserved internal msgcode (29995) for versioned ResourceLease envelopes. */
export const ResourceLeaseEnvelopeMsgCode = InternalFrameMsgCode.ResourceLease;

/** 当前支持的 ResourceLease 内部信封版本号。 / Current supported version number of the ResourceLease internal envelope. */
export const RESOURCE_LEASE_ENVELOPE_VERSION = ResourceLeaseEnvelopeLayout.currentVersion;

const MAX_TENANT_ID_BYTES = 64;
const MAX_RESOURCE_TYPE_BYTES = 128;
const MAX_RESOURCE_ID_BYTES = 256;
const MAX_OWNER_INSTANCE_BYTES = 256;
const MAX_RESOURCE_LEASE_ENVELOPE_BYTES = 1024 * 1024;
const INT64_MAX = 0x7fff_ffff_ffff_ffffn;

/** 跨机受保护资源的唯一逻辑键，与具体游戏类型无关。 / Game-agnostic unique logical key of a lease-protected resource. */
export interface ResourceLeaseKey {
  readonly tenantId: string;
  readonly resourceType: string;
  readonly resourceId: string;
}

/** 随跨机内部路由与出站拦截携带的资源租约凭证。 / Resource lease credential carried across cross-machine routing and egress fencing checks. */
export interface ResourceLeaseCredential extends ResourceLeaseKey {
  readonly authorityEra: bigint;
  readonly epoch: bigint;
  readonly ownerInstance: string;
}

/** 解码后的版本化 ResourceLease 内部信封。 / Decoded versioned ResourceLease internal envelope. */
export interface ResourceLeaseEnvelope extends ResourceLeaseCredential {
  readonly version: number;
  readonly frame: Uint8Array;
}

/** 编码版本化 ResourceLease 内部信封的输入；省略 tenantId 时默认使用 "default"。 / Input for encoding a versioned ResourceLease internal envelope; defaults tenantId to "default" when omitted. */
export interface ResourceLeaseEnvelopeInput {
  readonly version?: number;
  readonly tenantId?: string;
  readonly resourceType: string;
  readonly resourceId: string;
  readonly authorityEra: bigint;
  readonly epoch: bigint;
  readonly ownerInstance: string;
  readonly frame: Uint8Array;
}

/** 本地单调下界表记录的一条权威资源代次下界。 / One monotonic authoritative resource floor stored in ResourceEpochFenceTable. */
export interface ResourceEpochFloorRecord extends ResourceLeaseKey {
  readonly authorityEra: bigint;
  readonly minEpoch: bigint;
  readonly activeOwnerInstance: string;
  readonly installedAtMs: number;
}

/** 资源代次下界校验结果原因枚举。 / Deterministic reason code returned by ResourceEpochFenceTable.CheckFence. */
export type ResourceFenceCheckReason =
  | "ok"
  | "no_floor"
  | "stale_authority_era"
  | "stale_epoch"
  | "owner_mismatch"
  | "invalid_credential";

/** 资源代次下界校验结果。 / Result of checking a resource lease credential against the local monotonic floor. */
export interface ResourceFenceCheckResult {
  readonly allowed: boolean;
  readonly reason: ResourceFenceCheckReason;
  readonly floor?: ResourceEpochFloorRecord;
}

/** 参与受保护资源分配或接管的节点能力声明。 / Runtime capability descriptor reported by a node or Gate participating in protected resource ownership. */
export interface NodeCapabilitySet {
  readonly nodeId: string;
  readonly capabilities: readonly string[];
}

/** Gate 出站帧携带的租约标签；携带 committedFactEventId 表示已提交业务事实，不因接管丢弃并按事件号去重。 / Lease tag attached to Gate outbound frames; committedFactEventId marks a previously committed durable fact delivered with deduplication across handover. */
export interface GateEgressLeaseTag {
  readonly lease: ResourceLeaseCredential;
  readonly committedFactEventId?: string;
}

/** Gate 安装新代下界并确认停止旧代可覆盖下行后返回的就绪回执。 / Readiness receipt returned by a Gate after installing a new lease floor and draining stale replaceable downlink. */
export interface GateLeaseFloorReadyReceipt extends ResourceLeaseKey {
  readonly authorityEra: bigint;
  readonly minEpoch: bigint;
  readonly activeOwnerInstance: string;
  readonly drainedStaleOutboundCount: number;
  readonly ready: boolean;
}

/** 低基数资源租约下界表观测快照。 / Low-cardinality metrics snapshot exported by ResourceEpochFenceTable. */
export interface ResourceEpochFenceMetricsSnapshot {
  readonly trackedResources: number;
  readonly trackedTenants: number;
  readonly floorsInstalledTotal: number;
  readonly eraAdvancesTotal: number;
  readonly rejectedTotal: number;
}

/**
 * 按字典序比较两组 `(authorityEra, epoch)` 权威代次。
 * Compares two `(authorityEra, epoch)` pairs in strict lexicographic order.
 */
export function CompareResourceLeaseEpoch(
  leftEra: bigint,
  leftEpoch: bigint,
  rightEra: bigint,
  rightEpoch: bigint,
): -1 | 0 | 1 {
  if (leftEra !== rightEra) return leftEra < rightEra ? -1 : 1;
  if (leftEpoch !== rightEpoch) return leftEpoch < rightEpoch ? -1 : 1;
  return 0;
}

/**
 * 检查能力集合是否显式声明了 `resourceLeaseFenceV1`。
 * Returns true only when the capability list explicitly advertises `resourceLeaseFenceV1`.
 */
export function HasResourceLeaseFenceCapability(
  capabilities: readonly string[] | undefined,
): boolean {
  if (!capabilities) return false;
  return capabilities.includes(RESOURCE_LEASE_FENCE_CAPABILITY);
}

/**
 * 校验目标节点或 Gate 具备跨机资源租约下界能力；缺失时抛出明确 `CapabilityUnsupported` 错误，严禁静默降级。
 * Verifies that a target node or Gate advertises `resourceLeaseFenceV1`, throwing `CapabilityUnsupported` instead of silently downgrading.
 */
export function RequireResourceLeaseFenceCapability(
  target: NodeCapabilitySet,
  role = "node",
): void {
  if (!HasResourceLeaseFenceCapability(target.capabilities)) {
    throw new RpcError(
      SystemErrCode.CapabilityUnsupported,
      `${role} ${target.nodeId} does not support required capability ${RESOURCE_LEASE_FENCE_CAPABILITY}`,
    );
  }
}

/**
 * 编码版本化 `ResourceLease (29995)` 内部信封；严格校验版本、代次上界与 UTF-8 身份字段长度，防畸形帧进入跨机链路。
 * Encodes a versioned `ResourceLease (29995)` internal envelope with strict version, bigint bound, and UTF-8 field validation.
 */
export function encodeResourceLeaseEnvelope(
  input: ResourceLeaseEnvelopeInput,
): Uint8Array {
  const version = input.version ?? RESOURCE_LEASE_ENVELOPE_VERSION;
  if (version !== RESOURCE_LEASE_ENVELOPE_VERSION) {
    throw new Error(`unsupported resource lease envelope version: ${version}`);
  }
  const tenantId = input.tenantId ?? "default";
  validateLeaseText(tenantId, "tenantId", MAX_TENANT_ID_BYTES);
  validateLeaseText(input.resourceType, "resourceType", MAX_RESOURCE_TYPE_BYTES);
  validateLeaseText(input.resourceId, "resourceId", MAX_RESOURCE_ID_BYTES);
  validateLeaseText(input.ownerInstance, "ownerInstance", MAX_OWNER_INSTANCE_BYTES);
  validatePositiveInt64(input.authorityEra, "authorityEra");
  validatePositiveInt64(input.epoch, "epoch");
  if (input.frame.byteLength < 2) {
    throw new Error("resource lease inner frame is too short");
  }

  const tenantBytes = utf8Encode(tenantId);
  const typeBytes = utf8Encode(input.resourceType);
  const idBytes = utf8Encode(input.resourceId);
  const ownerBytes = utf8Encode(input.ownerInstance);
  const headerBytes =
    ResourceLeaseEnvelopeLayout.fixedHeaderBytes +
    tenantBytes.byteLength +
    typeBytes.byteLength +
    idBytes.byteLength +
    ownerBytes.byteLength;
  const totalBytes = headerBytes + input.frame.byteLength;
  if (totalBytes > MAX_RESOURCE_LEASE_ENVELOPE_BYTES) {
    throw new Error(
      `resource lease envelope exceeds ${MAX_RESOURCE_LEASE_ENVELOPE_BYTES} bytes`,
    );
  }

  const result = new Uint8Array(totalBytes);
  const view = new DataView(result.buffer);
  view.setUint16(
    ResourceLeaseEnvelopeLayout.msgCodeOffset,
    ResourceLeaseEnvelopeMsgCode,
    false,
  );
  result[ResourceLeaseEnvelopeLayout.versionOffset] = version;
  result[ResourceLeaseEnvelopeLayout.flagsOffset] = 0;
  view.setBigUint64(
    ResourceLeaseEnvelopeLayout.authorityEraOffset,
    input.authorityEra,
    true,
  );
  view.setBigUint64(ResourceLeaseEnvelopeLayout.epochOffset, input.epoch, true);
  view.setUint16(
    ResourceLeaseEnvelopeLayout.tenantIdLengthOffset,
    tenantBytes.byteLength,
    false,
  );
  view.setUint16(
    ResourceLeaseEnvelopeLayout.resourceTypeLengthOffset,
    typeBytes.byteLength,
    false,
  );
  view.setUint16(
    ResourceLeaseEnvelopeLayout.resourceIdLengthOffset,
    idBytes.byteLength,
    false,
  );
  view.setUint16(
    ResourceLeaseEnvelopeLayout.ownerInstanceLengthOffset,
    ownerBytes.byteLength,
    false,
  );

  let offset = ResourceLeaseEnvelopeLayout.fixedHeaderBytes;
  result.set(tenantBytes, offset);
  offset += tenantBytes.byteLength;
  result.set(typeBytes, offset);
  offset += typeBytes.byteLength;
  result.set(idBytes, offset);
  offset += idBytes.byteLength;
  result.set(ownerBytes, offset);
  offset += ownerBytes.byteLength;
  result.set(input.frame, offset);
  return result;
}

/**
 * 校验并零拷贝解包 `ResourceLease (29995)` 内部信封；拒绝截断、超长、未知版本/标志与非法身份文本。
 * Validates and unwraps a `ResourceLease (29995)` envelope without copying its inner frame, rejecting truncation, oversize payloads, unknown versions/flags, and malformed text.
 */
export function decodeResourceLeaseEnvelope(
  frame: Uint8Array,
): ResourceLeaseEnvelope {
  if (
    frame.byteLength < ResourceLeaseEnvelopeLayout.fixedHeaderBytes + 2 ||
    readU16BE(frame, ResourceLeaseEnvelopeLayout.msgCodeOffset) !==
      ResourceLeaseEnvelopeMsgCode
  ) {
    throw new Error("invalid resource lease envelope header");
  }
  if (frame.byteLength > MAX_RESOURCE_LEASE_ENVELOPE_BYTES) {
    throw new Error(
      `resource lease envelope exceeds ${MAX_RESOURCE_LEASE_ENVELOPE_BYTES} bytes`,
    );
  }
  const version = frame[ResourceLeaseEnvelopeLayout.versionOffset]!;
  if (version !== RESOURCE_LEASE_ENVELOPE_VERSION) {
    throw new Error(`unsupported resource lease envelope version: ${version}`);
  }
  const flags = frame[ResourceLeaseEnvelopeLayout.flagsOffset]!;
  if (flags !== 0) {
    throw new Error(`invalid resource lease envelope flags: ${flags}`);
  }

  const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
  const authorityEra = view.getBigUint64(
    ResourceLeaseEnvelopeLayout.authorityEraOffset,
    true,
  );
  const epoch = view.getBigUint64(ResourceLeaseEnvelopeLayout.epochOffset, true);
  validatePositiveInt64(authorityEra, "authorityEra");
  validatePositiveInt64(epoch, "epoch");

  const tenantLen = view.getUint16(
    ResourceLeaseEnvelopeLayout.tenantIdLengthOffset,
    false,
  );
  const typeLen = view.getUint16(
    ResourceLeaseEnvelopeLayout.resourceTypeLengthOffset,
    false,
  );
  const idLen = view.getUint16(
    ResourceLeaseEnvelopeLayout.resourceIdLengthOffset,
    false,
  );
  const ownerLen = view.getUint16(
    ResourceLeaseEnvelopeLayout.ownerInstanceLengthOffset,
    false,
  );
  if (tenantLen === 0 || tenantLen > MAX_TENANT_ID_BYTES) {
    throw new Error(`invalid resource lease tenantId length: ${tenantLen}`);
  }
  if (typeLen === 0 || typeLen > MAX_RESOURCE_TYPE_BYTES) {
    throw new Error(`invalid resource lease resourceType length: ${typeLen}`);
  }
  if (idLen === 0 || idLen > MAX_RESOURCE_ID_BYTES) {
    throw new Error(`invalid resource lease resourceId length: ${idLen}`);
  }
  if (ownerLen === 0 || ownerLen > MAX_OWNER_INSTANCE_BYTES) {
    throw new Error(`invalid resource lease ownerInstance length: ${ownerLen}`);
  }

  const payloadOffset =
    ResourceLeaseEnvelopeLayout.fixedHeaderBytes +
    tenantLen +
    typeLen +
    idLen +
    ownerLen;
  if (payloadOffset + 2 > frame.byteLength) {
    throw new Error("resource lease envelope is truncated");
  }

  let offset = ResourceLeaseEnvelopeLayout.fixedHeaderBytes;
  const tenantId = utf8Decode(frame.subarray(offset, offset + tenantLen));
  offset += tenantLen;
  const resourceType = utf8Decode(frame.subarray(offset, offset + typeLen));
  offset += typeLen;
  const resourceId = utf8Decode(frame.subarray(offset, offset + idLen));
  offset += idLen;
  const ownerInstance = utf8Decode(frame.subarray(offset, offset + ownerLen));
  offset += ownerLen;

  validateLeaseText(tenantId, "tenantId", MAX_TENANT_ID_BYTES);
  validateLeaseText(resourceType, "resourceType", MAX_RESOURCE_TYPE_BYTES);
  validateLeaseText(resourceId, "resourceId", MAX_RESOURCE_ID_BYTES);
  validateLeaseText(ownerInstance, "ownerInstance", MAX_OWNER_INSTANCE_BYTES);

  return {
    version,
    tenantId,
    resourceType,
    resourceId,
    authorityEra,
    epoch,
    ownerInstance,
    frame: frame.subarray(offset),
  };
}

/**
 * 可实例化的跨机资源代次单调下界表；由宿主 Scene、Gate 或目录组件各自拥有，绝不使用全局可变单例。
 * 按 `(tenantId, resourceType, resourceId)` 维护单调不降的 `(authorityEra, minEpoch, activeOwnerInstance)`，
 * 并按 `tenantId` 维护权威代次旋转下界，确保旧代与备份恢复前的旧 era 永久无法回退。
 *
 * Instantiable monotonic resource epoch floor table owned by an EntryScene, Gate, or directory
 * component (never a global mutable singleton). Tracks non-decreasing `(authorityEra, minEpoch,
 * activeOwnerInstance)` per `(tenantId, resourceType, resourceId)` plus per-tenant era floors.
 */
export class ResourceEpochFenceTable {
  private readonly floors = new Map<string, ResourceEpochFloorRecord>();
  private readonly tenantEraFloors = new Map<string, bigint>();
  private floorsInstalledTotal = 0;
  private eraAdvancesTotal = 0;
  private rejectedTotal = 0;

  /**
   * 安装或推进单个资源的权威代次下界；重复安装完全相同的 `(era, epoch, ownerInstance)` 幂等成功，
   * 试图回退到旧 `era`、旧 `epoch` 或在同代次改写为不同所有者时立即抛出 `ResourceLeaseFenceRejected`。
   *
   * Installs or advances the monotonic floor for one resource; identical reinstall is idempotent,
   * while any era/epoch regression or conflicting same-epoch owner throws `ResourceLeaseFenceRejected`.
   */
  InstallFloor(
    credential: ResourceLeaseCredential,
    installedAtMs = Date.now(),
  ): ResourceEpochFloorRecord {
    validateResourceLeaseCredential(credential);
    const tenantFloor = this.tenantEraFloors.get(credential.tenantId);
    if (tenantFloor !== undefined && credential.authorityEra < tenantFloor) {
      this.rejectedTotal += 1;
      throw new RpcError(
        SystemErrCode.ResourceLeaseFenceRejected,
        `cannot install stale authorityEra ${credential.authorityEra} below tenant floor ${tenantFloor}`,
      );
    }

    const key = formatResourceKey(credential);
    const existing = this.floors.get(key);
    if (existing) {
      const order = CompareResourceLeaseEpoch(
        credential.authorityEra,
        credential.epoch,
        existing.authorityEra,
        existing.minEpoch,
      );
      if (order < 0) {
        this.rejectedTotal += 1;
        throw new RpcError(
          SystemErrCode.ResourceLeaseFenceRejected,
          `cannot regress resource floor for ${credential.resourceType}/${credential.resourceId}: (${credential.authorityEra}, ${credential.epoch}) < (${existing.authorityEra}, ${existing.minEpoch})`,
        );
      }
      if (order === 0) {
        if (existing.activeOwnerInstance !== credential.ownerInstance) {
          this.rejectedTotal += 1;
          throw new RpcError(
            SystemErrCode.ResourceLeaseFenceRejected,
            `conflicting ownerInstance for ${credential.resourceType}/${credential.resourceId} at (${credential.authorityEra}, ${credential.epoch})`,
          );
        }
        return existing;
      }
    }

    const record: ResourceEpochFloorRecord = Object.freeze({
      tenantId: credential.tenantId,
      resourceType: credential.resourceType,
      resourceId: credential.resourceId,
      authorityEra: credential.authorityEra,
      minEpoch: credential.epoch,
      activeOwnerInstance: credential.ownerInstance,
      installedAtMs,
    });
    this.floors.set(key, record);
    if (tenantFloor === undefined || credential.authorityEra > tenantFloor) {
      this.tenantEraFloors.set(credential.tenantId, credential.authorityEra);
    }
    this.floorsInstalledTotal += 1;
    return record;
  }

  /**
   * 推进租户的 `authorityEra` 下界（用于备份恢复触发 `RotateAuthorityEra` 后的全量隔离）；
   * 同步清理已被新租户 `era` 下界完全支配的旧 `floors` 项以防长期累积，返回被清理数量，且绝不允许向旧 `era` 回退。
   *
   * Monotonically advances the tenant-wide `authorityEra` floor (for backup-restore era rotation),
   * pruning dominated older-era entries from `floors` while preserving identical fencing semantics and rejecting regression.
   */
  AdvanceAuthorityEra(tenantId: string, newAuthorityEra: bigint): number {
    validateLeaseText(tenantId, "tenantId", MAX_TENANT_ID_BYTES);
    validatePositiveInt64(newAuthorityEra, "newAuthorityEra");
    const current = this.tenantEraFloors.get(tenantId);
    if (current !== undefined && newAuthorityEra < current) {
      this.rejectedTotal += 1;
      throw new RpcError(
        SystemErrCode.ResourceLeaseFenceRejected,
        `cannot regress tenant ${tenantId} authorityEra from ${current} to ${newAuthorityEra}`,
      );
    }
    let superseded = 0;
    for (const [key, floor] of this.floors) {
      if (floor.tenantId === tenantId && floor.authorityEra < newAuthorityEra) {
        this.floors.delete(key);
        superseded += 1;
      }
    }
    if (current === undefined || newAuthorityEra > current) {
      this.tenantEraFloors.set(tenantId, newAuthorityEra);
      this.eraAdvancesTotal += 1;
    }
    return superseded;
  }

  /**
   * 显式清理已彻底退役资源的单条代次下界，仅删除 `floors` 中的该资源记录，绝不削弱或回退 `tenantEraFloors`。
   * 仅应在资源生命周期彻底结束且不会再有同代竞争者时调用。
   *
   * Explicitly forgets the floor record for a permanently retired resource without ever weakening
   * or regressing `tenantEraFloors`. Call only after the resource lifecycle has permanently ended.
   */
  ForgetFloor(key: ResourceLeaseKey): boolean {
    validateLeaseText(key.tenantId, "tenantId", MAX_TENANT_ID_BYTES);
    validateLeaseText(key.resourceType, "resourceType", MAX_RESOURCE_TYPE_BYTES);
    validateLeaseText(key.resourceId, "resourceId", MAX_RESOURCE_ID_BYTES);
    return this.floors.delete(formatResourceKey(key));
  }

  /**
   * 核对一条租约凭证是否满足本地租户与资源下界；默认未安装下界时放行，
   * 传入 `requireInstalledFloor: true` 时在缺失下界的情况下显式拒绝。
   *
   * Checks a credential against the local tenant and resource floors; optionally fails closed
   * with `no_floor` when `requireInstalledFloor` is enabled.
   */
  CheckFence(
    credential: ResourceLeaseCredential,
    options?: { readonly requireInstalledFloor?: boolean },
  ): ResourceFenceCheckResult {
    try {
      validateResourceLeaseCredential(credential);
    } catch {
      return { allowed: false, reason: "invalid_credential" };
    }
    const floor = this.floors.get(formatResourceKey(credential));
    const tenantFloor = this.tenantEraFloors.get(credential.tenantId);
    if (tenantFloor !== undefined && credential.authorityEra < tenantFloor) {
      return { allowed: false, reason: "stale_authority_era", floor };
    }
    if (!floor) {
      if (options?.requireInstalledFloor) {
        return { allowed: false, reason: "no_floor" };
      }
      return { allowed: true, reason: "ok" };
    }
    if (credential.authorityEra < floor.authorityEra) {
      return { allowed: false, reason: "stale_authority_era", floor };
    }
    if (credential.authorityEra === floor.authorityEra) {
      if (credential.epoch < floor.minEpoch) {
        return { allowed: false, reason: "stale_epoch", floor };
      }
      if (
        credential.epoch === floor.minEpoch &&
        credential.ownerInstance !== floor.activeOwnerInstance
      ) {
        return { allowed: false, reason: "owner_mismatch", floor };
      }
    }
    return { allowed: true, reason: "ok", floor };
  }

  /**
   * 强制校验租约凭证；不满足本地下界时递增拒绝计数并抛出 `ResourceLeaseFenceRejected`。
   * Enforces the local fence floor, incrementing the rejection counter and throwing `ResourceLeaseFenceRejected` on failure.
   */
  RequireFence(
    credential: ResourceLeaseCredential,
    options?: { readonly requireInstalledFloor?: boolean },
  ): void {
    const check = this.CheckFence(credential, options);
    if (check.allowed) return;
    this.rejectedTotal += 1;
    throw new RpcError(
      SystemErrCode.ResourceLeaseFenceRejected,
      `resource lease fenced for ${credential.resourceType}/${credential.resourceId}: ${check.reason}`,
    );
  }

  /** 查询单个资源当前已安装的代次下界。 / Returns the installed floor record for one resource, if any. */
  GetFloor(key: ResourceLeaseKey): ResourceEpochFloorRecord | undefined {
    return this.floors.get(formatResourceKey(key));
  }

  /** 查询租户当前的最小有效 `authorityEra` 下界。 / Returns the current minimum valid `authorityEra` for a tenant, if any. */
  GetTenantAuthorityEraFloor(tenantId: string): bigint | undefined {
    return this.tenantEraFloors.get(tenantId);
  }

  /** 导出低基数统计快照，不含任何 resourceId 或 ownerInstance 标签。 / Exports low-cardinality metrics without resourceId or ownerInstance labels. */
  MetricsSnapshot(): ResourceEpochFenceMetricsSnapshot {
    return {
      trackedResources: this.floors.size,
      trackedTenants: this.tenantEraFloors.size,
      floorsInstalledTotal: this.floorsInstalledTotal,
      eraAdvancesTotal: this.eraAdvancesTotal,
      rejectedTotal: this.rejectedTotal,
    };
  }

  /** 在宿主 Scene 销毁时清空本实例持有的下界记录。 / Clears floors owned by this table on Scene disposal. */
  Clear(): void {
    this.floors.clear();
    this.tenantEraFloors.clear();
  }
}

function validateResourceLeaseCredential(credential: ResourceLeaseCredential): void {
  validateLeaseText(credential.tenantId, "tenantId", MAX_TENANT_ID_BYTES);
  validateLeaseText(credential.resourceType, "resourceType", MAX_RESOURCE_TYPE_BYTES);
  validateLeaseText(credential.resourceId, "resourceId", MAX_RESOURCE_ID_BYTES);
  validateLeaseText(credential.ownerInstance, "ownerInstance", MAX_OWNER_INSTANCE_BYTES);
  validatePositiveInt64(credential.authorityEra, "authorityEra");
  validatePositiveInt64(credential.epoch, "epoch");
}

function validateLeaseText(value: string, name: string, maxBytes: number): void {
  if (typeof value !== "string" || value.trim().length === 0) {
    throw new Error(`invalid resource lease ${name}: empty`);
  }
  if (value.includes("\0")) {
    throw new Error(`invalid resource lease ${name}: contains NUL`);
  }
  const encoded = utf8Encode(value);
  if (encoded.byteLength > maxBytes) {
    throw new Error(`invalid resource lease ${name}: exceeds ${maxBytes} UTF-8 bytes`);
  }
}

function validatePositiveInt64(value: bigint, name: string): void {
  if (typeof value !== "bigint" || value < 1n || value > INT64_MAX) {
    throw new Error(`invalid resource lease ${name}: must be within 1..${INT64_MAX}`);
  }
}

function formatResourceKey(key: ResourceLeaseKey): string {
  return `${key.tenantId.length}:${key.tenantId}|${key.resourceType.length}:${key.resourceType}|${key.resourceId.length}:${key.resourceId}`;
}
