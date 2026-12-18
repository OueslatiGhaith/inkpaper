use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{Path, spanned::Spanned};

use crate::rsx::RsxElement;

use super::attribute::{ComponentPropValue, parse_component_props};

pub(super) fn is_component_tag(name: &str) -> bool {
    let Ok(path) = syn::parse_str::<Path>(name) else {
        return false;
    };

    let Some(segment) = path.segments.last() else {
        return false;
    };

    segment
        .ident
        .to_string()
        .chars()
        .next()
        .is_some_and(char::is_uppercase)
}

pub(super) fn expand_component(
    element: &RsxElement,
    children: Option<TokenStream>,
) -> syn::Result<TokenStream> {
    let name_span = element.name().span();
    let component = parse_component_path(element)?;
    let props = parse_component_props(element)?;

    let mut builder = quote_spanned! { name_span =>
        <#component as ::inkpaper_ui::Component>::builder()
    };

    for prop in props {
        let name = &prop.name;
        let value = match prop.value {
            ComponentPropValue::Expr(expr) => quote! { #expr },
            ComponentPropValue::BoolTrue(span) => quote_spanned! { span => true },
            ComponentPropValue::Shorthand(ident) => quote! { #ident },
        };
        builder = quote! { #builder.#name(#value) };
    }

    let component = quote_spanned! { name_span => #builder.build() };

    match children {
        Some(children) => {
            Ok(quote! { ::inkpaper_ui::ComponentChildren::with_children(#component, #children) })
        }
        None => Ok(component),
    }
}

fn parse_component_path(element: &RsxElement) -> syn::Result<Path> {
    let name = element.name().to_string();
    let span = element.name().span();

    let mut path = syn::parse_str::<Path>(&name).map_err(|error| {
        syn::Error::new_spanned(
            element,
            format!("invalid custom component path `{name}`: {error}"),
        )
    })?;

    for segment in &mut path.segments {
        segment.ident.set_span(span);
    }

    Ok(path)
}
