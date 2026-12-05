#nullable enable
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Reflection;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using TiangZ.Client;

namespace TiangZ.Client.RegressionTests
{
internal sealed class EchoReq : IRpcRequest
{
    public uint RpcId { get; set; }
    public string Text { get; set; } = string.Empty;
}

internal sealed class EchoResp : IRpcResponse
{
    public uint RpcId { get; set; }
    public uint Error { get; set; }
    public string? Message { get; set; }
    public string Text { get; set; } = string.Empty;
}

internal sealed class PushNotice
{
    public string Text { get; set; } = string.Empty;
}

/// <summary>
/// 零外部依赖的 RFC6455 本地回环测试服务端，支持握手门控与原始二进制帧注入。
/// Zero-dependency RFC6455 loopback WebSocket test server supporting handshake gating and raw binary frame injection.
/// </summary>
internal sealed class LoopbackWsServer : IAsyncDisposable
{
    private readonly TcpListener listener;
    private readonly CancellationTokenSource cts = new();
    private readonly Func<LoopbackWsSession, CancellationToken, Task> onSession;
    private readonly Task acceptLoop;
    private readonly ConcurrentQueue<Task> sessionTasks = new();
    private readonly ConcurrentQueue<Exception> unexpectedErrors = new();
    private readonly TaskCompletionSource firstUpgradeSignal = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private int upgradeCount;

    public LoopbackWsServer(Func<LoopbackWsSession, CancellationToken, Task> onSession, Task? handshakeHold = null)
    {
        this.onSession = onSession;
        HandshakeHold = handshakeHold;
        listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        Port = (ushort)((IPEndPoint)listener.LocalEndpoint).Port;
        acceptLoop = Task.Run(AcceptLoopAsync);
    }

    public ushort Port { get; }
    public Task? HandshakeHold { get; }
    public int UpgradeCount => Volatile.Read(ref upgradeCount);
    public Task FirstUpgradeReceived => firstUpgradeSignal.Task;

    private async Task AcceptLoopAsync()
    {
        while (!cts.IsCancellationRequested)
        {
            TcpClient client;
            try
            {
                client = await listener.AcceptTcpClientAsync(cts.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (cts.IsCancellationRequested)
            {
                break;
            }
            catch (SocketException) when (cts.IsCancellationRequested)
            {
                break;
            }
            catch (ObjectDisposedException) when (cts.IsCancellationRequested)
            {
                break;
            }
            catch (Exception error)
            {
                unexpectedErrors.Enqueue(error);
                break;
            }
            var sessionTask = Task.Run(async () =>
            {
                using (client)
                {
                    try
                    {
                        var stream = client.GetStream();
                        var key = await ReadUpgradeKeyAsync(stream, cts.Token).ConfigureAwait(false);
                        if (key == null) return;
                        Interlocked.Increment(ref upgradeCount);
                        firstUpgradeSignal.TrySetResult();
                        if (HandshakeHold != null)
                        {
                            await HandshakeHold.WaitAsync(cts.Token).ConfigureAwait(false);
                        }
                        var accept = ComputeAcceptKey(key);
                        var response = Encoding.ASCII.GetBytes(
                            "HTTP/1.1 101 Switching Protocols\r\n" +
                            "Upgrade: websocket\r\n" +
                            "Connection: Upgrade\r\n" +
                            $"Sec-WebSocket-Accept: {accept}\r\n\r\n");
                        await stream.WriteAsync(response, cts.Token).ConfigureAwait(false);
                        var session = new LoopbackWsSession(stream);
                        await onSession(session, cts.Token).ConfigureAwait(false);
                    }
                    catch (Exception error) when (
                        cts.IsCancellationRequested ||
                        error is OperationCanceledException or IOException or SocketException or ObjectDisposedException)
                    {
                    }
                    catch (Exception error)
                    {
                        unexpectedErrors.Enqueue(error);
                    }
                }
            });
            sessionTasks.Enqueue(sessionTask);
        }
    }

    private static async Task<string?> ReadUpgradeKeyAsync(NetworkStream stream, CancellationToken token)
    {
        var buffer = new List<byte>(512);
        var one = new byte[1];
        while (buffer.Count < 16_384)
        {
            var read = await stream.ReadAsync(one, token).ConfigureAwait(false);
            if (read == 0) return null;
            buffer.Add(one[0]);
            var count = buffer.Count;
            if (count >= 4 &&
                buffer[count - 4] == '\r' &&
                buffer[count - 3] == '\n' &&
                buffer[count - 2] == '\r' &&
                buffer[count - 1] == '\n')
            {
                break;
            }
        }
        var headers = Encoding.ASCII.GetString(buffer.ToArray());
        foreach (var line in headers.Split("\r\n", StringSplitOptions.RemoveEmptyEntries))
        {
            if (line.StartsWith("Sec-WebSocket-Key:", StringComparison.OrdinalIgnoreCase))
            {
                return line.Substring("Sec-WebSocket-Key:".Length).Trim();
            }
        }
        return null;
    }

    private static string ComputeAcceptKey(string key)
    {
        var raw = Encoding.ASCII.GetBytes(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        return Convert.ToBase64String(SHA1.HashData(raw));
    }

    public async ValueTask DisposeAsync()
    {
        cts.Cancel();
        listener.Stop();
        try
        {
            await acceptLoop.ConfigureAwait(false);
        }
        catch (Exception error) when (!cts.IsCancellationRequested)
        {
            unexpectedErrors.Enqueue(error);
        }
        catch
        {
        }
        await Task.WhenAll(sessionTasks.ToArray()).ConfigureAwait(false);
        cts.Dispose();
        if (!unexpectedErrors.IsEmpty)
        {
            throw new AggregateException("LoopbackWsServer observed unexpected session failures", unexpectedErrors);
        }
    }
}

internal sealed class LoopbackWsSession
{
    private readonly NetworkStream stream;
    private readonly SemaphoreSlim writeLock = new(1, 1);

    public LoopbackWsSession(NetworkStream stream)
    {
        this.stream = stream;
    }

    public async Task<byte[]?> ReadBinaryFrameAsync(CancellationToken token)
    {
        var header = new byte[2];
        if (!await ReadExactAsync(header, token).ConfigureAwait(false)) return null;
        var opcode = header[0] & 0x0f;
        if (opcode == 0x08) return null;
        var masked = (header[1] & 0x80) != 0;
        long length = header[1] & 0x7f;
        if (length == 126)
        {
            var ext = new byte[2];
            if (!await ReadExactAsync(ext, token).ConfigureAwait(false)) return null;
            length = (ext[0] << 8) | ext[1];
        }
        else if (length == 127)
        {
            var ext = new byte[8];
            if (!await ReadExactAsync(ext, token).ConfigureAwait(false)) return null;
            length = 0;
            for (var idx = 0; idx < 8; idx++) length = (length << 8) | ext[idx];
        }
        var maskKey = new byte[4];
        if (masked && !await ReadExactAsync(maskKey, token).ConfigureAwait(false)) return null;
        var payload = new byte[checked((int)length)];
        if (payload.Length > 0 && !await ReadExactAsync(payload, token).ConfigureAwait(false)) return null;
        if (masked)
        {
            for (var idx = 0; idx < payload.Length; idx++)
            {
                payload[idx] ^= maskKey[idx & 3];
            }
        }
        return payload;
    }

    public async Task SendBinaryFrameAsync(byte[] payload, CancellationToken token)
    {
        await writeLock.WaitAsync(token).ConfigureAwait(false);
        try
        {
            using var ms = new MemoryStream();
            ms.WriteByte(0x82); // FIN + Binary
            if (payload.Length < 126)
            {
                ms.WriteByte((byte)payload.Length);
            }
            else if (payload.Length <= ushort.MaxValue)
            {
                ms.WriteByte(126);
                ms.WriteByte((byte)(payload.Length >> 8));
                ms.WriteByte((byte)payload.Length);
            }
            else
            {
                ms.WriteByte(127);
                var len = (ulong)payload.Length;
                for (var shift = 56; shift >= 0; shift -= 8)
                {
                    ms.WriteByte((byte)(len >> shift));
                }
            }
            ms.Write(payload, 0, payload.Length);
            var wire = ms.ToArray();
            await stream.WriteAsync(wire, token).ConfigureAwait(false);
        }
        finally
        {
            writeLock.Release();
        }
    }

    private async Task<bool> ReadExactAsync(byte[] destination, CancellationToken token)
    {
        var offset = 0;
        while (offset < destination.Length)
        {
            var read = await stream.ReadAsync(destination.AsMemory(offset), token).ConfigureAwait(false);
            if (read == 0) return false;
            offset += read;
        }
        return true;
    }
}

internal static class Program
{
    private static readonly RpcDescriptor<EchoReq, EchoResp> EchoRpc = new(
        "Echo",
        101,
        102,
        EncodeRequest,
        DecodeResponse,
        (req, id) => req.RpcId = id,
        resp => resp.RpcId,
        resp => resp.Error,
        resp => resp.Message);

    private static readonly MessageDescriptor<PushNotice> OneWayReq = new(
        "OneWayReq",
        206,
        notice =>
        {
            var writer = new BinaryWriter();
            writer.WriteString(1, notice.Text);
            return writer.ToArray();
        },
        payload =>
        {
            var reader = new TiangZ.Client.BinaryReader(payload);
            var notice = new PushNotice();
            while (!reader.EndOfMessage)
            {
                var tag = reader.ReadTag();
                if (tag.FieldNumber == 1 && tag.WireType == 2) notice.Text = reader.ReadString();
                else reader.Skip(tag.WireType);
            }
            return notice;
        });

    private static readonly MessageDescriptor<PushNotice> NoticePush = new(
        "NoticePush",
        205,
        notice =>
        {
            var writer = new BinaryWriter();
            writer.WriteString(1, notice.Text);
            return writer.ToArray();
        },
        payload =>
        {
            var reader = new TiangZ.Client.BinaryReader(payload);
            var notice = new PushNotice();
            while (!reader.EndOfMessage)
            {
                var tag = reader.ReadTag();
                if (tag.FieldNumber == 1 && tag.WireType == 2) notice.Text = reader.ReadString();
                else reader.Skip(tag.WireType);
            }
            return notice;
        });

    private static byte[] EncodeRequest(EchoReq req)
    {
        var writer = new BinaryWriter();
        writer.WriteString(1, req.Text);
        writer.WriteUInt32(90, req.RpcId, true);
        return writer.ToArray();
    }

    private static EchoReq DecodeRequest(byte[] payload)
    {
        var reader = new TiangZ.Client.BinaryReader(payload);
        var req = new EchoReq();
        while (!reader.EndOfMessage)
        {
            var tag = reader.ReadTag();
            if (tag.FieldNumber == 1 && tag.WireType == 2) req.Text = reader.ReadString();
            else if (tag.FieldNumber == 90 && tag.WireType == 0) req.RpcId = reader.ReadUInt32();
            else reader.Skip(tag.WireType);
        }
        return req;
    }

    private static byte[] EncodeResponse(EchoResp resp)
    {
        var writer = new BinaryWriter();
        writer.WriteString(1, resp.Text);
        writer.WriteUInt32(90, resp.RpcId, true);
        writer.WriteUInt32(91, resp.Error);
        if (!string.IsNullOrEmpty(resp.Message)) writer.WriteString(92, resp.Message!);
        return writer.ToArray();
    }

    private static EchoResp DecodeResponse(byte[] payload)
    {
        var reader = new TiangZ.Client.BinaryReader(payload);
        var resp = new EchoResp();
        while (!reader.EndOfMessage)
        {
            var tag = reader.ReadTag();
            if (tag.FieldNumber == 1 && tag.WireType == 2) resp.Text = reader.ReadString();
            else if (tag.FieldNumber == 90 && tag.WireType == 0) resp.RpcId = reader.ReadUInt32();
            else if (tag.FieldNumber == 91 && tag.WireType == 0) resp.Error = reader.ReadUInt32();
            else if (tag.FieldNumber == 92 && tag.WireType == 2) resp.Message = reader.ReadString();
            else reader.Skip(tag.WireType);
        }
        return resp;
    }

    private static void Require(bool condition, string message)
    {
        if (!condition)
        {
            Console.Error.WriteLine($"[FAIL] {message}");
            Environment.Exit(1);
        }
    }

    private static int GetPendingCount(RpcSocket socket)
    {
        var pendingField = typeof(RpcSocket).GetField("pending", BindingFlags.NonPublic | BindingFlags.Instance)!;
        var pendingLockField = typeof(RpcSocket).GetField("pendingLock", BindingFlags.NonPublic | BindingFlags.Instance)!;
        var dict = (System.Collections.IDictionary)pendingField.GetValue(socket)!;
        lock (pendingLockField.GetValue(socket)!)
        {
            return dict.Count;
        }
    }

    private static async Task<TResponse> PumpUntilCompleteAsync<TResponse>(RpcSocket socket, Task<TResponse> task, int timeoutMs = 3000)
    {
        var sw = Stopwatch.StartNew();
        while (!task.IsCompleted && sw.ElapsedMilliseconds < timeoutMs)
        {
            socket.Update();
            await Task.Delay(5).ConfigureAwait(false);
        }
        socket.Update();
        Require(task.IsCompleted, "task did not complete within pump deadline");
        return await task.ConfigureAwait(false);
    }

    private static async Task TestTP04SyncDelegateThrowRevokesPendingAsync()
    {
        await using var server = new LoopbackWsServer(async (session, token) =>
        {
            while (!token.IsCancellationRequested)
            {
                var frame = await session.ReadBinaryFrameAsync(token).ConfigureAwait(false);
                if (frame == null) break;
                var req = DecodeRequest(Frame.Payload(frame));
                var reply = Frame.Pack(102, EncodeResponse(new EchoResp { RpcId = req.RpcId, Text = req.Text + ":ok" }));
                await session.SendBinaryFrameAsync(reply, token).ConfigureAwait(false);
            }
        });

        using var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", server.Port));
        await socket.ConnectAsync().ConfigureAwait(false);

        var throwingSetRpcId = new RpcDescriptor<EchoReq, EchoResp>(
            "ThrowSetRpcId",
            101,
            102,
            EncodeRequest,
            DecodeResponse,
            (_, _) => throw new InvalidOperationException("SetRpcId exploded"),
            resp => resp.RpcId,
            resp => resp.Error,
            resp => resp.Message);

        InvalidOperationException? caught = null;
        try
        {
            await socket.CallAsync(throwingSetRpcId, new EchoReq { Text = "bad" }).ConfigureAwait(false);
        }
        catch (InvalidOperationException ex)
        {
            caught = ex;
        }
        Require(caught?.Message == "SetRpcId exploded", "T-P0-4 SetRpcId throw must surface directly");
        Require(GetPendingCount(socket) == 0, "T-P0-4 pending entry must be removed immediately when SetRpcId throws");

        var ok = await PumpUntilCompleteAsync(socket, socket.CallAsync(EchoRpc, new EchoReq { Text = "ping" })).ConfigureAwait(false);
        Require(ok.Text == "ping:ok", "T-P0-4 socket remains healthy after SetRpcId failure");
        Console.WriteLine("[PASS] T-P0-4: C# RpcSocket revokes pending immediately when SetRpcId or synchronous encode throws");
    }

    private static async Task TestTP18InnerExceptionCancellationAndSubscriberIsolationAsync()
    {
        // 1) Connect 失败保留 InnerException。
        int unusedPort;
        using (var probe = new TcpListener(IPAddress.Loopback, 0))
        {
            probe.Start();
            unusedPort = ((IPEndPoint)probe.LocalEndpoint).Port;
            probe.Stop();
        }
        using (var deadSocket = new RpcSocket(new ClientEndpoint("127.0.0.1", (ushort)unusedPort)))
        {
            ClientRpcException? connectErr = null;
            try
            {
                await deadSocket.ConnectAsync().ConfigureAwait(false);
            }
            catch (ClientRpcException ex)
            {
                connectErr = ex;
            }
            Require(connectErr?.InnerException != null, "T-P1-8 ConnectAsync failure must preserve InnerException");
        }

        // 2) 调用方取消返回 OperationCanceledException，期限超时返回 TimeoutException，Push 订阅者抛错互不阻断。
        LoopbackWsSession? activeSession = null;
        var sessionReady = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        await using var server = new LoopbackWsServer(async (session, token) =>
        {
            activeSession = session;
            sessionReady.TrySetResult();
            while (!token.IsCancellationRequested)
            {
                var frame = await session.ReadBinaryFrameAsync(token).ConfigureAwait(false);
                if (frame == null) break;
                // 不回包以观测取消与超时语义。
            }
        });

        using var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", server.Port), defaultTimeoutMs: 80);
        var handlerErrors = new List<Exception>();
        socket.HandlerError += err => handlerErrors.Add(err);
        var receivedNotices = new List<string>();
        socket.On(NoticePush, _ => throw new InvalidOperationException("first push subscriber threw"));
        socket.On(NoticePush, msg => receivedNotices.Add(msg.Text));

        await socket.ConnectAsync().ConfigureAwait(false);
        await sessionReady.Task.ConfigureAwait(false);

        using (var callerCts = new CancellationTokenSource(20))
        {
            var canceled = false;
            try
            {
                await socket.CallAsync(EchoRpc, new EchoReq { Text = "cancel-me" }, callerCts.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                canceled = true;
            }
            Require(canceled, "T-P1-8 caller CancellationToken must produce OperationCanceledException");
        }

        var timedOut = false;
        try
        {
            await socket.CallAsync(EchoRpc, new EchoReq { Text = "expire-me" }).ConfigureAwait(false);
        }
        catch (TimeoutException)
        {
            timedOut = true;
        }
        Require(timedOut, "T-P1-8 uncancelled deadline expiry must produce TimeoutException");

        await activeSession!.SendBinaryFrameAsync(Frame.Pack(205, NoticePush.Encode(new PushNotice { Text = "fanout-ok" })), CancellationToken.None).ConfigureAwait(false);
        var sw = Stopwatch.StartNew();
        while (receivedNotices.Count == 0 && sw.ElapsedMilliseconds < 1000)
        {
            socket.Update();
            await Task.Delay(5).ConfigureAwait(false);
        }
        Require(receivedNotices.Count == 1 && receivedNotices[0] == "fanout-ok", "T-P1-8 second Push subscriber still runs after first throws");
        Require(handlerErrors.Count == 1 && handlerErrors[0].Message == "first push subscriber threw", "T-P1-8 throwing subscriber routed to HandlerError");
        Console.WriteLine("[PASS] T-P1-8: C# RpcSocket preserves InnerException, separates cancel vs timeout, and isolates throwing subscribers");
    }

    private static async Task TestF01SendLockTimeoutSharedConnectionAndConcurrentCloseAsync()
    {
        var serverReceived = new ConcurrentQueue<EchoReq>();
        await using var server = new LoopbackWsServer(async (session, token) =>
        {
            while (!token.IsCancellationRequested)
            {
                var frame = await session.ReadBinaryFrameAsync(token).ConfigureAwait(false);
                if (frame == null) break;
                var msgCode = Frame.ReadMessageCode(frame);
                if (msgCode != 101) continue;
                var req = DecodeRequest(Frame.Payload(frame));
                serverReceived.Enqueue(req);
                var reply = Frame.Pack(102, EncodeResponse(new EchoResp { RpcId = req.RpcId, Text = req.Text + ":ack" }));
                await session.SendBinaryFrameAsync(reply, token).ConfigureAwait(false);
            }
        });

        // Part A: sendLock 等待超时的调用不发包，且释放锁后在同一条原连接上发 fence 确认无过期帧。
        using (var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", server.Port), defaultTimeoutMs: 120))
        {
            await socket.ConnectAsync().ConfigureAwait(false);

            var sendLockField = typeof(RpcSocket).GetField("sendLock", BindingFlags.NonPublic | BindingFlags.Instance)!;
            var sendLock = (SemaphoreSlim)sendLockField.GetValue(socket)!;
            await sendLock.WaitAsync().ConfigureAwait(false);
            var callSettled = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var releaseTask = Task.Run(async () =>
            {
                await callSettled.Task.ConfigureAwait(false);
                sendLock.Release();
            });

            var timedOut = false;
            try
            {
                await socket.CallAsync(EchoRpc, new EchoReq { Text = "stale-under-lock" }).ConfigureAwait(false);
            }
            catch (TimeoutException)
            {
                timedOut = true;
            }
            finally
            {
                callSettled.TrySetResult();
            }
            Require(timedOut, "F-01 PartA CallAsync waiting on sendLock must fail with TimeoutException");
            Require(GetPendingCount(socket) == 0, "F-01 PartA timed-out pending entry must be cleared");
            await releaseTask.ConfigureAwait(false);

            var fence = await PumpUntilCompleteAsync(socket, socket.CallAsync(EchoRpc, new EchoReq { Text = "fence" })).ConfigureAwait(false);
            Require(fence.Text == "fence:ack", "F-01 PartA fence succeeded on the SAME connection");
            foreach (var item in serverReceived)
            {
                Require(item.Text != "stale-under-lock", "F-01 PartA expired request must NEVER be transmitted to server");
            }
        }

        // Part B (GPT P1-1): RPC A 已持锁进入底层写入并挂起超过期限时，A 按期超时返回，但绝不 Abort 共享连接，B 在同一连接上正常收发！
        using (var sharedSocket = new RpcSocket(new ClientEndpoint("127.0.0.1", server.Port), defaultTimeoutMs: 120))
        {
            var sendField = typeof(RpcSocket).GetField("sendFrameTransport", BindingFlags.NonPublic | BindingFlags.Instance)!;
            var slowWriteStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var allowSlowWriteComplete = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            CancellationToken observedIoToken = default;
            var writeIndex = 0;

            sendField.SetValue(sharedSocket, new Func<System.Net.WebSockets.ClientWebSocket, byte[], CancellationToken, Task>(
                async (ws, frame, token) =>
                {
                    var currentIndex = Interlocked.Increment(ref writeIndex);
                    if (currentIndex == 1)
                    {
                        observedIoToken = token;
                        slowWriteStarted.TrySetResult();
                        await allowSlowWriteComplete.Task.ConfigureAwait(false);
                        Require(!token.IsCancellationRequested,
                            "P1-1 single-RPC timeout must NOT cancel the underlying WebSocket IO token");
                    }
                    await ws.SendAsync(new ArraySegment<byte>(frame), System.Net.WebSockets.WebSocketMessageType.Binary, true, token).ConfigureAwait(false);
                }));

            await sharedSocket.ConnectAsync().ConfigureAwait(false);
            var slowCallTask = sharedSocket.CallAsync(EchoRpc, new EchoReq { Text = "slow-io" });
            await slowWriteStarted.Task.ConfigureAwait(false);

            var slowTimedOut = false;
            try
            {
                await slowCallTask.ConfigureAwait(false);
            }
            catch (TimeoutException)
            {
                slowTimedOut = true;
            }
            Require(slowTimedOut, "P1-1 slow in-flight write RPC A must fail promptly with TimeoutException");
            Require(!observedIoToken.IsCancellationRequested, "P1-1 underlying WebSocket token stays alive after A times out");

            // 放行 A 的写入完成并释放 sendLock，在同一连接上发起 RPC B。
            allowSlowWriteComplete.TrySetResult();
            var callB = sharedSocket.CallAsync(EchoRpc, new EchoReq { Text = "shared-b" });
            var respB = await PumpUntilCompleteAsync(sharedSocket, callB).ConfigureAwait(false);
            Require(respB.Text == "shared-b:ack", "P1-1 RPC B must succeed on the same shared WebSocket connection");
            Require(sharedSocket.State == ClientConnectionState.Connected, "P1-1 shared socket remains Connected");
        }

        // Part C (Claude P2-5): 单向 SendAsync 在等待 sendLock 期间遇到并发 Close()，必须抛出 ClientRpcException 而非 ObjectDisposedException。
        using (var closingSocket = new RpcSocket(new ClientEndpoint("127.0.0.1", server.Port)))
        {
            await closingSocket.ConnectAsync().ConfigureAwait(false);
            var sendLockField = typeof(RpcSocket).GetField("sendLock", BindingFlags.NonPublic | BindingFlags.Instance)!;
            var sendLock = (SemaphoreSlim)sendLockField.GetValue(closingSocket)!;
            await sendLock.WaitAsync().ConfigureAwait(false);

            var waitingSend = closingSocket.SendAsync(OneWayReq, new PushNotice { Text = "one-way" });
            closingSocket.Close();
            sendLock.Release();

            Exception? sendErr = null;
            try
            {
                await waitingSend.ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                sendErr = ex;
            }
            Require(sendErr is ClientRpcException && sendErr is not ObjectDisposedException,
                $"P2-5 one-way SendAsync racing with Close() must throw ClientRpcException, got {sendErr?.GetType().Name ?? "none"}");
        }

        Console.WriteLine("[PASS] F-01: C# RpcSocket splits lock-wait vs connection IO tokens, isolates shared WebSocket writes, and guards SendAsync close");
    }

    private static async Task TestF05ConnectAndCloseRaceSafetyAsync()
    {
        // Case 1: 事件驱动等待服务端真实收到握手请求后调用 Close()，不得抛 NullReferenceException 或复活连接。
        var holdHandshake = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        await using (var gatedServer = new LoopbackWsServer((_, _) => Task.CompletedTask, holdHandshake.Task))
        {
            using var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", gatedServer.Port));
            var connectTask = socket.ConnectAsync();
            await gatedServer.FirstUpgradeReceived.WaitAsync(TimeSpan.FromSeconds(5)).ConfigureAwait(false);
            socket.Close();
            holdHandshake.TrySetResult();

            Exception? caught = null;
            try
            {
                await connectTask.ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                caught = ex;
            }
            Require(caught is ClientRpcException && caught is not NullReferenceException,
                $"F-05 Close during pending handshake must throw ClientRpcException, got {caught?.GetType().Name ?? "none"}");
            Require(socket.State == ClientConnectionState.Closed, "F-05 socket state must remain Closed");
        }

        // Case 2 (GPT P1-2 & Claude P2-6): 并发调用两次 ConnectAsync 只建一条连接；第一个等待者取消不中止第二个调用方共享的握手！
        var concurrentHold = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        await using (var singleflightServer = new LoopbackWsServer(async (session, token) =>
        {
            while (!token.IsCancellationRequested)
            {
                var frame = await session.ReadBinaryFrameAsync(token).ConfigureAwait(false);
                if (frame == null) break;
                var req = DecodeRequest(Frame.Payload(frame));
                var reply = Frame.Pack(102, EncodeResponse(new EchoResp { RpcId = req.RpcId, Text = req.Text + ":sf" }));
                await session.SendBinaryFrameAsync(reply, token).ConfigureAwait(false);
            }
        }, concurrentHold.Task))
        {
            using var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", singleflightServer.Port));
            using var firstCallerCts = new CancellationTokenSource();
            var c1 = socket.ConnectAsync(firstCallerCts.Token);
            var c2 = socket.ConnectAsync();
            var c3 = socket.ConnectAsync();

            await singleflightServer.FirstUpgradeReceived.WaitAsync(TimeSpan.FromSeconds(5)).ConfigureAwait(false);
            // 仅取消 c1 的等待令牌，c2 与 c3 仍继续等待同一个共享握手完成。
            firstCallerCts.Cancel();
            var c1Cancelled = false;
            try
            {
                await c1.ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                c1Cancelled = true;
            }
            Require(c1Cancelled, "P1-2 canceling first ConnectAsync caller cancels only that caller");

            concurrentHold.TrySetResult();
            await Task.WhenAll(c2, c3).ConfigureAwait(false);
            Require(singleflightServer.UpgradeCount == 1,
                $"P1-2 concurrent ConnectAsync must share exactly 1 underlying handshake, saw {singleflightServer.UpgradeCount}");
            Require(socket.State == ClientConnectionState.Connected, "P1-2 socket transitions cleanly to Connected");

            var ok = await PumpUntilCompleteAsync(socket, socket.CallAsync(EchoRpc, new EchoReq { Text = "hi" })).ConfigureAwait(false);
            Require(ok.Text == "hi:sf", "P1-2 singleflight connected socket handles RPC normally");
        }

        // Case 3: 高并发紧邻握手完成窗口竞态 Close() 12 轮。
        await using (var fastServer = new LoopbackWsServer(async (session, token) =>
        {
            while (!token.IsCancellationRequested && await session.ReadBinaryFrameAsync(token).ConfigureAwait(false) != null) { }
        }))
        {
            for (var round = 0; round < 12; round++)
            {
                using var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", fastServer.Port));
                var connectTask = socket.ConnectAsync();
                if (round % 2 == 0) await Task.Yield();
                socket.Close();
                try
                {
                    await connectTask.ConfigureAwait(false);
                }
                catch (Exception ex)
                {
                    Require(ex is not NullReferenceException and not ObjectDisposedException,
                        $"F-05 unexpected race exception: {ex}");
                }
                Require(socket.State == ClientConnectionState.Closed, "F-05 closed socket must never resurrect to Connected");
            }
        }
        Console.WriteLine("[PASS] F-05: C# RpcSocket ConnectAsync singleflight and Close race never leak or resurrect Closed state");
    }

    private static async Task TestF06CorruptedFrameDoesNotBlindKillInFlightSameOpcodeCallAsync()
    {
        await using var server = new LoopbackWsServer(async (session, token) =>
        {
            var firstFrame = await session.ReadBinaryFrameAsync(token).ConfigureAwait(false);
            if (firstFrame == null) return;
            var req = DecodeRequest(Frame.Payload(firstFrame));

            // 先注入一条同 ResponseCode (102) 但无合法 rpcId（截断 varint）的损坏帧。
            await session.SendBinaryFrameAsync(new byte[] { 0x00, 102, 0xd0, 0x05, 0x80 }, token).ConfigureAwait(false);
            await Task.Delay(25, token).ConfigureAwait(false);

            // 再发回携带真实 rpcId 的合法响应。
            var validReply = Frame.Pack(102, EncodeResponse(new EchoResp { RpcId = req.RpcId, Text = req.Text + ":survived" }));
            await session.SendBinaryFrameAsync(validReply, token).ConfigureAwait(false);
        });

        using var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", server.Port), defaultTimeoutMs: 2000);
        var handlerErrors = new List<Exception>();
        socket.HandlerError += err => handlerErrors.Add(err);
        await socket.ConnectAsync().ConfigureAwait(false);

        var inFlight = socket.CallAsync(EchoRpc, new EchoReq { Text = "precious-call" });
        var resp = await PumpUntilCompleteAsync(socket, inFlight).ConfigureAwait(false);
        Require(resp.Text == "precious-call:survived", "F-06 in-flight request must survive corrupted uncorrelatable frame and resolve on real reply");
        Require(handlerErrors.Count == 1 && handlerErrors[0] is ClientRpcException,
            "F-06 corrupted frame without extractable rpcId is reported once via HandlerError");
        Console.WriteLine("[PASS] F-06: C# RpcSocket rejects uncorrelatable corrupted frames via HandlerError without killing active same-opcode RPC");
    }

    private static async Task TestF13NoPendingCallCancellationFieldAndConcurrentSettlementAsync()
    {
        var pendingCallType = typeof(RpcSocket).GetNestedType("PendingCall", BindingFlags.NonPublic);
        Require(pendingCallType != null, "F-13 PendingCall nested type exists");
        Require(
            pendingCallType!.GetField("Cancellation", BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance) == null,
            "F-13 PendingCall must not carry lock-external Cancellation field");

        await using var server = new LoopbackWsServer(async (session, token) =>
        {
            while (!token.IsCancellationRequested)
            {
                var frame = await session.ReadBinaryFrameAsync(token).ConfigureAwait(false);
                if (frame == null) break;
                var req = DecodeRequest(Frame.Payload(frame));
                if (req.Text.StartsWith("fast-", StringComparison.Ordinal))
                {
                    var reply = Frame.Pack(102, EncodeResponse(new EchoResp { RpcId = req.RpcId, Text = req.Text }));
                    await session.SendBinaryFrameAsync(reply, token).ConfigureAwait(false);
                }
            }
        });

        using var socket = new RpcSocket(new ClientEndpoint("127.0.0.1", server.Port), defaultTimeoutMs: 1000);
        await socket.ConnectAsync().ConfigureAwait(false);

        using var pumpCts = new CancellationTokenSource();
        var pumpLoop = Task.Run(async () =>
        {
            while (!pumpCts.IsCancellationRequested)
            {
                socket.Update();
                await Task.Delay(4).ConfigureAwait(false);
            }
        });

        var tasks = new List<Task>(24);
        using var cancelSource = new CancellationTokenSource(60);
        for (var idx = 0; idx < 24; idx++)
        {
            if (idx % 3 == 0)
            {
                var expected = $"fast-{idx}";
                tasks.Add(Task.Run(async () =>
                {
                    var res = await socket.CallAsync(EchoRpc, new EchoReq { Text = expected }).ConfigureAwait(false);
                    Require(res.Text == expected, "F-13 fast call matched");
                }));
            }
            else if (idx % 3 == 1)
            {
                tasks.Add(Task.Run(async () =>
                {
                    try
                    {
                        await socket.CallAsync(EchoRpc, new EchoReq { Text = $"cancel-{idx}" }, cancelSource.Token).ConfigureAwait(false);
                        Require(false, "F-13 cancelled call must not succeed");
                    }
                    catch (OperationCanceledException)
                    {
                    }
                }));
            }
            else
            {
                tasks.Add(Task.Run(async () =>
                {
                    try
                    {
                        await socket.CallAsync(EchoRpc, new EchoReq { Text = $"timeout-{idx}" }).ConfigureAwait(false);
                        Require(false, "F-13 timed-out call must not succeed");
                    }
                    catch (TimeoutException)
                    {
                    }
                }));
            }
        }

        await Task.WhenAll(tasks).ConfigureAwait(false);
        pumpCts.Cancel();
        await pumpLoop.ConfigureAwait(false);
        Require(GetPendingCount(socket) == 0, "F-13 all concurrent calls cleaned up from pending dictionary");
        Console.WriteLine("[PASS] F-13: C# RpcSocket PendingCall omits lock-external Cancellation field and settles concurrent cancel/timeout/reply burst cleanly");
    }

    public static async Task<int> Main()
    {
        await TestTP04SyncDelegateThrowRevokesPendingAsync().ConfigureAwait(false);
        await TestTP18InnerExceptionCancellationAndSubscriberIsolationAsync().ConfigureAwait(false);
        await TestF01SendLockTimeoutSharedConnectionAndConcurrentCloseAsync().ConfigureAwait(false);
        await TestF05ConnectAndCloseRaceSafetyAsync().ConfigureAwait(false);
        await TestF06CorruptedFrameDoesNotBlindKillInFlightSameOpcodeCallAsync().ConfigureAwait(false);
        await TestF13NoPendingCallCancellationFieldAndConcurrentSettlementAsync().ConfigureAwait(false);
        return 0;
    }
}
}
