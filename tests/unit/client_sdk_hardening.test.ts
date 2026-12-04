import { afterEach, expect, test, vi } from "vitest";
import { ClientConnectionClosedError } from "../../client_sdk/typescript/Core/Net/ClientError";
import {
  type ClientEndpoint,
  type ClientTransport,
  type ClientTransportListener,
  registerClientTransport,
} from "../../client_sdk/typescript/Core/Net/ClientTransport";
import { RpcSocket } from "../../client_sdk/typescript/Core/Net/RpcSocket";
import { BinaryReader, BinaryWriter } from "../../client_sdk/typescript/Core/Protocol/Binary";
import { packFrame } from "../../client_sdk/typescript/Core/Protocol/Frame";
import type { Codec, IResponse } from "../../client_sdk/typescript/Core/Protocol/Message";
import { defineRpc } from "../../client_sdk/typescript/Core/Protocol/Rpc";

interface Echo extends IResponse {
  text?: string;
}

const echoCodec: Codec<Echo> = {
  encode(value) {
    const writer = new BinaryWriter();
    writer.string(1, value.text);
    writer.uint32(90, value.rpcId);
    writer.uint32(91, value.error);
    return writer.finish();
  },
  decode(payload) {
    const reader = new BinaryReader(payload);
    const value: Echo = {};
    while (!reader.eof()) {
      const tag = reader.tag();
      if (tag.fieldNo === 1) value.text = reader.string();
      else if (tag.fieldNo === 90) value.rpcId = reader.uint32();
      else if (tag.fieldNo === 91) value.error = reader.uint32();
      else reader.skip(tag.wireType);
    }
    return value;
  },
};

const EchoRpc = defineRpc<Echo, Echo>({
  name: "Echo",
  requestCode: 101,
  responseCode: 102,
  requestCodec: echoCodec,
  responseCodec: echoCodec,
});

interface MockNativeSocketApi {
  supports(transport: string): boolean;
  create(transport: string, host: string, port: number): number;
  state(handle: number): number;
  error(handle: number): string;
  send(handle: number, frame: Uint8Array): boolean;
  poll(handle: number): ArrayBuffer[];
  close(handle: number): void;
}

const globalWithNative = globalThis as typeof globalThis & {
  __tiangzNativeSocket?: MockNativeSocketApi;
};

afterEach(() => {
  vi.useRealTimers();
  delete globalWithNative.__tiangzNativeSocket;
});

test("T-P0-4: RpcSocket cleans up pending entry and timeout immediately on synchronous send throw", async () => {
  vi.useFakeTimers();
  let listener: ClientTransportListener | undefined;
  let sendError: Error | undefined = new Error("send queue full");
  let lastSentRpcId = 0;

  const unregister = registerClientTransport("websocket", (endpoint: ClientEndpoint) => {
    const transport: ClientTransport = {
      endpoint,
      connected: false,
      setListener(next) {
        listener = next;
      },
      async connect() {
        (this as { connected: boolean }).connected = true;
      },
      send(frame) {
        lastSentRpcId = echoCodec.decode(frame.subarray(2)).rpcId ?? 0;
        if (sendError) throw sendError;
      },
      close() {
        (this as { connected: boolean }).connected = false;
      },
    };
    return transport;
  });

  try {
    const unhandled: Array<[number, number | undefined]> = [];
    const socket = new RpcSocket(
      { transport: "websocket", host: "127.0.0.1", port: 7001 },
      {
        defaultTimeoutMs: 500,
        onUnhandledMessage: (msgcode, rpcId) => unhandled.push([msgcode, rpcId]),
      },
    );

    await expect(socket.call(EchoRpc, { text: "boom" })).rejects.toThrow("send queue full");
    expect(vi.getTimerCount()).toBe(0);

    // 迟到回复不得命中已清理的 pending，应进入 onUnhandledMessage。
    // A late reply for the failed send must not match a stale pending entry.
    listener!.onMessage(
      packFrame(EchoRpc.responseCode, echoCodec.encode({ rpcId: lastSentRpcId, text: "late" })),
    );
    expect(socket.update()).toBe(1);
    expect(unhandled).toEqual([[EchoRpc.responseCode, lastSentRpcId]]);

    // 推进超过默认超时，不应有残留定时器触发。
    vi.advanceTimersByTime(1_000);
    expect(vi.getTimerCount()).toBe(0);

    // 后续正常发送仍可用。
    sendError = undefined;
    const okCall = socket.call(EchoRpc, { text: "ok" });
    await Promise.resolve();
    listener!.onMessage(
      packFrame(EchoRpc.responseCode, echoCodec.encode({ rpcId: lastSentRpcId, text: "reply" })),
    );
    socket.update();
    await expect(okCall).resolves.toMatchObject({ text: "reply" });
    expect(vi.getTimerCount()).toBe(0);
    socket.close();
  } finally {
    unregister();
  }
});

test("T-P0-4: RpcSocket settles once when send synchronously closes transport before throwing", async () => {
  vi.useFakeTimers();
  let listener: ClientTransportListener | undefined;

  const unregister = registerClientTransport("websocket", (endpoint: ClientEndpoint) => {
    const transport: ClientTransport = {
      endpoint,
      connected: false,
      setListener(next) {
        listener = next;
      },
      async connect() {
        (this as { connected: boolean }).connected = true;
      },
      send() {
        (this as { connected: boolean }).connected = false;
        listener?.onClose(new Error("reset during send"));
        throw new Error("secondary send error");
      },
      close() {
        (this as { connected: boolean }).connected = false;
      },
    };
    return transport;
  });

  try {
    const socket = new RpcSocket({ transport: "websocket", host: "127.0.0.1", port: 7002 });
    await expect(socket.call(EchoRpc, { text: "race" })).rejects.toBeInstanceOf(ClientConnectionClosedError);
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    unregister();
  }
});

test("T-P1-8: NativeTransport stops pump interval, closes handle, and surfaces onClose once on poll throw", async () => {
  vi.useFakeTimers();
  vi.resetModules();

  let pollCalls = 0;
  let stateCalls = 0;
  const closedHandles: number[] = [];

  globalWithNative.__tiangzNativeSocket = {
    supports: (kind) => kind === "tcp",
    create: () => 42,
    state: () => {
      stateCalls += 1;
      return 1;
    },
    error: () => "",
    send: () => true,
    poll: () => {
      pollCalls += 1;
      if (pollCalls === 2) throw new Error("native poll crashed");
      return [];
    },
    close: (handle) => {
      closedHandles.push(handle);
    },
  };

  const { createClientTransport: createIsolated } = await import(
    "../../client_sdk/typescript/Core/Net/ClientTransport"
  );
  await import("../../client_sdk/typescript/Core/Net/NativeTransport");

  const transport = createIsolated({ transport: "tcp", host: "127.0.0.1", port: 7100 });
  const closeErrors: Error[] = [];
  transport.setListener({
    onMessage: () => {},
    onClose: (error) => closeErrors.push(error),
  });

  await transport.connect();
  expect(transport.connected).toBe(true);
  expect(vi.getTimerCount()).toBe(1);

  // 下一个 10ms 周期 poll 抛错：必须停止定时器、关闭句柄且只触发一次 onClose。
  vi.advanceTimersByTime(10);
  expect(transport.connected).toBe(false);
  expect(vi.getTimerCount()).toBe(0);
  expect(closedHandles).toEqual([42]);
  expect(closeErrors).toHaveLength(1);
  expect(closeErrors[0]?.message).toBe("native poll crashed");

  // 后续继续推进时间，不再重复调用 native api 或抛未捕获异常。
  const callsAfterFailure = { stateCalls, pollCalls };
  vi.advanceTimersByTime(200);
  expect({ stateCalls, pollCalls }).toEqual(callsAfterFailure);
  expect(closedHandles).toEqual([42]);
  expect(closeErrors).toHaveLength(1);
});

test("T-P1-8: NativeTransport cleans up on synchronous first-pump throw and absorbs secondary close failure", async () => {
  vi.useFakeTimers();
  vi.resetModules();

  let attempt = 0;
  const closedHandles: number[] = [];

  globalWithNative.__tiangzNativeSocket = {
    supports: (kind) => kind === "kcp",
    create: () => ++attempt,
    state: (handle) => {
      if (handle === 1) throw new Error("native state boom");
      return 1;
    },
    error: () => "",
    send: () => true,
    poll: () => [],
    close: (handle) => {
      closedHandles.push(handle);
      if (handle === 1) throw new Error("close also failed");
    },
  };

  const { createClientTransport: createIsolated } = await import(
    "../../client_sdk/typescript/Core/Net/ClientTransport"
  );
  await import("../../client_sdk/typescript/Core/Net/NativeTransport");

  const transport = createIsolated({ transport: "kcp", host: "127.0.0.1", port: 7101 });
  const closeErrors: Error[] = [];
  transport.setListener({
    onMessage: () => {},
    onClose: (error) => closeErrors.push(error),
  });

  await expect(transport.connect()).rejects.toThrow("native state boom");
  expect(transport.connected).toBe(false);
  expect(vi.getTimerCount()).toBe(0);
  expect(closedHandles).toEqual([1]);
  expect(closeErrors).toHaveLength(1);
  expect(closeErrors[0]?.message).toBe("native state boom");

  // 首轮同步失败不应卡住 this.connecting，重试应建立新句柄。
  await expect(transport.connect()).resolves.toBeUndefined();
  expect(transport.connected).toBe(true);
  transport.close();
  expect(vi.getTimerCount()).toBe(0);
  expect(closedHandles).toEqual([1, 2]);
});

test("T-P1-8: NativeTransport poll throw surfaces ClientConnectionClosedError through RpcSocket once", async () => {
  vi.useFakeTimers();
  vi.resetModules();

  let pollCalls = 0;
  const closedHandles: number[] = [];

  globalWithNative.__tiangzNativeSocket = {
    supports: (kind) => kind === "tcp",
    create: () => 99,
    state: () => 1,
    error: () => "",
    send: () => true,
    poll: () => {
      pollCalls += 1;
      if (pollCalls >= 2) throw new Error("native bridge fault");
      return [];
    },
    close: (handle) => {
      closedHandles.push(handle);
    },
  };

  await import("../../client_sdk/typescript/Core/Net/NativeTransport");
  const { RpcSocket: IsolatedRpcSocket } = await import(
    "../../client_sdk/typescript/Core/Net/RpcSocket"
  );
  const { ClientConnectionClosedError: IsolatedClosedError } = await import(
    "../../client_sdk/typescript/Core/Net/ClientError"
  );

  const states: string[] = [];
  const socket = new IsolatedRpcSocket(
    { transport: "tcp", host: "127.0.0.1", port: 7102 },
    { onStateChange: (state) => states.push(state) },
  );
  const callPromise = socket.call(EchoRpc, { text: "in-flight" });
  const rejection = expect(callPromise).rejects.toBeInstanceOf(IsolatedClosedError);
  await Promise.resolve();
  await Promise.resolve();

  vi.advanceTimersByTime(10);
  await rejection;
  expect(socket.state).toBe("closed");
  expect(states).toEqual(["connecting", "connected", "closed"]);
  expect(closedHandles).toEqual([99]);
  expect(vi.getTimerCount()).toBe(0);

  vi.advanceTimersByTime(100);
  expect(pollCalls).toBe(2);
});

test("F-10: NativeTransport close still rejects pending connect when api.close throws and closes handle once", async () => {
  vi.useFakeTimers();
  vi.resetModules();

  const closedHandles: number[] = [];

  globalWithNative.__tiangzNativeSocket = {
    supports: (kind) => kind === "tcp",
    create: () => 77,
    state: () => 0,
    error: () => "",
    send: () => true,
    poll: () => [],
    close: (handle) => {
      closedHandles.push(handle);
      throw new Error("native close failed");
    },
  };

  const { createClientTransport: createIsolated } = await import(
    "../../client_sdk/typescript/Core/Net/ClientTransport"
  );
  await import("../../client_sdk/typescript/Core/Net/NativeTransport");

  const transport = createIsolated({ transport: "tcp", host: "127.0.0.1", port: 7103 });
  const pendingConnect = transport.connect();
  const rejection = expect(pendingConnect).rejects.toThrow("tcp 连接已关闭");
  expect(vi.getTimerCount()).toBe(1);

  expect(() => transport.close()).toThrow("native close failed");
  await rejection;
  expect(closedHandles).toEqual([77]);
  expect(vi.getTimerCount()).toBe(0);

  // 重复 close 不得二次关闭同一句柄。 / Repeated close must not close the same handle twice.
  expect(() => transport.close()).not.toThrow();
  expect(closedHandles).toEqual([77]);
});
