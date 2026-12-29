//! `embed_image!` expansion for `.payload` and `.fdt` linker sections.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{
    Ident, LitInt, LitStr, Token,
    parse::{Parse, ParseStream},
};

struct EmbedInput {
    ident: Ident,
    section: LitStr,
    path: LitStr,
    size: LitInt,
}

impl Parse for EmbedInput {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let ident: Ident = input.parse()?;
        let _: Token![in] = input.parse()?;
        let section: LitStr = input.parse()?;
        let _: Token![=] = input.parse()?;
        let path: LitStr = input.parse()?;
        let _: Token![,] = input.parse()?;
        let size: LitInt = input.parse()?;
        Ok(Self {
            ident,
            section,
            path,
            size,
        })
    }
}

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let parsed = match syn::parse2::<EmbedInput>(input) {
        Ok(parsed) => parsed,
        Err(error) => return error.to_compile_error(),
    };
    let section_value = parsed.section.value();
    if !matches!(section_value.as_str(), ".payload" | ".fdt") {
        return syn::Error::new(
            parsed.section.span(),
            "`embed_image!` only permits `.payload` or `.fdt` sections",
        )
        .to_compile_error();
    }
    let ident = &parsed.ident;
    let section = &parsed.section;
    let path = &parsed.path;
    let size = &parsed.size;
    if section_value == ".fdt" {
        return quote! {
            #[unsafe(link_section = #section)]
            pub static #ident: [u8; #size] = *::core::include_bytes!(#path);
        };
    }
    quote! {
        #[unsafe(link_section = #section)]
        pub static #ident: ::runtime::boot::EmbeddedImage<#size> =
            ::runtime::boot::EmbeddedImage::new(*::core::include_bytes!(#path));
    }
}
