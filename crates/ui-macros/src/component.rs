use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{
    Expr, Field, Fields, GenericArgument, GenericParam, Ident, ItemStruct, PathArguments, Token,
    Type, parse::ParseStream,
};

enum PropDefault {
    Trait,
    Expr(Box<Expr>),
    Optional,
}

#[derive(Default)]
struct PropOptions {
    default: Option<PropDefault>,
    into: bool,
}

struct PropField<'a> {
    ident: &'a Ident,
    storage_ident: Ident,
    ty: &'a Type,
    state_param: Option<Ident>,
    options: PropOptions,
}

pub(crate) fn expand_component(input: TokenStream) -> syn::Result<TokenStream> {
    let mut component = syn::parse2::<ItemStruct>(input)?;

    let mut prop_fields = Vec::new();
    let is_unit = match &mut component.fields {
        Fields::Named(fields) => {
            let mut required_index = 0usize;

            for (index, field) in fields.named.iter_mut().enumerate() {
                validate_field(field)?;
                let options = take_prop_options(field)?;

                let state_param = if options.default.is_none() {
                    let param = format_ident!("__InkPaperProp{required_index}");
                    required_index += 1;
                    Some(param)
                } else {
                    None
                };

                prop_fields.push((index, state_param, options));
            }

            false
        }
        Fields::Unit => true,
        Fields::Unnamed(_) => {
            return Err(syn::Error::new_spanned(
                &component.fields,
                "`#[component]` supports named-field structs and unit structs only",
            ));
        }
    };

    let ident = &component.ident;
    let visibility = &component.vis;
    let generics = &component.generics;

    let builder_ident = format_ident!("__{}Builder", ident, span = ident.span());
    let props_mod = format_ident!("__{}_props", ident, span = ident.span());

    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let prop_fields: Vec<PropField<'_>> = match &component.fields {
        Fields::Named(fields) => fields
            .named
            .iter()
            .zip(prop_fields)
            .map(|(field, (index, state_param, options))| {
                let field_ident = field
                    .ident
                    .as_ref()
                    .expect("named component field must have an identifier");

                PropField {
                    ident: field_ident,
                    storage_ident: format_ident!("__inkpaper_prop_{index}"),
                    ty: &field.ty,
                    state_param,
                    options,
                }
            })
            .collect(),
        Fields::Unit => Vec::new(),
        Fields::Unnamed(_) => unreachable!(),
    };

    let (base_params, base_args) = split_base_generics(&generics.params);

    let required_fields: Vec<&PropField<'_>> = prop_fields
        .iter()
        .filter(|field| field.state_param.is_some())
        .collect();
    let optional_fields: Vec<&PropField<'_>> = prop_fields
        .iter()
        .filter(|field| field.state_param.is_none())
        .collect();

    let required_idents: Vec<&Ident> = required_fields.iter().map(|field| field.ident).collect();
    let state_params: Vec<&Ident> = required_fields
        .iter()
        .map(|field| field.state_param.as_ref().unwrap())
        .collect();

    let props_mod_item = if required_fields.is_empty() {
        TokenStream::new()
    } else {
        quote! {
            #[doc(hidden)]
            #[allow(non_snake_case, non_camel_case_types, dead_code)]
            #visibility mod #props_mod {
                #( pub struct #required_idents; )*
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
        let field_ty = field.ty;

        match (&field.state_param, &field.options.default) {
            (Some(state_param), None) => quote! { #storage_ident: #state_param },
            (None, Some(PropDefault::Optional)) => quote! { #storage_ident: #field_ty },
            (None, Some(PropDefault::Trait | PropDefault::Expr(_))) => {
                quote! { #storage_ident: ::core::option::Option<#field_ty> }
            }
            _ => unreachable!(),
        }
    });

    let required_setter_impls = required_fields.iter().enumerate().map(|(req_index, field)| {
        let field_ident = field.ident;
        let field_ty = field.ty;
        let target_storage = &field.storage_ident;

        let setter_impl_generics = angle_brackets(base_params.iter().cloned().chain(
            required_fields
                .iter()
                .enumerate()
                .filter_map(|(i, other)| {
                    if i == req_index {
                        None
                    } else {
                        let param = other.state_param.as_ref().unwrap();
                        Some(quote! { #param })
                    }
                }),
        ));

        let setter_self_args = angle_brackets(base_args.iter().cloned().chain(
            required_fields.iter().enumerate().map(|(i, other)| {
                if i == req_index {
                    quote! { ::inkpaper_ui::PropUnset }
                } else {
                    let param = other.state_param.as_ref().unwrap();
                    quote! { #param }
                }
            }),
        ));

        let setter_ret_args = angle_brackets(base_args.iter().cloned().chain(
            required_fields.iter().enumerate().map(|(i, other)| {
                if i == req_index {
                    quote! { ::inkpaper_ui::PropSet<#field_ty> }
                } else {
                    let param = other.state_param.as_ref().unwrap();
                    quote! { #param }
                }
            }),
        ));

        let (param_ty, converted_value) = if field.options.into {
            (
                quote! { impl ::core::convert::Into<#field_ty> },
                quote! { ::core::convert::Into::into(value) },
            )
        } else {
            (quote! { #field_ty }, quote! { value })
        };

        let setter_inits = prop_fields.iter().map(|other| {
            let other_storage = &other.storage_ident;
            if other_storage == target_storage {
                quote! { #other_storage: ::inkpaper_ui::PropSet(#converted_value) }
            } else {
                quote! { #other_storage: self.#other_storage }
            }
        });

        quote! {
            #[allow(dead_code)]
            impl #setter_impl_generics #builder_ident #setter_self_args #where_clause {
                #[inline(always)]
                pub fn #field_ident(self, value: #param_ty) -> #builder_ident #setter_ret_args {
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

    let optional_setter_methods = optional_fields.iter().map(|field| {
        let field_ident = field.ident;
        let field_ty = field.ty;
        let storage_ident = &field.storage_ident;

        let (param_ty, converted_value) = if field.options.into {
            (
                quote! { impl ::core::convert::Into<#field_ty> },
                quote! { ::core::convert::Into::into(value) },
            )
        } else {
            (quote! { #field_ty }, quote! { value })
        };

        let store = match field.options.default {
            Some(PropDefault::Optional) => quote! { #converted_value },
            Some(PropDefault::Trait | PropDefault::Expr(_)) => {
                quote! { ::core::option::Option::Some(#converted_value) }
            }
            None => unreachable!(),
        };

        quote! {
            #[inline(always)]
            pub fn #field_ident(mut self, value: #param_ty) -> Self {
                self.#storage_ident = #store;
                self
            }
        }
    });

    let build_where = if required_fields.is_empty() {
        TokenStream::new()
    } else {
        let bounds = required_fields.iter().map(|field| {
            let state_param = field.state_param.as_ref().unwrap();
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

            match &field.options.default {
                None => quote! {
                    #field_ident: ::inkpaper_ui::PropProvided::<
                        #ident #ty_generics,
                        #props_mod::#field_ident,
                    >::into_prop_value(self.#storage_ident)
                },
                Some(PropDefault::Optional) => quote! {
                    #field_ident: self.#storage_ident
                },
                Some(PropDefault::Trait) => quote! {
                    #field_ident: match self.#storage_ident {
                        ::core::option::Option::Some(value) => value,
                        ::core::option::Option::None => ::core::default::Default::default(),
                    }
                },
                Some(PropDefault::Expr(expr)) => {
                    let fallback = if field.options.into {
                        quote! { ::core::convert::Into::into(#expr) }
                    } else {
                        quote! { #expr }
                    };

                    quote! {
                        #field_ident: match self.#storage_ident {
                            ::core::option::Option::Some(value) => value,
                            ::core::option::Option::None => #fallback,
                        }
                    }
                }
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
            .chain(required_fields.iter().map(|_| quote! { ::inkpaper_ui::PropUnset })),
    );

    let initial_field_values = prop_fields.iter().map(|field| {
        let storage_ident = &field.storage_ident;
        if field.state_param.is_some() {
            quote! { #storage_ident: ::inkpaper_ui::PropUnset }
        } else {
            quote! { #storage_ident: ::core::option::Option::None }
        }
    });

    Ok(quote! {
        #component

        #props_mod_item

        #[doc(hidden)]
        #[allow(non_camel_case_types, dead_code)]
        #visibility struct #builder_ident #builder_struct_generics #where_clause {
            __marker: ::core::marker::PhantomData<fn() -> #ident #ty_generics>,
            #( #builder_fields, )*
        }

        #( #required_setter_impls )*

        #[allow(dead_code)]
        impl #builder_struct_generics #builder_ident #build_self_args #where_clause {
            #( #optional_setter_methods )*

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
                    #( #initial_field_values, )*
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

fn take_prop_options(field: &mut Field) -> syn::Result<PropOptions> {
    let mut options = PropOptions::default();
    let mut prop_attrs = Vec::new();

    field.attrs.retain(|attr| {
        if attr.path().is_ident("prop") {
            prop_attrs.push(attr.clone());
            false
        } else {
            true
        }
    });

    for attr in &prop_attrs {
        let mut saw_option = false;

        attr.parse_args_with(|input: ParseStream<'_>| {
            while !input.is_empty() {
                saw_option = true;
                let key: Ident = input.parse()?;

                match key.to_string().as_str() {
                    "default" => {
                        if matches!(options.default, Some(PropDefault::Optional)) {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "`optional` cannot be combined with `default`",
                            ));
                        }
                        if options.default.is_some() {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "duplicate `default` option in `#[prop]`",
                            ));
                        }

                        if input.peek(Token![=]) {
                            let _: Token![=] = input.parse()?;
                            let expr: Expr = input.parse()?;
                            options.default = Some(PropDefault::Expr(Box::new(expr)));
                        } else {
                            options.default = Some(PropDefault::Trait);
                        }
                    }
                    "into" => {
                        if matches!(options.default, Some(PropDefault::Optional)) {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "`optional` already implies `into`",
                            ));
                        }
                        if options.into {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "duplicate `into` option in `#[prop]`",
                            ));
                        }
                        if input.peek(Token![=]) {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "`into` does not take a value",
                            ));
                        }

                        options.into = true;
                    }
                    "optional" => {
                        if matches!(options.default, Some(PropDefault::Optional)) {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "duplicate `optional` option in `#[prop]`",
                            ));
                        }
                        if options.default.is_some() {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "`optional` cannot be combined with `default`",
                            ));
                        }
                        if options.into {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "`optional` already implies `into`",
                            ));
                        }
                        if input.peek(Token![=]) {
                            return Err(syn::Error::new_spanned(
                                &key,
                                "`optional` does not take a value",
                            ));
                        }
                        if !is_option_type(&field.ty) {
                            return Err(syn::Error::new_spanned(
                                &field.ty,
                                "`#[prop(optional)]` requires an `Option<T>` field",
                            ));
                        }

                        options.default = Some(PropDefault::Optional);
                        options.into = true;
                    }
                    other => {
                        return Err(syn::Error::new_spanned(
                            &key,
                            format!(
                                "unknown `#[prop]` option `{other}`; expected `default`, `into`, or `optional`"
                            ),
                        ));
                    }
                }

                if input.is_empty() {
                    break;
                }

                let _: Token![,] = input.parse()?;
            }

            Ok(())
        })?;

        if !saw_option {
            return Err(syn::Error::new_spanned(
                attr,
                "`#[prop(...)]` requires at least one option (`default`, `into`, or `optional`)",
            ));
        }
    }

    Ok(options)
}

fn is_option_type(ty: &Type) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };

    if type_path.qself.is_some() {
        return false;
    }

    let Some(segment) = type_path.path.segments.last() else {
        return false;
    };

    if segment.ident != "Option" {
        return false;
    }

    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return false;
    };

    args.args.len() == 1 && matches!(args.args.first(), Some(GenericArgument::Type(_)))
}

fn split_base_generics(
    params: &syn::punctuated::Punctuated<GenericParam, Token![,]>,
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

#[cfg(test)]
mod tests {
    use quote::quote;
    use syn::{Fields, Item};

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
    fn strips_prop_attributes_from_emitted_struct() {
        let output = expand_component(quote! {
            pub struct Row<'a> {
                #[prop(into)]
                label: TextContent<'a>,
                #[prop(default)]
                selected: bool,
                #[prop(default = 1)]
                depth: u8,
                #[prop(optional)]
                hint: Option<&'a str>,
            }
        })
        .expect("prop options should expand");

        let file: syn::File = syn::parse2(output).expect("expanded component should be valid Rust");

        let Item::Struct(emitted) = &file.items[0] else {
            panic!("first item should be the component struct");
        };

        let Fields::Named(fields) = &emitted.fields else {
            panic!("component should retain named fields");
        };

        for field in &fields.named {
            assert!(
                !field.attrs.iter().any(|attr| attr.path().is_ident("prop")),
                "#[prop] must be stripped from emitted struct"
            );
        }
    }

    #[test]
    fn omits_props_module_when_all_fields_have_defaults() {
        let output = expand_component(quote! {
            struct Badge {
                #[prop(default)]
                count: usize,
                #[prop(optional)]
                label: Option<&'static str>,
            }
        })
        .expect("all-default component should expand");

        let file: syn::File = syn::parse2(output).expect("expanded component should be valid Rust");

        assert!(!file.items.iter().any(|item| matches!(item, Item::Mod(_))));
    }

    #[test]
    fn rejects_optional_on_non_option_field() {
        let error = expand_component(quote! {
            struct Row {
                #[prop(optional)]
                selected: bool,
            }
        })
        .expect_err("optional on bool should fail");

        assert!(
            error
                .to_string()
                .contains("requires an `Option<T>` field")
        );
    }

    #[test]
    fn rejects_conflicting_prop_options() {
        let error = expand_component(quote! {
            struct Row {
                #[prop(optional, default)]
                hint: Option<&'static str>,
            }
        })
        .expect_err("optional + default should fail");

        assert!(
            error
                .to_string()
                .contains("`optional` cannot be combined with `default`")
        );

        let error = expand_component(quote! {
            struct Row {
                #[prop(optional, into)]
                hint: Option<&'static str>,
            }
        })
        .expect_err("optional + into should fail");

        assert!(
            error
                .to_string()
                .contains("`optional` already implies `into`")
        );
    }

    #[test]
    fn rejects_unknown_and_empty_prop_options() {
        let error = expand_component(quote! {
            struct Row {
                #[prop()]
                label: &'static str,
            }
        })
        .expect_err("empty prop attribute should fail");

        assert!(error.to_string().contains("requires at least one option"));

        let error = expand_component(quote! {
            struct Row {
                #[prop(magic)]
                label: &'static str,
            }
        })
        .expect_err("unknown prop option should fail");

        assert!(error.to_string().contains("unknown `#[prop]` option `magic`"));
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
