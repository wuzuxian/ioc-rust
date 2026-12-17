use std::collections::BTreeSet;

use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};
use syn::LitStr;

use crate::ast::{AdviceKind, Bean, ConditionSpec, Construction, LifecycleKind};
use crate::imports::ImportedBean;
use crate::resolve::{AdvicePlan, ResolvedModel};

pub fn render(resolved: &ResolvedModel) -> String {
    let model = &resolved.model;
    let mut adapters = Vec::new();
    for advice in &resolved.advices {
        adapters.push(render_advice_adapter(advice));
    }

    let mut proxies = Vec::new();
    for bean in model.beans.iter().filter(|bean| bean.proxied) {
        proxies.push(render_proxy(bean, resolved));
    }

    let mut factories = Vec::new();
    let mut lifecycle_functions = Vec::new();
    let mut definition_functions = Vec::new();
    let mut pushes = Vec::new();
    for (index, bean) in model.beans.iter().enumerate() {
        let factory_ident = format_ident!("__spring_factory_{index}");
        let definition_ident = format_ident!("__spring_definition_{index}");

        let destroy_ident = bean
            .pre_destroy
            .as_ref()
            .map(|_| format_ident!("__spring_destroy_{index}"));
        if let Some(ident) = &destroy_ident {
            lifecycle_functions.push(render_destroy(bean, ident, quote!()));
        }
        let runner_ident = matches!(
            bean.lifecycle,
            LifecycleKind::Runner | LifecycleKind::AsyncRunner
        )
        .then(|| format_ident!("__spring_runner_{index}"));
        if let Some(ident) = &runner_ident {
            lifecycle_functions.push(render_lifecycle_caster(bean, ident, bean.lifecycle));
        }
        let server_ident = matches!(
            bean.lifecycle,
            LifecycleKind::Server | LifecycleKind::AsyncServer
        )
        .then(|| format_ident!("__spring_server_{index}"));
        if let Some(ident) = &server_ident {
            lifecycle_functions.push(render_lifecycle_caster(bean, ident, bean.lifecycle));
        }

        factories.push(render_factory(bean, resolved, &factory_ident, quote!()));
        definition_functions.push(render_definition(
            bean,
            index,
            resolved,
            &factory_ident,
            &definition_ident,
            LifecycleHooks {
                destroy: destroy_ident.as_ref(),
                runner: runner_ident.as_ref(),
                server: server_ident.as_ref(),
            },
        ));
        pushes.push(quote! {
            definitions.push(#definition_ident());
        });

        // Cross-crate exports: public beans with a proxyable public trait
        // get a typed factory (identical body, exported under a stable name)
        // so applications can weave advices around the original through the
        // app-side wrap proxy. Beans with `#[pre_destroy]` also export a
        // destroy passthrough the replacement definition forwards to.
        if exportable(bean, model) {
            let typed_factory_ident = format_ident!("__spring_typed_factory_{index}");
            factories.push(render_factory(
                bean,
                resolved,
                &typed_factory_ident,
                quote!(pub),
            ));
            if bean.pre_destroy.is_some() {
                let typed_destroy_ident = format_ident!("__spring_typed_destroy_{index}");
                lifecycle_functions.push(render_destroy(bean, &typed_destroy_ident, quote!(pub)));
            }
        }
    }
    let definition_count = pushes.len();

    let accessors: Vec<TokenStream> = model.beans.iter().map(render_accessor).collect();

    // Cross-crate imports: libraries with advised beans switch from the
    // aggregate `definitions.extend` to per-bean pushes so the advised beans
    // can be swapped for app-side replacement definitions; the rest keep the
    // aggregate import (and generated code stays identical to before).
    let mut imported_definitions = Vec::new();
    let mut imported_functions = Vec::new();
    let mut imported_accessors = Vec::new();
    let mut imported_capacity = 0usize;
    for package in &resolved.imports.packages {
        if !package.beans.iter().any(|bean| bean.advised()) {
            let path = &package.definitions_path;
            imported_definitions.push(quote! {
                definitions.extend(#path());
            });
            continue;
        }
        let alias = crate::ast::snake_case(&package.crate_alias);
        for (index, bean) in package.beans.iter().enumerate() {
            if bean.advised() {
                let suffix = format!("{alias}_{}", crate::ast::snake_case(&bean.name));
                let factory_ident = format_ident!("__spring_imported_factory_{suffix}");
                let definition_ident = format_ident!("__spring_imported_definition_{suffix}");
                let destroy_ident = bean
                    .destroy_fn
                    .as_ref()
                    .map(|_| format_ident!("__spring_imported_destroy_{suffix}"));
                imported_functions.push(render_imported_proxy(bean));
                imported_functions.push(render_imported_factory(bean, resolved, &factory_ident));
                if let Some(ident) = &destroy_ident {
                    imported_functions.push(render_imported_destroy(bean, ident));
                }
                imported_functions.push(render_imported_definition(
                    bean,
                    index,
                    resolved,
                    &factory_ident,
                    destroy_ident.as_ref(),
                    &definition_ident,
                ));
                imported_accessors.push(render_imported_accessor(bean));
                imported_definitions.push(quote! {
                    definitions.push(#definition_ident());
                });
            } else {
                let path = bean
                    .definition_builder
                    .as_ref()
                    .expect("schema 2 beans always carry a definition builder");
                imported_definitions.push(quote! {
                    definitions.push(#path());
                });
            }
            imported_capacity += 1;
        }
    }
    let capacity = definition_count + imported_capacity;

    let tokens = quote! {
        #(#adapters)*
        #(#proxies)*
        #(#imported_functions)*
        #(#factories)*
        #(#lifecycle_functions)*
        #(#definition_functions)*

        /// Generated bean definitions. Register with `SpringApplication`.
        pub fn definitions() -> Vec<::spring::BeanDefinition> {
            let mut definitions = Vec::with_capacity(#capacity);
            #(#imported_definitions)*
            #(#pushes)*
            definitions
        }

        #(#accessors)*
        #(#imported_accessors)*
    };

    let header = "\
// @generated by cargo-spring. Do not edit by hand.\n\
// Regenerate with `cargo spring generate`.\n\
#![allow(dead_code, unused_imports, unused_variables, unused_mut, non_snake_case, non_camel_case_types, clippy::all)]\n";
    format!("{header}\n{tokens}\n")
}

fn render_advice_adapter(advice: &AdvicePlan) -> TokenStream {
    let adapter = advice_adapter_name(advice);
    let aspect_path = &advice.aspect_path;
    let method = format_ident!("{}", advice.method);
    let name = format!("{}::{}", advice.aspect_struct, advice.method);
    let kind = advice.kind.variant();

    if advice.is_async {
        let invoke = match advice.kind {
            AdviceKind::Before => quote! {
                self.aspect.#method(join_point).await;
                next().await
            },
            AdviceKind::AfterReturning => quote! {
                let __spring_result = next().await;
                if __spring_result.is_ok() {
                    self.aspect.#method(join_point).await;
                }
                __spring_result
            },
            AdviceKind::AfterThrowing => quote! {
                match next().await {
                    Ok(__spring_value) => Ok(__spring_value),
                    Err(__spring_error) => {
                        self.aspect.#method(join_point, &__spring_error).await;
                        Err(__spring_error)
                    }
                }
            },
            AdviceKind::After => quote! {
                let __spring_result = next().await;
                self.aspect.#method(join_point).await;
                __spring_result
            },
            AdviceKind::Around => quote! {
                let __spring_pjp = ::spring::aop::AsyncProceedingJoinPoint::new(join_point, next);
                self.aspect.#method(&__spring_pjp).await
            },
        };
        quote! {
            struct #adapter {
                aspect: std::sync::Arc<#aspect_path>,
                pointcut: &'static str,
                order: i32,
            }

            impl #adapter {
                fn new(
                    aspect: std::sync::Arc<#aspect_path>,
                    pointcut: &'static str,
                    order: i32,
                ) -> Self {
                    Self { aspect, pointcut, order }
                }
            }

            impl ::spring::aop::AsyncAdvice for #adapter {
                fn name(&self) -> &str {
                    #name
                }

                fn kind(&self) -> ::spring::aop::AdviceKind {
                    ::spring::aop::AdviceKind::#kind
                }

                fn pointcut(&self) -> &str {
                    self.pointcut
                }

                fn order(&self) -> i32 {
                    self.order
                }

                fn invoke<'a>(
                    &'a self,
                    join_point: &'a ::spring::aop::JoinPoint,
                    next: &'a ::spring::aop::AsyncProceedFn<'a>,
                ) -> ::spring::async_rt::BoxFuture<'a, ::spring::SpringResult<::spring::aop::BoxedValue>> {
                    Box::pin(async move {
                        #invoke
                    })
                }
            }
        }
    } else {
        let invoke = match advice.kind {
            AdviceKind::Before => quote! {
                self.aspect.#method(join_point);
                next()
            },
            AdviceKind::AfterReturning => quote! {
                let __spring_result = next();
                if __spring_result.is_ok() {
                    self.aspect.#method(join_point);
                }
                __spring_result
            },
            AdviceKind::AfterThrowing => quote! {
                match next() {
                    Ok(__spring_value) => Ok(__spring_value),
                    Err(__spring_error) => {
                        self.aspect.#method(join_point, &__spring_error);
                        Err(__spring_error)
                    }
                }
            },
            AdviceKind::After => quote! {
                let __spring_result = next();
                self.aspect.#method(join_point);
                __spring_result
            },
            AdviceKind::Around => quote! {
                let __spring_pjp = ::spring::aop::ProceedingJoinPoint::new(join_point, next);
                self.aspect.#method(&__spring_pjp)
            },
        };
        quote! {
            struct #adapter {
                aspect: std::sync::Arc<#aspect_path>,
                pointcut: &'static str,
                order: i32,
            }

            impl #adapter {
                fn new(
                    aspect: std::sync::Arc<#aspect_path>,
                    pointcut: &'static str,
                    order: i32,
                ) -> Self {
                    Self { aspect, pointcut, order }
                }
            }

            impl ::spring::aop::Advice for #adapter {
                fn name(&self) -> &str {
                    #name
                }

                fn kind(&self) -> ::spring::aop::AdviceKind {
                    ::spring::aop::AdviceKind::#kind
                }

                fn pointcut(&self) -> &str {
                    self.pointcut
                }

                fn order(&self) -> i32 {
                    self.order
                }

                fn invoke(
                    &self,
                    join_point: &::spring::aop::JoinPoint,
                    next: &::spring::aop::ProceedFn<'_>,
                ) -> ::spring::SpringResult<::spring::aop::BoxedValue> {
                    #invoke
                }
            }
        }
    }
}

fn render_proxy(bean: &Bean, resolved: &ResolvedModel) -> TokenStream {
    let proxy = format_ident!("{}", bean.effective_type_name);
    let struct_path = &bean.type_path;
    let bean_name = &bean.name;
    let destroy_passthrough = bean.pre_destroy.as_ref().map(|destroy| {
        let method = &destroy.method;
        // The passthrough stays synchronous even for async `#[pre_destroy]`:
        // it bridges through the framework runtime so the destroy hook and
        // the shutdown machinery need no async variants.
        let call = if destroy.is_async {
            quote! { ::spring::async_rt::block_on(async { self.target.#method().await }) }
        } else {
            quote! { self.target.#method() }
        };
        if destroy.returns_value {
            quote! {
                impl #proxy {
                    fn __spring_pre_destroy(&self) -> ::spring::SpringResult<()> {
                        #call.map_err(|error| {
                            ::spring::SpringError::lifecycle(
                                #bean_name,
                                "destroy",
                                error.to_string(),
                            )
                        })
                    }
                }
            }
        } else {
            quote! {
                impl #proxy {
                    fn __spring_pre_destroy(&self) -> ::spring::SpringResult<()> {
                        #call;
                        Ok(())
                    }
                }
            }
        }
    });
    let trait_impls = bean
        .traits
        .iter()
        .filter(|trait_use| trait_use.proxy_supported)
        .filter_map(|trait_use| {
            let trait_model = resolved.model.traits.get(&trait_use.name)?;
            Some(render_trait_impl(bean, trait_use, trait_model))
        });

    quote! {
        pub struct #proxy {
            target: std::sync::Arc<#struct_path>,
            chain: ::spring::aop::AdviceChain,
            async_chain: ::spring::aop::AsyncAdviceChain,
        }

        #(#trait_impls)*

        #destroy_passthrough
    }
}

/// Arguments for the target call inside an advice-chain closure: owned
/// parameters are cloned (a non-`move` closure may not consume them), shared
/// references pass through unchanged.
fn deferred_call_args(sig: &syn::Signature, arg_names: &[Ident]) -> Vec<TokenStream> {
    let owned = sig
        .inputs
        .iter()
        .filter_map(|input| match input {
            syn::FnArg::Typed(pat_type) => Some(pat_type),
            syn::FnArg::Receiver(_) => None,
        })
        .collect::<Vec<_>>();
    debug_assert_eq!(
        owned.len(),
        arg_names.len(),
        "arg_names and typed inputs must line up"
    );
    arg_names
        .iter()
        .zip(owned)
        .map(|(name, pat_type)| match &*pat_type.ty {
            syn::Type::Reference(_) => quote! { #name },
            _ => quote! { #name.clone() },
        })
        .collect()
}

fn render_trait_impl(
    bean: &Bean,
    trait_use: &crate::ast::TraitUse,
    trait_model: &crate::ast::TraitModel,
) -> TokenStream {
    let proxy = format_ident!("{}", bean.effective_type_name);
    let trait_path = &trait_model.path;
    let struct_path = &bean.type_path;
    let bean_name = &bean.name;
    let struct_name = &bean.struct_name;
    let trait_name = &trait_use.name;
    let advised = bean
        .advised_methods
        .get(&trait_use.name)
        .cloned()
        .unwrap_or_default();
    // `#[async_trait]` traits are already desugared into boxed futures by the
    // macro, so the proxy impl must go through the same transform; plain
    // impls keep the unannotated form.
    let impl_attr = if trait_model.methods.iter().any(|method| method.is_async) {
        quote! { #[::spring::async_trait] }
    } else {
        quote! {}
    };

    let methods: Vec<TokenStream> = trait_model
        .methods
        .iter()
        .map(|method| {
            let sig = &method.sig;
            let method_ident = &sig.ident;
            let method_name = method_ident.to_string();
            let arg_names = &method.arg_names;
            if advised.contains(&method_name) {
                let Some(inner) = &method.spring_result_inner else {
                    return quote! {
                        #sig {
                            unreachable!("AOP method without SpringResult<T> passed validation")
                        }
                    };
                };
                if method.is_async {
                    // The advice chain runs the boxed target future when the
                    // returned future is awaited. The non-`move` async block
                    // borrows the proxy method's parameters so the closure
                    // stays `Fn`; the borrows all live within the awaited
                    // method body.
                    let call_args = deferred_call_args(&method.sig, arg_names);
                    quote! {
                        #sig {
                            let __spring_join_point = ::spring::aop::JoinPoint::new(
                                #bean_name,
                                #struct_name,
                                Some(#trait_name),
                                #method_name,
                                vec![#(format!("{:?}", #arg_names)),*],
                            );
                            let __spring_next = || {
                                let __spring_future: ::spring::async_rt::BoxFuture<
                                    '_,
                                    ::spring::SpringResult<::spring::aop::BoxedValue>,
                                > = Box::pin(async {
                                    let __spring_value: ::spring::SpringResult<#inner> =
                                        <#struct_path as #trait_path>::#method_ident(
                                            self.target.as_ref()
                                            #(, #call_args)*
                                        )
                                        .await;
                                    Ok(Box::new(__spring_value) as ::spring::aop::BoxedValue)
                                });
                                __spring_future
                            };
                            match self.async_chain.invoke(&__spring_join_point, &__spring_next).await {
                                Ok(__spring_value) => {
                                    match __spring_value.downcast::<::spring::SpringResult<#inner>>() {
                                        Ok(__spring_value) => *__spring_value,
                                        Err(_) => Err(::spring::SpringError::aop(format!(
                                            "AOP result type mismatch for {}::{}",
                                            #trait_name, #method_name
                                        ))),
                                    }
                                }
                                Err(__spring_error) => Err(__spring_error),
                            }
                        }
                    }
                } else {
                    // Owned parameters are cloned inside the deferred call so
                    // the non-`move` closure keeps implementing `Fn` even for
                    // non-`Copy` parameter types; reference parameters pass
                    // through unchanged.
                    let call_args = deferred_call_args(&method.sig, arg_names);
                    quote! {
                        #sig {
                            let __spring_join_point = ::spring::aop::JoinPoint::new(
                                #bean_name,
                                #struct_name,
                                Some(#trait_name),
                                #method_name,
                                vec![#(format!("{:?}", #arg_names)),*],
                            );
                            let __spring_next = || -> ::spring::SpringResult<::spring::aop::BoxedValue> {
                                let __spring_value: ::spring::SpringResult<#inner> =
                                    <#struct_path as #trait_path>::#method_ident(
                                        self.target.as_ref()
                                        #(, #call_args)*
                                    );
                                Ok(Box::new(__spring_value))
                            };
                            match self.chain.invoke(&__spring_join_point, &__spring_next) {
                                Ok(__spring_value) => {
                                    match __spring_value.downcast::<::spring::SpringResult<#inner>>() {
                                        Ok(__spring_value) => *__spring_value,
                                        Err(_) => Err(::spring::SpringError::aop(format!(
                                            "AOP result type mismatch for {}::{}",
                                            #trait_name, #method_name
                                        ))),
                                    }
                                }
                                Err(__spring_error) => Err(__spring_error),
                            }
                        }
                    }
                }
            } else if method.is_async {
                quote! {
                    #sig {
                        <#struct_path as #trait_path>::#method_ident(
                            self.target.as_ref()
                            #(, #arg_names)*
                        )
                        .await
                    }
                }
            } else {
                quote! {
                    #sig {
                        <#struct_path as #trait_path>::#method_ident(
                            self.target.as_ref()
                            #(, #arg_names)*
                        )
                    }
                }
            }
        })
        .collect();

    quote! {
        #impl_attr
        impl #trait_path for #proxy {
            #(#methods)*
        }
    }
}

struct LifecycleHooks<'a> {
    destroy: Option<&'a Ident>,
    runner: Option<&'a Ident>,
    server: Option<&'a Ident>,
}

fn render_definition(
    bean: &Bean,
    index: usize,
    resolved: &ResolvedModel,
    factory_ident: &Ident,
    definition_ident: &Ident,
    hooks: LifecycleHooks<'_>,
) -> TokenStream {
    let name = &bean.name;
    let type_name = &bean.struct_name;
    let effective_type_name = &bean.effective_type_name;
    let role = bean.role.variant();
    let scope = bean.scope.variant();
    let lazy = bean.lazy;
    let primary = bean.primary;
    let source_file = &bean.source.file;
    let source_line = bean.source.line as u32;
    let order = index as i32;
    let effective_type = effective_type_path(bean);
    // `get_by_type` matches this id; trait-object beans are stored behind a
    // sized `Arc<Arc<dyn Trait>>` wrapper, so the registered id is the
    // wrapper type (`TypeId::of` alone also accepts unsized types, but the
    // runtime downcasts can only ever produce sized handles).
    let type_id_target = bean.trait_object.as_ref().map_or_else(
        || effective_type.clone(),
        |trait_object| quote!(std::sync::Arc<#trait_object>),
    );

    let dependencies: Vec<LitStr> = bean
        .dependencies
        .iter()
        .map(|dependency| LitStr::new(dependency, Span::call_site()))
        .collect();
    let config_keys: Vec<LitStr> = bean
        .config_keys
        .iter()
        .map(|key| LitStr::new(key, Span::call_site()))
        .collect();
    let aspect_names: BTreeSet<String> = bean
        .proxy_advices
        .iter()
        .map(|advice_index| resolved.advices[*advice_index].aspect_bean.clone())
        .collect();
    let aspects: Vec<LitStr> = aspect_names
        .iter()
        .map(|name| LitStr::new(name, Span::call_site()))
        .collect();

    let advice_metadata: Vec<TokenStream> = bean
        .advice_methods
        .iter()
        .map(|advice| {
            let kind = LitStr::new(advice.kind.as_str(), Span::call_site());
            let method = LitStr::new(&advice.method, Span::call_site());
            let pointcut = LitStr::new(&advice.pointcut, Span::call_site());
            let order = advice.order;
            let is_async = advice.is_async;
            quote! {
                ::spring::AdviceInfo {
                    kind: #kind.to_string(),
                    method: #method.to_string(),
                    pointcut: #pointcut.to_string(),
                    order: #order,
                    is_async: #is_async,
                }
            }
        })
        .collect();

    // Injection decisions for this bean, straight from the resolver's table:
    // the runtime dashboard can then answer "why was this wired" without
    // replaying the report.
    let wiring_metadata: Vec<TokenStream> = resolved
        .decisions
        .iter()
        .filter(|decision| decision.owner == bean.name.as_str())
        .map(|decision| {
            let owner = LitStr::new(&decision.owner, Span::call_site());
            let site = LitStr::new(&decision.site, Span::call_site());
            let requested = LitStr::new(&decision.requested, Span::call_site());
            let reason = LitStr::new(&decision.reason, Span::call_site());
            let candidates: Vec<TokenStream> = decision
                .candidates
                .iter()
                .map(|name| {
                    let name = LitStr::new(name, Span::call_site());
                    quote!(#name.to_string())
                })
                .collect();
            let selected: Vec<TokenStream> = decision
                .selected
                .iter()
                .map(|name| {
                    let name = LitStr::new(name, Span::call_site());
                    quote!(#name.to_string())
                })
                .collect();
            quote! {
                ::spring::WiringInfo {
                    owner: #owner.to_string(),
                    site: #site.to_string(),
                    requested: #requested.to_string(),
                    candidates: vec![#(#candidates),*],
                    selected: vec![#(#selected),*],
                    reason: #reason.to_string(),
                }
            }
        })
        .collect();

    let mut steps = Vec::new();
    if !dependencies.is_empty() {
        steps.push(quote! {
            let builder = builder.dependencies([#(#dependencies),*]);
        });
    }
    if !config_keys.is_empty() {
        steps.push(quote! {
            let builder = builder.config_keys([#(#config_keys),*]);
        });
    }
    if !aspects.is_empty() {
        steps.push(quote! {
            let builder = builder.aspects([#(#aspects),*]);
        });
    }
    if !advice_metadata.is_empty() {
        steps.push(quote! {
            let builder = builder.advices(vec![#(#advice_metadata),*]);
        });
    }
    if !wiring_metadata.is_empty() {
        steps.push(quote! {
            let builder = builder.wiring(vec![#(#wiring_metadata),*]);
        });
    }
    if let Some(destroy_ident) = hooks.destroy {
        steps.push(quote! {
            let builder = builder.destroy(#destroy_ident);
        });
    }
    if let Some(runner_ident) = hooks.runner {
        steps.push(quote! {
            let builder = builder.runner(#runner_ident);
        });
    }
    if let Some(server_ident) = hooks.server {
        steps.push(quote! {
            let builder = builder.server(#server_ident);
        });
    }
    if let Some(condition) = &bean.condition {
        let condition = render_condition(condition);
        steps.push(quote! {
            let builder = builder.when_shared(#condition);
        });
    }

    quote! {
        pub fn #definition_ident() -> ::spring::BeanDefinition {
            let builder = ::spring::BeanDefinition::builder(#name)
                .type_name(#type_name)
                .effective_type_name(#effective_type_name)
                .role(::spring::BeanRole::#role)
                .scope(::spring::Scope::#scope)
                .lazy(#lazy)
                .primary(#primary)
                .order(#order)
                .type_id(std::any::TypeId::of::<#type_id_target>())
                .source(#source_file, #source_line);
            #(#steps)*
            builder.factory(#factory_ident).build()
        }
    }
}

fn render_condition(spec: &ConditionSpec) -> TokenStream {
    match spec {
        ConditionSpec::Property { key, value: None } => {
            let key = LitStr::new(key, Span::call_site());
            quote!(::spring::when(::spring::on_property(#key)))
        }
        ConditionSpec::Property {
            key,
            value: Some(value),
        } => {
            let key = LitStr::new(key, Span::call_site());
            let value = LitStr::new(value, Span::call_site());
            quote!(::spring::when(::spring::on_property(#key).having_value(#value)))
        }
        ConditionSpec::Profile { profiles } => {
            let profiles: Vec<LitStr> = profiles
                .iter()
                .map(|profile| LitStr::new(profile, Span::call_site()))
                .collect();
            quote!(::spring::when(::spring::on_profile([#(#profiles),*])))
        }
        ConditionSpec::Bean { target } => {
            let target = LitStr::new(target, Span::call_site());
            quote!(::spring::when(::spring::on_bean(#target)))
        }
        ConditionSpec::MissingBean { target } => {
            let target = LitStr::new(target, Span::call_site());
            quote!(::spring::when(::spring::on_missing_bean(#target)))
        }
        ConditionSpec::SingleBean { target } => {
            let target = LitStr::new(target, Span::call_site());
            quote!(::spring::when(::spring::on_single_bean(#target)))
        }
        ConditionSpec::All(conditions) => {
            let conditions: Vec<TokenStream> = conditions.iter().map(render_condition).collect();
            quote!(::spring::all(vec![#(#conditions),*]))
        }
        ConditionSpec::Any(conditions) => {
            let conditions: Vec<TokenStream> = conditions.iter().map(render_condition).collect();
            quote!(::spring::any(vec![#(#conditions),*]))
        }
        ConditionSpec::Not(inner) => {
            let inner = render_condition(inner);
            quote!(::spring::not(#inner))
        }
    }
}

fn render_destroy(bean: &Bean, ident: &Ident, visibility: TokenStream) -> TokenStream {
    let bean_name = &bean.name;
    let target = effective_type_path(bean);
    let body = match &bean.pre_destroy {
        Some(destroy) if bean.proxied => {
            let _ = destroy;
            quote! {
                bean.__spring_pre_destroy()
            }
        }
        Some(destroy) if destroy.returns_value => {
            let method = &destroy.method;
            let call = if destroy.is_async {
                quote! { ::spring::async_rt::block_on(async { bean.#method().await }) }
            } else {
                quote! { bean.#method() }
            };
            quote! {
                if let Err(error) = #call {
                    return Err(::spring::SpringError::lifecycle(
                        #bean_name,
                        "destroy",
                        error.to_string(),
                    ));
                }
                Ok(())
            }
        }
        Some(destroy) => {
            let method = &destroy.method;
            let call = if destroy.is_async {
                quote! { ::spring::async_rt::block_on(async { bean.#method().await }) }
            } else {
                quote! { bean.#method() }
            };
            quote! {
                #call;
                Ok(())
            }
        }
        None => quote! {
            Ok(())
        },
    };

    quote! {
        #visibility fn #ident(instance: &::spring::BeanInstance) -> ::spring::SpringResult<()> {
            let bean = instance.downcast_ref::<#target>().ok_or_else(|| {
                ::spring::SpringError::lifecycle(
                    #bean_name,
                    "destroy",
                    "bean instance did not match the expected type",
                )
            })?;
            #body
        }
    }
}

/// The expression turning a stored bean instance into its lifecycle handle:
/// a plain concrete downcast for stereotype structs; for `#[bean]` methods
/// returning lifecycle trait objects, the instance is stored as the sized
/// wrapper `Arc<Arc<dyn Trait>>` (`Any` downcasts need `Sized`), so the
/// downcast targets the wrapper and the payload is unwrapped.
fn caster_handle(bean: &Bean, target: &syn::Path) -> TokenStream {
    if let Some(trait_object) = &bean.trait_object {
        quote! {
            instance
                .clone()
                .downcast::<std::sync::Arc<#trait_object>>()
                .ok()
                .map(|bean| std::sync::Arc::unwrap_or_clone(bean))
        }
    } else {
        quote! { instance.clone().downcast::<#target>().ok() }
    }
}

fn render_lifecycle_caster(bean: &Bean, ident: &Ident, kind: LifecycleKind) -> TokenStream {
    let target = &bean.type_path;
    match kind {
        LifecycleKind::Runner | LifecycleKind::Server => {
            let trait_ident = format_ident!("{}", kind.trait_name());
            if let Some(trait_object) = &bean.trait_object {
                quote! {
                    fn #ident(
                        instance: &::spring::BeanInstance,
                    ) -> Option<std::sync::Arc<dyn ::spring::#trait_ident>> {
                        instance
                            .clone()
                            .downcast::<std::sync::Arc<#trait_object>>()
                            .ok()
                            .map(|bean| std::sync::Arc::unwrap_or_clone(bean))
                    }
                }
            } else {
                quote! {
                    fn #ident(
                        instance: &::spring::BeanInstance,
                    ) -> Option<std::sync::Arc<dyn ::spring::#trait_ident>> {
                        instance
                            .clone()
                            .downcast::<#target>()
                            .ok()
                            .map(|bean| bean as std::sync::Arc<dyn ::spring::#trait_ident>)
                    }
                }
            }
        }
        LifecycleKind::AsyncRunner => {
            let handle = caster_handle(bean, target);
            quote! {
                fn #ident(
                    instance: &::spring::BeanInstance,
                ) -> Option<std::sync::Arc<dyn ::spring::Runner>> {
                    #handle
                        .map(|bean| {
                            std::sync::Arc::new(::spring::AsyncRunnerAdapter::new(bean))
                                as std::sync::Arc<dyn ::spring::Runner>
                        })
                }
            }
        }
        LifecycleKind::AsyncServer => {
            let handle = caster_handle(bean, target);
            quote! {
                fn #ident(
                    instance: &::spring::BeanInstance,
                ) -> Option<std::sync::Arc<dyn ::spring::Server>> {
                    #handle
                        .map(|bean| {
                            std::sync::Arc::new(::spring::AsyncServerAdapter::new(bean))
                                as std::sync::Arc<dyn ::spring::Server>
                        })
                }
            }
        }
        LifecycleKind::None => {
            unreachable!("lifecycle casters are only rendered for lifecycle beans")
        }
    }
}

fn render_factory(
    bean: &Bean,
    resolved: &ResolvedModel,
    factory_ident: &Ident,
    visibility: TokenStream,
) -> TokenStream {
    let construction = match &bean.construction {
        Some(construction) => render_construction(bean, construction),
        None => quote! {
            return Err(::spring::SpringError::invalid_definition(
                "missing generated construction",
            ));
        },
    };
    let post_construct = bean.post_construct.as_ref().map(|post| {
        let method = &post.method;
        let bean_name = &bean.name;
        // Async hooks are bridged through the framework runtime so the
        // synchronous factory can await them.
        let call = if post.is_async {
            quote! { ::spring::async_rt::block_on(async { __spring_bean.#method().await }) }
        } else {
            quote! { __spring_bean.#method() }
        };
        if post.returns_value {
            quote! {
                if let Err(__spring_error) = #call {
                    return Err(::spring::SpringError::bean_creation(
                        #bean_name,
                        __spring_error.to_string(),
                    ));
                }
            }
        } else {
            quote! {
                #call;
            }
        }
    });

    let instance = if bean.factory_method.is_some() {
        if bean.trait_object.is_some() {
            // Trait-object lifecycles (`Arc<dyn Server>` returns) are stored
            // behind a sized wrapper: `Any` downcasts need a `Sized` type,
            // so the fat pointer itself becomes the stored value.
            quote! {
                let __spring_instance: std::sync::Arc<dyn std::any::Any + Send + Sync> =
                    std::sync::Arc::new(__spring_bean);
            }
        } else {
            quote! {
                let __spring_instance: std::sync::Arc<dyn std::any::Any + Send + Sync> =
                    __spring_bean;
            }
        }
    } else if bean.proxied {
        let proxy = format_ident!("{}", bean.effective_type_name);
        let mut sync_advices: Vec<TokenStream> = Vec::new();
        let mut async_advices: Vec<TokenStream> = Vec::new();
        for advice_index in &bean.proxy_advices {
            let advice = &resolved.advices[*advice_index];
            let adapter = advice_adapter_name(advice);
            let aspect_path = &advice.aspect_path;
            let aspect_bean = &advice.aspect_bean;
            let pointcut = &advice.pointcut;
            let order = advice.order;
            let construction = quote! {
                std::sync::Arc::new(#adapter::new(
                    ctx.require::<#aspect_path>(#aspect_bean)?,
                    #pointcut,
                    #order,
                ))
            };
            if advice.is_async {
                async_advices.push(quote! {
                    #construction as std::sync::Arc<dyn ::spring::aop::AsyncAdvice>
                });
            } else {
                sync_advices.push(quote! {
                    #construction as std::sync::Arc<dyn ::spring::aop::Advice>
                });
            }
        }
        quote! {
            let __spring_target = std::sync::Arc::new(__spring_bean);
            let __spring_advices: Vec<std::sync::Arc<dyn ::spring::aop::Advice>> =
                vec![#(#sync_advices),*];
            let __spring_chain = ::spring::aop::AdviceChain::new(__spring_advices);
            let __spring_async_advices: Vec<std::sync::Arc<dyn ::spring::aop::AsyncAdvice>> =
                vec![#(#async_advices),*];
            let __spring_async_chain = ::spring::aop::AsyncAdviceChain::new(__spring_async_advices);
            let __spring_proxy = #proxy {
                target: __spring_target,
                chain: __spring_chain,
                async_chain: __spring_async_chain,
            };
            let __spring_instance: std::sync::Arc<dyn std::any::Any + Send + Sync> =
                std::sync::Arc::new(__spring_proxy);
        }
    } else {
        quote! {
            let __spring_instance: std::sync::Arc<dyn std::any::Any + Send + Sync> =
                std::sync::Arc::new(__spring_bean);
        }
    };

    quote! {
        #visibility fn #factory_ident(
            ctx: &::spring::Container,
        ) -> ::spring::SpringResult<std::sync::Arc<dyn std::any::Any + Send + Sync>> {
            #construction
            #post_construct
            #instance
            Ok(__spring_instance)
        }
    }
}

fn render_construction(bean: &Bean, construction: &Construction) -> TokenStream {
    let struct_path = &bean.type_path;
    match construction {
        Construction::StructLiteral { fields } => {
            if fields.is_empty() {
                match bean.kind {
                    crate::ast::StructKind::Unit => quote! {
                        let mut __spring_bean = #struct_path;
                    },
                    _ => quote! {
                        let mut __spring_bean = #struct_path {};
                    },
                }
            } else {
                let field_names: Vec<&Ident> = fields.iter().map(|(name, _)| name).collect();
                let field_values: Vec<&TokenStream> =
                    fields.iter().map(|(_, value)| value).collect();
                quote! {
                    let mut __spring_bean = #struct_path {
                        #(#field_names: #field_values),*
                    };
                }
            }
        }
        Construction::Constructor {
            method,
            is_async,
            args,
        } => {
            // Async constructors (`#[autowired] async fn`) are bridged with
            // `async_rt::block_on` so the synchronous factory can await them.
            let call = if *is_async {
                quote! { ::spring::async_rt::block_on(async { #struct_path::#method(#(#args),*).await }) }
            } else {
                quote! { #struct_path::#method(#(#args),*) }
            };
            quote! {
                let mut __spring_bean = #call;
            }
        }
        Construction::ConfigProperties { prefix } => {
            quote! {
                let mut __spring_bean: #struct_path =
                    ctx.config().bind::<#struct_path>(#prefix)?;
            }
        }
        Construction::RouteTable { registrations } => {
            quote! {
                let mut __spring_bean = {
                    let mut __spring_routes = ::spring_web::RouteTable::builder();
                    #(#registrations)*
                    __spring_routes.build()
                };
            }
        }
        Construction::BeanMethod {
            parent,
            parent_type,
            method,
            returns_result,
            is_async,
            args,
        } => {
            let bean_name = &bean.name;
            let parent_literal = LitStr::new(parent, Span::call_site());
            // Async `#[bean]` methods are bridged with `async_rt::block_on`;
            // the awaited call borrows the parent only inside the future.
            let invoke = if *is_async {
                quote! { ::spring::async_rt::block_on(async { __spring_parent.#method(#(#args),*).await }) }
            } else {
                quote! { __spring_parent.#method(#(#args),*) }
            };
            if *returns_result {
                quote! {
                    let __spring_parent: std::sync::Arc<#parent_type> =
                        ctx.require(#parent_literal)?;
                    let __spring_bean = match #invoke {
                        Ok(__spring_bean) => __spring_bean,
                        Err(__spring_error) => {
                            return Err(::spring::SpringError::bean_creation(
                                #bean_name,
                                __spring_error.to_string(),
                            ));
                        }
                    };
                }
            } else {
                quote! {
                    let __spring_parent: std::sync::Arc<#parent_type> =
                        ctx.require(#parent_literal)?;
                    let __spring_bean = #invoke;
                }
            }
        }
    }
}

fn render_accessor(bean: &Bean) -> TokenStream {
    let function = format_ident!("get_{}", crate::ast::snake_case(&bean.name));
    let bean_name = &bean.name;
    let effective_type = effective_type_path(bean);
    if let Some(trait_object) = &bean.trait_object {
        // The instance is stored as the sized wrapper `Arc<Arc<dyn Trait>>`.
        quote! {
            pub fn #function(
                ctx: &::spring::Container,
            ) -> ::spring::SpringResult<std::sync::Arc<#trait_object>> {
                ctx.require::<std::sync::Arc<#trait_object>>(#bean_name)
                    .map(|bean| std::sync::Arc::unwrap_or_clone(bean))
            }
        }
    } else {
        quote! {
            pub fn #function(
                ctx: &::spring::Container,
            ) -> ::spring::SpringResult<std::sync::Arc<#effective_type>> {
                ctx.require::<#effective_type>(#bean_name)
            }
        }
    }
}

fn effective_type_path(bean: &Bean) -> TokenStream {
    if let Some(trait_object) = &bean.trait_object {
        quote!(#trait_object)
    } else if bean.proxied {
        let ident = format_ident!("{}", bean.effective_type_name);
        quote!(#ident)
    } else {
        let path = &bean.type_path;
        quote!(#path)
    }
}

fn advice_adapter_name(advice: &AdvicePlan) -> Ident {
    format_ident!(
        "__SpringAdvice{}_{}_{}",
        advice.index,
        crate::ast::snake_case(&advice.aspect_struct),
        crate::ast::snake_case(&advice.method)
    )
}

/// True when the bean participates in cross-crate exports: a public bean
/// implementing at least one public, proxyable trait. Those get a typed
/// factory (and, with `#[pre_destroy]`, a destroy passthrough) under stable
/// names that schema 2 metadata publishes.
fn exportable(bean: &Bean, model: &crate::ast::Model) -> bool {
    bean.public
        && bean.traits.iter().any(|trait_use| {
            trait_use.proxy_supported
                && model
                    .traits
                    .get(&trait_use.name)
                    .map(|trait_model| trait_model.public)
                    .unwrap_or(false)
        })
}

/// The app-side wrap proxy for an advised imported bean. Application advices
/// run outside the library's own chain: advised methods dispatch the app
/// chain around a deferred call into `inner` (the library original — plain
/// instance or library proxy — behind the trait object), pass-through
/// methods forward unchanged.
fn render_imported_proxy(bean: &ImportedBean) -> TokenStream {
    let Some(trait_use) = bean.primary_trait() else {
        return quote!();
    };
    let proxy = format_ident!("{}AppProxy", bean.struct_name);
    let trait_path = &trait_use.path;
    let bean_name = &bean.name;
    let struct_name = &bean.struct_name;
    let trait_name = &trait_use.name;
    let advised = bean
        .advised_methods
        .get(&trait_use.name)
        .cloned()
        .unwrap_or_default();
    let impl_attr = if trait_use.methods.iter().any(|method| method.is_async) {
        quote! { #[::spring::async_trait] }
    } else {
        quote! {}
    };

    let methods: Vec<TokenStream> = trait_use
        .methods
        .iter()
        .map(|method| {
            let sig = import_method_signature(method);
            let method_ident = format_ident!("{}", method.name);
            let method_name = &method.name;
            let arg_names: Vec<Ident> = (0..method.params.len())
                .map(|index| format_ident!("__spring_arg_{index}"))
                .collect();
            if advised.contains(method_name) {
                let Some(inner) = &method.result else {
                    return quote! {
                        #sig {
                            unreachable!("advised method without SpringResult<T> passed validation")
                        }
                    };
                };
                let call_args = imported_deferred_call_args(&method.params, &arg_names);
                if method.is_async {
                    quote! {
                        #sig {
                            let __spring_join_point = ::spring::aop::JoinPoint::new(
                                #bean_name,
                                #struct_name,
                                Some(#trait_name),
                                #method_name,
                                vec![#(format!("{:?}", #arg_names)),*],
                            );
                            let __spring_next = || {
                                let __spring_future: ::spring::async_rt::BoxFuture<
                                    '_,
                                    ::spring::SpringResult<::spring::aop::BoxedValue>,
                                > = Box::pin(async {
                                    let __spring_value: ::spring::SpringResult<#inner> =
                                        #trait_path::#method_ident(
                                            self.inner.as_ref()
                                            #(, #call_args)*
                                        )
                                        .await;
                                    Ok(Box::new(__spring_value) as ::spring::aop::BoxedValue)
                                });
                                __spring_future
                            };
                            match self.async_chain.invoke(&__spring_join_point, &__spring_next).await {
                                Ok(__spring_value) => {
                                    match __spring_value.downcast::<::spring::SpringResult<#inner>>() {
                                        Ok(__spring_value) => *__spring_value,
                                        Err(_) => Err(::spring::SpringError::aop(format!(
                                            "AOP result type mismatch for {}::{}",
                                            #trait_name, #method_name
                                        ))),
                                    }
                                }
                                Err(__spring_error) => Err(__spring_error),
                            }
                        }
                    }
                } else {
                    quote! {
                        #sig {
                            let __spring_join_point = ::spring::aop::JoinPoint::new(
                                #bean_name,
                                #struct_name,
                                Some(#trait_name),
                                #method_name,
                                vec![#(format!("{:?}", #arg_names)),*],
                            );
                            let __spring_next = || -> ::spring::SpringResult<::spring::aop::BoxedValue> {
                                let __spring_value: ::spring::SpringResult<#inner> =
                                    #trait_path::#method_ident(
                                        self.inner.as_ref()
                                        #(, #call_args)*
                                    );
                                Ok(Box::new(__spring_value))
                            };
                            match self.chain.invoke(&__spring_join_point, &__spring_next) {
                                Ok(__spring_value) => {
                                    match __spring_value.downcast::<::spring::SpringResult<#inner>>() {
                                        Ok(__spring_value) => *__spring_value,
                                        Err(_) => Err(::spring::SpringError::aop(format!(
                                            "AOP result type mismatch for {}::{}",
                                            #trait_name, #method_name
                                        ))),
                                    }
                                }
                                Err(__spring_error) => Err(__spring_error),
                            }
                        }
                    }
                }
            } else {
                let dot_await = if method.is_async {
                    quote!(.await)
                } else {
                    quote!()
                };
                quote! {
                    #sig {
                        #trait_path::#method_ident(
                            self.inner.as_ref()
                            #(, #arg_names)*
                        )
                        #dot_await
                    }
                }
            }
        })
        .collect();

    quote! {
        pub struct #proxy {
            inner: std::sync::Arc<dyn #trait_path>,
            // Erased handle to the same construction, kept so the destroy
            // hook can forward to the library's destroy passthrough.
            inner_any: std::sync::Arc<dyn std::any::Any + Send + Sync>,
            chain: ::spring::aop::AdviceChain,
            async_chain: ::spring::aop::AsyncAdviceChain,
        }

        #impl_attr
        impl #trait_path for #proxy {
            #(#methods)*
        }
    }
}

/// Rebuilds a method signature from schema 2 metadata. Parameter names are
/// synthetic — Rust matches impl parameters by position and type, not name.
fn import_method_signature(method: &crate::imports::ImportedTraitMethod) -> TokenStream {
    let function = if method.is_async {
        quote!(async fn)
    } else {
        quote!(fn)
    };
    let name = format_ident!("{}", method.name);
    let params = method.params.iter().enumerate().map(|(index, ty)| {
        let arg = format_ident!("__spring_arg_{index}");
        quote!(#arg: #ty)
    });
    let output = match &method.output {
        Some(ty) => quote!( -> #ty),
        None => quote!(),
    };
    quote! { #function #name(&self #(, #params)*) #output }
}

/// Same clone semantics as `deferred_call_args`, driven by metadata types.
fn imported_deferred_call_args(params: &[syn::Type], arg_names: &[Ident]) -> Vec<TokenStream> {
    params
        .iter()
        .zip(arg_names)
        .map(|(ty, name)| match ty {
            syn::Type::Reference(_) => quote! { #name },
            _ => quote! { #name.clone() },
        })
        .collect()
}

/// The replacement factory for an advised imported bean: construct the
/// original through the library's typed factory, recover the concrete
/// storage type published in metadata, expose it as the trait object, and
/// chain the application advices around it.
fn render_imported_factory(
    bean: &ImportedBean,
    resolved: &ResolvedModel,
    factory_ident: &Ident,
) -> TokenStream {
    let Some(trait_use) = bean.primary_trait() else {
        return quote!();
    };
    let trait_path = &trait_use.path;
    let typed_factory = bean
        .typed_factory
        .as_ref()
        .expect("advised imported beans carry a typed factory");
    let effective_path = &bean.effective_path;
    let proxy = format_ident!("{}AppProxy", bean.struct_name);

    let mut sync_advices: Vec<TokenStream> = Vec::new();
    let mut async_advices: Vec<TokenStream> = Vec::new();
    for advice_index in &bean.proxy_advices {
        let advice = &resolved.advices[*advice_index];
        let adapter = advice_adapter_name(advice);
        let aspect_path = &advice.aspect_path;
        let aspect_bean = &advice.aspect_bean;
        let pointcut = &advice.pointcut;
        let order = advice.order;
        let construction = quote! {
            std::sync::Arc::new(#adapter::new(
                ctx.require::<#aspect_path>(#aspect_bean)?,
                #pointcut,
                #order,
            ))
        };
        if advice.is_async {
            async_advices.push(quote! {
                #construction as std::sync::Arc<dyn ::spring::aop::AsyncAdvice>
            });
        } else {
            sync_advices.push(quote! {
                #construction as std::sync::Arc<dyn ::spring::aop::Advice>
            });
        }
    }

    quote! {
        fn #factory_ident(
            ctx: &::spring::Container,
        ) -> ::spring::SpringResult<std::sync::Arc<dyn std::any::Any + Send + Sync>> {
            let __spring_inner_any: std::sync::Arc<dyn std::any::Any + Send + Sync> =
                #typed_factory(ctx)?;
            let __spring_inner: std::sync::Arc<#effective_path> =
                match std::sync::Arc::downcast::<#effective_path>(__spring_inner_any.clone()) {
                    Ok(__spring_typed) => __spring_typed,
                    Err(_) => {
                        return Err(::spring::SpringError::invalid_definition(
                            "library typed factory produced an unexpected instance type",
                        ));
                    }
                };
            let __spring_inner_trait: std::sync::Arc<dyn #trait_path> = __spring_inner;
            let __spring_advices: Vec<std::sync::Arc<dyn ::spring::aop::Advice>> =
                vec![#(#sync_advices),*];
            let __spring_chain = ::spring::aop::AdviceChain::new(__spring_advices);
            let __spring_async_advices: Vec<std::sync::Arc<dyn ::spring::aop::AsyncAdvice>> =
                vec![#(#async_advices),*];
            let __spring_async_chain =
                ::spring::aop::AsyncAdviceChain::new(__spring_async_advices);
            let __spring_proxy = #proxy {
                inner: __spring_inner_trait,
                inner_any: __spring_inner_any,
                chain: __spring_chain,
                async_chain: __spring_async_chain,
            };
            Ok(std::sync::Arc::new(__spring_proxy))
        }
    }
}

/// Forwards destruction to the library's exported destroy passthrough via
/// the erased inner handle.
fn render_imported_destroy(bean: &ImportedBean, ident: &Ident) -> TokenStream {
    let bean_name = &bean.name;
    let destroy_fn = bean
        .destroy_fn
        .as_ref()
        .expect("destroy hooks are only rendered when destroy_fn exists");
    let proxy = format_ident!("{}AppProxy", bean.struct_name);
    quote! {
        fn #ident(instance: &::spring::BeanInstance) -> ::spring::SpringResult<()> {
            let __spring_proxy = instance.downcast_ref::<#proxy>().ok_or_else(|| {
                ::spring::SpringError::lifecycle(
                    #bean_name,
                    "destroy",
                    "bean instance did not match the expected type",
                )
            })?;
            #destroy_fn(&__spring_proxy.inner_any)
        }
    }
}

/// The replacement definition swapped in for an advised imported bean:
/// scope/lazy/primary/dependencies/config_keys/condition come from the
/// library metadata, storage and effective types point at the wrap proxy.
fn render_imported_definition(
    bean: &ImportedBean,
    index: usize,
    resolved: &ResolvedModel,
    factory_ident: &Ident,
    destroy_ident: Option<&Ident>,
    definition_ident: &Ident,
) -> TokenStream {
    let name = &bean.name;
    let type_name = &bean.struct_name;
    let proxy = format_ident!("{}AppProxy", bean.struct_name);
    let effective_type_name = format!("{}AppProxy", bean.struct_name);
    let effective_type_name = LitStr::new(&effective_type_name, Span::call_site());
    let role = imported_role_variant(&bean.role);
    let scope = imported_scope_variant(&bean.scope);
    let lazy = bean.lazy;
    let primary = bean.primary;
    let order = index as i32;

    let dependencies: Vec<LitStr> = bean
        .dependencies
        .iter()
        .map(|dependency| LitStr::new(dependency, Span::call_site()))
        .collect();
    let config_keys: Vec<LitStr> = bean
        .config_keys
        .iter()
        .map(|key| LitStr::new(key, Span::call_site()))
        .collect();
    let aspect_names: BTreeSet<String> = bean
        .proxy_advices
        .iter()
        .map(|advice_index| resolved.advices[*advice_index].aspect_bean.clone())
        .collect();
    let aspects: Vec<LitStr> = aspect_names
        .iter()
        .map(|name| LitStr::new(name, Span::call_site()))
        .collect();

    let mut steps = Vec::new();
    if !dependencies.is_empty() {
        steps.push(quote! {
            let builder = builder.dependencies([#(#dependencies),*]);
        });
    }
    if !config_keys.is_empty() {
        steps.push(quote! {
            let builder = builder.config_keys([#(#config_keys),*]);
        });
    }
    if !aspects.is_empty() {
        steps.push(quote! {
            let builder = builder.aspects([#(#aspects),*]);
        });
    }
    if let Some(ident) = destroy_ident {
        steps.push(quote! {
            let builder = builder.destroy(#ident);
        });
    }
    if let Some(condition) = &bean.condition {
        let condition = render_condition(condition);
        steps.push(quote! {
            let builder = builder.when_shared(#condition);
        });
    }
    let source = bean.source_file.as_ref().map(|file| {
        let line = bean.source_line.unwrap_or(0);
        quote! { .source(#file, #line) }
    });

    quote! {
        fn #definition_ident() -> ::spring::BeanDefinition {
            let builder = ::spring::BeanDefinition::builder(#name)
                .type_name(#type_name)
                .effective_type_name(#effective_type_name)
                .role(::spring::BeanRole::#role)
                .scope(::spring::Scope::#scope)
                .lazy(#lazy)
                .primary(#primary)
                .order(#order)
                .type_id(std::any::TypeId::of::<#proxy>())
                #source;
            #(#steps)*
            builder.factory(#factory_ident).build()
        }
    }
}

fn imported_role_variant(role: &str) -> TokenStream {
    match role {
        "service" => quote!(Service),
        "repository" => quote!(Repository),
        "controller" => quote!(Controller),
        "configuration" => quote!(Configuration),
        "aspect" => quote!(Aspect),
        _ => quote!(Component),
    }
}

fn imported_scope_variant(scope: &str) -> TokenStream {
    match scope {
        "prototype" => quote!(Prototype),
        _ => quote!(Singleton),
    }
}

/// Accessor for an advised imported bean: the library's typed accessor no
/// longer matches the stored wrap proxy, so the app exports its own.
fn render_imported_accessor(bean: &ImportedBean) -> TokenStream {
    let function = format_ident!("get_{}", crate::ast::snake_case(&bean.name));
    let bean_name = &bean.name;
    let proxy = format_ident!("{}AppProxy", bean.struct_name);
    let Some(trait_use) = bean.primary_trait() else {
        return quote!();
    };
    let trait_path = &trait_use.path;
    quote! {
        pub fn #function(
            ctx: &::spring::Container,
        ) -> ::spring::SpringResult<std::sync::Arc<dyn #trait_path>> {
            Ok(ctx.require::<#proxy>(#bean_name)?)
        }
    }
}
