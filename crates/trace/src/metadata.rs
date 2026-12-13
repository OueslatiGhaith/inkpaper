#[cfg(all(feature = "recording", target_has_atomic = "32"))]
use core::sync::atomic::{AtomicU32, Ordering};

pub const MAX_FIELDS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    name: &'static str,
}

impl Field {
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        assert_single_line(name);

        Self { name }
    }

    pub const fn name(self) -> &'static str {
        self.name
    }
}

#[derive(Debug)]
pub struct Metadata {
    name: &'static str,
    target: &'static str,
    fields: &'static [Field],
}

impl Metadata {
    const fn new(name: &'static str, target: &'static str, fields: &'static [Field]) -> Self {
        Self {
            name,
            target,
            fields,
        }
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub const fn target(&self) -> &'static str {
        self.target
    }

    pub const fn fields(&self) -> &'static [Field] {
        self.fields
    }
}

#[derive(Debug)]
pub struct Callsite {
    metadata: Metadata,
}

impl Callsite {
    #[doc(hidden)]
    pub const fn new(name: &'static str, target: &'static str, fields: &'static [Field]) -> Self {
        assert!(
            fields.len() <= MAX_FIELDS,
            "trace callsites support at most four fields",
        );

        assert_single_line(name);
        assert_single_line(target);

        Self {
            metadata: Metadata::new(name, target, fields),
        }
    }

    pub const fn metadata(&self) -> &Metadata {
        &self.metadata
    }
}

static METRIC_FIELDS: [Field; 0] = [];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    Counter,
    Distribution,
    Gauge,
}

impl MetricKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Distribution => "distribution",
            Self::Gauge => "gauge",
        }
    }
}

#[derive(Debug)]
pub struct MetricCallsite {
    metadata: Metadata,
    kind: MetricKind,
    unit: &'static str,
    #[cfg(all(feature = "recording", target_has_atomic = "32"))]
    cached_slot: AtomicU32,
}

impl MetricCallsite {
    #[doc(hidden)]
    pub const fn new(
        name: &'static str,
        target: &'static str,
        kind: MetricKind,
        unit: &'static str,
    ) -> Self {
        assert_single_line(name);
        assert_single_line(target);
        assert_single_line(unit);

        Self {
            metadata: Metadata::new(name, target, &METRIC_FIELDS),
            kind,
            unit,
            #[cfg(all(feature = "recording", target_has_atomic = "32"))]
            cached_slot: AtomicU32::new(u32::MAX),
        }
    }

    pub const fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub const fn kind(&self) -> MetricKind {
        self.kind
    }

    pub const fn unit(&self) -> &'static str {
        self.unit
    }

    #[cfg(all(feature = "recording", target_has_atomic = "32"))]
    #[inline(always)]
    pub(crate) fn cached_slot(&self, generation: u32) -> Option<usize> {
        let packed = self.cached_slot.load(Ordering::Relaxed);
        let gen_tag = (generation & 0xFFFF) << 16;
        let slot = (packed & 0xFFFF) as usize;

        if packed != u32::MAX && (packed & 0xFFFF_0000) == gen_tag {
            Some(slot)
        } else {
            None
        }
    }

    #[cfg(all(feature = "recording", target_has_atomic = "32"))]
    #[inline(always)]
    pub(crate) fn store_cached_slot(&self, generation: u32, slot: usize) {
        if let Ok(slot) = u16::try_from(slot) {
            let packed = ((generation & 0xFFFF) << 16) | u32::from(slot);
            self.cached_slot.store(packed, Ordering::Relaxed);
        }
    }
}

pub trait IntoMetricValue {
    fn into_metric_value(self) -> u64;
}

/// Emits a structured metrics snapshot directly into the active trace recorder.
///
/// Usually derived via `#[derive(inkpaper_trace::TraceMetrics)]`.
pub trait TraceMetrics {
    fn record_trace_metrics(&self);
}

macro_rules! impl_unsigned_metric_value {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl IntoMetricValue for $ty {
                #[inline(always)]
                fn into_metric_value(self) -> u64 {
                    u64::from(self)
                }
            }
        )+
    };
}

impl_unsigned_metric_value!(u8, u16, u32, u64);

impl IntoMetricValue for usize {
    #[inline(always)]
    fn into_metric_value(self) -> u64 {
        u64::try_from(self).unwrap_or(u64::MAX)
    }
}

#[doc(hidden)]
#[inline(always)]
pub fn into_metric_value<T>(value: T) -> u64
where
    T: IntoMetricValue,
{
    value.into_metric_value()
}

pub trait IntoFlowId {
    fn into_flow_id(self) -> u32;
}

macro_rules! impl_unsigned_flow_id {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl IntoFlowId for $ty {
                #[inline(always)]
                fn into_flow_id(self) -> u32 {
                    u32::from(self)
                }
            }
        )+
    };
}

impl_unsigned_flow_id!(u8, u16, u32);

impl IntoFlowId for usize {
    #[inline(always)]
    fn into_flow_id(self) -> u32 {
        u32::try_from(self).unwrap_or(u32::MAX)
    }
}

#[doc(hidden)]
#[inline(always)]
pub fn into_flow_id<T>(value: T) -> u32
where
    T: IntoFlowId,
{
    value.into_flow_id()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ValueKind {
    Unsigned = 0,
    Signed = 1,
    Bool = 2,
    Str = 3,
}

impl ValueKind {
    #[cfg(feature = "recording")]
    pub(crate) const fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::Unsigned),
            1 => Some(Self::Signed),
            2 => Some(Self::Bool),
            3 => Some(Self::Str),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Unsigned(u32),
    Signed(i32),
    Bool(bool),
    Str(&'static str),
}

impl Value {
    #[doc(hidden)]
    pub const EMPTY: Self = Self::Unsigned(0);

    pub const fn unsigned(value: u32) -> Self {
        Self::Unsigned(value)
    }

    pub const fn signed(value: i32) -> Self {
        Self::Signed(value)
    }

    pub const fn boolean(value: bool) -> Self {
        Self::Bool(value)
    }

    pub const fn str(value: &'static str) -> Self {
        Self::Str(value)
    }

    pub const fn kind(self) -> ValueKind {
        match self {
            Self::Unsigned(_) => ValueKind::Unsigned,
            Self::Signed(_) => ValueKind::Signed,
            Self::Bool(_) => ValueKind::Bool,
            Self::Str(_) => ValueKind::Str,
        }
    }

    pub const fn as_u32(self) -> Option<u32> {
        match self {
            Self::Unsigned(value) => Some(value),
            _ => None,
        }
    }

    pub const fn as_i32(self) -> Option<i32> {
        match self {
            Self::Signed(value) => Some(value),
            _ => None,
        }
    }

    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(value),
            _ => None,
        }
    }

    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }
}

pub trait IntoValue {
    fn into_value(self) -> Value;
}

const fn assert_single_line(value: &str) {
    let bytes = value.as_bytes();
    let mut index = 0;

    while index < bytes.len() {
        assert!(
            bytes[index] != b'\n' && bytes[index] != b'\r',
            "trace metadata must not contain line breaks",
        );

        index += 1;
    }
}

macro_rules! impl_unsigned_value {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl IntoValue for $ty {
                #[inline(always)]
                fn into_value(self) -> Value {
                    Value::unsigned(u32::from(self))
                }
            }
        )+
    };
}

impl_unsigned_value!(u8, u16, u32);

impl IntoValue for usize {
    #[inline(always)]
    fn into_value(self) -> Value {
        Value::unsigned(u32::try_from(self).unwrap_or(u32::MAX))
    }
}

macro_rules! impl_signed_value {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl IntoValue for $ty {
                #[inline(always)]
                fn into_value(self) -> Value {
                    Value::signed(i32::from(self))
                }
            }
        )+
    };
}

impl_signed_value!(i8, i16, i32);

impl IntoValue for isize {
    #[inline(always)]
    fn into_value(self) -> Value {
        let value = i32::try_from(self).unwrap_or(if self.is_negative() {
            i32::MIN
        } else {
            i32::MAX
        });

        Value::signed(value)
    }
}

impl IntoValue for bool {
    #[inline(always)]
    fn into_value(self) -> Value {
        Value::boolean(self)
    }
}

impl IntoValue for &'static str {
    #[inline(always)]
    fn into_value(self) -> Value {
        Value::str(self)
    }
}

#[doc(hidden)]
#[inline(always)]
pub fn into_value<T>(value: T) -> Value
where
    T: IntoValue,
{
    value.into_value()
}
