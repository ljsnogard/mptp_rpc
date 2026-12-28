using AspNetCoreChat;
using Microsoft.AspNetCore.Connections;

await using var app = ChatApp.Build(args);
try
{
    await app.RunAsync();
}
catch (IOException exception) when (IsAddressInUse_(exception))
{
    Console.Error.WriteLine("无法启动：配置的监听端口已被其他进程占用。");
    Console.Error.WriteLine("请换一个空闲端口，例如：");
    Console.Error.WriteLine("  dotnet run --project src/AspNetCoreChat --urls https://0.0.0.0:8443");
    Console.Error.WriteLine("也可以用 --urls http://0.0.0.0:8443；先用 ss -ltnp 'sport = :8080' 检查占用者。");
    Console.Error.WriteLine($"原始错误：{exception.Message}");
    Environment.ExitCode = 1;
}
catch (InvalidOperationException exception)
    when (exception.Message.Contains("HTTPS endpoint", StringComparison.OrdinalIgnoreCase)
        || exception.Message.Contains("developer certificate", StringComparison.OrdinalIgnoreCase))
{
    Console.Error.WriteLine("无法启动 HTTPS：没有可用的开发证书。");
    Console.Error.WriteLine("请先运行 `dotnet dev-certs https --trust` 生成/信任开发证书，");
    Console.Error.WriteLine("或改用 `--urls http://0.0.0.0:8080` 以 HTTP 启动。");
    Console.Error.WriteLine($"原始错误：{exception.Message}");
    Environment.ExitCode = 1;
}

static bool IsAddressInUse_(Exception exception)
{
    for (Exception? current = exception; current is not null; current = current.InnerException)
    {
        if (current is AddressInUseException)
        {
            return true;
        }
        if (current is System.Net.Sockets.SocketException socket
            && socket.SocketErrorCode == System.Net.Sockets.SocketError.AddressAlreadyInUse)
        {
            return true;
        }
    }
    return false;
}
