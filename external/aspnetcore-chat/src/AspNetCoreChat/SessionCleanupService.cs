using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>
/// 后台扫描过期会话并触发撤销；对应 ASP.NET Core 的 IHostedService 生命周期观察点。
/// 流自身的实时终止依赖 SessionRecord 的令牌/回调，而不是等下一次请求。
/// </summary>
public sealed class SessionCleanupService : BackgroundService
{
    private readonly SessionRegistry _sessions_;
    private readonly IOptions<ChatOptions> _options_;
    private readonly ILogger<SessionCleanupService> _logger_;

    public SessionCleanupService(
        SessionRegistry sessions,
        IOptions<ChatOptions> options,
        ILogger<SessionCleanupService> logger)
    {
        _sessions_ = sessions;
        _options_ = options;
        _logger_ = logger;
    }

    /// <inheritdoc />
    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        var interval = _options_.Value.SessionSweepInterval;
        if (interval < TimeSpan.FromMilliseconds(10))
        {
            interval = TimeSpan.FromMilliseconds(10);
        }
        using var timer = new PeriodicTimer(interval);
        try
        {
            while (await timer.WaitForNextTickAsync(stoppingToken))
            {
                try
                {
                    _sessions_.SweepExpired();
                }
                catch (Exception ex)
                {
                    _logger_.LogError(ex, "Session sweep failed");
                }
            }
        }
        catch (OperationCanceledException)
        {
            // 宿主停止。
        }
    }
}
