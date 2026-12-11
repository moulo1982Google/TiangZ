import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import net from "node:net";
import path from "node:path";
import { describe, expect, test } from "vitest";

const ROOT = path.resolve(import.meta.dirname, "../..");
const CUSTOM_TCP_MAGIC = Buffer.from("TZCF", "ascii");
const CUSTOM_TCP_HEADER_LEN = 10;
const FLAG_HAS_EXTERNAL_RPC_ID = 0x01;
const ECHO_REQ_MSGCODE = 10_001;
const ECHO_RESP_MSGCODE = 10_002;
const SERVER_PUSH_MSGCODE = 10_020;

interface DecodedCustomFrame {
  readonly msgcode: number;
  readonly extRpcId?: bigint;
  readonly body: Buffer;
}

/** 编码兼容客户端的 `custom-tcp-frame-v1` 线帧（不含默认 4B BE 长度头）。 / Encodes a compatible client `custom-tcp-frame-v1` frame (without the default 4B BE length prefix). */
function encodeCustomTcpFrameV1(
  msgcode: number,
  extRpcId: bigint | undefined,
  body: Buffer,
): Buffer {
  const flags = extRpcId !== undefined ? FLAG_HAS_EXTERNAL_RPC_ID : 0;
  const bodyLen = 2 + (extRpcId !== undefined ? 8 : 0) + body.length;
  const out = Buffer.allocUnsafe(CUSTOM_TCP_HEADER_LEN + bodyLen);
  CUSTOM_TCP_MAGIC.copy(out, 0);
  out[4] = 1;
  out[5] = flags;
  out.writeUInt32LE(bodyLen, 6);
  let offset = CUSTOM_TCP_HEADER_LEN;
  out.writeUInt16LE(msgcode, offset);
  offset += 2;
  if (extRpcId !== undefined) {
    out.writeBigUInt64LE(extRpcId, offset);
    offset += 8;
  }
  body.copy(out, offset);
  return out;
}

/** 增量解帧 `custom-tcp-frame-v1` 字节流。 / Incrementally frames a `custom-tcp-frame-v1` TCP byte stream. */
class CustomTcpV1Client {
  private buffer: Buffer<ArrayBufferLike> = Buffer.alloc(0);
  private readonly frames: DecodedCustomFrame[] = [];
  private readonly waiters: Array<{
    resolve(frame: DecodedCustomFrame): void;
    reject(err: Error): void;
  }> = [];
  private closedError: Error | null = null;

  private constructor(private readonly socket: net.Socket) {
    socket.on("data", (chunk: Buffer) => {
      this.buffer = Buffer.concat([this.buffer, chunk]);
      this.drain();
    });
    socket.on("error", (err) => this.failAll(err));
    socket.on("close", () => this.failAll(new Error("socket closed")));
  }

  static connect(port: number): Promise<CustomTcpV1Client> {
    return new Promise((resolve, reject) => {
      const socket = net.createConnection({ host: "127.0.0.1", port });
      socket.setNoDelay(true);
      socket.once("error", reject);
      socket.once("connect", () => {
        socket.removeListener("error", reject);
        resolve(new CustomTcpV1Client(socket));
      });
    });
  }

  private failAll(err: Error): void {
    if (this.closedError) return;
    this.closedError = err;
    while (this.waiters.length > 0) {
      this.waiters.shift()!.reject(err);
    }
  }

  private drain(): void {
    while (this.buffer.length >= CUSTOM_TCP_HEADER_LEN) {
      if (!this.buffer.subarray(0, 4).equals(CUSTOM_TCP_MAGIC) || this.buffer[4] !== 1) {
        this.failAll(new Error("invalid custom-tcp-frame-v1 magic or version from Gate"));
        this.socket.destroy();
        return;
      }
      const flags = this.buffer[5]!;
      const bodyLen = this.buffer.readUInt32LE(6);
      const totalLen = CUSTOM_TCP_HEADER_LEN + bodyLen;
      if (this.buffer.length < totalLen) return;
      const payload = this.buffer.subarray(CUSTOM_TCP_HEADER_LEN, totalLen);
      this.buffer = this.buffer.subarray(totalLen);

      const msgcode = payload.readUInt16LE(0);
      let extRpcId: bigint | undefined;
      let bodyStart = 2;
      if ((flags & FLAG_HAS_EXTERNAL_RPC_ID) !== 0) {
        extRpcId = payload.readBigUInt64LE(2);
        bodyStart = 10;
      }
      const frame: DecodedCustomFrame = {
        msgcode,
        extRpcId,
        body: Buffer.from(payload.subarray(bodyStart)),
      };
      if (this.waiters.length > 0) {
        this.waiters.shift()!.resolve(frame);
      } else {
        this.frames.push(frame);
      }
    }
  }

  async writeChunk(chunk: Buffer): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      this.socket.write(chunk, (err) => (err ? reject(err) : resolve()));
    });
  }

  nextFrame(timeoutMs = 5_000): Promise<DecodedCustomFrame> {
    if (this.frames.length > 0) return Promise.resolve(this.frames.shift()!);
    if (this.closedError) return Promise.reject(this.closedError);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.waiters.indexOf(waiter);
        if (idx >= 0) this.waiters.splice(idx, 1);
        reject(new Error(`timed out waiting for custom-tcp-frame-v1 frame after ${timeoutMs}ms`));
      }, timeoutMs);
      const waiter = {
        resolve(frame: DecodedCustomFrame) {
          clearTimeout(timer);
          resolve(frame);
        },
        reject(err: Error) {
          clearTimeout(timer);
          reject(err);
        },
      };
      this.waiters.push(waiter);
    });
  }

  async closeCleanly(): Promise<void> {
    await new Promise<void>((resolve) => {
      if (this.socket.destroyed) {
        resolve();
        return;
      }
      this.socket.once("close", () => resolve());
      this.socket.end();
    });
  }
}

async function allocateFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address() as net.AddressInfo;
      server.close(() => resolve(address.port));
    });
  });
}

function encodeProtobufStringField1(text: string): Buffer {
  const utf8 = Buffer.from(text, "utf8");
  return Buffer.concat([Buffer.from([0x0a, utf8.length]), utf8]);
}

function decodeProtobufStringField1(body: Buffer): string {
  let offset = 0;
  while (offset < body.length) {
    let tag = 0;
    let shift = 0;
    while (true) {
      const b = body[offset++]!;
      tag |= (b & 0x7f) << shift;
      if ((b & 0x80) === 0) break;
      shift += 7;
    }
    const fieldNo = tag >>> 3;
    const wireType = tag & 0x07;
    if (wireType === 0) {
      while ((body[offset++]! & 0x80) !== 0) {}
    } else if (wireType === 2) {
      let len = 0;
      let lenShift = 0;
      while (true) {
        const b = body[offset++]!;
        len |= (b & 0x7f) << lenShift;
        if ((b & 0x80) === 0) break;
        lenShift += 7;
      }
      const slice = body.subarray(offset, offset + len);
      offset += len;
      if (fieldNo === 1) return slice.toString("utf8");
    } else {
      throw new Error(`unexpected protobuf wire type ${wireType}`);
    }
  }
  return "";
}

function resolveDebugHostBinary(): string {
  const exe = process.platform === "win32" ? "TiangZ.exe" : "TiangZ";
  const candidate = path.join(ROOT, "target/debug", exe);
  if (!existsSync(candidate)) {
    throw new Error(`debug host binary missing: ${candidate}; run npm run build:runtime:debug first`);
  }
  return candidate;
}

describe("externalWireCodec compatible client real-TCP round-trip (Design §5.2)", () => {
  test(
    "compatible Node TCP client completes fragmented custom-tcp-frame-v1 RPC, server push, and clean disconnect budget return against real TiangZ Gate",
    async () => {
      const hostBinary = resolveDebugHostBinary();
      await mkdir(path.join(ROOT, "temp"), { recursive: true });
      const fixture = await mkdtemp(path.join(ROOT, "temp/wire-codec-roundtrip-"));
      const modulesDir = path.join(fixture, "modules");
      const moduleRoot = path.join(modulesDir, "wirecodec");
      const distDir = path.join(fixture, "dist");
      let child: ChildProcess | undefined;

      try {
        const runTool = (args: string[]) =>
          execFileSync(process.execPath, args, {
            cwd: ROOT,
            encoding: "utf8",
            windowsHide: true,
            stdio: ["ignore", "pipe", "pipe"],
            env: { ...process.env, TIANGZ_MODULES_DIR: modulesDir },
            timeout: 60_000,
          });

        runTool([
          "tools/create_game_module.mjs",
          "--id",
          "org.example.wirecodec",
          "--path",
          moduleRoot,
          "--host-profile",
          "modules",
        ]);

        await writeFile(
          path.join(moduleRoot, "src/model/index.ts"),
          `import {
  EntryScene,
  entryScene,
  defineGameModule,
  type IRequest,
  type IResponse,
  type RpcDescriptor,
  type RuntimeEntrySceneConfig,
} from "#tiangz/core";

export interface EchoRequest extends IRequest {
  text: string;
}

export interface EchoResponse extends IResponse {
  text: string;
}

function encodeVarint(value: number, out: number[]): void {
  let v = value >>> 0;
  while (v >= 0x80) {
    out.push((v & 0x7f) | 0x80);
    v >>>= 7;
  }
  out.push(v);
}

function encodeAscii(text: string): Uint8Array {
  const bytes = new Uint8Array(text.length);
  for (let i = 0; i < text.length; i += 1) {
    bytes[i] = text.charCodeAt(i) & 0x7f;
  }
  return bytes;
}

function decodeAscii(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {
    out += String.fromCharCode(bytes[i]!);
  }
  return out;
}

function decodeTextAndRpc(bytes: Uint8Array): { text: string; rpcId?: number; error?: number; message?: string } {
  let offset = 0;
  let text = "";
  let rpcId: number | undefined;
  let error: number | undefined;
  let message: string | undefined;
  while (offset < bytes.length) {
    let tag = 0;
    let shift = 0;
    while (true) {
      const b = bytes[offset++]!;
      tag |= (b & 0x7f) << shift;
      if ((b & 0x80) === 0) break;
      shift += 7;
    }
    const fieldNo = tag >>> 3;
    const wireType = tag & 0x07;
    if (wireType === 0) {
      let v = 0;
      let s = 0;
      while (true) {
        const b = bytes[offset++]!;
        v |= (b & 0x7f) << s;
        if ((b & 0x80) === 0) break;
        s += 7;
      }
      if (fieldNo === 90) rpcId = v >>> 0;
      else if (fieldNo === 91) error = v | 0;
    } else if (wireType === 2) {
      let len = 0;
      let s = 0;
      while (true) {
        const b = bytes[offset++]!;
        len |= (b & 0x7f) << s;
        if ((b & 0x80) === 0) break;
        s += 7;
      }
      const slice = bytes.subarray(offset, offset + len);
      offset += len;
      if (fieldNo === 1) text = decodeAscii(slice);
      else if (fieldNo === 92) message = decodeAscii(slice);
    }
  }
  return { text, rpcId, error, message };
}

function encodeTextAndRpc(msg: { text: string; rpcId?: number; error?: number; message?: string }): Uint8Array {
  const out: number[] = [];
  if (msg.text.length > 0) {
    const utf8 = encodeAscii(msg.text);
    out.push(0x0a);
    encodeVarint(utf8.length, out);
    for (const b of utf8) out.push(b);
  }
  if (msg.rpcId !== undefined && msg.rpcId !== 0) {
    out.push(0xd0, 0x05);
    encodeVarint(msg.rpcId, out);
  }
  if (msg.error !== undefined && msg.error !== 0) {
    out.push(0xd8, 0x05);
    encodeVarint(msg.error, out);
  }
  if (msg.message) {
    const utf8 = encodeAscii(msg.message);
    out.push(0xe2, 0x05);
    encodeVarint(utf8.length, out);
    for (const b of utf8) out.push(b);
  }
  return new Uint8Array(out);
}

export const WireCodecEchoRpc: RpcDescriptor<EchoRequest, EchoResponse> = Object.freeze({
  name: "WireCodecEchoRpc",
  requestCode: ${ECHO_REQ_MSGCODE},
  responseCode: ${ECHO_RESP_MSGCODE},
  requestCodec: Object.freeze({
    encode: (msg: EchoRequest) => encodeTextAndRpc(msg),
    decode: (bytes: Uint8Array): EchoRequest => {
      const parsed = decodeTextAndRpc(bytes);
      return { text: parsed.text, rpcId: parsed.rpcId };
    },
  }),
  responseCodec: Object.freeze({
    encode: (msg: EchoResponse) => encodeTextAndRpc(msg),
    decode: (bytes: Uint8Array): EchoResponse => {
      const parsed = decodeTextAndRpc(bytes);
      return {
        text: parsed.text,
        ...(parsed.rpcId !== undefined ? { rpcId: parsed.rpcId } : {}),
        ...(parsed.error !== undefined ? { error: parsed.error } : {}),
        ...(parsed.message !== undefined ? { message: parsed.message } : {}),
      };
    },
  }),
});

@entryScene("WireCodecGate")
export class WireCodecGateScene extends EntryScene {
  constructor(config: RuntimeEntrySceneConfig) {
    super(config, [WireCodecEchoRpc], []);
  }

  pushTextToClient(connectionId: number, text: string): void {
    const body = encodeTextAndRpc({ text });
    const frame = new Uint8Array(2 + body.length);
    frame[0] = (${SERVER_PUSH_MSGCODE} >>> 8) & 0xff;
    frame[1] = ${SERVER_PUSH_MSGCODE} & 0xff;
    frame.set(body, 2);
    this.sendClientFrameMany([connectionId], frame, "reliable");
  }
}

defineGameModule({
  id: "org.example.wirecodec",
  version: "0.1.0",
  modelExports: { WireCodecGateScene, WireCodecEchoRpc },
});
`,
          "utf8",
        );

        await writeFile(
          path.join(moduleRoot, "src/hotfix/index.ts"),
          `import { rpcHandler, type ProtocolContext, type SceneRpcHandler } from "#tiangz/model";
import {
  WireCodecEchoRpc,
  WireCodecGateScene,
  type EchoRequest,
  type EchoResponse,
} from "#tiangz/module";

@rpcHandler(WireCodecGateScene, WireCodecEchoRpc)
export class WireCodecEchoHandler implements SceneRpcHandler<WireCodecGateScene, EchoRequest, EchoResponse> {
  handle(scene: WireCodecGateScene, request: EchoRequest, context: ProtocolContext): EchoResponse {
    if (context.connectionId !== undefined) {
      scene.pushTextToClient(context.connectionId, \`push:\${request.text}\`);
    }
    return {
      rpcId: request.rpcId,
      error: 0,
      message: "",
      text: \`echo:\${request.text}\`,
    };
  }
}
`,
          "utf8",
        );

        runTool([
          "tools/build_runtime_bundles.mjs",
          "--host-profile",
          "modules",
          "--modules-dir",
          modulesDir,
          "--out-dir",
          distDir,
        ]);
        runTool([
          "tools/build_game_config_data.mjs",
          "--out-dir",
          distDir,
          "--modules-dir",
          modulesDir,
          "--initial",
        ]);

        const healthPort = await allocateFreePort();
        let gatePort = await allocateFreePort();
        while (gatePort === healthPort) gatePort = await allocateFreePort();

        const processName = "wire-codec-client-roundtrip";
        const configPath = path.join(fixture, "configs/gate.json");
        await mkdir(path.dirname(configPath), { recursive: true });
        await writeFile(
          configPath,
          JSON.stringify({
            process: {
              name: processName,
              environment: "development",
              identity: { originServerId: 95, workerId: 0 },
              observability: { health: { ip: "127.0.0.1", port: healthPort } },
            },
            scenes: [
              {
                name: "gate-custom",
                sceneType: "WireCodecGate",
                ip: "127.0.0.1",
                port: gatePort,
                protocol: "tcp",
                audience: "outer",
                externalWireCodec: {
                  codecId: "custom-tcp-frame-v1",
                  version: 1,
                  maxWireFrameBytes: 4096,
                  maxDecodedBytes: 4096,
                },
              },
            ],
          }),
          "utf8",
        );

        let hostLogs = "";
        child = spawn(hostBinary, [`--runtime-root=${fixture}`, configPath], {
          cwd: ROOT,
          windowsHide: true,
          env: { ...process.env, TIANGZ_WATCHER_CONTROL: "stdin", RUST_LOG: "warn" },
          stdio: ["pipe", "pipe", "pipe"],
        });
        child.stdout?.on("data", (d: Buffer) => {
          hostLogs += d.toString("utf8");
        });
        child.stderr?.on("data", (d: Buffer) => {
          hostLogs += d.toString("utf8");
        });
        const exited = new Promise<number | null>((resolve) => {
          child!.once("close", (code) => resolve(code));
        });

        let ready = false;
        for (let i = 0; i < 150; i += 1) {
          if (child.exitCode !== null) break;
          try {
            const res = await fetch(`http://127.0.0.1:${healthPort}/ready`, {
              signal: AbortSignal.timeout(500),
            });
            if (res.ok) {
              ready = true;
              break;
            }
          } catch {}
          await new Promise((r) => setTimeout(r, 80));
        }
        expect(ready, hostLogs).toBe(true);

        // 真实兼容 TCP 客户端直连 Gate（custom-tcp-frame-v1），分片发送含 64 位外部 rpcId 的 RPC 请求。
        // Real compatible TCP client connects directly to Gate using custom-tcp-frame-v1 and sends a fragmented RPC with a 64-bit external rpcId.
        const client = await CustomTcpV1Client.connect(gatePort);
        const extRpcId = 0x1000_0000_0042n;
        const reqWire = encodeCustomTcpFrameV1(
          ECHO_REQ_MSGCODE,
          extRpcId,
          encodeProtobufStringField1("hello-custom-wire"),
        );
        await client.writeChunk(reqWire.subarray(0, 7));
        await new Promise((r) => setTimeout(r, 20));
        await client.writeChunk(reqWire.subarray(7));

        const received = await Promise.all([
          client.nextFrame().catch((err) => {
            throw new Error(`${String(err)}\n--- hostLogs ---\n${hostLogs}`);
          }),
          client.nextFrame().catch((err) => {
            throw new Error(`${String(err)}\n--- hostLogs ---\n${hostLogs}`);
          }),
        ]);
        const rpcResp = received.find((f) => f.msgcode === ECHO_RESP_MSGCODE);
        const pushFrame = received.find((f) => f.msgcode === SERVER_PUSH_MSGCODE);
        const receivedSummary = JSON.stringify(
          received.map((f) => ({
            msgcode: f.msgcode,
            extRpcId: f.extRpcId?.toString() ?? null,
            bodyLen: f.body.length,
          })),
        );
        expect(rpcResp, `missing RPC response; got ${receivedSummary}`).toBeDefined();
        expect(pushFrame, `missing server push; got ${receivedSummary}`).toBeDefined();
        expect(rpcResp!.extRpcId).toBe(extRpcId);
        expect(decodeProtobufStringField1(rpcResp!.body)).toBe("echo:hello-custom-wire");
        expect(pushFrame!.extRpcId).toBeUndefined();
        expect(decodeProtobufStringField1(pushFrame!.body)).toBe("push:hello-custom-wire");

        // 正常断开连接并核对宿主 Prometheus 指标中活跃连接与读写缓冲预算严格归零（含 5 秒周期快照采样等待）。
        // Disconnect cleanly and verify active connections plus ingress/outbound buffer budgets return to 0 after the 5s observability snapshot publish.
        await client.closeCleanly();
        let metricsBody = "";
        let budgetsReturnedToZero = false;
        for (let i = 0; i < 90; i += 1) {
          const res = await fetch(`http://127.0.0.1:${healthPort}/metrics`, {
            signal: AbortSignal.timeout(1_000),
          });
          metricsBody = await res.text();
          if (
            metricsBody.includes(`tiangz_process_disconnects_total{process="${processName}"} 1`) &&
            metricsBody.includes(
              `tiangz_transport_admission_in_use{process="${processName}",kind="connection"} 0`,
            ) &&
            metricsBody.includes(
              `tiangz_transport_buffer_bytes{process="${processName}",kind="outbound"} 0`,
            ) &&
            metricsBody.includes(
              `tiangz_transport_buffer_bytes{process="${processName}",kind="ingress"} 0`,
            )
          ) {
            budgetsReturnedToZero = true;
            break;
          }
          await new Promise((r) => setTimeout(r, 100));
        }
        expect(budgetsReturnedToZero, metricsBody).toBe(true);

        child.stdin?.end("shutdown\n");
        const exitCode = await Promise.race([
          exited,
          new Promise<number | null>((resolve) => setTimeout(() => resolve(-999), 15_000)),
        ]);
        expect(exitCode, hostLogs).toBe(0);
      } finally {
        if (child && child.exitCode === null && child.signalCode === null) {
          child.kill();
          await new Promise<void>((resolve) => child!.once("close", () => resolve()));
        }
        await rm(fixture, { recursive: true, force: true });
      }
    },
    30_000,
  );
});
