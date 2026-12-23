//! `#[rpc(controller = "...")]` controller 的代码展开。
//!
//! controller 展开分两块：
//!
//! 1. 保留原 impl 块（业务方法）；
//! 2. 在隐藏模块里为每个端点方法生成 `gen_may_cancel_future` step 函数、端点处理器、
//!    `install_into` 注册与类型化客户端代理。
//!
//! # `expand_`: controller code generation
//!
//! The macro keeps the user's impl and emits, in a hidden module, a step function and an
//! endpoint handler per endpoint, an `install_into` registration helper, and a typed client
//! proxy for the unary endpoints.

use zyn::{
    format_ident,
    quote::quote,
    syn::{
        self, FnArg, LitStr, Pat, ReturnType, Type, TypeParamBound,
        spanned::Spanned,
        visit_mut::{self, VisitMut},
    },
};

use crate::model_::{
    AllocGeneric_, BorrowMode_, CallMethodModel_, ControllerModel_, EndpointMethodModel_,
    EndpointParam_, FreeFnModel_, ImplOfModel_, MethodKind_, ParamSource_, PayloadShape_,
    ServiceModel_, raw_ident_name_, upper_snake_,
};

/// 判断一个类型表达式是否直接/嵌套引用某个 allocator 泛型参数。
fn type_mentions_ident_(ty: &Type, ident: &syn::Ident) -> bool {
    struct Finder_<'a> {
        ident_: &'a syn::Ident,
        found_: bool,
    }
    impl<'ast> syn::visit::Visit<'ast> for Finder_<'_> {
        fn visit_type_path(&mut self, node: &'ast syn::TypePath) {
            if node
                .path
                .segments
                .iter()
                .any(|segment| &segment.ident == self.ident_)
            {
                self.found_ = true;
            }
            syn::visit::visit_type_path(self, node);
        }
    }
    let mut finder_ = Finder_ {
        ident_: ident,
        found_: false,
    };
    syn::visit::Visit::visit_type(&mut finder_, ty);
    finder_.found_
}

/// 方法请求载荷是否引用 allocator `B`（决定请求枚举/载荷结构体是否泛型）。
fn call_payload_uses_alloc_(method: &CallMethodModel_, alloc: &Option<AllocGeneric_>) -> bool {
    let Some(alloc) = alloc else {
        return false;
    };
    match method.payload_ {
        PayloadShape_::Unit => false,
        PayloadShape_::Single => type_mentions_ident_(&method.params_[0].owned_ty_, &alloc.ident_),
        PayloadShape_::Struct => method
            .params_
            .iter()
            .any(|param| type_mentions_ident_(&param.owned_ty_, &alloc.ident_)),
    }
}

/// 多参载荷结构体是否泛型：任一字段引用 `B`。
fn payload_struct_is_generic_(method: &CallMethodModel_, alloc: &Option<AllocGeneric_>) -> bool {
    call_payload_uses_alloc_(method, alloc)
}

/// 请求枚举是否泛型：任一方法的请求载荷引用 `B`。
fn service_call_enum_is_generic_(model: &ServiceModel_) -> bool {
    model
        .methods_
        .iter()
        .any(|method| call_payload_uses_alloc_(method, &model.alloc_generic_))
}

/// allocator 泛型参数原样声明的用户 bounds，作为 `where` 谓词输出。
///
/// 带额外 `where` 约束的生成物使用裸参数名 + where 谓词，避免同一 trait bound 同时出现
/// 在泛型参数列表与 where 子句（clippy `multiple_bound_locations`）。
fn alloc_user_bounds_predicate_(alloc: &AllocGeneric_) -> ::zyn::TokenStream {
    let b = &alloc.ident_;
    let bounds = alloc.param_.bounds.iter().collect::<Vec<_>>();
    quote!(#b: #(#bounds)+*,)
}

/// 展开一个 controller impl 块。
///
/// 保留原 impl（业务方法），并在隐藏模块里为每个端点方法生成 `gen_may_cancel_future` 的
/// step 函数。端点处理器与 `install_into` 注册属 P1 后续 round，届时在
/// [`controller_module_`] 里补齐。
pub(crate) fn expand_controller_(model: &ControllerModel_) -> syn::Result<zyn::Output> {
    let impl_item = &model.impl_item_;
    let contract = controller_contract_(model)?;
    let module = controller_module_(model)?;

    Result::Ok(zyn::zyn! {
        {{ impl_item }}
        {{ contract }}
        {{ module }}
    })
}

/// 展开一个自由函数 handler：保留原函数，并在隐藏模块里生成 step 函数、单元处理器与
/// `install_into`。
pub(crate) fn expand_free_fn_(model: &FreeFnModel_) -> syn::Result<zyn::Output> {
    let fn_item = &model.fn_item_;
    let module = free_fn_module_(model)?;
    Result::Ok(zyn::zyn! {
        {{ fn_item }}
        {{ module }}
    })
}

/// 生成自由函数 handler 的隐藏模块。
fn free_fn_module_(model: &FreeFnModel_) -> syn::Result<::zyn::TokenStream> {
    let method = &model.method_;
    let names = free_fn_names_(method);
    let step = endpoint_step_fn_(&names, Option::None, method, &Option::None)?;
    let handler_struct = handler_struct_(&names, Option::None, &Option::None);
    let handler_impl = handler_impl_(&names, Option::None, method, &Option::None)?;
    let install = free_install_into_(&names, method)?;
    let module_ident = format_ident!("__rpc_handler_{}", method.ident_);
    let info_const = if matches!(method.endpoint_.method_, MethodKind_::Pull) {
        let info_ident = endpoint_info_const_ident_(method);
        let info_expr = endpoint_info_expr_(method)?;
        quote! {
            const #info_ident: RpcDataTypeInfo = #info_expr;
        }
    } else {
        quote!()
    };

    Result::Ok(quote! {
        #[doc(hidden)]
        #[allow(non_snake_case, non_camel_case_types, unused_imports)]
        pub mod #module_ident {
            use super::*;
            use ::alloc::sync::Arc;
            use ::core::{alloc::AllocatorClone, future::Future};
            use ::mptp_serving::{
                ControllerBase, Endpoint, MethodSet, MptpContext, RadixRouter,
                TrEndpointHandler, TrExtractionRejection, TrFromHeaderParam,
                TrFromRequestParts, TrFromRouteParam,
            };
            use ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc;
            use ::mptp_serving::x_deps::mm_ptr::Shared;
            use ::mptp_serving::x_deps::mptp_smux::{ServeError, serving::config::TrConfig};
            use ::rpc_core_v1::serving::{
                RpcDataTypeInfo, TrReplyError, decode_body_async, typed_response,
                write_ok_async, write_status_async, write_stream_item_async,
                write_typed_value_async,
            };
            use ::rpc_core_v1::x_deps::abs_async_iter::TrAsyncIterator;
            use ::rpc_core_v1::x_deps::abs_cancel::TrMayCancel;
            use ::rpc_core_v1::x_deps::abs_mptp::spec::{Status, access_method::AccessMethod};

            #info_const
            #step
            #handler_struct
            #handler_impl
            #install
        }
    })
}

/// 生成自由函数 handler 的 `install_into`（无 `Arc<Self>` 参数）。
fn free_install_into_(
    names: &HandlerNames_,
    method: &EndpointMethodModel_,
) -> syn::Result<::zyn::TokenStream> {
    let handler_ident = &names.handler_ident;
    let path = syn::LitStr::new(&method.endpoint_.path_, proc_macro2::Span::call_site());
    let method_set = method_set_expr_(method.endpoint_.method_);
    let metadata = if matches!(method.endpoint_.method_, MethodKind_::Pull) {
        let info_ident = endpoint_info_const_ident_(method);
        quote!(.with_metadata(#info_ident))
    } else {
        quote!()
    };
    Result::Ok(quote! {
        #[doc(hidden)]
        pub fn install_into<C, B>(
            router: RadixRouter<C, B>,
        ) -> Result<
            RadixRouter<C, B>,
            ::mptp_serving::x_deps::matchit_route::InsertError,
        >
        where
            C: TrConfig<B> + 'static,
            B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'static,
        {
            let alloc = Arc::allocator(router.root()).clone();
            let router = router.bind_endpoint(Endpoint::new(
                #path,
                #method_set,
                Arc::new_in(#handler_ident, alloc),
            ) #metadata)?;
            Result::Ok(router)
        }
    })
}

/// 生成 controller 的公共契约类型与 `TrController` 实现。
///
/// 契约类型 `{Self}Contract` 把路径与类型头从隐藏模块提升为可引用的公共常量；服务端与
/// 同 crate 的客户端/诊断代码不必再手写重复的字符串常量。`TrController` 实现让装配点
/// 可以只依赖框架契约，而不必知道隐藏模块名。路径常量与 B 无关；带 allocator 泛型的
/// controller 把 B 相关的类型头放进泛型 helper `{Self}ContractMeta<B>`。
fn controller_contract_(model: &ControllerModel_) -> syn::Result<::zyn::TokenStream> {
    let self_ty = &model.self_ty_;
    let self_ident = self_type_ident_(self_ty).ok_or_else(|| {
        syn::Error::new(
            self_ty.span(),
            "controller 自身类型必须是简单路径类型，例如 `SceneService`",
        )
    })?;
    let contract_ident = format_ident!("{}Contract", self_ident);
    let contract_meta_ident = format_ident!("{}ContractMeta", self_ident);
    let controller = &model.controller_;
    let controller_lit = LitStr::new(controller, proc_macro2::Span::call_site());
    let module_ident = format_ident!("__rpc_controller_{}", self_ident);
    let alloc = &model.alloc_generic_;
    let b_token = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            quote!(#b)
        }
        Option::None => quote!(__rpc_b),
    };
    let middleware_bounds = model
        .middlewares_
        .iter()
        .map(|middleware| {
            quote! {
                #middleware: ::mptp_serving::TrMiddleware<__rpc_c, #b_token>,
            }
        })
        .collect::<Vec<_>>();

    let mut pattern_lits = Vec::new();
    let mut consts = Vec::new();
    let mut meta_consts = Vec::new();
    for method in &model.methods_ {
        let full = full_path_lit_(controller, &method.endpoint_.path_);
        let full_text = full.value();
        let upper = upper_snake_(&method.ident_);
        let pattern_ident = format_ident!("{}_PATTERN", upper);
        let info_ident = format_ident!("{}_INFO", upper);
        let info_expr = endpoint_info_expr_(method)?;
        let location_const = if method.endpoint_.path_.contains('{') {
            quote!()
        } else {
            let location_ident = format_ident!("{}_LOCATION", upper);
            let location = LitStr::new(&format!("/{full_text}"), proc_macro2::Span::call_site());
            quote! {
                /// 无路径参数时可直接使用的客户端 location（带前导 `/`）。
                pub const #location_ident: &'static str = #location;
            }
        };
        pattern_lits.push(full.clone());
        if alloc.is_some() {
            consts.push(quote! {
                /// 端点的完整路由 pattern。
                pub const #pattern_ident: &'static str = #full;
                #location_const
            });
            meta_consts.push(quote! {
                /// 端点的类型头元信息（在指定 B 上求值）。
                pub const #info_ident: ::rpc_core_v1::stream::RpcDataTypeInfo = #info_expr;
            });
        } else {
            consts.push(quote! {
                /// 端点的完整路由 pattern。
                pub const #pattern_ident: &'static str = #full;
                /// 端点的类型头元信息。
                pub const #info_ident: ::rpc_core_v1::stream::RpcDataTypeInfo = #info_expr;
                #location_const
            });
        }
    }

    let contract_meta = if let Some(alloc) = alloc {
        let param = &alloc.param_;
        let b = &alloc.ident_;
        quote! {
            /// 带 allocator 泛型的 controller 元信息入口：在指定 B 上求值类型头。
            #[allow(non_camel_case_types)]
            pub struct #contract_meta_ident<#param>(::core::marker::PhantomData<fn() -> #b>);

            impl<#param> #contract_meta_ident<#b> {
                #(#meta_consts)*
            }
        }
    } else {
        quote!()
    };

    let tr_controller_impl = if let Some(alloc) = alloc {
        let b = &alloc.ident_;
        let user_bounds = alloc_user_bounds_predicate_(alloc);
        quote! {
            impl<#b, __rpc_c> ::mptp_serving::TrController<__rpc_c, #b> for #self_ty
            where
                #user_bounds
                __rpc_c: ::mptp_serving::x_deps::mptp_smux::serving::config::TrConfig<#b>
                    + 'static,
                #b: ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
                    + ::core::alloc::AllocatorClone
                    + Send
                    + Sync
                    + 'static,
                #(#middleware_bounds)*
                #self_ty: Send + Sync + 'static,
            {
                const CONTROLLER: &'static str = #controller_lit;
                const PATTERNS: &'static [&'static str] = &[#(#pattern_lits),*];

                fn install_into<__rpc_a>(
                    router: ::mptp_serving::RadixRouter<__rpc_c, #b>,
                    svc: ::mptp_serving::x_deps::mm_ptr::Shared<Self, __rpc_a>,
                ) -> Result<
                    ::mptp_serving::RadixRouter<__rpc_c, #b>,
                    ::mptp_serving::x_deps::matchit_route::InsertError,
                >
                where
                    __rpc_a: ::core::alloc::AllocatorClone + Send + Sync + 'static,
                    Self: Sized,
                {
                    #module_ident::install_into(router, svc)
                }
            }
        }
    } else {
        quote! {
            impl<__rpc_c, __rpc_b> ::mptp_serving::TrController<__rpc_c, __rpc_b> for #self_ty
            where
                __rpc_c: ::mptp_serving::x_deps::mptp_smux::serving::config::TrConfig<__rpc_b>
                    + 'static,
                __rpc_b: ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
                    + ::core::alloc::AllocatorClone
                    + Send
                    + Sync
                    + 'static,
                #(#middleware_bounds)*
                #self_ty: Send + Sync + 'static,
            {
                const CONTROLLER: &'static str = #controller_lit;
                const PATTERNS: &'static [&'static str] = &[#(#pattern_lits),*];

                fn install_into<__rpc_a>(
                    router: ::mptp_serving::RadixRouter<__rpc_c, __rpc_b>,
                    svc: ::mptp_serving::x_deps::mm_ptr::Shared<Self, __rpc_a>,
                ) -> Result<
                    ::mptp_serving::RadixRouter<__rpc_c, __rpc_b>,
                    ::mptp_serving::x_deps::matchit_route::InsertError,
                >
                where
                    __rpc_a: ::core::alloc::AllocatorClone + Send + Sync + 'static,
                    Self: Sized,
                {
                    #module_ident::install_into(router, svc)
                }
            }
        }
    };

    Result::Ok(quote! {
        /// controller 的公共契约标记：路径与类型头元信息。
        #[derive(Clone, Copy, Debug)]
        pub struct #contract_ident;

        impl #contract_ident {
            /// controller 的基础路径（不含首尾 `/`）。
            pub const CONTROLLER: &'static str = #controller_lit;
            /// 本 controller 全部端点的完整路由 pattern。
            pub const PATTERNS: &'static [&'static str] = &[#(#pattern_lits),*];
            #(#consts)*
        }

        #contract_meta

        #tr_controller_impl
    })
}

/// 生成 controller 的隐藏模块：step 函数 + 端点处理器 + `install_into`。
fn controller_module_(model: &ControllerModel_) -> syn::Result<::zyn::TokenStream> {
    let self_ty = &model.self_ty_;
    let self_ident = self_type_ident_(self_ty).ok_or_else(|| {
        syn::Error::new(
            self_ty.span(),
            "controller 自身类型必须是简单路径类型，例如 `SceneService`",
        )
    })?;
    let module_ident = format_ident!("__rpc_controller_{}", self_ident);
    let infos = if model.alloc_generic_.is_some() {
        Vec::new()
    } else {
        model
            .methods_
            .iter()
            .map(|method| {
                let info_ident = endpoint_info_const_ident_(method);
                let info_expr = endpoint_info_expr_(method)?;
                Result::Ok(quote! {
                    const #info_ident: ::rpc_core_v1::stream::RpcDataTypeInfo = #info_expr;
                })
            })
            .collect::<syn::Result<Vec<_>>>()?
    };
    let steps = model
        .methods_
        .iter()
        .filter(|method| !matches!(method.endpoint_.method_, MethodKind_::Pull))
        .map(|method| {
            let names = handler_names_(&self_ident, method);
            endpoint_step_fn_(&names, Option::Some(self_ty), method, &model.alloc_generic_)
        })
        .collect::<syn::Result<Vec<_>>>()?;
    let handlers = model
        .methods_
        .iter()
        .map(|method| {
            let names = handler_names_(&self_ident, method);
            let handler_struct =
                handler_struct_(&names, Option::Some(self_ty), &model.alloc_generic_);
            let handler_impl =
                handler_impl_(&names, Option::Some(self_ty), method, &model.alloc_generic_)?;
            Result::Ok(quote! {
                #handler_struct
                #handler_impl
            })
        })
        .collect::<syn::Result<Vec<_>>>()?;
    let install = install_into_(&self_ident, model)?;
    let client = client_proxy_(&self_ident, model)?;

    Result::Ok(quote! {
        #[doc(hidden)]
        #[allow(non_snake_case, non_camel_case_types, unused_imports)]
        pub mod #module_ident {
            use super::*;
            use ::alloc::sync::Arc;
            use ::core::{alloc::AllocatorClone, future::Future};
            use ::mptp_serving::{
                ControllerBase, Endpoint, MethodSet, MptpContext, RadixRouter,
                TrEndpointHandler, TrExtractionRejection, TrFromHeaderParam,
                TrFromRequestParts, TrFromRouteParam,
            };
            use ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc;
            use ::mptp_serving::x_deps::mm_ptr::Shared;
            use ::mptp_serving::x_deps::mptp_smux::{ServeError, serving::config::TrConfig};
            use ::rpc_core_v1::serving::{
                RpcDataTypeInfo, RpcEndpointInfo, TrReplyError, decode_body_async,
                typed_response, write_ok_async, write_status_async,
                write_stream_item_async, write_typed_value_async,
            };
            use ::rpc_core_v1::x_deps::abs_async_iter::TrAsyncIterator;
            use ::rpc_core_v1::x_deps::abs_cancel::TrMayCancel;
            use ::rpc_core_v1::x_deps::abs_mptp::spec::{Status, access_method::AccessMethod};

            #(#infos)*
            #(#steps)*
            #(#handlers)*
            #install
            #client
        }
    })
}

/// 把一个 `async fn` 端点方法重写成一个 `gen_may_cancel_future` step 函数。
///
/// 生成的 step 函数是自由函数（`self_ty = Some` 时带 `svc: &'f Self`，`None` 时是纯自由
/// 函数）。取消令牌分两种情况：用户显式声明 `cancel: K where K: TrCancellationToken` 时
/// 直接复用；否则注入 `cancel: __C`。方法体内的 `self`（仅 controller）被重写成 `svc`。
fn endpoint_step_fn_(
    names: &HandlerNames_,
    self_ty: Option<&Type>,
    method: &EndpointMethodModel_,
    alloc: &Option<AllocGeneric_>,
) -> syn::Result<::zyn::TokenStream> {
    let sig = &method.sig_;
    let prefix = &names.prefix;
    let step_ident = &names.step_ident;

    // 收集非 `self`、非令牌参数（保留名字与类型）。
    let mut arg_idents = Vec::new();
    let mut arg_tys = Vec::new();
    let token_ident = method
        .token_param_
        .as_ref()
        .map(|token| &token.param_ident_);
    for input in &sig.inputs {
        let FnArg::Typed(pat_type) = input else {
            continue; // `&self` 接收者被 `svc` 取代。
        };
        let Pat::Ident(pattern) = &*pat_type.pat else {
            return Result::Err(syn::Error::new(
                pat_type.pat.span(),
                "端点方法参数必须是简单标识符",
            ));
        };
        if token_ident.is_some_and(|token| token == &pattern.ident) {
            continue; // 取消令牌单独生成。
        }
        arg_idents.push(pattern.ident.clone());
        arg_tys.push((*pat_type.ty).clone());
    }

    let output_ty = match &sig.output {
        ReturnType::Type(_, ty) => (**ty).clone(),
        ReturnType::Default => syn::parse2(quote!(())).expect("() 是可解析的单元类型"),
    };

    // 取消令牌的「泛型参数 + 形参 + where 子句」；impl 级 allocator 泛型原样带入。
    // gen_may_cancel_future 要求泛型约束写在 where 子句而不是参数声明上，因此这里只放
    // 裸参数名，把用户声明的 bounds 与 `'f` 生命周期约束一起搬到 where。
    let (alloc_generics, alloc_where) = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            let bounds = alloc.param_.bounds.iter().collect::<Vec<_>>();
            (quote!(, #b), quote!(#b: #(#bounds)+*, #b: 'f,))
        }
        Option::None => (quote!(), quote!()),
    };
    let (generics, cancel_arg, where_clause) = match &method.token_param_ {
        Option::Some(token) => {
            let ty = &token.ty_ident_;
            let param = &token.param_ident_;
            (
                quote!('f #alloc_generics, #ty),
                quote!(#param: #ty,),
                quote! {
                    where
                        #alloc_where
                        #ty: ::rpc_core_v1::x_deps::abs_cancel::TrCancellationToken,
                },
            )
        }
        Option::None => (
            quote!('f #alloc_generics, __C),
            quote!(cancel: __C,),
            quote! {
                where
                    #alloc_where
                    __C: ::rpc_core_v1::x_deps::abs_cancel::TrCancellationToken,
            },
        ),
    };

    // 方法体：controller 才把 `self` 重写成 `svc`。
    let mut block = method.block_.clone();
    if self_ty.is_some() {
        SelfToSvc_.visit_block_mut(&mut block);
    }
    let svc_arg = match self_ty {
        Option::Some(self_ty) => quote!(svc: &'f #self_ty,),
        Option::None => quote!(),
    };

    Result::Ok(quote! {
        #[::rpc_core_v1::x_deps::gen_mcf2::gen_may_cancel_future(
            #prefix,
            pub(crate),
            new(pub(crate))
        )]
        pub(crate) async fn #step_ident<#generics>(
            #svc_arg
            #(#arg_idents: #arg_tys,)*
            #cancel_arg
        ) -> #output_ty
        #where_clause
        {
            #block
        }
    })
}

/// 取一个简单路径类型的最后一段标识符。
fn self_type_ident_(ty: &Type) -> Option<syn::Ident> {
    let Type::Path(type_path) = ty else {
        return Option::None;
    };
    if type_path.qself.is_some() {
        return Option::None;
    }
    type_path
        .path
        .segments
        .last()
        .map(|segment| segment.ident.clone())
}

/// 一个端点方法对应的 `{Prefix}Async` 类型标识符（`gen_may_cancel_future` 生成）。
fn step_async_ident_(self_ident: &syn::Ident, method_ident: &syn::Ident) -> syn::Ident {
    format_ident!("{}_{}Async", self_ident, method_ident)
}

/// 一次展开所需的全部命名：step 函数名、`gen_may_cancel_future` 前缀、handler 结构体名、
/// `{Prefix}Async` 类型名。
struct HandlerNames_ {
    /// `gen_may_cancel_future` 前缀（生成 `{Prefix}Async` / `{Prefix}Future`）。
    prefix: syn::Ident,

    /// step 函数名。
    step_ident: syn::Ident,

    /// handler 结构体名。
    handler_ident: syn::Ident,

    /// `{Prefix}Async` 类型名。
    step_async_ident: syn::Ident,
}

/// controller 端点的命名：`{Self}_{Method}`。
fn handler_names_(self_ident: &syn::Ident, method: &EndpointMethodModel_) -> HandlerNames_ {
    let method_ident = &method.ident_;
    HandlerNames_ {
        prefix: format_ident!("{}_{}", self_ident, method_ident),
        step_ident: format_ident!("{}_{}_async_", self_ident, method_ident),
        handler_ident: handler_ident_(self_ident, method_ident),
        step_async_ident: step_async_ident_(self_ident, method_ident),
    }
}

/// 自由函数端点的命名：`{Method}` / `{Method}Handler`。
fn free_fn_names_(method: &EndpointMethodModel_) -> HandlerNames_ {
    let method_ident = &method.ident_;
    HandlerNames_ {
        prefix: method_ident.clone(),
        step_ident: format_ident!("{}_async_", method_ident),
        handler_ident: format_ident!("{}Handler", method_ident),
        step_async_ident: format_ident!("{}Async", method_ident),
    }
}

/// 一个端点处理器结构体的标识符：`{Self}_{Method}`。
fn handler_ident_(self_ident: &syn::Ident, method_ident: &syn::Ident) -> syn::Ident {
    format_ident!("{}_{}", self_ident, method_ident)
}

/// 生成一个端点处理器结构体：controller 持有 `Arc<Self>`，自由函数是无状态单元结构体。
fn handler_struct_(
    names: &HandlerNames_,
    self_ty: Option<&Type>,
    alloc: &Option<AllocGeneric_>,
) -> ::zyn::TokenStream {
    let handler_ident = &names.handler_ident;
    match (self_ty, alloc) {
        (Option::Some(self_ty), Option::Some(alloc)) => {
            let param = &alloc.param_;
            quote! {
                #[doc(hidden)]
                pub struct #handler_ident<#param, A>
                where
                    A: AllocatorClone,
                {
                    pub svc_: Shared<#self_ty, A>,
                }
            }
        }
        (Option::Some(self_ty), Option::None) => quote! {
            #[doc(hidden)]
            pub struct #handler_ident<A>
            where
                A: AllocatorClone,
            {
                pub svc_: Shared<#self_ty, A>,
            }
        },
        (Option::None, _) => quote! {
            #[doc(hidden)]
            pub struct #handler_ident;
        },
    }
}

/// 生成一个端点处理器的 [`TrEndpointHandler`] 实现。
///
/// `handle` 解码请求体（0 或 1 个 body 参数）、调用 step 函数、写回复。业务错误按
/// `TrReplyError` 映射成状态回复。取消令牌由 `may_cancel_with(ctx.cancel().child_token())`
/// 交给 step 函数，业务参数里不出现。
fn handler_impl_(
    names: &HandlerNames_,
    self_ty: Option<&Type>,
    method: &EndpointMethodModel_,
    alloc: &Option<AllocGeneric_>,
) -> syn::Result<::zyn::TokenStream> {
    if matches!(method.endpoint_.method_, MethodKind_::Pull) {
        return pull_handler_impl_(names, self_ty, method, alloc);
    }
    let handler_ident = &names.handler_ident;
    let step_async_ident = &names.step_async_ident;
    // `Head` / `Drop` 的回复不允许带体（协议约束）。这两类端点只写状态、丢弃返回值；
    // 错误也只写状态（错误体写不出去），这是 MPTP 的既定语义。
    let no_body = matches!(
        method.endpoint_.method_,
        MethodKind_::Head | MethodKind_::Drop
    );
    let (decode_stmts, param_args) = endpoint_param_stmts_(method, no_body, alloc)?;

    // step::new(...) 的实参：controller 在最前面放 `&self.svc_`，自由函数为空。
    let mut call_args = Vec::new();
    if self_ty.is_some() {
        call_args.push(quote!(&self.svc_));
    }
    call_args.extend(param_args);

    let ok_write = if no_body {
        quote!(ctx.session_mut().response(Status::Ok).no_body_async().await?;)
    } else if self_ty.is_some() {
        let info_expr = endpoint_info_expr_(method)?;
        let access_method = access_method_expr_(method.endpoint_.method_);
        quote! {
            let info_ = #info_expr;
            write_typed_value_async(
                ctx.session_mut(),
                Status::Ok,
                #access_method,
                &info_,
                &value,
            )
            .await?;
        }
    } else {
        quote!(write_ok_async(ctx.session_mut(), &value).await?;)
    };
    let err_write = if no_body {
        quote!(ctx.session_mut().response(status).no_body_async().await?;)
    } else {
        quote!(write_status_async(ctx.session_mut(), status, message).await?;)
    };

    let (impl_generics, handler_ty, extra_bounds) = match (self_ty, alloc) {
        (Option::Some(self_ty), Option::Some(alloc)) => {
            let b = &alloc.ident_;
            let user_bounds = alloc_user_bounds_predicate_(alloc);
            (
                quote!(<C, #b, A>),
                quote!(#handler_ident<#b, A>),
                quote!(
                    #user_bounds
                    A: AllocatorClone + Send + Sync + 'static,
                    #self_ty: Send + Sync + 'static,
                ),
            )
        }
        (Option::Some(self_ty), Option::None) => (
            quote!(<C, B, A>),
            quote!(#handler_ident<A>),
            quote!(
                A: AllocatorClone + Send + Sync + 'static,
                #self_ty: Send + Sync + 'static,
            ),
        ),
        (Option::None, _) => (quote!(<C, B>), quote!(#handler_ident), quote!()),
    };
    Result::Ok(quote! {
        #[doc(hidden)]
        impl #impl_generics TrEndpointHandler<C, B> for #handler_ty
        where
            C: TrConfig<B>,
            B: TrBumpListAlloc + AllocatorClone + Send + Sync,
            #extra_bounds
        {
            fn handle<'f, 'x>(
                &'x self,
                ctx: &'x mut MptpContext<'f, C, B>,
            ) -> impl Future<Output = Result<(), ServeError>> + 'x
            where
                'f: 'x,
            {
                async move {
                    #(#decode_stmts)*
                    let result = #step_async_ident::new(#(#call_args),*)
                        .may_cancel_with(ctx.cancel().child_token())
                        .await;
                    match result {
                        Ok(value) => {
                            let _ = &value;
                            #ok_write
                        }
                        Err(error) => {
                            let status = TrReplyError::status(&error);
                            let message = TrReplyError::message(&error);
                            #err_write
                        }
                    }
                    Result::Ok(())
                }
            }
        }
    })
}

/// 生成 `install_into`：把每个端点处理器注册进 [`RadixRouter`]。
fn install_into_(
    self_ident: &syn::Ident,
    model: &ControllerModel_,
) -> syn::Result<::zyn::TokenStream> {
    let self_ty = &model.self_ty_;
    let controller = &model.controller_;
    let alloc = &model.alloc_generic_;
    let service_name = self_ident.to_string();
    let controller_lit = LitStr::new(controller, proc_macro2::Span::call_site());
    let service_lit = LitStr::new(&service_name, proc_macro2::Span::call_site());
    let middlewares = model
        .middlewares_
        .iter()
        .map(|middleware| {
            quote! {
                let router = router.use_middleware(#middleware);
            }
        })
        .collect::<Vec<_>>();
    let middleware_bounds = model
        .middlewares_
        .iter()
        .map(|middleware| {
            quote! {
                #middleware: ::mptp_serving::TrMiddleware<C, B>,
            }
        })
        .collect::<Vec<_>>();
    let contract_meta = format_ident!("{}ContractMeta", self_ident);
    let bindings = model
        .methods_
        .iter()
        .map(|method| {
            let handler_ident = handler_ident_(self_ident, &method.ident_);
            let path = full_path_lit_(controller, &method.endpoint_.path_);
            let method_set = method_set_expr_(method.endpoint_.method_);
            let info_ident = if alloc.is_some() {
                contract_info_const_ident_(method)
            } else {
                endpoint_info_const_ident_(method)
            };
            let info_expr = if let Some(alloc) = alloc {
                let b = &alloc.ident_;
                quote!(#contract_meta::<#b>::#info_ident)
            } else {
                quote!(#info_ident)
            };
            let operation = LitStr::new(&raw_ident_name_(&method.ident_), method.ident_.span());
            let metadata = quote! {
                .with_metadata(#info_expr)
                .with_metadata(RpcEndpointInfo {
                    namespace: #controller_lit,
                    service: #service_lit,
                    operation: #operation,
                    pattern: #path,
                })
            };
            Result::Ok(quote! {
                .bind_endpoint(Endpoint::new(
                    #path,
                    #method_set,
                    Arc::new_in(
                        #handler_ident { svc_: svc.clone() },
                        alloc.clone(),
                    ),
                ) #metadata)?
            })
        })
        .collect::<syn::Result<Vec<_>>>()?;

    let (install_generics, extra_where) = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            let user_bounds = alloc_user_bounds_predicate_(alloc);
            (
                quote!(C, #b, A),
                quote! {
                    #user_bounds
                    #b: ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
                        + AllocatorClone
                        + Send
                        + Sync,
                },
            )
        }
        Option::None => (quote!(C, B, A), quote!()),
    };

    Result::Ok(quote! {
        #[doc(hidden)]
        pub fn install_into<#install_generics>(
            router: RadixRouter<C, B>,
            svc: Shared<#self_ty, A>,
        ) -> Result<
            RadixRouter<C, B>,
            ::mptp_serving::x_deps::matchit_route::InsertError,
        >
        where
            C: TrConfig<B> + 'static,
            B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'static,
            A: AllocatorClone + Send + Sync + 'static,
            #extra_where
            #(#middleware_bounds)*
            #self_ty: Send + Sync + 'static,
        {
            let alloc = Arc::allocator(router.root()).clone();
            #(#middlewares)*
            let router = router #(#bindings)*;
            Result::Ok(router)
        }
    })
}

/// 生成一个 `Pull` 端点的流处理器：解码路径参数 → 调方法取迭代器 → 逐项写后缀流。
fn pull_handler_impl_(
    names: &HandlerNames_,
    self_ty: Option<&Type>,
    method: &EndpointMethodModel_,
    alloc: &Option<AllocGeneric_>,
) -> syn::Result<::zyn::TokenStream> {
    let handler_ident = &names.handler_ident;
    let method_ident = &method.ident_;
    stream_item_ty_(method)?;
    let (decode_stmts, call_args) = endpoint_param_stmts_(method, true, alloc)?;
    // 自由函数的调用接收者为空；controller 是 `self.svc_.`。
    let receiver = match self_ty {
        Option::Some(_) => quote!(self.svc_.),
        Option::None => quote!(),
    };
    let info_expr = endpoint_info_expr_(method)?;

    let (impl_generics, handler_ty, extra_bounds) = match (self_ty, alloc) {
        (Option::Some(self_ty), Option::Some(alloc)) => {
            let b = &alloc.ident_;
            let user_bounds = alloc_user_bounds_predicate_(alloc);
            (
                quote!(<C, #b, A>),
                quote!(#handler_ident<#b, A>),
                quote!(
                    #user_bounds
                    A: AllocatorClone + Send + Sync + 'static,
                    #self_ty: Send + Sync + 'static,
                ),
            )
        }
        (Option::Some(self_ty), Option::None) => (
            quote!(<C, B, A>),
            quote!(#handler_ident<A>),
            quote!(
                A: AllocatorClone + Send + Sync + 'static,
                #self_ty: Send + Sync + 'static,
            ),
        ),
        (Option::None, _) => (quote!(<C, B>), quote!(#handler_ident), quote!()),
    };
    Result::Ok(quote! {
        #[doc(hidden)]
        impl #impl_generics TrEndpointHandler<C, B> for #handler_ty
        where
            C: TrConfig<B>,
            B: TrBumpListAlloc + AllocatorClone + Send + Sync,
            #extra_bounds
        {
            fn handle<'f, 'x>(
                &'x self,
                ctx: &'x mut MptpContext<'f, C, B>,
            ) -> impl Future<Output = Result<(), ServeError>> + 'x
            where
                'f: 'x,
            {
                async move {
                    let cancel = ctx.cancel().child_token();
                    #(#decode_stmts)*
                    let mut iter: _ = #receiver #method_ident(#(#call_args),*);
                    let info = #info_expr;
                    let mut stream = typed_response(
                        ctx.session_mut(),
                        Status::Ok,
                        AccessMethod::Pull,
                        &info,
                    )
                    .suffix_stream_async()
                    .may_cancel_with(cancel.child_token())
                    .await?;
                    loop {
                        match iter.next_async().may_cancel_with(cancel.child_token()).await {
                            Result::Ok(item) => {
                                write_stream_item_async(&mut stream, &item).await?;
                            }
                            Result::Err(_) => break,
                        }
                    }
                    let _ = stream.finish_async().await;
                    Result::Ok(())
                }
            }
        }
    })
}

/// `Pull` 端点的类型头元信息：响应 suffix item 类型 + 期望的 `Accept`。
fn pull_info_expr_(item_ty: &Type) -> ::zyn::TokenStream {
    quote! {
        ::rpc_core_v1::stream::RpcDataTypeInfo::new(
            ::rpc_core_v1::stream::BodyCodec::MsgPack,
        )
        .with_response_suffix(
            <#item_ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
        )
        .with_accept(
            ::rpc_core_v1::stream::AcceptType::new(
                ::rpc_core_v1::stream::BodyCodec::MsgPack,
                ::core::option::Option::Some(
                    <#item_ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
                ),
            ),
        )
    }
}

/// 一个端点业务参数里的请求体参数（若有）。
fn body_param_(method: &EndpointMethodModel_) -> Option<&EndpointParam_> {
    method
        .params_
        .iter()
        .find(|param| param.source_ == ParamSource_::Body)
}

/// 生成端点参数提取语句与调用实参。
///
/// 非 body 参数先提取（读上下文，不消费 body），body 参数最后解码；调用实参仍按方法
/// 原始参数顺序排列。`no_body_reply` 为真时（Head/Drop/Pull）提取失败只写状态、不写
/// 错误体，与协议的无体回复语义一致。
fn endpoint_param_stmts_(
    method: &EndpointMethodModel_,
    no_body_reply: bool,
    alloc: &Option<AllocGeneric_>,
) -> syn::Result<(Vec<::zyn::TokenStream>, Vec<::zyn::TokenStream>)> {
    let mut stmts = Vec::new();
    let mut body_stmt = Option::None;
    let mut args_by_index: Vec<Option<::zyn::TokenStream>> =
        Vec::with_capacity(method.params_.len());

    for param in &method.params_ {
        let ident = &param.ident_;
        let ty = &param.ty_;
        match param.source_ {
            ParamSource_::Path => {
                let wire = param
                    .wire_name_
                    .as_deref()
                    .expect("路径参数已由分析层保证有 wire 名");
                let wire_lit = LitStr::new(wire, proc_macro2::Span::call_site());
                let reject_bad = if no_body_reply {
                    quote! {
                        let _ = &err;
                        ctx.session_mut()
                            .response(Status::BadRequest)
                            .no_body_async()
                            .await?;
                        return Result::Ok(());
                    }
                } else {
                    quote! {
                        let message_ = ::alloc::format!(
                            "非法路径参数 `{}`: {}",
                            #wire_lit,
                            err,
                        );
                        write_status_async(
                            ctx.session_mut(),
                            Status::BadRequest,
                            message_,
                        )
                        .await?;
                        return Result::Ok(());
                    }
                };
                let reject_missing = if no_body_reply {
                    quote! {
                        ctx.session_mut()
                            .response(Status::BadRequest)
                            .no_body_async()
                            .await?;
                        return Result::Ok(());
                    }
                } else {
                    quote! {
                        let message_ = ::alloc::format!(
                            "缺少路径参数 `{}`",
                            #wire_lit,
                        );
                        write_status_async(
                            ctx.session_mut(),
                            Status::BadRequest,
                            message_,
                        )
                        .await?;
                        return Result::Ok(());
                    }
                };
                stmts.push(quote! {
                    let #ident: #ty = {
                        let parsed_ = {
                            let base_ = ::mptp_serving::ControllerBase::new(&mut *ctx);
                            base_.route_param_typed::<#ty>(#wire_lit)
                        };
                        match parsed_ {
                            Option::Some(Result::Ok(value)) => value,
                            Option::Some(Result::Err(err)) => {
                                #reject_bad
                            }
                            Option::None => {
                                #reject_missing
                            }
                        }
                    };
                });
                args_by_index.push(Option::Some(quote!(#ident)));
            }
            ParamSource_::Header => {
                let wire = param
                    .wire_name_
                    .as_deref()
                    .expect("请求头参数已由分析层保证有 wire 名");
                let wire_lit = LitStr::new(wire, proc_macro2::Span::call_site());
                let reject_value = if no_body_reply {
                    quote! {
                        let _ = &err;
                        ctx.session_mut()
                            .response(Status::BadRequest)
                            .no_body_async()
                            .await?;
                        return Result::Ok(());
                    }
                } else {
                    quote! {
                        let message_ = ::alloc::format!(
                            "非法请求头 `{}`: {}",
                            #wire_lit,
                            err,
                        );
                        write_status_async(
                            ctx.session_mut(),
                            Status::BadRequest,
                            message_,
                        )
                        .await?;
                        return Result::Ok(());
                    }
                };
                let reject_missing = if no_body_reply {
                    quote! {
                        ctx.session_mut()
                            .response(Status::BadRequest)
                            .no_body_async()
                            .await?;
                        return Result::Ok(());
                    }
                } else {
                    quote! {
                        let message_ = ::alloc::format!(
                            "缺少请求头 `{}`",
                            #wire_lit,
                        );
                        write_status_async(
                            ctx.session_mut(),
                            Status::BadRequest,
                            message_,
                        )
                        .await?;
                        return Result::Ok(());
                    }
                };
                stmts.push(quote! {
                    let #ident: #ty = {
                        let parsed_ = {
                            let base_ = ::mptp_serving::ControllerBase::new(&mut *ctx);
                            base_.header::<#ty>(#wire_lit)
                        };
                        match parsed_ {
                            Option::Some(Result::Ok(value)) => value,
                            Option::Some(Result::Err(err)) => {
                                #reject_value
                            }
                            Option::None => {
                                #reject_missing
                            }
                        }
                    };
                });
                args_by_index.push(Option::Some(quote!(#ident)));
            }
            ParamSource_::Body => {
                let reject = if no_body_reply {
                    quote! {
                        let _ = &err;
                        ctx.session_mut()
                            .response(Status::BadRequest)
                            .no_body_async()
                            .await?;
                        return Result::Ok(());
                    }
                } else {
                    quote! {
                        write_status_async(
                            ctx.session_mut(),
                            Status::BadRequest,
                            ::alloc::string::ToString::to_string(&err),
                        )
                        .await?;
                        return Result::Ok(());
                    }
                };
                let uses_alloc = alloc
                    .as_ref()
                    .is_some_and(|alloc| type_mentions_ident_(ty, &alloc.ident_));
                let decode_alloc = if uses_alloc {
                    quote! {
                        let decode_alloc_ = ctx.bump_clone();
                    }
                } else {
                    quote! {
                        let decode_alloc_ = ::alloc::alloc::Global;
                    }
                };
                body_stmt = Option::Some(quote! {
                    #decode_alloc
                    let #ident: #ty = match decode_body_async(ctx.session_mut(), decode_alloc_).await {
                        Result::Ok(value) => value,
                        Result::Err(err) => {
                            #reject
                        }
                    };
                });
                args_by_index.push(Option::Some(quote!(#ident)));
            }
            ParamSource_::Parts => {
                let reject = if no_body_reply {
                    quote! {
                        let status_ = ::mptp_serving::TrExtractionRejection::status(&rejection_);
                        ctx.session_mut().response(status_).no_body_async().await?;
                        return Result::Ok(());
                    }
                } else {
                    quote! {
                        let status_ = ::mptp_serving::TrExtractionRejection::status(&rejection_);
                        let message_ = ::mptp_serving::TrExtractionRejection::message(&rejection_);
                        write_status_async(
                            ctx.session_mut(),
                            status_,
                            ::alloc::string::ToString::to_string(message_),
                        )
                        .await?;
                        return Result::Ok(());
                    }
                };
                stmts.push(quote! {
                    let #ident: #ty = match <#ty as ::mptp_serving::TrFromRequestParts<C, B>>::from_request_parts(&*ctx) {
                        Result::Ok(value) => value,
                        Result::Err(rejection_) => {
                            #reject
                        }
                    };
                });
                args_by_index.push(Option::Some(quote!(#ident)));
            }
        }
    }
    if let Option::Some(stmt) = body_stmt {
        stmts.push(stmt);
    }
    let args = args_by_index
        .into_iter()
        .map(|arg| arg.expect("每个参数都已生成实参"))
        .collect();
    Result::Ok((stmts, args))
}

/// 一个端点类型头常量的隐藏模块内名字。
fn endpoint_info_const_ident_(method: &EndpointMethodModel_) -> syn::Ident {
    format_ident!("{}_INFO_", upper_snake_(&method.ident_))
}

/// controller 公共契约 / 泛型契约元信息里端点类型头常量名（`{METHOD}_INFO`）。
fn contract_info_const_ident_(method: &EndpointMethodModel_) -> syn::Ident {
    format_ident!("{}_INFO", upper_snake_(&method.ident_))
}

/// 生成一个端点的 `RpcDataTypeInfo` 表达式。
///
/// - Pull：响应 suffix 类型 + 期望 `Accept`（strict）。
/// - 其他端点：有 body 参数时写请求 body 类型；View/Post/Call 写响应 body 类型与
///   `Accept`。controller unary 先使用 `TypePolicy::Optional`，兼容尚未发 `Data_Type_Id`
///   的旧客户端；头存在但类型不匹配仍由中间件拒绝。
fn endpoint_info_expr_(method: &EndpointMethodModel_) -> syn::Result<::zyn::TokenStream> {
    if matches!(method.endpoint_.method_, MethodKind_::Pull) {
        let item_ty = stream_item_ty_(method)?;
        return Result::Ok(pull_info_expr_(&item_ty));
    }

    let mut expr = quote! {
        ::rpc_core_v1::stream::RpcDataTypeInfo::new(
            ::rpc_core_v1::stream::BodyCodec::MsgPack,
        )
    };
    if let Option::Some(body) = body_param_(method) {
        let ty = &body.ty_;
        expr = quote! {
            #expr.with_request_body(
                <#ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
            )
        };
    }
    let no_response_body = matches!(
        method.endpoint_.method_,
        MethodKind_::Head | MethodKind_::Drop
    );
    if !no_response_body {
        let response_ty = success_ty_(method)?;
        expr = quote! {
            #expr
                .with_response_body(
                    <#response_ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
                )
                .with_accept(
                    ::rpc_core_v1::stream::AcceptType::new(
                        ::rpc_core_v1::stream::BodyCodec::MsgPack,
                        ::core::option::Option::Some(
                            <#response_ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
                        ),
                    ),
                )
        };
    }
    Result::Ok(quote! {
        #expr.with_policy(::rpc_core_v1::stream::TypePolicy::Optional)
    })
}

/// 从 `impl TrAsyncIterator<Item = T, Err = E>` 返回类型里取 item 类型 `T`。
fn stream_item_ty_(method: &EndpointMethodModel_) -> syn::Result<Type> {
    let ReturnType::Type(_, ty) = &method.sig_.output else {
        return Result::Err(syn::Error::new(
            method.sig_.ident.span(),
            "`Pull` 端点必须返回 `impl TrAsyncIterator<Item = T, Err = E>`",
        ));
    };
    let Type::ImplTrait(impl_trait) = &**ty else {
        return Result::Err(syn::Error::new(
            ty.span(),
            "`Pull` 端点必须返回 `impl TrAsyncIterator<Item = T, Err = E>`",
        ));
    };
    for bound in &impl_trait.bounds {
        let TypeParamBound::Trait(trait_bound) = bound else {
            continue;
        };
        let Some(segment) = trait_bound.path.segments.last() else {
            continue;
        };
        if segment.ident != "TrAsyncIterator" {
            continue;
        }
        let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
            continue;
        };
        for arg in &args.args {
            let syn::GenericArgument::AssocType(assoc) = arg else {
                continue;
            };
            if assoc.ident == "Item" {
                return Result::Ok(assoc.ty.clone());
            }
        }
    }
    Result::Err(syn::Error::new(
        method.sig_.ident.span(),
        "`Pull` 端点必须返回 `impl TrAsyncIterator<Item = T, Err = E>`",
    ))
}

/// 访问方法种类 → [`MethodSet`] 表达式。
fn method_set_expr_(kind: MethodKind_) -> ::zyn::TokenStream {
    match kind {
        MethodKind_::Call => quote!(MethodSet::CALL),
        MethodKind_::View => quote!(MethodSet::VIEW),
        MethodKind_::Head => quote!(MethodSet::HEAD),
        MethodKind_::Post => quote!(MethodSet::POST),
        MethodKind_::Drop => quote!(MethodSet::DROP),
        MethodKind_::Push => quote!(MethodSet::PUSH),
        MethodKind_::Pull => quote!(MethodSet::PULL),
    }
}

/// 组合 controller 基础路径与端点相对路径，返回一个字符串字面量。
///
/// 相对路径 `"."` 表示 controller 的根本身，直接得到 controller 基础路径。
fn full_path_lit_(controller: &str, path: &str) -> syn::LitStr {
    let full = if path == "." {
        controller.to_string()
    } else if controller.is_empty() {
        path.to_string()
    } else {
        format!("{}/{}", controller, path)
    };
    syn::LitStr::new(&full, proc_macro2::Span::call_site())
}

/// 从端点相对路径里找到指定参数名的原始 `{...}` 占位文本。
///
/// 例如 `rooms/{*rest}` 的参数名是 `rest`，占位文本仍是 `{*rest}`。找不到时回退为
/// `{name}`，由服务端路由匹配在运行期暴露配置错误。
fn path_placeholder_lit_(path: &str, wire: &str) -> syn::LitStr {
    let chars: Vec<char> = path.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '{' {
            if chars.get(index + 1) == Option::Some(&'{') {
                index += 2usize;
                continue;
            }
            let mut end = index + 1usize;
            let mut name = String::new();
            while end < chars.len() && chars[end] != '}' {
                name.push(chars[end]);
                end += 1usize;
            }
            if end < chars.len() {
                if name.trim().trim_start_matches('*') == wire {
                    let raw: String = chars[index..=end].iter().collect();
                    return syn::LitStr::new(&raw, proc_macro2::Span::call_site());
                }
                index = end + 1usize;
                continue;
            }
        }
        index += 1usize;
    }
    syn::LitStr::new(&format!("{{{wire}}}"), proc_macro2::Span::call_site())
}

/// 生成 controller 的客户端代理：`{Self}Rpc<'a, C, P[, B]>` + 构造器 + 各端点方法。
fn client_proxy_(
    self_ident: &syn::Ident,
    model: &ControllerModel_,
) -> syn::Result<::zyn::TokenStream> {
    let proxy_ident = format_ident!("{}Rpc", self_ident);
    let alloc = &model.alloc_generic_;
    let methods = model
        .methods_
        .iter()
        .filter(|method| !matches!(method.endpoint_.method_, MethodKind_::Pull))
        .map(|method| controller_client_method_(self_ident, model, method))
        .collect::<syn::Result<Vec<_>>>()?;
    let (struct_generics, b, where_extra, proxy_ty) = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            let user_bounds = alloc_user_bounds_predicate_(alloc);
            (
                quote!('a, C, P, #b),
                quote!(#b),
                quote! {
                    #user_bounds
                    #b: ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
                        + ::core::alloc::AllocatorClone
                        + Send
                        + Sync,
                },
                quote!(#proxy_ident<'a, C, P, #b>),
            )
        }
        Option::None => (
            quote!('a, C, P),
            quote!(::rpc_core_v1::x_deps::mptp_smux::DefaultBump),
            quote!(),
            quote!(#proxy_ident<'a, C, P>),
        ),
    };

    Result::Ok(quote! {
        #[doc(hidden)]
        pub struct #proxy_ident<#struct_generics>
        where
            C: ::rpc_core_v1::client::TrRpcClientConfig<#b>,
            P: ::rpc_core_v1::client::TrMptpPluginsManager,
            #where_extra
        {
            client_: &'a ::rpc_core_v1::client::PluggableMptpClient<C, P, #b>,
        }

        #[doc(hidden)]
        pub fn rpc<#struct_generics>(
            client: &'a ::rpc_core_v1::client::PluggableMptpClient<C, P, #b>,
        ) -> #proxy_ty
        where
            C: ::rpc_core_v1::client::TrRpcClientConfig<#b>,
            P: ::rpc_core_v1::client::TrMptpPluginsManager,
            #where_extra
        {
            #proxy_ident { client_: client }
        }

        #[doc(hidden)]
        impl<#struct_generics> #proxy_ty
        where
            C: ::rpc_core_v1::client::TrRpcClientConfig<#b>,
            P: ::rpc_core_v1::client::TrMptpPluginsManager,
            #where_extra
        {
            #(#methods)*
        }
    })
}

/// 生成一个客户端代理方法。
///
/// 代理参数包含 path / header / body 三类客户端可见来源；`from = "parts"` 是服务端
/// 提取器，不出现在客户端方法参数里。路径占位按参数值替换，请求头按声明写入与客户端
/// 同 arena 的 `Headers<B>`，body 仍是唯一的整体载荷。
fn controller_client_method_(
    self_ident: &syn::Ident,
    model: &ControllerModel_,
    method: &EndpointMethodModel_,
) -> syn::Result<::zyn::TokenStream> {
    let alloc = &model.alloc_generic_;
    let controller = &model.controller_;
    let method_ident = &method.ident_;
    let b = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            quote!(#b)
        }
        Option::None => quote!(::rpc_core_v1::x_deps::mptp_smux::DefaultBump),
    };
    let mut signature_args = Vec::new();
    let mut path_replacements = Vec::new();
    let mut header_writes = Vec::new();
    let mut body_arg = Option::None;
    for param in &method.params_ {
        let ident = &param.ident_;
        let ty = &param.ty_;
        match param.source_ {
            ParamSource_::Path => {
                signature_args.push(quote!(, #ident: #ty));
                let wire = param
                    .wire_name_
                    .as_deref()
                    .expect("路径参数已由分析层保证有 wire 名");
                let placeholder = path_placeholder_lit_(&method.endpoint_.path_, wire);
                path_replacements.push(quote! {
                    location_ = location_.replace(
                        #placeholder,
                        &::alloc::string::ToString::to_string(&#ident),
                    );
                });
            }
            ParamSource_::Header => {
                signature_args.push(quote!(, #ident: #ty));
                let wire = param
                    .wire_name_
                    .as_deref()
                    .expect("请求头参数已由分析层保证有 wire 名");
                let wire_lit = LitStr::new(wire, proc_macro2::Span::call_site());
                header_writes.push(quote! {
                    headers_.set_text_named(
                        #wire_lit,
                        ::alloc::string::ToString::to_string(&#ident),
                    );
                });
            }
            ParamSource_::Body => {
                signature_args.push(quote!(, #ident: #ty));
                body_arg = Option::Some(quote!(#ident));
            }
            ParamSource_::Parts => {
                // 服务端提取器（AuthIdentity / App<T> / Conn<T> 等）不经过线上传输。
            }
        }
    }
    let request_arg = body_arg.unwrap_or_else(|| quote!(()));
    let output_ty = success_ty_(method)?;
    let path = full_path_lit_(controller, &method.endpoint_.path_);
    let location_init = if path_replacements.is_empty() {
        quote! {
            let location_ = ::alloc::string::String::from(#path);
        }
    } else {
        quote! {
            let mut location_ = ::alloc::string::String::from(#path);
            #(#path_replacements)*
        }
    };
    let headers_init = if header_writes.is_empty() {
        quote! {
            let headers_ = ::core::option::Option::<
                ::rpc_core_v1::x_deps::mptp_wire::Headers<#b>,
            >::None;
        }
    } else {
        quote! {
            let alloc_ = ::core::borrow::Borrow::<#b>::borrow(self.client_).clone();
            let mut headers_ =
                ::rpc_core_v1::x_deps::mptp_wire::Headers::<#b>::new_in(alloc_.clone());
            #(#header_writes)*
            let headers_ = ::core::option::Option::Some(headers_);
        }
    };
    let access_method = access_method_expr_(method.endpoint_.method_);
    let info_expr = if alloc.is_some() {
        let contract_meta = format_ident!("{}ContractMeta", self_ident);
        let info_ident = contract_info_const_ident_(method);
        quote!(#contract_meta::<#b>::#info_ident)
    } else {
        let info_ident = endpoint_info_const_ident_(method);
        quote!(#info_ident)
    };
    let decode_alloc = client_decode_alloc_tokens_(alloc, &output_ty, quote!(self.client_), &b);

    // `Head` / `Drop` 的回复没有体：用 no-body 入口，否则客户端会尝试解码一个不存在的
    // 回复体（`RpcResult<()>` 的 `()` 需要 1 个 msgpack nil 字节）。
    let call = if matches!(
        method.endpoint_.method_,
        MethodKind_::Head | MethodKind_::Drop
    ) {
        quote! {
            ::rpc_core_v1::client::call_endpoint_no_body_with_headers_async(
                self.client_,
                #access_method,
                location_,
                #request_arg,
                headers_,
            )
        }
    } else {
        quote! {
            ::rpc_core_v1::client::call_endpoint_typed_with_owned_location_async::<
                _,
                _,
                #b,
                _,
                _,
                #output_ty,
            >(
                self.client_,
                #access_method,
                location_,
                #info_expr,
                #request_arg,
                headers_,
                #decode_alloc,
            )
        }
    };

    Result::Ok(quote! {
        #[doc(hidden)]
        pub fn #method_ident<'f>(&'f self #(#signature_args)*)
            -> impl ::rpc_core_v1::x_deps::abs_cancel::TrMayCancel<
                'f,
                MayCancelOutput = ::rpc_core_v1::messaging::RpcResult<#output_ty>
            > + 'f
        {
            #location_init
            #headers_init
            #call
        }
    })
}

/// 从 `Result<T, E>` 返回类型里取成功类型 `T`。
fn success_ty_(method: &EndpointMethodModel_) -> syn::Result<Type> {
    let ReturnType::Type(_, ty) = &method.sig_.output else {
        return Result::Err(syn::Error::new(
            method.sig_.ident.span(),
            "客户端代理要求端点方法返回 `Result<T, E>`",
        ));
    };
    let Type::Path(type_path) = &**ty else {
        return Result::Err(syn::Error::new(
            ty.span(),
            "客户端代理要求端点方法返回 `Result<T, E>`",
        ));
    };
    let Some(segment) = type_path.path.segments.last() else {
        return Result::Err(syn::Error::new(
            ty.span(),
            "客户端代理要求端点方法返回 `Result<T, E>`",
        ));
    };
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Result::Err(syn::Error::new(
            segment.span(),
            "客户端代理要求端点方法返回 `Result<T, E>`",
        ));
    };
    let Some(syn::GenericArgument::Type(ok_ty)) = args.args.first() else {
        return Result::Err(syn::Error::new(
            segment.span(),
            "客户端代理要求端点方法返回 `Result<T, E>`",
        ));
    };
    Result::Ok(ok_ty.clone())
}

/// 访问方法种类 → [`AccessMethod`] 表达式。
fn access_method_expr_(kind: MethodKind_) -> ::zyn::TokenStream {
    match kind {
        MethodKind_::Call => {
            quote!(::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::Call)
        }
        MethodKind_::View => {
            quote!(::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::View)
        }
        MethodKind_::Head => {
            quote!(::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::Head)
        }
        MethodKind_::Post => {
            quote!(::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::Post)
        }
        MethodKind_::Drop => {
            quote!(::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::Drop)
        }
        MethodKind_::Push => {
            quote!(::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::Push)
        }
        MethodKind_::Pull => {
            quote!(::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::Pull)
        }
    }
}

/// 把方法体里的 `self` 重写成 `svc`。
struct SelfToSvc_;

impl VisitMut for SelfToSvc_ {
    fn visit_expr_path_mut(&mut self, expr_path: &mut zyn::syn::ExprPath) {
        if expr_path.qself.is_none() && expr_path.path.is_ident("self") {
            expr_path.path = zyn::syn::parse_quote!(svc);
        }
        visit_mut::visit_expr_path_mut(self, expr_path);
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// Call service trait：#[rpc(service = "...", api = X)]
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 展开一个 Call service trait。
///
/// 生成内容（都写在 trait 所在模块里）：
///
/// - 原 trait + 每方法 `__Req_<operation>` 关联类型 + `__Call` 关联类型；
/// - 零大小 marker `X` 与 `TrRpcInterface::PREFIX`；
/// - 多参方法的 `__Req_*` 位置字段结构体；
/// - 请求枚举 `XxxServiceCall`（变体线上名 = 方法名）；
/// - 每方法 `RpcDataTypeInfo`、方法表 `RpcServiceInfo`；
/// - `ClientProxy` 的 trait impl（每方法构造枚举变体，调用
///   `call_endpoint_typed_with_headers_async`，把代理级请求头一并带上）。
pub(crate) fn expand_service_(model: &ServiceModel_) -> syn::Result<zyn::Output> {
    let trait_item = service_trait_item_(model);
    let marker = service_marker_(model);
    let payloads = model
        .methods_
        .iter()
        .filter(|method| matches!(method.payload_, PayloadShape_::Struct))
        .map(|method| payload_struct_(method, &model.alloc_generic_))
        .collect::<Vec<_>>();
    let call_enum = service_call_enum_(model);
    let metadata = if model.alloc_generic_.is_some() {
        service_meta_type_(model)
    } else {
        let infos = model
            .methods_
            .iter()
            .map(|method| service_method_info_(model, method))
            .collect::<Vec<_>>();
        let methods_table = service_methods_table_(model);
        let service_info = service_info_const_(model);
        quote! {
            #(#infos)*
            #methods_table
            #service_info
        }
    };
    let client = service_client_impl_(model)?;

    Result::Ok(
        quote! {
            #trait_item
            #marker
            #(#payloads)*
            #call_enum
            #metadata
            #client
        }
        .into(),
    )
}

/// 原 trait + 隐藏关联类型（`__Req_*` / `__Call`）。
fn service_trait_item_(model: &ServiceModel_) -> syn::ItemTrait {
    let mut item = model.trait_item_.clone();
    let alloc = &model.alloc_generic_;
    for method in &model.methods_ {
        let cfg = &method.cfg_attrs_;
        let req_ident = &method.req_assoc_ident_;
        let default_ty = match method.payload_ {
            PayloadShape_::Unit => quote!(()),
            PayloadShape_::Single => {
                let ty = &method.params_[0].owned_ty_;
                quote!(#ty)
            }
            PayloadShape_::Struct => {
                if payload_struct_is_generic_(method, alloc) {
                    let b = &alloc.as_ref().expect("泛型载荷必有 allocator").ident_;
                    quote!(self::#req_ident<#b>)
                } else {
                    quote!(self::#req_ident)
                }
            }
        };
        let assoc: syn::TraitItem = syn::parse_quote! {
            #(#cfg)*
            #[doc(hidden)]
            #[allow(non_camel_case_types)]
            type #req_ident = #default_ty;
        };
        item.items.push(assoc);
    }
    let call_enum = &model.call_enum_ident_;
    let call_default = if service_call_enum_is_generic_(model) {
        let b = &alloc.as_ref().expect("泛型请求枚举必有 allocator").ident_;
        quote!(self::#call_enum<#b>)
    } else {
        quote!(self::#call_enum)
    };
    item.items.push(syn::parse_quote! {
        #[doc(hidden)]
        type __Call = #call_default;
    });
    item
}

/// 零大小 marker + `TrRpcInterface::PREFIX`。
fn service_marker_(model: &ServiceModel_) -> ::zyn::TokenStream {
    let vis = &model.trait_item_.vis;
    let api = &model.api_;
    let prefix = LitStr::new(&model.prefix_, proc_macro2::Span::call_site());
    quote! {
        /// Call service 的客户端挂载点；`client.call::<Self>()` 用它选择服务前缀。
        #[derive(Clone, Copy, Debug)]
        #vis struct #api;

        impl ::rpc_core_v1::messaging::TrRpcInterface for #api {
            /// 完整服务前缀；Call 的 pattern 就是它。
            const PREFIX: &'static str = #prefix;
        }
    }
}

/// 一个多参方法的线上请求载荷结构体（位置字段 `f0..`）。
fn payload_struct_(method: &CallMethodModel_, alloc: &Option<AllocGeneric_>) -> ::zyn::TokenStream {
    let ident = &method.req_assoc_ident_;
    let cfg = &method.cfg_attrs_;
    let fields = method.params_.iter().enumerate().map(|(index, param)| {
        let field = format_ident!("f{}", index);
        let ty = &param.owned_ty_;
        let name = &param.ident_;
        quote! {
            #[doc = concat!("位置字段 `", stringify!(#field), "`，对应参数 `", stringify!(#name), "`。")]
            pub #field: #ty,
        }
    });
    let generics = if payload_struct_is_generic_(method, alloc) {
        let param = &alloc.as_ref().expect("泛型载荷必有 allocator").param_;
        quote!(<#param>)
    } else {
        quote!()
    };
    quote! {
        /// 多参方法的线上请求载荷：按位置编码的字段（参数名不进线上契约）。
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        #(#cfg)*
        #[derive(
            ::rpc_core_v1::x_deps::denco_macro::Decode,
            ::rpc_core_v1::x_deps::denco_macro::Encode,
            ::rpc_core_v1::x_deps::denco_macro::TrHasTypeId,
        )]
        pub struct #ident #generics {
            #(#fields)*
        }
    }
}

/// 请求枚举：变体线上名 = trait 方法名。
fn service_call_enum_(model: &ServiceModel_) -> ::zyn::TokenStream {
    let vis = &model.trait_item_.vis;
    let enum_ident = &model.call_enum_ident_;
    let alloc = &model.alloc_generic_;
    let enum_generic = service_call_enum_is_generic_(model);
    let generics = if enum_generic {
        let param = &alloc.as_ref().expect("泛型请求枚举必有 allocator").param_;
        quote!(<#param>)
    } else {
        quote!()
    };
    let b = alloc.as_ref().map(|alloc| alloc.ident_.clone());
    let variants = model.methods_.iter().map(|method| {
        let cfg = &method.cfg_attrs_;
        let variant = &method.variant_ident_;
        let operation = LitStr::new(&raw_ident_name_(&method.ident_), method.ident_.span());
        let payload = match method.payload_ {
            PayloadShape_::Unit => quote!(),
            PayloadShape_::Single => {
                let ty = &method.params_[0].owned_ty_;
                quote!((#ty))
            }
            PayloadShape_::Struct => {
                let req = &method.req_assoc_ident_;
                if enum_generic && payload_struct_is_generic_(method, alloc) {
                    let b = b.as_ref().expect("泛型载荷必有 allocator");
                    quote!((#req<#b>))
                } else {
                    quote!((#req))
                }
            }
        };
        quote! {
            #(#cfg)*
            #[denco(rename = #operation)]
            #variant #payload,
        }
    });
    quote! {
        /// Call service 的请求枚举；变体线上名 = trait 方法名。
        #[doc(hidden)]
        #[derive(
            ::rpc_core_v1::x_deps::denco_macro::Encode,
            ::rpc_core_v1::x_deps::denco_macro::Decode,
        )]
        #vis enum #enum_ident #generics {
            #(#variants)*
        }
    }
}

/// 一个方法的 `RpcDataTypeInfo` 常量。
fn service_method_info_(model: &ServiceModel_, method: &CallMethodModel_) -> ::zyn::TokenStream {
    let const_ident = info_const_ident_(&model.api_, method);
    let payload_ty = service_payload_ty_(method, &model.alloc_generic_);
    let response_ty = &method.response_ty_;
    let expr = data_type_info_expr_(payload_ty, response_ty);
    let cfg = &method.cfg_attrs_;
    let method_ident = &method.ident_;
    quote! {
        #[doc = concat!("`", stringify!(#method_ident), "` 的方法级类型头。")]
        #(#cfg)*
        pub const #const_ident: ::rpc_core_v1::stream::RpcDataTypeInfo = #expr;
    }
}

/// 带 allocator 泛型参数的 service 的元信息类型。
///
/// 类型指纹不依赖 B，但在泛型类型上读取 `TrDataTypeId` 必须指定一个 B；生成一个公开的
/// 泛型 helper 类型，让客户端/服务端各自在自己的 B 上求值同一组常量，不留下隐式 Global。
fn service_meta_type_(model: &ServiceModel_) -> ::zyn::TokenStream {
    let Some(alloc) = &model.alloc_generic_ else {
        return quote!();
    };
    let param = &alloc.param_;
    let b = &alloc.ident_;
    let api = &model.api_;
    let meta_ident = format_ident!("{}Meta", api);
    let methods_ident = format_ident!("{}_METHODS", upper_snake_(api));
    let info_ident = format_ident!("{}_INFO", upper_snake_(api));
    let consts = model.methods_.iter().map(|method| {
        let const_ident = info_const_ident_(api, method);
        let payload_ty = service_payload_ty_(method, &model.alloc_generic_);
        let response_ty = &method.response_ty_;
        let expr = data_type_info_expr_(payload_ty, response_ty);
        let cfg = &method.cfg_attrs_;
        let method_ident = &method.ident_;
        quote! {
            #[doc = concat!("`", stringify!(#method_ident), "` 的方法级类型头。")]
            #(#cfg)*
            pub const #const_ident: ::rpc_core_v1::stream::RpcDataTypeInfo = #expr;
        }
    });
    let entries = model.methods_.iter().map(|method| {
        let cfg = &method.cfg_attrs_;
        let operation = LitStr::new(&raw_ident_name_(&method.ident_), method.ident_.span());
        let info = info_const_ident_(api, method);
        quote! {
            #(#cfg)*
            ::rpc_core_v1::stream::RpcMethodInfo::new(#operation, Self::#info),
        }
    });
    quote! {
        /// Call service 的泛型 allocator 元信息入口：在指定 B 上求值方法级 / service 级类型头。
        #[allow(non_camel_case_types)]
        pub struct #meta_ident<#param>(::core::marker::PhantomData<fn() -> #b>);

        impl<#param> #meta_ident<#b> {
            #(#consts)*

            /// Call service 的方法表：operation + 方法级类型头。
            pub const #methods_ident: &'static [::rpc_core_v1::stream::RpcMethodInfo] = &[
                #(#entries)*
            ];

            /// Call service 的 service 级元信息：前缀 + 方法表。
            pub const #info_ident: ::rpc_core_v1::stream::RpcServiceInfo =
                ::rpc_core_v1::stream::RpcServiceInfo::new(
                    <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                    <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                    Self::#methods_ident,
                );
        }
    }
}

/// trait 侧的方法载荷类型表达式。
fn service_payload_ty_(
    method: &CallMethodModel_,
    alloc: &Option<AllocGeneric_>,
) -> ::zyn::TokenStream {
    match method.payload_ {
        PayloadShape_::Unit => quote!(()),
        PayloadShape_::Single => {
            let ty = &method.params_[0].owned_ty_;
            quote!(#ty)
        }
        PayloadShape_::Struct => {
            let req = &method.req_assoc_ident_;
            if payload_struct_is_generic_(method, alloc) {
                let b = &alloc.as_ref().expect("泛型载荷必有 allocator").ident_;
                quote!(#req<#b>)
            } else {
                quote!(#req)
            }
        }
    }
}

/// 方法级 `RpcDataTypeInfo` 表达式。
fn data_type_info_expr_(payload_ty: ::zyn::TokenStream, response_ty: &Type) -> ::zyn::TokenStream {
    quote! {
        ::rpc_core_v1::stream::RpcDataTypeInfo::new(::rpc_core_v1::stream::BodyCodec::MsgPack)
            .with_request_body(
                <#payload_ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
            )
            .with_response_body(
                <#response_ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
            )
            .with_accept(::rpc_core_v1::stream::AcceptType::new(
                ::rpc_core_v1::stream::BodyCodec::MsgPack,
                ::core::option::Option::Some(
                    <#response_ty as ::rpc_core_v1::stream::TrDataTypeId>::DATA_TYPE_ID,
                ),
            ))
            .with_policy(::rpc_core_v1::stream::TypePolicy::Strict)
    }
}

/// `{}_METHODS` 方法表常量。
fn service_methods_table_(model: &ServiceModel_) -> ::zyn::TokenStream {
    let const_ident = format_ident!("{}_METHODS", upper_snake_(&model.api_));
    let entries = model.methods_.iter().map(|method| {
        let cfg = &method.cfg_attrs_;
        let operation = LitStr::new(&raw_ident_name_(&method.ident_), method.ident_.span());
        let info = info_const_ident_(&model.api_, method);
        quote! {
            #(#cfg)*
            ::rpc_core_v1::stream::RpcMethodInfo::new(#operation, #info),
        }
    });
    quote! {
        /// Call service 的方法表：operation + 方法级类型头。
        pub const #const_ident: &[::rpc_core_v1::stream::RpcMethodInfo] = &[
            #(#entries)*
        ];
    }
}

/// `{}_INFO` service 级元信息常量。
fn service_info_const_(model: &ServiceModel_) -> ::zyn::TokenStream {
    let const_ident = format_ident!("{}_INFO", upper_snake_(&model.api_));
    let methods = format_ident!("{}_METHODS", upper_snake_(&model.api_));
    let api = &model.api_;
    quote! {
        /// Call service 的 service 级元信息：前缀 + 方法表。
        pub const #const_ident: ::rpc_core_v1::stream::RpcServiceInfo =
            ::rpc_core_v1::stream::RpcServiceInfo::new(
                <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                #methods,
            );
    }
}

/// 方法级类型头常量名：`{MARKER}_{METHOD}_INFO`。
fn info_const_ident_(api: &syn::Ident, method: &CallMethodModel_) -> syn::Ident {
    format_ident!(
        "{}_{}_INFO",
        upper_snake_(api),
        upper_snake_(&method.ident_)
    )
}

/// `ClientProxy` 的 trait impl。
fn service_client_impl_(model: &ServiceModel_) -> syn::Result<::zyn::TokenStream> {
    let trait_ident = &model.trait_ident_;
    let api = &model.api_;
    let alloc = &model.alloc_generic_;
    let methods = model
        .methods_
        .iter()
        .map(|method| service_client_method_(model, method))
        .collect::<Vec<_>>();
    let (impl_generics, trait_path, proxy_ty, b, extra_bounds) = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            let user_bounds = alloc_user_bounds_predicate_(alloc);
            (
                quote!('__rpc_a, __rpc_c, __rpc_p, #b),
                quote!(#trait_ident<#b>),
                quote!(::rpc_core_v1::client::ClientProxy<'__rpc_a, __rpc_c, __rpc_p, #api, #b>),
                quote!(#b),
                quote! {
                    #user_bounds
                    #b: ::rpc_core_v1::x_deps::mptp_smux::x_deps::bumplist_alloc::TrBumpListAlloc
                        + ::core::alloc::AllocatorClone
                        + Send
                        + Sync,
                },
            )
        }
        Option::None => (
            quote!('__rpc_a, __rpc_c, __rpc_p),
            quote!(#trait_ident),
            quote!(::rpc_core_v1::client::ClientProxy<'__rpc_a, __rpc_c, __rpc_p, #api>),
            quote!(::rpc_core_v1::x_deps::mptp_smux::DefaultBump),
            quote!(),
        ),
    };
    let _ = b;
    Result::Ok(quote! {
        impl<#impl_generics> #trait_path for #proxy_ty
        where
            __rpc_c: ::rpc_core_v1::client::TrRpcClientConfig<#b>,
            __rpc_p: ::rpc_core_v1::client::TrMptpPluginsManager,
            #extra_bounds
        {
            #(#methods)*
        }
    })
}

/// 客户端方法里为响应类型选择解码 arena。
///
/// 响应类型引用 allocator `B` 时用客户端自己的 arena；否则（`Global` DTO / 标量）传
/// `Global`。这样非泛型 service 与泛型 service 共用同一套 helper，且没有隐式 Global。
fn client_decode_alloc_tokens_(
    alloc: &Option<AllocGeneric_>,
    response_ty: &Type,
    client_expr: ::zyn::TokenStream,
    b: &::zyn::TokenStream,
) -> ::zyn::TokenStream {
    let uses_alloc = alloc
        .as_ref()
        .is_some_and(|alloc| type_mentions_ident_(response_ty, &alloc.ident_));
    if uses_alloc {
        quote!(::core::borrow::Borrow::<#b>::borrow(#client_expr).clone())
    } else {
        quote!(::alloc::alloc::Global)
    }
}

/// 一个客户端代理方法：构造枚举变体 + 方法级类型头。
fn service_client_method_(model: &ServiceModel_, method: &CallMethodModel_) -> ::zyn::TokenStream {
    let sig = &method.sig_;
    // 原方法的文档 / `#[allow(...)]` / `#[cfg]` 一起带到客户端 impl 上：签名相同的 impl
    // 方法会面对同一批 lint（例如 `clippy::ptr_arg`）。
    let attrs = &method.attrs_;
    let enum_ident = &model.call_enum_ident_;
    let api = &model.api_;
    let variant = &method.variant_ident_;
    let response_ty = &method.response_ty_;
    let info = info_const_ident_(&model.api_, method);
    let alloc = &model.alloc_generic_;
    let (b, info_expr) = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            let meta = format_ident!("{}Meta", api);
            (quote!(#b), quote!(#meta::<#b>::#info))
        }
        Option::None => (
            quote!(::rpc_core_v1::x_deps::mptp_smux::DefaultBump),
            quote!(#info),
        ),
    };
    let enum_path = if service_call_enum_is_generic_(model) {
        quote!(#enum_ident::<#b>)
    } else {
        quote!(#enum_ident)
    };
    let body = match method.payload_ {
        PayloadShape_::Unit => quote!(#enum_path::#variant),
        PayloadShape_::Single => {
            let param = &method.params_[0];
            let value = owned_expr_(param);
            quote!(#enum_path::#variant(#value))
        }
        PayloadShape_::Struct => {
            let req = &method.req_assoc_ident_;
            let req_path = if payload_struct_is_generic_(method, alloc) {
                quote!(#req::<#b>)
            } else {
                quote!(#req)
            };
            let fields = method.params_.iter().enumerate().map(|(index, param)| {
                let field = format_ident!("f{}", index);
                let value = owned_expr_(param);
                quote!(#field: #value)
            });
            quote!(#enum_path::#variant(#req_path { #(#fields),* }))
        }
    };
    let decode_alloc = client_decode_alloc_tokens_(alloc, response_ty, quote!(self.client()), &b);
    quote! {
        #(#attrs)*
        #sig {
            ::rpc_core_v1::client::call_endpoint_typed_with_headers_async::<__rpc_c, __rpc_p, #b, _, _, #response_ty>(
                self.client(),
                ::rpc_core_v1::x_deps::abs_mptp::spec::access_method::AccessMethod::Call,
                <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                #info_expr,
                #body,
                self.headers(),
                #decode_alloc,
            )
        }
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// Call service impl：#[rpc(impl_of(X))]
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 展开一个 Call service 的 trait impl：保留业务 impl，生成 service dispatcher、
/// 方法表、一个 `CALL /<prefix>` endpoint 与 `install_into`。
pub(crate) fn expand_impl_of_(model: &ImplOfModel_) -> syn::Result<zyn::Output> {
    let impl_item = &model.impl_item_;
    let module = impl_of_module_(model);
    Result::Ok(
        quote! {
            #impl_item
            #module
        }
        .into(),
    )
}

/// 生成 impl_of 的隐藏模块：方法表 + dispatcher + `install_into`。
fn impl_of_module_(model: &ImplOfModel_) -> ::zyn::TokenStream {
    let module_ident = format_ident!(
        "__rpc_impl_of_{}_via_{}",
        raw_ident_name_(&model.self_ident_),
        raw_ident_name_(&model.api_ident_)
    );
    let self_ty = &model.self_ty_;
    let trait_path = &model.trait_path_;
    let api = &model.api_path_;
    let alloc = &model.alloc_generic_;
    let call_ty = quote!(<#self_ty as #trait_path>::__Call);
    let (call_type_use, call_pattern_use) = match alloc {
        Option::Some(alloc) => {
            let b = &alloc.ident_;
            (quote!(CallTy_<#b>), quote!(CallTy_::<#b>))
        }
        Option::None => (quote!(CallTy_), quote!(CallTy_)),
    };
    let info_arms = model.methods_.iter().map(|method| {
        let cfg = &method.cfg_attrs_;
        let variant = &method.variant_ident_;
        let info = impl_of_info_ident_(method);
        let pattern = match method.payload_ {
            PayloadShape_::Unit => quote!(#call_pattern_use::#variant),
            _ => quote!(#call_pattern_use::#variant(_)),
        };
        let info_expr = if alloc.is_some() {
            let b = &alloc.as_ref().expect("泛型 impl 必有 allocator").ident_;
            quote!(<Meta_<#b>>::#info)
        } else {
            quote!(#info)
        };
        quote! {
            #(#cfg)*
            #pattern => #info_expr,
        }
    });
    let dispatch_arms = model
        .methods_
        .iter()
        .map(|method| impl_of_dispatch_arm_(method, &call_pattern_use));
    let enum_uses_alloc = service_methods_use_alloc_(model);
    let decode_alloc = if enum_uses_alloc {
        if let Some(alloc) = alloc {
            let b = &alloc.ident_;
            let _ = b;
            quote!(ctx.bump_clone())
        } else {
            quote!(ctx.bump_clone())
        }
    } else {
        quote!(::alloc::alloc::Global)
    };

    let (
        meta_items,
        call_alias,
        dispatcher_generics,
        handler_impl_generics,
        dispatcher_ty,
        handler_where_extra,
        install_generics,
        install_where_extra,
        metadata_expr,
    ) = match alloc {
        Option::Some(alloc) => {
            let param = &alloc.param_;
            let b = &alloc.ident_;
            let user_bounds = alloc_user_bounds_predicate_(alloc);
            (
                impl_of_meta_type_(model),
                {
                    let b = &alloc.ident_;
                    quote! {
                        /// 请求枚举的泛型别名：在 B 上取出 trait 的 `__Call`。
                        type CallTy_<#b> = #call_ty;
                    }
                },
                quote!(#param, A),
                quote!(C, #b, A),
                quote!(ServiceDispatcher<#b, A>),
                quote! {
                    #user_bounds
                    #b: ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
                        + AllocatorClone
                        + Send
                        + Sync,
                },
                quote!(C, #b, A),
                quote! {
                    #user_bounds
                    #b: ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
                        + AllocatorClone
                        + Send
                        + Sync,
                },
                quote!(<Meta_<#b>>::SERVICE_INFO_),
            )
        }
        Option::None => (
            quote!(),
            quote! {
                /// 请求枚举的本地别名：模式里不能用限定路径，别名让 `XxxCall::Variant` 可用。
                type CallTy_ = #call_ty;
            },
            quote!(A),
            quote!(C, B, A),
            quote!(ServiceDispatcher<A>),
            quote!(),
            quote!(C, B, A),
            quote!(),
            quote!(SERVICE_INFO_),
        ),
    };
    // 非泛型 impl 的方法表与 service 元信息仍放在模块作用域；泛型 impl 放进 Meta_。
    let (legacy_infos, legacy_methods, legacy_service_info) = if alloc.is_none() {
        let infos = model
            .methods_
            .iter()
            .map(|method| impl_of_method_info_(model, method))
            .collect::<Vec<_>>();
        (
            quote!(#(#infos)*),
            impl_of_methods_table_(model),
            impl_of_service_info_(model),
        )
    } else {
        (quote!(), quote!(), quote!())
    };

    quote! {
        #[doc(hidden)]
        #[allow(non_snake_case, non_camel_case_types, unused_imports)]
        pub mod #module_ident {
            use super::*;
            use ::alloc::sync::Arc;
            use ::core::{alloc::AllocatorClone, future::Future};
            use ::mptp_serving::{Endpoint, MethodSet, MptpContext, RadixRouter, TrEndpointHandler};
            use ::mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc;
            use ::mptp_serving::x_deps::mm_ptr::Shared;
            use ::mptp_serving::x_deps::mptp_smux::{
                ServeError,
                serving::{ServingSession, config::TrConfig},
            };
            use ::rpc_core_v1::messaging::{RpcError, RpcResult};
            use ::rpc_core_v1::serving::{
                decode_body_async, validate_request_types, write_status_async,
                write_typed_value_async,
            };
            use ::rpc_core_v1::stream::RpcDataTypeInfo;
            use ::rpc_core_v1::x_deps::abs_cancel::TrMayCancel;
            use ::rpc_core_v1::x_deps::abs_mptp::spec::{Status, access_method::AccessMethod};

            #meta_items

            /// 一个业务结果写成 typed 200 或错误状态。
            async fn write_result_<'f, C, B, T>(
                session: &'f mut ServingSession<C, B>,
                info: &RpcDataTypeInfo,
                result: RpcResult<T>,
            ) -> Result<(), ServeError>
            where
                C: TrConfig<B>,
                B: TrBumpListAlloc + AllocatorClone + Send + Sync,
                T: ::rpc_core_v1::x_deps::abs_denco::message::TrEncode,
            {
                match result {
                    Result::Ok(value) => {
                        write_typed_value_async(
                            session,
                            Status::Ok,
                            AccessMethod::Call,
                            info,
                            &value,
                        )
                        .await
                    }
                    Result::Err(error) => {
                        let (status, message) = error.into_reply_parts();
                        write_status_async(session, status, message).await
                    }
                }
            }

            #legacy_infos
            #legacy_methods
            #legacy_service_info
            #call_alias

            /// 一个 Call service 的 dispatcher：解请求枚举 → 方法级校验 → 调 impl。
            pub struct ServiceDispatcher<#dispatcher_generics>
            where
                A: AllocatorClone,
            {
                /// 业务实现；所有方法共享同一个 [`Shared`] 句柄。
                svc_: Shared<#self_ty, A>,
            }

            impl<#handler_impl_generics> TrEndpointHandler<C, B> for #dispatcher_ty
            where
                C: TrConfig<B> + 'static,
                B: TrBumpListAlloc + AllocatorClone + Send + Sync,
                A: AllocatorClone + Send + Sync + 'static,
                #handler_where_extra
                #self_ty: Send + Sync + 'static,
            {
                fn handle<'f, 'x>(
                    &'x self,
                    ctx: &'x mut MptpContext<'f, C, B>,
                ) -> impl Future<Output = Result<(), ServeError>> + 'x
                where
                    'f: 'x,
                {
                    async move {
                        let decode_alloc_ = #decode_alloc;
                        let call: #call_type_use = match decode_body_async(ctx.session_mut(), decode_alloc_).await {
                            Result::Ok(call) => call,
                            Result::Err(err) => {
                                write_status_async(
                                    ctx.session_mut(),
                                    Status::BadRequest,
                                    err.to_string(),
                                )
                                .await?;
                                return Result::Ok(());
                            }
                        };
                        let info_: RpcDataTypeInfo = match &call {
                            #(#info_arms)*
                        };
                        if let Result::Err(rejection) =
                            validate_request_types(AccessMethod::Call, ctx.headers(), &info_)
                        {
                            write_status_async(
                                ctx.session_mut(),
                                rejection.status(),
                                rejection.to_string(),
                            )
                            .await?;
                            return Result::Ok(());
                        }

                        match call {
                            #(#dispatch_arms)*
                        }
                        Result::Ok(())
                    }
                }
            }

            /// 安装这个 service：`CALL /<prefix>` + 方法表。
            #[doc(hidden)]
            pub fn install_into<#install_generics>(
                router: RadixRouter<C, B>,
                svc: Shared<#self_ty, A>,
            ) -> Result<
                RadixRouter<C, B>,
                ::mptp_serving::x_deps::matchit_route::InsertError,
            >
            where
                C: TrConfig<B> + 'static,
                B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'static,
                A: AllocatorClone + Send + Sync + 'static,
                #install_where_extra
                #self_ty: Send + Sync + 'static,
            {
                let alloc = Arc::allocator(router.root()).clone();
                let endpoint = Endpoint::new(
                    <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                    MethodSet::CALL,
                    Arc::new_in(ServiceDispatcher { svc_: svc }, alloc),
                )
                .with_metadata(#metadata_expr);
                router.bind_endpoint(endpoint)
            }
        }
    }
}

/// 泛型 impl 的内部元信息类型：在 B 上求值方法表与 service 级类型头。
fn impl_of_meta_type_(model: &ImplOfModel_) -> ::zyn::TokenStream {
    let Some(alloc) = &model.alloc_generic_ else {
        return quote!();
    };
    let param = &alloc.param_;
    let b = &alloc.ident_;
    let infos = model.methods_.iter().map(|method| {
        let const_ident = impl_of_info_ident_(method);
        let payload_ty = impl_of_payload_ty_(model, method);
        let response_ty = &method.response_ty_;
        let expr = data_type_info_expr_(payload_ty, response_ty);
        let cfg = &method.cfg_attrs_;
        quote! {
            #(#cfg)*
            const #const_ident: ::rpc_core_v1::stream::RpcDataTypeInfo = #expr;
        }
    });
    let entries = model.methods_.iter().map(|method| {
        let cfg = &method.cfg_attrs_;
        let operation = LitStr::new(&raw_ident_name_(&method.ident_), method.ident_.span());
        let info = impl_of_info_ident_(method);
        quote! {
            #(#cfg)*
            ::rpc_core_v1::stream::RpcMethodInfo::new(#operation, Self::#info),
        }
    });
    let api = &model.api_path_;
    quote! {
        struct Meta_<#param>(::core::marker::PhantomData<fn() -> #b>);

        impl<#param> Meta_<#b> {
            #(#infos)*

            const METHODS_: &'static [::rpc_core_v1::stream::RpcMethodInfo] = &[
                #(#entries)*
            ];

            const SERVICE_INFO_: ::rpc_core_v1::stream::RpcServiceInfo =
                ::rpc_core_v1::stream::RpcServiceInfo::new(
                    <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                    <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                    Self::METHODS_,
                );
        }
    }
}

/// impl_of 侧请求载荷是否可能引用 allocator（决定请求体解码 arena）。
fn service_methods_use_alloc_(model: &ImplOfModel_) -> bool {
    let Some(alloc) = &model.alloc_generic_ else {
        return false;
    };
    model.methods_.iter().any(|method| match method.payload_ {
        PayloadShape_::Unit => false,
        PayloadShape_::Single => type_mentions_ident_(&method.params_[0].owned_ty_, &alloc.ident_),
        PayloadShape_::Struct => method
            .params_
            .iter()
            .any(|param| type_mentions_ident_(&param.owned_ty_, &alloc.ident_)),
    })
}

/// impl_of 侧的方法级类型头常量名：`METHOD_{METHOD}_INFO_`。
fn impl_of_info_ident_(method: &CallMethodModel_) -> syn::Ident {
    format_ident!("METHOD_{}_INFO_", upper_snake_(&method.ident_))
}

/// impl_of 侧的方法载荷类型：跨 crate 通过隐藏关联类型命名。
fn impl_of_payload_ty_(model: &ImplOfModel_, method: &CallMethodModel_) -> ::zyn::TokenStream {
    let self_ty = &model.self_ty_;
    let trait_path = &model.trait_path_;
    let req = &method.req_assoc_ident_;
    quote!(<#self_ty as #trait_path>::#req)
}

/// impl_of 侧一个方法的 `RpcDataTypeInfo` 常量。
fn impl_of_method_info_(model: &ImplOfModel_, method: &CallMethodModel_) -> ::zyn::TokenStream {
    let const_ident = impl_of_info_ident_(method);
    let payload_ty = impl_of_payload_ty_(model, method);
    let response_ty = &method.response_ty_;
    let expr = data_type_info_expr_(payload_ty, response_ty);
    let cfg = &method.cfg_attrs_;
    quote! {
        #(#cfg)*
        const #const_ident: ::rpc_core_v1::stream::RpcDataTypeInfo = #expr;
    }
}

/// impl_of 侧的方法表常量。
fn impl_of_methods_table_(model: &ImplOfModel_) -> ::zyn::TokenStream {
    let entries = model.methods_.iter().map(|method| {
        let cfg = &method.cfg_attrs_;
        let operation = LitStr::new(&raw_ident_name_(&method.ident_), method.ident_.span());
        let info = impl_of_info_ident_(method);
        quote! {
            #(#cfg)*
            ::rpc_core_v1::stream::RpcMethodInfo::new(#operation, #info),
        }
    });
    quote! {
        const METHODS_: &[::rpc_core_v1::stream::RpcMethodInfo] = &[
            #(#entries)*
        ];
    }
}

/// impl_of 侧的 service 级元信息常量。
fn impl_of_service_info_(model: &ImplOfModel_) -> ::zyn::TokenStream {
    let api = &model.api_path_;
    quote! {
        const SERVICE_INFO_: ::rpc_core_v1::stream::RpcServiceInfo =
            ::rpc_core_v1::stream::RpcServiceInfo::new(
                <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                <#api as ::rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
                METHODS_,
            );
    }
}

/// impl_of 侧一个变体的分派分支。
fn impl_of_dispatch_arm_(
    method: &CallMethodModel_,
    call_use: &::zyn::TokenStream,
) -> ::zyn::TokenStream {
    let cfg = &method.cfg_attrs_;
    let variant = &method.variant_ident_;
    let method_ident = &method.ident_;
    let (pattern, args) = match method.payload_ {
        PayloadShape_::Unit => (quote!(#call_use::#variant), quote!()),
        PayloadShape_::Single => {
            let param = &method.params_[0];
            let arg = dispatch_arg_(param, quote!(payload));
            (quote!(#call_use::#variant(payload)), quote!(#arg))
        }
        PayloadShape_::Struct => {
            let args = method.params_.iter().enumerate().map(|(index, param)| {
                let field = format_ident!("f{}", index);
                dispatch_arg_(param, quote!(req.#field))
            });
            (quote!(#call_use::#variant(req)), quote!(#(#args),*))
        }
    };
    quote! {
        #(#cfg)*
        #pattern => {
            let result = self
                .svc_
                .#method_ident(#args)
                .may_cancel_with(ctx.cancel().child_token())
                .await;
            write_result_(ctx.session_mut(), &info_, result).await?;
        }
    }
}

/// 客户端侧：owned 参数原样放进载荷，借用参数按白名单转换成 owned。
fn owned_expr_(param: &crate::model_::CallParam_) -> ::zyn::TokenStream {
    let ident = &param.ident_;
    match param.borrow_ {
        BorrowMode_::Owned => quote!(#ident),
        BorrowMode_::Str => quote!(::alloc::string::ToString::to_string(#ident)),
        BorrowMode_::Bytes => quote!(::alloc::vec::Vec::from(#ident)),
        BorrowMode_::Clone => quote!(::core::clone::Clone::clone(#ident)),
        BorrowMode_::Copy => quote!(*#ident),
    }
}

/// 服务端侧：借用参数把 owned 载荷借回去，owned 参数按值传。
fn dispatch_arg_(
    param: &crate::model_::CallParam_,
    owned: ::zyn::TokenStream,
) -> ::zyn::TokenStream {
    if param.borrow_.is_borrowed() {
        quote!(&#owned)
    } else {
        owned
    }
}
