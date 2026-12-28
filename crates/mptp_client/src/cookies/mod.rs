//! Cookie 记录、作用域与文本持久化核心（`no_std` 可用的部分）。
//!
//! 本模块不接触文件系统：它只负责从 `Set-Cookie` 推导 cookie 作用域身份、维护可持久化
//! 记录、把记录编码成行文本 / 从行文本解析回指令，以及把解析结果重新应用到内存 jar。
//! 文件读写、墙钟时间取得与具体锁适配留在标准库适配层或 `mptp_cli`。
//!
//! # `cookies`: cookie records, scoping and text persistence core
//!
//! This module never touches the filesystem. It derives cookie scope identities from
//! `Set-Cookie`, maintains persistable records, encodes/decodes them as line-oriented text,
//! and re-applies parsed directives to an in-memory jar. File I/O, wall-clock access and
//! concrete lock adapters stay in the standard-library adapter layer or `mptp_cli`.

mod plugin_;
mod records_;

pub use plugin_::{MptpCookieRecordPlugin, TrMptpCookieRecordSink};
pub use records_::{
    MPTP_COOKIE_FILE_VERSION, MptpCookieBatch, MptpCookieRecords, apply_cookie_batch_async,
};
