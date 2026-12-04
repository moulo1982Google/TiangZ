#nullable enable
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Net.WebSockets;
using System.Threading;
using System.Threading.Tasks;

namespace TiangZ.Client
{

/// <summary>
/// Unity-safe WebSocket RPC socket. Network callbacks only enqueue frames;
/// business handlers run when Unity calls Update from its main thread. A remote close is also
/// handled by Update, after every frame received before it has been dispatched.
/// Unity 安全的 WebSocket RPC Socket。网络线程只入队，业务 Handler 由 Unity 主线程 Update 分发。
/// 远端关闭同样由 Update 处理，先分发关闭前已收到的全部帧。
/// </summary>
public sealed class RpcSocket : IDisposable
{
    private sealed class PendingCall
    {
        public ushort ResponseCode;
        public Action<byte[]>? Resolve;
        public Action<Exception>? Reject;
        public Action<CancellationToken>? Cancel;
    }

    private readonly ClientEndpoint endpoint;
    private readonly int maxQueuedMessages;
    private readonly int defaultTimeoutMs;
    private readonly ConcurrentQueue<byte[]> inbound = new();
    private readonly Dictionary<uint, PendingCall> pending = new();
    private readonly object pendingLock = new object();
    private readonly Dictionary<ushort, List<Action<byte[]>>> handlers = new();
    private readonly SemaphoreSlim sendLock = new(1, 1);
    private readonly CancellationTokenSource lifetime = new();
    private ClientWebSocket? socket;
    private Task? receiveTask;
    private uint nextRpcId = 1;
    private int queuedMessages;
    private int closed;
    private bool overflowed;
    private Exception? remoteCloseReason;

    public RpcSocket(ClientEndpoint endpoint, int maxQueuedMessages = 4096, int defaultTimeoutMs = 5000)
    {
        if (maxQueuedMessages <= 0) throw new ArgumentOutOfRangeException(nameof(maxQueuedMessages));
        if (defaultTimeoutMs <= 0) throw new ArgumentOutOfRangeException(nameof(defaultTimeoutMs));
        this.endpoint = endpoint;
        this.maxQueuedMessages = maxQueuedMessages;
        this.defaultTimeoutMs = defaultTimeoutMs;
    }

    public ClientConnectionState State { get; private set; } = ClientConnectionState.Idle;
    public int QueuedMessages => Math.Max(0, Volatile.Read(ref queuedMessages));
    public event Action<Exception?>? Closed;
    public event Action<Exception>? HandlerError;

    public async Task ConnectAsync(CancellationToken cancellationToken = default)
    {
        if (State == ClientConnectionState.Connected) return;
        if (State == ClientConnectionState.Closed || Volatile.Read(ref closed) != 0) throw new ClientRpcException("RPC socket is closed");
        State = ClientConnectionState.Connecting;
        var created = new ClientWebSocket();
        Volatile.Write(ref socket, created);
        if (Volatile.Read(ref closed) != 0)
        {
            State = ClientConnectionState.Closed;
            DisposeSocketIfOwned(created);
            throw new ClientRpcException("RPC socket is closed");
        }
        try
        {
            await created.ConnectAsync(endpoint.ToUri(), cancellationToken).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
        {
            State = ClientConnectionState.Closed;
            DisposeSocketIfOwned(created);
            throw;
        }
        catch (Exception error)
        {
            State = ClientConnectionState.Closed;
            DisposeSocketIfOwned(created);
            if (Volatile.Read(ref closed) != 0) throw new ClientRpcException("RPC socket is closed", error);
            throw new ClientRpcException($"无法连接 {endpoint.ToUri()}: {error.Message}", error);
        }
        var closedDuringConnect = false;
        lock (pendingLock)
        {
            if (Volatile.Read(ref closed) != 0)
            {
                State = ClientConnectionState.Closed;
                closedDuringConnect = true;
            }
            else
            {
                State = ClientConnectionState.Connected;
            }
        }
        if (closedDuringConnect)
        {
            DisposeSocketIfOwned(created);
            throw new ClientRpcException("RPC socket is closed");
        }
        receiveTask = ReceiveLoopAsync(created, lifetime.Token);
    }

    public async Task<TResponse> CallAsync<TRequest, TResponse>(
        RpcDescriptor<TRequest, TResponse> descriptor,
        TRequest request,
        CancellationToken cancellationToken = default)
        where TRequest : IRpcRequest
        where TResponse : IRpcResponse
    {
        EnsureConnected();
        cancellationToken.ThrowIfCancellationRequested();
        var completion = new TaskCompletionSource<TResponse>(TaskCreationOptions.RunContinuationsAsynchronously);
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        timeout.CancelAfter(defaultTimeoutMs);
        var rpcId = 0u;
        var pendingCall = new PendingCall
        {
            ResponseCode = descriptor.ResponseCode,
            Resolve = payload =>
            {
                try
                {
                    var response = descriptor.DecodeResponse(payload);
                    if (descriptor.GetRpcId(response) != rpcId) throw new ClientRpcException($"{descriptor.Name} rpcId 不匹配");
                    if (descriptor.GetError(response) != 0) throw new ClientRpcException(descriptor.GetMessage(response) ?? descriptor.Name);
                    completion.TrySetResult(response);
                }
                catch (Exception error)
                {
                    completion.TrySetException(error);
                }
            },
            Reject = error => completion.TrySetException(error),
            Cancel = token => completion.TrySetCanceled(token),
        };
        lock (pendingLock)
        {
            if (Volatile.Read(ref closed) != 0 || State != ClientConnectionState.Connected)
            {
                throw new ClientRpcException("RPC socket is closed");
            }
            rpcId = AllocateRpcIdLocked();
            pending[rpcId] = pendingCall;
        }
        CancellationTokenRegistration registration = default;
        try
        {
            try
            {
                descriptor.SetRpcId(request, rpcId);
                var frame = Frame.Pack(descriptor.RequestCode, descriptor.EncodeRequest(request));
                registration = timeout.Token.Register(() =>
                {
                    if (cancellationToken.IsCancellationRequested) CancelPending(rpcId, cancellationToken);
                    else FailPending(rpcId, new TimeoutException($"{descriptor.Name} 超时"));
                });
                if (!timeout.IsCancellationRequested && IsPendingActive(rpcId, completion))
                {
                    await SendFrameAsync(frame, timeout.Token, () => !timeout.IsCancellationRequested && IsPendingActive(rpcId, completion)).ConfigureAwait(false);
                }
            }
            catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
            {
                if (TakePending(rpcId, out var removed))
                {
                    removed.Cancel?.Invoke(cancellationToken);
                }
            }
            catch (OperationCanceledException) when (timeout.IsCancellationRequested)
            {
                if (TakePending(rpcId, out var removed))
                {
                    removed.Reject?.Invoke(new TimeoutException($"{descriptor.Name} 超时"));
                }
            }
            catch (Exception error)
            {
                if (TakePending(rpcId, out var removed))
                {
                    removed.Reject?.Invoke(error);
                }
            }
            return await completion.Task.ConfigureAwait(false);
        }
        finally
        {
            registration.Dispose();
        }
    }

    public async Task SendAsync<TMessage>(MessageDescriptor<TMessage> descriptor, TMessage message, CancellationToken cancellationToken = default)
    {
        EnsureConnected();
        await SendFrameAsync(Frame.Pack(descriptor.MessageCode, descriptor.Encode(message)), cancellationToken).ConfigureAwait(false);
    }

    public Action On<TMessage>(MessageDescriptor<TMessage> descriptor, Action<TMessage> handler)
    {
        if (!handlers.TryGetValue(descriptor.MessageCode, out var list))
        {
            list = new List<Action<byte[]>>();
            handlers.Add(descriptor.MessageCode, list);
        }
        Action<byte[]> wrapped = payload => handler(descriptor.Decode(payload));
        list.Add(wrapped);
        return () =>
        {
            if (handlers.TryGetValue(descriptor.MessageCode, out var current))
            {
                current.Remove(wrapped);
                if (current.Count == 0) handlers.Remove(descriptor.MessageCode);
            }
        };
    }

    public Task<TMessage> WaitForMessageAsync<TMessage>(MessageDescriptor<TMessage> descriptor, CancellationToken cancellationToken = default)
    {
        var completion = new TaskCompletionSource<TMessage>(TaskCreationOptions.RunContinuationsAsynchronously);
        Action? unsubscribe = null;
        unsubscribe = On(descriptor, message =>
        {
            unsubscribe?.Invoke();
            completion.TrySetResult(message);
        });
        cancellationToken.Register(() =>
        {
            unsubscribe?.Invoke();
            completion.TrySetCanceled(cancellationToken);
        });
        return completion.Task;
    }

    public int Update(int maxMessages = 256)
    {
        if (maxMessages <= 0) throw new ArgumentOutOfRangeException(nameof(maxMessages));
        if (overflowed)
        {
            overflowed = false;
            Close(new ClientRpcException("客户端入站队列已满"));
            return 0;
        }
        // 先读远端关闭再取帧：接收线程入队最后一帧之后才记下关闭，读到关闭说明此前的帧都已在队列里。
        // Read the remote close before dequeuing: the receive loop records it after its last frame.
        var remoteClose = Volatile.Read(ref remoteCloseReason);
        var handled = 0;
        while (handled < maxMessages && inbound.TryDequeue(out var frame))
        {
            Interlocked.Decrement(ref queuedMessages);
            handled++;
            HandleFrame(frame);
        }
        // 关闭前收到的回复和单向消息都已分发，才拒绝剩余 RPC 并触发 Closed。
        // Replies and one-way messages received before the close are dispatched before remaining calls fail.
        if (remoteClose != null && inbound.IsEmpty) Close(remoteClose);
        return handled;
    }

    public void Close(Exception? reason = null)
    {
        if (Interlocked.Exchange(ref closed, 1) != 0) return;
        State = ClientConnectionState.Closed;
        lifetime.Cancel();
        var current = Interlocked.Exchange(ref socket, null);
        if (current != null)
        {
            try
            {
                current.Abort();
            }
            catch (ObjectDisposedException)
            {
            }
            current.Dispose();
        }
        PendingCall[] calls;
        lock (pendingLock)
        {
            State = ClientConnectionState.Closed;
            calls = new PendingCall[pending.Count];
            pending.Values.CopyTo(calls, 0);
            pending.Clear();
        }
        foreach (var item in calls)
        {
            item.Reject?.Invoke(reason ?? new ClientRpcException("RPC socket closed"));
        }
        while (inbound.TryDequeue(out _)) Interlocked.Decrement(ref queuedMessages);
        Closed?.Invoke(reason);
    }

    public void Dispose() => Close();

    private async Task SendFrameAsync(byte[] frame, CancellationToken cancellationToken, Func<bool>? shouldSend = null)
    {
        var current = Volatile.Read(ref socket) ?? throw new ClientRpcException("RPC socket is not connected");
        await sendLock.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            if (shouldSend != null && !shouldSend()) return;
            await current.SendAsync(new ArraySegment<byte>(frame), WebSocketMessageType.Binary, true, cancellationToken).ConfigureAwait(false);
        }
        finally
        {
            sendLock.Release();
        }
    }

    private async Task ReceiveLoopAsync(ClientWebSocket current, CancellationToken cancellationToken)
    {
        var buffer = new byte[16 * 1024];
        try
        {
            while (!cancellationToken.IsCancellationRequested && current.State == WebSocketState.Open)
            {
                using var message = new MemoryStream();
                WebSocketReceiveResult result;
                do
                {
                    result = await current.ReceiveAsync(new ArraySegment<byte>(buffer), cancellationToken).ConfigureAwait(false);
                    if (result.MessageType == WebSocketMessageType.Close)
                    {
                        SignalRemoteClose(new ClientRpcException("服务器关闭了 WebSocket"));
                        return;
                    }
                    message.Write(buffer, 0, result.Count);
                } while (!result.EndOfMessage);
                if (message.Length > int.MaxValue) throw new ClientRpcException("WebSocket 消息过大");
                if (Interlocked.Increment(ref queuedMessages) > maxQueuedMessages)
                {
                    overflowed = true;
                    Interlocked.Decrement(ref queuedMessages);
                    return;
                }
                inbound.Enqueue(message.ToArray());
            }
            if (!cancellationToken.IsCancellationRequested) SignalRemoteClose(new ClientRpcException("WebSocket 连接已关闭"));
        }
        catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested) { }
        catch (Exception error)
        {
            SignalRemoteClose(error);
        }
    }

    /// <summary>
    /// 只记下远端关闭，由主线程 Update 在分发完此前的帧后执行 Close。只保留第一个原因。
    /// Records a remote close only; Update closes on the main thread after earlier frames. The first reason wins.
    /// </summary>
    private void SignalRemoteClose(Exception reason) => Interlocked.CompareExchange(ref remoteCloseReason, reason, null);

    private void HandleFrame(byte[] frame)
    {
        ushort messageCode;
        byte[] payload;
        try
        {
            messageCode = Frame.ReadMessageCode(frame);
            payload = Frame.Payload(frame);
        }
        catch (Exception error)
        {
            HandlerError?.Invoke(error);
            return;
        }

        uint? rpcId;
        try
        {
            rpcId = ExtractRpcId(payload);
        }
        catch (Exception error)
        {
            var corruptError = new ClientRpcException($"消息 {messageCode} 的 Protobuf 负载损坏: {error.Message}", error);
            HandlerError?.Invoke(corruptError);
            return;
        }

        if (rpcId.HasValue && TakePending(rpcId.Value, out var call))
        {
            if (call.ResponseCode != messageCode) call.Reject?.Invoke(new ClientRpcException("RPC响应消息码不匹配"));
            else call.Resolve?.Invoke(payload);
            return;
        }
        if (!handlers.TryGetValue(messageCode, out var list)) return;
        foreach (var handler in list.ToArray())
        {
            try
            {
                handler(payload);
            }
            catch (Exception error)
            {
                HandlerError?.Invoke(error);
            }
        }
    }

    private static uint? ExtractRpcId(byte[] payload)
    {
        var reader = new BinaryReader(payload);
        while (!reader.EndOfMessage)
        {
            var tag = reader.ReadTag();
            if (tag.FieldNumber == 90)
            {
                if (tag.WireType != 0) throw new InvalidOperationException($"invalid rpcId wire type: {tag.WireType}");
                return reader.ReadUInt32();
            }
            reader.Skip(tag.WireType);
        }
        return null;
    }

    private void CancelPending(uint rpcId, CancellationToken cancellationToken)
    {
        if (TakePending(rpcId, out var call)) call.Cancel?.Invoke(cancellationToken);
    }

    private void FailPending(uint rpcId, Exception error)
    {
        if (TakePending(rpcId, out var call)) call.Reject?.Invoke(error);
    }

    private bool IsPendingActive<TResponse>(uint rpcId, TaskCompletionSource<TResponse> completion)
    {
        if (completion.Task.IsCompleted || Volatile.Read(ref closed) != 0) return false;
        lock (pendingLock)
        {
            return pending.ContainsKey(rpcId);
        }
    }

    private void DisposeSocketIfOwned(ClientWebSocket candidate)
    {
        if (ReferenceEquals(Interlocked.CompareExchange(ref socket, null, candidate), candidate))
        {
            candidate.Dispose();
        }
    }

    private bool TakePending(uint rpcId, out PendingCall call)
    {
        lock (pendingLock)
        {
            if (pending.TryGetValue(rpcId, out call!))
            {
                pending.Remove(rpcId);
                return true;
            }
        }
        call = null!;
        return false;
    }

    private uint AllocateRpcIdLocked()
    {
        for (var attempt = 0UL; attempt < uint.MaxValue; attempt++)
        {
            var value = nextRpcId++;
            if (nextRpcId == 0) nextRpcId = 1;
            if (!pending.ContainsKey(value)) return value;
        }
        throw new ClientRpcException("没有可用的 RPC id");
    }

    private void EnsureConnected()
    {
        if (Volatile.Read(ref closed) != 0 || State != ClientConnectionState.Connected || Volatile.Read(ref socket) == null)
        {
            throw new ClientRpcException("RPC socket 尚未连接");
        }
    }
}
}
