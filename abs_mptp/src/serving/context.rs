use abs_buff::{
    TrBuffFlush, TrBuffRead,
    buffer::{TrConsumerState, TrProducerState},
};

use crate::{messaging::TrRequestPrefix, x_deps::abs_buff};

/// 服务端上下文
pub trait TrServingContext {
    type Tx<'f>: TrBuffFlush<u8> + TrProducerState
    where
        Self: 'f;
    type Rx<'f>: TrBuffRead<u8> + TrConsumerState
    where
        Self: 'f;

    type ReqPrefix: TrRequestPrefix;
    type Err;

    /// 请求前缀，包含访问方法，路径，请求头，体信息等。
    fn prefix(&self) -> &Self::ReqPrefix;

    /// 可用于发送回复的底层字节流
    fn tx(&self) -> Result<Self::Tx<'_>, Self::Err>;

    /// 完成前缀解析后的底层字节流
    fn rx(&self) -> Result<Self::Rx<'_>, Self::Err>;
}
