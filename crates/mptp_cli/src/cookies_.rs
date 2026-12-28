//! `mptp_cli` 的 Cookie 文件读写与共享存储适配。
//!
//! Cookie 作用域、记录与文本格式的核心逻辑都在 `mptp_client::cookies`；本模块只提供
//! 标准库适配：文件读写、Unix 毫秒墙钟、标准库锁与连接级共享句柄。插件包装直接复用
//! `mptp_client` 的 `MptpCookieRecordPlugin`。
//!
//! # `cookies_`: file I/O and shared-store adapter for `mptp_client::cookies`
//!
//! Scope, record and text-format logic lives in `mptp_client::cookies`. This module only
//! adapts the standard library: file reads/writes, the Unix-millisecond wall clock, a
//! standard-library lock and the connection-level shared handles. The plugin wrapper comes
//! directly from `mptp_client::cookies::MptpCookieRecordPlugin`.

use std::{
    alloc::Global,
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use mptp_client::{
    MptpCookiePlugin, TrMptpElapsedClock,
    cookies::{
        MptpCookieRecordPlugin, MptpCookieRecords, TrMptpCookieRecordSink,
        apply_cookie_batch_async,
    },
    x_deps::{abs_mm::CoreAlloc, mm_ptr::Shared, mptp_wire::cookies::InMemCookiesJar},
};

use crate::error::CliError;

/// 基于单调时钟的 elapsed 适配器。
struct CliClock_ {
    /// 构造时捕获的单调起点。
    start_: std::time::Instant,
}

impl CliClock_ {
    /// 捕获当前单调时刻作为共同基点。
    fn new_() -> Self {
        CliClock_ {
            start_: std::time::Instant::now(),
        }
    }
}

impl TrMptpElapsedClock for CliClock_ {
    fn elapsed(&self) -> core::time::Duration {
        self.start_.elapsed()
    }
}

/// 当前 Unix 毫秒时间。
///
/// The current Unix time in milliseconds.
fn now_unix_ms_() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0u64)
}

/// 标准库记录 sink：用标准库锁与墙钟时间适配 `no_std` 记录核心。
pub(crate) struct CliCookieSink_ {
    /// 共享的 cookie 记录集。
    records_: Arc<Mutex<MptpCookieRecords<Global>>>,
}

impl TrMptpCookieRecordSink for CliCookieSink_ {
    type Alloc = Global;

    fn now_unix_ms(&self) -> u64 {
        now_unix_ms_()
    }

    fn with_records_mut<R>(
        &self,
        f: impl FnOnce(&mut MptpCookieRecords<Self::Alloc>) -> R,
    ) -> R {
        let mut records = self.records_.lock().expect("cookie 记录锁不应中毒");
        f(&mut records)
    }
}

/// 连接级共享的 Cookie 存储适配。
#[derive(Clone)]
pub(crate) struct CookieStore_ {
    /// 执行 host/path 匹配与 Set-Cookie 应用的 jar。
    jar_: Shared<InMemCookiesJar<Global>, CoreAlloc>,
    /// 共享 elapsed 时钟。
    clock_: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
    /// 存活 cookie 的可持久化记录。
    records_: Arc<Mutex<MptpCookieRecords<Global>>>,
}

impl CookieStore_ {
    /// 构造一个空的 cookie 存储。
    pub(crate) fn new_() -> Self {
        let clock_ = Shared::new(CliClock_::new_(), CoreAlloc);
        CookieStore_ {
            jar_: Shared::new(InMemCookiesJar::new(Global), CoreAlloc),
            clock_,
            records_: Arc::new(Mutex::new(MptpCookieRecords::new_in(Global))),
        }
    }

    /// 构造使用同一 jar/时钟/记录存储的 cookie 插件包装。
    pub(crate) fn plugin_(
        &self,
        host: Option<&str>,
        secure: bool,
    ) -> MptpCookieRecordPlugin<MptpCookiePlugin<Global, Global>, CliCookieSink_> {
        let inner = MptpCookiePlugin::new(
            self.jar_.clone(),
            self.clock_.clone(),
            Global,
            host,
            secure,
        );
        MptpCookieRecordPlugin::new(
            inner,
            CliCookieSink_ {
                records_: self.records_.clone(),
            },
        )
    }

    /// 从 `--cookie` 文件加载 cookie（失败行按 cookie 语义忽略）。
    pub(crate) async fn load_(&self, path: &Path) -> Result<(), CliError> {
        let text = fs::read_to_string(path)?;
        let batch = {
            let mut records = self.records_.lock().expect("cookie 记录锁不应中毒");
            records.load_text(&text, now_unix_ms_())
        };
        apply_cookie_batch_async(&self.jar_, self.clock_.elapsed(), &batch).await;
        Ok(())
    }

    /// 把当前存活的 cookie 记录写入 `--cookie-jar` 文件。
    pub(crate) fn save_(&self, path: &Path) -> Result<(), CliError> {
        let text = {
            let records = self.records_.lock().expect("cookie 记录锁不应中毒");
            records.encode_text(now_unix_ms_())
        };
        fs::write(path, text.as_str().as_bytes())?;
        Ok(())
    }
}
