use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{Expr, GenericArgument, Lit, LitStr, PathArguments, ReturnType, Type, TypeParamBound};

use crate::ast::{snake_case, AdviceKind, Bean, Construction, Model, StructKind, ValueSpec};
use crate::diagnostic::{Diagnostic, SourceRef};
use crate::imports::ImportedPackages;
use crate::pointcut;

#[derive(Clone, Debug)]
pub struct AdvicePlan {
    pub index: usize,
    pub aspect_bean: String,
    pub aspect_struct: String,
    pub aspect_path: syn::Path,
    pub method: String,
    pub kind: AdviceKind,
    pub pointcut: String,
    pub order: i32,
    /// `async fn` advice; matched pairs must agree on asyncness (E0034).
    pub is_async: bool,
    pub params: Vec<Type>,
    pub output: ReturnType,
    pub source: SourceRef,
}

pub struct ResolvedModel {
    pub model: Model,
    pub advices: Vec<AdvicePlan>,
    pub imports: ImportedPackages,
    pub decisions: Vec<WiringDecision>,
}

pub fn resolve(mut model: Model, mut imports: ImportedPackages) -> ResolvedModel {
    rewrite_known_types(&mut model, &imports);
    let advices = plan_aop(&mut model, &mut imports);
    validate_advices(&advices, &mut model.diagnostics);
    validate_lifecycle_beans(&mut model);
    validate_factory_methods(&mut model);
    synthesize_route_table(&mut model, &imports);
    let decisions = resolve_dependencies(&mut model, &imports);
    detect_cycles(&mut model);
    validate_accessor_names(&mut model, &imports);
    warn_on_use_import_conflicts(&mut model);
    ResolvedModel {
        model,
        advices,
        imports,
        decisions,
    }
}

/// A name imported from two different paths resolves to whichever import was
/// scanned first; report it instead of leaving the ambiguity silent.
fn warn_on_use_import_conflicts(model: &mut Model) {
    for (name, second_path) in &model.use_import_conflicts {
        let first_path = model
            .use_imports
            .get(name)
            .map(String::as_str)
            .unwrap_or_default();
        model.diagnostics.push(Diagnostic::warning(
            "W0202",
            format!(
                "name `{name}` is imported from two paths (`{first_path}` and `{second_path}`); \
                 generated signatures use the first, qualify the type explicitly to override"
            ),
        ));
    }
}

fn validate_factory_methods(model: &mut Model) {
    let proxied: HashSet<String> = model
        .beans
        .iter()
        .filter(|bean| bean.proxied)
        .map(|bean| bean.name.clone())
        .collect();
    let mut diagnostics = Vec::new();
    for bean in &model.beans {
        let Some(factory) = &bean.factory_method else {
            continue;
        };
        if proxied.contains(&factory.parent) {
            diagnostics.push(
                Diagnostic::error(
                    "E0414",
                    format!(
                        "bean `{}` is produced by `{}`, which is proxied for AOP; a #[configuration] class cannot be proxied because the generated proxy does not expose its inherent methods",
                        bean.name, factory.parent
                    ),
                )
                .at(&bean.source),
            );
        }
    }
    model.diagnostics.extend(diagnostics);
}

/// Builds the synthetic `webRoutes` bean from every annotated route, so a
/// single `spring_web::RouteTable` bean can be injected into an HTTP server
/// starter. Runs after AOP planning (controller effective types are known)
/// and before dependency resolution (the bean joins topology and cycles).
fn synthesize_route_table(model: &mut Model, imports: &ImportedPackages) {
    let mut diagnostics = Vec::new();

    let mut seen: HashMap<(&str, &str), &str> = HashMap::new();
    for bean in &model.beans {
        for route in &bean.routes {
            // A WS route occupies the same endpoint as a GET: the upgrade
            // travels on a GET. Conflicts are keyed on that effective verb,
            // so `#[ws("/chat")]` vs `#[get("/chat")]` (and two WS routes on
            // one path) both report as duplicates.
            let conflict_method = if route.method == "WS" {
                "GET"
            } else {
                route.method.as_str()
            };
            let key = (conflict_method, route.path.as_str());
            if let Some(previous) = seen.get(&key) {
                diagnostics.push(
                    Diagnostic::error(
                        "E0432",
                        format!(
                            "route {} `{}` is declared by both `{previous}` and `{}`; HTTP routing requires unique verb + path pairs",
                            route.method, route.path, bean.name
                        ),
                    )
                    .at(&route.source),
                );
                continue;
            }
            seen.insert(key, bean.name.as_str());
        }
    }
    if !diagnostics.is_empty() {
        model.diagnostics.extend(diagnostics);
        return;
    }

    let controllers: Vec<&Bean> = model
        .beans
        .iter()
        .filter(|bean| !bean.routes.is_empty())
        .collect();
    if controllers.is_empty() {
        return;
    }

    // Resolve middleware beans up front: each must exist (locally or as an
    // exported library bean) and implement `spring_web::Middleware` (sync) or
    // `spring_web::AsyncMiddleware`. The implemented trait picks the chain
    // layer the generated registration pushes into.
    struct MiddlewareRef {
        bean_name: String,
        effective_type: TokenStream,
        is_async: bool,
    }
    let mut middleware_refs: HashMap<String, MiddlewareRef> = HashMap::new();
    let mut middleware_order: Vec<String> = Vec::new();
    let find_bean = |name: &str| -> Option<(String, TokenStream)> {
        for bean in &model.beans {
            if bean.name == name {
                return Some((bean.name.clone(), effective_type_path(bean)));
            }
        }
        for package in &imports.packages {
            for bean in &package.beans {
                if bean.name == name && bean.public {
                    let path = &bean.effective_path;
                    return Some((bean.name.clone(), quote!(#path)));
                }
            }
        }
        None
    };
    // `None` when the bean implements neither middleware trait; a bean
    // implementing both is treated as sync so the choice stays deterministic.
    let middleware_kind = |name: &str| -> Option<bool> {
        for bean in &model.beans {
            if bean.name == name {
                return middleware_kind_from_names(
                    bean.traits.iter().map(|trait_use| trait_use.name.as_str()),
                );
            }
        }
        for package in &imports.packages {
            for bean in &package.beans {
                if bean.name == name && bean.public {
                    return middleware_kind_from_names(
                        bean.traits.iter().map(|trait_use| trait_use.name.as_str()),
                    );
                }
            }
        }
        None
    };
    for controller in &controllers {
        for route in &controller.routes {
            for name in &route.middleware {
                if middleware_refs.contains_key(name) {
                    continue;
                }
                let Some((bean_name, effective_type)) = find_bean(name) else {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0434",
                            format!(
                                "route `{} {}` on bean `{}` refers to middleware bean `{name}`, which is not defined or exported",
                                route.method, route.path, controller.name
                            ),
                        )
                        .at(&route.source),
                    );
                    continue;
                };
                let Some(is_async) = middleware_kind(name) else {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0434",
                            format!(
                                "bean `{name}` is referenced as route middleware by `{}` on `{}` but implements neither `spring_web::Middleware` nor `spring_web::AsyncMiddleware`",
                                route.path, controller.name
                            ),
                        )
                        .at(&route.source),
                    );
                    continue;
                };
                middleware_refs.insert(
                    name.clone(),
                    MiddlewareRef {
                        bean_name,
                        effective_type,
                        is_async,
                    },
                );
                middleware_order.push(name.clone());
            }
        }
    }
    if !diagnostics.is_empty() {
        model.diagnostics.extend(diagnostics);
        return;
    }

    let mut registrations: Vec<TokenStream> = Vec::new();
    for middleware_name in &middleware_order {
        let middleware = &middleware_refs[middleware_name];
        let effective_type = &middleware.effective_type;
        let bean_literal = LitStr::new(&middleware.bean_name, Span::call_site());
        let var = format_ident!("__spring_mw_{}", snake_case(middleware_name));
        if middleware.is_async {
            registrations.push(quote! {
                let #var: std::sync::Arc<dyn ::spring_web::AsyncMiddleware> =
                    ctx.require::<#effective_type>(#bean_literal)?;
            });
        } else {
            registrations.push(quote! {
                let #var: std::sync::Arc<dyn ::spring_web::Middleware> =
                    ctx.require::<#effective_type>(#bean_literal)?;
            });
        }
    }
    for controller in &controllers {
        let effective_type = effective_type_path(controller);
        let bean_literal = LitStr::new(&controller.name, Span::call_site());
        let mut route_calls = Vec::new();
        for route in &controller.routes {
            let handler = &route.handler;
            let path_literal = LitStr::new(&route.path, Span::call_site());
            let mut with_middleware = Vec::new();
            for name in &route.middleware {
                let var = format_ident!("__spring_mw_{}", snake_case(name));
                let layer = if middleware_refs[name].is_async {
                    quote! {
                        .with_async_middleware(std::sync::Arc::clone(&#var))
                    }
                } else {
                    quote! {
                        .with_middleware(std::sync::Arc::clone(&#var))
                    }
                };
                with_middleware.push(layer);
            }
            // WS routes are always async (validated at scan time): the
            // controller method receives the session and the upgrade-request
            // snapshot and runs until the session ends. The controller is
            // injected through its effective (proxied) type, so WS handlers
            // participate in AOP exactly like route handlers.
            let registration = if route.method == "WS" {
                // Route-level WS knobs ride the registration: subprotocol
                // offers and the adapter's send-buffer bound.
                let mut ws_builder = Vec::new();
                if !route.subprotocols.is_empty() {
                    let protocols = route
                        .subprotocols
                        .iter()
                        .map(|protocol| LitStr::new(protocol, Span::call_site()));
                    ws_builder.push(quote! {
                        .with_subprotocols([#(#protocols.to_string()),*])
                    });
                }
                if let Some(size) = route.max_write_buffer_size {
                    ws_builder.push(quote! {
                        .with_max_write_buffer_size(#size)
                    });
                }
                quote! {
                    ::spring_web::RouteDef::ws(
                        #path_literal,
                        ::spring_web::ws_handler_fn({
                            let __spring_controller = std::sync::Arc::clone(&__spring_controller);
                            move |__spring_session, __spring_request| {
                                let __spring_controller =
                                    std::sync::Arc::clone(&__spring_controller);
                                async move {
                                    __spring_controller
                                        .#handler(__spring_session, __spring_request)
                                        .await
                                }
                            }
                        }),
                    )
                    #(#ws_builder)*
                }
            } else {
                let verb = match route.method.as_str() {
                    "GET" => quote!(get),
                    "POST" => quote!(post),
                    "PUT" => quote!(put),
                    "DELETE" => quote!(delete),
                    "PATCH" => quote!(patch),
                    "HEAD" => quote!(head),
                    "OPTIONS" => quote!(options),
                    other => {
                        unreachable!("route verbs are validated at scan time: {other}")
                    }
                };
                if route.is_async {
                    let verb = format_ident!("{verb}_async");
                    // The returned future must own its controller handle, so the
                    // closure clones the Arc into an `async move` block.
                    quote! {
                        ::spring_web::RouteDef::#verb(
                            #path_literal,
                            ::spring_web::async_handler_fn({
                                let __spring_controller = std::sync::Arc::clone(&__spring_controller);
                                move |__spring_request| {
                                    let __spring_controller =
                                        std::sync::Arc::clone(&__spring_controller);
                                    async move {
                                        __spring_controller.#handler(__spring_request).await
                                    }
                                }
                            }),
                        )
                    }
                } else {
                    let verb = format_ident!("{verb}");
                    quote! {
                        ::spring_web::RouteDef::#verb(
                            #path_literal,
                            ::spring_web::handler_fn({
                                let __spring_controller = std::sync::Arc::clone(&__spring_controller);
                                move |__spring_request| {
                                    __spring_controller.#handler(__spring_request)
                                }
                            }),
                        )
                    }
                }
            };
            route_calls.push(quote! {
                __spring_routes = __spring_routes.route(
                    #registration
                    #(#with_middleware)*
                );
            });
        }
        registrations.push(quote! {
            {
                let __spring_controller: std::sync::Arc<#effective_type> =
                    ctx.require::<#effective_type>(#bean_literal)?;
                #(#route_calls)*
            }
        });
    }

    let source = controllers
        .first()
        .and_then(|bean| bean.routes.first())
        .map(|route| route.source.clone())
        .expect("controllers have at least one route");

    model.beans.push(Bean {
        name: "webRoutes".to_string(),
        struct_name: "RouteTable".to_string(),
        public: true,
        kind: StructKind::Named,
        type_path: syn::parse_str::<syn::Path>("::spring_web::RouteTable")
            .expect("static path parses"),
        trait_object: None,
        role: crate::ast::Role::Component,
        scope: crate::ast::Scope::Singleton,
        lazy: false,
        primary: false,
        source,
        fields: Vec::new(),
        constructor: None,
        post_construct: None,
        pre_destroy: None,
        factory_method: None,
        condition: None,
        lifecycle: crate::ast::LifecycleKind::None,
        config_properties: None,
        traits: Vec::new(),
        advice_methods: Vec::new(),
        aspect_order: 0,
        routes: Vec::new(),
        construction: Some(Construction::RouteTable { registrations }),
        dependencies: controllers
            .iter()
            .map(|bean| bean.name.clone())
            .chain(middleware_order.clone())
            .collect(),
        lazy_dependencies: Vec::new(),
        config_keys: Vec::new(),
        effective_type_name: "RouteTable".to_string(),
        proxied: false,
        advised_methods: Default::default(),
        proxy_advices: Vec::new(),
    });
}

/// Maps the middleware traits a bean implements onto its chain layer:
/// `Some(false)` sync (`Middleware`), `Some(true)` async (`AsyncMiddleware`),
/// `None` neither. A bean implementing both is treated as sync so the choice
/// stays deterministic.
fn middleware_kind_from_names<'a>(trait_names: impl Iterator<Item = &'a str>) -> Option<bool> {
    let names: Vec<&str> = trait_names.collect();
    let sync = names.contains(&"Middleware");
    let is_async = names.contains(&"AsyncMiddleware");
    match (sync, is_async) {
        (true, _) => Some(false),
        (false, true) => Some(true),
        (false, false) => None,
    }
}

fn validate_lifecycle_beans(model: &mut Model) {
    use crate::ast::LifecycleKind;
    let mut diagnostics = Vec::new();
    for bean in &model.beans {
        if bean.lifecycle == LifecycleKind::None {
            continue;
        }
        let code = match bean.lifecycle {
            LifecycleKind::Runner | LifecycleKind::AsyncRunner => "E0402",
            _ => "E0403",
        };
        let trait_name = bean.lifecycle.trait_name();
        if bean.proxied {
            diagnostics.push(
                Diagnostic::error(
                    code,
                    format!(
                        "bean `{}` implements `spring::{trait_name}` but is proxied for AOP; lifecycle beans cannot be proxied because the proxy only forwards the advised traits",
                        bean.name
                    ),
                )
                .at(&bean.source),
            );
        }
        if bean.scope != crate::ast::Scope::Singleton {
            diagnostics.push(
                Diagnostic::error(
                    code,
                    format!(
                        "bean `{}` implements `spring::{trait_name}` and must be a singleton; remove `scope = \"prototype\"`",
                        bean.name
                    ),
                )
                .at(&bean.source),
            );
        }
    }
    model.diagnostics.extend(diagnostics);
}

fn rewrite_known_types(model: &mut Model, imports: &ImportedPackages) {
    let mut paths = std::collections::BTreeMap::new();
    for package in &imports.packages {
        for bean in &package.beans {
            if bean.public {
                paths
                    .entry(bean.struct_name.clone())
                    .or_insert_with(|| absolute_path_string(&bean.type_path));
            }
            for trait_use in &bean.traits {
                paths
                    .entry(trait_use.name.clone())
                    .or_insert_with(|| absolute_path_string(&trait_use.path));
            }
        }
    }
    // Precedence: framework names, then locally defined types, then plain
    // `use` imports — a local definition beats an imported one with the same
    // name because the crate-qualified path is always correct.
    paths.extend(model.use_imports.clone());
    paths.extend(model.type_paths.clone());
    let rewriter = TypeRewriter { paths };
    for bean in &mut model.beans {
        for field in &mut bean.fields {
            rewriter.rewrite_type(&mut field.ty);
        }
        if let Some(constructor) = &mut bean.constructor {
            for param in &mut constructor.params {
                rewriter.rewrite_type(&mut param.ty);
            }
        }
    }
    for trait_model in model.traits.values_mut() {
        for method in &mut trait_model.methods {
            for input in &mut method.sig.inputs {
                if let syn::FnArg::Typed(pat_type) = input {
                    rewriter.rewrite_type(&mut pat_type.ty);
                }
            }
            if let ReturnType::Type(_, ty) = &mut method.sig.output {
                rewriter.rewrite_type(ty);
            }
            if let Some(inner) = &mut method.spring_result_inner {
                rewriter.rewrite_type(inner);
            }
        }
    }
}

struct TypeRewriter {
    paths: std::collections::BTreeMap<String, String>,
}

fn absolute_path_string(path: &syn::Path) -> String {
    let mut output = String::new();
    if path.leading_colon.is_some() {
        output.push_str("::");
    }
    for (index, segment) in path.segments.iter().enumerate() {
        if index > 0 {
            output.push_str("::");
        }
        output.push_str(&segment.ident.to_string());
    }
    output
}

/// Framework names are resolved to absolute paths so generated signatures do
/// not depend on imports in the user's module.
fn framework_path(name: &str) -> Option<&'static str> {
    match name {
        "Arc" => Some("std::sync::Arc"),
        "SpringResult" => Some("::spring::SpringResult"),
        "SpringError" => Some("::spring::SpringError"),
        "Container" => Some("::spring::Container"),
        "BeanDefinition" => Some("::spring::BeanDefinition"),
        "BeanRole" => Some("::spring::BeanRole"),
        "Scope" => Some("::spring::Scope"),
        "AdviceInfo" => Some("::spring::AdviceInfo"),
        "Config" => Some("::spring::Config"),
        "JoinPoint" => Some("::spring::aop::JoinPoint"),
        "ProceedingJoinPoint" => Some("::spring::aop::ProceedingJoinPoint"),
        "Advice" => Some("::spring::aop::Advice"),
        "AdviceChain" => Some("::spring::aop::AdviceChain"),
        "AdviceKind" => Some("::spring::aop::AdviceKind"),
        "BoxedValue" => Some("::spring::aop::BoxedValue"),
        "ProceedFn" => Some("::spring::aop::ProceedFn"),
        "AsyncProceedFn" => Some("::spring::aop::AsyncProceedFn"),
        "AsyncAdvice" => Some("::spring::aop::AsyncAdvice"),
        "AsyncAdviceChain" => Some("::spring::aop::AsyncAdviceChain"),
        "AsyncProceedingJoinPoint" => Some("::spring::aop::AsyncProceedingJoinPoint"),
        "RouteTable" => Some("::spring_web::RouteTable"),
        "RouteDef" => Some("::spring_web::RouteDef"),
        "HttpServerProperties" => Some("::spring_web::HttpServerProperties"),
        "Lazy" => Some("::spring::Lazy"),
        "Middleware" => Some("::spring_web::Middleware"),
        "AsyncMiddleware" => Some("::spring_web::AsyncMiddleware"),
        "ErrorEncoder" => Some("::spring_web::ErrorEncoder"),
        _ => None,
    }
}

impl TypeRewriter {
    fn rewrite_type(&self, ty: &mut Type) {
        match ty {
            Type::Path(path) => {
                if let Some(qself) = &mut path.qself {
                    self.rewrite_type(&mut qself.ty);
                }
                self.rewrite_path(&mut path.path);
            }
            Type::Reference(reference) => self.rewrite_type(&mut reference.elem),
            Type::Slice(slice) => self.rewrite_type(&mut slice.elem),
            Type::Array(array) => self.rewrite_type(&mut array.elem),
            Type::Tuple(tuple) => {
                for element in &mut tuple.elems {
                    self.rewrite_type(element);
                }
            }
            Type::Paren(paren) => self.rewrite_type(&mut paren.elem),
            Type::Group(group) => self.rewrite_type(&mut group.elem),
            Type::Ptr(pointer) => self.rewrite_type(&mut pointer.elem),
            Type::TraitObject(object) => {
                for bound in &mut object.bounds {
                    self.rewrite_bound(bound);
                }
            }
            Type::ImplTrait(impl_trait) => {
                for bound in &mut impl_trait.bounds {
                    self.rewrite_bound(bound);
                }
            }
            Type::BareFn(function) => {
                for input in &mut function.inputs {
                    self.rewrite_type(&mut input.ty);
                }
                if let ReturnType::Type(_, output) = &mut function.output {
                    self.rewrite_type(output);
                }
            }
            _ => {}
        }
    }

    fn rewrite_bound(&self, bound: &mut TypeParamBound) {
        if let TypeParamBound::Trait(trait_bound) = bound {
            self.rewrite_path(&mut trait_bound.path);
        }
    }

    fn rewrite_path(&self, path: &mut syn::Path) {
        for segment in &mut path.segments {
            self.rewrite_arguments(&mut segment.arguments);
        }
        if path.leading_colon.is_none() && path.segments.len() == 1 {
            let name = path.segments[0].ident.to_string();
            let replacement_path = framework_path(&name)
                .map(ToString::to_string)
                .or_else(|| self.paths.get(&name).cloned());
            if let Some(full_path) = replacement_path {
                if let Ok(mut replacement) = syn::parse_str::<syn::Path>(&full_path) {
                    let arguments = path.segments[0].arguments.clone();
                    if let Some(last) = replacement.segments.last_mut() {
                        last.arguments = arguments;
                    }
                    *path = replacement;
                }
            }
        }
    }

    fn rewrite_arguments(&self, arguments: &mut PathArguments) {
        match arguments {
            PathArguments::AngleBracketed(arguments) => {
                for argument in &mut arguments.args {
                    match argument {
                        GenericArgument::Type(ty) => self.rewrite_type(ty),
                        GenericArgument::AssocType(assoc) => self.rewrite_type(&mut assoc.ty),
                        GenericArgument::Constraint(constraint) => {
                            for bound in &mut constraint.bounds {
                                self.rewrite_bound(bound);
                            }
                        }
                        _ => {}
                    }
                }
            }
            PathArguments::Parenthesized(arguments) => {
                for input in &mut arguments.inputs {
                    self.rewrite_type(input);
                }
                if let ReturnType::Type(_, output) = &mut arguments.output {
                    self.rewrite_type(output);
                }
            }
            PathArguments::None => {}
        }
    }
}

fn plan_aop(model: &mut Model, imports: &mut crate::imports::ImportedPackages) -> Vec<AdvicePlan> {
    let mut advices = Vec::new();
    for bean in &model.beans {
        if bean.role != crate::ast::Role::Aspect {
            continue;
        }
        for advice in &bean.advice_methods {
            advices.push(AdvicePlan {
                index: advices.len(),
                aspect_bean: bean.name.clone(),
                aspect_struct: bean.struct_name.clone(),
                aspect_path: bean.type_path.clone(),
                method: advice.method.clone(),
                kind: advice.kind,
                pointcut: advice.pointcut.clone(),
                order: advice.order,
                is_async: advice.is_async,
                params: advice.params.clone(),
                output: advice.output.clone(),
                source: advice.source.clone(),
            });
        }
    }

    let traits = &model.traits;
    let mut matched = vec![false; advices.len()];
    // Boundary diagnostics fire once per (advice, bean) pair, not once per
    // matched method.
    let mut reported_boundaries: HashSet<(usize, String)> = HashSet::new();

    for advice in &advices {
        for bean in model.beans.iter_mut() {
            if bean.role == crate::ast::Role::Aspect {
                continue;
            }
            let bean_name = bean.name.clone();
            let struct_name = bean.struct_name.clone();
            let trait_uses = bean.traits.clone();

            for trait_use in &trait_uses {
                let Some(trait_model) = traits.get(&trait_use.name) else {
                    continue;
                };
                for method in &trait_model.methods {
                    let method_name = method.sig.ident.to_string();
                    if !pointcut::matches(
                        &advice.pointcut,
                        &bean_name,
                        &struct_name,
                        Some(&trait_use.name),
                        &method_name,
                    ) {
                        continue;
                    }
                    matched[advice.index] = true;
                    if !trait_use.proxy_supported {
                        model.diagnostics.push(
                            Diagnostic::error(
                                "E0200",
                                format!(
                                    "advice `{}::{}` matches `{}.{}`, but trait `{}` cannot be proxied ({})",
                                    advice.aspect_struct,
                                    advice.method,
                                    trait_use.name,
                                    method_name,
                                    trait_use.name,
                                    traits
                                        .get(&trait_use.name)
                                        .and_then(|model| model.unsupported.clone())
                                        .unwrap_or_else(|| "external or generic trait".to_string())
                                ),
                            )
                            .at(&method.source),
                        );
                        continue;
                    }
                    if !method.is_spring_result {
                        model.diagnostics.push(
                            Diagnostic::error(
                                "E0201",
                                format!(
                                    "advised method `{}.{}` must return `spring::SpringResult<T>` so advice errors can propagate",
                                    trait_use.name, method_name
                                ),
                            )
                            .at(&method.source),
                        );
                        continue;
                    }
                    if method.spring_result_inner.is_none() {
                        model.diagnostics.push(
                            Diagnostic::error(
                                "E0202",
                                format!(
                                    "advised method `{}.{}` must name a concrete `SpringResult<T>` type",
                                    trait_use.name, method_name
                                ),
                            )
                            .at(&method.source),
                        );
                        continue;
                    }
                    // Sync methods run through the sync advice chain, async
                    // methods through the async one; bridging the two would
                    // need `block_on` on a worker thread, so mismatched pairs
                    // are rejected up front with the exact fix named.
                    if advice.is_async != method.is_async {
                        model.diagnostics.push(
                            Diagnostic::error(
                                "E0034",
                                format!(
                                    "advice `{}::{}` is {} but `{}.{}` is {}; an {} advice is required to wrap an {} method",
                                    advice.aspect_struct,
                                    advice.method,
                                    if advice.is_async { "async" } else { "synchronous" },
                                    trait_use.name,
                                    method_name,
                                    if method.is_async { "async" } else { "synchronous" },
                                    if method.is_async { "async" } else { "synchronous" },
                                    if method.is_async { "async" } else { "synchronous" },
                                ),
                            )
                            .at(&method.source),
                        );
                        continue;
                    }

                    bean.advised_methods
                        .entry(trait_use.name.clone())
                        .or_default()
                        .insert(method_name);
                    if !bean.proxy_advices.contains(&advice.index) {
                        bean.proxy_advices.push(advice.index);
                    }
                }
            }
        }

        plan_imported_aop(
            advice,
            imports,
            &mut matched,
            &mut reported_boundaries,
            &mut model.diagnostics,
        );

        if !matched[advice.index] {
            model.diagnostics.push(
                Diagnostic::warning(
                    "W0200",
                    format!(
                        "pointcut `{}` did not match any local or imported trait method; AOP requires trait-based beans",
                        advice.pointcut
                    ),
                )
                .at(&advice.source),
            );
        }
    }

    for bean in model.beans.iter_mut() {
        bean.proxy_advices.sort_unstable();
        bean.proxy_advices.dedup();
        bean.proxied = !bean.proxy_advices.is_empty();
        bean.effective_type_name = if bean.proxied {
            format!("{}Proxy", bean.struct_name)
        } else {
            bean.struct_name.clone()
        };
        for advice_index in &bean.proxy_advices {
            let aspect_bean = advices[*advice_index].aspect_bean.clone();
            push_unique(&mut bean.dependencies, aspect_bean);
        }
    }

    // Advised imported beans gain the same aspect dependency edges as local
    // proxied beans, so the replacement definition guarantees the aspect
    // beans are created first.
    for package in imports.packages.iter_mut() {
        for bean in package.beans.iter_mut() {
            bean.proxy_advices.sort_unstable();
            bean.proxy_advices.dedup();
            for advice_index in &bean.proxy_advices {
                let aspect_bean = advices[*advice_index].aspect_bean.clone();
                push_unique(&mut bean.dependencies, aspect_bean);
            }
        }
    }

    advices
}

/// Matches app advices against library-exported beans. Matched beans are
/// wrap-proxied on the app side (`XxxAppProxy` chaining app advices outside
/// the library's own proxy); pairing validations mirror the local pass.
fn plan_imported_aop(
    advice: &AdvicePlan,
    imports: &mut crate::imports::ImportedPackages,
    matched: &mut [bool],
    reported_boundaries: &mut HashSet<(usize, String)>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for package in imports.packages.iter_mut() {
        for bean in package.beans.iter_mut() {
            if !bean.public || bean.role == "aspect" {
                continue;
            }
            // Schema 1 libraries carry no method table, so matching falls
            // back to name granularity and reports E0312 instead of silently
            // ignoring the advice.
            if !bean.has_signatures {
                for trait_use in bean.traits.iter().filter(|t| t.proxy_supported) {
                    if schema1_advice_targets_bean(
                        &advice.pointcut,
                        &bean.name,
                        &bean.struct_name,
                        &trait_use.name,
                    ) {
                        matched[advice.index] = true;
                        if reported_boundaries.insert((advice.index, bean.name.clone())) {
                            diagnostics.push(
                                Diagnostic::error(
                                    "E0312",
                                    format!(
                                        "advice `{}::{}` matches imported bean `{}` (`{}`), but library `{}` exports schema 1 metadata without trait signatures; regenerate the library with cargo-spring so its beans can be advised",
                                        advice.aspect_struct,
                                        advice.method,
                                        bean.name,
                                        trait_use.name,
                                        package.crate_alias,
                                    ),
                                )
                                .at(&advice.source),
                            );
                        }
                        break;
                    }
                }
                continue;
            }
            for trait_use in &bean.traits {
                if !trait_use.proxy_supported || trait_use.methods.is_empty() {
                    continue;
                }
                for method in &trait_use.methods {
                    if !pointcut::matches(
                        &advice.pointcut,
                        &bean.name,
                        &bean.struct_name,
                        Some(&trait_use.name),
                        &method.name,
                    ) {
                        continue;
                    }
                    matched[advice.index] = true;
                    let boundary =
                        |code: &str,
                         message: String,
                         reported: &mut HashSet<(usize, String)>,
                         diagnostics: &mut Vec<Diagnostic>| {
                            if reported.insert((advice.index, bean.name.clone())) {
                                diagnostics
                                    .push(Diagnostic::error(code, message).at(&advice.source));
                            }
                        };
                    if !bean.has_signatures {
                        boundary(
                            "E0312",
                            format!(
                                "advice `{}::{}` matches imported bean `{}` (`{}.{}`), but library `{}` exports schema 1 metadata without trait signatures; regenerate the library with cargo-spring so its beans can be advised",
                                advice.aspect_struct,
                                advice.method,
                                bean.name,
                                trait_use.name,
                                method.name,
                                package.crate_alias,
                            ),
                            reported_boundaries,
                            diagnostics,
                        );
                        continue;
                    }
                    if bean
                        .traits
                        .iter()
                        .filter(|candidate| candidate.proxy_supported)
                        .count()
                        > 1
                    {
                        boundary(
                            "E0313",
                            format!(
                                "advice `{}::{}` matches imported bean `{}`, which exports multiple proxyable traits ({}); advising multi-trait library beans is not supported yet",
                                advice.aspect_struct,
                                advice.method,
                                bean.name,
                                bean
                                    .traits
                                    .iter()
                                    .filter(|candidate| candidate.proxy_supported)
                                    .map(|candidate| candidate.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", "),
                            ),
                            reported_boundaries,
                            diagnostics,
                        );
                        continue;
                    }
                    if !method.spring_result {
                        diagnostics.push(
                            Diagnostic::error(
                                "E0201",
                                format!(
                                    "advised method `{}.{}` on imported bean `{}` must return `spring::SpringResult<T>` so advice errors can propagate",
                                    trait_use.name, method.name, bean.name
                                ),
                            )
                            .at(&advice.source),
                        );
                        continue;
                    }
                    if method.result.is_none() {
                        diagnostics.push(
                            Diagnostic::error(
                                "E0202",
                                format!(
                                    "advised method `{}.{}` on imported bean `{}` must name a concrete `SpringResult<T>` type",
                                    trait_use.name, method.name, bean.name
                                ),
                            )
                            .at(&advice.source),
                        );
                        continue;
                    }
                    if advice.is_async != method.is_async {
                        diagnostics.push(
                            Diagnostic::error(
                                "E0034",
                                format!(
                                    "advice `{}::{}` is {} but `{}.{}` is {}; an {} advice is required to wrap an {} method",
                                    advice.aspect_struct,
                                    advice.method,
                                    if advice.is_async { "async" } else { "synchronous" },
                                    trait_use.name,
                                    method.name,
                                    if method.is_async { "async" } else { "synchronous" },
                                    if method.is_async { "async" } else { "synchronous" },
                                    if method.is_async { "async" } else { "synchronous" },
                                ),
                            )
                            .at(&advice.source),
                        );
                        continue;
                    }

                    bean.advised_methods
                        .entry(trait_use.name.clone())
                        .or_default()
                        .insert(method.name.clone());
                    if !bean.proxy_advices.contains(&advice.index) {
                        bean.proxy_advices.push(advice.index);
                    }
                }
            }
        }
    }
}

/// Schema 1 libraries have no method table, so advice targeting is decided
/// at name granularity: the pointcut names the bean, its struct, or the
/// trait — optionally with a method suffix that cannot be verified yet.
fn schema1_advice_targets_bean(
    pointcut: &str,
    bean_name: &str,
    struct_name: &str,
    trait_name: &str,
) -> bool {
    pointcut.split("||").any(|alternative| {
        let pattern = pointcut::normalize(alternative);
        if pattern.is_empty() {
            return false;
        }
        let base = pattern.strip_suffix(".*").unwrap_or(&pattern);
        [bean_name, struct_name, trait_name]
            .iter()
            .any(|name| pointcut::glob_match(base, name) || base.starts_with(&format!("{name}.")))
    })
}

fn validate_advices(advices: &[AdvicePlan], diagnostics: &mut Vec<Diagnostic>) {
    for advice in advices {
        let expected_params = match advice.kind {
            AdviceKind::Before
            | AdviceKind::AfterReturning
            | AdviceKind::After
            | AdviceKind::Around => 1,
            AdviceKind::AfterThrowing => 2,
        };
        if advice.params.len() != expected_params {
            diagnostics.push(
                Diagnostic::error(
                    "E0203",
                    format!(
                        "advice `{}::{}` expects {expected_params} parameter(s), found {}",
                        advice.aspect_struct,
                        advice.method,
                        advice.params.len()
                    ),
                )
                .at(&advice.source),
            );
            continue;
        }

        let first_expected = match (advice.kind, advice.is_async) {
            (AdviceKind::Around, true) => "AsyncProceedingJoinPoint",
            (AdviceKind::Around, false) => "ProceedingJoinPoint",
            (_, _) => "JoinPoint",
        };
        if reference_last_ident(&advice.params[0]).as_deref() != Some(first_expected) {
            diagnostics.push(
                Diagnostic::error(
                    "E0204",
                    format!(
                        "first parameter of advice `{}::{}` must be `&spring::aop::{first_expected}`",
                        advice.aspect_struct, advice.method
                    ),
                )
                .at(&advice.source),
            );
        }
        if advice.kind == AdviceKind::AfterThrowing
            && reference_last_ident(&advice.params[1]).as_deref() != Some("SpringError")
        {
            diagnostics.push(
                Diagnostic::error(
                    "E0205",
                    format!(
                        "second parameter of #[after_throwing] advice `{}::{}` must be `&spring::SpringError`",
                        advice.aspect_struct, advice.method
                    ),
                )
                .at(&advice.source),
            );
        }

        if advice.kind != AdviceKind::Around && !return_is_unit(&advice.output) {
            diagnostics.push(
                Diagnostic::error(
                    "E0206",
                    format!(
                        "advice `{}::{}` must return `()`, not a value",
                        advice.aspect_struct, advice.method
                    ),
                )
                .at(&advice.source),
            );
        }
        if advice.kind == AdviceKind::Around {
            let is_result = match &advice.output {
                ReturnType::Type(_, ty) => type_last_ident(ty)
                    .map(|name| name == "SpringResult" || name == "Result")
                    .unwrap_or(false),
                ReturnType::Default => false,
            };
            if !is_result {
                diagnostics.push(
                    Diagnostic::error(
                        "E0207",
                        format!(
                            "#[around] advice `{}::{}` must return `spring::SpringResult<Box<dyn Any + Send + Sync>>`",
                            advice.aspect_struct, advice.method
                        ),
                    )
                    .at(&advice.source),
                );
            }
        }
    }
}

fn resolve_dependencies(model: &mut Model, imports: &ImportedPackages) -> Vec<WiringDecision> {
    let mut diagnostics = Vec::new();
    let targets = build_targets(model, imports, &mut diagnostics);

    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut by_struct: HashMap<String, Vec<usize>> = HashMap::new();
    let mut trait_impls: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, target) in targets.iter().enumerate() {
        by_name.insert(target.name.clone(), index);
        by_struct
            .entry(target.struct_name.clone())
            .or_default()
            .push(index);
        for trait_use in &target.traits {
            let candidates = trait_impls.entry(trait_use.name.clone()).or_default();
            if !candidates.contains(&index) {
                candidates.push(index);
            }
        }
    }

    let resolver = DependencyResolver {
        targets: &targets,
        by_name: &by_name,
        by_struct: &by_struct,
        trait_impls: &trait_impls,
        imports,
        decisions: RefCell::new(Vec::new()),
    };

    let mut resolutions = Vec::with_capacity(model.beans.len());
    for (index, bean) in model.beans.iter().enumerate() {
        resolutions.push(resolver.resolve_bean(bean, index, &mut diagnostics));
    }
    model.diagnostics.append(&mut diagnostics);

    for (bean, resolution) in model.beans.iter_mut().zip(resolutions) {
        bean.construction = Some(resolution.construction);
        for dependency in resolution.dependencies {
            push_unique(&mut bean.dependencies, dependency);
        }
        for dependency in resolution.lazy_dependencies {
            push_unique(&mut bean.lazy_dependencies, dependency);
        }
        for key in resolution.config_keys {
            push_unique(&mut bean.config_keys, key);
        }
    }

    resolver.decisions.into_inner()
}

struct Target {
    name: String,
    struct_name: String,
    effective_path: TokenStream,
    /// Set when the instance is stored behind a sized
    /// `Arc<Arc<dyn Trait>>` wrapper (`#[bean]` lifecycle trait objects);
    /// injections downcast to the wrapper and unwrap the payload.
    trait_object: Option<syn::Type>,
    proxied: bool,
    primary: bool,
    traits: Vec<TargetTrait>,
    local_index: Option<usize>,
}

struct TargetTrait {
    name: String,
    proxy_supported: bool,
}

fn build_targets(
    model: &Model,
    imports: &ImportedPackages,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<Target> {
    let mut targets = Vec::new();
    let mut origins: HashMap<String, Option<SourceRef>> = HashMap::new();

    for (index, bean) in model.beans.iter().enumerate() {
        origins.insert(bean.name.clone(), Some(bean.source.clone()));
        targets.push(Target {
            name: bean.name.clone(),
            struct_name: bean.struct_name.clone(),
            effective_path: effective_type_path(bean),
            trait_object: bean.trait_object.clone(),
            proxied: bean.proxied,
            primary: bean.primary,
            traits: bean
                .traits
                .iter()
                .map(|trait_use| TargetTrait {
                    name: trait_use.name.clone(),
                    proxy_supported: trait_use.proxy_supported,
                })
                .collect(),
            local_index: Some(index),
        });
    }

    for package in &imports.packages {
        for bean in &package.beans {
            if let Some(previous) = origins.insert(bean.name.clone(), None) {
                let mut diagnostic = Diagnostic::error(
                    "E0311",
                    format!(
                        "bean name `{}` is defined both locally and by imported crate `{}`; rename one",
                        bean.name, package.crate_alias
                    ),
                );
                if let Some(source) = previous {
                    diagnostic = diagnostic.at(&source);
                }
                diagnostics.push(diagnostic);
                continue;
            }
            if !bean.public {
                continue;
            }
            // Advised imported beans are stored as the app-side wrap proxy
            // (`XxxAppProxy`, generated in this crate's module), so the
            // injection target — and the trait-only injection rule — follow
            // the local proxied-bean conventions.
            let advised = bean.advised();
            let effective_path = if advised {
                let app_proxy = format_ident!("{}AppProxy", bean.struct_name);
                quote!(#app_proxy)
            } else {
                let path = &bean.effective_path;
                quote!(#path)
            };
            targets.push(Target {
                name: bean.name.clone(),
                struct_name: bean.struct_name.clone(),
                effective_path,
                trait_object: None,
                proxied: advised,
                primary: bean.primary,
                traits: bean
                    .traits
                    .iter()
                    .map(|trait_use| TargetTrait {
                        name: trait_use.name.clone(),
                        proxy_supported: trait_use.proxy_supported,
                    })
                    .collect(),
                local_index: None,
            });
        }
    }

    targets
}

struct Resolution {
    construction: Construction,
    dependencies: Vec<String>,
    lazy_dependencies: Vec<String>,
    config_keys: Vec<String>,
}

/// Everything about one injection point that diagnostics need to describe.
struct InjectSite<'a> {
    owner: &'a Bean,
    owner_index: usize,
    label: String,
    qualifier: Option<&'a str>,
    order: Option<&'a str>,
    source: &'a SourceRef,
}

/// One recorded injection decision, used by the generated wiring report.
#[derive(Clone, Debug)]
pub struct WiringDecision {
    pub owner: String,
    pub site: String,
    pub requested: String,
    pub candidates: Vec<String>,
    pub selected: Vec<String>,
    pub reason: String,
}

struct DependencyResolver<'a> {
    targets: &'a [Target],
    by_name: &'a HashMap<String, usize>,
    by_struct: &'a HashMap<String, Vec<usize>>,
    trait_impls: &'a HashMap<String, Vec<usize>>,
    imports: &'a ImportedPackages,
    decisions: RefCell<Vec<WiringDecision>>,
}

impl<'a> DependencyResolver<'a> {
    fn resolve_bean(
        &self,
        bean: &Bean,
        bean_index: usize,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Resolution {
        let mut dependencies = bean.dependencies.clone();
        let mut lazy_dependencies = Vec::new();
        let mut config_keys = Vec::new();

        // Synthetic beans (e.g. the route table) carry a fully rendered
        // construction; nothing to resolve.
        if let Some(precomputed) = &bean.construction {
            return Resolution {
                construction: precomputed.clone(),
                dependencies,
                lazy_dependencies,
                config_keys,
            };
        }

        let construction = if let Some(prefix) = &bean.config_properties {
            if bean.constructor.is_some() {
                diagnostics.push(
                    Diagnostic::error(
                        "E0210",
                        format!(
                            "bean `{}` uses #[config_properties] and cannot also have an #[autowired] constructor",
                            bean.name
                        ),
                    )
                    .at(&bean.source),
                );
            }
            if bean
                .fields
                .iter()
                .any(|field| field.inject.is_some() || field.value.is_some())
            {
                diagnostics.push(
                    Diagnostic::warning(
                        "W0210",
                        format!(
                            "field injection on `{}` is ignored because #[config_properties] binds the whole struct",
                            bean.struct_name
                        ),
                    )
                    .at(&bean.source),
                );
            }
            if !prefix.is_empty() {
                config_keys.push(prefix.clone());
            }
            Construction::ConfigProperties {
                prefix: prefix.clone(),
            }
        } else if let Some(constructor) = &bean.constructor {
            if bean
                .fields
                .iter()
                .any(|field| field.inject.is_some() || field.value.is_some())
            {
                diagnostics.push(
                    Diagnostic::warning(
                        "W0211",
                        format!(
                            "field injection annotations on `{}` are ignored because it has an #[autowired] constructor",
                            bean.struct_name
                        ),
                    )
                    .at(&bean.source),
                );
            }

            let mut bound: HashSet<String> = HashSet::new();
            for binding in &constructor.config {
                if !constructor
                    .params
                    .iter()
                    .any(|param| param.ident.as_deref() == Some(binding.param.as_str()))
                {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0405",
                            format!(
                                "`#[autowired]` binds a configuration value to `{}`, but `{}::{}` has no parameter with that name",
                                binding.param, bean.struct_name, constructor.method
                            ),
                        )
                        .at(&binding.source),
                    );
                    continue;
                }
                bound.insert(binding.param.clone());
            }

            let mut args = Vec::new();
            for (param_index, param) in constructor.params.iter().enumerate() {
                let binding = param.ident.as_deref().and_then(|ident| {
                    constructor
                        .config
                        .iter()
                        .find(|binding| binding.param == ident)
                });
                if let Some(binding) = binding {
                    let spec = ValueSpec {
                        key: binding.key.clone(),
                        default: binding.default.clone(),
                    };
                    let expression = self.resolve_value(&spec, &param.ty);
                    push_unique(&mut config_keys, binding.key.clone());
                    args.push(expression);
                    continue;
                }
                let Some(dependency_type) = DependencyType::parse(&param.ty) else {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0211",
                            format!(
                                "parameter {} of `{}::{}` must be `Arc<T>`, `Option<Arc<T>>`, `Vec<Arc<T>>`, `HashMap<String, Arc<T>>`, or bound with `#[autowired(value(param = \"config.key\"))]`",
                                param_index + 1,
                                bean.struct_name,
                                constructor.method
                            ),
                        )
                        .at(&param.source),
                    );
                    args.push(quote!(unreachable!("invalid constructor parameter")));
                    continue;
                };
                let resolved = self.resolve_dependency(
                    &InjectSite {
                        owner: bean,
                        owner_index: bean_index,
                        label: format!("parameter {} of `{}`", param_index + 1, constructor.method),
                        qualifier: None,
                        order: None,
                        source: &param.source,
                    },
                    &dependency_type,
                    diagnostics,
                );
                if resolved.lazy {
                    for target in resolved.targets {
                        push_unique(&mut lazy_dependencies, target);
                    }
                } else {
                    for target in resolved.targets {
                        push_unique(&mut dependencies, target);
                    }
                }
                args.push(resolved.expression);
            }
            if let Some(factory) = &bean.factory_method {
                let parent_type = self
                    .targets
                    .iter()
                    .find(|target| target.name == factory.parent)
                    .map(|target| target.effective_path.clone())
                    .unwrap_or_else(|| quote!(unreachable!("missing #[bean] parent definition")));
                push_unique(&mut dependencies, factory.parent.clone());
                Construction::BeanMethod {
                    parent: factory.parent.clone(),
                    parent_type,
                    method: constructor.method.clone(),
                    returns_result: factory.returns_result,
                    is_async: constructor.is_async,
                    args,
                }
            } else {
                Construction::Constructor {
                    method: constructor.method.clone(),
                    is_async: constructor.is_async,
                    args,
                }
            }
        } else {
            match bean.kind {
                StructKind::Named => {
                    let mut fields = Vec::new();
                    for field in &bean.fields {
                        let expression = if let Some(value) = &field.value {
                            let expression = self.resolve_value(value, &field.ty);
                            push_unique(&mut config_keys, value.key.clone());
                            expression
                        } else if let Some(inject) = &field.inject {
                            match DependencyType::parse(&field.ty) {
                                Some(dependency_type) => {
                                    let resolved = self.resolve_dependency(
                                        &InjectSite {
                                            owner: bean,
                                            owner_index: bean_index,
                                            label: format!("field `{}`", field.ident),
                                            qualifier: inject.bean.as_deref(),
                                            order: inject.beans.as_deref(),
                                            source: &field.source,
                                        },
                                        &dependency_type,
                                        diagnostics,
                                    );
                                    if resolved.lazy {
                                        for target in resolved.targets {
                                            push_unique(&mut lazy_dependencies, target);
                                        }
                                    } else {
                                        for target in resolved.targets {
                                            push_unique(&mut dependencies, target);
                                        }
                                    }
                                    resolved.expression
                                }
                                None => {
                                    diagnostics.push(
                                        Diagnostic::error(
                                            "E0212",
                                            format!(
                                                "injected field `{}` of bean `{}` must be `Arc<T>` or `Option<Arc<T>>`",
                                                field.ident, bean.name
                                            ),
                                        )
                                        .at(&field.source),
                                    );
                                    quote!(unreachable!("invalid injected field"))
                                }
                            }
                        } else {
                            diagnostics.push(
                                Diagnostic::error(
                                    "E0213",
                                    format!(
                                        "field `{}` of bean `{}` must be annotated with #[inject] or #[value], or the bean needs an #[autowired] constructor",
                                        field.ident, bean.name
                                    ),
                                )
                                .at(&field.source),
                            );
                            quote!(unreachable!("unannotated field"))
                        };
                        fields.push((field.ident.clone(), expression));
                    }
                    Construction::StructLiteral { fields }
                }
                StructKind::Unit => Construction::StructLiteral { fields: Vec::new() },
                StructKind::Tuple => {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0214",
                            format!(
                                "tuple struct `{}` needs an #[autowired] constructor; field injection is not possible",
                                bean.struct_name
                            ),
                        )
                        .at(&bean.source),
                    );
                    Construction::StructLiteral { fields: Vec::new() }
                }
            }
        };

        Resolution {
            construction,
            dependencies,
            lazy_dependencies,
            config_keys,
        }
    }

    fn resolve_dependency(
        &self,
        site: &InjectSite<'_>,
        dependency: &DependencyType,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> ResolvedDependency {
        match dependency {
            DependencyType::Single(element) => self.resolve_single(site, element, diagnostics),
            DependencyType::Collection { element, kind } => {
                self.resolve_collection(site, element, *kind, diagnostics)
            }
        }
    }

    fn resolve_single(
        &self,
        site: &InjectSite<'_>,
        dependency: &ElementType,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> ResolvedDependency {
        let owner = site.owner;
        let source = site.source;
        let (target_index, candidates_for_report, reason) = if let Some(qualifier) = site.qualifier
        {
            match self.by_name.get(qualifier).copied() {
                Some(index) => (
                    index,
                    vec![qualifier.to_string()],
                    "explicit bean name".to_string(),
                ),
                None => {
                    let unexported = self.imports.packages.iter().find_map(|package| {
                        package
                            .beans
                            .iter()
                            .find(|bean| bean.name == qualifier && !bean.public)
                            .map(|_| package.crate_alias.clone())
                    });
                    let message = match unexported {
                            Some(crate_alias) => format!(
                                "bean `{}` injects `{qualifier}`, but crate `{crate_alias}` does not export that bean (it is not `pub`)",
                                owner.name
                            ),
                            None => format!(
                                "bean `{}` injects unknown bean `{qualifier}`",
                                owner.name
                            ),
                        };
                    diagnostics.push(Diagnostic::error("E0220", message).at(source));
                    return ResolvedDependency::error();
                }
            }
        } else if let Some(trait_name) = &dependency.trait_name {
            let candidates = self
                .trait_impls
                .get(trait_name)
                .cloned()
                .unwrap_or_default();
            if candidates.is_empty() {
                if dependency.optional {
                    self.record(
                        site,
                        format!("trait `{trait_name}` (optional)"),
                        Vec::new(),
                        Vec::new(),
                        "no candidates, left empty",
                    );
                    return ResolvedDependency {
                        expression: quote!(None),
                        targets: Vec::new(),
                        lazy: false,
                    };
                }
                diagnostics.push(
                        Diagnostic::error(
                            "E0221",
                            format!(
                                "bean `{}` requires a bean implementing trait `{trait_name}`, but none is defined or exported",
                                owner.name
                            ),
                        )
                        .at(source),
                    );
                return ResolvedDependency::error();
            }
            let names = self.candidate_names(&candidates);
            match self.select_candidate(
                &candidates,
                &format!("trait `{trait_name}`"),
                diagnostics,
                source,
            ) {
                Some((index, why)) => (index, names, why.to_string()),
                None => return ResolvedDependency::error(),
            }
        } else if let Some(concrete) = &dependency.concrete {
            let candidates = self.by_struct.get(concrete).cloned().unwrap_or_default();
            if candidates.is_empty() {
                // The built-in root context (registered by spring-core as
                // `appContext` before refresh) is injectable without a
                // scanned bean; runtime `require` resolves it directly.
                if concrete == "AppContext" {
                    self.record(
                        site,
                        "type `AppContext` (builtin)".to_string(),
                        vec!["appContext".to_string()],
                        vec!["appContext".to_string()],
                        "builtin context bean",
                    );
                    return ResolvedDependency {
                        expression: quote!(ctx.require::<::spring::AppContext>("appContext")?),
                        targets: vec!["appContext".to_string()],
                        lazy: false,
                    };
                }
                if dependency.optional {
                    self.record(
                        site,
                        format!("type `{concrete}` (optional)"),
                        Vec::new(),
                        Vec::new(),
                        "no candidates, left empty",
                    );
                    return ResolvedDependency {
                        expression: quote!(None),
                        targets: Vec::new(),
                        lazy: false,
                    };
                }
                diagnostics.push(
                        Diagnostic::error(
                            "E0222",
                            format!(
                                "bean `{}` requires bean of type `{concrete}`, but none is defined or exported",
                                owner.name
                            ),
                        )
                        .at(source),
                    );
                return ResolvedDependency::error();
            }
            let names = self.candidate_names(&candidates);
            match self.select_candidate(
                &candidates,
                &format!("type `{concrete}`"),
                diagnostics,
                source,
            ) {
                Some((index, why)) => (index, names, why.to_string()),
                None => return ResolvedDependency::error(),
            }
        } else {
            diagnostics.push(
                Diagnostic::error(
                    "E0223",
                    format!("cannot determine dependency type for bean `{}`", owner.name),
                )
                .at(source),
            );
            return ResolvedDependency::error();
        };

        let target = &self.targets[target_index];
        if target.local_index == Some(site.owner_index) {
            diagnostics.push(
                Diagnostic::error(
                    "E0224",
                    format!("bean `{}` cannot inject itself", owner.name),
                )
                .at(source),
            );
            return ResolvedDependency::error();
        }

        if site.qualifier.is_some() {
            if let Some(concrete) = &dependency.concrete {
                if &target.struct_name != concrete {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0229",
                            format!(
                                "bean `{}` injects bean `{}` as concrete type `{concrete}`, but it is a `{}`",
                                owner.name, target.name, target.struct_name
                            ),
                        )
                        .at(source),
                    );
                    return ResolvedDependency::error();
                }
            }
        }
        if let Some(trait_name) = &dependency.trait_name {
            let Some(trait_use) = target
                .traits
                .iter()
                .find(|trait_use| &trait_use.name == trait_name)
            else {
                diagnostics.push(
                    Diagnostic::error(
                        "E0225",
                        format!(
                            "bean `{}` injects `{}` as trait `{trait_name}`, but it does not implement that trait",
                            owner.name, target.name
                        ),
                    )
                    .at(source),
                );
                return ResolvedDependency::error();
            };
            if target.proxied && !trait_use.proxy_supported {
                diagnostics.push(
                    Diagnostic::error(
                        "E0226",
                        format!(
                            "bean `{}` is proxied for AOP but its trait `{trait_name}` cannot be proxied",
                            target.name
                        ),
                    )
                    .at(source),
                );
                return ResolvedDependency::error();
            }
        } else if target.proxied {
            diagnostics.push(
                Diagnostic::error(
                    "E0227",
                    format!(
                        "bean `{}` is proxied for AOP and must be injected as `Arc<dyn Trait>`, not as concrete type `{}`",
                        target.name, target.struct_name
                    ),
                )
                .at(source),
            );
            return ResolvedDependency::error();
        }

        let target_name = target.name.clone();
        let target_type = &target.effective_path;
        let arc_type = &dependency.arc_type;
        if dependency.is_lazy {
            if site.owner.scope == crate::ast::Scope::Prototype {
                diagnostics.push(
                    Diagnostic::error(
                        "E0215",
                        format!(
                            "bean `{}` is prototype-scoped; `Lazy<T>` injection is singleton-only because fill steps run once at the end of refresh",
                            owner.name
                        ),
                    )
                    .at(source),
                );
                return ResolvedDependency::error();
            }
            let (require_target, unwrap_payload) = match &target.trait_object {
                Some(trait_object) => (
                    quote!(std::sync::Arc<#trait_object>),
                    quote! { std::sync::Arc::unwrap_or_clone(__spring_dependency) },
                ),
                None => (quote!(#target_type), quote! { __spring_dependency }),
            };
            let expression = quote! {
                {
                    let (__spring_lazy, __spring_pending): (
                        ::spring::Lazy<#arc_type>,
                        ::spring::lazy::PendingSlot<#arc_type>,
                    ) = ::spring::lazy::pending();
                    let __spring_slot = __spring_pending;
                    ctx.defer_fill(Box::new(
                        move |__spring_ctx: &::spring::Container| -> ::spring::SpringResult<()> {
                            let __spring_dependency: std::sync::Arc<#require_target> =
                                __spring_ctx.require(#target_name)?;
                            // The slot stores `Arc<T>` for the pointee `T`.
                            let __spring_dependency: std::sync::Arc<#arc_type> =
                                #unwrap_payload;
                            __spring_slot.fill(__spring_dependency);
                            Ok(())
                        },
                    ));
                    __spring_lazy
                }
            };
            self.record(
                site,
                describe_element(dependency),
                vec![target_name.clone()],
                vec![target_name.clone()],
                "lazy edge, filled after refresh",
            );
            return ResolvedDependency {
                expression,
                targets: vec![target_name],
                lazy: true,
            };
        }
        // Trait-object lifecycle beans are stored as the sized wrapper
        // `Arc<Arc<dyn Trait>>` (`require`/downcasts need `Sized`), so the
        // downcast targets the wrapper and the payload is unwrapped to
        // satisfy the injection's `Arc<dyn T>`.
        let (require_target, unwrap_payload) = match &target.trait_object {
            Some(trait_object) => (
                quote!(std::sync::Arc<#trait_object>),
                quote! { std::sync::Arc::unwrap_or_clone(__spring_dependency) },
            ),
            None => (quote!(#target_type), quote! { __spring_dependency }),
        };
        let expression = if dependency.optional {
            quote! {
                Some({
                    let __spring_dependency: std::sync::Arc<#require_target> =
                        ctx.require(#target_name)?;
                    let __spring_dependency: #arc_type = #unwrap_payload;
                    __spring_dependency
                })
            }
        } else {
            quote! {
                {
                    let __spring_dependency: std::sync::Arc<#require_target> =
                        ctx.require(#target_name)?;
                    let __spring_dependency: #arc_type = #unwrap_payload;
                    __spring_dependency
                }
            }
        };

        self.record(
            site,
            describe_element(dependency),
            candidates_for_report,
            vec![target_name.clone()],
            &reason,
        );

        ResolvedDependency {
            expression,
            targets: vec![target_name],
            lazy: false,
        }
    }

    fn resolve_collection(
        &self,
        site: &InjectSite<'_>,
        element: &ElementType,
        kind: CollectionKind,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> ResolvedDependency {
        let owner = site.owner;
        let source = site.source;
        if let Some(qualifier) = site.qualifier {
            diagnostics.push(
                Diagnostic::error(
                    "E0252",
                    format!(
                        "bean `{}` uses `#[inject(bean = \"{qualifier}\")]` on a collection; use `#[inject(beans = \"...\")]` to order or filter the elements",
                        owner.name
                    ),
                )
                .at(source),
            );
            return ResolvedDependency::error();
        }

        let candidates = match (&element.trait_name, &element.concrete) {
            (Some(trait_name), _) => self
                .trait_impls
                .get(trait_name)
                .cloned()
                .unwrap_or_default(),
            (None, Some(concrete)) => self.by_struct.get(concrete).cloned().unwrap_or_default(),
            _ => Vec::new(),
        };

        let selected = self.order_collection(site, &candidates, diagnostics);
        let mut targets = Vec::new();
        let mut expressions = Vec::new();
        for index in selected {
            let target = &self.targets[index];
            if target.local_index == Some(site.owner_index) {
                diagnostics.push(
                    Diagnostic::error(
                        "E0224",
                        format!("bean `{}` cannot inject itself", owner.name),
                    )
                    .at(source),
                );
                continue;
            }
            if !self.collection_element_is_usable(site, target, element, diagnostics) {
                continue;
            }
            let name = target.name.clone();
            let target_type = target.effective_path.clone();
            let arc_type = &element.arc_type;
            expressions.push(quote! {
                {
                    let __spring_dependency: std::sync::Arc<#target_type> = ctx.require(#name)?;
                    let __spring_dependency: #arc_type = __spring_dependency;
                    __spring_dependency
                }
            });
            targets.push(name);
        }

        self.record(
            site,
            format!("{}<{}>", kind_name(kind), describe_element(element)),
            self.candidate_names(&candidates),
            targets.clone(),
            if site.order.is_some() {
                "explicit order tag"
            } else {
                "bean-name order"
            },
        );

        let expression = match kind {
            CollectionKind::Vec => quote! { vec![#(#expressions),*] },
            CollectionKind::Map => {
                if targets.is_empty() {
                    quote! { std::collections::HashMap::new() }
                } else {
                    let entries: Vec<TokenStream> = targets
                        .iter()
                        .zip(expressions.iter())
                        .map(|(name, expression)| quote! { (#name.to_string(), #expression) })
                        .collect();
                    quote! { std::collections::HashMap::from([#(#entries),*]) }
                }
            }
        };

        ResolvedDependency {
            expression,
            targets,
            lazy: false,
        }
    }

    /// Applies the `auth,*,c?` tag syntax. Without a tag every candidate is
    /// collected in bean-name order.
    ///
    /// `*` expands to every candidate *not explicitly listed anywhere in the
    /// tag*, so names after the wildcard still take precedence over it.
    fn order_collection(
        &self,
        site: &InjectSite<'_>,
        candidates: &[usize],
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Vec<usize> {
        let owner = site.owner;
        let source = site.source;
        let mut sorted = candidates.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        sorted.sort_by(|left, right| self.targets[*left].name.cmp(&self.targets[*right].name));

        let Some(order) = site.order else {
            return sorted;
        };

        let tokens: Vec<&str> = order
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .collect();

        let mut explicit: HashSet<String> = HashSet::new();
        let mut wildcard_seen = false;
        for token in &tokens {
            if *token == "*" {
                if wildcard_seen {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0251",
                            format!(
                                "bean `{}` uses `*` more than once in `#[inject(beans = \"{order}\")]`",
                                owner.name
                            ),
                        )
                        .at(source),
                    );
                }
                wildcard_seen = true;
                continue;
            }
            let name = token.trim_end_matches('?').trim();
            if name.is_empty() {
                diagnostics.push(
                    Diagnostic::error(
                        "E0251",
                        format!(
                            "bean `{}` has an empty entry in `#[inject(beans = \"{order}\")]`",
                            owner.name
                        ),
                    )
                    .at(source),
                );
                continue;
            }
            if !explicit.insert(name.to_string()) {
                diagnostics.push(
                    Diagnostic::error(
                        "E0251",
                        format!(
                            "bean `{}` lists `{name}` twice in `#[inject(beans = \"{order}\")]`",
                            owner.name
                        ),
                    )
                    .at(source),
                );
            }
        }

        let mut result = Vec::new();
        for token in tokens {
            if token == "*" {
                for index in &sorted {
                    if !explicit.contains(&self.targets[*index].name) {
                        result.push(*index);
                    }
                }
                continue;
            }
            let optional = token.ends_with('?');
            let name = token.trim_end_matches('?').trim();
            if name.is_empty() {
                continue;
            }
            match self.by_name.get(name).copied() {
                Some(index) if sorted.contains(&index) => {
                    if !result.contains(&index) {
                        result.push(index);
                    }
                }
                Some(index) => {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0250",
                            format!(
                                "bean `{}` lists `{name}` in `#[inject(beans = \"{order}\")]`, but `{}` does not match the collection element type",
                                owner.name, self.targets[index].struct_name
                            ),
                        )
                        .at(source),
                    );
                }
                None if optional => {}
                None => {
                    diagnostics.push(
                        Diagnostic::error(
                            "E0250",
                            format!(
                                "bean `{}` lists unknown bean `{name}` in `#[inject(beans = \"{order}\")]`; add `?` to allow it to be missing",
                                owner.name
                            ),
                        )
                        .at(source),
                    );
                }
            }
        }

        result
    }

    fn collection_element_is_usable(
        &self,
        site: &InjectSite<'_>,
        target: &Target,
        element: &ElementType,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> bool {
        let owner = site.owner;
        let source = site.source;
        if let Some(trait_name) = &element.trait_name {
            let Some(trait_use) = target
                .traits
                .iter()
                .find(|trait_use| &trait_use.name == trait_name)
            else {
                diagnostics.push(
                    Diagnostic::error(
                        "E0225",
                        format!(
                            "bean `{}` collects `{}` as trait `{trait_name}`, but it does not implement that trait",
                            owner.name, target.name
                        ),
                    )
                    .at(source),
                );
                return false;
            };
            if target.proxied && !trait_use.proxy_supported {
                diagnostics.push(
                    Diagnostic::error(
                        "E0226",
                        format!(
                            "bean `{}` is proxied for AOP but its trait `{trait_name}` cannot be proxied",
                            target.name
                        ),
                    )
                    .at(source),
                );
                return false;
            }
            return true;
        }
        if target.proxied {
            diagnostics.push(
                Diagnostic::error(
                    "E0227",
                    format!(
                        "bean `{}` is proxied for AOP and can only be collected as `Arc<dyn Trait>`, not as concrete type `{}`",
                        target.name, target.struct_name
                    ),
                )
                .at(source),
            );
            return false;
        }
        true
    }

    fn record(
        &self,
        site: &InjectSite<'_>,
        requested: String,
        candidates: Vec<String>,
        selected: Vec<String>,
        reason: &str,
    ) {
        self.decisions.borrow_mut().push(WiringDecision {
            owner: site.owner.name.clone(),
            site: site.label.clone(),
            requested,
            candidates,
            selected,
            reason: reason.to_string(),
        });
    }

    fn candidate_names(&self, indices: &[usize]) -> Vec<String> {
        let mut names: Vec<String> = indices
            .iter()
            .map(|index| self.targets[*index].name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    fn select_candidate(
        &self,
        candidates: &[usize],
        description: &str,
        diagnostics: &mut Vec<Diagnostic>,
        source: &SourceRef,
    ) -> Option<(usize, &'static str)> {
        let mut candidates = candidates.to_vec();
        candidates.sort_unstable();
        candidates.dedup();
        if candidates.len() == 1 {
            return Some((candidates[0], "only candidate"));
        }
        let primaries: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|index| self.targets[*index].primary)
            .collect();
        if primaries.len() == 1 {
            return Some((primaries[0], "primary candidate"));
        }
        diagnostics.push(
            Diagnostic::error(
                "E0228",
                format!(
                    "multiple beans match {description} ({}); mark one #[primary] or use #[inject(bean = \"...\")]",
                    candidates
                        .iter()
                        .map(|index| self.targets[*index].name.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
            .at(source),
        );
        None
    }

    fn resolve_value(&self, value: &ValueSpec, ty: &Type) -> TokenStream {
        let key = &value.key;
        let optional_inner = option_inner(ty);
        match (&value.default, optional_inner) {
            (Some(default), Some(inner)) => match default_json(default) {
                Some(json) => quote! {
                    Some(ctx.config().get_or_json::<#inner>(#key, #json)?)
                },
                None => quote! {
                    Some(ctx.config().get_or::<#inner>(#key, #default)?)
                },
            },
            (Some(default), None) => match default_json(default) {
                Some(json) => quote! {
                    ctx.config().get_or_json::<#ty>(#key, #json)?
                },
                None => quote! {
                    ctx.config().get_or::<#ty>(#key, #default)?
                },
            },
            (None, Some(inner)) => quote! {
                ctx.config().get_optional::<#inner>(#key)?
            },
            (None, None) => quote! {
                ctx.config().get::<#ty>(#key)?
            },
        }
    }
}

fn describe_element(element: &ElementType) -> String {
    let base = match (&element.trait_name, &element.concrete) {
        (Some(trait_name), _) => format!("trait `{trait_name}`"),
        (None, Some(concrete)) => format!("type `{concrete}`"),
        _ => "unknown".to_string(),
    };
    let mut description = if element.optional {
        format!("{base} (optional)")
    } else {
        base
    };
    if element.is_lazy {
        description.push_str(" (lazy)");
    }
    description
}

fn kind_name(kind: CollectionKind) -> &'static str {
    match kind {
        CollectionKind::Vec => "Vec",
        CollectionKind::Map => "HashMap<String, ..>",
    }
}

struct ResolvedDependency {
    expression: TokenStream,
    targets: Vec<String>,
    /// Lazy edges fill after refresh; they are recorded separately from the
    /// creation-order dependencies.
    lazy: bool,
}

impl ResolvedDependency {
    fn error() -> Self {
        Self {
            lazy: false,
            expression: quote!(unreachable!("dependency resolution failed")),
            targets: Vec::new(),
        }
    }
}

/// One injectable element: `Arc<T>` or `Arc<dyn Trait>`, optionally behind
/// a `spring::Lazy<T>` slot.
#[derive(Clone, Debug)]
struct ElementType {
    arc_type: Type,
    trait_name: Option<String>,
    concrete: Option<String>,
    optional: bool,
    is_lazy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollectionKind {
    Vec,
    Map,
}

#[derive(Clone, Debug)]
enum DependencyType {
    Single(ElementType),
    Collection {
        element: ElementType,
        kind: CollectionKind,
    },
}

impl DependencyType {
    fn parse(ty: &Type) -> Option<Self> {
        // `Lazy<T>` with `T` the pointee (`Lazy<dyn Repo>`, `Lazy<Peer>`):
        // the slot resolves after every bean exists, so the edge never joins
        // the creation graph and may close a cycle.
        if let Some(inner) = lazy_inner(ty) {
            if arc_inner(&inner).is_some() {
                // `Arc` would double-wrap: `Lazy<T>::get()` already hands
                // out `&Arc<T>`.
                return None;
            }
            let (trait_name, concrete) = classify_inner(&inner)?;
            return Some(Self::Single(ElementType {
                arc_type: inner,
                trait_name,
                concrete,
                optional: false,
                is_lazy: true,
            }));
        }
        if let Some(inner) = option_inner(ty) {
            let arc_type = inner.clone();
            let base = arc_inner(&arc_type)?;
            let (trait_name, concrete) = classify_inner(base)?;
            return Some(Self::Single(ElementType {
                arc_type,
                trait_name,
                concrete,
                optional: true,
                is_lazy: false,
            }));
        }
        if let Some(element) = vec_inner(ty).and_then(|inner| ElementType::parse_arc(&inner)) {
            return Some(Self::Collection {
                element,
                kind: CollectionKind::Vec,
            });
        }
        if let Some(element) = map_value_inner(ty).and_then(|inner| ElementType::parse_arc(&inner))
        {
            return Some(Self::Collection {
                element,
                kind: CollectionKind::Map,
            });
        }
        let base = arc_inner(ty)?;
        let (trait_name, concrete) = classify_inner(base)?;
        Some(Self::Single(ElementType {
            arc_type: ty.clone(),
            trait_name,
            concrete,
            optional: false,
            is_lazy: false,
        }))
    }
}

impl ElementType {
    fn parse_arc(ty: &Type) -> Option<Self> {
        let base = arc_inner(ty)?;
        let (trait_name, concrete) = classify_inner(base)?;
        Some(Self {
            arc_type: ty.clone(),
            trait_name,
            concrete,
            optional: false,
            is_lazy: false,
        })
    }
}

fn generic_args(ty: &Type, name: &str) -> Option<Vec<Type>> {
    let Type::Path(path) = ty else {
        return None;
    };
    if path.qself.is_some() {
        return None;
    }
    let segment = path.path.segments.last()?;
    if segment.ident != name {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    Some(
        arguments
            .args
            .iter()
            .filter_map(|argument| match argument {
                GenericArgument::Type(ty) => Some(ty.clone()),
                _ => None,
            })
            .collect(),
    )
}

fn vec_inner(ty: &Type) -> Option<Type> {
    let args = generic_args(ty, "Vec")?;
    match args.as_slice() {
        [inner] => Some(inner.clone()),
        _ => None,
    }
}

/// Returns the value type of `HashMap<String, V>`.
fn map_value_inner(ty: &Type) -> Option<Type> {
    let args = generic_args(ty, "HashMap")?;
    match args.as_slice() {
        [key, value] if type_last_ident(key).as_deref() == Some("String") => Some(value.clone()),
        _ => None,
    }
}

fn classify_inner(ty: &Type) -> Option<(Option<String>, Option<String>)> {
    match ty {
        Type::TraitObject(object) => {
            let mut traits = Vec::new();
            for bound in &object.bounds {
                if let TypeParamBound::Trait(trait_bound) = bound {
                    let name = trait_bound
                        .path
                        .segments
                        .last()
                        .map(|segment| segment.ident.to_string())?;
                    if name != "Send" && name != "Sync" && name != "Unpin" {
                        traits.push(name);
                    }
                }
            }
            match traits.as_slice() {
                [trait_name] => Some((Some(trait_name.clone()), None)),
                _ => None,
            }
        }
        Type::Path(path) if path.qself.is_none() => {
            let name = path.path.segments.last()?.ident.to_string();
            Some((None, Some(name)))
        }
        _ => None,
    }
}

/// Returns the `T` of a `Lazy<T>` injection type.
fn lazy_inner(ty: &Type) -> Option<Type> {
    let args = generic_args(ty, "Lazy")?;
    match args.as_slice() {
        [inner] => Some(inner.clone()),
        _ => None,
    }
}

fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    if path.qself.is_some() {
        return None;
    }
    let segment = path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    let mut types = arguments.args.iter().filter_map(|argument| match argument {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    });
    let inner = types.next()?;
    if types.next().is_some() {
        return None;
    }
    Some(inner)
}

fn arc_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    if path.qself.is_some() {
        return None;
    }
    let segment = path.path.segments.last()?;
    if segment.ident != "Arc" {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    let mut types = arguments.args.iter().filter_map(|argument| match argument {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    });
    let inner = types.next()?;
    if types.next().is_some() {
        return None;
    }
    Some(inner)
}

fn default_json(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Lit(literal) => match &literal.lit {
            Lit::Str(value) => serde_json::to_string(&value.value()).ok(),
            Lit::Bool(value) => Some(value.value.to_string()),
            Lit::Int(value) => Some(value.base10_digits().to_string()),
            Lit::Float(value) => Some(value.base10_digits().to_string()),
            _ => None,
        },
        Expr::Unary(unary) => {
            if matches!(unary.op, syn::UnOp::Neg(_)) {
                default_json(&unary.expr).map(|value| format!("-{value}"))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn reference_last_ident(ty: &Type) -> Option<String> {
    match ty {
        Type::Reference(reference) => type_last_ident(&reference.elem),
        _ => None,
    }
}

fn type_last_ident(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(path) if path.qself.is_none() => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

fn return_is_unit(output: &ReturnType) -> bool {
    match output {
        ReturnType::Default => true,
        ReturnType::Type(_, ty) => {
            matches!(&**ty, Type::Tuple(tuple) if tuple.elems.is_empty())
        }
    }
}

fn effective_type_path(bean: &Bean) -> TokenStream {
    if let Some(trait_object) = &bean.trait_object {
        // `#[bean]` methods returning lifecycle trait objects are injected
        // (and downcast) through the `dyn Trait` type itself.
        quote!(#trait_object)
    } else if bean.proxied {
        let ident = format_ident!("{}", bean.effective_type_name);
        quote!(#ident)
    } else {
        let path = &bean.type_path;
        quote!(#path)
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

fn detect_cycles(model: &mut Model) {
    let by_name: HashMap<String, usize> = model
        .beans
        .iter()
        .enumerate()
        .map(|(index, bean)| (bean.name.clone(), index))
        .collect();
    let adjacency: Vec<Vec<usize>> = model
        .beans
        .iter()
        .map(|bean| {
            bean.dependencies
                .iter()
                .filter_map(|dependency| by_name.get(dependency).copied())
                .collect()
        })
        .collect();

    let mut state = vec![0u8; model.beans.len()];
    let mut stack = Vec::new();
    let mut reported = HashSet::new();
    let mut cycles: Vec<(String, SourceRef)> = Vec::new();

    for node in 0..model.beans.len() {
        if state[node] == 0 {
            find_cycles(
                node,
                &adjacency,
                &mut state,
                &mut stack,
                &mut reported,
                &mut cycles,
                &model.beans,
            );
        }
    }

    for (message, source) in cycles {
        model.diagnostics.push(
            Diagnostic::error("E0230", format!("circular bean dependency: {message}")).at(&source),
        );
    }
}

fn find_cycles(
    node: usize,
    adjacency: &[Vec<usize>],
    state: &mut [u8],
    stack: &mut Vec<usize>,
    reported: &mut HashSet<String>,
    cycles: &mut Vec<(String, SourceRef)>,
    beans: &[Bean],
) {
    state[node] = 1;
    stack.push(node);
    for &next in &adjacency[node] {
        if state[next] == 0 {
            find_cycles(next, adjacency, state, stack, reported, cycles, beans);
        } else if state[next] == 1 {
            if let Some(position) = stack.iter().position(|&index| index == next) {
                let mut path: Vec<String> = stack[position..]
                    .iter()
                    .map(|&index| beans[index].name.clone())
                    .collect();
                path.push(beans[next].name.clone());
                let message = path.join(" -> ");
                if reported.insert(message.clone()) {
                    cycles.push((message, beans[stack[position]].source.clone()));
                }
            }
        }
    }
    stack.pop();
    state[node] = 2;
}

fn validate_accessor_names(model: &mut Model, imports: &crate::imports::ImportedPackages) {
    let mut seen: HashMap<String, String> = HashMap::new();
    for bean in &model.beans {
        let accessor = format!("get_{}", crate::ast::snake_case(&bean.name));
        if let Some(previous) = seen.insert(accessor.clone(), bean.name.clone()) {
            model.diagnostics.push(
                Diagnostic::error(
                    "E0240",
                    format!(
                        "bean names `{previous}` and `{}` produce the same generated accessor `{accessor}`; rename one",
                        bean.name
                    ),
                )
                .at(&bean.source),
            );
        }
    }

    // Advised imported beans get an app-side accessor too (the library's
    // typed accessor no longer matches the stored wrap proxy), so their
    // names join the collision check.
    for package in &imports.packages {
        for bean in package.beans.iter().filter(|bean| bean.advised()) {
            let accessor = format!("get_{}", crate::ast::snake_case(&bean.name));
            if let Some(previous) = seen.insert(accessor.clone(), bean.name.clone()) {
                model.diagnostics.push(
                    Diagnostic::error(
                        "E0240",
                        format!(
                            "bean names `{previous}` and `{}` produce the same generated accessor `{accessor}`; rename one",
                            bean.name
                        ),
                    )
                    .at(&model.beans.first().map(|bean| bean.source.clone()).unwrap_or_default()),
                );
            }
        }
    }

    // Keep proxy names unique and warn if a user type already uses the name.
    let mut proxy_names: HashMap<String, String> = HashMap::new();
    for bean in &model.beans {
        if bean.proxied {
            let proxy = format!("{}Proxy", bean.struct_name);
            if let Some(previous) = proxy_names.insert(proxy.clone(), bean.name.clone()) {
                model.diagnostics.push(
                    Diagnostic::error(
                        "E0241",
                        format!(
                            "beans `{previous}` and `{}` both need proxy type `{proxy}`; rename one struct",
                            bean.name
                        ),
                    )
                    .at(&bean.source),
                );
            }
        }
    }

    // App-side wrap proxies for imported beans share the same namespace as
    // local proxies (`XxxProxy` vs `XxxAppProxy` can still collide when two
    // libraries export structs with the same name).
    for package in &imports.packages {
        for bean in package.beans.iter().filter(|bean| bean.advised()) {
            let proxy = format!("{}AppProxy", bean.struct_name);
            if let Some(previous) = proxy_names.insert(proxy.clone(), bean.name.clone()) {
                model.diagnostics.push(
                    Diagnostic::error(
                        "E0241",
                        format!(
                            "beans `{previous}` and `{}` both need proxy type `{proxy}`; rename one struct",
                            bean.name
                        ),
                    )
                    .at(&model.beans.first().map(|bean| bean.source.clone()).unwrap_or_default()),
                );
            }
        }
    }
}
