//! MPTP 前缀线格式的具体错误类型。
//!
//! 本模块不依赖任何传输层类型。编解码的结构性错误保留 `mp_denco` 的错误类型；
//! 设备 / 驱动层错误因 `MessagingError` 不泛型而保留可读文本（底层类型本身是
//! 泛型参数，无法塞进一个非泛型错误枚举）；取消、EOF 与契约违规各自独立。

use alloc::string::String;

use mp_denco::{MpEncodeError, message::MpMessageDecodeError};
use thiserror::Error;

use crate::io_::ReadExactError;

/// 编码或解码 MPTP 报文前缀时出现的错误。
///
/// # Examples
///
/// ```
/// use mptp_wire::MessagingError;
///
/// let err = MessagingError::UnknownMethod { code: 0x7f };
/// assert!(err.to_string().contains("0x7f"));
/// ```
#[derive(Debug, Error)]
pub enum MessagingError {
    /// 把前缀写进发送半边时，`mp_denco` 状态机报出的编码错误。
    #[error("编码报文前缀失败：{0}")]
    Encode(MpEncodeError),

    /// 从接收半边解出前缀时，`mp_denco` 状态机报出的解码错误。
    #[error("解码报文前缀失败：{0}")]
    Decode(MpMessageDecodeError),

    /// 设备 / 驱动层错误（读写失败、底层缓冲报错、窗口契约违规等）。
    ///
    /// 底层设备错误类型是本 crate 每个公开函数上的泛型参数，无法收进一个非泛型
    /// 错误枚举；这里保留它的 `Display` 文本，错误分类仍由本枚举的其余变体承担。
    #[error("报文前缀的设备 / 驱动层错误：{0}")]
    Driver(String),

    /// 等待期间调用方通过取消令牌取消了读写。
    #[error("报文前缀的读写被取消")]
    Cancelled,

    /// 前缀尚未读完，对端就关闭了子流。
    #[error("报文前缀在读满之前遇到 EOF")]
    UnexpectedEof,

    /// 驱动与状态机的契约被破坏（正常路径不应出现）。
    #[error("报文前缀的驱动 / 状态机契约被破坏")]
    Contract,

    /// 头表写出时数字键 / 头值不在 `StdHeaderKey` / `StdHeaderVal` 的登记表内。
    ///
    /// 头表读入时同类错误由 `TrMessageError::ValidationFailed` 经
    /// [`MessagingError::Decode`] 上报；本变体只用于写侧（例如外部 `TrHeaders`
    /// 实现持有的数字类型未通过白名单）。
    #[error("非法的标准头编码：{code:#06x}")]
    InvalidHeaderCode {
        /// 未登记的原始 `u16` 编码。
        code: u16,
    },

    /// 线上 tag 不是 MPTP 前缀允许的形状。
    ///
    /// 头值必须是整数或 `[type_id, bin]` 数组，头表的 map 头必须是 map 标记；
    /// 其他 MessagePack 形状直接报错，不猜一个近似的顶上。头键的整数 / 字符串
    /// 联合由 denco 的 `NeedValueOneOf` 处理，非法键时报 [`MessagingError::Decode`]。
    #[error("报文前缀出现不允许的 MessagePack 标记：{tag:#04x}")]
    BadTag {
        /// 读到的首个标记字节。
        tag: u8,
    },

    /// 解码状态机报告成功，却取不出输出（内部契约）。
    #[error("报文前缀解码完成但输出不可取出")]
    Incomplete,

    /// 线上方法位不在本端认识的集合里。
    ///
    /// 访问方法是**线上契约**：不认识的方法位就是两端不一致，不能猜一个近似的顶上。
    /// 状态码则是开放数值，因此不会走到这个变体。
    #[error("不认识的访问方法位：{code:#04x}")]
    UnknownMethod {
        /// 从线上读到的原始方法位。
        code: u8,
    },
}

impl MessagingError {
    /// 由设备层错误的 `Display` 构造 [`MessagingError::Driver`]。
    pub(crate) fn driver(err: impl core::fmt::Display) -> Self {
        MessagingError::Driver(alloc::format!("{err}"))
    }
}

impl<TyErr> From<ReadExactError<TyErr>> for MessagingError
where
    TyErr: core::fmt::Display,
{
    fn from(err: ReadExactError<TyErr>) -> Self {
        match err {
            ReadExactError::Cancelled { .. } => MessagingError::Cancelled,
            // 段一个字节都搬不动属于驱动 / 设备契约问题，不是报文格式错误。
            ReadExactError::Stalled { .. } => MessagingError::Contract,
            ReadExactError::Inner(err) => MessagingError::driver(err),
        }
    }
}
