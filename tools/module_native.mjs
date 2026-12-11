import { createHash } from "node:crypto";
import { readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { assertValidNativeWorkspace, projectNativeWorkerSchemaDescriptor } from "@tiangz/native-language-core";

export const BINARY_FRAME_HEADER_BYTES = 12;
export const BINARY_DELIVERY_FIXED_OVERHEAD_BYTES = 64;
export const DEFAULT_PROCESS_MAX_IN_FLIGHT_BYTES = 64 * 1024 * 1024;
export const DEFAULT_PROCESS_MAX_PENDING_DELIVERIES = 16_384;

/** 生成器与检查桥共享声明模块的绑定名称，不猜测任意全局。 / Share declared Native binding names without guessing globals. */
export function moduleNativeGlobalName(moduleId) {
  return `__etsModuleNative_${createHash("sha256").update(moduleId).digest("hex")}`;
}

/** 计算二进制 Worker 的在途字节与待交付预算，优先采用清单显式值并在缺省时按容量推导有界默认值。
 * Resolves binary worker in-flight byte and pending-delivery budgets from manifest overrides or bounded defaults.
 */
export function resolveBinaryWorkerBudgets(worker) {
  const maxPendingDeliveries = worker.maxPendingDeliveries
    ?? Math.min(DEFAULT_PROCESS_MAX_PENDING_DELIVERIES, Math.max(worker.capacity * 2, 16));
  const maxInFlightBytes = worker.maxInflightBytes
    ?? Math.min(
      DEFAULT_PROCESS_MAX_IN_FLIGHT_BYTES,
      (Math.max(worker.maxInputBytes, worker.maxOutputBytes) + BINARY_DELIVERY_FIXED_OVERHEAD_BYTES)
        * maxPendingDeliveries,
    );
  return { maxInFlightBytes, maxPendingDeliveries };
}

/** 解析并校验模块的 .native 语义模型与 Worker 绑定关系，区分二进制 v2 Worker 与传统字符串 Worker。
 * Parses and validates a module's .native schema and worker bindings, partitioning binary v2 and legacy string workers.
 */
export async function loadModuleNativeSchema(module) {
  const sources = await Promise.all((await collectNativeFiles(module.native.source))
    .filter((file) => file.endsWith(".native"))
    .map(async (uri) => ({ uri, text: await readFile(uri, "utf8") })));
  const schema = assertValidNativeWorkspace(sources);
  const workerDescriptor = projectNativeWorkerSchemaDescriptor(schema);
  const declaredWorkers = module.native.relative.workers ?? [];
  const declaredByName = new Map(declaredWorkers.map((worker) => [worker.name, worker]));
  const binaryWorkerNames = new Set((schema.workerOperations ?? []).map((operation) => operation.workerName));
  for (const workerName of binaryWorkerNames) {
    const declared = declaredByName.get(workerName);
    if (!declared) {
      throw new Error(`module ${module.id}: .native declares worker "${workerName}" not found in tiangz.module.json native.workers`);
    }
    if (declared.maxInputBytes < BINARY_FRAME_HEADER_BYTES || declared.maxOutputBytes < BINARY_FRAME_HEADER_BYTES) {
      throw new Error(`module ${module.id}: binary worker "${workerName}" requires maxInputBytes >= ${BINARY_FRAME_HEADER_BYTES} and maxOutputBytes >= ${BINARY_FRAME_HEADER_BYTES}`);
    }
  }
  const binaryWorkers = declaredWorkers.filter((worker) => binaryWorkerNames.has(worker.name));
  const legacyWorkers = declaredWorkers.filter((worker) => !binaryWorkerNames.has(worker.name));
  return { schema, workerDescriptor, declaredWorkers, binaryWorkers, legacyWorkers, binaryWorkerNames };
}

/** Native源码、ABI和crate声明共同决定构建身份，Hotfix不得修改。
 * Native sources, ABI and crate declarations jointly define immutable build identity.
 */
export async function moduleNativeFingerprint(catalog) {
  const hash = createHash("sha256");
  for (const module of catalog.modules.filter((item) => item.native)) {
    const files = new Set([
      ...await collectNativeFiles(module.native.source),
      ...await collectNativeFiles(path.join(module.native.crate, "src")),
      path.join(module.native.crate, "Cargo.toml"),
    ]);
    hash.update(module.id + "\0" + JSON.stringify(module.native.relative) + "\0");
    for (const file of [...files].sort()) {
      hash.update(path.relative(module.root, file).replaceAll(path.sep, "/") + "\0");
      const bytes = await readFile(file);
      hash.update(/\.(native|rs|js|toml|json|ts|txt)$/.test(file) ? bytes.toString("utf8").replaceAll("\r\n", "\n") : bytes);
      hash.update("\0");
    }
    const { workerDescriptor } = await loadModuleNativeSchema(module);
    if (workerDescriptor.operations.length > 0) {
      hash.update("worker-v2\0" + String(workerDescriptor.protocolVersion) + "\0"
        + workerDescriptor.schemaFingerprint + "\0"
        + JSON.stringify(workerDescriptor.operations) + "\0");
    }
  }
  return hash.digest("hex");
}

export async function collectNativeFiles(directory) {
  const files = [];
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const file = path.join(directory, entry.name);
    if (entry.isSymbolicLink()) throw new Error(`native source symlinks are forbidden: ${file}`);
    if (entry.isDirectory()) files.push(...await collectNativeFiles(file));
    else if (entry.isFile()) files.push(file);
  }
  return files.sort();
}
