using System.Globalization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.AspNetCore.Mvc.ModelBinding;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>
/// 历史分页的强类型模型。字段来自请求头（Q-02 步骤 2 工作默认），
/// 由 <see cref="HistoryPagingModelBinder"/> 绑定和校验；业务动作不遍历原始头表。
/// </summary>
public sealed class HistoryPaging
{
    /// <summary>排他下界（升序游标）。</summary>
    public long? AfterSeq { get; set; }

    /// <summary>排他上界（降序游标）。</summary>
    public long? BeforeSeq { get; set; }

    /// <summary>本页条数。</summary>
    public int Limit { get; set; }

    /// <summary>排序："asc" 或 "desc"。</summary>
    public string Order { get; set; } = "asc";
}

/// <summary>分页头的临时头键（步骤 2 记录，最终协议语义待评审）。</summary>
public static class HistoryHeaders
{
    public const string AfterSeq = "Mptp-History-After-Seq";
    public const string BeforeSeq = "Mptp-History-Before-Seq";
    public const string Limit = "Mptp-History-Limit";
    public const string Order = "Mptp-History-Order";
}

/// <summary>把四个历史分页头绑定为 <see cref="HistoryPaging"/>；缺失/重复/越界返回 400。</summary>
public sealed class HistoryPagingModelBinder : IModelBinder
{
    private readonly IOptions<ChatOptions> _options_;

    public HistoryPagingModelBinder(IOptions<ChatOptions> options)
    {
        _options_ = options;
    }

    /// <inheritdoc />
    public Task BindModelAsync(ModelBindingContext bindingContext)
    {
        var request = bindingContext.HttpContext.Request;
        var model = new HistoryPaging
        {
            Limit = _options_.Value.HistoryDefaultLimit,
            Order = "asc",
        };

        model.AfterSeq = ReadLong_(request, HistoryHeaders.AfterSeq, "after_seq", bindingContext);
        model.BeforeSeq = ReadLong_(request, HistoryHeaders.BeforeSeq, "before_seq", bindingContext);
        var limit = ReadLong_(request, HistoryHeaders.Limit, "limit", bindingContext);
        if (limit is long parsedLimit)
        {
            if (parsedLimit is < 1 || parsedLimit > _options_.Value.HistoryMaxLimit)
            {
                bindingContext.ModelState.TryAddModelError(
                    "limit",
                    $"limit must be between 1 and {_options_.Value.HistoryMaxLimit}");
            }
            else
            {
                model.Limit = (int)parsedLimit;
            }
        }
        var order = ReadHeader_(request, HistoryHeaders.Order, "order", bindingContext);
        if (order is not null)
        {
            if (string.Equals(order, "asc", StringComparison.OrdinalIgnoreCase))
            {
                model.Order = "asc";
            }
            else if (string.Equals(order, "desc", StringComparison.OrdinalIgnoreCase))
            {
                model.Order = "desc";
            }
            else
            {
                bindingContext.ModelState.TryAddModelError("order", "order must be 'asc' or 'desc'");
            }
        }
        if (model.AfterSeq is long after && model.BeforeSeq is long before && after >= before)
        {
            bindingContext.ModelState.TryAddModelError(
                "range",
                "after_seq must be less than before_seq");
        }

        bindingContext.Result = ModelBindingResult.Success(model);
        return Task.CompletedTask;
    }

    private static string? ReadHeader_(
        HttpRequest request,
        string headerName,
        string fieldName,
        ModelBindingContext bindingContext)
    {
        if (!request.Headers.TryGetValue(headerName, out var values))
        {
            return null;
        }
        if (values.Count != 1)
        {
            bindingContext.ModelState.TryAddModelError(fieldName, "duplicate header value");
            return null;
        }
        var value = values[0];
        if (string.IsNullOrWhiteSpace(value))
        {
            bindingContext.ModelState.TryAddModelError(fieldName, "empty header value");
            return null;
        }
        return value.Trim();
    }

    private static long? ReadLong_(
        HttpRequest request,
        string headerName,
        string fieldName,
        ModelBindingContext bindingContext)
    {
        var value = ReadHeader_(request, headerName, fieldName, bindingContext);
        if (value is null)
        {
            return null;
        }
        if (!long.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed)
            || parsed < 0)
        {
            bindingContext.ModelState.TryAddModelError(fieldName, "header must be a non-negative integer");
            return null;
        }
        return parsed;
    }
}

/// <summary>为 <see cref="HistoryPaging"/> 注册模型绑定器。</summary>
public sealed class HistoryPagingModelBinderProvider : IModelBinderProvider
{
    /// <inheritdoc />
    public IModelBinder? GetBinder(ModelBinderProviderContext context)
    {
        if (context.Metadata.ModelType != typeof(HistoryPaging))
        {
            return null;
        }
        return new HistoryPagingModelBinder(
            context.Services.GetRequiredService<IOptions<ChatOptions>>());
    }
}
