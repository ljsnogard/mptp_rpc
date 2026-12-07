//! 报文体读视图的具体组合：定长 / 分块二选一。
//!
//! [`TrMptpBuffRead`] 的抽象留在 `abs_mptp`；本模块提供**具体**的枚举，把
//! [`ChunkedReader`] 与 [`LimitedReader`] 装进同一个类型。

use abs_buff::{TrBuffRead, buffer::TrConsumerState};
use abs_mptp::messaging::content::TrMptpContRecv;

use crate::{
    chunked::ChunkedReader,
    limited::LimitedReader,
    x_deps::abs_buff,
};

/// 在 MPTP 协议中封装的两种读流，要么是定长，要么分块。
pub enum ContentRecv<'a, R>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    /// 分块视图。
    Chunked(ChunkedReader<'a, R>),

    /// 定长视图。
    Limited(LimitedReader<'a, R>),
}

impl<'a, R> TrMptpContRecv for ContentRecv<'a, R>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    type ChunkedRecv = ChunkedReader<'a, R>;
    type LimitedRecv = LimitedReader<'a, R>;

    fn try_into_chunked(self) -> Result<Self::ChunkedRecv, Self::LimitedRecv> {
        match self {
            Self::Chunked(x) => Result::Ok(x),
            Self::Limited(x) => Result::Err(x),
        }
    }

    fn try_into_limited(self) -> Result<Self::LimitedRecv, Self::ChunkedRecv> {
        match self {
            Self::Chunked(x) => Result::Err(x),
            Self::Limited(x) => Result::Ok(x),
        }
    }
}
