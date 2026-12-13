use proc_macro2::TokenStream;
use quote::quote;
use syn::{
    Attribute, Data, DeriveInput, Fields, Ident, LitStr, Token,
    parse::{Parse, ParseStream},
    spanned::Spanned,
};

pub(crate) fn expand_trace_metrics(input: TokenStream) -> syn::Result<TokenStream> {
    let input = syn::parse2::<DeriveInput>(input)?;

    let struct_args = parse_struct_attrs(&input.attrs)?;

    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => {
                return Err(syn::Error::new_spanned(
                    &input.ident,
                    "`#[derive(TraceMetrics)]` only supports structs with named fields",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "`#[derive(TraceMetrics)]` can only be derived for structs",
            ));
        }
    };

    let mut statements = Vec::with_capacity(fields.len());

    for field in fields {
        let field_ident = field
            .ident
            .as_ref()
            .expect("named struct fields always have identifiers");

        let field_args = parse_field_attrs(&field.attrs)?;

        if field_args.skip {
            continue;
        }

        let target_tokens = resolve_target(&struct_args, &field_args, field_ident)?;

        let metric_name = field_args
            .name
            .unwrap_or_else(|| LitStr::new(&field_ident.to_string(), field_ident.span()));

        let skip_zero = if field_args.always {
            false
        } else {
            field_args.skip_zero || struct_args.skip_zero
        };

        let kind = field_args.kind.unwrap_or(MetricMacroKind::Gauge);

        let emit = match (kind, &field_args.unit) {
            (MetricMacroKind::Gauge, Some(unit)) => quote! {
                ::inkpaper_trace::gauge!(
                    target: #target_tokens,
                    #metric_name,
                    __value,
                    unit: #unit,
                );
            },
            (MetricMacroKind::Gauge, None) => quote! {
                ::inkpaper_trace::gauge!(
                    target: #target_tokens,
                    #metric_name,
                    __value,
                );
            },
            (MetricMacroKind::Counter, Some(unit)) => quote! {
                ::inkpaper_trace::counter!(
                    target: #target_tokens,
                    #metric_name,
                    __value,
                    unit: #unit,
                );
            },
            (MetricMacroKind::Counter, None) => quote! {
                ::inkpaper_trace::counter!(
                    target: #target_tokens,
                    #metric_name,
                    __value,
                );
            },
        };

        let stmt = if skip_zero {
            quote! {{
                let __value = ::inkpaper_trace::__private::into_metric_value(self.#field_ident);
                if __value != 0 {
                    #emit
                }
            }}
        } else {
            quote! {{
                let __value = ::inkpaper_trace::__private::into_metric_value(self.#field_ident);
                #emit
            }}
        };

        statements.push(stmt);
    }

    let ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    Ok(quote! {
        impl #impl_generics ::inkpaper_trace::TraceMetrics for #ident #ty_generics #where_clause {
            #[inline]
            fn record_trace_metrics(&self) {
                if ::inkpaper_trace::__private::enabled() {
                    #(#statements)*
                }
            }
        }
    })
}

fn resolve_target(
    struct_args: &StructArgs,
    field_args: &FieldArgs,
    field_ident: &Ident,
) -> syn::Result<TokenStream> {
    if let Some(target) = &field_args.target {
        if let Some(group) = &field_args.group {
            return Err(syn::Error::new(
                group.span(),
                "cannot specify both `target` and `group` on the same field",
            ));
        }

        return Ok(quote! { #target });
    }

    match (&struct_args.target, &field_args.group) {
        (Some(base), Some(group)) => {
            let combined = LitStr::new(
                &format!("{}.{}", base.value(), group.value()),
                group.span(),
            );
            Ok(quote! { #combined })
        }
        (Some(base), None) => Ok(quote! { #base }),
        (None, Some(group)) => Ok(quote! { #group }),
        (None, None) => {
            let _ = field_ident;
            Ok(quote! { module_path!() })
        }
    }
}

#[derive(Default)]
struct StructArgs {
    target: Option<LitStr>,
    skip_zero: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MetricMacroKind {
    Gauge,
    Counter,
}

#[derive(Default)]
struct FieldArgs {
    target: Option<LitStr>,
    group: Option<LitStr>,
    name: Option<LitStr>,
    unit: Option<LitStr>,
    kind: Option<MetricMacroKind>,
    skip_zero: bool,
    always: bool,
    skip: bool,
}

fn parse_struct_attrs(attrs: &[Attribute]) -> syn::Result<StructArgs> {
    let mut result = StructArgs::default();

    for attr in attrs {
        if !attr.path().is_ident("trace") {
            continue;
        }

        let parsed = attr.parse_args::<StructAttrList>()?;

        if let Some(target) = parsed.target {
            if result.target.is_some() {
                return Err(syn::Error::new(
                    target.span(),
                    "duplicate `target` attribute",
                ));
            }
            result.target = Some(target);
        }

        if parsed.skip_zero {
            result.skip_zero = true;
        }
    }

    Ok(result)
}

struct StructAttrList {
    target: Option<LitStr>,
    skip_zero: bool,
}

impl Parse for StructAttrList {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut target = None;
        let mut skip_zero = false;

        while !input.is_empty() {
            let key = input.parse::<Ident>()?;

            match key.to_string().as_str() {
                "target" => {
                    if target.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate `target` attribute"));
                    }
                    input.parse::<Token![=]>()?;
                    target = Some(input.parse::<LitStr>()?);
                }
                "skip_zero" => {
                    skip_zero = true;
                }
                _ => {
                    return Err(syn::Error::new(
                        key.span(),
                        "unknown struct `#[trace(...)]` attribute; expected `target` or `skip_zero`",
                    ));
                }
            }

            if input.is_empty() {
                break;
            }

            input.parse::<Token![,]>()?;
        }

        Ok(Self { target, skip_zero })
    }
}

fn parse_field_attrs(attrs: &[Attribute]) -> syn::Result<FieldArgs> {
    let mut result = FieldArgs::default();

    for attr in attrs {
        if !attr.path().is_ident("trace") {
            continue;
        }

        let parsed = attr.parse_args::<FieldAttrList>()?;

        if let Some(target) = parsed.target {
            if result.target.is_some() {
                return Err(syn::Error::new(
                    target.span(),
                    "duplicate `target` attribute",
                ));
            }
            result.target = Some(target);
        }

        if let Some(group) = parsed.group {
            if result.group.is_some() {
                return Err(syn::Error::new(group.span(), "duplicate `group` attribute"));
            }
            result.group = Some(group);
        }

        if let Some(name) = parsed.name {
            if result.name.is_some() {
                return Err(syn::Error::new(name.span(), "duplicate `name` attribute"));
            }
            result.name = Some(name);
        }

        if let Some(unit) = parsed.unit {
            if result.unit.is_some() {
                return Err(syn::Error::new(unit.span(), "duplicate `unit` attribute"));
            }
            result.unit = Some(unit);
        }

        if let Some((kind, span)) = parsed.kind {
            if result.kind.is_some() {
                return Err(syn::Error::new(
                    span,
                    "cannot specify metric kind more than once",
                ));
            }
            result.kind = Some(kind);
        }

        if parsed.skip_zero {
            result.skip_zero = true;
        }

        if parsed.always {
            result.always = true;
        }

        if parsed.skip {
            result.skip = true;
        }
    }

    if result.skip_zero && result.always {
        return Err(syn::Error::new(
            attrs
                .iter()
                .find(|a| a.path().is_ident("trace"))
                .map_or_else(proc_macro2::Span::call_site, Spanned::span),
            "cannot specify both `skip_zero` and `always` on the same field",
        ));
    }

    Ok(result)
}

struct FieldAttrList {
    target: Option<LitStr>,
    group: Option<LitStr>,
    name: Option<LitStr>,
    unit: Option<LitStr>,
    kind: Option<(MetricMacroKind, proc_macro2::Span)>,
    skip_zero: bool,
    always: bool,
    skip: bool,
}

impl Parse for FieldAttrList {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut target = None;
        let mut group = None;
        let mut name = None;
        let mut unit = None;
        let mut kind = None;
        let mut skip_zero = false;
        let mut always = false;
        let mut skip = false;

        while !input.is_empty() {
            let key = input.parse::<Ident>()?;

            match key.to_string().as_str() {
                "target" => {
                    if target.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate `target` attribute"));
                    }
                    input.parse::<Token![=]>()?;
                    target = Some(input.parse::<LitStr>()?);
                }
                "group" => {
                    if group.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate `group` attribute"));
                    }
                    input.parse::<Token![=]>()?;
                    group = Some(input.parse::<LitStr>()?);
                }
                "name" => {
                    if name.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate `name` attribute"));
                    }
                    input.parse::<Token![=]>()?;
                    name = Some(input.parse::<LitStr>()?);
                }
                "unit" => {
                    if unit.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate `unit` attribute"));
                    }
                    input.parse::<Token![=]>()?;
                    unit = Some(input.parse::<LitStr>()?);
                }
                "gauge" => {
                    if kind.is_some() {
                        return Err(syn::Error::new(
                            key.span(),
                            "cannot specify metric kind more than once",
                        ));
                    }
                    kind = Some((MetricMacroKind::Gauge, key.span()));
                }
                "counter" => {
                    if kind.is_some() {
                        return Err(syn::Error::new(
                            key.span(),
                            "cannot specify metric kind more than once",
                        ));
                    }
                    kind = Some((MetricMacroKind::Counter, key.span()));
                }
                "skip_zero" => {
                    skip_zero = true;
                }
                "always" => {
                    always = true;
                }
                "skip" => {
                    skip = true;
                }
                _ => {
                    return Err(syn::Error::new(
                        key.span(),
                        concat!(
                            "unknown field `#[trace(...)]` attribute; ",
                            "expected `target`, `group`, `name`, `unit`, ",
                            "`gauge`, `counter`, `skip_zero`, `always`, or `skip`",
                        ),
                    ));
                }
            }

            if input.is_empty() {
                break;
            }

            input.parse::<Token![,]>()?;
        }

        Ok(Self {
            target,
            group,
            name,
            unit,
            kind,
            skip_zero,
            always,
            skip,
        })
    }
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::expand_trace_metrics;

    #[test]
    fn derives_grouped_and_unit_metrics() {
        let expanded = expand_trace_metrics(quote! {
            #[trace(target = "ui", skip_zero)]
            struct FrameMetrics {
                #[trace(group = "render")]
                nodes_mounted: u64,
                #[trace(group = "glyph_cache", unit = "bytes", always)]
                bytes_peak: usize,
                #[trace(target = "custom.target", name = "ops", counter)]
                operations: u32,
                #[trace(skip)]
                ignored: u64,
            }
        })
        .unwrap()
        .to_string();

        assert!(expanded.contains("\"ui.render\""));
        assert!(expanded.contains("\"nodes_mounted\""));
        assert!(expanded.contains("\"ui.glyph_cache\""));
        assert!(expanded.contains("\"bytes_peak\""));
        assert!(expanded.contains("unit : \"bytes\""));
        assert!(expanded.contains("\"custom.target\""));
        assert!(expanded.contains("\"ops\""));
        assert!(expanded.contains("counter !"));
        assert!(!expanded.contains("ignored"));
    }

    #[test]
    fn rejects_tuple_structs() {
        let error = expand_trace_metrics(quote! {
            struct TupleMetrics(u64);
        })
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "`#[derive(TraceMetrics)]` only supports structs with named fields",
        );
    }

    #[test]
    fn rejects_conflicting_target_and_group() {
        let error = expand_trace_metrics(quote! {
            #[trace(target = "ui")]
            struct Bad {
                #[trace(target = "other", group = "sub")]
                count: u64,
            }
        })
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "cannot specify both `target` and `group` on the same field",
        );
    }

    #[test]
    fn rejects_conflicting_skip_zero_and_always() {
        let error = expand_trace_metrics(quote! {
            struct Bad {
                #[trace(skip_zero, always)]
                count: u64,
            }
        })
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "cannot specify both `skip_zero` and `always` on the same field",
        );
    }
}
