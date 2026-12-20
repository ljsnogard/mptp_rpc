using System.Net;
using System.Net.Http.Headers;
using Microsoft.Extensions.DependencyInjection;

namespace AspNetCoreChat.Tests;

/// <summary>T2.4 表情包/房间资源端点（含认证授权、分页头绑定与错误语义）测试。</summary>
public sealed class ResourceTests
{
    /// <summary>
    /// 测试表情包匿名列举/下载、登录上传、非法上传、所有者删除与 401/403/404/400。
    /// - 目标：验证 R-API-02/R-AUTH-02/Q-08 的权限差异、IFormFile 上传绑定与内容类型/内容处置。
    /// - 手段：alice 上传 PNG；匿名列举并下载；匿名上传；上传不支持类型/超限/重名；bob 与 admin 删除；alice 删除后再下载。
    /// - 判断：匿名列举/下载成功且下载带 image/png 与 attachment；匿名上传 401 且列表不变；非法上传均 400 且无副作用；bob/admin 删除 403；所有者删除 204 后下载 404。
    /// </summary>
    /// <remarks>
    /// Tests anonymous listing/download, authenticated upload, invalid uploads, and owner-only delete.
    /// - Goal: verify R-API-02/R-AUTH-02/Q-08 permission differences, IFormFile binding, and content headers.
    /// - Means: alice uploads a PNG; anonymous list/download; anonymous upload; wrong type/oversized/duplicate uploads; bob and admin delete; alice deletes then downloads again.
    /// - Verdict: anonymous list/download succeed with image/png and attachment; anonymous upload is 401 without changing the list; invalid uploads are 400 with no side effects; bob/admin delete is 403; owner delete is 204 and the next download is 404.
    /// </remarks>
    [Fact]
    public async Task Emoticons_UploadDownloadDelete_Permissions()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceClient, _) = host.NewClient();
        var (bobClient, _) = host.NewClient();
        var (adminClient, _) = host.NewClient();
        var (anonymousClient, _) = host.NewClient();
        using var _alice = aliceClient;
        using var _bob = bobClient;
        using var _admin = adminClient;
        using var _anonymous = anonymousClient;
        await aliceClient.LoginAsync("alice", "alice123");
        await bobClient.LoginAsync("bob", "bob123");
        await adminClient.LoginAsync("admin", "admin123");

        var png = new byte[] { 0x89, 0x50, 0x4E, 0x47, 1, 2, 3, 4 };
        var upload = await aliceClient.PostAsync(
            "emoticons",
            MultipartUpload("heart", "heart.png", "image/png", png));
        Assert.Equal(HttpStatusCode.Created, upload.StatusCode);
        var emoticon = await upload.ReadJsonAsync<EmoticonDto>();
        Assert.Equal("heart", emoticon.Name);
        Assert.Equal("image/png", emoticon.ContentType);
        Assert.Equal((long)png.Length, emoticon.Size);

        var list = await anonymousClient.GetAsync("emoticons");
        Assert.Equal(HttpStatusCode.OK, list.StatusCode);
        var listed = await list.ReadJsonAsync<List<EmoticonDto>>();
        Assert.Contains(listed, item => item.EmoticonId == emoticon.EmoticonId);

        var download = await anonymousClient.GetAsync($"emoticons/{emoticon.EmoticonId}/content");
        Assert.Equal(HttpStatusCode.OK, download.StatusCode);
        Assert.Equal("image/png", download.Content.Headers.ContentType?.MediaType);
        Assert.Contains(
            "attachment",
            download.Content.Headers.ContentDisposition?.DispositionType ?? string.Empty,
            StringComparison.OrdinalIgnoreCase);
        Assert.Equal(png, await download.Content.ReadAsByteArrayAsync());

        var anonymousUpload = await anonymousClient.PostAsync(
            "emoticons",
            MultipartUpload("anonymous", "anonymous.png", "image/png", png));
        Assert.Equal(HttpStatusCode.Unauthorized, anonymousUpload.StatusCode);
        Assert.Contains("login_required", anonymousUpload.Header(AuthChallenge.HeaderName));
        Assert.Single(await ListEmoticonsAsync(anonymousClient));

        var wrongType = await aliceClient.PostAsync(
            "emoticons",
            MultipartUpload("bad", "bad.txt", "text/plain", png));
        Assert.Equal(HttpStatusCode.BadRequest, wrongType.StatusCode);
        Assert.Contains("unsupported_content_type", await wrongType.Content.ReadAsStringAsync());

        var tooLarge = await aliceClient.PostAsync(
            "emoticons",
            MultipartUpload(
                "huge",
                "huge.png",
                "image/png",
                new byte[256 * 1024 + 1]));
        Assert.Equal(HttpStatusCode.BadRequest, tooLarge.StatusCode);
        Assert.Contains("file_too_large", await tooLarge.Content.ReadAsStringAsync());

        var duplicate = await aliceClient.PostAsync(
            "emoticons",
            MultipartUpload("HEART", "heart2.png", "image/png", png));
        Assert.Equal(HttpStatusCode.BadRequest, duplicate.StatusCode);
        Assert.Contains("emoticon_name_taken", await duplicate.Content.ReadAsStringAsync());
        Assert.Single(await ListEmoticonsAsync(anonymousClient));

        var bobDelete = await bobClient.DeleteAsync($"emoticons/{emoticon.EmoticonId}");
        Assert.Equal(HttpStatusCode.Forbidden, bobDelete.StatusCode);
        var adminDelete = await adminClient.DeleteAsync($"emoticons/{emoticon.EmoticonId}");
        Assert.Equal(HttpStatusCode.Forbidden, adminDelete.StatusCode);

        var aliceDelete = await aliceClient.DeleteAsync($"emoticons/{emoticon.EmoticonId}");
        Assert.Equal(HttpStatusCode.NoContent, aliceDelete.StatusCode);
        Assert.Equal(string.Empty, await aliceDelete.Content.ReadAsStringAsync());
        Assert.Empty(await ListEmoticonsAsync(anonymousClient));
        Assert.Equal(
            HttpStatusCode.NotFound,
            (await anonymousClient.GetAsync($"emoticons/{emoticon.EmoticonId}/content")).StatusCode);
        Assert.Equal(
            HttpStatusCode.NotFound,
            (await bobClient.DeleteAsync($"emoticons/{emoticon.EmoticonId}")).StatusCode);
    }

    /// <summary>
    /// 测试房间创建、匿名列举、所有者删除与资源级 403。
    /// - 目标：验证登录后创建房间、匿名可列举、非所有者与管理员不能删除他人房间。
    /// - 手段：匿名创建；alice 创建两次（第二次重名）；匿名列举；bob 与 admin 删除；alice 删除。
    /// - 判断：匿名创建 401；alice 创建 201；重名 400；匿名列举包含房间；bob/admin 删除 403；alice 删除 204 后列举为空。
    /// </summary>
    /// <remarks>
    /// Tests room creation, anonymous listing, owner delete, and resource-level 403.
    /// - Goal: verify authenticated creation, anonymous listing, and denial for non-owner and admin deletes.
    /// - Means: anonymous create; alice creates twice (second is duplicate); anonymous list; bob and admin delete; alice deletes.
    /// - Verdict: anonymous create 401; alice create 201; duplicate 400; anonymous list includes it; bob/admin delete 403; alice delete 204 and listing becomes empty.
    /// </remarks>
    [Fact]
    public async Task Rooms_CreateListDelete_Permissions()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceClient, _) = host.NewClient();
        var (bobClient, _) = host.NewClient();
        var (adminClient, _) = host.NewClient();
        var (anonymousClient, _) = host.NewClient();
        using var _alice = aliceClient;
        using var _bob = bobClient;
        using var _admin = adminClient;
        using var _anonymous = anonymousClient;
        await aliceClient.LoginAsync("alice", "alice123");
        await bobClient.LoginAsync("bob", "bob123");
        await adminClient.LoginAsync("admin", "admin123");

        var anonymousCreate = await anonymousClient.PostJsonAsync(
            "rooms",
            new { name = "lobby" });
        Assert.Equal(HttpStatusCode.Unauthorized, anonymousCreate.StatusCode);
        Assert.Contains("login_required", anonymousCreate.Header(AuthChallenge.HeaderName));

        var create = await aliceClient.PostJsonAsync(
            "rooms",
            new { name = "lobby", description = "main room" });
        Assert.Equal(HttpStatusCode.Created, create.StatusCode);
        var room = await create.ReadJsonAsync<RoomDto>();
        Assert.Equal("lobby", room.Name);
        Assert.Equal(0, room.ParticipantCount);

        var duplicate = await aliceClient.PostJsonAsync("rooms", new { name = "LOBBY" });
        Assert.Equal(HttpStatusCode.BadRequest, duplicate.StatusCode);
        Assert.Contains("room_name_taken", await duplicate.Content.ReadAsStringAsync());

        var list = await anonymousClient.GetAsync("rooms");
        Assert.Equal(HttpStatusCode.OK, list.StatusCode);
        var rooms = await list.ReadJsonAsync<List<RoomDto>>();
        Assert.Contains(rooms, item => item.RoomId == room.RoomId);

        Assert.Equal(
            HttpStatusCode.Forbidden,
            (await bobClient.DeleteAsync($"rooms/{room.RoomId}")).StatusCode);
        Assert.Equal(
            HttpStatusCode.Forbidden,
            (await adminClient.DeleteAsync($"rooms/{room.RoomId}")).StatusCode);

        var delete = await aliceClient.DeleteAsync($"rooms/{room.RoomId}");
        Assert.Equal(HttpStatusCode.NoContent, delete.StatusCode);
        Assert.Equal(string.Empty, await delete.Content.ReadAsStringAsync());
        Assert.Empty(await ListRoomsAsync(anonymousClient));
        Assert.Equal(
            HttpStatusCode.NotFound,
            (await aliceClient.DeleteAsync($"rooms/{room.RoomId}")).StatusCode);
    }

    /// <summary>
    /// 测试历史 View 使用请求头分页：升序、降序、游标、范围与非法头的 400。
    /// - 目标：验证 Q-02 的请求头分页与 R-BIND-02/O-12 的强类型绑定及错误语义。
    /// - 手段：通过 RoomBroker 保留 alice 的 Push 租约使房间存活并写入 5 条消息；HTTP 依次请求默认页、limit=2 升序两页、desc 两页、范围边界；再发送非法/重复头。
    /// - 判断：默认页返回 1..5 且 NextSeq=null；limit=2 返回 1,2（NextSeq=2）再 3,4 再 5；desc 返回 5,4（NextSeq=4）再 3,2 再 1；非法 limit/after/order/重复头/逆序范围均 400；匿名 401；不存在的房间 404。
    /// </summary>
    /// <remarks>
    /// Tests header-based history paging: ascending/descending, cursors, ranges, and invalid-header 400s.
    /// - Goal: verify Q-02 header paging and R-BIND-02/O-12 strong typing and error semantics.
    /// - Means: hold alice's Push lease through RoomBroker so the room stays alive, append 5 messages, then issue HTTP requests for the default page, two ascending limit=2 pages, two descending pages, boundaries, and invalid/duplicate headers.
    /// - Verdict: default page returns 1..5 with NextSeq=null; limit=2 pages are 1,2 (NextSeq=2), then 3,4, then 5; descending pages are 5,4 (NextSeq=4), then 3,2, then 1; invalid limit/after/order, duplicate headers, and reversed range are 400; anonymous is 401; missing room is 404.
    /// </remarks>
    [Fact]
    public async Task History_HeaderPaging_WorksAndRejectsInvalidHeaders()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceClient, _) = host.NewClient();
        var (anonymousClient, _) = host.NewClient();
        using var _alice = aliceClient;
        using var _anonymous = anonymousClient;
        var auth = await aliceClient.LoginAsync("alice", "alice123");
        var services = host.App.Services;
        var broker = services.GetRequiredService<RoomBroker>();
        var users = services.GetRequiredService<UserStore>();
        var aliceUser = users.FindByUsername("alice")!;
        var room = broker.CreateRoom("history-room", null, aliceUser.Id).Room!;
        var lease = broker.BeginPush(room.RoomId, aliceUser.Id)!;
        for (var i = 1; i <= 5; i++)
        {
            Assert.True(broker.AcceptMessage(lease, aliceUser.Id, $"message-{i}").Ok);
        }

        var defaultPage = await SendHistoryAsync(aliceClient, room.RoomId);
        Assert.Equal(HttpStatusCode.OK, defaultPage.StatusCode);
        var page = await defaultPage.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 1, 2, 3, 4, 5 }, page.Items.Select(item => item.Seq));
        Assert.Null(page.NextSeq);
        Assert.Equal(5, page.LatestSeq);
        Assert.Equal("asc", page.Order);

        var page1 = await SendHistoryAsync(aliceClient, room.RoomId, limit: 2);
        var first = await page1.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 1, 2 }, first.Items.Select(item => item.Seq));
        Assert.Equal(2, first.NextSeq);

        var page2 = await SendHistoryAsync(aliceClient, room.RoomId, after: first.NextSeq, limit: 2);
        var second = await page2.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 3, 4 }, second.Items.Select(item => item.Seq));
        Assert.Equal(4, second.NextSeq);

        var page3 = await SendHistoryAsync(aliceClient, room.RoomId, after: second.NextSeq, limit: 2);
        var third = await page3.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 5 }, third.Items.Select(item => item.Seq));
        Assert.Null(third.NextSeq);

        var desc1 = await SendHistoryAsync(aliceClient, room.RoomId, limit: 2, order: "desc");
        var descending = await desc1.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 5, 4 }, descending.Items.Select(item => item.Seq));
        Assert.Equal(4, descending.NextSeq);
        Assert.Equal("desc", descending.Order);

        var desc2 = await SendHistoryAsync(
            aliceClient,
            room.RoomId,
            before: descending.NextSeq,
            limit: 2,
            order: "desc");
        var descending2 = await desc2.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 3, 2 }, descending2.Items.Select(item => item.Seq));
        Assert.Equal(2, descending2.NextSeq);

        var desc3 = await SendHistoryAsync(
            aliceClient,
            room.RoomId,
            before: descending2.NextSeq,
            limit: 2,
            order: "desc");
        var descending3 = await desc3.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 1 }, descending3.Items.Select(item => item.Seq));
        Assert.Null(descending3.NextSeq);

        var bounded = await SendHistoryAsync(aliceClient, room.RoomId, after: 1, before: 5, limit: 10);
        var boundedPage = await bounded.ReadJsonAsync<HistoryPageDto>();
        Assert.Equal(new long[] { 2, 3, 4 }, boundedPage.Items.Select(item => item.Seq));

        Assert.Equal(
            HttpStatusCode.BadRequest,
            (await SendHistoryAsync(aliceClient, room.RoomId, limit: 0)).StatusCode);
        Assert.Equal(
            HttpStatusCode.BadRequest,
            (await SendHistoryAsync(aliceClient, room.RoomId, limit: 201)).StatusCode);
        Assert.Equal(
            HttpStatusCode.BadRequest,
            (await SendHistoryAsync(aliceClient, room.RoomId, rawAfter: "-1")).StatusCode);
        Assert.Equal(
            HttpStatusCode.BadRequest,
            (await SendHistoryAsync(aliceClient, room.RoomId, rawAfter: "abc")).StatusCode);
        Assert.Equal(
            HttpStatusCode.BadRequest,
            (await SendHistoryAsync(aliceClient, room.RoomId, order: "sideways")).StatusCode);
        Assert.Equal(
            HttpStatusCode.BadRequest,
            (await SendHistoryAsync(aliceClient, room.RoomId, after: 5, before: 5)).StatusCode);
        var duplicateHeader = new HttpRequestMessage(HttpMethod.Get, $"rooms/{room.RoomId}/events");
        duplicateHeader.Headers.TryAddWithoutValidation(HistoryHeaders.Limit, "2");
        duplicateHeader.Headers.TryAddWithoutValidation(HistoryHeaders.Limit, "3");
        var duplicateResponse = await aliceClient.SendAsync(duplicateHeader);
        Assert.Equal(HttpStatusCode.BadRequest, duplicateResponse.StatusCode);

        var anonymous = await SendHistoryAsync(anonymousClient, room.RoomId);
        Assert.Equal(HttpStatusCode.Unauthorized, anonymous.StatusCode);
        Assert.Contains("login_required", anonymous.Header(AuthChallenge.HeaderName));
        var missing = await SendHistoryAsync(aliceClient, 999999);
        Assert.Equal(HttpStatusCode.NotFound, missing.StatusCode);

        Assert.True(broker.EndPush(lease));
        lease.Dispose();
        Assert.Equal(auth.User.UserId, aliceUser.Id);
    }

    /// <summary>
    /// 测试 Call 等价端点：资料往返、参数/方法错误、未认证与同一连接上的身份切换。
    /// - 目标：验证 R-API-04/Q-05/O-10 的方法分派、DTO 往返与请求级身份来源。
    /// - 手段：alice 登录后调用 get_profile；传非法参数/未知方法/畸形 JSON；匿名调用；同一 HttpClient 再登录 bob 后调用。
    /// - 判断：alice 得到自己的资料；非法参数/未知方法/畸形 JSON 均 400；匿名 401 + 挑战；切换 bob 后同一客户端得到 bob 的资料（身份随请求变化）。
    /// </summary>
    /// <remarks>
    /// Tests the Call-equivalent endpoint: profile round-trip, method/parameter errors, unauthenticated, and identity switching on one connection.
    /// - Goal: verify R-API-04/Q-05/O-10 method dispatch, DTO round-trip, and request-scoped identity.
    /// - Means: alice calls get_profile; invalid params, unknown method, malformed JSON; anonymous call; the same HttpClient logs in as bob and calls again.
    /// - Verdict: alice gets her profile; invalid params/unknown method/malformed JSON are 400; anonymous is 401 with challenge; after switching to bob the same client gets bob's profile (identity is per request).
    /// </remarks>
    [Fact]
    public async Task Call_ProfileAndErrors_IdentityIsPerRequest()
    {
        await using var host = await TestHost.StartAsync();
        var (client, _) = host.NewClient();
        var (anonymousClient, _) = host.NewClient();
        using var _client = client;
        using var _anonymous = anonymousClient;

        await client.LoginAsync("alice", "alice123");
        var first = await client.PostJsonAsync(
            "rpc/user-service",
            new { method = "get_profile" });
        Assert.Equal(HttpStatusCode.OK, first.StatusCode);
        var profile = await first.ReadJsonAsync<RpcCallResponse>();
        Assert.Equal("get_profile", profile.Method);
        Assert.Equal("alice", profile.Result.Username);
        Assert.Equal("Alice", profile.Result.DisplayName);
        Assert.Equal("user", profile.Result.Role);

        var withEmptyParams = await client.PostJsonAsync(
            "rpc/user-service",
            new { method = "get_profile", @params = new { } });
        Assert.Equal(HttpStatusCode.OK, withEmptyParams.StatusCode);

        var badParams = await client.PostJsonAsync(
            "rpc/user-service",
            new { method = "get_profile", @params = new { extra = 1 } });
        Assert.Equal(HttpStatusCode.BadRequest, badParams.StatusCode);
        Assert.Contains("invalid_params", await badParams.Content.ReadAsStringAsync());

        var unknownMethod = await client.PostJsonAsync(
            "rpc/user-service",
            new { method = "nope" });
        Assert.Equal(HttpStatusCode.BadRequest, unknownMethod.StatusCode);
        Assert.Contains("unknown_method", await unknownMethod.Content.ReadAsStringAsync());

        var malformed = new HttpRequestMessage(HttpMethod.Post, "rpc/user-service")
        {
            Content = new StringContent("{\"method\":", System.Text.Encoding.UTF8, "application/json"),
        };
        var malformedResponse = await client.SendAsync(malformed);
        Assert.Equal(HttpStatusCode.BadRequest, malformedResponse.StatusCode);
        Assert.Contains("invalid_request", await malformedResponse.Content.ReadAsStringAsync());

        var anonymous = await anonymousClient.PostJsonAsync(
            "rpc/user-service",
            new { method = "get_profile" });
        Assert.Equal(HttpStatusCode.Unauthorized, anonymous.StatusCode);
        Assert.Contains("login_required", anonymous.Header(AuthChallenge.HeaderName));

        await client.LoginAsync("bob", "bob123");
        var second = await client.PostJsonAsync(
            "rpc/user-service",
            new { method = "get_profile" });
        var bobProfile = await second.ReadJsonAsync<RpcCallResponse>();
        Assert.Equal("bob", bobProfile.Result.Username);
        Assert.NotEqual(profile.Result.UserId, bobProfile.Result.UserId);
    }

    /// <summary>
    /// 测试错误语义：404、405 + Allow 并集、非法路径参数 400、JSON 400、无体 Drop 与响应头。
    /// - 目标：验证 R-API-07/R-ROUTE-01 的状态码、Allow 并集与 MVC 模型绑定失败路径。
    /// - 手段：访问不存在路径；对 /rooms 发 PUT；对 /emoticons/abc/content 发 GET；创建一个资源后 POST 畸形 JSON；登录后 DELETE 房间。
    /// - 判断：不存在 404；405 的 Allow 含 GET 与 POST；非法路径参数 400；畸形 JSON 400；DELETE 204 且响应体为空，并带 X-Chat-Action 响应头。
    /// </summary>
    /// <remarks>
    /// Tests error semantics: 404, 405 with Allow union, invalid route parameter 400, malformed JSON 400, no-body Drop, and response headers.
    /// - Goal: verify R-API-07/R-ROUTE-01 status codes, Allow union, and MVC binding failure paths.
    /// - Means: unknown path; PUT /rooms; GET /emoticons/abc/content; malformed JSON POST after creating a resource; authenticated DELETE of a room.
    /// - Verdict: unknown 404; 405 Allow contains GET and POST; invalid route parameter 400; malformed JSON 400; DELETE 204 with empty body and the X-Chat-Action header.
    /// </remarks>
    [Fact]
    public async Task Errors_StatusCodesAndAllowUnion()
    {
        await using var host = await TestHost.StartAsync();
        var (client, _) = host.NewClient();
        using var _client = client;
        await client.LoginAsync("alice", "alice123");

        Assert.Equal(
            HttpStatusCode.NotFound,
            (await client.GetAsync("does-not-exist")).StatusCode);

        var put = await client.SendAsync(new HttpRequestMessage(HttpMethod.Put, "rooms"));
        Assert.Equal(HttpStatusCode.MethodNotAllowed, put.StatusCode);
        var allow = string.Join(",", put.Content.Headers.Allow);
        if (allow.Length == 0)
        {
            allow = put.Header("Allow");
        }
        Assert.Contains("GET", allow);
        Assert.Contains("POST", allow);

        var invalidRouteValue = await client.GetAsync("emoticons/not-a-number/content");
        Assert.Equal(HttpStatusCode.BadRequest, invalidRouteValue.StatusCode);
        Assert.Contains("invalid_request", await invalidRouteValue.Content.ReadAsStringAsync());
        // 模型验证过滤器（Order=-2000）在普通顺序的自定义 ActionTraceFilter 之前短路，
        // 因此模型绑定失败的 400 不会带 X-Chat-Action 头。
        Assert.Equal(string.Empty, invalidRouteValue.Header("X-Chat-Action"));

        var create = await client.PostJsonAsync("rooms", new { name = "err-room" });
        Assert.Equal(HttpStatusCode.Created, create.StatusCode);
        var room = await create.ReadJsonAsync<RoomDto>();

        var malformed = new HttpRequestMessage(HttpMethod.Post, "rooms")
        {
            Content = new StringContent("{", System.Text.Encoding.UTF8, "application/json"),
        };
        var malformedResponse = await client.SendAsync(malformed);
        Assert.Equal(HttpStatusCode.BadRequest, malformedResponse.StatusCode);
        Assert.Contains("invalid_request", await malformedResponse.Content.ReadAsStringAsync());

        var delete = await client.DeleteAsync($"rooms/{room.RoomId}");
        Assert.Equal(HttpStatusCode.NoContent, delete.StatusCode);
        Assert.Equal(string.Empty, await delete.Content.ReadAsStringAsync());
        Assert.Equal("Rooms.Delete", delete.Header("X-Chat-Action"));
    }

    private static MultipartFormDataContent MultipartUpload(
        string name,
        string fileName,
        string contentType,
        byte[] content)
    {
        var form = new MultipartFormDataContent();
        var file = new ByteArrayContent(content);
        file.Headers.ContentType = new MediaTypeHeaderValue(contentType);
        form.Add(file, "File", fileName);
        form.Add(new StringContent(name), "Name");
        return form;
    }

    private static async Task<List<EmoticonDto>> ListEmoticonsAsync(HttpClient client)
    {
        var response = await client.GetAsync("emoticons");
        return await response.ReadJsonAsync<List<EmoticonDto>>();
    }

    private static async Task<List<RoomDto>> ListRoomsAsync(HttpClient client)
    {
        var response = await client.GetAsync("rooms");
        return await response.ReadJsonAsync<List<RoomDto>>();
    }

    private static async Task<HttpResponseMessage> SendHistoryAsync(
        HttpClient client,
        long roomId,
        long? after = null,
        long? before = null,
        int? limit = null,
        string? order = null,
        string? rawAfter = null)
    {
        var request = new HttpRequestMessage(HttpMethod.Get, $"rooms/{roomId}/events");
        if (after is not null)
        {
            request.Headers.TryAddWithoutValidation(
                HistoryHeaders.AfterSeq,
                after.Value.ToString());
        }
        if (rawAfter is not null)
        {
            request.Headers.TryAddWithoutValidation(HistoryHeaders.AfterSeq, rawAfter);
        }
        if (before is not null)
        {
            request.Headers.TryAddWithoutValidation(
                HistoryHeaders.BeforeSeq,
                before.Value.ToString());
        }
        if (limit is not null)
        {
            request.Headers.TryAddWithoutValidation(
                HistoryHeaders.Limit,
                limit.Value.ToString());
        }
        if (order is not null)
        {
            request.Headers.TryAddWithoutValidation(HistoryHeaders.Order, order);
        }
        return await client.SendAsync(request);
    }
}
