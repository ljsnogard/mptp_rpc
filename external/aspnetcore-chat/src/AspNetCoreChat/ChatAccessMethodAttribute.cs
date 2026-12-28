namespace AspNetCoreChat;

/// <summary>MPTP 访问方法名称常量（步骤 2 参考应用对照用，不是协议实现）。</summary>
public static class ChatAccessMethods
{
    public const string Head = "Head";
    public const string View = "View";
    public const string Post = "Post";
    public const string Drop = "Drop";
    public const string Push = "Push";
    public const string Pull = "Pull";
    public const string Call = "Call";

    /// <summary>按 MPTP 方法数值顺序排列的名称；用于稳定输出可用方法集合。</summary>
    public static readonly string[] Order =
    [
        Head,
        View,
        Post,
        Drop,
        Push,
        Pull,
        Call,
    ];
}

/// <summary>
/// 把控制器动作与一个或多个 MPTP 访问方法关联起来。
/// 该特性是普通元数据：路由/授权不会自动理解它，由默认 Head 自省中间件按元数据读取。
/// </summary>
[AttributeUsage(AttributeTargets.Method | AttributeTargets.Class, AllowMultiple = true, Inherited = true)]
public sealed class ChatAccessMethodAttribute : Attribute
{
    public ChatAccessMethodAttribute(params string[] methods)
    {
        Methods = methods;
    }

    /// <summary>关联的访问方法名称。</summary>
    public string[] Methods { get; }
}
