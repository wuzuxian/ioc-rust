//! Metadata-only annotations for the Rust Spring framework.
//!
//! Type-level annotations are pass-through attribute macros. For bean structs
//! they inject `#[derive(SpringBean)]`, which registers the inert helper
//! attributes `#[inject]` and `#[value]` on fields. The derive emits no code.
//! Method-level annotations are pass-through too. The only consumer of the
//! metadata is `cargo spring generate`, which writes explicit Rust wiring.
//!
//! This split exists because Rust does not allow attribute macros on fields:
//! field annotations must be helper attributes of a derive.

use proc_macro::TokenStream;

use quote::quote;

/// Registers the inert field annotations. Emits no implementation; scanning is
/// done by the CLI, not by the compiler.
#[proc_macro_derive(SpringBean, attributes(inject, value))]
pub fn spring_bean(_item: TokenStream) -> TokenStream {
    TokenStream::new()
}

fn annotate_struct(item: TokenStream) -> TokenStream {
    let mut item: syn::ItemStruct = match syn::parse(item.clone()) {
        Ok(item) => item,
        Err(_) => return item,
    };
    if !has_spring_bean_derive(&item.attrs) {
        let derive: syn::Attribute = syn::parse_quote!(#[derive(::spring::SpringBean)]);
        item.attrs.insert(0, derive);
    }
    quote!(#item).into()
}

fn has_spring_bean_derive(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("derive") {
            return false;
        }
        attr.parse_args_with(
            syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
        )
        .map(|paths| {
            paths.iter().any(|path| {
                path.segments
                    .last()
                    .map(|segment| segment.ident == "SpringBean")
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
    })
}

macro_rules! struct_annotations {
    ($($name:ident),* $(,)?) => {
        $(
            #[proc_macro_attribute]
            pub fn $name(_attr: TokenStream, item: TokenStream) -> TokenStream {
                annotate_struct(item)
            }
        )*
    };
}

struct_annotations!(
    component,
    service,
    repository,
    controller,
    configuration,
    aspect,
    config_properties,
);

macro_rules! passthrough_annotations {
    ($($name:ident),* $(,)?) => {
        $(
            #[proc_macro_attribute]
            pub fn $name(_attr: TokenStream, item: TokenStream) -> TokenStream {
                item
            }
        )*
    };
}

passthrough_annotations!(
    bean,
    conditional,
    autowired,
    post_construct,
    pre_destroy,
    before,
    after,
    after_returning,
    after_throwing,
    around,
    pointcut,
    order,
    primary,
    lazy,
    scope,
);

// Route annotations. Pure pass-through like every other method-level
// annotation: `cargo spring generate` reads the attribute text from the
// source files and emits the route table. `ws` upgrades the connection to a
// WebSocket session instead of answering one request/response exchange.
passthrough_annotations!(get, post, put, delete, patch, head, options, ws);
