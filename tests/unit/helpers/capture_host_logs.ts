export interface CapturedHostLog {
  level: number;
  target: string;
  category: string;
  message: string;
  attributes: Record<string, unknown>;
}

export function captureHostLogs(): { logs: CapturedHostLog[]; restore: () => void } {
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
