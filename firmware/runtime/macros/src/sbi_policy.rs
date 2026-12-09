//! `#[sbi_policy]` expansion.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::ItemStruct;

pub(crate) fn expand(attribute: TokenStream, item: TokenStream) -> TokenStream {
    if !attribute.is_empty() {
        return quote! { compile_error!("`sbi_policy` does not accept arguments"); };
    }
    let Ok(policy) = syn::parse2::<ItemStruct>(item.clone()) else {
        return quote! { compile_error!("`sbi_policy` requires a non-generic structure"); };
    };
    if !policy.generics.params.is_empty() || policy.generics.where_clause.is_some() {
        return quote! { compile_error!("`sbi_policy` structure must not be generic"); };
    }
    let policy_name = policy.ident;
    let name = policy_name.to_string();
    let name = name.trim_start_matches("r#");
    let ident = |base: &str| {
        if name == base {
            format_ident!("{base}_")
        } else {
            format_ident!("{base}")
        }
    };
    let entry = ident("__rustsbi_policy_entry");
    let extension = ident("__rustsbi_policy_extension");
    let function = ident("__rustsbi_policy_function");
    let args = ident("__rustsbi_policy_args");
    quote! {
        #item

        const _: () = {
            static POLICY: ::runtime::sync::Once<#policy_name> =
                ::runtime::sync::Once::new();

            impl #policy_name {
                /// Publishes this policy once for SBI calls on every hart.
                pub(crate) fn publish(self) -> ::runtime::Result<()> {
                    fn assert_sync<T: Sync + 'static>() {}
                    assert_sync::<#policy_name>();
                    POLICY.init(self).map(|_| ())
                }
            }

            #[unsafe(export_name = "__rustsbi_runtime_handle_ecall")]
            unsafe extern "Rust" fn #entry(
                #extension: usize,
                #function: usize,
                #args: [usize; 6],
            ) -> ::core::option::Option<::runtime::rustsbi::SbiRet> {
                let policy = POLICY.get()?;
                ::core::option::Option::Some(::runtime::rustsbi::RustSBI::handle_ecall(
                    policy,
                    #extension,
                    #function,
                    #args,
                ))
            }
        };
    }
}
