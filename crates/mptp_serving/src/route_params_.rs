//! 路由参数：零拷贝借用 [`matchit_route`] 的 `Params`。
//!
//! 参数名借路由表、参数值借被匹配的 `location`；本类型不复制、不分配，只在一次匹配结果
//! 的生命周期内有效。
//!
//! # `route_params_`: zero-copy route parameters
//!
//! Parameter names borrow the route table and values borrow the matched location; nothing
//! is copied or allocated.

use matchit_route::Params;

use super::route_param_::{RouteParamError, TrFromRouteParam};

/// 一次成功匹配得到的路径参数。
///
/// 内部直接持有 `matchit_route::Params` 的零拷贝视图：`get` / `iter` 返回的 `&str` 都
/// 指向路由表或 `location`，不涉及堆分配。
///
/// 实现 [`Clone`]：复制只是复制这份零拷贝视图的句柄（参数少时内联，不分配；参数多时
/// 才复制 `matchit_route` 内部的参数表），原有借用生命周期不变。`405` 分支用它把候选
/// 视图的命中参数放入 [`MptpContext::route`](crate::MptpContext::route)。
#[derive(Clone)]
pub struct RouteParams<'f> {
    /// 零拷贝参数表。
    inner_: Params<'f, 'f>,
}

impl<'f> RouteParams<'f> {
    /// 由 `matchit_route` 的匹配结果构造。
    pub(crate) fn new_(inner: Params<'f, 'f>) -> Self {
        RouteParams { inner_: inner }
    }

    /// 空的参数表（根 endpoint 兜底时使用）。
    pub(crate) fn empty() -> Self {
        RouteParams {
            inner_: Params::new(),
        }
    }

    /// 按参数名取值；缺失返回 `None`。
    pub fn get(&self, key: &str) -> Option<&'f str> {
        self.inner_.get(key)
    }

    /// 按参数名取**类型化**值。
    ///
    /// 缺失返回 `None`；存在但解析失败返回 `Some(Err(...))`，由处理器决定是否写 `400`。
    pub fn get_typed<T: TrFromRouteParam>(&self, key: &str) -> Option<Result<T, RouteParamError>> {
        self.get(key).map(TrFromRouteParam::from_route_param)
    }

    /// 遍历所有 `(参数名, 参数值)`。
    pub fn iter(&self) -> impl Iterator<Item = (&'f str, &'f str)> + '_ {
        self.inner_.iter()
    }

    /// 参数个数。
    pub fn len(&self) -> usize {
        self.inner_.len()
    }

    /// 是否没有参数。
    pub fn is_empty(&self) -> bool {
        self.inner_.is_empty()
    }
}
