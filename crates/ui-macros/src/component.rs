use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{
    Attribute, Expr, Field, Fields, FieldsNamed, FnArg, GenericArgument, GenericParam, Ident, Item,
    ItemFn, ItemStruct, Lifetime, LifetimeParam, Pat, PathArguments, ReturnType, Token, Type,
    TypeParam, TypeParamBound, Visibility, WhereClause, WherePredicate, parse::ParseStream,
    punctuated::Punctuated,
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

struct ChildrenSpec {
    required: bool,
    type_param: Ident,
    bounds: Vec<TypeParamBound>,
}

enum FieldKind {
    Required { state_param: Ident, into: bool },
    Optional { default: PropDefault, into: bool },
    Children { state_param: Ident, required: bool },
}

struct ComponentField<'a> {
    ident: &'a Ident,
    storage_ident: Ident,
    ty: &'a Type,
    kind: FieldKind,
}

pub(crate) fn expand_component(input: TokenStream) -> syn::Result<TokenStream> {
    let item = syn::parse2::<Item>(input)?;

    match item {
        Item::Struct(component) => expand_struct_component(component),
        Item::Fn(func) => expand_fn_component(func),
        other => Err(syn::Error::new_spanned(
            other,
            "`#[component]` can only be applied to a struct or function",
        )),
    }
}

fn expand_fn_component(func: ItemFn) -> syn::Result<TokenStream> {
    if let Some(asyncness) = &func.sig.asyncness {
        return Err(syn::Error::new_spanned(
            asyncness,
            "`#[component]` functions cannot be `async`",
        ));
    }
    if !matches!(func.sig.safety, syn::Safety::Default) {
        return Err(syn::Error::new_spanned(
            &func.sig.safety,
            "`#[component]` functions cannot declare `unsafe` or `safe`",
        ));
    }
    if let Some(constness) = &func.sig.constness {
        return Err(syn::Error::new_spanned(
            constness,
            "`#[component]` functions cannot be `const`",
        ));
    }
    if let Some(abi) = &func.sig.abi {
        return Err(syn::Error::new_spanned(
            abi,
            "`#[component]` functions cannot declare an ABI",
        ));
    }
    if let Some(variadic) = &func.sig.variadic {
        return Err(syn::Error::new_spanned(
            variadic,
            "`#[component]` functions cannot be variadic",
        ));
    }

    let ident = &func.sig.ident;
    if !ident.to_string().chars().next().is_some_and(char::is_uppercase) {
        return Err(syn::Error::new_spanned(
            ident,
            "`#[component]` function names must start with an uppercase letter",
        ));
    }

    let ret_ty = match &func.sig.output {
        ReturnType::Type(_, ty) => ty.as_ref(),
        ReturnType::Default => {
            return Err(syn::Error::new_spanned(
                &func.sig,
                "`#[component]` function must return `impl IntoElement` (or a type implementing `IntoElement`)",
            ));
        }
    };

    let mut generated_lifetimes: Vec<Lifetime> = Vec::new();
    let mut generated_type_params: Vec<TypeParam> = Vec::new();
    let mut named_fields: Punctuated<Field, Token![,]> = Punctuated::new();
    let mut bindings: Vec<TokenStream> = Vec::new();
    let mut cx_param: Option<(Option<Token![mut]>, Ident, Type)> = None;

    for input in func.sig.inputs {
        let FnArg::Typed(mut pat_type) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "`#[component]` functions cannot take `self`",
            ));
        };

        let has_cx = take_cx_attr(&mut pat_type.attrs)?;
        let has_children = pat_type
            .attrs
            .iter()
            .any(|attr| attr.path().is_ident("children"));
        let has_prop = pat_type
            .attrs
            .iter()
            .any(|attr| attr.path().is_ident("prop"));

        let Pat::Ident(pat_ident) = *pat_type.pat else {
            return Err(syn::Error::new_spanned(
                pat_type.pat,
                "`#[component]` function parameters must be simple identifiers",
            ));
        };

        if pat_ident.by_ref.is_some() || pat_ident.subpat.is_some() {
            return Err(syn::Error::new_spanned(
                pat_ident,
                "`#[component]` function parameters must be simple identifiers",
            ));
        }

        if has_cx {
            if has_children || has_prop {
                return Err(syn::Error::new_spanned(
                    &pat_ident,
                    "`#[cx]` cannot be combined with `#[prop(...)]` or `#[children]`",
                ));
            }
            if cx_param.is_some() {
                return Err(syn::Error::new_spanned(
                    &pat_ident,
                    "a `#[component]` function can have at most one `#[cx]` parameter",
                ));
            }

            cx_param = Some((pat_ident.mutability, pat_ident.ident, *pat_type.ty));
            continue;
        }

        let mut field_ty = *pat_type.ty;
        if let Type::ImplTrait(impl_trait) = field_ty {
            if !has_children {
                return Err(syn::Error::new_spanned(
                    impl_trait,
                    "`impl Trait` is only supported on `#[children]` parameters; use `#[prop(into)]` for `Into<T>` conversions",
                ));
            }

            let param_ident = format_ident!("__InkPaperChildrenParam");
            let bounds = impl_trait.bounds;
            generated_type_params.push(syn::parse_quote!(
                #param_ident: #bounds = ::inkpaper_ui::NoChildren
            ));
            field_ty = syn::parse_quote!(#param_ident);
        } else {
            replace_elided_lifetimes(&mut field_ty, &mut generated_lifetimes);
        }

        let field_ident = pat_ident.ident;
        let binding = if let Some(mutability) = pat_ident.mutability {
            quote! { #mutability #field_ident }
        } else {
            quote! { #field_ident }
        };
        bindings.push(binding);

        named_fields.push(Field {
            attrs: pat_type.attrs,
            vis: Visibility::Inherited,
            modifiers: Default::default(),
            ident: Some(field_ident),
            colon_token: Some(Default::default()),
            ty: field_ty,
            default: None,
        });
    }

    let mut struct_generics = func.sig.generics.clone();
    if !generated_lifetimes.is_empty() {
        let mut new_params: Punctuated<GenericParam, Token![,]> = Punctuated::new();
        for param in struct_generics.params.iter() {
            if matches!(param, GenericParam::Lifetime(_)) {
                new_params.push(param.clone());
            }
        }
        for lt in &generated_lifetimes {
            new_params.push(GenericParam::Lifetime(LifetimeParam::new(lt.clone())));
        }
        for param in struct_generics.params.iter() {
            if !matches!(param, GenericParam::Lifetime(_)) {
                new_params.push(param.clone());
            }
        }
        struct_generics.params = new_params;
    }
    for type_param in generated_type_params {
        struct_generics.params.push(GenericParam::Type(type_param));
    }

    let (render_impl_generics, render_ty_generics, render_where_clause) =
        struct_generics.split_for_impl();

    let impl_attrs: Vec<&Attribute> = func
        .attrs
        .iter()
        .filter(|attr| {
            attr.path().is_ident("allow")
                || attr.path().is_ident("expect")
                || attr.path().is_ident("cfg")
        })
        .collect();

    let (fields, semi_token) = if named_fields.is_empty() {
        (Fields::Unit, Some(Default::default()))
    } else {
        (
            Fields::Named(FieldsNamed {
                brace_token: Default::default(),
                named: named_fields,
            }),
            None,
        )
    };

    let item_struct = ItemStruct {
        attrs: func.attrs.clone(),
        vis: func.vis.clone(),
        struct_token: Default::default(),
        ident: ident.clone(),
        generics: struct_generics.clone(),
        fields,
        semi_token,
    };

    let expanded_struct = expand_struct_component(item_struct)?;

    let cx_binding = match cx_param {
        Some((mutability, cx_ident, cx_ty)) => quote! { #mutability #cx_ident: #cx_ty },
        None => quote! { _: &::inkpaper_ui::AppContext<'_> },
    };

    let destructure = if bindings.is_empty() {
        TokenStream::new()
    } else {
        quote! { let Self { #( #bindings, )* } = self; }
    };

    let stmts = &func.block.stmts;

    Ok(quote! {
        #expanded_struct

        #( #impl_attrs )*
        impl #render_impl_generics ::inkpaper_ui::RenderOnce for #ident #render_ty_generics
        #render_where_clause
        {
            fn render(self, #cx_binding) -> #ret_ty {
                #destructure
                #( #stmts )*
            }
        }
    })
}

fn take_cx_attr(attrs: &mut Vec<Attribute>) -> syn::Result<bool> {
    let mut cx_attrs = Vec::new();

    attrs.retain(|attr| {
        if attr.path().is_ident("cx") {
            cx_attrs.push(attr.clone());
            false
        } else {
            true
        }
    });

    if cx_attrs.is_empty() {
        return Ok(false);
    }

    if cx_attrs.len() > 1 {
        return Err(syn::Error::new_spanned(
            &cx_attrs[1],
            "duplicate `#[cx]` attribute",
        ));
    }

    if !matches!(cx_attrs[0].meta, syn::Meta::Path(_)) {
        return Err(syn::Error::new_spanned(
            &cx_attrs[0],
            "`#[cx]` does not take arguments",
        ));
    }

    Ok(true)
}

fn next_elided_lifetime(lifetimes: &mut Vec<Lifetime>) -> Lifetime {
    let name = format!("'__inkpaper_lt_{}", lifetimes.len());
    let lifetime = Lifetime::new(&name, Span::call_site());
    lifetimes.push(lifetime.clone());
    lifetime
}

fn replace_elided_lifetimes(ty: &mut Type, lifetimes: &mut Vec<Lifetime>) {
    match ty {
        Type::Reference(ty_ref) => {
            let needs_lifetime = ty_ref
                .lifetime
                .as_ref()
                .is_none_or(|lt| lt.ident == "_");
            if needs_lifetime {
                ty_ref.lifetime = Some(next_elided_lifetime(lifetimes));
            }
            replace_elided_lifetimes(&mut ty_ref.elem, lifetimes);
        }
        Type::Path(ty_path) => {
            if let Some(qself) = &mut ty_path.qself {
                replace_elided_lifetimes(&mut qself.ty, lifetimes);
            }
            for segment in &mut ty_path.path.segments {
                match &mut segment.arguments {
                    PathArguments::AngleBracketed(args) => {
                        for arg in &mut args.args {
                            match arg {
                                GenericArgument::Lifetime(lt) if lt.ident == "_" => {
                                    *lt = next_elided_lifetime(lifetimes);
                                }
                                GenericArgument::Type(inner) => {
                                    replace_elided_lifetimes(inner, lifetimes);
                                }
                                GenericArgument::AssocType(assoc) => {
                                    replace_elided_lifetimes(&mut assoc.ty, lifetimes);
                                }
                                _ => {}
                            }
                        }
                    }
                    PathArguments::Parenthesized(args) => {
                        for input in &mut args.inputs {
                            replace_elided_lifetimes(&mut input.ty, lifetimes);
                        }
                        if let ReturnType::Type(_, out) = &mut args.output {
                            replace_elided_lifetimes(out, lifetimes);
                        }
                    }
                    PathArguments::None => {}
                }
            }
        }
        Type::Slice(slice) => replace_elided_lifetimes(&mut slice.elem, lifetimes),
        Type::Array(array) => replace_elided_lifetimes(&mut array.elem, lifetimes),
        Type::Tuple(tuple) => {
            for elem in &mut tuple.elems {
                replace_elided_lifetimes(elem, lifetimes);
            }
        }
        Type::Paren(paren) => replace_elided_lifetimes(&mut paren.elem, lifetimes),
        Type::Group(group) => replace_elided_lifetimes(&mut group.elem, lifetimes),
        Type::Ptr(ptr) => replace_elided_lifetimes(&mut ptr.elem, lifetimes),
        _ => {}
    }
}

fn expand_struct_component(mut component: ItemStruct) -> syn::Result<TokenStream> {

    let type_param_bounds_map: Vec<(Ident, Vec<TypeParamBound>)> = component
        .generics
        .params
        .iter()
        .filter_map(|param| match param {
            GenericParam::Type(ty) => {
                Some((ty.ident.clone(), ty.bounds.iter().cloned().collect()))
            }
            _ => None,
        })
        .collect();

    let mut parsed_fields = Vec::new();
    let mut children_spec: Option<ChildrenSpec> = None;

    let is_unit = match &mut component.fields {
        Fields::Named(fields) => {
            let mut required_index = 0usize;

            for (index, field) in fields.named.iter_mut().enumerate() {
                validate_field(field)?;

                let children_attr = take_children_attr(field)?;
                let prop_options = take_prop_options(field)?;

                let kind = if let Some(required) = children_attr {
                    if prop_options.is_some() {
                        return Err(syn::Error::new_spanned(
                            field,
                            "`#[children]` cannot be combined with `#[prop(...)]`",
                        ));
                    }

                    if children_spec.is_some() {
                        return Err(syn::Error::new_spanned(
                            field,
                            "a component can have at most one `#[children]` field",
                        ));
                    }

                    let Some(type_param) =
                        matching_type_param(&field.ty, &type_param_bounds_map)
                    else {
                        return Err(syn::Error::new_spanned(
                            &field.ty,
                            "`#[children]` field type must be a generic type parameter of the component (e.g. `struct Card<C = NoChildren>`)",
                        ));
                    };

                    children_spec = Some(ChildrenSpec {
                        required,
                        type_param: type_param.0.clone(),
                        bounds: type_param.1.clone(),
                    });

                    FieldKind::Children {
                        state_param: format_ident!("__InkPaperChildren"),
                        required,
                    }
                } else {
                    let options = prop_options.unwrap_or_default();
                    match options.default {
                        None => {
                            let state_param = format_ident!("__InkPaperProp{required_index}");
                            required_index += 1;
                            FieldKind::Required {
                                state_param,
                                into: options.into,
                            }
                        }
                        Some(default) => FieldKind::Optional {
                            default,
                            into: options.into,
                        },
                    }
                };

                parsed_fields.push((index, kind));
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

    let (builder_where_clause, extra_children_where_bounds) = split_where_clause(
        component.generics.where_clause.as_ref(),
        children_spec.as_ref().map(|spec| &spec.type_param),
    );

    if let Some(spec) = &mut children_spec {
        spec.bounds.extend(extra_children_where_bounds);
        ensure_children_param_default(&mut component.generics.params, &spec.type_param)?;
    }

    let ident = &component.ident;
    let visibility = &component.vis;
    let generics = &component.generics;

    let builder_ident = format_ident!("__{}Builder", ident, span = ident.span());
    let props_mod = format_ident!("__{}_props", ident, span = ident.span());
    let component_marker_mod = format_ident!("__{}_component", ident, span = ident.span());

    let fields: Vec<ComponentField<'_>> = match &component.fields {
        Fields::Named(named) => named
            .named
            .iter()
            .zip(parsed_fields)
            .map(|(field, (index, kind))| {
                let field_ident = field
                    .ident
                    .as_ref()
                    .expect("named component field must have an identifier");

                ComponentField {
                    ident: field_ident,
                    storage_ident: format_ident!("__inkpaper_prop_{index}"),
                    ty: &field.ty,
                    kind,
                }
            })
            .collect(),
        Fields::Unit => Vec::new(),
        Fields::Unnamed(_) => unreachable!(),
    };

    let children_param = children_spec.as_ref().map(|spec| &spec.type_param);
    let (base_params, base_args) = split_base_generics(&generics.params, children_param);

    let component_no_children_args = component_ty_args(
        &generics.params,
        children_param,
        Some(quote! { ::inkpaper_ui::NoChildren }),
    );
    let component_no_children_ty = quote! { #ident #component_no_children_args };

    let required_fields: Vec<&ComponentField<'_>> = fields
        .iter()
        .filter(|field| matches!(field.kind, FieldKind::Required { .. }))
        .collect();
    let optional_fields: Vec<&ComponentField<'_>> = fields
        .iter()
        .filter(|field| matches!(field.kind, FieldKind::Optional { .. }))
        .collect();
    let children_field: Option<&ComponentField<'_>> = fields
        .iter()
        .find(|field| matches!(field.kind, FieldKind::Children { .. }));

    let required_idents: Vec<&Ident> = required_fields.iter().map(|field| field.ident).collect();
    let required_state_params: Vec<&Ident> = required_fields
        .iter()
        .map(|field| match &field.kind {
            FieldKind::Required { state_param, .. } => state_param,
            _ => unreachable!(),
        })
        .collect();
    let children_state_param: Option<&Ident> = children_field.map(|field| match &field.kind {
        FieldKind::Children { state_param, .. } => state_param,
        _ => unreachable!(),
    });

    let all_state_params: Vec<&Ident> = required_state_params
        .iter()
        .copied()
        .chain(children_state_param)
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

    let component_marker_item = if children_spec.as_ref().is_some_and(|spec| spec.required) {
        quote! {
            #[doc(hidden)]
            #[allow(non_snake_case, non_camel_case_types, dead_code)]
            #visibility mod #component_marker_mod {
                pub struct #ident;
            }
        }
    } else {
        TokenStream::new()
    };

    let builder_struct_generics = angle_brackets(
        base_params
            .iter()
            .cloned()
            .chain(all_state_params.iter().map(|param| quote! { #param })),
    );

    let builder_fields = fields.iter().map(|field| {
        let storage_ident = &field.storage_ident;
        let field_ty = field.ty;

        match &field.kind {
            FieldKind::Required { state_param, .. } | FieldKind::Children { state_param, .. } => {
                quote! { #storage_ident: #state_param }
            }
            FieldKind::Optional {
                default: PropDefault::Optional,
                ..
            } => quote! { #storage_ident: #field_ty },
            FieldKind::Optional {
                default: PropDefault::Trait | PropDefault::Expr(_),
                ..
            } => quote! { #storage_ident: ::core::option::Option<#field_ty> },
        }
    });

    let required_setter_impls = required_fields.iter().enumerate().map(|(req_index, field)| {
        let field_ident = field.ident;
        let field_ty = field.ty;
        let target_storage = &field.storage_ident;
        let into = matches!(field.kind, FieldKind::Required { into: true, .. });

        let setter_impl_generics = angle_brackets(
            base_params
                .iter()
                .cloned()
                .chain(
                    required_state_params
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i != req_index)
                        .map(|(_, p)| quote! { #p }),
                )
                .chain(children_state_param.map(|p| quote! { #p })),
        );

        let setter_self_args = angle_brackets(
            base_args
                .iter()
                .cloned()
                .chain(required_state_params.iter().enumerate().map(|(i, p)| {
                    if i == req_index {
                        quote! { ::inkpaper_ui::PropUnset }
                    } else {
                        quote! { #p }
                    }
                }))
                .chain(children_state_param.map(|p| quote! { #p })),
        );

        let setter_ret_args = angle_brackets(
            base_args
                .iter()
                .cloned()
                .chain(required_state_params.iter().enumerate().map(|(i, p)| {
                    if i == req_index {
                        quote! { ::inkpaper_ui::PropSet<#field_ty> }
                    } else {
                        quote! { #p }
                    }
                }))
                .chain(children_state_param.map(|p| quote! { #p })),
        );

        let (param_ty, converted_value) = if into {
            (
                quote! { impl ::core::convert::Into<#field_ty> },
                quote! { ::core::convert::Into::into(value) },
            )
        } else {
            (quote! { #field_ty }, quote! { value })
        };

        let setter_inits = fields.iter().map(|other| {
            let other_storage = &other.storage_ident;
            if other_storage == target_storage {
                quote! { #other_storage: ::inkpaper_ui::PropSet(#converted_value) }
            } else {
                quote! { #other_storage: self.#other_storage }
            }
        });

        quote! {
            #[allow(dead_code)]
            impl #setter_impl_generics #builder_ident #setter_self_args #builder_where_clause {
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

    let children_impls = if let (Some(field), Some(spec)) = (children_field, &children_spec) {
        let field_ident = field.ident;
        let target_storage = &field.storage_ident;
        let extra_bounds = &spec.bounds;

        let setter_impl_generics = angle_brackets(
            base_params
                .iter()
                .cloned()
                .chain(required_state_params.iter().map(|p| quote! { #p })),
        );

        let self_args = angle_brackets(
            base_args
                .iter()
                .cloned()
                .chain(required_state_params.iter().map(|p| quote! { #p }))
                .chain(core::iter::once(quote! { ::inkpaper_ui::PropUnset })),
        );

        let ret_args = angle_brackets(
            base_args
                .iter()
                .cloned()
                .chain(required_state_params.iter().map(|p| quote! { #p }))
                .chain(core::iter::once(quote! { ::inkpaper_ui::PropSet<__InkPaperC> })),
        );

        let setter_inits = fields.iter().map(|other| {
            let other_storage = &other.storage_ident;
            if other_storage == target_storage {
                quote! { #other_storage: ::inkpaper_ui::PropSet(value) }
            } else {
                quote! { #other_storage: self.#other_storage }
            }
        });

        let trait_impl_generics = angle_brackets(
            base_params
                .iter()
                .cloned()
                .chain(required_state_params.iter().map(|p| quote! { #p }))
                .chain(core::iter::once(quote! { __InkPaperC })),
        );

        let children_param_bound = if extra_bounds.is_empty() {
            quote! { __InkPaperC: ::inkpaper_ui::Children }
        } else {
            quote! { __InkPaperC: ::inkpaper_ui::Children #( + #extra_bounds )* }
        };

        let trait_where_clause = merge_where_clause(
            builder_where_clause.as_ref(),
            [children_param_bound.clone()],
        );

        quote! {
            #[allow(dead_code)]
            impl #setter_impl_generics #builder_ident #self_args #builder_where_clause {
                #[inline(always)]
                pub fn #field_ident<__InkPaperC>(
                    self,
                    value: __InkPaperC,
                ) -> #builder_ident #ret_args
                where
                    #children_param_bound,
                {
                    #builder_ident {
                        __marker: self.__marker,
                        #( #setter_inits, )*
                    }
                }
            }

            #[allow(dead_code)]
            impl #trait_impl_generics ::inkpaper_ui::ComponentChildren<__InkPaperC>
                for #builder_ident #self_args
            #trait_where_clause
            {
                type WithChildren = #builder_ident #ret_args;

                #[inline(always)]
                fn with_children(self, children: __InkPaperC) -> Self::WithChildren {
                    self.#field_ident(children)
                }
            }
        }
    } else {
        TokenStream::new()
    };

    let build_self_args = angle_brackets(
        base_args
            .iter()
            .cloned()
            .chain(all_state_params.iter().map(|param| quote! { #param })),
    );

    let optional_setter_methods = optional_fields.iter().map(|field| {
        let field_ident = field.ident;
        let field_ty = field.ty;
        let storage_ident = &field.storage_ident;

        let (default, into) = match &field.kind {
            FieldKind::Optional { default, into } => (default, *into),
            _ => unreachable!(),
        };

        let (param_ty, converted_value) = if into {
            (
                quote! { impl ::core::convert::Into<#field_ty> },
                quote! { ::core::convert::Into::into(value) },
            )
        } else {
            (quote! { #field_ty }, quote! { value })
        };

        let store = match default {
            PropDefault::Optional => quote! { #converted_value },
            PropDefault::Trait | PropDefault::Expr(_) => {
                quote! { ::core::option::Option::Some(#converted_value) }
            }
        };

        quote! {
            #[inline(always)]
            pub fn #field_ident(mut self, value: #param_ty) -> Self {
                self.#storage_ident = #store;
                self
            }
        }
    });

    let mut build_bounds: Vec<TokenStream> = required_fields
        .iter()
        .map(|field| {
            let state_param = match &field.kind {
                FieldKind::Required { state_param, .. } => state_param,
                _ => unreachable!(),
            };
            let field_ident = field.ident;
            let field_ty = field.ty;
            quote! {
                #state_param: ::inkpaper_ui::PropProvided<
                    #component_no_children_ty,
                    #props_mod::#field_ident,
                    Value = #field_ty,
                >
            }
        })
        .collect();

    let children_out_ty = match (children_field, &children_spec) {
        (Some(field), Some(spec)) => {
            let state_param = match &field.kind {
                FieldKind::Children { state_param, .. } => state_param,
                _ => unreachable!(),
            };

            let out_ty = if spec.required {
                build_bounds.push(quote! {
                    #state_param: ::inkpaper_ui::RequiredChildren<#component_marker_mod::#ident>
                });
                quote! {
                    <#state_param as ::inkpaper_ui::RequiredChildren<#component_marker_mod::#ident>>::Children
                }
            } else {
                build_bounds.push(quote! {
                    #state_param: ::inkpaper_ui::OptionalChildren
                });
                quote! {
                    <#state_param as ::inkpaper_ui::OptionalChildren>::Children
                }
            };

            if !spec.bounds.is_empty() {
                let extra = &spec.bounds;
                build_bounds.push(quote! { #out_ty: #( #extra )+* });
            }

            Some(out_ty)
        }
        _ => None,
    };

    let build_ret_ty_args =
        component_ty_args(&generics.params, children_param, children_out_ty);
    let build_ret_ty = quote! { #ident #build_ret_ty_args };

    let build_where = if build_bounds.is_empty() {
        TokenStream::new()
    } else {
        quote! { where #( #build_bounds, )* }
    };

    let build_body = if is_unit {
        quote! { #ident }
    } else {
        let assignments = fields.iter().map(|field| {
            let field_ident = field.ident;
            let storage_ident = &field.storage_ident;

            match &field.kind {
                FieldKind::Required { .. } => quote! {
                    #field_ident: ::inkpaper_ui::PropProvided::<
                        #component_no_children_ty,
                        #props_mod::#field_ident,
                    >::into_prop_value(self.#storage_ident)
                },
                FieldKind::Optional {
                    default: PropDefault::Optional,
                    ..
                } => quote! {
                    #field_ident: self.#storage_ident
                },
                FieldKind::Optional {
                    default: PropDefault::Trait,
                    ..
                } => quote! {
                    #field_ident: match self.#storage_ident {
                        ::core::option::Option::Some(value) => value,
                        ::core::option::Option::None => ::core::default::Default::default(),
                    }
                },
                FieldKind::Optional {
                    default: PropDefault::Expr(expr),
                    into,
                } => {
                    let fallback = if *into {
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
                FieldKind::Children { required: false, .. } => quote! {
                    #field_ident: ::inkpaper_ui::OptionalChildren::into_children(self.#storage_ident)
                },
                FieldKind::Children { required: true, .. } => quote! {
                    #field_ident: ::inkpaper_ui::RequiredChildren::<
                        #component_marker_mod::#ident,
                    >::into_children(self.#storage_ident)
                },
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
            .chain(all_state_params.iter().map(|_| quote! { ::inkpaper_ui::PropUnset })),
    );

    let initial_field_values = fields.iter().map(|field| {
        let storage_ident = &field.storage_ident;
        match &field.kind {
            FieldKind::Required { .. } | FieldKind::Children { .. } => {
                quote! { #storage_ident: ::inkpaper_ui::PropUnset }
            }
            FieldKind::Optional { .. } => quote! { #storage_ident: ::core::option::Option::None },
        }
    });

    let component_impl_generics = angle_brackets(base_params.iter().cloned());

    Ok(quote! {
        #component

        #props_mod_item
        #component_marker_item

        #[doc(hidden)]
        #[allow(non_camel_case_types, dead_code)]
        #visibility struct #builder_ident #builder_struct_generics #builder_where_clause {
            __marker: ::core::marker::PhantomData<fn() -> #component_no_children_ty>,
            #( #builder_fields, )*
        }

        #( #required_setter_impls )*
        #children_impls

        #[allow(dead_code)]
        impl #builder_struct_generics #builder_ident #build_self_args #builder_where_clause {
            #( #optional_setter_methods )*

            #[inline(always)]
            pub fn build(self) -> #build_ret_ty
            #build_where
            {
                #build_body
            }
        }

        #[allow(clippy::type_complexity)]
        impl #component_impl_generics ::inkpaper_ui::Component for #component_no_children_ty
        #builder_where_clause
        {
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

fn take_children_attr(field: &mut Field) -> syn::Result<Option<bool>> {
    let mut children_attrs = Vec::new();

    field.attrs.retain(|attr| {
        if attr.path().is_ident("children") {
            children_attrs.push(attr.clone());
            false
        } else {
            true
        }
    });

    if children_attrs.is_empty() {
        return Ok(None);
    }

    if children_attrs.len() > 1 {
        return Err(syn::Error::new_spanned(
            &children_attrs[1],
            "duplicate `#[children]` attribute",
        ));
    }

    let attr = &children_attrs[0];
    match &attr.meta {
        syn::Meta::Path(_) => Ok(Some(false)),
        syn::Meta::List(_) => {
            let mut required = false;

            attr.parse_args_with(|input: ParseStream<'_>| {
                if input.is_empty() {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "expected `#[children]` or `#[children(required)]`",
                    ));
                }

                let ident: Ident = input.parse()?;
                if ident != "required" {
                    return Err(syn::Error::new_spanned(
                        &ident,
                        format!(
                            "unknown `#[children]` option `{ident}`; expected `#[children]` or `#[children(required)]`"
                        ),
                    ));
                }

                if !input.is_empty() {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "expected `#[children]` or `#[children(required)]`",
                    ));
                }

                required = true;
                Ok(())
            })?;

            Ok(Some(required))
        }
        syn::Meta::NameValue(_) => Err(syn::Error::new_spanned(
            attr,
            "expected `#[children]` or `#[children(required)]`",
        )),
    }
}

fn take_prop_options(field: &mut Field) -> syn::Result<Option<PropOptions>> {
    let mut prop_attrs = Vec::new();

    field.attrs.retain(|attr| {
        if attr.path().is_ident("prop") {
            prop_attrs.push(attr.clone());
            false
        } else {
            true
        }
    });

    if prop_attrs.is_empty() {
        return Ok(None);
    }

    let mut options = PropOptions::default();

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

    Ok(Some(options))
}

fn matching_type_param<'a>(
    ty: &Type,
    type_params: &'a [(Ident, Vec<TypeParamBound>)],
) -> Option<&'a (Ident, Vec<TypeParamBound>)> {
    let ident = simple_type_ident(ty)?;
    type_params.iter().find(|(param, _)| param == ident)
}

fn simple_type_ident(ty: &Type) -> Option<&Ident> {
    let Type::Path(type_path) = ty else {
        return None;
    };

    if type_path.qself.is_some()
        || type_path.path.leading_colon.is_some()
        || type_path.path.segments.len() != 1
    {
        return None;
    }

    let segment = &type_path.path.segments[0];
    if !matches!(segment.arguments, PathArguments::None) {
        return None;
    }

    Some(&segment.ident)
}

fn split_where_clause(
    where_clause: Option<&WhereClause>,
    children_param: Option<&Ident>,
) -> (Option<WhereClause>, Vec<TypeParamBound>) {
    let Some(where_clause) = where_clause else {
        return (None, Vec::new());
    };

    let Some(children_param) = children_param else {
        return (Some(where_clause.clone()), Vec::new());
    };

    let mut remaining = syn::punctuated::Punctuated::new();
    let mut children_bounds = Vec::new();

    for predicate in &where_clause.predicates {
        if let WherePredicate::Type(ty_pred) = predicate
            && ty_pred.lifetimes.is_none()
            && simple_type_ident(&ty_pred.bounded_ty) == Some(children_param)
        {
            children_bounds.extend(ty_pred.bounds.iter().cloned());
        } else {
            remaining.push(predicate.clone());
        }
    }

    let filtered = if remaining.is_empty() {
        None
    } else {
        Some(WhereClause {
            where_token: where_clause.where_token,
            predicates: remaining,
        })
    };

    (filtered, children_bounds)
}

fn merge_where_clause(
    base: Option<&WhereClause>,
    extra: impl IntoIterator<Item = TokenStream>,
) -> TokenStream {
    let mut items: Vec<TokenStream> = base
        .into_iter()
        .flat_map(|clause| clause.predicates.iter().map(|pred| quote! { #pred }))
        .collect();
    items.extend(extra);

    if items.is_empty() {
        TokenStream::new()
    } else {
        quote! { where #( #items, )* }
    }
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

fn ensure_children_param_default(
    params: &mut syn::punctuated::Punctuated<GenericParam, Token![,]>,
    children_param: &Ident,
) -> syn::Result<()> {
    let mut found = false;
    let mut has_later_without_default = false;
    let mut target_span = None;

    for param in params.iter() {
        match param {
            GenericParam::Type(ty) if &ty.ident == children_param => {
                found = true;
                if ty.default.is_some() {
                    return Ok(());
                }
                target_span = Some(ty.ident.span());
            }
            GenericParam::Type(ty) if found && ty.default.is_none() => {
                has_later_without_default = true;
            }
            GenericParam::Const(const_param) if found && const_param.default.is_none() => {
                has_later_without_default = true;
            }
            _ => {}
        }
    }

    if has_later_without_default {
        return Err(syn::Error::new(
            target_span.unwrap_or_else(proc_macro2::Span::call_site),
            "put the `#[children]` type parameter last so it can default to `NoChildren`",
        ));
    }

    for param in params.iter_mut() {
        if let GenericParam::Type(ty) = param
            && &ty.ident == children_param
        {
            ty.default = Some((
                Default::default(),
                syn::parse_quote!(::inkpaper_ui::NoChildren),
            ));
            break;
        }
    }

    Ok(())
}

fn split_base_generics(
    params: &syn::punctuated::Punctuated<GenericParam, Token![,]>,
    excluded_type: Option<&Ident>,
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
                if excluded_type == Some(&ty.ident) {
                    continue;
                }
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

fn component_ty_args(
    params: &syn::punctuated::Punctuated<GenericParam, Token![,]>,
    children_param: Option<&Ident>,
    children_replacement: Option<TokenStream>,
) -> TokenStream {
    let args = params.iter().map(|param| match param {
        GenericParam::Lifetime(lifetime) => {
            let lt = &lifetime.lifetime;
            quote! { #lt }
        }
        GenericParam::Type(ty) => {
            if children_param == Some(&ty.ident) {
                children_replacement
                    .clone()
                    .expect("children replacement must be provided when children param is present")
            } else {
                let ident = &ty.ident;
                quote! { #ident }
            }
        }
        GenericParam::Const(const_param) => {
            let ident = &const_param.ident;
            quote! { #ident }
        }
    });

    angle_brackets(args)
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
    fn expands_component_with_optional_and_required_children() {
        let optional = expand_component(quote! {
            pub struct Card<'a, C: Children = NoChildren> {
                title: &'a str,
                #[children]
                children: C,
            }
        })
        .expect("optional children component should expand");

        let file: syn::File =
            syn::parse2(optional).expect("expanded children component should be valid Rust");
        let Item::Struct(emitted) = &file.items[0] else {
            panic!("first item should be struct");
        };
        let Fields::Named(fields) = &emitted.fields else {
            panic!("named fields");
        };
        assert!(
            fields
                .named
                .iter()
                .all(|field| !field.attrs.iter().any(|attr| attr.path().is_ident("children")))
        );

        let required = expand_component(quote! {
            pub struct Modal<C>
            where
                C: Children,
            {
                #[children(required)]
                body: C,
            }
        })
        .expect("required children component should expand");

        syn::parse2::<syn::File>(required)
            .expect("expanded required children component should be valid Rust");
    }

    #[test]
    fn rejects_invalid_children_declarations() {
        let non_generic = expand_component(quote! {
            struct Bad {
                #[children]
                children: usize,
            }
        })
        .expect_err("non-generic children type should fail");
        assert!(
            non_generic
                .to_string()
                .contains("must be a generic type parameter")
        );

        let multiple = expand_component(quote! {
            struct Bad<A = NoChildren, B = NoChildren> {
                #[children]
                first: A,
                #[children]
                second: B,
            }
        })
        .expect_err("multiple #[children] fields should fail");
        assert!(multiple.to_string().contains("at most one `#[children]`"));

        let combined = expand_component(quote! {
            struct Bad<C = NoChildren> {
                #[children]
                #[prop(default)]
                children: C,
            }
        })
        .expect_err("#[children] + #[prop] should fail");
        assert!(
            combined
                .to_string()
                .contains("cannot be combined with `#[prop(...)]`")
        );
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

    #[test]
    fn expands_fn_component_with_props_lifetimes_children_and_cx() {
        let output = expand_component(quote! {
            pub(crate) fn Panel(
                title: &str,
                #[prop(into)] subtitle: TextContent<'_>,
                #[prop(default)] active: bool,
                #[prop(optional)] hint: Option<&str>,
                #[children] children: impl Children,
                #[cx] cx: &AppContext<'_>,
            ) -> impl IntoElement {
                let _ = (title, subtitle, active, hint, cx);
                children
            }
        })
        .expect("fn component should expand");

        let file: syn::File =
            syn::parse2(output).expect("expanded fn component should be valid Rust");

        assert!(file.items.iter().any(|item| matches!(
            item,
            Item::Struct(item) if item.ident == "Panel"
        )));
        assert!(file.items.iter().any(|item| matches!(
            item,
            Item::Impl(item) if item.trait_.as_ref().is_some_and(|(path, _)| {
                path.segments.last().is_some_and(|seg| seg.ident == "RenderOnce")
            })
        )));
    }

    #[test]
    fn expands_zero_arg_fn_component() {
        let output = expand_component(quote! {
            fn Hairline() -> impl IntoElement {
                div()
            }
        })
        .expect("zero-arg fn component should expand");

        syn::parse2::<syn::File>(output).expect("expanded zero-arg fn component should be valid");
    }

    #[test]
    fn rejects_invalid_fn_components() {
        let lowercase = expand_component(quote! {
            fn switch(on: bool) -> impl IntoElement {
                div()
            }
        })
        .expect_err("lowercase fn component should fail");
        assert!(lowercase.to_string().contains("uppercase letter"));

        let no_return = expand_component(quote! {
            fn Switch(on: bool) {}
        })
        .expect_err("missing return type should fail");
        assert!(no_return.to_string().contains("must return"));

        let impl_prop = expand_component(quote! {
            fn Badge(label: impl Into<TextContent<'static>>) -> impl IntoElement {
                div()
            }
        })
        .expect_err("impl Trait on non-children param should fail");
        assert!(
            impl_prop
                .to_string()
                .contains("only supported on `#[children]`")
        );

        let async_fn = expand_component(quote! {
            async fn Switch() -> impl IntoElement {
                div()
            }
        })
        .expect_err("async fn component should fail");
        assert!(async_fn.to_string().contains("cannot be `async`"));
    }
}
