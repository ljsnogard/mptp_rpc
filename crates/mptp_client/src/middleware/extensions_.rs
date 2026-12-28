//! 按请求的类型化扩展容器。
//!
//! 扩展由类型 `T` 标识，在客户端内部认证重试与重定向期间保留；中间件、请求初始化器
//! 与链路上下文通过它共享按请求状态（请求 ID、计时起点、业务标记等）。容器本身与其中
//! 的装箱值都由 `A` 分配，不引入 `Send`/`Sync` 约束。
//!
//! # `extensions_`: typed per-request extensions
//!
//! Entries are keyed by type `T` and survive internal authentication retries and redirects.
//! Both the container and boxed values are allocated by `A`; no `Send`/`Sync` bound is
//! imposed.

use alloc::{alloc::Global, boxed::Box, vec::Vec};
use core::{
    alloc::AllocatorClone,
    any::{Any, TypeId},
};

/// 按请求的类型化扩展容器。
///
/// 同一类型只保留一个值；重复插入会替换旧值并返回它。扩展不跨逻辑操作共享。
///
/// A typed per-request extension container. One value per type; inserting twice replaces
/// the old value and returns it. Extensions are not shared across logical operations.
///
/// # Examples
///
/// ```
/// use mptp_client::middleware::MptpRequestExtensions;
///
/// #[derive(Debug, Eq, PartialEq)]
/// struct Marker(u32);
///
/// let mut extensions = MptpRequestExtensions::new_in(std::alloc::Global);
/// assert_eq!(extensions.insert(Marker(7)), None);
/// assert_eq!(extensions.get::<Marker>(), Some(&Marker(7)));
/// assert_eq!(extensions.insert(Marker(9)), Some(Marker(7)));
/// assert_eq!(extensions.remove::<Marker>(), Some(Marker(9)));
/// assert!(extensions.is_empty());
/// ```
pub struct MptpRequestExtensions<A = Global>
where
    A: AllocatorClone,
{
    /// 条目表；按类型线性查找，条目数通常很小。
    entries_: Vec<(TypeId, Box<dyn Any + 'static, A>), A>,

    /// 分配器句柄。
    alloc_: A,
}

impl<A> MptpRequestExtensions<A>
where
    A: AllocatorClone,
{
    /// 用给定 allocator 构造空容器。
    ///
    /// Build an empty container using the given allocator.
    pub fn new_in(alloc: A) -> Self {
        let entries_ = Vec::new_in(alloc.clone());
        MptpRequestExtensions {
            entries_,
            alloc_: alloc,
        }
    }

    /// 本容器的 allocator 句柄副本。
    ///
    /// A copy of this container's allocator handle.
    pub fn alloc(&self) -> A {
        self.alloc_.clone()
    }

    /// 插入或替换一个类型化值，返回被替换的旧值。
    ///
    /// Insert or replace a typed value and return the previous value, if any.
    pub fn insert<T>(&mut self, value: T) -> Option<T>
    where
        T: 'static,
    {
        let type_id = TypeId::of::<T>();
        for (existing_id, slot) in self.entries_.iter_mut() {
            if *existing_id == type_id {
                let old = core::mem::replace(slot, Box::new_in(value, self.alloc_.clone()));
                return old.downcast::<T>().ok().map(|old| *old);
            }
        }
        self.entries_
            .push((type_id, Box::new_in(value, self.alloc_.clone())));
        Option::None
    }

    /// 读取类型化值的共享借用。
    ///
    /// Read a shared borrow of the typed value.
    pub fn get<T>(&self) -> Option<&T>
    where
        T: 'static,
    {
        let type_id = TypeId::of::<T>();
        self.entries_
            .iter()
            .find(|(existing_id, _)| *existing_id == type_id)
            .and_then(|(_, slot)| slot.downcast_ref::<T>())
    }

    /// 读取类型化值的可变借用。
    ///
    /// Read a mutable borrow of the typed value.
    pub fn get_mut<T>(&mut self) -> Option<&mut T>
    where
        T: 'static,
    {
        let type_id = TypeId::of::<T>();
        self.entries_
            .iter_mut()
            .find(|(existing_id, _)| *existing_id == type_id)
            .and_then(|(_, slot)| slot.downcast_mut::<T>())
    }

    /// 移除并返回类型化值。
    ///
    /// Remove and return the typed value.
    pub fn remove<T>(&mut self) -> Option<T>
    where
        T: 'static,
    {
        let type_id = TypeId::of::<T>();
        let index = self
            .entries_
            .iter()
            .position(|(existing_id, _)| *existing_id == type_id)?;
        let (_, slot) = self.entries_.remove(index);
        slot.downcast::<T>().ok().map(|value| *value)
    }

    /// 是否包含某个类型的值。
    ///
    /// Whether a value of the given type is present.
    pub fn contains<T>(&self) -> bool
    where
        T: 'static,
    {
        self.get::<T>().is_some()
    }

    /// 条目数量。
    ///
    /// The number of entries.
    pub fn len(&self) -> usize {
        self.entries_.len()
    }

    /// 是否为空。
    ///
    /// Whether the container is empty.
    pub fn is_empty(&self) -> bool {
        self.entries_.is_empty()
    }

    /// 清空全部条目。
    ///
    /// Remove every entry.
    pub fn clear(&mut self) {
        self.entries_.clear();
    }
}

impl<A> Default for MptpRequestExtensions<A>
where
    A: AllocatorClone + Default,
{
    fn default() -> Self {
        Self::new_in(A::default())
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试扩展容器按类型存取、替换与移除。
    /// Test typed insert, replace and removal in the extensions container.
    ///
    /// - 手段：插入同类型值两次，再分别读取、可变修改、移除并检查空容器。
    /// - 判断：旧值被返回，新值可读可改，移除后容器为空。
    ///
    /// - Means: insert the same type twice, then read, mutate, remove and inspect an empty
    ///   container.
    /// - Verdict: the old value is returned, the new one is readable/mutable, and removal
    ///   empties the container.
    #[test]
    fn extensions_insert_replace_remove_() {
        #[derive(Debug, Eq, PartialEq)]
        struct Marker(u32);
        #[derive(Debug, Eq, PartialEq)]
        struct Other_;

        let mut extensions = MptpRequestExtensions::new_in(Global);
        assert_eq!(extensions.insert(Marker(1)), None);
        assert_eq!(extensions.insert(Marker(2)), Some(Marker(1)));
        assert_eq!(extensions.get::<Marker>(), Some(&Marker(2)));
        extensions.get_mut::<Marker>().expect("应存在").0 = 3;
        assert_eq!(extensions.get::<Marker>(), Some(&Marker(3)));
        assert_eq!(extensions.get::<Other_>(), None);
        assert!(extensions.contains::<Marker>());
        assert_eq!(extensions.insert(Other_), None);
        assert_eq!(extensions.len(), 2usize);
        assert_eq!(extensions.remove::<Marker>(), Some(Marker(3)));
        assert_eq!(extensions.remove::<Marker>(), None);
        extensions.clear();
        assert!(extensions.is_empty());
    }
}
