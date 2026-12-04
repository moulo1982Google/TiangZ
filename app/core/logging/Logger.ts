import { CurrentTraceContext } from "../telemetry/TraceContext";

export type LogLevel = "trace" | "debug" | "info" | "warn" | "error";
export type LogCategory = "framework" | "business" | "application";

export interface LogFields {
  readonly category?: LogCategory;
  readonly process?: string;
  readonly scene?: string;
  readonly sceneType?: string;
  readonly actorId?: number | string | bigint;
  readonly connectionId?: number;
  readonly rpcId?: number;
  readonly msgcode?: number;
  readonly traceId?: string;
  readonly requestId?: string;
  readonly unitId?: number | string | bigint;
  readonly [key: string]: unknown;
}

type HostLog = (
  level: number,
  target: string,
  category: string,
  message: string,
  attributes: string,
) => void;

const levelCodes: Readonly<Record<LogLevel, number>> = {
  trace: 0,
  debug: 1,
  info: 2,
  warn: 3,
  error: 4,
};

export class Logger {
  constructor(
    private readonly target: string,
    private readonly boundFields: LogFields = {},
  ) {}

  child(fields: LogFields): Logger {
    return new Logger(this.target, { ...this.boundFields, ...fields });
  }

  trace(message: string, fields?: LogFields): void {
    this.write("trace", message, fields);
  }

  debug(message: string, fields?: LogFields): void {
    this.write("debug", message, fields);
  }

  info(message: string, fields?: LogFields): void {
    this.write("info", message, fields);
  }

  warn(message: string, fields?: LogFields): void {
    this.write("warn", message, fields);
  }

  error(message: string, fields?: LogFields): void {
    this.write("error", message, fields);
  }

  private write(level: LogLevel, message: string, fields: LogFields = {}): void {
    const globals = globalThis as typeof globalThis & {
      __hostLog?: HostLog;
      __hostLogMinLevel?: number;
    };
    if (levelCodes[level] < (globals.__hostLogMinLevel ?? 0)) return;
    const trace = CurrentTraceContext();
    const attributes = {
      ...(trace ? { traceId: trace.traceId, spanId: trace.spanId } : {}),
      ...this.boundFields,
      ...fields,
    };
    const category = attributes.category ?? "application";
    delete (attributes as { category?: LogCategory }).category;
    const hostLog = globals.__hostLog;
    if (!hostLog) {
      console[level === "trace" ? "debug" : level](message, attributes);
      return;
    }
    hostLog(levelCodes[level], this.target, category, message, serialize(attributes));
  }
}

export const CoreLogger = new Logger("core", { category: "framework" });

const MAX_ERROR_DEPTH = 4;
const MAX_AGGREGATE_ERRORS = 16;
const MAX_OBJECT_DEPTH = 12;

function isPassthroughObject(value: object): boolean {
  return (
    value instanceof Date ||
    value instanceof RegExp ||
    value instanceof Map ||
    value instanceof Set ||
    value instanceof ArrayBuffer ||
    ArrayBuffer.isView(value) ||
    value instanceof Number ||
    value instanceof String ||
    value instanceof Boolean
  );
}

function normalizeLogValue(
  value: unknown,
  ancestors: Set<object>,
  errorDepth: number,
  objectDepth: number,
): unknown {
  if (typeof value === "bigint") return value.toString();
  if (value === null || typeof value !== "object") return value;
  if (ancestors.has(value)) return "[Circular]";

  if (value instanceof Error) {
    if (errorDepth >= MAX_ERROR_DEPTH) return "[Truncated]";
    ancestors.add(value);
    try {
      return serializeError(value, ancestors, errorDepth, objectDepth);
    } finally {
      ancestors.delete(value);
    }
  }

  if (isPassthroughObject(value)) return value;

  if (typeof (value as { toJSON?: unknown }).toJSON === "function") {
    if (objectDepth >= MAX_OBJECT_DEPTH) return "[Truncated]";
    ancestors.add(value);
    try {
      const jsonValue = (value as { toJSON: () => unknown }).toJSON();
      if (jsonValue === value) return "[Circular]";
      return normalizeLogValue(jsonValue, ancestors, errorDepth, objectDepth + 1);
    } finally {
      ancestors.delete(value);
    }
  }

  if (Array.isArray(value)) {
    if (objectDepth >= MAX_OBJECT_DEPTH) return "[Truncated]";
    ancestors.add(value);
    try {
      return value.map((item) =>
        normalizeLogValue(item, ancestors, errorDepth, objectDepth + 1),
      );
    } finally {
      ancestors.delete(value);
    }
  }

  if (objectDepth >= MAX_OBJECT_DEPTH) return "[Truncated]";
  ancestors.add(value);
  try {
    const normalized: Record<string, unknown> = {};
    for (const key of Object.keys(value)) {
      normalized[key] = normalizeLogValue(
        (value as Record<string, unknown>)[key],
        ancestors,
        errorDepth,
        objectDepth + 1,
      );
    }
    return normalized;
  } finally {
    ancestors.delete(value);
  }
}

function serializeError(
  error: Error,
  ancestors: Set<object>,
  errorDepth: number,
  objectDepth: number,
): Record<string, unknown> {
  const serialized: Record<string, unknown> = {
    name: error.name,
    message: error.message,
    stack: error.stack,
  };
  const code = (error as { code?: unknown }).code;
  if (typeof code === "string" || typeof code === "number") {
    serialized.code = code;
  }
  const cause = (error as { cause?: unknown }).cause;
  if (cause !== undefined) {
    serialized.cause = normalizeLogValue(cause, ancestors, errorDepth + 1, objectDepth);
  }
  const candidateErrors = (error as { errors?: unknown }).errors;
  const rawErrors = error instanceof AggregateError
    ? error.errors
    : Array.isArray(candidateErrors)
    ? candidateErrors
    : undefined;
  if (rawErrors !== undefined) {
    if (ancestors.has(rawErrors)) {
      serialized.errors = "[Circular]";
    } else {
      ancestors.add(rawErrors);
      try {
        serialized.errors = rawErrors
          .slice(0, MAX_AGGREGATE_ERRORS)
          .map((item) => normalizeLogValue(item, ancestors, errorDepth + 1, objectDepth));
      } finally {
        ancestors.delete(rawErrors);
      }
      if (rawErrors.length > MAX_AGGREGATE_ERRORS) {
        serialized.truncatedErrors = rawErrors.length - MAX_AGGREGATE_ERRORS;
      }
    }
  }
  return serialized;
}

function serialize(value: unknown): string {
  try {
    const normalized = normalizeLogValue(value, new Set<object>(), 0, 0);
    return JSON.stringify(normalized, (_key, nested) =>
      typeof nested === "bigint" ? nested.toString() : nested,
    );
  } catch (error) {
    return JSON.stringify({
      serializationError: error instanceof Error ? error.message : String(error),
    });
  }
}
