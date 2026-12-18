use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Attribute, Field, Fields, GenericParam, Ident, ItemStruct, Type};

struct PropField<'a> {
    ident: &'a Ident,
    storage_ident: Ident,
    ty: &'a Type,
    state_param: Ident,
}

pub(crate) fn expand_component(input: TokenStream) -> syn::Result<TokenStream> {
    let component = syn::parse2::<ItemStruct>(input)?;

    let ident = &component.ident;
    let visibility = &component.vis;
    let generics = &component.generics;

    let props_ident = format_ident!("{}Props", ident, span = ident.span());
    let builder_ident = format_ident!("__{}Builder", ident, span = ident.span());
    let props_mod = format_ident!("__{}_props", ident, span = ident.span());

    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let (prop_fields, is_unit) = match &component.fields {
        Fields::Named(fields) => {
            let mut prop_fields = Vec::with_capacity(fields.named.len());

            for (index, field) in fields.named.iter().enumerate() {
                validate_field(field)?;

                let field_ident = field
                    .ident
                    .as_ref()
                    .expect("named component field must have an identifier");

                prop_fields.push(PropField {
                    ident: field_ident,
                    storage_ident: format_ident!("__inkpaper_prop_{index}"),
                    ty: &field.ty,
                    state_param: format_ident!("__InkPaperProp{index}"),
                });
            }

            (prop_fields, false)
        }
        Fields::Unit => (Vec::new(), true),
        Fields::Unnamed(_) => {
            return Err(syn::Error::new_spanned(
                &component.fields,
                "`#[component]` supports named-field structs and unit structs only",
            ));
        }
    };

    let legacy_props = expand_legacy_props(&component, &props_ident, is_unit);

    let (base_params, base_args) = split_base_generics(&generics.params);

    let field_idents: Vec<&Ident> = prop_fields.iter().map(|field| field.ident).collect();
    let storage_idents: Vec<&Ident> = prop_fields
        .iter()
        .map(|field| &field.storage_ident)
        .collect();
    let state_params: Vec<&Ident> = prop_fields.iter().map(|field| &field.state_param).collect();

    let props_mod_item = if prop_fields.is_empty() {
        TokenStream::new()
    } else {
        quote! {
            #[doc(hidden)]
            #[allow(non_snake_case, non_camel_case_types, dead_code)]
            #visibility mod #props_mod {
                #( pub struct #field_idents; )*
            }
        }
    };

    let builder_struct_generics = angle_brackets(
        base_params
            .iter()
            .cloned()
            .chain(state_params.iter().map(|param| quote! { #param })),
    );

    let builder_fields = prop_fields.iter().map(|field| {
        let storage_ident = &field.storage_ident;
        let state_param = &field.state_param;
        quote! { #storage_ident: #state_param }
    });

    let setter_impls = prop_fields.iter().enumerate().map(|(index, field)| {
        let field_ident = field.ident;
        let field_ty = field.ty;

        let setter_impl_generics = angle_brackets(base_params.iter().cloned().chain(
            prop_fields.iter().enumerate().filter_map(|(i, other)| {
                if i == index {
                    None
                } else {
                    let param = &other.state_param;
                    Some(quote! { #param })
                }
            }),
        ));

        let setter_self_args = angle_brackets(base_args.iter().cloned().chain(
            prop_fields.iter().enumerate().map(|(i, other)| {
                if i == index {
                    quote! { ::inkpaper_ui::PropUnset }
                } else {
                    let param = &other.state_param;
                    quote! { #param }
                }
            }),
        ));

        let setter_ret_args = angle_brackets(base_args.iter().cloned().chain(
            prop_fields.iter().enumerate().map(|(i, other)| {
                if i == index {
                    quote! { ::inkpaper_ui::PropSet<#field_ty> }
                } else {
                    let param = &other.state_param;
                    quote! { #param }
                }
            }),
        ));

        let setter_inits = prop_fields.iter().enumerate().map(|(i, other)| {
            let other_storage = &other.storage_ident;
            if i == index {
                quote! { #other_storage: ::inkpaper_ui::PropSet(value) }
            } else {
                quote! { #other_storage: self.#other_storage }
            }
        });

        quote! {
            #[allow(dead_code)]
            impl #setter_impl_generics #builder_ident #setter_self_args #where_clause {
                #[inline(always)]
                pub fn #field_ident(self, value: #field_ty) -> #builder_ident #setter_ret_args {
                    #builder_ident {
                        __marker: self.__marker,
                        #( #setter_inits, )*
                    }
                }
            }
        }
    });

    let build_self_args = angle_brackets(
        base_args
            .iter()
            .cloned()
            .chain(state_params.iter().map(|param| quote! { #param })),
    );

    let build_where = if prop_fields.is_empty() {
        TokenStream::new()
    } else {
        let bounds = prop_fields.iter().map(|field| {
            let state_param = &field.state_param;
            let field_ident = field.ident;
            let field_ty = field.ty;
            quote! {
                #state_param: ::inkpaper_ui::PropProvided<
                    #ident #ty_generics,
                    #props_mod::#field_ident,
                    Value = #field_ty,
                >
            }
        });

        quote! { where #( #bounds, )* }
    };

    let build_body = if is_unit {
        quote! { #ident }
    } else {
        let assignments = prop_fields.iter().map(|field| {
            let field_ident = field.ident;
            let storage_ident = &field.storage_ident;
            quote! {
                #field_ident: ::inkpaper_ui::PropProvided::<
                    #ident #ty_generics,
                    #props_mod::#field_ident,
                >::into_prop_value(self.#storage_ident)
            }
        });

        quote! {
            #ident {
                #( #assignments, )*
            }
        }
    };

    let initial_builder_args = angle_brackets(
        base_args
            .iter()
            .cloned()
            .chain(prop_fields.iter().map(|_| quote! { ::inkpaper_ui::PropUnset })),
    );

    Ok(quote! {
        #component

        #legacy_props

        #props_mod_item

        #[doc(hidden)]
        #[allow(non_camel_case_types, dead_code)]
        #visibility struct #builder_ident #builder_struct_generics #where_clause {
            __marker: ::core::marker::PhantomData<fn() -> #ident #ty_generics>,
            #( #builder_fields, )*
        }

        #( #setter_impls )*

        #[allow(dead_code)]
        impl #builder_struct_generics #builder_ident #build_self_args #where_clause {
            #[inline(always)]
            pub fn build(self) -> #ident #ty_generics
            #build_where
            {
                #build_body
            }
        }

        #[allow(clippy::type_complexity)]
        impl #impl_generics ::inkpaper_ui::Component for #ident #ty_generics #where_clause {
            type Builder = #builder_ident #initial_builder_args;

            #[inline(always)]
            fn builder() -> Self::Builder {
                #builder_ident {
                    __marker: ::core::marker::PhantomData,
                    #( #storage_idents: ::inkpaper_ui::PropUnset, )*
                }
            }
        }
    })
}

fn validate_field(field: &Field) -> syn::Result<()> {
    if let Some(attr) = field
        .attrs
        .iter()
        .find(|attr| attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr"))
    {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[cfg]` and `#[cfg_attr]` are not supported on `#[component]` fields",
        ));
    }

    if let Some(ident) = &field.ident
        && ident == "build"
    {
        return Err(syn::Error::new_spanned(
            ident,
            "component prop cannot be named `build`",
        ));
    }

    Ok(())
}

fn split_base_generics(
    params: &syn::punctuated::Punctuated<GenericParam, syn::Token![,]>,
) -> (Vec<TokenStream>, Vec<TokenStream>) {
    let mut param_tokens = Vec::with_capacity(params.len());
    let mut arg_tokens = Vec::with_capacity(params.len());

    for param in params {
        match param {
            GenericParam::Lifetime(lifetime) => {
                let lt = &lifetime.lifetime;
                param_tokens.push(quote! { #lifetime });
                arg_tokens.push(quote! { #lt });
            }
            GenericParam::Type(ty) => {
                let mut stripped = ty.clone();
                stripped.default = None;
                let ident = &ty.ident;
                param_tokens.push(quote! { #stripped });
                arg_tokens.push(quote! { #ident });
            }
            GenericParam::Const(const_param) => {
                let mut stripped = const_param.clone();
                stripped.default = None;
                let ident = &const_param.ident;
                param_tokens.push(quote! { #stripped });
                arg_tokens.push(quote! { #ident });
            }
        }
    }

    (param_tokens, arg_tokens)
}

fn angle_brackets(items: impl IntoIterator<Item = TokenStream>) -> TokenStream {
    let items: Vec<TokenStream> = items.into_iter().collect();
    if items.is_empty() {
        TokenStream::new()
    } else {
        quote! { < #( #items ),* > }
    }
}

fn expand_legacy_props(
    component: &ItemStruct,
    props_ident: &Ident,
    is_unit: bool,
) -> TokenStream {
    let ident = &component.ident;
    let visibility = &component.vis;
    let generics = &component.generics;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let (props_fields, props_binding, construction) = if is_unit {
        (TokenStream::new(), quote! { _props }, quote! { Self })
    } else {
        let Fields::Named(fields) = &component.fields else {
            unreachable!();
        };

        let props_fields = fields.named.iter().map(|field| {
            let ident = field
                .ident
                .as_ref()
                .expect("named component field must have an identifier");
            let ty = &field.ty;
            let attrs = conditional_attributes(field);

            quote! {
                #( #attrs )*
                pub #ident: #ty,
            }
        });

        let assignments = fields.named.iter().map(|field| {
            let ident = field
                .ident
                .as_ref()
                .expect("named component field must have an identifier");
            let attrs = conditional_attributes(field);

            quote! {
                #( #attrs )*
                #ident: props.#ident,
            }
        });

        (
            quote! { #( #props_fields )* },
            quote! { props },
            quote! { Self { #( #assignments )* } },
        )
    };

    quote! {
        #[doc(hidden)]
        #visibility struct #props_ident #generics {
            #props_fields
        }

        impl #impl_generics ::core::convert::From<#props_ident #ty_generics> for #ident #ty_generics
        #where_clause
        {
            fn from(#props_binding: #props_ident #ty_generics) -> Self {
                #construction
            }
        }
    }
}

fn conditional_attributes(field: &Field) -> impl Iterator<Item = &Attribute> {
    field.attrs.iter().filter(|attribute| {
        attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr")
    })
}

#[cfg(test)]
mod tests {
    use quote::quote;
    use syn::Item;

    use super::expand_component;

    #[test]
    fn expands_named_component() {
        let output = expand_component(quote! {
            pub(crate) struct Row<'a> {
                label: &'a str,
                selected: bool,
            }
        })
        .expect("component should expand");

        let file: syn::File = syn::parse2(output).expect("expanded component should be valid Rust");

        assert!(file.items.iter().any(|item| matches!(
            item,
            Item::Struct(item) if item.ident == "__RowBuilder"
        )));
        assert!(file.items.iter().any(|item| matches!(
            item,
            Item::Mod(item) if item.ident == "__Row_props"
        )));
    }

    #[test]
    fn expands_unit_component() {
        let output = expand_component(quote! {
            pub(crate) struct LoadingIndicator;
        })
        .expect("unit component should expand");

        let file: syn::File = syn::parse2(output).expect("expanded component should be valid Rust");

        assert!(file.items.iter().any(|item| matches!(
            item,
            Item::Struct(item) if item.ident == "__LoadingIndicatorBuilder"
        )));
        assert!(!file.items.iter().any(|item| matches!(item, Item::Mod(_))));
    }

    #[test]
    fn preserves_component_generics_and_defaults() {
        let output = expand_component(quote! {
            pub struct Label<'a, T, const N: usize = 4>
            where
                T: Copy,
            {
                text: &'a str,
                value: T,
            }
        })
        .expect("generic component should expand");

        syn::parse2::<syn::File>(output).expect("expanded generic component should be valid Rust");
    }

    #[test]
    fn rejects_tuple_component() {
        let error = expand_component(quote! {
            struct Row(&'static str);
        })
        .expect_err("tuple component should be rejected");

        assert!(
            error
                .to_string()
                .contains("supports named-field structs and unit structs")
        );
    }

    #[test]
    fn rejects_build_prop_name() {
        let error = expand_component(quote! {
            struct Row {
                build: bool,
            }
        })
        .expect_err("prop named `build` should be rejected");

        assert!(
            error
                .to_string()
                .contains("component prop cannot be named `build`")
        );
    }
}
