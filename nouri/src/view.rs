use abs_str::TrStringView;

use crate::{error::ParseError, parser::UriParser, spans::UriSpans};

impl UriSpans {
    /// 对任意 [`TrStringView`](abs_str::TrStringView) 执行 RFC 3986 分析。
    ///
    /// 返回的偏移以 view 的逻辑字节内容为基准：对由多个片段组成的 view，偏移是
    /// 把各片段依次连接后的字节偏移，不一定是某个片段内部的偏移。分析本身不分配内存。
    ///
    /// 由于 `TrStringView` 不保证支持按范围切片，需要组件文本时可以使用
    /// `alloc` 特性下的 [`OwnedUri`](crate::OwnedUri) 接口。
    ///
    /// # Errors
    ///
    /// view 的内容违反 RFC 3986 文法时返回带字节偏移的 [`ParseError`]。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::string::String;
    /// use nouri::UriSpans;
    ///
    /// let input = String::from("https://example.com/a");
    /// let spans = UriSpans::parse_view(&input)?;
    /// assert_eq!(spans.scheme(), Some(0..5));
    /// assert_eq!(spans.authority().unwrap().host_form(), nouri::HostForm::RegName);
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse_view<S: ?Sized + TrStringView<str>>(input: &S) -> Result<Self, ParseError> {
        let mut parser = UriParser::new();
        for piece in input.substrings_iter() {
            parser.feed(piece.as_bytes())?;
        }
        parser.finish()
    }
}

#[cfg(test)]
mod tests_ {
    extern crate alloc;

    use alloc::alloc::Global;
    use core::{
        iter::Chain,
        str::{CharIndices, Chars},
    };

    use abs_str::{TrStringView, str_alloc::String as AbsString};

    use super::UriSpans;

    struct OffsetCharIndices<'a> {
        base_: usize,
        inner_: CharIndices<'a>,
    }

    impl<'a> Iterator for OffsetCharIndices<'a> {
        type Item = (usize, char);

        fn next(&mut self) -> Option<Self::Item> {
            self.inner_
                .next()
                .map(|(index, character)| (self.base_ + index, character))
        }
    }

    struct Fragmented<'a> {
        first_: &'a str,
        second_: &'a str,
        len_: usize,
    }

    impl<'a> Fragmented<'a> {
        fn new_(first: &'a str, second: &'a str) -> Self {
            Self {
                first_: first,
                second_: second,
                len_: first.len() + second.len(),
            }
        }
    }

    impl<'a> TrStringView<str> for Fragmented<'a> {
        type CharsIter<'f>
            = Chain<Chars<'f>, Chars<'f>>
        where
            Self: 'f;
        type CharIndicesIter<'f>
            = Chain<CharIndices<'f>, OffsetCharIndices<'f>>
        where
            Self: 'f;
        type SubstringsIter<'f>
            = core::array::IntoIter<&'f str, 2>
        where
            Self: 'f;

        fn chars(&self) -> Self::CharsIter<'_> {
            self.first_.chars().chain(self.second_.chars())
        }

        fn char_indices(&self) -> Self::CharIndicesIter<'_> {
            self.first_.char_indices().chain(OffsetCharIndices {
                base_: self.first_.len(),
                inner_: self.second_.char_indices(),
            })
        }

        fn substrings_iter(&self) -> Self::SubstringsIter<'_> {
            [self.first_, self.second_].into_iter()
        }

        fn len(&self) -> usize {
            self.len_
        }

        fn is_empty(&self) -> bool {
            self.len_ == 0
        }
    }

    /// 测试通用分析入口可读取 `abs_str::String<A>` 视图。
    /// - 手段：构造带 allocator 的 `abs_str::String<Global>`，调用 `UriSpans::parse_view`。
    /// - 判断：scheme 与 path 区间对应预期字节位置。
    ///
    /// Tests that the generic entry reads an `abs_str::String<A>` view.
    /// - Method: build an `abs_str::String<Global>` and call `UriSpans::parse_view`.
    /// - Verdict: scheme and path spans match the expected byte positions.
    #[test]
    fn parse_abs_str_string_view_() {
        let input = AbsString::from_str_in("https://example.com/a", Global);
        let spans = UriSpans::parse_view(&input).expect("valid URI");
        assert_eq!(spans.scheme(), Some(0..5));
        assert_eq!(spans.path(), 19..21);
    }

    /// 测试通用分析入口把分段 view 的逻辑内容当作同一串文本来处理。
    /// - 手段：自定义一个由两段 `&str` 组成的 `TrStringView`，把 URI 在 host 中间切开后调用 `UriSpans::parse_view`。
    /// - 判断：scheme、host、path、query、fragment 的偏移都按两段拼接后的逻辑文本计算。
    ///
    /// Tests that the generic entry treats a fragmented view by its logical content.
    /// - Method: define a custom `TrStringView` made of two `&str` pieces, split the URI
    ///   inside the host, and call `UriSpans::parse_view`.
    /// - Verdict: scheme, host, path, query, and fragment offsets follow the
    ///   concatenated logical text.
    #[test]
    fn parse_fragmented_view_() {
        let view = Fragmented::new_("https://exa", "mple.com/a?b#c");
        let spans = UriSpans::parse_view(&view).expect("valid view");
        assert_eq!(spans.scheme(), Some(0..5));
        assert_eq!(spans.authority().unwrap().host(), 8..19);
        assert_eq!(spans.path(), 19..21);
        assert_eq!(spans.query(), Some(22..23));
        assert_eq!(spans.fragment(), Some(24..25));
    }
}
