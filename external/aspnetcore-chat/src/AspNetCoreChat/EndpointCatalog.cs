using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Routing;

namespace AspNetCoreChat;

/// <summary>
/// 参考应用在装配完成时收集的 EndpointDataSource 集合。
/// ASP.NET Core 的端点数据源不属于普通业务单例；这里由宿主在 MapControllers 等映射之后登记，
/// 供默认 Head 自省枚举候选端点及元数据。
/// </summary>
public sealed class EndpointCatalog
{
    private readonly object _sync_ = new();
    private readonly List<EndpointDataSource> _sources_ = new();

    /// <summary>登记端点数据源（同一实例只登记一次）。</summary>
    public void AddRange(IEnumerable<EndpointDataSource> sources)
    {
        lock (_sync_)
        {
            foreach (var source in sources)
            {
                if (!_sources_.Contains(source))
                {
                    _sources_.Add(source);
                }
            }
        }
    }

    /// <summary>枚举当前所有数据源的全部端点。</summary>
    public IReadOnlyList<Endpoint> Endpoints()
    {
        EndpointDataSource[] snapshot;
        lock (_sync_)
        {
            snapshot = _sources_.ToArray();
        }
        return snapshot.SelectMany(source => source.Endpoints).ToList();
    }
}
