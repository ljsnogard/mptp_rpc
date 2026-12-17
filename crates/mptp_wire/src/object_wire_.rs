//! 内存内 MessagePack 对象的同步编解码辅助。
//!
//! 头值对象（Cookie / Set-Cookie / AuthToken / AuthChallenge）的载荷已经在内存里，
//! 编解码不涉及 IO。这里用 `SliceBuffRead` / `SliceBuffWrite` 驱动既有 denco 产品机，
//! 并在一个纯内存 future 上同步轮询；它不会等待外部事件，因此不会阻塞运行时。
//!
//! # `object_wire_`: synchronous codecs for in-memory objects
//!
//! Object payloads live in memory. These helpers drive the existing denco machines over
//! slice buffers; the poll loop only runs pure memory futures and never waits for IO.

use alloc::vec::Vec;
use core::{
    alloc::Allocator,
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

use crate::x_deps::abs_buff::{
    SliceBuffRead, SliceBuffWrite,
    buffer::{TrConsumerState, TrProducerState},
};
use abs_denco::{TrDecode, TrEncode, message::DecodeCtx};

use crate::{
    MessagingError,
    io_::{decode_value_async_, encode_value_async_, format_config_},
    x_deps::abs_cancel::NonCancellableToken,
};

/// 在一个纯内存 future 上同步轮询到完成。
pub(crate) fn block_on_ready_<F>(future: F) -> F::Output
where
    F: Future,
{
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return output,
            Poll::Pending => core::hint::spin_loop(),
        }
    }
}

/// 把一个 `TrEncode` 值编码进内存缓冲；`capacity` 必须是足够的上界。
pub(crate) fn encode_value_to_vec_<A, T>(
    value: &T,
    alloc: A,
    capacity: usize,
) -> Result<Vec<u8, A>, MessagingError>
where
    A: Allocator + Clone,
    T: TrEncode,
{
    encode_payload_to_vec_(alloc, capacity, |sink| {
        block_on_ready_(encode_value_async_(
            sink,
            value,
            NonCancellableToken::new(),
        ))
        .map(|_| ())
    })
}

/// 用给定的内存写端编码一个对象载荷；`capacity` 由调用方给出上界。
pub(crate) fn encode_payload_to_vec_<A, F>(
    alloc: A,
    capacity: usize,
    encode: F,
) -> Result<Vec<u8, A>, MessagingError>
where
    A: Allocator + Clone,
    F: FnOnce(&mut SliceBuffWrite<u8>) -> Result<(), MessagingError>,
{
    let mut buffer = Vec::with_capacity_in(capacity, alloc);
    buffer.resize(capacity, 0u8);
    let written = {
        let mut sink = SliceBuffWrite::new(buffer.as_mut_slice());
        encode(&mut sink)?;
        let left = sink.producer_state().map(|(left, _)| left).unwrap_or(0);
        capacity.saturating_sub(left)
    };
    buffer.truncate(written);
    Ok(buffer)
}

/// 从内存字节解码一个 `TrDecode` 值，并要求恰好消费完所有字节。
pub(crate) fn decode_value_from_bytes_<A, T>(
    bytes: &[u8],
    alloc: A,
) -> Result<T, MessagingError>
where
    A: Allocator + Clone,
    T: TrDecode<Alloc = A>,
{
    let mut source = SliceBuffRead::new(bytes);
    let value = block_on_ready_(decode_value_async_(
        &mut source,
        <T as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            alloc,
        )),
        NonCancellableToken::new(),
    ))?;
    if source.consumer_state().is_some_and(|(left, _)| left != 0usize) {
        return Err(MessagingError::Contract);
    }
    Ok(value)
}
