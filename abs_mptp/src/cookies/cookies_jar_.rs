use abs_cancel::TrMayCancel;
use abs_smux::x_deps::abs_cancel;

use crate::cookies::cookie_::{IntoCookie, TrCookieView};

/// Cookie 存储和管理 trait
pub trait TrCookiesJar
where
    Self: Send + Sync,
{
    /// 指定 CookiesJar 对外界提供的具体 Cookie 的类型
    type Cookie: TrCookieView;

    /// 指定 CookiesJar 返回多个 Cookies 的数据形式
    type Cookies<'f>: IntoIterator<Item = &'f Self::Cookie> where Self: 'f;

    /// 错误类型
    type Err;

    fn set_cookie_async<'f, C>(
        &'f self,
        url: &'f str,
        cookie: C
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Err>>
    where
        C: IntoCookie;

    fn get_cookies_async<'f>(
        &'f self,
        url: &'f str,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<Self::Cookies<'f>, Self::Err>>;

    /// 手动移除匹配的 Cookie
    fn remove_cookies_async<'f>(
        &'f self,
        url: &'f str,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, Self::Err>>;
}
