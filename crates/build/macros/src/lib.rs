use pojoc_compiler::{codegen, schema::ImportOrchestrator};
use proc_macro::TokenStream;
use quote::quote;
use std::path::PathBuf;
use syn::{
    Ident, LitStr, Token, Visibility,
    parse::{Parse, ParseStream},
    parse_macro_input,
};

mod kw {
    syn::custom_keyword!(from);
    syn::custom_keyword!(serde);
}

struct SchemaInput {
    module: Option<(Visibility, Ident)>,
    path: LitStr,
    serde: bool,
}

impl Parse for SchemaInput {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let module = (!input.peek(LitStr))
            .then(|| -> syn::Result<_> {
                let vis = input.parse()?;
                input.parse::<Token![mod]>()?;
                let name = input.parse()?;
                input.parse::<kw::from>()?;
                Ok((vis, name))
            })
            .transpose()?;
        let path = input.parse()?;
        let serde = input.peek(Token![,]);
        if serde {
            input.parse::<Token![,]>()?;
            input.parse::<kw::serde>()?;
        }
        Ok(Self { module, path, serde })
    }
}

#[proc_macro]
pub fn schema(input: TokenStream) -> TokenStream {
    expand(parse_macro_input!(input as SchemaInput)).unwrap_or_else(syn::Error::into_compile_error).into()
}

fn expand(input: SchemaInput) -> syn::Result<proc_macro2::TokenStream> {
    let span = input.path.span();
    let err = |msg: String| syn::Error::new(span, msg);
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").ok_or_else(|| err("CARGO_MANIFEST_DIR is unavailable".into()))?;
    let path = PathBuf::from(manifest).join(input.path.value());

    let mut orch = ImportOrchestrator::new();
    let resolved = orch.resolve_root(&path).map_err(|e| err(e.render(&path)))?;

    let mut sources: Vec<_> = orch.source_paths().collect();
    sources.sort_unstable();
    let sources = sources
        .into_iter()
        .map(|p| p.to_str().map(|s| LitStr::new(s, span)).ok_or_else(|| err(format!("schema path is not UTF-8: {}", p.display()))))
        .collect::<syn::Result<Vec<_>>>()?;

    let code = codegen::generate_with_options(&resolved, codegen::RustOptions { emit_serde: input.serde });
    let items: proc_macro2::TokenStream = code.parse().map_err(|e| err(format!("could not tokenize generated Rust: {e}")))?;

    let body = quote! {
        #(const _: &[u8] = ::core::include_bytes!(#sources);)*
        #items
    };
    Ok(match input.module {
        Some((vis, name)) => quote! { #vis mod #name { #body } },
        None => body,
    })
}
