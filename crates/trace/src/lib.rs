#![no_std]

extern crate self as inkpaper_trace;

#[cfg(any(test, feature = "std"))]
extern crate std;

#[cfg(feature = "sink-defmt")]
mod defmt_sink;
#[cfg(feature = "std")]
mod host;
mod metadata;
#[cfg(feature = "std")]
pub mod parse;
#[cfg(feature = "std")]
pub mod perfetto;
#[cfg(feature = "recording")]
mod recording;
#[cfg(feature = "recording")]
mod text;

pub use inkpaper_trace_macros::{TraceMetrics, instrument};

pub use metadata::{
    Callsite, Field, IntoFlowId, IntoMetricValue, IntoValue, MAX_FIELDS, Metadata, MetricCallsite,
    MetricKind, TraceMetrics, Value, ValueKind,
};

#[cfg(feature = "sink-defmt")]
pub use defmt_sink::defmt_sink;
#[cfg(feature = "std")]
pub use host::{PerfettoFileError, PerfettoFileGuard, StdClock, init_perfetto_file};
#[cfg(feature = "std")]
pub use parse::{
    ParseError, ParsedCallsite, ParsedCapture, ParsedMetric, ParsedMetricDefinition, ParsedSpan,
    ParsedValue, capture_to_parsed, parse_captures,
};
#[cfg(feature = "std")]
pub use perfetto::{PerfettoError, build_perfetto, convert_log_to_perfetto};
#[cfg(feature = "recording")]
pub use recording::{
    AsyncSpan, CallsiteDefinition, CallsiteId, CaptureEntry, CapturedMetric, CapturedSpan,
    CycleClock, MAX_TRACKS, METRIC_CAPACITY, MetricId, MetricTimer, RecordedField, SinkFn, Span,
    SpanKind, TRACE_CAPACITY, TraceCapture, TraceClock, capture, clear, flush, init,
};
#[cfg(feature = "recording")]
pub use text::{TextEncodeError, reset_text_definitions, write_text_capture, write_text_reset};

#[inline(always)]
pub fn record_metrics<T: TraceMetrics>(metrics: &T) {
    metrics.record_trace_metrics();
}

#[cfg(not(feature = "recording"))]
#[inline(always)]
pub fn flush() -> bool {
    false
}

#[cfg(not(feature = "recording"))]
#[inline(always)]
pub fn clear() {}

#[cfg(not(feature = "recording"))]
#[inline(always)]
pub fn reset_text_definitions() {}

#[cfg(not(feature = "recording"))]
#[derive(Debug, Default)]
pub struct Span;

#[cfg(not(feature = "recording"))]
impl Span {
    pub const fn disabled() -> Self {
        Self
    }
}

#[cfg(not(feature = "recording"))]
#[derive(Debug, Default)]
pub struct AsyncSpan;

#[cfg(not(feature = "recording"))]
impl AsyncSpan {
    pub const fn disabled() -> Self {
        Self
    }
}

#[cfg(not(feature = "recording"))]
#[derive(Debug, Clone, Copy, Default)]
pub struct MetricTimer;

#[cfg(not(feature = "recording"))]
impl MetricTimer {
    pub const fn disabled() -> Self {
        Self
    }
}

#[doc(hidden)]
pub mod __private {
    #[inline(always)]
    pub fn into_value<T>(value: T) -> crate::Value
    where
        T: crate::IntoValue,
    {
        crate::metadata::into_value(value)
    }

    #[inline(always)]
    pub fn into_flow_id<T>(value: T) -> u32
    where
        T: crate::IntoFlowId,
    {
        crate::metadata::into_flow_id(value)
    }

    #[cfg(feature = "recording")]
    #[inline(always)]
    pub fn enabled() -> bool {
        crate::recording::is_recording()
    }

    #[cfg(not(feature = "recording"))]
    #[inline(always)]
    pub const fn enabled() -> bool {
        false
    }

    #[cfg(feature = "recording")]
    #[inline(always)]
    pub fn start(
        callsite: &'static crate::Callsite,
        flow: Option<u32>,
        values: [crate::Value; crate::MAX_FIELDS],
    ) -> crate::Span {
        crate::Span::start(callsite, flow, values)
    }

    #[cfg(feature = "recording")]
    #[inline(always)]
    pub fn start_async(
        callsite: &'static crate::Callsite,
        flow: Option<u32>,
        values: [crate::Value; crate::MAX_FIELDS],
    ) -> crate::AsyncSpan {
        crate::AsyncSpan::start(callsite, flow, values)
    }

    #[cfg(feature = "recording")]
    #[inline(always)]
    pub fn record_event(
        callsite: &'static crate::Callsite,
        flow: Option<u32>,
        values: [crate::Value; crate::MAX_FIELDS],
    ) {
        crate::recording::record_event(callsite, flow, values);
    }

    #[inline(always)]
    pub fn into_metric_value<T>(value: T) -> u64
    where
        T: crate::IntoMetricValue,
    {
        crate::metadata::into_metric_value(value)
    }

    #[cfg(feature = "recording")]
    #[inline(always)]
    pub fn observe_metric(callsite: &'static crate::MetricCallsite, value: u64) {
        crate::recording::observe_metric(callsite, value);
    }

    #[cfg(feature = "recording")]
    #[inline(always)]
    pub fn start_metric_timer(callsite: &'static crate::MetricCallsite) -> crate::MetricTimer {
        crate::MetricTimer::start(callsite)
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! __pack_values {
    () => {
        [$crate::Value::EMPTY; $crate::MAX_FIELDS]
    };
    ($v0:expr) => {
        [
            $crate::__private::into_value($v0),
            $crate::Value::EMPTY,
            $crate::Value::EMPTY,
            $crate::Value::EMPTY,
        ]
    };
    ($v0:expr, $v1:expr) => {
        [
            $crate::__private::into_value($v0),
            $crate::__private::into_value($v1),
            $crate::Value::EMPTY,
            $crate::Value::EMPTY,
        ]
    };
    ($v0:expr, $v1:expr, $v2:expr) => {
        [
            $crate::__private::into_value($v0),
            $crate::__private::into_value($v1),
            $crate::__private::into_value($v2),
            $crate::Value::EMPTY,
        ]
    };
    ($v0:expr, $v1:expr, $v2:expr, $v3:expr) => {
        [
            $crate::__private::into_value($v0),
            $crate::__private::into_value($v1),
            $crate::__private::into_value($v2),
            $crate::__private::into_value($v3),
        ]
    };
    ($v0:expr, $v1:expr, $v2:expr, $v3:expr, $($rest:expr),+) => {
        compile_error!("inkpaper_trace spans and events support at most four fields")
    };
}

#[cfg(feature = "recording")]
#[doc(hidden)]
#[macro_export]
macro_rules! __emit_callsite {
    (
        @sync,
        $target:expr,
        $name:literal,
        $flow:expr,
        [$($field:ident = $value:expr),*]
    ) => {{
        static __INKPAPER_TRACE_FIELDS: &[$crate::Field] = &[
            $($crate::Field::new(stringify!($field))),*
        ];

        static __INKPAPER_TRACE_CALLSITE: $crate::Callsite =
            $crate::Callsite::new($name, $target, __INKPAPER_TRACE_FIELDS);

        if $crate::__private::enabled() {
            $crate::__private::start(
                &__INKPAPER_TRACE_CALLSITE,
                $flow,
                $crate::__pack_values!($($value),*),
            )
        } else {
            $crate::Span::disabled()
        }
    }};

    (
        @async,
        $target:expr,
        $name:literal,
        $flow:expr,
        [$($field:ident = $value:expr),*]
    ) => {{
        static __INKPAPER_TRACE_FIELDS: &[$crate::Field] = &[
            $($crate::Field::new(stringify!($field))),*
        ];

        static __INKPAPER_TRACE_CALLSITE: $crate::Callsite =
            $crate::Callsite::new($name, $target, __INKPAPER_TRACE_FIELDS);

        if $crate::__private::enabled() {
            $crate::__private::start_async(
                &__INKPAPER_TRACE_CALLSITE,
                $flow,
                $crate::__pack_values!($($value),*),
            )
        } else {
            $crate::AsyncSpan::disabled()
        }
    }};

    (
        @instant,
        $target:expr,
        $name:literal,
        $flow:expr,
        [$($field:ident = $value:expr),*]
    ) => {{
        static __INKPAPER_TRACE_FIELDS: &[$crate::Field] = &[
            $($crate::Field::new(stringify!($field))),*
        ];

        static __INKPAPER_TRACE_CALLSITE: $crate::Callsite =
            $crate::Callsite::new($name, $target, __INKPAPER_TRACE_FIELDS);

        if $crate::__private::enabled() {
            $crate::__private::record_event(
                &__INKPAPER_TRACE_CALLSITE,
                $flow,
                $crate::__pack_values!($($value),*),
            );
        }
    }};
}

#[cfg(not(feature = "recording"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __emit_callsite {
    (
        @sync,
        $target:expr,
        $name:literal,
        $flow:expr,
        [$($field:ident = $value:expr),*]
    ) => {{
        if false {
            let _: &'static str = $target;
            let _: &'static str = $name;
            let _: ::core::option::Option<u32> = $flow;
            let _ = $crate::__pack_values!($($value),*);
        }

        $crate::Span::disabled()
    }};

    (
        @async,
        $target:expr,
        $name:literal,
        $flow:expr,
        [$($field:ident = $value:expr),*]
    ) => {{
        if false {
            let _: &'static str = $target;
            let _: &'static str = $name;
            let _: ::core::option::Option<u32> = $flow;
            let _ = $crate::__pack_values!($($value),*);
        }

        $crate::AsyncSpan::disabled()
    }};

    (
        @instant,
        $target:expr,
        $name:literal,
        $flow:expr,
        [$($field:ident = $value:expr),*]
    ) => {{
        if false {
            let _: &'static str = $target;
            let _: &'static str = $name;
            let _: ::core::option::Option<u32> = $flow;
            let _ = $crate::__pack_values!($($value),*);
        }
    }};
}

#[macro_export]
macro_rules! span {
    (
        target: $target:expr,
        $name:literal,
        flow: $flow:expr
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::__emit_callsite!(
            @sync,
            $target,
            $name,
            ::core::option::Option::Some($crate::__private::into_flow_id($flow)),
            [$($field = $value),*]
        )
    };

    (
        target: $target:expr,
        $name:literal
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::__emit_callsite!(
            @sync,
            $target,
            $name,
            ::core::option::Option::None,
            [$($field = $value),*]
        )
    };

    (
        $name:literal,
        flow: $flow:expr
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::span!(
            target: module_path!(),
            $name,
            flow: $flow
            $(, $field = $value)*
        )
    };

    (
        $name:literal
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::span!(
            target: module_path!(),
            $name
            $(, $field = $value)*
        )
    };
}

#[macro_export]
macro_rules! async_span {
    (
        target: $target:expr,
        $name:literal,
        flow: $flow:expr
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::__emit_callsite!(
            @async,
            $target,
            $name,
            ::core::option::Option::Some($crate::__private::into_flow_id($flow)),
            [$($field = $value),*]
        )
    };

    (
        target: $target:expr,
        $name:literal
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::__emit_callsite!(
            @async,
            $target,
            $name,
            ::core::option::Option::None,
            [$($field = $value),*]
        )
    };

    (
        $name:literal,
        flow: $flow:expr
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::async_span!(
            target: module_path!(),
            $name,
            flow: $flow
            $(, $field = $value)*
        )
    };

    (
        $name:literal
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::async_span!(
            target: module_path!(),
            $name
            $(, $field = $value)*
        )
    };
}

#[macro_export]
macro_rules! event {
    (
        target: $target:expr,
        $name:literal,
        flow: $flow:expr
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::__emit_callsite!(
            @instant,
            $target,
            $name,
            ::core::option::Option::Some($crate::__private::into_flow_id($flow)),
            [$($field = $value),*]
        )
    };

    (
        target: $target:expr,
        $name:literal
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::__emit_callsite!(
            @instant,
            $target,
            $name,
            ::core::option::Option::None,
            [$($field = $value),*]
        )
    };

    (
        $name:literal,
        flow: $flow:expr
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::event!(
            target: module_path!(),
            $name,
            flow: $flow
            $(, $field = $value)*
        )
    };

    (
        $name:literal
        $(, $field:ident = $value:expr)*
        $(,)?
    ) => {
        $crate::event!(
            target: module_path!(),
            $name
            $(, $field = $value)*
        )
    };
}

#[cfg(feature = "recording")]
#[doc(hidden)]
#[macro_export]
macro_rules! __emit_metric {
    ($kind:expr, $target:expr, $name:literal, $value:expr, $unit:expr) => {{
        static __INKPAPER_METRIC_CALLSITE: $crate::MetricCallsite =
            $crate::MetricCallsite::new($name, $target, $kind, $unit);

        if $crate::__private::enabled() {
            let value = $crate::__private::into_metric_value($value);
            $crate::__private::observe_metric(&__INKPAPER_METRIC_CALLSITE, value);
        }
    }};
}

#[cfg(not(feature = "recording"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __emit_metric {
    ($kind:expr, $target:expr, $name:literal, $value:expr, $unit:expr) => {{
        if false {
            let _: $crate::MetricKind = $kind;
            let _: &'static str = $target;
            let _: &'static str = $name;
            let _: &'static str = $unit;
            let _ = $crate::__private::into_metric_value($value);
        }
    }};
}

#[macro_export]
macro_rules! counter {
    (target: $target:expr, $name:literal, $value:expr, unit: $unit:expr $(,)?) => {
        $crate::__emit_metric!($crate::MetricKind::Counter, $target, $name, $value, $unit)
    };
    (target: $target:expr, $name:literal, $value:expr $(,)?) => {
        $crate::__emit_metric!($crate::MetricKind::Counter, $target, $name, $value, "")
    };
    ($name:literal, $value:expr, unit: $unit:expr $(,)?) => {
        $crate::__emit_metric!(
            $crate::MetricKind::Counter,
            module_path!(),
            $name,
            $value,
            $unit
        )
    };
    ($name:literal, $value:expr $(,)?) => {
        $crate::__emit_metric!(
            $crate::MetricKind::Counter,
            module_path!(),
            $name,
            $value,
            ""
        )
    };
}

#[macro_export]
macro_rules! gauge {
    (target: $target:expr, $name:literal, $value:expr, unit: $unit:expr $(,)?) => {
        $crate::__emit_metric!($crate::MetricKind::Gauge, $target, $name, $value, $unit)
    };
    (target: $target:expr, $name:literal, $value:expr $(,)?) => {
        $crate::__emit_metric!($crate::MetricKind::Gauge, $target, $name, $value, "")
    };
    ($name:literal, $value:expr, unit: $unit:expr $(,)?) => {
        $crate::__emit_metric!(
            $crate::MetricKind::Gauge,
            module_path!(),
            $name,
            $value,
            $unit
        )
    };
    ($name:literal, $value:expr $(,)?) => {
        $crate::__emit_metric!(
            $crate::MetricKind::Gauge,
            module_path!(),
            $name,
            $value,
            ""
        )
    };
}

#[macro_export]
macro_rules! distribution {
    (target: $target:expr, $name:literal, $value:expr, unit: $unit:expr $(,)?) => {
        $crate::__emit_metric!(
            $crate::MetricKind::Distribution,
            $target,
            $name,
            $value,
            $unit
        )
    };
    (target: $target:expr, $name:literal, $value:expr $(,)?) => {
        $crate::__emit_metric!($crate::MetricKind::Distribution, $target, $name, $value, "")
    };
    ($name:literal, $value:expr, unit: $unit:expr $(,)?) => {
        $crate::__emit_metric!(
            $crate::MetricKind::Distribution,
            module_path!(),
            $name,
            $value,
            $unit
        )
    };
    ($name:literal, $value:expr $(,)?) => {
        $crate::__emit_metric!(
            $crate::MetricKind::Distribution,
            module_path!(),
            $name,
            $value,
            ""
        )
    };
}

#[cfg(feature = "recording")]
#[macro_export]
macro_rules! timer {
    (target: $target:expr, $name:literal $(,)?) => {{
        static __INKPAPER_METRIC_CALLSITE: $crate::MetricCallsite = $crate::MetricCallsite::new(
            $name,
            $target,
            $crate::MetricKind::Distribution,
            "cycles",
        );

        if $crate::__private::enabled() {
            $crate::__private::start_metric_timer(&__INKPAPER_METRIC_CALLSITE)
        } else {
            $crate::MetricTimer::disabled()
        }
    }};

    ($name:literal $(,)?) => {
        $crate::timer!(target: module_path!(), $name)
    };
}

#[cfg(not(feature = "recording"))]
#[macro_export]
macro_rules! timer {
    (target: $target:expr, $name:literal $(,)?) => {{
        if false {
            let _: &'static str = $target;
            let _: &'static str = $name;
        }

        $crate::MetricTimer::disabled()
    }};

    ($name:literal $(,)?) => {
        $crate::timer!(target: module_path!(), $name)
    };
}
