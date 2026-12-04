import {
  type ClientEndpoint,
  type ClientTransport,
  type ClientTransportKind,
  type ClientTransportListener,
  registerClientTransport,
} from "./ClientTransport";

interface NativeSocketApi {
  supports(transport: string): boolean;
  create(transport: string, host: string, port: number): number;
  state(handle: number): number;
  error(handle: number): string;
  send(handle: number, frame: Uint8Array): boolean;
  poll(handle: number): ArrayBuffer[];
  close(handle: number): void;
}

const nativeApi = (
  globalThis as typeof globalThis & { __tiangzNativeSocket?: NativeSocketApi }
).__tiangzNativeSocket;

if (nativeApi) {
  for (const kind of ["tcp", "kcp"] as const) {
    if (nativeApi.supports(kind)) {
      registerClientTransport(kind, (endpoint) => new NativeClientTransport(endpoint, nativeApi));
    }
  }
}

class NativeClientTransport implements ClientTransport {
  private handle = 0;
  private currentState = 0;
  private listener?: ClientTransportListener;
  private pumpTimer?: ReturnType<typeof setInterval>;
  private connecting?: Promise<void>;
  private cancelConnect?: (error: Error) => void;

  constructor(
    readonly endpoint: ClientEndpoint,
    private readonly api: NativeSocketApi,
  ) {}

  get connected(): boolean {
    return this.currentState === 1;
  }

  setListener(listener: ClientTransportListener): void {
    this.listener = listener;
  }

  connect(): Promise<void> {
    if (this.connected) return Promise.resolve();
    if (this.connecting) return this.connecting;

    let handle: number;
    try {
      handle = this.api.create(
        this.endpoint.transport,
        this.endpoint.host,
        this.endpoint.port,
      );
    } catch (error) {
      return Promise.reject(error instanceof Error ? error : new Error(String(error)));
    }
    if (handle <= 0) {
      return Promise.reject(new Error(`创建 Native ${this.endpoint.transport} 连接失败`));
    }
    this.handle = handle;
    this.currentState = 0;

    let settled = false;
    let closed = false;
    const pending = new Promise<void>((resolve, reject) => {
      const fail = (cause: unknown) => {
        if (closed) return;
        closed = true;
        const error = cause instanceof Error ? cause : new Error(String(cause));
        this.stopPump();
        this.connecting = undefined;
        this.cancelConnect = undefined;
        this.currentState = 2;
        const currentHandle = this.handle;
        this.handle = 0;
        if (currentHandle > 0) {
          try {
            this.api.close(currentHandle);
          } catch {
            // 清理已失效句柄失败时仍需上报原始连接异常。 / Ignore secondary close errors so the original failure is still surfaced.
          }
        }
        if (!settled) {
          settled = true;
          reject(error);
        }
        this.listener?.onClose(error);
      };
      this.cancelConnect = (error) => {
        closed = true;
        this.connecting = undefined;
        this.cancelConnect = undefined;
        if (!settled) {
          settled = true;
          reject(error);
        }
      };
      const pump = () => {
        if (closed || this.handle <= 0) {
          this.stopPump();
          return;
        }
        try {
          this.currentState = this.api.state(this.handle);
          for (const frame of this.api.poll(this.handle)) {
            if (closed || this.handle <= 0) return;
            this.listener?.onMessage(new Uint8Array(frame));
          }
          if (closed || this.handle <= 0) return;
          if (this.currentState === 1) {
            if (!settled) {
              settled = true;
              this.connecting = undefined;
              this.cancelConnect = undefined;
              resolve();
            }
          } else if (this.currentState >= 2) {
            const detail = this.api.error(this.handle);
            fail(new Error(detail || `${this.endpoint.transport} 连接已关闭`));
          }
        } catch (error) {
          fail(error);
        }
      };
      this.pumpTimer = setInterval(pump, 10);
      pump();
    });
    if (!settled) this.connecting = pending;
    return pending;
  }

  send(frame: Uint8Array): void {
    if (!this.connected || !this.api.send(this.handle, frame)) {
      throw new Error(`${this.endpoint.transport} 连接尚未打开或发送队列已满`);
    }
  }

  close(): void {
    this.stopPump();
    const handle = this.handle;
    this.handle = 0;
    this.currentState = 2;
    this.connecting = undefined;
    const cancel = this.cancelConnect;
    this.cancelConnect = undefined;
    try {
      if (handle > 0) this.api.close(handle);
    } finally {
      cancel?.(new Error(`${this.endpoint.transport} 连接已关闭`));
    }
  }

  private stopPump(): void {
    if (this.pumpTimer !== undefined) clearInterval(this.pumpTimer);
    this.pumpTimer = undefined;
  }
}

export type NativeTransportKind = Extract<ClientTransportKind, "tcp" | "kcp">;
