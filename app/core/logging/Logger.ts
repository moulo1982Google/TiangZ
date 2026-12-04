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

function serializeErrorNested(value: unknown, seen: WeakSet<object>, depth: number): unknown {
  if (typeof value === "bigint") return value.toString();
  if (value instanceof Error) return serializeError(value, seen, depth);
  if (typeof value === "object" && value !== null) {
    if (seen.has(value)) return "[Circular]";
    if (depth >= MAX_ERROR_DEPTH) return "[Truncated]";
  }
  return value;
}

function serializeError(error: Error, seen: WeakSet<object>, depth: number): unknown {
  if (seen.has(error)) return "[Circular]";
  if (depth >= MAX_ERROR_DEPTH) return "[Truncated]";
  seen.add(error);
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
    serialized.cause = serializeErrorNested(cause, seen, depth + 1);
  }
  const candidateErrors = (error as { errors?: unknown }).errors;
  const rawErrors = error instanceof AggregateError
    ? error.errors
    : Array.isArray(candidateErrors)
    ? candidateErrors
    : undefined;
  if (rawErrors !== undefined) {
    serialized.errors = rawErrors
      .slice(0, MAX_AGGREGATE_ERRORS)
      .map((item) => serializeErrorNested(item, seen, depth + 1));
    if (rawErrors.length > MAX_AGGREGATE_ERRORS) {
      serialized.truncatedErrors = rawErrors.length - MAX_AGGREGATE_ERRORS;
    }
  }
  return serialized;
}

function serialize(value: unknown): string {
  try {
    const seenErrors = new WeakSet<object>();
    return JSON.stringify(value, (_key, nested) => {
      if (typeof nested === "bigint") return nested.toString();
      if (nested instanceof Error) {
        return serializeError(nested, seenErrors, 0);
      }
      return nested;
    });
  } catch (error) {
    return JSON.stringify({
      serializationError: error instanceof Error ? error.message : String(error),
    });
  }
}
