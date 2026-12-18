//! 段到段的搬运原语：定长体、后缀流、丢弃体、读到 EOF。
//!
//! 这些函数只依赖 [`abs_buff`] 的段接口，不依赖 smux 的具体类型；客户端与服务端
//! 共用。错误用 [`CopyError`] 表达，由调用方映射成「请求体 / 回复体 / 后缀」的具体
//! 协议错误。
//!
//! # `copy_`: segment-to-segment body copy primitives
//!
//! These helpers depend only on the `abs_buff` segment interfaces. The client and the
//! server share them; callers map [`CopyError`] into request / response / suffix
//! protocol errors.

use alloc::string::ToString;

use abs_buff::{
    Demand, TrBuffRead, TrBuffTryRead, TrBuffTryWrite, TrBuffWrite,
    buffer::{TrConsumerState, TrProducerState, TrSegmMut, TrSegmRef, TrSegmView},
    error::{ReadErrTag, TrTaggedError, WriteErrTag},
    pipelining::{PipeJoin, PipeJoinIoResult},
};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use anylr::{SomeOf, some_of::SomeLR};
use gen_mcf2::gen_may_cancel_future;
use mptp_wire::limited::LimitedWriter;

use crate::{
    error_::ProtocolError,
    x_deps::{abs_buff, abs_cancel, anylr, gen_mcf2, mptp_wire},
};

/// 搬运过程中的局部错误；调用方负责映射到方向性的协议错误。
#[derive(Debug)]
pub(crate) enum CopyError {
    /// 调用方取消。
    Cancelled,

    /// 源在搬够声明长度之前结束。
    Truncated {
        /// 声明的长度。
        declared: usize,
        /// 已搬走的字节数。
        read: usize,
    },

    /// 读源失败。
    Read {
        /// 底层错误的文本描述。
        detail: alloc::string::String,
    },

    /// 写目标失败。
    Write {
        /// 底层错误的文本描述。
        detail: alloc::string::String,
    },

    /// 源或目标让出的段是空的，无法推进。
    EmptySegment,
}

/// 把 `SomeOf` 的左值优先语义转成 `Result`，避免在库代码里使用 `expect`。
fn pick_left_<L, R>(value: SomeOf<L, R>) -> Result<L, R> {
    match value.into_inner() {
        SomeLR::Left(left) | SomeLR::Both(left, _) => Result::Ok(left),
        SomeLR::Right(right) => Result::Err(right),
    }
}

/// 为没有报告 [`TrConsumerState`] 的源提供「可读、未关闭」的默认状态。
///
/// `TrConsumerState` 的默认实现返回 `None`；[`PipeJoin`] 会把它当成「已排空」直接
/// 结束。旧搬运循环不依赖状态、一直读到 `Closing`，因此这里在状态缺失时补一个可继续
/// 的状态，保持两者语义一致。
struct StatefulRead_<'a, R> {
    /// 被包装的读端。
    inner_: &'a mut R,
}

impl<R> TrBuffTryRead<u8> for StatefulRead_<'_, R>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    type SegmRef<'f>
        = <R as TrBuffTryRead<u8>>::SegmRef<'f>
    where
        Self: 'f;

    type Err = <R as TrBuffTryRead<u8>>::Err;

    fn try_read<'f>(&'f mut self, demand: &Demand<usize>) -> SomeOf<Self::SegmRef<'f>, Self::Err> {
        <R as TrBuffTryRead<u8>>::try_read(&mut *self.inner_, demand)
    }
}

impl<R> TrBuffRead<u8> for StatefulRead_<'_, R>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    type ReadAsync<'f>
        = <R as TrBuffRead<u8>>::ReadAsync<'f>
    where
        Self: 'f;

    fn read_async<'f>(&'f mut self, demand: &'f Demand<usize>) -> Self::ReadAsync<'f> {
        <R as TrBuffRead<u8>>::read_async(&mut *self.inner_, demand)
    }
}

impl<R> TrConsumerState for StatefulRead_<'_, R>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    fn consumer_state(&self) -> Option<(usize, bool)> {
        self.inner_
            .consumer_state()
            .or(Option::Some((1usize, false)))
    }
}

/// 为没有报告 [`TrProducerState`] 的目标提供「可写、未关闭」的默认状态。
///
/// 与 [`StatefulRead_`] 对称；[`PipeJoin`] 在状态为 `None` 时会判为目标不可写，旧循环
/// 则直接调用 `write_async`，这里补默认状态以保持一致。
struct StatefulWrite_<'a, W> {
    /// 被包装的写端。
    inner_: &'a mut W,
}

impl<W> TrBuffTryWrite<u8> for StatefulWrite_<'_, W>
where
    W: TrBuffWrite<u8> + TrProducerState,
{
    type SegmMut<'f>
        = <W as TrBuffTryWrite<u8>>::SegmMut<'f>
    where
        Self: 'f;

    type Err = <W as TrBuffTryWrite<u8>>::Err;

    fn try_write<'f>(&'f mut self, demand: &Demand<usize>) -> SomeOf<Self::SegmMut<'f>, Self::Err> {
        <W as TrBuffTryWrite<u8>>::try_write(&mut *self.inner_, demand)
    }
}

impl<W> TrBuffWrite<u8> for StatefulWrite_<'_, W>
where
    W: TrBuffWrite<u8> + TrProducerState,
{
    type WriteAsync<'f>
        = <W as TrBuffWrite<u8>>::WriteAsync<'f>
    where
        Self: 'f;

    fn write_async<'f>(&'f mut self, demand: &'f Demand<usize>) -> Self::WriteAsync<'f> {
        <W as TrBuffWrite<u8>>::write_async(&mut *self.inner_, demand)
    }
}

impl<W> TrProducerState for StatefulWrite_<'_, W>
where
    W: TrBuffWrite<u8> + TrProducerState,
{
    fn producer_state(&self) -> Option<(usize, bool)> {
        self.inner_
            .producer_state()
            .or(Option::Some((1usize, false)))
    }
}

/// 定长搬运：只搬 `size` 字节。
///
/// 目标被套成 [`LimitedWriter`]：额度一旦用尽，多写的字节会被挡下，而不是溢到后续
/// 报文的位置上。源在搬完之前结束是**截断**——头里声明的长度必须被如实满足。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(CopySized, pub(crate), new(pub(crate)))]
pub(crate) async fn copy_sized_async_<'f, R, W, K>(
    src: &'f mut R,
    dst: &'f mut W,
    size: usize,
    cancel: K,
) -> Result<usize, CopyError>
where
    R: TrBuffRead<u8> + TrConsumerState,
    W: TrBuffWrite<u8> + TrProducerState,
    K: TrCancellationToken,
{
    let mut limited = LimitedWriter::new(dst, size);
    let mut total = 0usize;
    while total < size {
        if cancel.is_cancelled() {
            return Result::Err(CopyError::Cancelled);
        }
        let demand = Demand::no_more_than(size - total);
        let res = src
            .read_async(&demand)
            .may_cancel_with(cancel.child_token())
            .await;
        let segm = match pick_left_(res) {
            Result::Ok(segm) => segm,
            Result::Err(err) => {
                if matches!(err.err_tag(), ReadErrTag::Closing) {
                    return Result::Err(CopyError::Truncated {
                        declared: size,
                        read: total,
                    });
                }
                return Result::Err(CopyError::Read {
                    detail: err.to_string(),
                });
            }
        };
        let want = segm
            .iter_slices()
            .into_iter()
            .map(<[u8]>::len)
            .sum::<usize>();
        if want == 0usize {
            return Result::Err(CopyError::EmptySegment);
        }

        let write_demand = Demand::no_more_than(want);
        let wres = limited
            .write_async(&write_demand)
            .may_cancel_with(cancel.child_token())
            .await;
        let target = match pick_left_(wres) {
            Result::Ok(target) => target,
            Result::Err(err) => {
                return Result::Err(CopyError::Write {
                    detail: err.to_string(),
                });
            }
        };
        // 逐个连续片搬运：`move_items_to_segm` 只接受具体 `SegmMut`，而两端的
        // 外层段都是 GAT 投影。目标段在块结束时 drop，写入量随之结算。
        let moved = {
            let mut source = segm;
            let mut target = target;
            let mut moved = 0usize;
            while let Option::Some(mut src_child) = source.first_segm_ref() {
                let Option::Some(mut dst_child) = target.first_segm_mut() else {
                    break;
                };
                let step = src_child.move_items_to_segm(&mut dst_child);
                if step == 0usize {
                    break;
                }
                moved += step;
            }
            moved
        };
        if moved == 0usize {
            return Result::Err(CopyError::EmptySegment);
        }
        // 目标段在迭代结束时回收：写入量随之结算到 `LimitedWriter` 的额度上。
        total += moved;
    }
    Result::Ok(total)
}

/// 把源里的字节原样搬到目标，直到源结束（`Closing`）；返回搬走的字节数。
///
/// 搬运内核复用 [`abs_buff::pipelining::PipeJoin`]；本函数只负责预取消检查、
/// [`CopyError`] 错误映射，以及 `TrConsumerState` / `TrProducerState` 缺失时的状态回退。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(CopyAll, pub(crate), new(pub(crate)))]
pub(crate) async fn copy_all_async_<'f, R, W, K>(
    src: &'f mut R,
    dst: &'f mut W,
    cancel: K,
) -> Result<usize, CopyError>
where
    R: TrBuffRead<u8> + TrConsumerState,
    W: TrBuffWrite<u8> + TrProducerState,
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return Result::Err(CopyError::Cancelled);
    }
    // 复用 `abs_buff` 的读→写搬运内核；这里只负责 `CopyError` 映射与状态缺失回退。
    let mut src = StatefulRead_ { inner_: src };
    let mut dst = StatefulWrite_ { inner_: dst };
    let outcome = {
        let mut join = PipeJoin::new(&mut dst, &mut src);
        join.pipe_async().may_cancel_with(cancel).await
    };
    match outcome {
        PipeJoinIoResult::RxDrained(count) => Result::Ok(count),
        PipeJoinIoResult::NoOps => Result::Ok(0usize),
        PipeJoinIoResult::RxErr { count, err } => {
            let tag = err.err_tag();
            if matches!(tag, ReadErrTag::Closing) {
                Result::Ok(count)
            } else if matches!(tag, ReadErrTag::Cancelled) {
                Result::Err(CopyError::Cancelled)
            } else {
                Result::Err(CopyError::Read {
                    detail: err.to_string(),
                })
            }
        }
        PipeJoinIoResult::TxErr { err, .. } => {
            if matches!(err.err_tag(), WriteErrTag::Cancelled) {
                Result::Err(CopyError::Cancelled)
            } else {
                Result::Err(CopyError::Write {
                    detail: err.to_string(),
                })
            }
        }
        PipeJoinIoResult::TxBlocked(count) => {
            // 目标在检查点已满/关闭；若源此刻也已排空，则旧循环会先读到 `Closing`
            // 并成功返回，这里保持一致。其余情况仍按写失败处理。
            if matches!(src.inner_.consumer_state(), Option::Some((0usize, true))) {
                Result::Ok(count)
            } else {
                Result::Err(CopyError::Write {
                    detail: alloc::format!("目标写端已关闭或不可写（已搬运 {count} 字节）"),
                })
            }
        }
        PipeJoinIoResult::SizeLimit(count) => Result::Err(CopyError::Write {
            detail: alloc::format!("搬运长度达到上限（已搬运 {count} 字节）"),
        }),
    }
}

/// 读完一个读口的剩余内容并丢弃，返回丢弃的字节数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(DrainToEnd, pub(crate), new(pub(crate)))]
pub(crate) async fn drain_to_end_async_<'f, TyRx, TyTok>(
    reader: &'f mut TyRx,
    cancel: TyTok,
) -> Result<usize, ProtocolError>
where
    TyRx: TrBuffRead<u8>,
    TyTok: TrCancellationToken,
{
    let mut dropped = 0usize;
    let demand = Demand::no_more_than(4096usize);
    // 借出的段必须**真正搬走**才会推进消费量；只 `iter_slices()` 看一眼就 drop
    // 会把同一段永远读回来（空转）。收尾时数据已经没人要，搬进栈上暂存再丢弃。
    let mut sink = [core::mem::MaybeUninit::<u8>::uninit(); 4096usize];
    loop {
        if cancel.is_cancelled() {
            return Result::Err(ProtocolError::DrainBody {
                detail: "调用方取消".into(),
            });
        }
        let some_of = reader
            .read_async(&demand)
            .may_cancel_with(cancel.child_token())
            .await;
        match some_of.into_inner() {
            SomeLR::Left(mut segm) | SomeLR::Both(mut segm, _) => {
                while segm.least_count() > 0usize {
                    let moved = segm.move_items_to(&mut sink[..]);
                    if moved == 0usize {
                        break;
                    }
                    dropped += moved;
                }
            }
            SomeLR::Right(err) => {
                if matches!(err.err_tag(), ReadErrTag::Closing) {
                    return Result::Ok(dropped);
                }
                return Result::Err(ProtocolError::DrainBody {
                    detail: err.to_string(),
                });
            }
        }
    }
}

/// 读到对端关闭为止，顺带丢弃途中收到的多余字节。
#[cfg(feature = "server")]
///
/// 收尾阶段的任何读错误都**不**上报：这一步的职责是「把这条子流读干净」，而它失败
/// 与否已经不影响本端要发的响应。取消时也直接返回已丢弃的字节数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(DrainToEof, pub(crate), new(pub(crate)))]
pub(crate) async fn drain_to_eof_async_<'f, TyRx, TyTok>(rx: &'f mut TyRx, cancel: TyTok) -> usize
where
    TyRx: TrBuffRead<u8>,
    TyTok: TrCancellationToken,
{
    use core::mem::MaybeUninit;

    let mut dropped = 0usize;
    let demand = Demand::no_more_than(4096usize);
    // 借出的段必须**真正搬走**才会推进消费量；只 `iter_slices()` 看一眼就 drop
    // 会把同一段永远读回来（空转）。收尾时数据已经没人要，搬进栈上暂存再丢弃。
    let mut sink = [MaybeUninit::<u8>::uninit(); 4096usize];
    loop {
        if cancel.is_cancelled() {
            return dropped;
        }
        let some_of = rx
            .read_async(&demand)
            .may_cancel_with(cancel.child_token())
            .await;
        match some_of.into_inner() {
            SomeLR::Left(mut segm) | SomeLR::Both(mut segm, _) => {
                while segm.least_count() > 0usize {
                    // `&mut [MaybeUninit<u8>]` 本身就是 `IntoSegmMut` 目标。
                    let moved = segm.move_items_to(&mut sink[..]);
                    if moved == 0usize {
                        break;
                    }
                    dropped += moved;
                }
            }
            SomeLR::Right(_) => return dropped,
        }
    }
}

#[cfg(test)]
mod tests_ {
    use abs_cancel::NonCancellableToken;

    use super::*;

    /// 测试定长搬运恰好搬走声明字节数。
    /// Test that sized copy moves exactly the declared number of bytes.
    ///
    /// - 手段：源 4 字节、目标 8 字节，调用 `copy_sized_async_(4)`。
    /// - 判断：返回 4，目标前 4 字节与源一致。
    ///
    /// - Means: a 4-byte source and an 8-byte destination; call `copy_sized_async_(4)`.
    /// - Verdict: it returns 4 and the first four destination bytes equal the source.
    #[tokio::test]
    async fn copy_sized_moves_exact_bytes_() {
        let src_bytes = [1u8, 2, 3, 4];
        let mut src = abs_buff::SliceBuffRead::new(&src_bytes[..]);
        let mut dst_buf = [0u8; 8];
        let mut dst = abs_buff::SliceBuffWrite::new(&mut dst_buf[..]);

        let moved = copy_sized_async_(&mut src, &mut dst, 4usize, NonCancellableToken::new())
            .await
            .expect("定长搬运应当成功");
        assert_eq!(moved, 4usize);
        assert_eq!(&dst_buf[..4], &src_bytes);
    }

    /// 测试源提前结束时定长搬运报截断。
    /// Test that a source ending early makes sized copy report truncation.
    ///
    /// - 手段：源只有 2 字节，声明 4 字节。
    /// - 判断：返回 `CopyError::Truncated { declared: 4, read: 2 }`。
    ///
    /// - Means: a 2-byte source with a declared size of 4.
    /// - Verdict: it returns `CopyError::Truncated { declared: 4, read: 2 }`.
    #[tokio::test]
    async fn copy_sized_reports_truncation_() {
        let src_bytes = [1u8, 2];
        let mut src = abs_buff::SliceBuffRead::new(&src_bytes[..]);
        let mut dst_buf = [0u8; 8];
        let mut dst = abs_buff::SliceBuffWrite::new(&mut dst_buf[..]);

        let err = copy_sized_async_(&mut src, &mut dst, 4usize, NonCancellableToken::new())
            .await
            .expect_err("源不足应当报截断");
        assert!(matches!(
            err,
            CopyError::Truncated {
                declared: 4usize,
                read: 2usize
            }
        ));
    }

    /// 测试后缀搬运读到源结束为止。
    /// Test that suffix copy moves everything until the source ends.
    ///
    /// - 手段：源 3 字节、目标 8 字节，调用 `copy_all_async_`。
    /// - 判断：返回 3，目标前 3 字节与源一致。
    ///
    /// - Means: a 3-byte source and an 8-byte destination; call `copy_all_async_`.
    /// - Verdict: it returns 3 and the first three destination bytes equal the source.
    #[tokio::test]
    async fn copy_all_moves_until_source_end_() {
        let src_bytes = [9u8, 8, 7];
        let mut src = abs_buff::SliceBuffRead::new(&src_bytes[..]);
        let mut dst_buf = [0u8; 8];
        let mut dst = abs_buff::SliceBuffWrite::new(&mut dst_buf[..]);

        let moved = copy_all_async_(&mut src, &mut dst, NonCancellableToken::new())
            .await
            .expect("后缀搬运应当成功");
        assert_eq!(moved, 3usize);
        assert_eq!(&dst_buf[..3], &src_bytes);
    }

    /// 目标恰好装满时 `copy_all_async_` 仍以源结束为准成功返回。
    /// Test that `copy_all_async_` succeeds with a full destination when the source has
    /// also ended.
    ///
    /// - 手段：源与目标各 3 字节，调用 `copy_all_async_`。
    /// - 判断：返回 `Ok(3)`，目标内容与源一致。
    ///
    /// - Means: a 3-byte source and a 3-byte destination; call `copy_all_async_`.
    /// - Verdict: it returns `Ok(3)` and the destination equals the source.
    #[tokio::test]
    async fn copy_all_exact_fit_() {
        let src_bytes = [4u8, 5, 6];
        let mut src = abs_buff::SliceBuffRead::new(&src_bytes[..]);
        let mut dst_buf = [0u8; 3];
        let mut dst = abs_buff::SliceBuffWrite::new(&mut dst_buf[..]);
        let moved = copy_all_async_(&mut src, &mut dst, NonCancellableToken::new())
            .await
            .expect("恰好装满的目标也应成功");
        assert_eq!(moved, 3usize);
        assert_eq!(&dst_buf, &src_bytes);
    }

    /// 源与目标都没有报告 `TrConsumerState`/`TrProducerState` 时仍按旧行为搬完。
    /// Test that sources and destinations without `TrConsumerState`/`TrProducerState`
    /// still copy to the end like the old loop.
    ///
    /// - 手段：用默认状态实现（返回 `None`）的 `NoStateRead_` / `NoStateWrite_` 包装
    ///   `SliceBuffRead` / `SliceBuffWrite`，调用 `copy_all_async_`。
    /// - 判断：返回 `Ok(4)`，目标前 4 字节与源一致。
    ///
    /// - Means: wrap `SliceBuffRead`/`SliceBuffWrite` in `NoStateRead_`/`NoStateWrite_`
    ///   whose state methods use the default `None`, then call `copy_all_async_`.
    /// - Verdict: it returns `Ok(4)` and the first four destination bytes equal the source.
    #[tokio::test]
    async fn copy_all_handles_missing_state_() {
        let src_bytes = [1u8, 2, 3, 4];
        let mut src = NoStateRead_ {
            inner_: abs_buff::SliceBuffRead::new(&src_bytes[..]),
        };
        let mut dst_buf = [0u8; 4];
        let mut dst = NoStateWrite_ {
            inner_: abs_buff::SliceBuffWrite::new(&mut dst_buf[..]),
        };
        let moved = copy_all_async_(&mut src, &mut dst, NonCancellableToken::new())
            .await
            .expect("状态缺失时仍应按源结束搬完");
        assert_eq!(moved, 4usize);
        assert_eq!(&dst_buf, &src_bytes);
    }

    /// 已取消的令牌在搬运开始前直接返回 `CopyError::Cancelled`。
    /// Test that an already-cancelled token returns `CopyError::Cancelled` before copying.
    ///
    /// - 手段：用 `CancelledToken` 调用 `copy_all_async_`。
    /// - 判断：返回 `Err(CopyError::Cancelled)`，目标保持为空。
    ///
    /// - Means: call `copy_all_async_` with a `CancelledToken`.
    /// - Verdict: it returns `Err(CopyError::Cancelled)` and the destination stays empty.
    #[tokio::test]
    async fn copy_all_cancelled_before_start_() {
        let src_bytes = [1u8, 2, 3];
        let mut src = abs_buff::SliceBuffRead::new(&src_bytes[..]);
        let mut dst_buf = [0u8; 8];
        let mut dst = abs_buff::SliceBuffWrite::new(&mut dst_buf[..]);
        let result = copy_all_async_(&mut src, &mut dst, abs_cancel::CancelledToken::new()).await;
        assert!(matches!(result, Result::Err(CopyError::Cancelled)));
        assert_eq!(dst_buf, [0u8; 8]);
    }

    /// 测试用包装：把 `SliceBuffRead` 的状态隐藏为默认 `None`。
    struct NoStateRead_<'a> {
        /// 被包装的读端。
        inner_: abs_buff::SliceBuffRead<'a, u8>,
    }

    impl<'a> TrBuffTryRead<u8> for NoStateRead_<'a> {
        type SegmRef<'f>
            = <abs_buff::SliceBuffRead<'a, u8> as TrBuffTryRead<u8>>::SegmRef<'f>
        where
            Self: 'f;

        type Err = <abs_buff::SliceBuffRead<'a, u8> as TrBuffTryRead<u8>>::Err;

        fn try_read<'f>(
            &'f mut self,
            demand: &Demand<usize>,
        ) -> SomeOf<Self::SegmRef<'f>, Self::Err> {
            <abs_buff::SliceBuffRead<'a, u8> as TrBuffTryRead<u8>>::try_read(
                &mut self.inner_,
                demand,
            )
        }
    }

    impl<'a> TrBuffRead<u8> for NoStateRead_<'a> {
        type ReadAsync<'f>
            = <abs_buff::SliceBuffRead<'a, u8> as TrBuffRead<u8>>::ReadAsync<'f>
        where
            Self: 'f;

        fn read_async<'f>(&'f mut self, demand: &'f Demand<usize>) -> Self::ReadAsync<'f> {
            <abs_buff::SliceBuffRead<'a, u8> as TrBuffRead<u8>>::read_async(
                &mut self.inner_,
                demand,
            )
        }
    }

    impl TrConsumerState for NoStateRead_<'_> {}

    /// 测试用包装：把 `SliceBuffWrite` 的状态隐藏为默认 `None`。
    struct NoStateWrite_<'a> {
        /// 被包装的写端。
        inner_: abs_buff::SliceBuffWrite<'a, u8>,
    }

    impl<'a> TrBuffTryWrite<u8> for NoStateWrite_<'a> {
        type SegmMut<'f>
            = <abs_buff::SliceBuffWrite<'a, u8> as TrBuffTryWrite<u8>>::SegmMut<'f>
        where
            Self: 'f;

        type Err = <abs_buff::SliceBuffWrite<'a, u8> as TrBuffTryWrite<u8>>::Err;

        fn try_write<'f>(
            &'f mut self,
            demand: &Demand<usize>,
        ) -> SomeOf<Self::SegmMut<'f>, Self::Err> {
            <abs_buff::SliceBuffWrite<'a, u8> as TrBuffTryWrite<u8>>::try_write(
                &mut self.inner_,
                demand,
            )
        }
    }

    impl<'a> TrBuffWrite<u8> for NoStateWrite_<'a> {
        type WriteAsync<'f>
            = <abs_buff::SliceBuffWrite<'a, u8> as TrBuffWrite<u8>>::WriteAsync<'f>
        where
            Self: 'f;

        fn write_async<'f>(&'f mut self, demand: &'f Demand<usize>) -> Self::WriteAsync<'f> {
            <abs_buff::SliceBuffWrite<'a, u8> as TrBuffWrite<u8>>::write_async(
                &mut self.inner_,
                demand,
            )
        }
    }

    impl TrProducerState for NoStateWrite_<'_> {}

    /// 测试 drain 能读完小于 4096 字节的分块体与定长体，而不是因需求交集为空报错或提前结束。
    /// Test that draining reads small chunked and sized bodies instead of failing or
    /// stopping early because the narrowed demand is empty.
    ///
    /// - 手段：构造一个含 5 字节块的 `ChunkedReader` 与额度为 5 的 `LimitedReader`，分别调用
    ///   `drain_to_end_async_`。
    /// - 判断：两者都返回 `Ok(5)`；修复前前者报 `Unsatisfied`，后者因 `Exhausted` 提前返回 0。
    ///
    /// - Means: build a 5-byte-chunk `ChunkedReader` and a 5-byte `LimitedReader` and call
    ///   `drain_to_end_async_` on each.
    /// - Verdict: both return `Ok(5)`; before the fix the former returned `Unsatisfied` and
    ///   the latter stopped early with `Exhausted` (0 bytes).
    #[tokio::test]
    async fn drain_reads_small_body_() {
        let frame = [0u8, 5u8, b'h', b'e', b'l', b'l', b'o', 0u8, 0u8];
        let mut chunked_src = abs_buff::SliceBuffRead::new(&frame[..]);
        let mut chunked = mptp_wire::chunked::ChunkedReader::new(&mut chunked_src);
        let dropped = drain_to_end_async_(&mut chunked, NonCancellableToken::new())
            .await
            .expect("小分块体应能读完");
        assert_eq!(dropped, 5usize);

        let sized_bytes = b"hello";
        let mut sized_src = abs_buff::SliceBuffRead::new(&sized_bytes[..]);
        let mut limited = mptp_wire::limited::LimitedReader::new(&mut sized_src, 5usize);
        let dropped = drain_to_end_async_(&mut limited, NonCancellableToken::new())
            .await
            .expect("小定长体应能读完");
        assert_eq!(dropped, 5usize);
    }
}
