//! 请求体捕获适配器：转发读源，同时把已读出的字节记录到客户端缓冲区。
//!
//! 适配器不改变读源“按需借段”的语义：只有外层请求体搬运真正索取数据时才读取底层
//! 读源；读出的字节先复制进捕获缓冲区，再把同一批字节交给外层。段被消费后，捕获
//! 缓冲区里的消费偏移随之推进，因此调用者可以区分“已读入”与“已真正发送”。
//!
//! # `capture_`: a request-body capturing reader adapter
//!
//! The adapter forwards a reader while recording the bytes it yields into a client-owned
//! buffer. It keeps the segment-pull semantics: the underlying reader is only read when
//! the outer body pipeline asks for data. The consumed offset advances as the borrowed
//! segment is consumed, so callers can distinguish bytes read ahead from bytes actually
//! sent.

use alloc::vec::Vec;
use core::{alloc::AllocatorClone, mem::MaybeUninit, pin::Pin};

use abs_buff::{
    Demand, TrBuffRead, TrBuffTryRead,
    buffer::{SegmReclaim, SegmRef, TrConsumerState, TrSegmRef},
    x_deps::anylr::{SomeOf, some_of::SomeLR},
};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use gen_mcf2::gen_may_cancel_future;

use crate::x_deps::{abs_buff, abs_cancel, gen_mcf2};

/// 把底层读源读到的字节同时记录到 `buffer_` 的捕获读取器。
///
/// `consumed_` 由返回的段在回收时推进；它与 `buffer_.len()` 相等说明已读出的所有
/// 字节都被外层真正消费，可以按“完整捕获”重放。
pub(crate) struct CaptureReader_<'a, R, B>
where
    R: TrBuffRead<u8>,
    B: AllocatorClone,
{
    /// 被包装的底层读源。
    inner_: &'a mut R,

    /// 客户端拥有的捕获缓冲区。
    buffer_: &'a mut Vec<u8, B>,

    /// 已从捕获缓冲区被外层消费的字节数。
    consumed_: &'a mut usize,
}

impl<'a, R, B> CaptureReader_<'a, R, B>
where
    R: TrBuffRead<u8>,
    B: AllocatorClone,
{
    /// 构造捕获读取器。
    pub(crate) fn new_(
        inner: &'a mut R,
        buffer: &'a mut Vec<u8, B>,
        consumed: &'a mut usize,
    ) -> Self {
        CaptureReader_ {
            inner_: inner,
            buffer_: buffer,
            consumed_: consumed,
        }
    }

    /// 借出捕获缓冲区中尚未消费的段。
    fn pending_<'f>(&'f mut self, demand: &Demand<usize>) -> SegmRef<'f, u8, SegmReclaim<'f>> {
        let buffer: &Vec<u8, B> = &*self.buffer_;
        let consumed: &mut usize = &mut *self.consumed_;
        pending_segment_(buffer.as_slice(), consumed, demand)
    }
}

/// 记录底层段中的全部字节，再把底层段真正搬空以推进底层读源。
fn absorb_segment_<'s, B, S>(buffer: &mut Vec<u8, B>, mut segment: S)
where
    B: AllocatorClone,
    S: TrSegmRef<'s, u8>,
{
    for slice in segment.iter_slices() {
        buffer.extend_from_slice(slice);
    }
    let mut sink = [MaybeUninit::<u8>::uninit(); 1024usize];
    while segment.least_count() > 0usize {
        let moved = segment.move_items_to(&mut sink[..]);
        if moved == 0usize {
            break;
        }
    }
}

/// 由捕获缓冲区与消费偏移构造一个不超过 `demand` 上界的读段。
fn pending_segment_<'f>(
    buffer: &'f [u8],
    consumed: &'f mut usize,
    demand: &Demand<usize>,
) -> SegmRef<'f, u8, SegmReclaim<'f>> {
    let start = *consumed;
    let pending = buffer.len().saturating_sub(start);
    let max_len = if demand.is_empty() {
        0usize
    } else {
        demand.max().map_or(pending, |max| max.min(pending))
    };
    let end = start + max_len;
    let slice = &buffer[start..end];
    let reclaim = SegmReclaim::new(Pin::new(consumed));
    SegmRef::new(slice, reclaim)
}

impl<'a, R, B> TrBuffTryRead<u8> for CaptureReader_<'a, R, B>
where
    R: TrBuffRead<u8>,
    B: AllocatorClone,
{
    type SegmRef<'f>
        = SegmRef<'f, u8, SegmReclaim<'f>>
    where
        Self: 'f;

    type Err = R::Err;

    fn try_read<'f>(&'f mut self, demand: &Demand<usize>) -> SomeOf<Self::SegmRef<'f>, Self::Err> {
        if *self.consumed_ < self.buffer_.len() {
            return SomeOf::new_left(self.pending_(demand));
        }
        let inner_result = self.inner_.try_read(demand);
        let error = match inner_result.into_inner() {
            SomeLR::Left(segment) | SomeLR::Both(segment, _) => {
                absorb_segment_(&mut *self.buffer_, segment);
                Option::None
            }
            SomeLR::Right(error) => Option::Some(error),
        };
        if let Option::Some(error) = error {
            return SomeOf::new_right(error);
        }
        SomeOf::new_left(self.pending_(demand))
    }
}

impl<'a, R, B> TrBuffRead<u8> for CaptureReader_<'a, R, B>
where
    R: TrBuffRead<u8>,
    B: AllocatorClone,
{
    type ReadAsync<'f>
        = CaptureReadAsync<'a, 'f, 'f, R, B>
    where
        Self: 'f;

    fn read_async<'f>(&'f mut self, demand: &'f Demand<usize>) -> Self::ReadAsync<'f> {
        CaptureReadAsync::<'a, 'f, 'f, R, B>::new(self, demand)
    }
}

impl<R, B> TrConsumerState for CaptureReader_<'_, R, B>
where
    R: TrBuffRead<u8>,
    B: AllocatorClone,
{
    fn consumer_state(&self) -> Option<(usize, bool)> {
        // 捕获器可能已把底层段读入缓冲区但尚未被消费；这里不提供状态，让分块编码
        // 按目标容量与真实读关闭信号推进，避免把预读字节误判为“源已结束”。
        Option::None
    }
}

/// 捕获读取器的异步借段实现：先返回缓冲区中未消费的数据，否则读取底层读源。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(CaptureRead, pub(crate), new(pub(crate)))]
async fn capture_read_async_<'a, 'f, R, B, K>(
    reader: &'f mut CaptureReader_<'a, R, B>,
    demand: &'f Demand<usize>,
    cancel: K,
) -> SomeOf<SegmRef<'f, u8, SegmReclaim<'f>>, R::Err>
where
    R: TrBuffRead<u8>,
    B: AllocatorClone,
    K: TrCancellationToken + 'f,
    'a: 'f,
{
    if *reader.consumed_ < reader.buffer_.len() {
        return SomeOf::new_left(reader.pending_(demand));
    }
    let inner_result = reader
        .inner_
        .read_async(demand)
        .may_cancel_with(cancel.child_token())
        .await;
    let error = match inner_result.into_inner() {
        SomeLR::Left(segment) | SomeLR::Both(segment, _) => {
            absorb_segment_(&mut *reader.buffer_, segment);
            Option::None
        }
        SomeLR::Right(error) => Option::Some(error),
    };
    if let Option::Some(error) = error {
        return SomeOf::new_right(error);
    }
    SomeOf::new_left(reader.pending_(demand))
}

#[cfg(test)]
mod tests_ {
    use alloc::{alloc::Global, vec::Vec};
    use core::mem::MaybeUninit;

    use abs_buff::{Demand, SliceBuffRead};
    use abs_cancel::NonCancellableToken;

    use super::*;

    /// 读取所有底层字节并消费所有段，验证捕获缓冲区与发送量一致。
    /// Read and consume every underlying byte, verifying the capture buffer matches the
    /// sent amount.
    ///
    /// - 手段：用 `SliceBuffRead` 提供 `abcdef`，分两次借段并完整消费。
    /// - 判断：捕获缓冲区为 `abcdef`，消费偏移等于缓冲区长度。
    ///
    /// - Means: feed `abcdef` through `SliceBuffRead`, borrow and fully consume in two
    ///   rounds.
    /// - Verdict: the capture buffer is `abcdef` and the consumed offset equals its length.
    #[tokio::test]
    async fn captures_all_consumed_bytes_() {
        let data = b"abcdef";
        let mut inner = SliceBuffRead::new(&data[..]);
        let mut buffer: Vec<u8, Global> = Vec::new_in(Global);
        let mut consumed = 0usize;
        let mut reader = CaptureReader_::new_(&mut inner, &mut buffer, &mut consumed);

        for expected in [4usize, 2usize] {
            let demand = Demand::no_more_than(4usize);
            let mut segment = reader
                .read_async(&demand)
                .may_cancel_with(NonCancellableToken::new())
                .await
                .pick_left()
                .expect("应能从底层读到数据");
            assert_eq!(segment.least_count(), expected);
            let moved = segment.move_items_to(&mut [MaybeUninit::<u8>::uninit(); 8][..]);
            assert_eq!(moved, expected);
            drop(segment);
        }
        assert_eq!(reader.buffer_.as_slice(), data.as_slice());
        assert_eq!(*reader.consumed_, data.len());

        let demand = Demand::no_more_than(1usize);
        let result = reader
            .read_async(&demand)
            .may_cancel_with(NonCancellableToken::new())
            .await;
        assert!(
            result.pick_left().is_none(),
            "底层耗尽后应返回错误而不是更多数据"
        );
    }

    /// 测试只消费部分借出段时，未消费部分会留在捕获缓冲区并在下次借段返回。
    /// Test that a partially consumed segment leaves the remainder in the capture buffer
    /// and returns it on the next borrow.
    ///
    /// - 手段：底层提供 `abcdef`，第一次拿到 4 字节但只消费 2 字节，再借出下一段。
    /// - 判断：第二次借出的段是缓冲区中剩余的两个字节 `cd`，且底层尚未读到最后两个
    ///   字节；完整消费后底层总量仍为 `abcdef`。
    ///
    /// - Means: the source has `abcdef`; borrow 4 bytes but consume only 2, then borrow
    ///   again.
    /// - Verdict: the second segment is the buffered `cd`, the underlying source has not
    ///   yet yielded the final two bytes, and after full consumption the source total is
    ///   still `abcdef`.
    #[tokio::test]
    async fn partial_consumption_keeps_pending_bytes_() {
        let data = b"abcdef";
        let mut inner = SliceBuffRead::new(&data[..]);
        let mut buffer: Vec<u8, Global> = Vec::new_in(Global);
        let mut consumed = 0usize;
        let mut reader = CaptureReader_::new_(&mut inner, &mut buffer, &mut consumed);

        let demand = Demand::no_more_than(4usize);
        {
            let mut first = reader
                .read_async(&demand)
                .may_cancel_with(NonCancellableToken::new())
                .await
                .pick_left()
                .expect("第一段应可读");
            assert_eq!(first.least_count(), 4usize);
            let mut sink = [MaybeUninit::<u8>::uninit(); 2];
            assert_eq!(first.move_items_to(&mut sink[..]), 2usize);
        }
        assert_eq!(*reader.consumed_, 2usize);
        assert_eq!(reader.buffer_.as_slice(), b"abcd");

        let mut second = reader
            .read_async(&demand)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .pick_left()
            .expect("第二段应来自缓冲区");
        let mut pending = Vec::new();
        if let Option::Some(slice) = second.iter_slices() {
            pending.extend_from_slice(slice);
        }
        assert_eq!(pending.as_slice(), b"cd");
        let moved = second.move_items_to(&mut [MaybeUninit::<u8>::uninit(); 8][..]);
        assert_eq!(moved, 2usize);
        drop(second);
        assert_eq!(*reader.consumed_, 4usize);

        let mut third = reader
            .read_async(&demand)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .pick_left()
            .expect("第三段应来自底层剩余字节");
        let mut tail = Vec::new();
        if let Option::Some(slice) = third.iter_slices() {
            tail.extend_from_slice(slice);
        }
        assert_eq!(tail.as_slice(), b"ef");
        let moved = third.move_items_to(&mut [MaybeUninit::<u8>::uninit(); 8][..]);
        assert_eq!(moved, 2usize);
        drop(third);
        assert_eq!(*reader.consumed_, 6usize);
        assert_eq!(reader.buffer_.as_slice(), b"abcdef");
    }

    /// 测试同步 `try_read` 与异步路径共享同一捕获与消费状态。
    /// Test that synchronous `try_read` and the async path share the same capture and
    /// consumption state.
    ///
    /// - 手段：先用 `try_read` 取一段并完整消费，再用 `read_async` 取剩余数据。
    /// - 判断：两段拼接为原始数据，捕获缓冲区一致。
    ///
    /// - Means: take one segment through `try_read` and consume it fully, then take the
    ///   rest through `read_async`.
    /// - Verdict: the concatenated segments equal the source and the capture buffer
    ///   matches.
    #[tokio::test]
    async fn try_read_and_async_share_capture_state_() {
        let data = b"xyz";
        let mut inner = SliceBuffRead::new(&data[..]);
        let mut buffer: Vec<u8, Global> = Vec::new_in(Global);
        let mut consumed = 0usize;
        let mut reader = CaptureReader_::new_(&mut inner, &mut buffer, &mut consumed);

        let demand = Demand::no_more_than(2usize);
        let mut first = reader
            .try_read(&demand)
            .pick_left()
            .expect("同步读取应有数据");
        let mut out = Vec::new();
        if let Option::Some(slice) = first.iter_slices() {
            out.extend_from_slice(slice);
        }
        assert_eq!(
            first.move_items_to(&mut [MaybeUninit::<u8>::uninit(); 8][..]),
            2usize
        );
        drop(first);

        let mut second = reader
            .read_async(&demand)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .pick_left()
            .expect("异步读取应有剩余数据");
        if let Option::Some(slice) = second.iter_slices() {
            out.extend_from_slice(slice);
        }
        assert_eq!(
            second.move_items_to(&mut [MaybeUninit::<u8>::uninit(); 8][..]),
            1usize
        );
        drop(second);
        assert_eq!(out.as_slice(), b"xyz");
        assert_eq!(reader.buffer_.as_slice(), b"xyz");
        assert_eq!(*reader.consumed_, 3usize);
    }
}
