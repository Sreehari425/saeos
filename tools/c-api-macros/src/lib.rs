//! Compile-time attribute macro for SaeOS C SDK exports.
//!
//! `#[c_api(header = "...")]` validates that the annotated Rust item can be
//! represented cleanly in C using `saeos-c-api-core`, automatically attaches
//! `#[unsafe(no_mangle)]` to exported functions and statics, and performs zero
//! filesystem I/O. Actual `.h` generation is handled deterministically by
//! `tools/mkheaders` during `make headers_install`.

use proc_macro::TokenStream;
use quote::quote;
use saeos_c_api_core::{has_raw_export_attr, parse_attr, render_item};
use syn::{Error, Item};

/// Mark a Rust item as part of the SaeOS C SDK API for a specific header.
#[proc_macro_attribute]
pub fn c_api(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn expand(
    attr: proc_macro2::TokenStream,
    item_tokens: proc_macro2::TokenStream,
) -> syn::Result<proc_macro2::TokenStream> {
    let parsed_attr = parse_attr(attr)?;
    let item: Item = syn::parse2(item_tokens)?;

    // Validate the item and confirm it renders cleanly to C.
    let _ = render_item(&parsed_attr, &item)?;

    match &item {
        Item::Fn(func) => {
            if let Some(existing) = has_raw_export_attr(&func.attrs) {
                return Err(Error::new(
                    func.sig.ident.span(),
                    format!(
                        "remove `{existing}`; `#[c_api]` adds `#[unsafe(no_mangle)]` automatically"
                    ),
                ));
            }
            Ok(quote! {
                #[unsafe(no_mangle)]
                #item
            })
        }
        Item::Static(item_static) => {
            if let Some(existing) = has_raw_export_attr(&item_static.attrs) {
                return Err(Error::new(
                    item_static.ident.span(),
                    format!(
                        "remove `{existing}`; `#[c_api]` adds `#[unsafe(no_mangle)]` automatically"
                    ),
                ));
            }
            Ok(quote! {
                #[unsafe(no_mangle)]
                #item
            })
        }
        _ => Ok(quote! { #item }),
    }
}
