//! A derive macro. The truth tool does not run this macro.
use proc_macro::{TokenStream, TokenTree};

#[proc_macro_derive(Label)]
pub fn label(input: TokenStream) -> TokenStream {
    let name = type_name(input);
    format!("impl {name} {{ pub fn label(&self) -> &'static str {{ \"{name}\" }} }}").parse().unwrap()
}

fn type_name(input: TokenStream) -> String {
    let mut after_struct = false;
    for token in input {
        if let TokenTree::Ident(ident) = token {
            if after_struct {
                return ident.to_string();
            }
            after_struct = ident.to_string() == "struct";
        }
    }
    String::new()
}
