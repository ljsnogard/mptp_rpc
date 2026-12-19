using System.Threading.Channels;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging.Abstractions;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat.Tests;

/// <summary>
/// T2.2 领域模型与内存存储测试。测试直接构造或从 DI 取得应用服务，不启动浏览器。
/// </summary>
public sealed class DomainStoreTests
{
    /// <summary>
    /// 测试用户注册、用户名去重、密码哈希校验与种子角色。
    /// - 目标：验证内存用户存储只保留哈希、不区分大小写去重，并正确区分管理员与普通用户。
    /// - 手段：用 Options.Create 构造 UserStore，注册 carol，再重复注册 CAROL 并校验密码。
    /// - 判断：注册返回 true；重复注册返回 username_taken；正确密码校验为 true、错误密码为 false；admin 角色为 Admin。
    /// </summary>
    /// <remarks>
    /// Tests registration, case-insensitive duplicate rejection, password hashing, and seeded roles.
    /// - Goal: verify the in-memory user store hashes passwords, de-duplicates names, and keeps roles.
    /// - Means: build UserStore with Options.Create, register carol, retry as CAROL, verify passwords.
    /// - Verdict: first registration succeeds; duplicate returns username_taken; only the right password verifies; admin is Admin.
    /// </remarks>
    [Fact]
    public void UserStore_RegisterAndPassword_Works()
    {
        var users = new UserStore(Options.Create(new ChatOptions()));

        var alice = users.FindByUsername("alice");
        var admin = users.FindByUsername("ADMIN");

        Assert.NotNull(alice);
        Assert.NotNull(admin);
        Assert.Equal(UserRole.User, alice!.Role);
        Assert.Equal(UserRole.Admin, admin!.Role);
        Assert.True(users.TryRegister("carol", "secret123", "Carol", out var carol, out var error));
        Assert.Empty(error);
        Assert.True(PasswordHasher.Verify("secret123", carol.PasswordHash));
        Assert.False(PasswordHasher.Verify("wrong-password", carol.PasswordHash));
        Assert.DoesNotContain("secret123", carol.PasswordHash, StringComparison.Ordinal);
        Assert.False(users.TryRegister("CAROL", "secret123", null, out _, out var duplicateError));
        Assert.Equal("username_taken", duplicateError);
        Assert.False(users.TryRegister("ab", "secret123", null, out _, out var shortNameError));
        Assert.Equal("invalid_username", shortNameError);
        Assert.False(users.TryRegister("dave", "12345", null, out _, out var shortPasswordError));
        Assert.Equal("invalid_password", shortPasswordError);
    }

    /// <summary>
    /// 测试表情包元数据、内容、重复名、大小与类型限制。
    /// - 目标：验证内存表情包存储的应用层校验和增删改查。
    /// - 手段：构造 MaxEmoticonBytes=4 且只允许 image/png 的 EmoticonStore，依次添加合法项、重名项、超限项和非法类型项。
    /// - 判断：合法项成功并按元数据列出；其余返回对应错误码且不进入列表；删除后列表为空。
    /// </summary>
    /// <remarks>
    /// Tests emoticon metadata/content, duplicate names, and size/type limits.
    /// - Goal: verify the in-memory emoticon store's application-level validation and CRUD.
    /// - Means: build EmoticonStore with a 4-byte limit and image/png only; add valid, duplicate, oversized, and wrong-type items.
    /// - Verdict: only the valid item is stored and listed; other cases return the expected error codes; removal empties the list.
    /// </remarks>
    [Fact]
    public void EmoticonStore_LimitsAndDuplicate_Works()
    {
        var store = new EmoticonStore(
            Options.Create(new ChatOptions
            {
                MaxEmoticonBytes = 4,
                AllowedEmoticonContentTypes = ["image/png"],
            }),
            new ChatMetrics());

        var (item, error) = store.Add("heart", 7, "image/png", [1, 2, 3, 4]);
        Assert.NotNull(item);
        Assert.Null(error);
        Assert.Equal(4, item!.Size);
        Assert.Equal("emoticon_name_taken", store.Add("HEART", 7, "image/png", [1]).Error);
        Assert.Equal("file_too_large", store.Add("big", 7, "image/png", [1, 2, 3, 4, 5]).Error);
        Assert.Equal("unsupported_content_type", store.Add("gif", 7, "image/gif", [1]).Error);
        Assert.Equal("empty_content", store.Add("empty", 7, "image/png", []).Error);
        Assert.Single(store.List());
        Assert.True(store.Remove(item.Id));
        Assert.Empty(store.List());
        Assert.False(store.Remove(item.Id));
    }

    /// <summary>
    /// 测试房间的参与者去重、多订阅独立 fan-out、历史与最后参与者离开后的关闭。
    /// - 目标：验证 Q-01/Q-08 的核心房间生命周期与广播语义。
    /// - 手段：alice 创建房间，alice 开两条 Pull 与一条 Push、bob 开一条 Pull；alice 通过 Push 发一条消息；逐步取消所有流。
    /// - 判断：alice 的两条 Pull 与 bob 的 Pull 都收到相同 seq 的消息；参与者按用户去重为 2；历史可读；最后一条流结束后房间与历史都不可见。
    /// </summary>
    /// <remarks>
    /// Tests participant de-duplication, independent fan-out, history, and closing after the last participant leaves.
    /// - Goal: verify the core Q-01/Q-08 room lifecycle and broadcast semantics.
    /// - Means: alice creates a room and opens two Pulls plus one Push; bob opens one Pull; alice sends via Push; all streams are then closed.
    /// - Verdict: all three Pulls receive the same seq; participants dedupe to 2; history is readable; after the last stream ends the room and history vanish.
    /// </remarks>
    [Fact]
    public async Task RoomBroker_FanOutAndLifecycle_Works()
    {
        await using var host = await TestHost.StartAsync(options =>
        {
            options.RoomSubscriberBufferCapacity = 4;
        });
        var services = host.App.Services;
        var users = services.GetRequiredService<UserStore>();
        var broker = services.GetRequiredService<RoomBroker>();
        var alice = users.FindByUsername("alice")!;
        var bob = users.FindByUsername("bob")!;

        var (room, error) = broker.CreateRoom("room-fanout", null, alice.Id);
        Assert.Null(error);
        Assert.NotNull(room);
        var aliceSub1 = broker.Subscribe(room!.RoomId, alice.Id);
        var aliceSub2 = broker.Subscribe(room.RoomId, alice.Id);
        var bobSub = broker.Subscribe(room.RoomId, bob.Id);
        Assert.NotNull(aliceSub1);
        Assert.NotNull(aliceSub2);
        Assert.NotNull(bobSub);
        Assert.Equal(2, broker.FindRoom(room.RoomId)!.ParticipantCount);

        var lease = broker.BeginPush(room.RoomId, alice.Id);
        Assert.NotNull(lease);
        var accepted = broker.AcceptMessage(lease!, alice.Id, "hello");
        Assert.True(accepted.Ok);
        Assert.Equal(1, accepted.Message!.Seq);
        Assert.Equal("Alice", accepted.Message.SenderName);
        foreach (var reader in new[] { aliceSub1!.Reader, aliceSub2!.Reader, bobSub!.Reader })
        {
            var message = await ReadOneAsync(reader);
            Assert.Equal(1, message.Seq);
            Assert.Equal("hello", message.Text);
        }
        var history = broker.GetHistory(room.RoomId, new HistoryPaging { Limit = 10, Order = "asc" });
        Assert.NotNull(history);
        Assert.Single(history!.Items);
        Assert.Equal(1, history.LatestSeq);

        Assert.True(broker.Unsubscribe(aliceSub1));
        Assert.True(broker.Unsubscribe(aliceSub2));
        Assert.True(broker.Unsubscribe(bobSub!));
        Assert.NotNull(broker.FindRoom(room.RoomId));
        Assert.True(broker.EndPush(lease!));
        lease!.Dispose();
        Assert.Null(broker.FindRoom(room.RoomId));
        Assert.Null(broker.GetHistory(room.RoomId, new HistoryPaging { Limit = 10 }));
        Assert.Null(broker.Subscribe(room.RoomId, alice.Id));
    }

    /// <summary>
    /// 测试慢消费者的有界缓冲满后被断开且不影响快消费者。
    /// - 目标：验证 Q-08 的“每个订阅流有界缓冲、满则断开该订阅者”及不阻塞发布者。
    /// - 手段：缓冲容量设为 1；bob 订阅后不读取，alice 订阅并持续读取；alice 的 Push 连发两条消息。
    /// - 判断：bob 的缓冲先收到第一条，第二条写入失败后 bob 被移除且参与者计数下降；快订阅者仍收到第二条；bob 读取端最终抛出 SlowConsumerException。
    /// </summary>
    /// <remarks>
    /// Tests that a slow subscriber is dropped when its bounded buffer fills, without blocking others.
    /// - Goal: verify Q-08 bounded per-subscription buffers and non-blocking fan-out.
    /// - Means: capacity 1; bob subscribes and never reads, while alice subscribes and reads; alice pushes two messages.
    /// - Verdict: bob buffers message 1, is removed when message 2 cannot be written, and the fast subscriber still gets message 2; bob's reader ends with SlowConsumerException.
    /// </remarks>
    [Fact]
    public async Task RoomBroker_SlowConsumerDropped_WithoutBlocking()
    {
        await using var host = await TestHost.StartAsync(options =>
        {
            options.RoomSubscriberBufferCapacity = 1;
        });
        var services = host.App.Services;
        var users = services.GetRequiredService<UserStore>();
        var broker = services.GetRequiredService<RoomBroker>();
        var alice = users.FindByUsername("alice")!;
        var bob = users.FindByUsername("bob")!;
        var room = broker.CreateRoom("room-slow", null, alice.Id).Room!;
        var slow = broker.Subscribe(room.RoomId, bob.Id)!;
        var fast = broker.Subscribe(room.RoomId, alice.Id)!;
        var lease = broker.BeginPush(room.RoomId, alice.Id)!;

        Assert.True(broker.AcceptMessage(lease, alice.Id, "one").Ok);
        var first = await ReadOneAsync(fast.Reader);
        Assert.Equal(1, first.Seq);
        Assert.True(broker.AcceptMessage(lease, alice.Id, "two").Ok);
        var second = await ReadOneAsync(fast.Reader);
        Assert.Equal(2, second.Seq);

        Assert.Equal(1, broker.FindRoom(room.RoomId)!.ParticipantCount);
        var drained = new List<MessageDto>();
        var exception = await Record.ExceptionAsync(async () =>
        {
            while (await slow.Reader.WaitToReadAsync())
            {
                while (slow.Reader.TryRead(out var message))
                {
                    drained.Add(message);
                }
            }
        });
        Assert.IsType<SlowConsumerException>(exception);
        Assert.Single(drained);
        Assert.Equal(1, drained[0].Seq);

        Assert.True(broker.Unsubscribe(fast));
        Assert.True(broker.EndPush(lease));
        lease.Dispose();
        Assert.Null(broker.FindRoom(room.RoomId));
    }

    /// <summary>
    /// 测试并发 Push 下消息 seq 唯一、历史有序。
    /// - 目标：验证房间内序号分配与历史追加在同一临界区下保持一致性。
    /// - 手段：alice 持有 64 条独立 Push 租约，Task.Run 并发调用 AcceptMessage。
    /// - 判断：64 条都成功、seq 恰为 1..64、历史顺序与 seq 一致；所有租约结束后房间关闭。
    /// </summary>
    /// <remarks>
    /// Tests unique per-room sequence numbers and history ordering under concurrent pushes.
    /// - Goal: verify sequence allocation and history append remain consistent under concurrency.
    /// - Means: alice holds 64 independent Push leases and calls AcceptMessage concurrently via Task.Run.
    /// - Verdict: all 64 succeed, seq is exactly 1..64, history is ordered, and the room closes after all leases end.
    /// </remarks>
    [Fact]
    public async Task RoomBroker_ConcurrentPushes_AssignUniqueSeqAndOrder()
    {
        await using var host = await TestHost.StartAsync(options =>
        {
            options.MaxMessageLength = 8;
        });
        var services = host.App.Services;
        var users = services.GetRequiredService<UserStore>();
        var broker = services.GetRequiredService<RoomBroker>();
        var alice = users.FindByUsername("alice")!;
        var room = broker.CreateRoom("room-concurrent", null, alice.Id).Room!;
        var leases = Enumerable.Range(0, 64)
            .Select(_ => broker.BeginPush(room.RoomId, alice.Id)!)
            .ToList();

        var results = await Task.WhenAll(
            leases.Select(lease => Task.Run(() => broker.AcceptMessage(lease, alice.Id, "m"))));

        Assert.All(results, result => Assert.True(result.Ok));
        var sequences = results.Select(result => result.Message!.Seq).OrderBy(seq => seq).ToList();
        Assert.Equal(Enumerable.Range(1, 64).Select(i => (long)i).ToList(), sequences);
        var history = broker.GetHistory(room.RoomId, new HistoryPaging { Limit = 1000, Order = "asc" })!;
        Assert.Equal(64, history.Items.Count);
        Assert.Equal(sequences, history.Items.Select(message => message.Seq).ToList());

        foreach (var lease in leases)
        {
            Assert.True(broker.EndPush(lease));
            lease.Dispose();
        }
        Assert.Null(broker.FindRoom(room.RoomId));
    }

    /// <summary>
    /// 测试最后参与者离开与新订阅并发的原子性。
    /// - 目标：验证 Q-01 的“移除最后一名参与者后的原子判定；竞态中新流若已建立则取消关闭，否则新请求得到一致的 404”。
    /// - 手段：每次迭代创建房间并订阅 alice，用屏障同时触发“取消第一个订阅”和“alice 再订阅”；重复 100 次。
    /// - 判断：两个并发操作结束后，新订阅成功则房间仍在且参与者为 alice（去重后 1），再取消即可关闭；新订阅失败则房间必须已经不存在；不出现不一致状态。
    /// </summary>
    /// <remarks>
    /// Tests the atomicity of the last participant leaving while a new subscription races in.
    /// - Goal: verify Q-01's atomic decision after the last participant leaves (new stream established cancels close, otherwise a consistent 404).
    /// - Means: for each iteration create a room and subscribe alice, then release a barrier that concurrently unsubscribes the first stream and resubscribes as alice; repeat 100 times.
    /// - Verdict: after both operations, a successful resubscription means the room still exists with one deduped participant (alice) and can be closed by unsubscribing; a failed resubscription means the room must already be gone; no inconsistent state appears.
    /// </remarks>
    [Fact]
    public async Task RoomBroker_LastLeaveAndNewSubscriptionRace_IsAtomic()
    {
        var options = Options.Create(new ChatOptions { RoomSubscriberBufferCapacity = 2 });
        var users = new UserStore(options);
        var alice = users.FindByUsername("alice")!;
        var broker = new RoomBroker(
            options,
            new ChatMetrics(),
            NullLogger<RoomBroker>.Instance,
            users);

        for (var i = 0; i < 100; i++)
        {
            var room = broker.CreateRoom($"race-{i}", null, alice.Id).Room!;
            var first = broker.Subscribe(room.RoomId, alice.Id)!;
            var barrier = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var subscribeTask = Task.Run(() =>
            {
                barrier.Task.GetAwaiter().GetResult();
                return broker.Subscribe(room.RoomId, alice.Id);
            });
            var unsubscribeTask = Task.Run(() =>
            {
                barrier.Task.GetAwaiter().GetResult();
                return broker.Unsubscribe(first);
            });
            barrier.SetResult();
            await Task.WhenAll(subscribeTask, unsubscribeTask);

            var second = await subscribeTask;
            var roomAfter = broker.FindRoom(room.RoomId);
            if (second is null)
            {
                Assert.Null(roomAfter);
            }
            else
            {
                Assert.NotNull(roomAfter);
                Assert.Equal(1, roomAfter!.ParticipantCount);
                Assert.True(broker.Unsubscribe(second));
                Assert.Null(broker.FindRoom(room.RoomId));
            }
        }
    }

    /// <summary>
    /// 测试会话撤销与过期会触发令牌取消和撤销回调。
    /// - 目标：验证 SessionRegistry 同时承担服务端会话失效、流终止与后台过期扫描。
    /// - 手段：会话寿命设为 250ms、扫描周期 30ms；第一会话手动撤销并注册回调，第二会话等待后台过期。
    /// - 判断：手动撤销立即调用回调；第二会话在超时前由扫描或读取触发撤销并调用回调；两者随后 TryGetActive 均为 false。
    /// </summary>
    /// <remarks>
    /// Tests that revocation and expiry cancel tokens and invoke registered callbacks.
    /// - Goal: verify SessionRegistry drives server-side invalidation, stream termination, and background expiry sweep.
    /// - Means: lifetime 250ms and sweep 30ms; revoke session one manually with a callback; let session two expire in the background.
    /// - Verdict: the first callback fires immediately; the second fires before timeout via sweep/read; TryGetActive is false for both afterwards.
    /// </remarks>
    [Fact]
    public async Task SessionRegistry_RevocationAndExpiry_InvokeCallbacks()
    {
        await using var host = await TestHost.StartAsync(options =>
        {
            options.SessionLifetime = TimeSpan.FromMilliseconds(250);
            options.SessionSweepInterval = TimeSpan.FromMilliseconds(30);
        });
        var sessions = host.App.Services.GetRequiredService<SessionRegistry>();
        var metrics = host.App.Services.GetRequiredService<ChatMetrics>();
        var revoked = 0;
        var first = sessions.Create(1);
        using (first.RegisterCallback(() => Interlocked.Increment(ref revoked)))
        {
            Assert.True(sessions.TryGetActive(first.Id, out _));
            Assert.True(sessions.Revoke(first.Id, "test"));
        }
        Assert.Equal(1, revoked);
        Assert.False(sessions.TryGetActive(first.Id, out _));
        Assert.True(first.Token.IsCancellationRequested);

        var second = sessions.Create(2);
        var expired = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using (second.RegisterCallback(() => expired.TrySetResult()))
        {
            await expired.Task.WaitAsync(TimeSpan.FromSeconds(3));
        }
        Assert.False(sessions.TryGetActive(second.Id, out _));
        Assert.True(second.Token.IsCancellationRequested);
        Assert.True(metrics.Get(ChatEventTypes.SessionRevoked) >= 2);
    }

    private static async Task<MessageDto> ReadOneAsync(ChannelReader<MessageDto> reader)
    {
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        Assert.True(await reader.WaitToReadAsync(timeout.Token));
        Assert.True(reader.TryRead(out var message));
        return message!;
    }
}
