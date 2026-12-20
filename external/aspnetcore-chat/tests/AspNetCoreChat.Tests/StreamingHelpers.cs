using System.Net;
using System.Net.WebSockets;
using System.Text;
using System.Threading.Channels;
using Microsoft.AspNetCore.Http.Connections;
using Microsoft.AspNetCore.SignalR.Client;

namespace AspNetCoreChat.Tests;

/// <summary>把 SignalR/IAsyncEnumerable 流泵到无界测试 Channel，便于等待与断言。</summary>
internal sealed class TestStream<T> : IAsyncDisposable
{
    private readonly CancellationTokenSource _cts_ = new();
    private readonly Channel<T> _channel_ = Channel.CreateUnbounded<T>();
    private readonly Task _pump_;
    private int _disposed_;

    public TestStream(IAsyncEnumerable<T> source)
    {
        _pump_ = Task.Run(async () =>
        {
            try
            {
                await foreach (var item in source.WithCancellation(_cts_.Token))
                {
                    _channel_.Writer.TryWrite(item);
                }
                _channel_.Writer.TryComplete();
            }
            catch (OperationCanceledException) when (_cts_.IsCancellationRequested)
            {
                _channel_.Writer.TryComplete();
            }
            catch (Exception exception)
            {
                _channel_.Writer.TryComplete(exception);
            }
        });
    }

    public ChannelReader<T> Reader => _channel_.Reader;

    public Task Completion => _pump_;

    public void Cancel()
    {
        _cts_.Cancel();
    }

    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _disposed_, 1) != 0)
        {
            return;
        }
        _cts_.Cancel();
        try
        {
            await _pump_;
        }
        catch
        {
        }
        _cts_.Dispose();
    }
}

internal sealed record SseEvent(string Event, string? Data);

/// <summary>最小 SSE 读取器：解析 event/data 行，遇到空行产出一条事件。</summary>
internal sealed class SseClient : IAsyncDisposable
{
    private readonly HttpResponseMessage _response_;
    private readonly StreamReader _reader_;
    private int _disposed_;

    public SseClient(HttpResponseMessage response)
    {
        _response_ = response;
        _reader_ = new StreamReader(
            response.Content.ReadAsStream(),
            Encoding.UTF8);
    }

    public async Task<SseEvent> ReadEventAsync(int timeoutMs = 5000)
    {
        using var timeout = new CancellationTokenSource(timeoutMs);
        string? eventName = null;
        var data = new StringBuilder();
        while (true)
        {
            string? line;
            try
            {
                line = await _reader_.ReadLineAsync(timeout.Token);
            }
            catch (OperationCanceledException)
            {
                throw new TimeoutException("SSE event timeout");
            }
            if (line is null)
            {
                return new SseEvent("eof", null);
            }
            if (line.Length == 0)
            {
                if (eventName is not null || data.Length > 0)
                {
                    return new SseEvent(
                        eventName ?? "message",
                        data.Length == 0 ? null : data.ToString());
                }
                continue;
            }
            if (line.StartsWith("event:", StringComparison.Ordinal))
            {
                eventName = line["event:".Length..].Trim();
            }
            else if (line.StartsWith("data:", StringComparison.Ordinal))
            {
                if (data.Length > 0)
                {
                    data.Append('\n');
                }
                data.Append(line["data:".Length..].TrimStart());
            }
        }
    }

    public ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _disposed_, 1) != 0)
        {
            return ValueTask.CompletedTask;
        }
        _reader_.Dispose();
        _response_.Dispose();
        return ValueTask.CompletedTask;
    }
}

internal static class StreamingHelpers
{
    public static HubConnection CreateHubConnection(TestHost host, CookieContainer cookies)
    {
        return new HubConnectionBuilder()
            .WithUrl(new Uri(host.BaseUri, "hubs/chat").ToString(), options =>
            {
                options.Cookies = cookies;
                options.SkipNegotiation = true;
                options.Transports = HttpTransportType.WebSockets;
            })
            .Build();
    }

    public static async Task WaitUntilAsync(
        Func<bool> condition,
        int timeoutMs = 5000,
        string? because = null)
    {
        var deadline = DateTime.UtcNow.AddMilliseconds(timeoutMs);
        while (DateTime.UtcNow < deadline)
        {
            if (condition())
            {
                return;
            }
            await Task.Delay(20);
        }
        Assert.True(condition(), because ?? "condition was not met before timeout");
    }

    public static async Task<T> ReadOneAsync<T>(
        ChannelReader<T> reader,
        int timeoutMs = 5000)
    {
        using var timeout = new CancellationTokenSource(timeoutMs);
        Assert.True(
            await reader.WaitToReadAsync(timeout.Token),
            "stream did not produce an item before timeout");
        Assert.True(reader.TryRead(out var item));
        return item!;
    }

    public static async Task<bool> HasItemWithinAsync<T>(
        ChannelReader<T> reader,
        int timeoutMs = 300)
    {
        using var timeout = new CancellationTokenSource(timeoutMs);
        try
        {
            return await reader.WaitToReadAsync(timeout.Token);
        }
        catch (OperationCanceledException)
        {
            return false;
        }
    }

    public static async Task<bool> HasNoSseEventWithinAsync(
        SseClient sse,
        int timeoutMs = 300)
    {
        try
        {
            _ = await sse.ReadEventAsync(timeoutMs);
            return false;
        }
        catch (TimeoutException)
        {
            return true;
        }
    }

    public static async Task<SseClient> OpenSseAsync(
        HttpClient client,
        long roomId,
        int timeoutMs = 5000)
    {
        var request = new HttpRequestMessage(HttpMethod.Get, $"rooms/{roomId}/events");
        request.Headers.Accept.ParseAdd("text/event-stream");
        var response = await client.SendAsync(
            request,
            HttpCompletionOption.ResponseHeadersRead);
        Assert.Equal(HttpStatusCode.OK, response.StatusCode);
        Assert.Equal(
            "text/event-stream",
            response.Content.Headers.ContentType?.MediaType);
        var sse = new SseClient(response);
        var ready = await sse.ReadEventAsync(timeoutMs);
        Assert.Equal("ready", ready.Event);
        return sse;
    }

    public static async Task<WebSocket> ConnectWebSocketAsync(
        TestHost host,
        CookieContainer cookies,
        long roomId)
    {
        var socket = new ClientWebSocket();
        socket.Options.Cookies = cookies;
        var wsUri = new Uri($"ws://{host.BaseUri.Authority}/ws/rooms/{roomId}/messages");
        await socket.ConnectAsync(wsUri, CancellationToken.None);
        return socket;
    }

    public static Task SendWebSocketJsonAsync(
        WebSocket socket,
        string json,
        CancellationToken cancellationToken = default)
    {
        return socket.SendAsync(
            Encoding.UTF8.GetBytes(json),
            WebSocketMessageType.Text,
            endOfMessage: true,
            cancellationToken);
    }

    public static async Task<(WebSocketCloseStatus? Status, string? Description)> ReceiveCloseAsync(
        WebSocket socket,
        int timeoutMs = 5000)
    {
        var buffer = new byte[4096];
        using var timeout = new CancellationTokenSource(timeoutMs);
        while (true)
        {
            var result = await socket.ReceiveAsync(
                new ArraySegment<byte>(buffer),
                timeout.Token);
            if (result.MessageType == WebSocketMessageType.Close)
            {
                return (result.CloseStatus, result.CloseStatusDescription);
            }
        }
    }
}
