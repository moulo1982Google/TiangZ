import { realpathSync } from "node:fs";
import path from "node:path";

/** 规范化已存在的路径（解析 Windows 8.3 短路径、联接与符号链接），路径尚不存在时从最近已存在父目录拼接。 / Canonicalize existing paths (resolving short names, junctions, and symlinks), falling back to the nearest existing ancestor. */
export function canonicalExistingPath(target) {
  const resolved = path.resolve(target);
  try {
    return realpathSync.native(resolved);
  } catch {
    const trailing = [];
    let current = resolved;
    while (true) {
      const parent = path.dirname(current);
      if (parent === current) return resolved;
      trailing.unshift(path.basename(current));
      current = parent;
      try {
        return path.join(realpathSync.native(current), ...trailing);
      } catch {
        // 继续向上寻找最近已存在目录，保留未创建的尾段路径。 / Keep walking up to the nearest existing directory while preserving trailing segments.
      }
    }
  }
}

/** 生成用于跨平台包含判定和去重的路径键（Windows 上统一小写）。 / Normalize a path key for cross-platform containment checks and deduplication (case-folded on Windows). */
export function comparablePath(target, options = {}) {
  const normalized = options.resolveRealPath ? canonicalExistingPath(target) : path.resolve(target);
  return process.platform === "win32" ? normalized.toLowerCase() : normalized;
}

/** 判断 candidate 是否位于 directory 之内；resolveRealPath=true 时先对齐真实路径别名。 / Check whether candidate sits within directory, optionally canonicalizing path aliases first. */
export function isWithinPath(directory, candidate, options = {}) {
  const base = comparablePath(directory, options);
  const target = comparablePath(candidate, options);
  const relative = path.relative(base, target);
  return relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative));
}
