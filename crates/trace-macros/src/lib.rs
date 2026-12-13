use proc_macro::TokenStream;

mod instrument;
mod metrics;

/// Instruments a synchronous function with an InkPaper trace span.
///
/// The default span name is the function or method name, and the
/// default target is `module_path!()`.
///
/// ```
/// #[inkpaper_trace::instrument(
///     target = "reader.pagination",
///     fields(chapter),
/// )]
/// fn paginate(chapter: u32) {
///     let _ = chapter;
/// }
///
/// paginate(3);
/// ```
///
/// An async function gets an async span, which runs from the first poll of
/// its future until it completes, including the time it waits.
///
/// ```
/// #[inkpaper_trace::instrument]
/// async fn present() {}
///
/// let _ = present();
/// ```
///
/// Instrumentation supports at most four explicit fields.
///
/// ```compile_fail
/// #[inkpaper_trace::instrument(
///     fields(
///         first = 1u32,
///         second = 2u32,
///         third = 3u32,
///         fourth = 4u32,
///         fifth = 5u32,
///     ),
/// )]
/// fn work() {}
/// ```
#[proc_macro_attribute]
pub fn instrument(args: TokenStream, input: TokenStream) -> TokenStream {
    match instrument::expand_instrument(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.into_compile_error().into(),
    }
}

/// Derives `inkpaper_trace::TraceMetrics` for a struct with named metric fields.
///
/// ```
/// use inkpaper_trace::TraceMetrics;
///
/// #[derive(Default, TraceMetrics)]
/// #[trace(target = "ui", skip_zero)]
/// struct FrameMetrics {
///     #[trace(group = "render")]
///     nodes_mounted: u64,
///     #[trace(group = "glyph_cache", unit = "bytes", always)]
///     bytes_used: usize,
///     #[trace(skip)]
///     internal_flag: bool,
/// }
///
/// FrameMetrics::default().record_trace_metrics();
/// ```
#[proc_macro_derive(TraceMetrics, attributes(trace))]
pub fn derive_trace_metrics(input: TokenStream) -> TokenStream {
    match metrics::expand_trace_metrics(input.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.into_compile_error().into(),
    }
}
