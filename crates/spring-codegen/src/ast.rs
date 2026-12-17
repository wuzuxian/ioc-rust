use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use proc_macro2::{Span, TokenStream};
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Attribute, Fields, GenericArgument, Ident, Item, ItemEnum, ItemImpl, ItemStruct, ItemTrait,
    LitBool, LitInt, LitStr, Meta, PathArguments, ReturnType, Token, TraitItem, Type,
    TypeParamBound, UseTree, Visibility,
};

use crate::diagnostic::{Diagnostic, SourceRef};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Component,
    Service,
    Repository,
    Controller,
    Configuration,
    Aspect,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Service => "service",
            Self::Repository => "repository",
            Self::Controller => "controller",
            Self::Configuration => "configuration",
            Self::Aspect => "aspect",
        }
    }

    pub fn variant(&self) -> Ident {
        Ident::new(
            match self {
                Self::Component => "Component",
                Self::Service => "Service",
                Self::Repository => "Repository",
                Self::Controller => "Controller",
                Self::Configuration => "Configuration",
                Self::Aspect => "Aspect",
            },
            Span::call_site(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Singleton,
    Prototype,
}

impl Scope {
    pub fn variant(&self) -> Ident {
        Ident::new(
            match self {
                Self::Singleton => "Singleton",
                Self::Prototype => "Prototype",
            },
            Span::call_site(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdviceKind {
    Before,
    AfterReturning,
    AfterThrowing,
    After,
    Around,
}

impl AdviceKind {
    pub fn attr_name(&self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::AfterReturning => "after_returning",
            Self::AfterThrowing => "after_throwing",
            Self::After => "after",
            Self::Around => "around",
        }
    }

    pub fn as_str(&self) -> &'static str {
        self.attr_name()
    }

    pub fn variant(&self) -> Ident {
        Ident::new(
            match self {
                Self::Before => "Before",
                Self::AfterReturning => "AfterReturning",
                Self::AfterThrowing => "AfterThrowing",
                Self::After => "After",
                Self::Around => "Around",
            },
            Span::call_site(),
        )
    }

    pub fn from_attr(name: &str) -> Option<Self> {
        match name {
            "before" => Some(Self::Before),
            "after_returning" => Some(Self::AfterReturning),
            "after_throwing" => Some(Self::AfterThrowing),
            "after" => Some(Self::After),
            "around" => Some(Self::Around),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct InjectSpec {
    pub bean: Option<String>,
    /// Ordering/filtering expression for collection injection, e.g. `auth,*,c?`.
    pub beans: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ValueSpec {
    pub key: String,
    pub default: Option<syn::Expr>,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub ident: Ident,
    pub ty: Type,
    pub inject: Option<InjectSpec>,
    pub value: Option<ValueSpec>,
    pub source: SourceRef,
}

/// A registration condition declared with `#[conditional(...)]`.
#[derive(Clone, Debug)]
pub enum ConditionSpec {
    Property { key: String, value: Option<String> },
    Bean { target: String },
    MissingBean { target: String },
    SingleBean { target: String },
    Profile { profiles: Vec<String> },
    All(Vec<ConditionSpec>),
    Any(Vec<ConditionSpec>),
    Not(Box<ConditionSpec>),
}

impl ConditionSpec {
    pub fn describe(&self) -> String {
        match self {
            Self::Property { key, value: None } => format!("property {key}"),
            Self::Property {
                key,
                value: Some(value),
            } => format!("property {key} = {value}"),
            Self::Bean { target } => format!("bean {target}"),
            Self::MissingBean { target } => format!("missing bean {target}"),
            Self::SingleBean { target } => format!("single bean {target}"),
            Self::Profile { profiles } => format!("profile in [{}]", profiles.join(", ")),
            Self::All(conditions) => format!("all({})", describe_all(conditions)),
            Self::Any(conditions) => format!("any({})", describe_all(conditions)),
            Self::Not(inner) => format!("not({})", inner.describe()),
        }
    }
}

fn describe_all(conditions: &[ConditionSpec]) -> String {
    conditions
        .iter()
        .map(ConditionSpec::describe)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A `#[bean]` factory method: the parent bean produces the child instance.
#[derive(Clone, Debug)]
pub struct FactoryMethod {
    pub parent: String,
    pub returns_result: bool,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub ident: Option<String>,
    pub ty: Type,
    pub source: SourceRef,
}

/// A configuration value bound to a named `#[autowired]` parameter.
#[derive(Clone, Debug)]
pub struct ConfigBinding {
    pub param: String,
    pub key: String,
    pub default: Option<syn::Expr>,
    pub source: SourceRef,
}

#[derive(Clone, Debug)]
pub struct Constructor {
    pub method: Ident,
    pub params: Vec<Param>,
    pub config: Vec<ConfigBinding>,
    /// `#[autowired]` constructors and `#[bean]` methods may be `async`; the
    /// generated factory bridges them with `async_rt::block_on`.
    pub is_async: bool,
}

#[derive(Clone, Debug)]
pub struct PostConstruct {
    pub method: Ident,
    pub returns_value: bool,
    pub is_async: bool,
}

#[derive(Clone, Debug)]
pub struct PreDestroy {
    pub method: Ident,
    pub returns_value: bool,
    pub is_async: bool,
}

#[derive(Clone, Debug)]
pub struct AdviceMethod {
    pub kind: AdviceKind,
    pub method: String,
    pub pointcut: String,
    pub order: i32,
    /// `async fn` advice; runs on the async advice chain around async target
    /// methods.
    pub is_async: bool,
    pub params: Vec<Type>,
    pub output: ReturnType,
    pub source: SourceRef,
}

/// A route annotation on a controller method, e.g. `#[get("/users/{id}")]`.
#[derive(Clone, Debug)]
pub struct RouteSpec {
    /// HTTP verb in canonical uppercase form, e.g. `GET`.
    pub method: String,
    /// Path template starting with `/`; parameters use `{name}` segments.
    pub path: String,
    /// Middleware bean names in declaration order (outermost first).
    pub middleware: Vec<String>,
    /// `#[ws]` only: accepted subprotocols, first match wins.
    pub subprotocols: Vec<String>,
    /// `#[ws]` only: adapter send-buffer bound.
    pub max_write_buffer_size: Option<usize>,
    /// The controller method invoked for this route.
    pub handler: Ident,
    /// Async handlers are registered through `RouteDef::*_async` and awaited
    /// natively on the adapter's event loop.
    pub is_async: bool,
    pub source: SourceRef,
}

/// Which framework lifecycle trait a bean implements, if any.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LifecycleKind {
    #[default]
    None,
    /// Implements the blocking `Runner` trait.
    Runner,
    /// Implements the async `AsyncRunner` trait; generated code wraps the
    /// bean into `AsyncRunnerAdapter` so the runner machinery is reused.
    AsyncRunner,
    /// Implements the blocking `Server` trait (or is tagged `#[bean(server)]`).
    Server,
    /// Implements the async `AsyncServer` trait; generated code wraps the
    /// bean into `AsyncServerAdapter` so the server machinery is reused.
    AsyncServer,
}

impl LifecycleKind {
    /// Lifecycle trait name as spelled in user code, for diagnostics.
    pub fn trait_name(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Runner => "Runner",
            Self::AsyncRunner => "AsyncRunner",
            Self::Server => "Server",
            Self::AsyncServer => "AsyncServer",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TraitUse {
    pub name: String,
    pub proxy_supported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructKind {
    Named,
    Unit,
    Tuple,
}

#[derive(Clone, Debug)]
pub struct Bean {
    pub name: String,
    pub struct_name: String,
    pub public: bool,
    pub kind: StructKind,
    pub type_path: syn::Path,
    /// `Some` when a `#[bean]` method returns a whitelisted lifecycle trait
    /// object (`Arc<dyn Server>` and friends): the canonical `dyn Trait` type
    /// the generated caster/accessors downcast to. The instance is stored in
    /// its `Arc<dyn ...>` shape, so no re-wrapping is needed.
    pub trait_object: Option<syn::Type>,
    pub role: Role,
    pub scope: Scope,
    pub lazy: bool,
    pub primary: bool,
    pub source: SourceRef,
    pub fields: Vec<Field>,
    pub constructor: Option<Constructor>,
    pub post_construct: Option<PostConstruct>,
    pub pre_destroy: Option<PreDestroy>,
    pub factory_method: Option<FactoryMethod>,
    pub condition: Option<ConditionSpec>,
    pub lifecycle: LifecycleKind,
    pub config_properties: Option<String>,
    pub traits: Vec<TraitUse>,
    pub advice_methods: Vec<AdviceMethod>,
    pub aspect_order: i32,
    pub routes: Vec<RouteSpec>,
    pub construction: Option<Construction>,
    pub dependencies: Vec<String>,
    /// Targets resolved through `spring::Lazy<T>` slots: filled after every
    /// bean exists, so they never join the creation graph and are exempt
    /// from the `E0230` cycle check when they are the only edges of a cycle.
    pub lazy_dependencies: Vec<String>,
    pub config_keys: Vec<String>,
    pub effective_type_name: String,
    pub proxied: bool,
    pub advised_methods: BTreeMap<String, BTreeSet<String>>,
    pub proxy_advices: Vec<usize>,
}

#[derive(Clone, Debug)]
pub enum Construction {
    StructLiteral {
        fields: Vec<(Ident, TokenStream)>,
    },
    Constructor {
        method: Ident,
        is_async: bool,
        args: Vec<TokenStream>,
    },
    ConfigProperties {
        prefix: String,
    },
    /// `#[bean]` factory method invoked on the parent bean.
    BeanMethod {
        parent: String,
        parent_type: TokenStream,
        method: Ident,
        returns_result: bool,
        is_async: bool,
        args: Vec<TokenStream>,
    },
    /// Synthetic bean aggregating annotated routes into a
    /// `spring_web::RouteTable`. The registrations are fully rendered by the
    /// resolver because they need each controller's effective (proxied) type.
    RouteTable {
        registrations: Vec<TokenStream>,
    },
}

#[derive(Clone, Debug)]
pub struct TraitMethod {
    pub sig: syn::Signature,
    pub arg_names: Vec<Ident>,
    pub source: SourceRef,
    pub spring_result_inner: Option<Type>,
    pub is_spring_result: bool,
    /// `async fn` in a `#[async_trait]` trait; such methods run through the
    /// async advice chain and the generated proxy impl carries
    /// `#[::spring::async_trait]`.
    pub is_async: bool,
}

#[derive(Clone, Debug)]
pub struct TraitModel {
    pub path: syn::Path,
    pub public: bool,
    pub methods: Vec<TraitMethod>,
    pub unsupported: Option<String>,
}

pub struct Model {
    pub beans: Vec<Bean>,
    pub traits: BTreeMap<String, TraitModel>,
    pub diagnostics: Vec<Diagnostic>,
    pub type_paths: BTreeMap<String, String>,
    /// Names brought into scope by `use` imports across the scanned files,
    /// mapped to their absolute paths. Used to qualify generated signatures
    /// so they do not depend on the generated module's imports.
    pub use_imports: BTreeMap<String, String>,
    /// Names imported from two different paths (first import wins); resolved
    /// turns these into a `W0202` warning so the ambiguity is not silent.
    pub use_import_conflicts: BTreeMap<String, String>,
}

pub fn scan(project_root: &Path, src_dir: &Path, output: &Path) -> Model {
    let mut scanner = Scanner::new(project_root, output);
    scanner.run(src_dir);
    scanner.finish()
}

struct Scanner {
    project_root: PathBuf,
    output: PathBuf,
    type_paths: BTreeMap<String, String>,
    use_imports: BTreeMap<String, String>,
    use_import_conflicts: BTreeMap<String, String>,
    ambiguous_type_names: HashSet<String>,
    beans: Vec<Bean>,
    traits: BTreeMap<String, TraitModel>,
    raw_impls: Vec<RawImpl>,
    diagnostics: Vec<Diagnostic>,
    seen_bean_names: HashSet<String>,
    seen_struct_names: HashMap<String, SourceRef>,
    seen_trait_names: HashMap<String, SourceRef>,
    current_file: String,
}

struct RawImpl {
    self_type: String,
    trait_path: Option<syn::Path>,
    generic: bool,
    methods: Vec<RawMethod>,
    source: SourceRef,
}

struct RawMethod {
    sig: syn::Signature,
    attrs: Vec<Attribute>,
    vis: Visibility,
    source: SourceRef,
}

struct FileContext {
    display_path: String,
    module: Vec<String>,
}

impl Scanner {
    fn new(project_root: &Path, output: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            output: output.to_path_buf(),
            type_paths: BTreeMap::new(),
            use_imports: BTreeMap::new(),
            use_import_conflicts: BTreeMap::new(),
            ambiguous_type_names: HashSet::new(),
            beans: Vec::new(),
            traits: BTreeMap::new(),
            raw_impls: Vec::new(),
            diagnostics: Vec::new(),
            seen_bean_names: HashSet::new(),
            seen_struct_names: HashMap::new(),
            seen_trait_names: HashMap::new(),
            current_file: String::new(),
        }
    }

    fn run(&mut self, src_dir: &Path) {
        let root_file = if src_dir.join("main.rs").exists() {
            src_dir.join("main.rs")
        } else if src_dir.join("lib.rs").exists() {
            src_dir.join("lib.rs")
        } else {
            self.diagnostics.push(Diagnostic::error(
                "E0001",
                format!(
                    "no crate root found in {} (expected main.rs or lib.rs)",
                    src_dir.display()
                ),
            ));
            return;
        };

        let output_dir = self.output.parent().map(Path::to_path_buf);
        let mut files = Vec::new();
        for entry in walkdir::WalkDir::new(src_dir)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                let name = entry.file_name().to_string_lossy();
                name != "target" && name != ".git"
            })
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            if path == self.output.as_path() {
                continue;
            }
            if let Some(output_dir) = &output_dir {
                if path.starts_with(output_dir) {
                    continue;
                }
            }
            if let Ok(relative) = path.strip_prefix(src_dir) {
                let first = relative
                    .components()
                    .next()
                    .map(|component| component.as_os_str().to_string_lossy().to_string());
                if matches!(
                    first.as_deref(),
                    Some("bin" | "examples" | "tests" | "benches")
                ) {
                    continue;
                }
            }
            if (path.ends_with("main.rs") || path.ends_with("lib.rs")) && path != root_file {
                // The other crate root belongs to a different target; scanning it
                // would duplicate module paths.
                continue;
            }
            files.push(path.to_path_buf());
        }
        files.sort();

        for path in files {
            let Some(module) = file_module_path(src_dir, &path) else {
                self.diagnostics.push(Diagnostic::error(
                    "E0002",
                    format!("cannot derive a module path for {}", path.display()),
                ));
                continue;
            };
            let display_path = path
                .strip_prefix(&self.project_root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let source = match fs::read_to_string(&path) {
                Ok(source) => source,
                Err(error) => {
                    self.diagnostics.push(Diagnostic::error(
                        "E0003",
                        format!("cannot read {}: {error}", display_path),
                    ));
                    continue;
                }
            };
            let file = match syn::parse_file(&source) {
                Ok(file) => file,
                Err(error) => {
                    let source_ref = SourceRef::new(&display_path, error.span());
                    self.diagnostics.push(
                        Diagnostic::error("E0004", format!("cannot parse file: {error}"))
                            .at(&source_ref),
                    );
                    continue;
                }
            };
            self.current_file = display_path.clone();
            let context = FileContext {
                display_path,
                module,
            };
            self.collect_use_imports(&file.items);
            self.collect_type_paths(&file.items, &context);
            self.walk_items(&file.items, &context);
        }
    }

    /// Flattens a file's `use` declarations into `name -> absolute path`
    /// entries so generated signatures can be emitted without depending on
    /// the generated module's imports. Globs and `self`/`super` roots are
    /// skipped; the first import of a name wins and a second import from a
    /// different path is recorded as a conflict (reported as `W0202`).
    fn collect_use_imports(&mut self, items: &[Item]) {
        for item in items {
            if let Item::Use(item) = item {
                let mut prefix = String::new();
                self.collect_use_tree(&item.tree, &mut prefix);
            }
        }
    }

    fn record_use_import(&mut self, name: String, full: String) {
        match self.use_imports.get(&name) {
            None => {
                self.use_imports.insert(name, full);
            }
            Some(existing) if *existing != full => {
                self.use_import_conflicts.entry(name).or_insert(full);
            }
            Some(_) => {}
        }
    }

    fn collect_use_tree(&mut self, tree: &UseTree, prefix: &mut String) {
        match tree {
            UseTree::Path(path) => {
                let segment = path.ident.to_string();
                if matches!(segment.as_str(), "self" | "super") {
                    return;
                }
                let position = prefix.len();
                if !prefix.is_empty() {
                    prefix.push_str("::");
                }
                prefix.push_str(&segment);
                self.collect_use_tree(&path.tree, prefix);
                prefix.truncate(position);
            }
            UseTree::Name(name) => {
                let name = name.ident.to_string();
                let full = if prefix.is_empty() {
                    format!("::{name}")
                } else {
                    format!("::{prefix}::{name}")
                };
                self.record_use_import(name, full);
            }
            UseTree::Rename(rename) => {
                let name = rename.rename.to_string();
                let full = if prefix.is_empty() {
                    format!("::{}", rename.ident)
                } else {
                    format!("::{prefix}::{}", rename.ident)
                };
                self.record_use_import(name, full);
            }
            UseTree::Glob(_) => {}
            UseTree::Group(group) => {
                for item in &group.items {
                    self.collect_use_tree(item, prefix);
                }
            }
        }
    }

    fn collect_type_paths(&mut self, items: &[Item], context: &FileContext) {
        for item in items {
            match item {
                Item::Struct(item) => {
                    let path = module_type_path(&context.module, &item.ident);
                    self.record_type(&item.ident, &path);
                }
                Item::Enum(item) => {
                    let path = module_type_path(&context.module, &item.ident);
                    self.record_type(&item.ident, &path);
                }
                Item::Trait(item) => {
                    let path = module_type_path(&context.module, &item.ident);
                    self.record_type(&item.ident, &path);
                }
                Item::Type(item) => {
                    let path = module_type_path(&context.module, &item.ident);
                    self.record_type(&item.ident, &path);
                }
                Item::Union(item) => {
                    let path = module_type_path(&context.module, &item.ident);
                    self.record_type(&item.ident, &path);
                }
                Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        let mut module = context.module.clone();
                        module.push(item.ident.to_string());
                        let nested = FileContext {
                            display_path: context.display_path.clone(),
                            module,
                        };
                        self.collect_type_paths(items, &nested);
                    }
                }
                _ => {}
            }
        }
    }

    fn record_type(&mut self, ident: &Ident, path: &str) {
        let name = ident.to_string();
        if self.type_paths.contains_key(&name)
            && self.type_paths.get(&name) != Some(&path.to_string())
        {
            self.ambiguous_type_names.insert(name.clone());
            self.type_paths.remove(&name);
        } else if !self.ambiguous_type_names.contains(&name) {
            self.type_paths.insert(name, path.to_string());
        }
    }

    fn walk_items(&mut self, items: &[Item], context: &FileContext) {
        for item in items {
            match item {
                Item::Struct(item) => self.scan_struct(item, context),
                Item::Trait(item) => self.scan_trait(item, context),
                Item::Impl(item) => self.scan_impl(item, context),
                Item::Enum(item) => self.scan_enum(item, context),
                Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        let mut module = context.module.clone();
                        module.push(item.ident.to_string());
                        let nested = FileContext {
                            display_path: context.display_path.clone(),
                            module,
                        };
                        self.walk_items(items, &nested);
                    }
                }
                Item::Fn(item) if has_any_stereotype(&item.attrs).is_some() => {
                    let source = SourceRef::new(&context.display_path, item.sig.ident.span());
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0005",
                            "bean annotations are only supported on structs; use #[bean] on an inherent method of a #[configuration] struct instead",
                        )
                        .at(&source),
                    );
                }
                Item::Fn(item) if find_attr(&item.attrs, "bean").is_some() => {
                    let source = SourceRef::new(&context.display_path, item.sig.ident.span());
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0005",
                            "#[bean] is only supported on an inherent method of a #[configuration] struct",
                        )
                        .at(&source),
                    );
                }
                _ => {}
            }
        }
    }

    fn scan_enum(&mut self, item: &ItemEnum, context: &FileContext) {
        if let Some((name, _)) = has_any_stereotype(&item.attrs) {
            let source = SourceRef::new(&context.display_path, item.ident.span());
            self.diagnostics.push(
                Diagnostic::error(
                    "E0006",
                    format!(
                        "`#[{name}]` is only supported on structs; `{}` is an enum",
                        item.ident
                    ),
                )
                .at(&source),
            );
        }
    }

    fn scan_struct(&mut self, item: &ItemStruct, context: &FileContext) {
        let Some((stereotype_name, role)) = has_any_stereotype(&item.attrs) else {
            return;
        };
        let source = SourceRef::new(&context.display_path, item.ident.span());
        let struct_name = item.ident.to_string();
        let public = matches!(item.vis, Visibility::Public(_));
        let type_path_string = module_type_path(&context.module, &item.ident);

        if !item.generics.params.is_empty() {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0007",
                    format!("generic bean structs are not supported yet (`{struct_name}`)"),
                )
                .at(&source),
            );
            return;
        }
        if !is_accessible(&item.vis) {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0008",
                    format!(
                        "bean struct `{struct_name}` must be `pub` or `pub(crate)` so generated code can construct it"
                    ),
                )
                .at(&source),
            );
        }
        if let Some(previous) = self
            .seen_struct_names
            .insert(struct_name.clone(), source.clone())
        {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0009",
                    format!(
                        "duplicate bean struct name `{struct_name}`; first defined at {}",
                        previous.location()
                    ),
                )
                .at(&source),
            );
            return;
        }

        let mut args = StereoArgs::default();
        if let Some(attr) = find_attr(&item.attrs, stereotype_name) {
            match parse_stereo_args(attr) {
                Ok(parsed) => args = parsed,
                Err(error) => self.push_syn_error("E0010", error),
            }
        }
        if let Some(attr) = find_attr(&item.attrs, "scope") {
            match parse_scope_attr(attr) {
                Ok(scope) => args.scope = Some(scope),
                Err(error) => self.push_syn_error("E0011", error),
            }
        }
        if find_attr(&item.attrs, "lazy").is_some() {
            args.lazy = true;
        }
        if find_attr(&item.attrs, "primary").is_some() {
            args.primary = true;
        }
        if let Some(attr) = find_attr(&item.attrs, "order") {
            match parse_order_attr(attr) {
                Ok(order) => args.order = Some(order),
                Err(error) => self.push_syn_error("E0012", error),
            }
            if role != Role::Aspect {
                self.diagnostics.push(
                    Diagnostic::warning(
                        "W0001",
                        "`#[order]` only affects aspect ordering; it is ignored on regular beans",
                    )
                    .at(&source),
                );
            }
        }

        let config_properties = find_attr(&item.attrs, "config_properties").map(|attr| {
            match parse_config_properties(attr) {
                Ok(prefix) => Some(prefix),
                Err(error) => {
                    self.push_syn_error("E0013", error);
                    None
                }
            }
        });
        let config_properties = config_properties.flatten();

        let kind = match item.fields {
            Fields::Named(_) => StructKind::Named,
            Fields::Unit => StructKind::Unit,
            Fields::Unnamed(_) => StructKind::Tuple,
        };
        let mut fields = Vec::new();
        if let Fields::Named(named) = &item.fields {
            for field in &named.named {
                let field_ident = field
                    .ident
                    .as_ref()
                    .expect("named fields always have identifiers");
                let field_source = SourceRef::new(&context.display_path, field_ident.span());
                let mut inject = None;
                let mut value = None;
                if let Some(attr) = find_attr(&field.attrs, "inject") {
                    match parse_inject_attr(attr) {
                        Ok(spec) => inject = Some(spec),
                        Err(error) => self.push_syn_error("E0014", error),
                    }
                }
                if let Some(attr) = find_attr(&field.attrs, "value") {
                    match parse_value_attr(attr) {
                        Ok(spec) => value = Some(spec),
                        Err(error) => self.push_syn_error("E0015", error),
                    }
                }
                if inject.is_some() && value.is_some() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0016",
                            format!(
                                "field `{}` cannot be both #[inject] and #[value]",
                                field_ident
                            ),
                        )
                        .at(&field_source),
                    );
                }
                if (inject.is_some() || value.is_some()) && !is_accessible(&field.vis) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0017",
                            format!(
                                "injected field `{}` must be `pub` or `pub(crate)` so generated code can initialize it",
                                field_ident
                            ),
                        )
                        .at(&field_source),
                    );
                }
                fields.push(Field {
                    ident: field_ident.clone(),
                    ty: field.ty.clone(),
                    inject,
                    value,
                    source: field_source,
                });
            }
        }

        let derives_deserialize = has_derive(&item.attrs, "Deserialize");
        if config_properties.is_some() && !derives_deserialize {
            self.diagnostics.push(
                Diagnostic::warning(
                    "W0002",
                    format!(
                        "`{struct_name}` uses #[config_properties] but does not derive serde::Deserialize; generated code will fail to compile"
                    ),
                )
                .at(&source),
            );
        }

        let bean_name = args
            .name
            .clone()
            .unwrap_or_else(|| decapitalize(&struct_name));
        if bean_name.trim().is_empty() {
            self.diagnostics
                .push(Diagnostic::error("E0018", "bean name must not be empty").at(&source));
            return;
        }
        if !is_valid_ident(&bean_name) {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0018",
                    format!(
                        "bean name `{bean_name}` is not a valid Rust identifier; choose a different name"
                    ),
                )
                .at(&source),
            );
            return;
        }
        if !self.seen_bean_names.insert(bean_name.clone()) {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0019",
                    format!(
                        "duplicate bean name `{bean_name}`; use `#[{stereotype_name}(name = \"...\")]` to disambiguate"
                    ),
                )
                .at(&source),
            );
            return;
        }

        let mut path: syn::Path =
            syn::parse_str(&type_path_string).unwrap_or_else(|_| syn::parse_quote!(crate::Unknown));
        if let Some(segment) = path.segments.last_mut() {
            segment.arguments = PathArguments::None;
        }

        let struct_condition = match parse_conditions(&item.attrs) {
            Ok(specs) => fold_conditions(specs),
            Err(error) => {
                self.push_syn_error("E0420", error);
                None
            }
        };

        self.beans.push(Bean {
            name: bean_name,
            struct_name,
            public,
            kind,
            type_path: path,
            trait_object: None,
            role,
            scope: args.scope.unwrap_or(Scope::Singleton),
            lazy: args.lazy,
            primary: args.primary,
            source,
            fields,
            constructor: None,
            post_construct: None,
            pre_destroy: None,
            factory_method: None,
            condition: struct_condition,
            lifecycle: LifecycleKind::None,
            config_properties,
            traits: Vec::new(),
            advice_methods: Vec::new(),
            aspect_order: args.order.unwrap_or(0),
            routes: Vec::new(),
            construction: None,
            dependencies: Vec::new(),
            lazy_dependencies: Vec::new(),
            config_keys: Vec::new(),
            effective_type_name: String::new(),
            proxied: false,
            advised_methods: BTreeMap::new(),
            proxy_advices: Vec::new(),
        });
    }

    fn scan_trait(&mut self, item: &ItemTrait, context: &FileContext) {
        let name = item.ident.to_string();
        let source = SourceRef::new(&context.display_path, item.ident.span());
        if let Some(previous) = self.seen_trait_names.insert(name.clone(), source.clone()) {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0020",
                    format!(
                        "duplicate local trait name `{name}`; first defined at {}",
                        previous.location()
                    ),
                )
                .at(&source),
            );
            return;
        }

        let path_string = module_type_path(&context.module, &item.ident);
        let path: syn::Path =
            syn::parse_str(&path_string).unwrap_or_else(|_| syn::parse_quote!(crate::Unknown));
        let mut unsupported = None;
        if !is_accessible(&item.vis) {
            unsupported = Some("trait must be `pub` or `pub(crate)`".to_string());
        }
        if !item.generics.params.is_empty() {
            unsupported = Some("generic traits cannot be proxied".to_string());
        }
        if item.unsafety.is_some() {
            unsupported = Some("unsafe traits cannot be proxied".to_string());
        }
        if item.auto_token.is_some() {
            unsupported = Some("auto traits cannot be proxied".to_string());
        }
        for supertrait in &item.supertraits {
            match supertrait {
                TypeParamBound::Trait(trait_bound) => {
                    let last = trait_bound
                        .path
                        .segments
                        .last()
                        .map(|segment| segment.ident.to_string())
                        .unwrap_or_default();
                    if !matches!(last.as_str(), "Send" | "Sync" | "Unpin") {
                        unsupported = Some(format!(
                            "supertrait `{last}` is not supported by the AOP proxy generator (only Send/Sync auto traits)"
                        ));
                    }
                }
                TypeParamBound::Lifetime(lifetime) => {
                    if lifetime.ident != "static" {
                        unsupported = Some("lifetime supertraits are not supported".to_string());
                    }
                }
                _ => {
                    unsupported = Some("unsupported supertrait".to_string());
                }
            }
        }

        let mut methods = Vec::new();
        for trait_item in &item.items {
            match trait_item {
                TraitItem::Fn(method) => {
                    let method_source =
                        SourceRef::new(&context.display_path, method.sig.ident.span());
                    // Async trait methods are proxyable only in `#[async_trait]`
                    // traits: the macro desugars them into dyn-safe boxed
                    // futures. A native `async fn` trait method (RPITIT) is not
                    // dyn-compatible, so `Arc<dyn Trait>` injections could not
                    // compile even if the proxy were generated.
                    let is_async = method.sig.asyncness.is_some();
                    if is_async {
                        match async_trait_kind(&item.attrs) {
                            AsyncTraitKind::Plain => {}
                            AsyncTraitKind::NotSend => {
                                unsupported.get_or_insert_with(|| {
                                    "async_trait(?Send) traits are not supported by the AOP proxy generator (generated futures must be Send)".to_string()
                                });
                            }
                            AsyncTraitKind::Missing => {
                                unsupported.get_or_insert_with(|| {
                                    format!(
                                        "trait method `{}` is async but the trait is not marked `#[async_trait]`, so it cannot be made into an object",
                                        method.sig.ident
                                    )
                                });
                            }
                        }
                    }
                    if let Some(reason) = unsupported_trait_method(&method.sig) {
                        unsupported.get_or_insert(reason);
                    }
                    let arg_names = match method_arg_names(&method.sig) {
                        Ok(names) => names,
                        Err(reason) => {
                            unsupported.get_or_insert(reason);
                            Vec::new()
                        }
                    };
                    let (is_spring_result, spring_result_inner) =
                        spring_result_inner(&method.sig.output);
                    methods.push(TraitMethod {
                        sig: method.sig.clone(),
                        arg_names,
                        source: method_source,
                        spring_result_inner,
                        is_spring_result,
                        is_async,
                    });
                }
                TraitItem::Const(item) => {
                    unsupported.get_or_insert_with(|| {
                        format!("associated const `{}` is not supported", item.ident)
                    });
                }
                TraitItem::Type(item) => {
                    unsupported.get_or_insert_with(|| {
                        format!("associated type `{}` is not supported", item.ident)
                    });
                }
                _ => {
                    unsupported.get_or_insert_with(|| "unsupported trait item".to_string());
                }
            }
        }

        self.traits.insert(
            name,
            TraitModel {
                path,
                public: matches!(item.vis, Visibility::Public(_)),
                methods,
                unsupported,
            },
        );
    }

    fn scan_impl(&mut self, item: &ItemImpl, context: &FileContext) {
        let self_type = type_last_ident(&item.self_ty);
        let Some(self_type) = self_type else {
            return;
        };
        let source = SourceRef::new(&context.display_path, item.impl_token.span);
        let generic = !item.generics.params.is_empty()
            || !item
                .generics
                .where_clause
                .as_ref()
                .map(|clause| clause.predicates.is_empty())
                .unwrap_or(true);
        let trait_path = item.trait_.as_ref().map(|(_, path, _)| path.clone());
        let mut methods = Vec::new();
        for impl_item in &item.items {
            if let syn::ImplItem::Fn(method) = impl_item {
                methods.push(RawMethod {
                    sig: method.sig.clone(),
                    attrs: method.attrs.clone(),
                    vis: method.vis.clone(),
                    source: SourceRef::new(&context.display_path, method.sig.ident.span()),
                });
            }
        }
        self.raw_impls.push(RawImpl {
            self_type,
            trait_path,
            generic,
            methods,
            source,
        });
    }

    fn finish(mut self) -> Model {
        self.attach_impls();
        self.validate_unique_beans();
        Model {
            beans: self.beans,
            traits: self.traits,
            diagnostics: self.diagnostics,
            type_paths: self.type_paths,
            use_imports: self.use_imports,
            use_import_conflicts: self.use_import_conflicts,
        }
    }

    fn attach_impls(&mut self) {
        let raw_impls = std::mem::take(&mut self.raw_impls);
        let trait_models = self.traits.clone();

        for raw in &raw_impls {
            let Some(bean_index) = self
                .beans
                .iter()
                .position(|bean| bean.struct_name == raw.self_type)
            else {
                continue;
            };

            match &raw.trait_path {
                Some(trait_path) => {
                    let trait_name = trait_path
                        .segments
                        .last()
                        .map(|segment| segment.ident.to_string())
                        .unwrap_or_default();
                    if trait_name.is_empty() {
                        continue;
                    }
                    if let Some(kind) = framework_lifecycle_trait(trait_path, &trait_name) {
                        let bean = &mut self.beans[bean_index];
                        bean.lifecycle = kind;
                        continue;
                    }
                    let bean = &mut self.beans[bean_index];
                    if bean
                        .traits
                        .iter()
                        .any(|existing| existing.name == trait_name)
                    {
                        self.diagnostics.push(
                            Diagnostic::warning(
                                "W0003",
                                format!(
                                    "bean `{}` implements trait `{trait_name}` more than once; using the first implementation",
                                    bean.name
                                ),
                            )
                            .at(&raw.source),
                        );
                        continue;
                    }
                    let proxy_supported = match trait_models.get(&trait_name) {
                        Some(model) => !raw.generic && model.unsupported.is_none(),
                        None => false,
                    };
                    if let Some(reason) = trait_models
                        .get(&trait_name)
                        .and_then(|model| model.unsupported.clone())
                    {
                        if bean.role != Role::Aspect {
                            self.diagnostics.push(
                                Diagnostic::warning(
                                    "W0004",
                                    format!(
                                        "trait `{trait_name}` cannot be used for AOP proxies ({reason}); bean `{}` will not be proxied through it",
                                        bean.name
                                    ),
                                )
                                .at(&raw.source),
                            );
                        }
                    }
                    bean.traits.push(TraitUse {
                        name: trait_name,
                        proxy_supported,
                    });
                }
                None => {
                    if raw.generic {
                        continue;
                    }
                    self.attach_lifecycle_methods(bean_index, raw);
                }
            }
        }
    }

    fn attach_lifecycle_methods(&mut self, bean_index: usize, raw: &RawImpl) {
        let bean_name = self.beans[bean_index].name.clone();
        for method in &raw.methods {
            if find_attr(&method.attrs, "autowired").is_some() {
                if self.beans[bean_index].constructor.is_some() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0021",
                            format!(
                                "bean `{bean_name}` has more than one #[autowired] constructor"
                            ),
                        )
                        .at(&method.source),
                    );
                    continue;
                }
                if !is_accessible(&method.vis) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0022",
                            format!(
                                "the #[autowired] constructor for bean `{bean_name}` must be `pub` or `pub(crate)`"
                            ),
                        )
                        .at(&method.source),
                    );
                }
                if method.sig.receiver().is_some() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0023",
                            "#[autowired] must be placed on an associated constructor without `self`",
                        )
                        .at(&method.source),
                    );
                }
                if !method.sig.generics.params.is_empty() {
                    self.diagnostics.push(
                        Diagnostic::error("E0024", "#[autowired] constructors cannot be generic")
                            .at(&method.source),
                    );
                }
                let mut params = Vec::new();
                for input in &method.sig.inputs {
                    match input {
                        syn::FnArg::Typed(pat_type) => params.push(Param {
                            ident: param_ident(&pat_type.pat),
                            ty: (*pat_type.ty).clone(),
                            source: SourceRef::new(&method.source.file, pat_type.ty.span()),
                        }),
                        syn::FnArg::Receiver(_) => {}
                    }
                }
                let config = match find_attr(&method.attrs, "autowired") {
                    Some(attr) => match parse_autowired_attr(attr) {
                        Ok(bindings) => bindings,
                        Err(error) => {
                            self.push_syn_error("E0405", error);
                            Vec::new()
                        }
                    },
                    None => Vec::new(),
                };
                self.beans[bean_index].constructor = Some(Constructor {
                    method: method.sig.ident.clone(),
                    params,
                    config,
                    is_async: method.sig.asyncness.is_some(),
                });
            }

            if find_attr(&method.attrs, "post_construct").is_some() {
                if self.beans[bean_index].post_construct.is_some() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0025",
                            format!(
                                "bean `{bean_name}` has more than one #[post_construct] method"
                            ),
                        )
                        .at(&method.source),
                    );
                    continue;
                }
                if !is_accessible(&method.vis) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0026",
                            format!(
                                "the #[post_construct] method for bean `{bean_name}` must be `pub` or `pub(crate)`"
                            ),
                        )
                        .at(&method.source),
                    );
                }
                let has_extra_args = method
                    .sig
                    .inputs
                    .iter()
                    .any(|input| matches!(input, syn::FnArg::Typed(_)));
                if method.sig.receiver().is_none() || has_extra_args {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0027",
                            "#[post_construct] methods must take `&self` or `&mut self` and no other arguments",
                        )
                        .at(&method.source),
                    );
                }
                let returns_value = !matches!(method.sig.output, ReturnType::Default)
                    && !is_unit_type(&method.sig.output);
                self.beans[bean_index].post_construct = Some(PostConstruct {
                    method: method.sig.ident.clone(),
                    returns_value,
                    is_async: method.sig.asyncness.is_some(),
                });
            }

            if find_attr(&method.attrs, "pre_destroy").is_some() {
                if self.beans[bean_index].pre_destroy.is_some() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0401",
                            format!("bean `{bean_name}` has more than one #[pre_destroy] method"),
                        )
                        .at(&method.source),
                    );
                    continue;
                }
                if !is_accessible(&method.vis) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0401",
                            format!(
                                "the #[pre_destroy] method for bean `{bean_name}` must be `pub` or `pub(crate)`"
                            ),
                        )
                        .at(&method.source),
                    );
                }
                let has_extra_args = method
                    .sig
                    .inputs
                    .iter()
                    .any(|input| matches!(input, syn::FnArg::Typed(_)));
                if method.sig.receiver().is_none() || has_extra_args {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0401",
                            "#[pre_destroy] methods must take `&self` and no other arguments",
                        )
                        .at(&method.source),
                    );
                } else if method
                    .sig
                    .receiver()
                    .map(|receiver| receiver.mutability.is_some())
                    .unwrap_or(false)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0401",
                            "#[pre_destroy] methods must take `&self`, not `&mut self`: shutdown runs on the shared instance published to the container",
                        )
                        .at(&method.source),
                    );
                }
                let returns_value = !matches!(method.sig.output, ReturnType::Default)
                    && !is_unit_type(&method.sig.output);
                self.beans[bean_index].pre_destroy = Some(PreDestroy {
                    method: method.sig.ident.clone(),
                    returns_value,
                    is_async: method.sig.asyncness.is_some(),
                });
            }

            if find_attr(&method.attrs, "pointcut").is_some() {
                self.diagnostics.push(
                    Diagnostic::warning(
                        "W0006",
                        "#[pointcut] on a method is ignored; put the pointcut string directly on the advice attribute",
                    )
                    .at(&method.source),
                );
            }

            self.attach_route_method(bean_index, method);

            if let Some(attr) = find_attr(&method.attrs, "bean") {
                self.attach_bean_method(bean_index, method, attr);
            }
        }

        if self.beans[bean_index].role == Role::Aspect {
            self.attach_advice_methods(bean_index, raw);
        }
    }

    /// Turns a `#[bean]` factory method into a synthetic bean owned by its
    /// configuration class.
    fn attach_bean_method(&mut self, bean_index: usize, raw: &RawMethod, attr: &Attribute) {
        let parent_name = self.beans[bean_index].name.clone();
        let parent_struct = self.beans[bean_index].struct_name.clone();
        let public = self.beans[bean_index].public;

        if self.beans[bean_index].role != Role::Configuration {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0413",
                    format!(
                        "#[bean] methods must live on a #[configuration] struct; add `#[configuration]` to `{parent_struct}`"
                    ),
                )
                .at(&raw.source),
            );
            return;
        }
        let method_name = raw.sig.ident.to_string();
        if raw.sig.receiver().is_none() {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0410",
                    format!(
                        "#[bean] method `{parent_struct}::{method_name}` must take `&self` so the configuration bean can provide it"
                    ),
                )
                .at(&raw.source),
            );
            return;
        }
        if raw
            .sig
            .receiver()
            .map(|receiver| receiver.mutability.is_some())
            .unwrap_or(false)
        {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0410",
                    format!(
                        "#[bean] method `{parent_struct}::{method_name}` must take `&self`, not `&mut self`"
                    ),
                )
                .at(&raw.source),
            );
            return;
        }
        if !raw.sig.generics.params.is_empty() {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0410",
                    format!("#[bean] method `{parent_struct}::{method_name}` cannot be generic"),
                )
                .at(&raw.source),
            );
            return;
        }
        if !is_accessible(&raw.vis) {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0410",
                    format!(
                        "#[bean] method `{parent_struct}::{method_name}` must be `pub` or `pub(crate)` so generated code can call it"
                    ),
                )
                .at(&raw.source),
            );
        }

        let Some((returns_result, target)) = bean_method_output(&raw.sig.output) else {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0411",
                    format!(
                        "#[bean] method `{parent_struct}::{method_name}` must return `Arc<T>` or `SpringResult<Arc<T>>`"
                    ),
                )
                .at(&raw.source),
            );
            return;
        };
        // Lifecycle trait objects (`Arc<dyn Server>` and friends) are the
        // allowed exception to the concrete-type contract: the instance is
        // stored in its `Arc<dyn ...>` shape and driven through the regular
        // lifecycle machinery. Any other trait object stays rejected.
        let lifecycle_return = lifecycle_trait_object_return(&target);
        let (mut type_path, trait_object, trait_use) = match path_only(&target) {
            Some(path) => (path, None, None),
            None => match &lifecycle_return {
                Some(spec) => {
                    let path = syn::parse_str::<syn::Path>(spec.framework_path)
                        .expect("lifecycle trait path is static");
                    let trait_use = TraitUse {
                        name: spec.trait_name.to_string(),
                        // Lifecycle traits are never AOP targets.
                        proxy_supported: false,
                    };
                    (path, Some(spec.trait_object_type()), Some(trait_use))
                }
                None => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0411",
                            format!(
                                "#[bean] method `{parent_struct}::{method_name}` must return `Arc<T>` where `T` is a concrete type, or one of the lifecycle trait objects `Arc<dyn Server>` / `Arc<dyn AsyncServer>` / `Arc<dyn Runner>` / `Arc<dyn AsyncRunner>`"
                            ),
                        )
                        .at(&raw.source),
                    );
                    return;
                }
            },
        };
        let struct_name = match type_last_ident(&target) {
            Some(name) => name,
            None => match &lifecycle_return {
                Some(spec) => spec.trait_name.to_string(),
                None => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0411",
                            format!(
                                "#[bean] method `{parent_struct}::{method_name}` returns an unnamed type"
                            ),
                        )
                        .at(&raw.source),
                    );
                    return;
                }
            },
        };

        if type_path.segments.len() == 1 {
            match self.type_paths.get(&struct_name) {
                Some(recorded) => {
                    if let Ok(resolved) = syn::parse_str::<syn::Path>(recorded) {
                        type_path = resolved;
                    }
                }
                None => {
                    self.diagnostics.push(
                        Diagnostic::warning(
                            "W0201",
                            format!(
                                "#[bean] method `{parent_struct}::{method_name}` returns `{struct_name}`, which is not defined in this crate; write the fully-qualified path (for example `some::module::{struct_name}`) so the generated module can name it"
                            ),
                        )
                        .at(&raw.source),
                    );
                }
            }
        }

        let args = match parse_stereo_args(attr) {
            Ok(args) => args,
            Err(error) => {
                self.push_syn_error("E0412", error);
                StereoArgs::default()
            }
        };
        let bean_name = args
            .name
            .clone()
            .unwrap_or_else(|| camel_case(&method_name));

        let mut params = Vec::new();
        for input in &raw.sig.inputs {
            if let syn::FnArg::Typed(pat_type) = input {
                params.push(Param {
                    ident: param_ident(&pat_type.pat),
                    ty: (*pat_type.ty).clone(),
                    source: SourceRef::new(&raw.source.file, pat_type.ty.span()),
                });
            }
        }

        let bean_condition = match parse_conditions(&raw.attrs) {
            Ok(specs) => fold_conditions(specs),
            Err(error) => {
                self.push_syn_error("E0420", error);
                None
            }
        };

        self.beans.push(Bean {
            name: bean_name,
            struct_name,
            public,
            kind: StructKind::Named,
            type_path,
            trait_object,
            role: Role::Component,
            scope: args.scope.unwrap_or(Scope::Singleton),
            lazy: args.lazy,
            primary: args.primary,
            source: raw.source.clone(),
            fields: Vec::new(),
            constructor: Some(Constructor {
                method: raw.sig.ident.clone(),
                params,
                config: Vec::new(),
                is_async: raw.sig.asyncness.is_some(),
            }),
            post_construct: None,
            pre_destroy: None,
            factory_method: Some(FactoryMethod {
                parent: parent_name,
                returns_result,
            }),
            condition: bean_condition,
            lifecycle: lifecycle_return.map(|spec| spec.kind).unwrap_or_else(|| {
                if args.server {
                    LifecycleKind::Server
                } else {
                    LifecycleKind::None
                }
            }),
            config_properties: None,
            traits: trait_use.into_iter().collect(),
            advice_methods: Vec::new(),
            aspect_order: 0,
            routes: Vec::new(),
            construction: None,
            dependencies: Vec::new(),
            lazy_dependencies: Vec::new(),
            config_keys: Vec::new(),
            effective_type_name: String::new(),
            proxied: false,
            advised_methods: BTreeMap::new(),
            proxy_advices: Vec::new(),
        });
    }

    /// Collects a route annotation (`#[get(...)]`, `#[post(...)]`, …) from an
    /// inherent controller method into `Bean.routes`.
    fn attach_route_method(&mut self, bean_index: usize, raw: &RawMethod) {
        let mut matched: Option<(String, &'static str, &Attribute)> = None;
        for attr in &raw.attrs {
            let name = attr_last_name(attr);
            if let Some((_, verb)) = ROUTE_ATTRS.iter().find(|(attr_name, _)| *attr_name == name) {
                if let Some((previous_name, _, _)) = matched {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "E0435",
                            format!(
                                "method `{}` carries two route annotations (`{previous_name}` and `{name}`); a handler serves exactly one verb + path",
                                raw.sig.ident
                            ),
                        )
                        .at(&raw.source),
                    );
                    return;
                }
                matched = Some((name, verb, attr));
            }
        }
        let Some((attr_name, verb, attr)) = matched else {
            return;
        };

        let bean_name = self.beans[bean_index].name.clone();
        if self.beans[bean_index].role != Role::Controller {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0430",
                    format!(
                        "route annotation `#{attr_name}` is only valid on methods of a `#[controller]` bean; `{bean_name}` is a `{}`",
                        self.beans[bean_index].role.variant()
                    ),
                )
                .at(&raw.source),
            );
            return;
        }

        let spec = match parse_route_attr(attr) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.push_syn_error("E0431", error);
                return;
            }
        };
        let (path, args) = spec;
        let is_ws = verb == "WS";
        let middleware = args.middleware;
        if !is_ws && (!args.subprotocols.is_empty() || args.max_write_buffer_size.is_some()) {
            // The WS knobs mean nothing to an HTTP route; failing loudly
            // beats silently ignoring them.
            self.diagnostics.push(
                Diagnostic::error(
                    "E0431",
                    format!(
                        "route annotation `#{attr_name}` on `{}` takes WS-only arguments \
                         (`subprotocols`, `max_write_buffer_size`) that only `#[ws]` understands",
                        raw.sig.ident
                    ),
                )
                .at(&raw.source),
            );
            return;
        }
        if let Err(message) = validate_route_path(&path) {
            self.diagnostics
                .push(Diagnostic::error("E0431", message).at(&raw.source));
            return;
        }
        if !is_accessible(&raw.vis) {
            self.diagnostics.push(
                Diagnostic::error(
                    "E0433",
                    format!(
                        "route handler `{}` of bean `{bean_name}` must be `pub` or `pub(crate)` so generated code can call it",
                        raw.sig.ident
                    ),
                )
                .at(&raw.source),
            );
            return;
        }
        if is_ws {
            // WS handlers own a whole session, not one request/response
            // exchange: always async, and the session + upgrade-request pair
            // replaces the single `Request` argument.
            if raw.sig.asyncness.is_none() {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E0433",
                        format!(
                            "`#[ws(\"{path}\")]` handler `{}` of bean `{bean_name}` must be an `async fn`; a WS handler owns a session, not one request/response exchange",
                            raw.sig.ident
                        ),
                    )
                    .at(&raw.source),
                );
                return;
            }
            if let Err(code) = validate_ws_route_signature(&raw.sig) {
                self.diagnostics.push(
                    Diagnostic::error(
                        code,
                        format!(
                            "`#[ws(\"{path}\")]` handler `{}` of bean `{bean_name}` must take `&self`, `Box<dyn WsSession>` and `Request` (the upgrade-request snapshot) and return `SpringResult<()>` without generics",
                            raw.sig.ident
                        ),
                    )
                    .at(&raw.source),
                );
                return;
            }
        } else if let Err(code) = validate_route_signature(&raw.sig) {
            self.diagnostics.push(
                Diagnostic::error(
                    code,
                    format!(
                        "`#{attr_name}(\"{path}\")` handler `{}` of bean `{bean_name}` must take `&self` plus one `Request` argument and return `SpringResult<Response>` without generics",
                        raw.sig.ident
                    ),
                )
                .at(&raw.source),
            );
            return;
        }

        self.beans[bean_index].routes.push(RouteSpec {
            method: verb.to_string(),
            path,
            middleware,
            subprotocols: args.subprotocols,
            max_write_buffer_size: args.max_write_buffer_size,
            handler: raw.sig.ident.clone(),
            is_async: raw.sig.asyncness.is_some(),
            source: raw.source.clone(),
        });
    }

    fn attach_advice_methods(&mut self, bean_index: usize, raw: &RawImpl) {
        let aspect_name = self.beans[bean_index].name.clone();
        let default_order = self.beans[bean_index].aspect_order;
        for method in &raw.methods {
            let mut found: Option<(AdviceKind, &Attribute)> = None;
            for attr in &method.attrs {
                if let Some(kind) = AdviceKind::from_attr(&attr_last_name(attr)) {
                    if found.is_some() {
                        self.diagnostics.push(
                            Diagnostic::error(
                                "E0028",
                                "a method can have only one advice annotation",
                            )
                            .at(&method.source),
                        );
                    }
                    found = Some((kind, attr));
                }
            }
            let Some((kind, attr)) = found else {
                continue;
            };
            if !is_accessible(&method.vis) {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E0029",
                        format!(
                            "advice method `{}` of aspect `{aspect_name}` must be `pub` or `pub(crate)`",
                            method.sig.ident
                        ),
                    )
                    .at(&method.source),
                );
            }
            if method.sig.receiver().is_none() || !method.sig.generics.params.is_empty() {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E0030",
                        "advice methods must take `&self` and must not be generic (`async fn` is allowed and runs on the async advice chain)",
                    )
                    .at(&method.source),
                );
            }
            let expected_params: usize = match kind {
                AdviceKind::Before
                | AdviceKind::AfterReturning
                | AdviceKind::After
                | AdviceKind::Around => 1,
                AdviceKind::AfterThrowing => 2,
            };
            let actual_params = method
                .sig
                .inputs
                .iter()
                .filter(|input| matches!(input, syn::FnArg::Typed(_)))
                .count();
            if actual_params != expected_params {
                self.diagnostics.push(
                    Diagnostic::error(
                        "E0031",
                        format!(
                            "advice `{}` expects {expected_params} parameter(s), but `{}` has {actual_params}",
                            kind.as_str(),
                            method.sig.ident
                        ),
                    )
                    .at(&method.source),
                );
            }
            match parse_advice_attr(attr) {
                Ok((pointcut, order)) => {
                    let params = method
                        .sig
                        .inputs
                        .iter()
                        .filter_map(|input| match input {
                            syn::FnArg::Typed(pat_type) => Some((*pat_type.ty).clone()),
                            syn::FnArg::Receiver(_) => None,
                        })
                        .collect();
                    self.beans[bean_index].advice_methods.push(AdviceMethod {
                        kind,
                        method: method.sig.ident.to_string(),
                        pointcut,
                        order: order.unwrap_or(default_order),
                        is_async: method.sig.asyncness.is_some(),
                        params,
                        output: method.sig.output.clone(),
                        source: method.source.clone(),
                    });
                }
                Err(error) => self.push_syn_error("E0032", error),
            }
        }
    }

    fn validate_unique_beans(&mut self) {
        // Bean names were checked while scanning. This catches cases where a
        // name was added for a struct that later failed validation.
        let mut names = HashSet::new();
        let mut duplicates = Vec::new();
        for bean in &self.beans {
            if !names.insert(bean.name.clone()) {
                duplicates.push((bean.name.clone(), bean.source.clone()));
            }
        }
        for (name, source) in duplicates {
            self.diagnostics.push(
                Diagnostic::error("E0033", format!("duplicate bean name `{name}`")).at(&source),
            );
        }
    }

    fn push_syn_error(&mut self, code: &str, error: syn::Error) {
        let file = if self.current_file.is_empty() {
            "<attribute>".to_string()
        } else {
            self.current_file.clone()
        };
        let source = SourceRef::new(file, error.span());
        self.diagnostics
            .push(Diagnostic::error(code, error.to_string()).at(&source));
    }
}

#[derive(Default)]
struct StereoArgs {
    name: Option<String>,
    scope: Option<Scope>,
    lazy: bool,
    primary: bool,
    order: Option<i32>,
    server: bool,
}

fn has_any_stereotype(attrs: &[Attribute]) -> Option<(&'static str, Role)> {
    const STEREOTYPES: &[(&str, Role)] = &[
        ("component", Role::Component),
        ("service", Role::Service),
        ("repository", Role::Repository),
        ("controller", Role::Controller),
        ("configuration", Role::Configuration),
        ("aspect", Role::Aspect),
    ];
    if let Some((name, role)) = STEREOTYPES
        .iter()
        .find(|(name, _)| find_attr(attrs, name).is_some())
    {
        return Some((name, *role));
    }
    if find_attr(attrs, "config_properties").is_some() {
        return Some(("config_properties", Role::Configuration));
    }
    None
}

fn attr_last_name(attr: &Attribute) -> String {
    attr.path()
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
        .unwrap_or_default()
}

fn find_attr<'a>(attrs: &'a [Attribute], name: &str) -> Option<&'a Attribute> {
    attrs.iter().find(|attr| attr_last_name(attr) == name)
}

fn has_derive(attrs: &[Attribute], derive_name: &str) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("derive") {
            return false;
        }
        attr.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
            .map(|paths| {
                paths.iter().any(|path| {
                    path.segments
                        .last()
                        .map(|segment| segment.ident == derive_name)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    })
}

fn is_accessible(vis: &Visibility) -> bool {
    match vis {
        Visibility::Public(_) => true,
        Visibility::Restricted(restricted) => restricted.path.is_ident("crate"),
        Visibility::Inherited => false,
    }
}

/// `Some(kind)` for the framework lifecycle traits (`Runner`, `AsyncRunner`,
/// `Server`, `AsyncServer`) and `None` for anything else.
fn framework_lifecycle_trait(path: &syn::Path, name: &str) -> Option<LifecycleKind> {
    let kind = match name {
        "Runner" => LifecycleKind::Runner,
        "AsyncRunner" => LifecycleKind::AsyncRunner,
        "Server" => LifecycleKind::Server,
        "AsyncServer" => LifecycleKind::AsyncServer,
        _ => return None,
    };
    let path_matches = match path.segments.len() {
        1 => true,
        2 => path.segments[0].ident == "spring",
        _ => false,
    };
    path_matches.then_some(kind)
}

/// Parses every `#[conditional(...)]` attribute; several attributes combine
/// with AND.
fn parse_conditions(attrs: &[Attribute]) -> syn::Result<Vec<ConditionSpec>> {
    let mut specs = Vec::new();
    for attr in attrs
        .iter()
        .filter(|attr| attr.path().is_ident("conditional"))
    {
        let Meta::List(list) = &attr.meta else {
            return Err(syn::Error::new_spanned(
                attr,
                "#[conditional] needs at least one condition, e.g. #[conditional(property = \"enable.redis\")]",
            ));
        };
        let tokens = list.tokens.clone();
        let parse =
            syn::parse::Parser::parse2(|input: ParseStream| parse_conditional_metas(input), tokens);
        specs.extend(parse?);
    }
    Ok(specs)
}

fn parse_conditional_metas(input: ParseStream) -> syn::Result<Vec<ConditionSpec>> {
    let mut specs: Vec<ConditionSpec> = Vec::new();
    while !input.is_empty() {
        let ident: Ident = input.parse()?;
        let name = ident.to_string();
        if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            let value: LitStr = input.parse()?;
            let text = value.value();
            match name.as_str() {
                "property" => specs.push(ConditionSpec::Property {
                    key: text,
                    value: None,
                }),
                "value" | "having_value" => match specs.last_mut() {
                    Some(ConditionSpec::Property { value, .. }) => *value = Some(text),
                    _ => {
                        return Err(syn::Error::new(
                            value.span(),
                            "`value` must follow a `property` condition",
                        ));
                    }
                },
                "profile" | "profiles" => specs.push(ConditionSpec::Profile {
                    profiles: text
                        .split(',')
                        .map(str::trim)
                        .filter(|profile| !profile.is_empty())
                        .map(str::to_string)
                        .collect(),
                }),
                "bean" => specs.push(ConditionSpec::Bean { target: text }),
                "missing_bean" => specs.push(ConditionSpec::MissingBean { target: text }),
                "single_bean" => specs.push(ConditionSpec::SingleBean { target: text }),
                other => {
                    return Err(syn::Error::new(
                        value.span(),
                        format!(
                            "unsupported condition `{other}`; expected property, profile, bean, missing_bean or single_bean"
                        ),
                    ));
                }
            }
        } else {
            let content;
            syn::parenthesized!(content in input);
            let inner = parse_conditional_metas(&content)?;
            match name.as_str() {
                "any" => specs.push(ConditionSpec::Any(inner)),
                "all" => specs.push(ConditionSpec::All(inner)),
                "not" => {
                    let mut inner = inner;
                    if inner.len() != 1 {
                        return Err(syn::Error::new(
                            ident.span(),
                            "`not(...)` takes exactly one condition",
                        ));
                    }
                    specs.push(ConditionSpec::Not(Box::new(inner.remove(0))));
                }
                other => {
                    return Err(syn::Error::new(
                        ident.span(),
                        format!(
                            "unsupported condition combinator `{other}`; expected any, all or not"
                        ),
                    ));
                }
            }
        }
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(specs)
}

fn fold_conditions(mut specs: Vec<ConditionSpec>) -> Option<ConditionSpec> {
    match specs.len() {
        0 => None,
        1 => specs.pop(),
        _ => Some(ConditionSpec::All(specs)),
    }
}

fn parse_stereo_args(attr: &Attribute) -> syn::Result<StereoArgs> {
    let mut args = StereoArgs::default();
    match &attr.meta {
        Meta::Path(_) => {}
        Meta::List(_) => {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    let value: LitStr = meta.value()?.parse()?;
                    args.name = Some(value.value());
                } else if meta.path.is_ident("scope") {
                    let value: LitStr = meta.value()?.parse()?;
                    args.scope = Some(parse_scope_name(&value)?);
                } else if meta.path.is_ident("lazy") {
                    if meta.input.peek(Token![=]) {
                        let value: LitBool = meta.value()?.parse()?;
                        args.lazy = value.value();
                    } else {
                        args.lazy = true;
                    }
                } else if meta.path.is_ident("primary") {
                    if meta.input.peek(Token![=]) {
                        let value: LitBool = meta.value()?.parse()?;
                        args.primary = value.value();
                    } else {
                        args.primary = true;
                    }
                } else if meta.path.is_ident("server") {
                    if meta.input.peek(Token![=]) {
                        let value: LitBool = meta.value()?.parse()?;
                        args.server = value.value();
                    } else {
                        args.server = true;
                    }
                } else if meta.path.is_ident("order") {
                    let value: LitInt = meta.value()?.parse()?;
                    args.order = Some(value.base10_parse()?);
                } else {
                    return Err(meta.error(
                        "unsupported annotation argument; expected name, scope, lazy, primary, server or order",
                    ));
                }
                Ok(())
            })?;
        }
        Meta::NameValue(_) => {
            return Err(syn::Error::new_spanned(
                attr,
                "expected `#[service]` or `#[service(name = \"...\")]`",
            ));
        }
    }
    Ok(args)
}

fn parse_scope_name(value: &LitStr) -> syn::Result<Scope> {
    match value.value().as_str() {
        "singleton" => Ok(Scope::Singleton),
        "prototype" => Ok(Scope::Prototype),
        other => Err(syn::Error::new(
            value.span(),
            format!("unknown scope `{other}`; expected `singleton` or `prototype`"),
        )),
    }
}

fn parse_scope_attr(attr: &Attribute) -> syn::Result<Scope> {
    match &attr.meta {
        Meta::List(_) => {
            let value: LitStr = attr.parse_args()?;
            parse_scope_name(&value)
        }
        Meta::NameValue(name_value) => {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) = &name_value.value
            {
                parse_scope_name(value)
            } else {
                Err(syn::Error::new_spanned(
                    &name_value.value,
                    "expected a string literal",
                ))
            }
        }
        Meta::Path(_) => Err(syn::Error::new_spanned(
            attr,
            "expected #[scope(\"singleton\")] or #[scope(\"prototype\")]",
        )),
    }
}

fn parse_order_attr(attr: &Attribute) -> syn::Result<i32> {
    match &attr.meta {
        Meta::List(_) => {
            let value: LitInt = attr.parse_args()?;
            value.base10_parse()
        }
        Meta::NameValue(name_value) => {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Int(value),
                ..
            }) = &name_value.value
            {
                value.base10_parse()
            } else {
                Err(syn::Error::new_spanned(
                    &name_value.value,
                    "expected an integer literal",
                ))
            }
        }
        Meta::Path(_) => Err(syn::Error::new_spanned(attr, "expected #[order(0)]")),
    }
}

fn parse_config_properties(attr: &Attribute) -> syn::Result<String> {
    match &attr.meta {
        Meta::Path(_) => Ok(String::new()),
        Meta::NameValue(name_value) => {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) = &name_value.value
            {
                Ok(value.value())
            } else {
                Err(syn::Error::new_spanned(
                    &name_value.value,
                    "expected a string literal prefix",
                ))
            }
        }
        Meta::List(_) => {
            if let Ok(value) = attr.parse_args::<LitStr>() {
                return Ok(value.value());
            }
            let mut prefix = None;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("prefix") {
                    let value: LitStr = meta.value()?.parse()?;
                    prefix = Some(value.value());
                    Ok(())
                } else {
                    Err(meta.error("expected `prefix = \"...\"`"))
                }
            })?;
            Ok(prefix.unwrap_or_default())
        }
    }
}

fn parse_inject_attr(attr: &Attribute) -> syn::Result<InjectSpec> {
    let mut bean = None;
    let mut beans = None;
    match &attr.meta {
        Meta::Path(_) => {}
        Meta::List(_) => {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("bean") || meta.path.is_ident("name") {
                    let value: LitStr = meta.value()?.parse()?;
                    bean = Some(value.value());
                    Ok(())
                } else if meta.path.is_ident("beans") {
                    let value: LitStr = meta.value()?.parse()?;
                    beans = Some(value.value());
                    Ok(())
                } else {
                    Err(meta.error(
                        "expected `#[inject]`, `#[inject(bean = \"...\")]` or `#[inject(beans = \"...\")]`",
                    ))
                }
            })?;
        }
        Meta::NameValue(_) => {
            return Err(syn::Error::new_spanned(
                attr,
                "expected #[inject], #[inject(bean = \"...\")] or #[inject(beans = \"...\")]",
            ));
        }
    }
    Ok(InjectSpec { bean, beans })
}

fn param_ident(pat: &syn::Pat) -> Option<String> {
    match pat {
        syn::Pat::Ident(pat_ident) => Some(pat_ident.ident.to_string()),
        _ => None,
    }
}

/// Parses `#[autowired(value(param = "config.key", default = expr), ...)]`.
fn parse_autowired_attr(attr: &Attribute) -> syn::Result<Vec<ConfigBinding>> {
    let mut bindings = Vec::new();
    let source = SourceRef::new("<attribute>", attr.span());
    match &attr.meta {
        Meta::Path(_) => {}
        Meta::List(_) => {
            attr.parse_nested_meta(|meta| {
                if !meta.path.is_ident("value") {
                    return Err(meta.error(
                        "expected `#[autowired]` or `#[autowired(value(param = \"config.key\", default = ...))]`",
                    ));
                }
                let mut param: Option<String> = None;
                let mut key: Option<String> = None;
                let mut default: Option<syn::Expr> = None;
                let entry_source = SourceRef::new("<attribute>", meta.path.span());
                meta.parse_nested_meta(|inner| {
                    if inner.path.is_ident("default") {
                        default = Some(inner.value()?.parse()?);
                        return Ok(());
                    }
                    let Some(ident) = inner.path.get_ident() else {
                        return Err(inner.error("expected `parameter = \"config.key\"`"));
                    };
                    let value: LitStr = inner.value()?.parse()?;
                    param = Some(ident.to_string());
                    key = Some(value.value());
                    Ok(())
                })?;
                match (param, key) {
                    (Some(param), Some(key)) => {
                        bindings.push(ConfigBinding {
                            param,
                            key,
                            default,
                            source: entry_source,
                        });
                        Ok(())
                    }
                    _ => Err(syn::Error::new_spanned(
                        attr,
                        "`value(...)` needs a parameter binding such as `value(host = \"redis.host\")`",
                    )),
                }
            })?;
        }
        Meta::NameValue(_) => {
            return Err(syn::Error::new_spanned(
                attr,
                "expected `#[autowired]` or `#[autowired(value(...))]`",
            ));
        }
    }
    let _ = source;
    Ok(bindings)
}

fn parse_value_attr(attr: &Attribute) -> syn::Result<ValueSpec> {
    attr.parse_args_with(|input: ParseStream| {
        let key: LitStr = input.parse().map_err(|_| {
            syn::Error::new(
                input.span(),
                "expected a configuration key string, e.g. #[value(\"server.port\")]",
            )
        })?;
        let mut default = None;
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let ident: Ident = input.parse()?;
            if ident == "default" {
                input.parse::<Token![=]>()?;
                default = Some(input.parse::<syn::Expr>()?);
            } else {
                return Err(syn::Error::new(
                    ident.span(),
                    "unsupported #[value] argument; expected `default = <expr>`",
                ));
            }
        }
        Ok(ValueSpec {
            key: key.value(),
            default,
        })
    })
}

/// Route annotations recognised on controller methods: attr name → verb.
/// `WS` is not an HTTP verb — it upgrades the connection (on the wire still
/// `GET` + `Upgrade`) into a WebSocket session.
const ROUTE_ATTRS: &[(&str, &str)] = &[
    ("get", "GET"),
    ("post", "POST"),
    ("put", "PUT"),
    ("delete", "DELETE"),
    ("patch", "PATCH"),
    ("head", "HEAD"),
    ("options", "OPTIONS"),
    ("ws", "WS"),
];

/// Route annotation arguments beyond the path: the middleware chain and the
/// WS-only knobs (subprotocols, send-buffer bound).
#[derive(Clone, Debug, Default)]
struct RouteAttrArgs {
    middleware: Vec<String>,
    /// `#[ws]` only: accepted subprotocols, first match wins.
    subprotocols: Vec<String>,
    /// `#[ws]` only: adapter send-buffer bound.
    max_write_buffer_size: Option<usize>,
}

/// Parses `#[get("/users/{id}", middleware = "auth,logging")]` and the `#[ws]`
/// extensions `subprotocols = "chat.v1,chat.v2"` /
/// `max_write_buffer_size = 65536` into the path template plus those
/// arguments.
fn parse_route_attr(attr: &Attribute) -> syn::Result<(String, RouteAttrArgs)> {
    attr.parse_args_with(|input: ParseStream| {
        let path: LitStr = input.parse().map_err(|_| {
            syn::Error::new(
                input.span(),
                "expected a path template string, e.g. #[get(\"/users/{id}\")]",
            )
        })?;
        let mut args = RouteAttrArgs::default();
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let ident: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            if ident == "middleware" {
                let value: LitStr = input.parse()?;
                args.middleware.extend(
                    value
                        .value()
                        .split(',')
                        .map(|name| name.trim().to_string())
                        .filter(|name| !name.is_empty()),
                );
            } else if ident == "subprotocols" {
                let value: LitStr = input.parse()?;
                args.subprotocols.extend(
                    value
                        .value()
                        .split(',')
                        .map(|protocol| protocol.trim().to_string())
                        .filter(|protocol| !protocol.is_empty()),
                );
            } else if ident == "max_write_buffer_size" {
                let value: LitInt = input.parse()?;
                args.max_write_buffer_size = Some(value.base10_parse()?);
            } else {
                return Err(syn::Error::new(
                    ident.span(),
                    "unsupported route argument; expected `middleware = \"bean,bean\"`, \
                     `subprotocols = \"p1,p2\"` or `max_write_buffer_size = <bytes>`",
                ));
            }
        }
        Ok((path.value(), args))
    })
}

/// Validates a `{name}` path template; returns a diagnostic message on the
/// first violated rule.
fn validate_route_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        return Err(format!("route path `{path}` must start with `/`"));
    }
    for rest in path.split('{').skip(1) {
        let Some((name, after)) = rest.split_once('}') else {
            return Err(format!("route path `{path}` has an unclosed `{{`"));
        };
        if name.is_empty() {
            return Err(format!("route path `{path}` has an empty parameter name"));
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!(
                "route path `{path}` parameter `{name}` must be an ASCII identifier"
            ));
        }
        if after.contains('{') {
            return Err(format!("route path `{path}` nests parameter placeholders"));
        }
    }
    Ok(())
}

/// `Err(code)` when a route handler signature cannot be wired: receiver,
/// parameter, return type or generics. `async fn` handlers are allowed.
fn validate_route_signature(sig: &syn::Signature) -> Result<(), &'static str> {
    if !sig.generics.params.is_empty() {
        return Err("E0433");
    }
    let Some(receiver) = sig.receiver() else {
        return Err("E0433");
    };
    if receiver.reference.is_none() || receiver.mutability.is_some() {
        return Err("E0433");
    }
    let mut typed = 0;
    let mut request_param = false;
    for input in &sig.inputs {
        if let syn::FnArg::Typed(pat_type) = input {
            typed += 1;
            if type_last_ident(&pat_type.ty).as_deref() == Some("Request") {
                request_param = true;
            }
        }
    }
    if typed != 1 || !request_param {
        return Err("E0433");
    }
    let ReturnType::Type(_, output) = &sig.output else {
        return Err("E0433");
    };
    let (outer, inner) = match unwrap_result_like(output) {
        Some(parts) => parts,
        None => return Err("E0433"),
    };
    let _ = outer;
    if type_last_ident(&inner).as_deref() != Some("Response") {
        return Err("E0433");
    }
    Ok(())
}

/// Same contract as [`validate_route_signature`] but for `#[ws]` handlers:
/// `&self`, `Box<dyn WsSession>`, `Request` (the upgrade-request snapshot)
/// and `SpringResult<()>` — the return marks the end of the session.
/// The `async fn` requirement is checked by the caller (its diagnostic is
/// the one users hit first).
fn validate_ws_route_signature(sig: &syn::Signature) -> Result<(), &'static str> {
    if !sig.generics.params.is_empty() {
        return Err("E0433");
    }
    let Some(receiver) = sig.receiver() else {
        return Err("E0433");
    };
    if receiver.reference.is_none() || receiver.mutability.is_some() {
        return Err("E0433");
    }
    let mut typed = 0;
    let mut session_param = false;
    let mut request_param = false;
    for input in &sig.inputs {
        if let syn::FnArg::Typed(pat_type) = input {
            typed += 1;
            if is_box_dyn_ws_session(&pat_type.ty) {
                session_param = true;
            }
            if type_last_ident(&pat_type.ty).as_deref() == Some("Request") {
                request_param = true;
            }
        }
    }
    if typed != 2 || !session_param || !request_param {
        return Err("E0433");
    }
    // `SpringResult<()>` / `Result<(), _>`: the session handler returns the
    // unit type, and returning ends the session. (Not
    // `unwrap_result_like`, which only unwraps path-shaped inners.)
    let ReturnType::Type(_, output) = &sig.output else {
        return Err("E0433");
    };
    let Type::Path(output_path) = &**output else {
        return Err("E0433");
    };
    let Some(segment) = output_path.path.segments.last() else {
        return Err("E0433");
    };
    if segment.ident != "SpringResult" && segment.ident != "Result" {
        return Err("E0433");
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err("E0433");
    };
    let Some(syn::GenericArgument::Type(inner)) = args.args.first() else {
        return Err("E0433");
    };
    if !matches!(inner, Type::Tuple(tuple) if tuple.elems.is_empty()) {
        return Err("E0433");
    }
    Ok(())
}

/// Matches `SpringResult<T>` / `Result<T, _>` / `Result<T, E>` shapes and
/// returns `(outer_ident_string, T)`.
fn unwrap_result_like(ty: &Type) -> Option<(String, Type)> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    let outer = segment.ident.to_string();
    if outer != "SpringResult" && outer != "Result" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    let first = args.args.first()?;
    let syn::GenericArgument::Type(Type::Path(inner)) = first else {
        return None;
    };
    Some((outer, Type::Path(inner.clone())))
}

fn parse_advice_attr(attr: &Attribute) -> syn::Result<(String, Option<i32>)> {
    attr.parse_args_with(|input: ParseStream| {
        let pointcut: LitStr = input.parse().map_err(|_| {
            syn::Error::new(
                input.span(),
                "expected a pointcut string, e.g. #[around(\"GreetingService.*\")]",
            )
        })?;
        let mut order = None;
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let ident: Ident = input.parse()?;
            if ident == "order" {
                input.parse::<Token![=]>()?;
                let value: LitInt = input.parse()?;
                order = Some(value.base10_parse()?);
            } else {
                return Err(syn::Error::new(
                    ident.span(),
                    "unsupported advice argument; expected `order = <int>`",
                ));
            }
        }
        Ok((pointcut.value(), order))
    })
}

/// How a trait declares its async methods: `#[async_trait]` (proxyable),
/// `#[async_trait(?Send)]` (rejected: generated futures must be Send), or
/// none (native RPITIT, not dyn-compatible).
enum AsyncTraitKind {
    Plain,
    NotSend,
    Missing,
}

fn async_trait_kind(attrs: &[syn::Attribute]) -> AsyncTraitKind {
    let kind = AsyncTraitKind::Missing;
    for attribute in attrs {
        let Some(name) = attribute.path().segments.last() else {
            continue;
        };
        if name.ident != "async_trait" {
            continue;
        }
        let not_send = attribute
            .parse_args_with(<syn::token::Question as syn::parse::Parse>::parse)
            .is_ok();
        return if not_send {
            AsyncTraitKind::NotSend
        } else {
            AsyncTraitKind::Plain
        };
    }
    kind
}

fn unsupported_trait_method(sig: &syn::Signature) -> Option<String> {
    if !sig.generics.params.is_empty() {
        return Some(format!("method `{}` is generic", sig.ident));
    }
    if sig
        .generics
        .where_clause
        .as_ref()
        .map(|clause| !clause.predicates.is_empty())
        .unwrap_or(false)
    {
        return Some(format!("method `{}` has a where clause", sig.ident));
    }
    if sig.variadic.is_some() {
        return Some(format!("method `{}` is variadic", sig.ident));
    }
    if let Some(receiver) = sig.receiver() {
        if receiver.reference.is_none() || receiver.mutability.is_some() {
            return Some(format!(
                "method `{}` must take `&self` to be proxied",
                sig.ident
            ));
        }
    } else {
        return Some(format!(
            "associated function `{}` has no receiver",
            sig.ident
        ));
    }
    if let ReturnType::Type(_, ty) = &sig.output {
        if type_contains_reference(ty) {
            return Some(format!(
                "method `{}` returns a borrowed value, which cannot be boxed by the AOP proxy",
                sig.ident
            ));
        }
        if matches!(**ty, Type::ImplTrait(_)) {
            return Some(format!("method `{}` returns `impl Trait`", sig.ident));
        }
        if type_contains_self(ty) {
            return Some(format!(
                "method `{}` uses `Self` in its return type",
                sig.ident
            ));
        }
    }
    for arg in &sig.inputs {
        if let syn::FnArg::Typed(arg) = arg {
            if type_contains_self(&arg.ty) {
                return Some(format!(
                    "method `{}` uses `Self` in its parameters",
                    sig.ident
                ));
            }
        }
    }
    None
}

fn method_arg_names(sig: &syn::Signature) -> Result<Vec<Ident>, String> {
    let mut names = Vec::new();
    for input in &sig.inputs {
        match input {
            syn::FnArg::Receiver(receiver) => {
                if receiver.reference.is_none() || receiver.mutability.is_some() {
                    return Err("only `&self` methods can be proxied".to_string());
                }
            }
            syn::FnArg::Typed(pat_type) => match &*pat_type.pat {
                syn::Pat::Ident(ident) => names.push(ident.ident.clone()),
                _ => {
                    return Err(
                        "AOP methods must use simple identifier patterns for parameters"
                            .to_string(),
                    )
                }
            },
        }
    }
    Ok(names)
}

fn spring_result_inner(output: &ReturnType) -> (bool, Option<Type>) {
    let ReturnType::Type(_, ty) = output else {
        return (false, None);
    };
    let Type::Path(path) = &**ty else {
        return (false, None);
    };
    if path.qself.is_some() {
        return (false, None);
    }
    let Some(segment) = path.path.segments.last() else {
        return (false, None);
    };
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return (false, None);
    };
    let types: Vec<&Type> = arguments
        .args
        .iter()
        .filter_map(|argument| match argument {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .collect();
    if segment.ident == "SpringResult" {
        return (true, types.first().map(|ty| (*ty).clone()));
    }
    if segment.ident == "Result" && types.len() == 2 {
        if let Type::Path(error_path) = types[1] {
            let is_spring_error = error_path
                .path
                .segments
                .last()
                .map(|segment| segment.ident == "SpringError")
                .unwrap_or(false);
            if is_spring_error {
                return (true, types.first().map(|ty| (*ty).clone()));
            }
        }
    }
    (false, None)
}

fn type_contains_reference(ty: &Type) -> bool {
    match ty {
        Type::Reference(_) => true,
        Type::Path(path) => path.path.segments.iter().any(|segment| {
            if let PathArguments::AngleBracketed(arguments) = &segment.arguments {
                arguments.args.iter().any(|argument| match argument {
                    GenericArgument::Type(ty) => type_contains_reference(ty),
                    _ => false,
                })
            } else {
                false
            }
        }),
        Type::Slice(slice) => type_contains_reference(&slice.elem),
        Type::Array(array) => type_contains_reference(&array.elem),
        Type::Tuple(tuple) => tuple.elems.iter().any(type_contains_reference),
        Type::Paren(paren) => type_contains_reference(&paren.elem),
        Type::Group(group) => type_contains_reference(&group.elem),
        _ => false,
    }
}

fn type_contains_self(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => {
            path.path
                .segments
                .iter()
                .any(|segment| segment.ident == "Self")
                || path.path.segments.iter().any(|segment| {
                    if let PathArguments::AngleBracketed(arguments) = &segment.arguments {
                        arguments.args.iter().any(|argument| match argument {
                            GenericArgument::Type(ty) => type_contains_self(ty),
                            _ => false,
                        })
                    } else {
                        false
                    }
                })
        }
        Type::Reference(reference) => type_contains_self(&reference.elem),
        Type::Slice(slice) => type_contains_self(&slice.elem),
        Type::Array(array) => type_contains_self(&array.elem),
        Type::Tuple(tuple) => tuple.elems.iter().any(type_contains_self),
        Type::Paren(paren) => type_contains_self(&paren.elem),
        Type::Group(group) => type_contains_self(&group.elem),
        _ => false,
    }
}

fn is_unit_type(output: &ReturnType) -> bool {
    matches!(
        output,
        ReturnType::Type(_, ty)
            if matches!(&**ty, Type::Tuple(tuple) if tuple.elems.is_empty())
    )
}

/// Returns `(returns_result, T)` for a `#[bean]` method returning `Arc<T>` or
/// `SpringResult<Arc<T>>`.
fn bean_method_output(output: &ReturnType) -> Option<(bool, Type)> {
    let ReturnType::Type(_, ty) = output else {
        return None;
    };
    if let Some(inner) = result_inner(ty) {
        return Some((true, arc_inner_type(inner)?.clone()));
    }
    Some((false, arc_inner_type(ty)?.clone()))
}

fn result_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    if path.qself.is_some() {
        return None;
    }
    let segment = path.path.segments.last()?;
    let name = segment.ident.to_string();
    if name != "SpringResult" && name != "Result" {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    arguments.args.iter().find_map(|argument| match argument {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

fn arc_inner_type(ty: &Type) -> Option<&Type> {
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

fn path_only(ty: &Type) -> Option<syn::Path> {
    match ty {
        Type::Path(path) if path.qself.is_none() => Some(path.path.clone()),
        _ => None,
    }
}

/// The lifecycle trait a `#[bean]` method may return as a trait object.
struct LifecycleTraitReturn {
    kind: LifecycleKind,
    trait_name: &'static str,
    /// Absolute path of the trait, e.g. `::spring::Server`.
    framework_path: &'static str,
}

impl LifecycleTraitReturn {
    /// The canonical `dyn Trait` type generated casters and accessors use, so
    /// `TypeId` lookups stay independent of how user code spelled the path.
    fn trait_object_type(&self) -> syn::Type {
        syn::parse_str::<syn::Type>(&format!("dyn {}", self.framework_path))
            .expect("lifecycle trait object type is static")
    }
}

/// Matches a `#[bean]` return type against the lifecycle trait object
/// whitelist: `Arc<dyn Server>`, `Arc<dyn AsyncServer>`, `Arc<dyn Runner>`
/// and `Arc<dyn AsyncRunner>` (any trait-path spelling, plus `+ Send + Sync`
/// bounds). Anything else — including multi-trait objects — is rejected so
/// the concrete-type contract stays the default.
fn lifecycle_trait_object_return(ty: &Type) -> Option<LifecycleTraitReturn> {
    let Type::TraitObject(object) = ty else {
        return None;
    };
    let mut trait_name: Option<String> = None;
    for bound in &object.bounds {
        match bound {
            TypeParamBound::Lifetime(_) => {}
            TypeParamBound::Trait(trait_bound) => {
                let name = trait_bound
                    .path
                    .segments
                    .last()
                    .map(|segment| segment.ident.to_string())?;
                if matches!(name.as_str(), "Send" | "Sync" | "Unpin") {
                    continue;
                }
                if trait_name.is_some() {
                    return None;
                }
                trait_name = Some(name);
            }
            _ => return None,
        }
    }
    match trait_name.as_deref() {
        Some("Server") => Some(LifecycleTraitReturn {
            kind: LifecycleKind::Server,
            trait_name: "Server",
            framework_path: "::spring::Server",
        }),
        Some("AsyncServer") => Some(LifecycleTraitReturn {
            kind: LifecycleKind::AsyncServer,
            trait_name: "AsyncServer",
            framework_path: "::spring::AsyncServer",
        }),
        Some("Runner") => Some(LifecycleTraitReturn {
            kind: LifecycleKind::Runner,
            trait_name: "Runner",
            framework_path: "::spring::Runner",
        }),
        Some("AsyncRunner") => Some(LifecycleTraitReturn {
            kind: LifecycleKind::AsyncRunner,
            trait_name: "AsyncRunner",
            framework_path: "::spring::AsyncRunner",
        }),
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

/// Recognises the `Box<dyn WsSession>` injection shape of `#[ws]` handlers:
/// a `Box` whose argument is a trait object over (any path to) `WsSession`.
fn is_box_dyn_ws_session(ty: &Type) -> bool {
    let Type::Path(path) = ty else {
        return false;
    };
    let Some(segment) = path.path.segments.last() else {
        return false;
    };
    if segment.ident != "Box" {
        return false;
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return false;
    };
    let Some(syn::GenericArgument::Type(inner)) = args.args.last() else {
        return false;
    };
    let Type::TraitObject(trait_object) = inner else {
        return false;
    };
    trait_object.bounds.iter().any(|bound| {
        if let TypeParamBound::Trait(bound_trait) = bound {
            bound_trait
                .path
                .segments
                .last()
                .map(|segment| segment.ident == "WsSession")
                .unwrap_or(false)
        } else {
            false
        }
    })
}

fn module_type_path(module: &[String], ident: &Ident) -> String {
    if module.is_empty() {
        format!("crate::{ident}")
    } else {
        format!("crate::{}::{ident}", module.join("::"))
    }
}

fn file_module_path(src_dir: &Path, path: &Path) -> Option<Vec<String>> {
    let relative = path.strip_prefix(src_dir).ok()?;
    let mut parts: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect();
    let last = parts.pop()?;
    let stem = last.strip_suffix(".rs")?;
    if stem == "main" || stem == "lib" {
        return Some(Vec::new());
    }
    if stem != "mod" {
        parts.push(stem.to_string());
    }
    if parts.iter().any(|part| !is_valid_ident(part)) {
        return None;
    }
    Some(parts)
}

fn is_valid_ident(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Converts a snake_case method name to the camelCase bean-name convention
/// used by struct-derived beans (`connection_pool` -> `connectionPool`).
pub fn camel_case(name: &str) -> String {
    let mut result = String::with_capacity(name.len());
    let mut upper_next = false;
    for (index, ch) in name.chars().enumerate() {
        if ch == '_' {
            upper_next = true;
            continue;
        }
        if index == 0 {
            result.extend(ch.to_lowercase());
        } else if upper_next {
            result.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            result.push(ch);
        }
    }
    result
}

pub fn decapitalize(name: &str) -> String {
    let mut chars: Vec<char> = name.chars().collect();
    if chars.len() >= 2 && chars[0].is_uppercase() && chars[1].is_uppercase() {
        return name.to_string();
    }
    if let Some(first) = chars.first_mut() {
        if let Some(lower) = first.to_lowercase().next() {
            *first = lower;
        }
    }
    chars.into_iter().collect()
}

pub fn snake_case(name: &str) -> String {
    let mut output = String::with_capacity(name.len() + 4);
    let chars: Vec<char> = name.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if ch.is_uppercase() {
            let previous_is_lower =
                index > 0 && (chars[index - 1].is_lowercase() || chars[index - 1].is_ascii_digit());
            let next_is_lower = index + 1 < chars.len() && chars[index + 1].is_lowercase();
            if index > 0 && (previous_is_lower || next_is_lower) {
                output.push('_');
            }
            output.push(ch.to_ascii_lowercase());
        } else {
            output.push(*ch);
        }
    }
    output
}
