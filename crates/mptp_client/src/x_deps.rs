//! `mptp_client` 依赖的对外重导出。
//!
//! 这里只转发 crate 本身，不导出其内部具体类型；下游与文档测试可以经此拿到同一份依赖。
//!
//! # `x_deps`: re-exported dependencies
//!
//! This module re-exports dependency crates so downstream users and doctests do not need to
//! declare duplicate versions.

pub use abs_art;
pub use abs_buff;
pub use abs_cancel;
pub use abs_mm;
pub use abs_mptp;
pub use abs_str;
pub use atomic_sync;
pub use cantok_rs;
pub use gen_mcf2;
pub use mm_ptr;
pub use mptp_smux;
pub use mptp_wire;
