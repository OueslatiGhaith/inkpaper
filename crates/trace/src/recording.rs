use core::cell::RefCell;

#[cfg(target_has_atomic = "32")]
use core::sync::atomic::{AtomicU32, Ordering};

use critical_section::Mutex;

use crate::{
    Callsite, Field, MAX_FIELDS, Value, ValueKind,
    metadata::{MetricCallsite, MetricKind},
};

pub const TRACE_CAPACITY: usize = 256;
pub const METRIC_CAPACITY: usize = 64;
pub const MAX_TRACKS: usize = 8;

const METRIC_WORDS: usize = METRIC_CAPACITY / 64;
const STR_TABLE_CAPACITY: usize = 64;

const CYCLE_WRAP: u64 = 1u64 << 32;

const FLAG_KIND_MASK: u8 = 0b0000_0011;
const FLAG_HAS_FLOW: u8 = 0b0000_0100;

static EMPTY_FIELDS: [Field; 0] = [];
static EMPTY_CALLSITE: Callsite = Callsite::new("<empty>", "trace", &EMPTY_FIELDS);

static EMPTY_METRIC_CALLSITE: MetricCallsite =
    MetricCallsite::new("<empty>", "trace", MetricKind::Counter, "");

/// Pluggable clock and execution-track source for the trace recorder.
pub trait TraceClock: Send + Sync {
    /// Called once when `init()` installs this clock.
    fn on_init(&self) {}

    /// Nominal frequency of `now_cycles()` in Hz.
    fn cycle_hz(&self) -> u32;

    /// Monotonically increasing timestamp in `cycle_hz()` ticks.
    fn now_cycles(&self) -> u64;

    /// Current execution track (e.g. CPU core ID or thread slot), in `0..MAX_TRACKS`.
    fn track_id(&self) -> u8 {
        0
    }

    /// Human-readable name for a track ID (e.g. `"Core 0"`).
    fn track_name(&self, track_id: u8) -> &'static str {
        let _ = track_id;
        "main"
    }
}

/// Callback invoked by `flush()` with each frozen trace capture.
pub type SinkFn = fn(&TraceCapture);

type CycleClockFn = fn() -> u32;
type MonotonicClockFn = fn() -> u64;
type TrackIdFn = fn() -> u8;
type TrackNameFn = fn(u8) -> &'static str;

fn default_track_id() -> u8 {
    0
}

fn default_track_name(_: u8) -> &'static str {
    "main"
}

#[cfg(target_has_atomic = "32")]
struct CycleAnchor {
    cycles: AtomicU32,
    mono_lo: AtomicU32,
    mono_hi: AtomicU32,
}

#[cfg(target_has_atomic = "32")]
impl CycleAnchor {
    const fn new() -> Self {
        Self {
            cycles: AtomicU32::new(0),
            mono_lo: AtomicU32::new(0),
            mono_hi: AtomicU32::new(0),
        }
    }

    fn store(&self, cycles: u32, monotonic: u64) {
        self.cycles.store(cycles, Ordering::Relaxed);
        self.mono_lo.store(monotonic as u32, Ordering::Relaxed);
        self.mono_hi
            .store((monotonic >> 32) as u32, Ordering::Relaxed);
    }

    #[inline(always)]
    fn load(&self) -> (u32, u64) {
        let cycles = self.cycles.load(Ordering::Relaxed);
        let lo = u64::from(self.mono_lo.load(Ordering::Relaxed));
        let hi = u64::from(self.mono_hi.load(Ordering::Relaxed));
        (cycles, lo | (hi << 32))
    }
}

#[cfg(not(target_has_atomic = "32"))]
struct CycleAnchor {
    inner: Mutex<RefCell<(u32, u64)>>,
}

#[cfg(not(target_has_atomic = "32"))]
impl CycleAnchor {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(RefCell::new((0, 0))),
        }
    }

    fn store(&self, cycles: u32, monotonic: u64) {
        critical_section::with(|cs| {
            *self.inner.borrow(cs).borrow_mut() = (cycles, monotonic);
        });
    }

    #[inline(always)]
    fn load(&self) -> (u32, u64) {
        critical_section::with(|cs| *self.inner.borrow(cs).borrow())
    }
}

/// Combines a wrapping 32-bit hardware cycle counter with a 64-bit monotonic
/// clock so spans survive long idle periods across multiple 32-bit wraps.
pub struct CycleClock {
    cycle_clock: CycleClockFn,
    cycle_hz: u32,

    monotonic_clock: MonotonicClockFn,
    monotonic_hz: u32,

    cycles_per_tick: u32,
    cycles_rem_hz: u32,

    track_id_fn: TrackIdFn,
    track_name_fn: TrackNameFn,

    anchor: CycleAnchor,
}

impl CycleClock {
    pub const fn new(
        cycle_clock: CycleClockFn,
        cycle_hz: u32,
        monotonic_clock: MonotonicClockFn,
        monotonic_hz: u32,
    ) -> Self {
        assert!(cycle_hz > 0, "trace cycle clock frequency must be non-zero");
        assert!(
            monotonic_hz > 0,
            "trace monotonic clock frequency must be non-zero",
        );

        Self {
            cycle_clock,
            cycle_hz,
            monotonic_clock,
            monotonic_hz,
            cycles_per_tick: cycle_hz / monotonic_hz,
            cycles_rem_hz: cycle_hz % monotonic_hz,
            track_id_fn: default_track_id,
            track_name_fn: default_track_name,
            anchor: CycleAnchor::new(),
        }
    }

    pub const fn with_tracks(
        mut self,
        track_id: TrackIdFn,
        track_name: TrackNameFn,
    ) -> Self {
        self.track_id_fn = track_id;
        self.track_name_fn = track_name;
        self
    }
}

impl TraceClock for CycleClock {
    fn on_init(&self) {
        let anchor_monotonic = (self.monotonic_clock)();
        let anchor_cycles = (self.cycle_clock)();
        self.anchor.store(anchor_cycles, anchor_monotonic);
    }

    #[inline(always)]
    fn cycle_hz(&self) -> u32 {
        self.cycle_hz
    }

    #[inline(always)]
    fn now_cycles(&self) -> u64 {
        let (anchor_cycles, anchor_monotonic) = self.anchor.load();
        let raw = (self.cycle_clock)();
        let monotonic = (self.monotonic_clock)();

        let raw_delta = u64::from(raw.wrapping_sub(anchor_cycles));
        let monotonic_delta = monotonic.wrapping_sub(anchor_monotonic);

        let coarse_cycles = scale_monotonic_to_cycles(
            monotonic_delta,
            self.cycles_per_tick,
            self.cycles_rem_hz,
            self.monotonic_hz,
        );

        unwrap_cycle_counter(raw_delta, coarse_cycles)
    }

    #[inline(always)]
    fn track_id(&self) -> u8 {
        (self.track_id_fn)()
    }

    #[inline(always)]
    fn track_name(&self, track_id: u8) -> &'static str {
        (self.track_name_fn)(track_id)
    }
}

#[inline(always)]
fn scale_monotonic_to_cycles(
    monotonic_delta: u64,
    cycles_per_tick: u32,
    cycles_rem_hz: u32,
    monotonic_hz: u32,
) -> u64 {
    let whole = monotonic_delta.saturating_mul(u64::from(cycles_per_tick));
    if cycles_rem_hz == 0 {
        return whole;
    }

    let denom = u64::from(monotonic_hz);
    let rem = u64::from(cycles_rem_hz);
    let ticks_q = monotonic_delta / denom;
    let ticks_r = monotonic_delta % denom;

    whole
        .saturating_add(ticks_q.saturating_mul(rem))
        .saturating_add((ticks_r * rem) / denom)
}

#[inline(always)]
fn unwrap_cycle_counter(low_cycles: u64, coarse_cycles: u64) -> u64 {
    let epoch = coarse_cycles & !(CYCLE_WRAP - 1);
    let candidate = epoch | low_cycles;

    let mut best = candidate;
    let mut best_distance = candidate.abs_diff(coarse_cycles);

    if candidate >= CYCLE_WRAP {
        let lower = candidate - CYCLE_WRAP;
        let distance = lower.abs_diff(coarse_cycles);

        if distance < best_distance {
            best = lower;
            best_distance = distance;
        }
    }

    if let Some(upper) = candidate.checked_add(CYCLE_WRAP) {
        let distance = upper.abs_diff(coarse_cycles);

        if distance < best_distance {
            best = upper;
        }
    }

    best
}

#[cfg(target_has_atomic = "32")]
static RECORDING_ENABLED: AtomicU32 = AtomicU32::new(0);

#[cfg(not(target_has_atomic = "32"))]
static RECORDING_ENABLED: Mutex<RefCell<bool>> = Mutex::new(RefCell::new(false));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedField {
    field: Field,
    value: Value,
}

impl RecordedField {
    pub const fn name(self) -> &'static str {
        self.field.name()
    }

    pub const fn value(self) -> Value {
        self.value
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SpanKind {
    Sync = 0,
    Async = 1,
    Instant = 2,
}

impl SpanKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Async => "async",
            Self::Instant => "instant",
        }
    }

    const fn from_bits(bits: u8) -> Self {
        match bits & FLAG_KIND_MASK {
            1 => Self::Async,
            2 => Self::Instant,
            _ => Self::Sync,
        }
    }
}

struct StaticStrTable {
    entries: [Option<&'static str>; STR_TABLE_CAPACITY],
    len: usize,
}

impl StaticStrTable {
    const fn new() -> Self {
        Self {
            entries: [None; STR_TABLE_CAPACITY],
            len: 0,
        }
    }

    fn reset(&mut self) {
        self.entries = [None; STR_TABLE_CAPACITY];
        self.len = 0;
    }

    fn intern(&mut self, value: &'static str) -> u32 {
        for index in 0..self.len {
            if let Some(existing) = self.entries[index]
                && ((core::ptr::eq(existing.as_ptr(), value.as_ptr())
                    && existing.len() == value.len())
                    || existing == value)
            {
                return index as u32;
            }
        }

        if self.len >= STR_TABLE_CAPACITY {
            return u32::MAX;
        }

        let index = self.len;
        self.entries[index] = Some(value);
        self.len += 1;
        index as u32
    }

    fn resolve(&self, id: u32) -> &'static str {
        let index = id as usize;
        self.entries
            .get(index)
            .copied()
            .flatten()
            .unwrap_or("<overflow>")
    }
}

#[derive(Debug, Clone, Copy)]
struct TraceRecord {
    start_cycles: u64,
    duration_cycles: u64,

    values: [u32; MAX_FIELDS],

    callsite: &'static Callsite,
    flow_id: u32,

    value_kinds: u8,
    track_id: u8,
    depth: u8,
    flags: u8,
}

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(
        core::mem::size_of::<TraceRecord>() <= 48,
        "TraceRecord exceeded the 48-byte 32-bit target budget",
    );
};

impl TraceRecord {
    const EMPTY: Self = Self {
        start_cycles: 0,
        duration_cycles: 0,
        values: [0; MAX_FIELDS],
        callsite: &EMPTY_CALLSITE,
        flow_id: 0,
        value_kinds: 0,
        track_id: 0,
        depth: 0,
        flags: 0,
    };

    #[allow(clippy::too_many_arguments)]
    fn new(
        kind: SpanKind,
        callsite: &'static Callsite,
        track_id: u8,
        depth: u8,
        start_cycles: u64,
        duration_cycles: u64,
        flow: Option<u32>,
        values: [Value; MAX_FIELDS],
        strings: &mut StaticStrTable,
    ) -> Self {
        let mut raw_values = [0u32; MAX_FIELDS];
        let mut value_kinds = 0u8;

        let mut index = 0;
        while index < MAX_FIELDS {
            let value = values[index];
            value_kinds |= (value.kind() as u8) << (index * 2);
            raw_values[index] = match value {
                Value::Unsigned(v) => v,
                Value::Signed(v) => v as u32,
                Value::Bool(v) => u32::from(v),
                Value::Str(s) => strings.intern(s),
            };
            index += 1;
        }

        let mut flags = kind as u8;
        let flow_id = match flow {
            Some(id) => {
                flags |= FLAG_HAS_FLOW;
                id
            }
            None => 0,
        };

        Self {
            start_cycles,
            duration_cycles,
            values: raw_values,
            callsite,
            flow_id,
            value_kinds,
            track_id,
            depth,
            flags,
        }
    }

    const fn kind(self) -> SpanKind {
        SpanKind::from_bits(self.flags)
    }

    const fn flow_id(self) -> Option<u32> {
        if self.flags & FLAG_HAS_FLOW != 0 {
            Some(self.flow_id)
        } else {
            None
        }
    }

    fn decode_values(self, strings: &StaticStrTable) -> [Value; MAX_FIELDS] {
        let mut out = [Value::EMPTY; MAX_FIELDS];
        let mut index = 0;

        while index < MAX_FIELDS {
            let bits = (self.value_kinds >> (index * 2)) & 0b11;
            let raw = self.values[index];
            out[index] = match ValueKind::from_bits(bits).unwrap_or(ValueKind::Unsigned) {
                ValueKind::Unsigned => Value::Unsigned(raw),
                ValueKind::Signed => Value::Signed(raw as i32),
                ValueKind::Bool => Value::Bool(raw != 0),
                ValueKind::Str => Value::Str(strings.resolve(raw)),
            };
            index += 1;
        }

        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallsiteId(u16);

impl CallsiteId {
    pub const fn get(self) -> u16 {
        self.0
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CallsiteDefinition {
    id: CallsiteId,
    metadata: &'static crate::Metadata,
}

impl CallsiteDefinition {
    pub const fn id(self) -> CallsiteId {
        self.id
    }

    pub const fn metadata(self) -> &'static crate::Metadata {
        self.metadata
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CapturedSpan {
    callsite_id: CallsiteId,
    callsite: &'static Callsite,
    kind: SpanKind,
    track_id: u8,
    depth: u8,
    start_cycles: u64,
    duration_cycles: u64,
    flow_id: Option<u32>,
    values: [Value; MAX_FIELDS],
}

impl CapturedSpan {
    pub const fn callsite_id(self) -> CallsiteId {
        self.callsite_id
    }

    pub const fn metadata(self) -> &'static crate::Metadata {
        self.callsite.metadata()
    }

    pub const fn kind(self) -> SpanKind {
        self.kind
    }

    pub const fn track_id(self) -> u8 {
        self.track_id
    }

    pub const fn depth(self) -> u8 {
        self.depth
    }

    pub const fn start_cycles(self) -> u64 {
        self.start_cycles
    }

    pub const fn duration_cycles(self) -> u64 {
        self.duration_cycles
    }

    pub const fn flow_id(self) -> Option<u32> {
        self.flow_id
    }

    pub fn field(self, index: usize) -> Option<RecordedField> {
        let field = *self.callsite.metadata().fields().get(index)?;
        let value = *self.values.get(index)?;
        Some(RecordedField { field, value })
    }
}

#[derive(Debug, Clone, Copy)]
struct MetricRecord {
    callsite: &'static MetricCallsite,

    count: u32,
    sum: u64,
    max: u64,
    last_cycles: u64,
}

impl MetricRecord {
    const EMPTY: Self = Self {
        callsite: &EMPTY_METRIC_CALLSITE,
        count: 0,
        sum: 0,
        max: 0,
        last_cycles: 0,
    };

    const fn new(callsite: &'static MetricCallsite) -> Self {
        Self {
            callsite,
            count: 0,
            sum: 0,
            max: 0,
            last_cycles: 0,
        }
    }

    fn observe(&mut self, value: u64, at_cycles: u64) {
        self.last_cycles = at_cycles;

        match self.callsite.kind() {
            MetricKind::Counter | MetricKind::Distribution => {
                self.count = self.count.saturating_add(1);
                self.sum = self.sum.saturating_add(value);
                self.max = self.max.max(value);
            }

            MetricKind::Gauge => {
                self.count = 1;
                self.sum = value;
                self.max = value;
            }
        }
    }
}

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(
        core::mem::size_of::<MetricRecord>() <= 32,
        "MetricRecord exceeded the 32-byte 32-bit target budget",
    );
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MetricId(u16);

impl MetricId {
    pub const fn get(self) -> u16 {
        self.0
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CapturedMetric {
    id: MetricId,
    record: MetricRecord,
}

impl CapturedMetric {
    pub const fn id(self) -> MetricId {
        self.id
    }

    pub const fn metadata(self) -> &'static crate::Metadata {
        self.record.callsite.metadata()
    }

    pub const fn kind(self) -> MetricKind {
        self.record.callsite.kind()
    }

    pub const fn unit(self) -> &'static str {
        self.record.callsite.unit()
    }

    pub const fn count(self) -> u32 {
        self.record.count
    }

    pub const fn sum(self) -> u64 {
        self.record.sum
    }

    pub const fn max(self) -> u64 {
        self.record.max
    }

    pub const fn last_cycles(self) -> u64 {
        self.record.last_cycles
    }
}

struct TraceBuffer {
    records: [TraceRecord; TRACE_CAPACITY],

    record_len: usize,
    next_record: usize,
    overwritten: u64,

    metrics: [MetricRecord; METRIC_CAPACITY],
    metric_active: [u64; METRIC_WORDS],
    metric_active_count: usize,
    metric_dropped: u32,
}

impl TraceBuffer {
    const fn new() -> Self {
        Self {
            records: [TraceRecord::EMPTY; TRACE_CAPACITY],
            record_len: 0,
            next_record: 0,
            overwritten: 0,
            metrics: [MetricRecord::EMPTY; METRIC_CAPACITY],
            metric_active: [0; METRIC_WORDS],
            metric_active_count: 0,
            metric_dropped: 0,
        }
    }

    fn reset(&mut self) {
        self.record_len = 0;
        self.next_record = 0;
        self.overwritten = 0;

        for word_index in 0..METRIC_WORDS {
            let mut bits = self.metric_active[word_index];
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let slot = word_index * 64 + bit;
                self.metrics[slot] = MetricRecord::EMPTY;
                bits &= bits - 1;
            }
            self.metric_active[word_index] = 0;
        }
        self.metric_active_count = 0;
        self.metric_dropped = 0;
    }

    fn push_span(&mut self, record: TraceRecord) {
        self.records[self.next_record] = record;
        self.next_record = (self.next_record + 1) % TRACE_CAPACITY;

        if self.record_len < TRACE_CAPACITY {
            self.record_len += 1;
        } else {
            self.overwritten = self.overwritten.saturating_add(1);
        }
    }

    fn record(&self, logical_index: usize) -> Option<TraceRecord> {
        if logical_index >= self.record_len {
            return None;
        }

        let oldest = if self.record_len < TRACE_CAPACITY {
            0
        } else {
            self.next_record
        };

        let physical_index = (oldest + logical_index) % TRACE_CAPACITY;
        self.records.get(physical_index).copied()
    }

    fn observe_metric_slot(
        &mut self,
        slot: usize,
        callsite: &'static MetricCallsite,
        value: u64,
        at_cycles: u64,
    ) {
        let word = slot / 64;
        let mask = 1u64 << (slot % 64);

        if self.metric_active[word] & mask == 0 {
            self.metric_active[word] |= mask;
            self.metrics[slot] = MetricRecord::new(callsite);
            self.metric_active_count += 1;
        }

        self.metrics[slot].observe(value, at_cycles);
    }

    fn nth_active_metric(&self, mut logical_index: usize) -> Option<(usize, MetricRecord)> {
        if logical_index >= self.metric_active_count {
            return None;
        }

        for word_index in 0..METRIC_WORDS {
            let mut bits = self.metric_active[word_index];
            let count = bits.count_ones() as usize;
            if logical_index >= count {
                logical_index -= count;
                continue;
            }

            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                if logical_index == 0 {
                    let slot = word_index * 64 + bit;
                    return Some((slot, self.metrics[slot]));
                }
                logical_index -= 1;
                bits &= bits - 1;
            }
        }

        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrozenCapture {
    buffer_index: usize,
    capture_id: u32,
}

struct TraceState {
    clock: Option<&'static dyn TraceClock>,
    sink: Option<SinkFn>,

    generation: u32,
    depths: [u8; MAX_TRACKS],

    active_buffer: usize,
    frozen: Option<FrozenCapture>,
    next_capture_id: u32,

    metric_callsites: [Option<&'static MetricCallsite>; METRIC_CAPACITY],
    metric_callsite_len: usize,

    strings: StaticStrTable,

    buffers: [TraceBuffer; 2],
}

impl TraceState {
    const fn new() -> Self {
        Self {
            clock: None,
            sink: None,

            generation: 0,
            depths: [0; MAX_TRACKS],

            active_buffer: 0,
            frozen: None,
            next_capture_id: 0,

            metric_callsites: [None; METRIC_CAPACITY],
            metric_callsite_len: 0,

            strings: StaticStrTable::new(),

            buffers: [TraceBuffer::new(), TraceBuffer::new()],
        }
    }

    fn metric_slot(&mut self, callsite: &'static MetricCallsite) -> Option<usize> {
        #[cfg(target_has_atomic = "32")]
        if let Some(slot) = callsite.cached_slot(self.generation) {
            return Some(slot);
        }

        for index in 0..self.metric_callsite_len {
            if let Some(existing) = self.metric_callsites[index]
                && core::ptr::eq(existing, callsite)
            {
                #[cfg(target_has_atomic = "32")]
                callsite.store_cached_slot(self.generation, index);
                return Some(index);
            }
        }

        if self.metric_callsite_len >= METRIC_CAPACITY {
            return None;
        }

        let slot = self.metric_callsite_len;
        self.metric_callsites[slot] = Some(callsite);
        self.metric_callsite_len += 1;

        #[cfg(target_has_atomic = "32")]
        callsite.store_cached_slot(self.generation, slot);

        Some(slot)
    }
}

static TRACE: Mutex<RefCell<TraceState>> = Mutex::new(RefCell::new(TraceState::new()));

#[cfg(target_has_atomic = "32")]
#[inline(always)]
fn set_recording_enabled(enabled: bool) {
    RECORDING_ENABLED.store(u32::from(enabled), Ordering::Release);
}

#[cfg(not(target_has_atomic = "32"))]
#[inline(always)]
fn set_recording_enabled(enabled: bool) {
    critical_section::with(|cs| {
        *RECORDING_ENABLED.borrow(cs).borrow_mut() = enabled;
    });
}

#[cfg(target_has_atomic = "32")]
#[inline(always)]
pub(crate) fn is_recording() -> bool {
    RECORDING_ENABLED.load(Ordering::Relaxed) != 0
}

#[cfg(not(target_has_atomic = "32"))]
#[inline(always)]
pub(crate) fn is_recording() -> bool {
    critical_section::with(|cs| *RECORDING_ENABLED.borrow(cs).borrow())
}

#[inline(always)]
fn clamp_track(track_id: u8) -> u8 {
    if usize::from(track_id) < MAX_TRACKS {
        track_id
    } else {
        (MAX_TRACKS - 1) as u8
    }
}

/// Initializes the global trace recorder with a pluggable clock and optional sink.
pub fn init(clock: &'static dyn TraceClock, sink: Option<SinkFn>) {
    assert!(
        clock.cycle_hz() > 0,
        "trace clock frequency must be non-zero",
    );

    clock.on_init();

    critical_section::with(|cs| {
        let mut state = TRACE.borrow(cs).borrow_mut();

        let mut generation = state.generation.wrapping_add(1);
        if generation == 0 {
            generation = 1;
        }

        state.clock = Some(clock);
        state.sink = sink;
        state.generation = generation;
        state.depths = [0; MAX_TRACKS];
        state.active_buffer = 0;
        state.frozen = None;
        state.next_capture_id = 0;
        state.metric_callsites = [None; METRIC_CAPACITY];
        state.metric_callsite_len = 0;
        state.strings.reset();
        state.buffers[0].reset();
        state.buffers[1].reset();
    });

    crate::text::reset_definitions();

    set_recording_enabled(true);
}

pub struct TraceCapture {
    capture_id: u32,
    clock_hz: u32,
    captured_at_cycles: u64,

    spans: usize,
    overwritten: u64,

    metrics: usize,
    metric_dropped: u32,

    buffer_index: usize,
}

impl TraceCapture {
    pub const fn id(&self) -> u32 {
        self.capture_id
    }

    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    pub const fn captured_at_cycles(&self) -> u64 {
        self.captured_at_cycles
    }

    pub const fn spans(&self) -> usize {
        self.spans
    }

    pub const fn overwritten(&self) -> u64 {
        self.overwritten
    }

    pub const fn metrics(&self) -> usize {
        self.metrics
    }

    pub const fn metric_dropped(&self) -> u32 {
        self.metric_dropped
    }

    pub const fn is_empty(&self) -> bool {
        self.spans == 0
            && self.metrics == 0
            && self.overwritten == 0
            && self.metric_dropped == 0
    }

    pub fn track_name(&self, track_id: u8) -> &'static str {
        critical_section::with(|cs| {
            let state = TRACE.borrow(cs).borrow();
            match state.clock {
                Some(clock) => clock.track_name(track_id),
                None => "main",
            }
        })
    }

    pub fn entry(&self, index: usize) -> Option<CaptureEntry> {
        critical_section::with(|cs| {
            let state = TRACE.borrow(cs).borrow();

            if !self.matches(&state) || index >= self.spans {
                return None;
            }

            let buffer = state.buffers.get(self.buffer_index)?;
            let record = buffer.record(index)?;
            let callsite_id = callsite_id_for(buffer, index)?;

            let definition = if usize::from(callsite_id.get()) == index {
                Some(CallsiteDefinition {
                    id: callsite_id,
                    metadata: record.callsite.metadata(),
                })
            } else {
                None
            };

            let values = record.decode_values(&state.strings);

            Some(CaptureEntry {
                definition,
                span: CapturedSpan {
                    callsite_id,
                    callsite: record.callsite,
                    kind: record.kind(),
                    track_id: record.track_id,
                    depth: record.depth,
                    start_cycles: record.start_cycles,
                    duration_cycles: record.duration_cycles,
                    flow_id: record.flow_id(),
                    values,
                },
            })
        })
    }

    pub fn span(&self, index: usize) -> Option<CapturedSpan> {
        self.entry(index).map(CaptureEntry::span)
    }

    pub fn definition_at(&self, index: usize) -> Option<CallsiteDefinition> {
        self.entry(index).and_then(CaptureEntry::definition)
    }

    pub fn metric(&self, index: usize) -> Option<CapturedMetric> {
        critical_section::with(|cs| {
            let state = TRACE.borrow(cs).borrow();

            if !self.matches(&state) || index >= self.metrics {
                return None;
            }

            let buffer = state.buffers.get(self.buffer_index)?;
            let (slot, record) = buffer.nth_active_metric(index)?;
            let id = MetricId(u16::try_from(slot).ok()?);

            Some(CapturedMetric { id, record })
        })
    }

    fn matches(&self, state: &TraceState) -> bool {
        state.frozen
            == Some(FrozenCapture {
                buffer_index: self.buffer_index,
                capture_id: self.capture_id,
            })
    }
}

impl Drop for TraceCapture {
    fn drop(&mut self) {
        critical_section::with(|cs| {
            let mut state = TRACE.borrow(cs).borrow_mut();

            let frozen = FrozenCapture {
                buffer_index: self.buffer_index,
                capture_id: self.capture_id,
            };

            if state.frozen != Some(frozen) {
                return;
            }

            state.buffers[self.buffer_index].reset();
            state.frozen = None;
        });
    }
}

/// Freezes the active buffer and swaps in the alternate buffer without stopping recording.
pub fn capture() -> Option<TraceCapture> {
    if !is_recording() {
        return None;
    }

    critical_section::with(|cs| {
        let mut state = TRACE.borrow(cs).borrow_mut();

        if state.frozen.is_some() {
            return None;
        }

        let clock = state.clock?;
        let captured_at_cycles = clock.now_cycles();

        let frozen_buffer = state.active_buffer;
        let next_buffer = frozen_buffer ^ 1;

        state.buffers[next_buffer].reset();
        state.active_buffer = next_buffer;

        let mut capture_id = state.next_capture_id.wrapping_add(1);
        if capture_id == 0 {
            capture_id = 1;
        }
        state.next_capture_id = capture_id;

        let buffer = &state.buffers[frozen_buffer];

        let capture = TraceCapture {
            capture_id,
            clock_hz: clock.cycle_hz(),
            captured_at_cycles,
            spans: buffer.record_len,
            overwritten: buffer.overwritten,
            metrics: buffer.metric_active_count,
            metric_dropped: buffer.metric_dropped,
            buffer_index: frozen_buffer,
        };

        state.frozen = Some(FrozenCapture {
            buffer_index: frozen_buffer,
            capture_id,
        });

        Some(capture)
    })
}

/// Discards any buffered, unflushed spans and metrics in the active buffer.
pub fn clear() {
    if !is_recording() {
        return;
    }

    critical_section::with(|cs| {
        let mut state = TRACE.borrow(cs).borrow_mut();
        let active = state.active_buffer;
        state.buffers[active].reset();
        if state.frozen.is_none() {
            state.strings.reset();
        }
    });
}

/// Captures any recorded trace data and forwards it to the registered sink.
///
/// Returns `true` if a non-empty capture was flushed to a sink.
pub fn flush() -> bool {
    if !is_recording() {
        return false;
    }

    let sink = critical_section::with(|cs| TRACE.borrow(cs).borrow().sink);
    let Some(sink) = sink else {
        return false;
    };

    let Some(captured) = capture() else {
        return false;
    };

    if captured.is_empty() {
        return false;
    }

    sink(&captured);
    true
}

#[derive(Debug, Clone, Copy)]
pub struct CaptureEntry {
    definition: Option<CallsiteDefinition>,
    span: CapturedSpan,
}

impl CaptureEntry {
    pub const fn definition(self) -> Option<CallsiteDefinition> {
        self.definition
    }

    pub const fn span(self) -> CapturedSpan {
        self.span
    }
}

fn callsite_id_for(buffer: &TraceBuffer, index: usize) -> Option<CallsiteId> {
    let record = buffer.record(index)?;

    for candidate_index in 0..=index {
        let candidate = buffer.record(candidate_index)?;

        if core::ptr::eq(candidate.callsite, record.callsite) {
            return Some(CallsiteId(u16::try_from(candidate_index).ok()?));
        }
    }

    None
}

#[inline(always)]
pub(crate) fn record_event(
    callsite: &'static Callsite,
    flow: Option<u32>,
    values: [Value; MAX_FIELDS],
) {
    if !is_recording() {
        return;
    }

    critical_section::with(|cs| {
        let mut state = TRACE.borrow(cs).borrow_mut();

        let Some(clock) = state.clock else {
            return;
        };

        let track_id = clamp_track(clock.track_id());
        let at_cycles = clock.now_cycles();
        let record = TraceRecord::new(
            SpanKind::Instant,
            callsite,
            track_id,
            0,
            at_cycles,
            0,
            flow,
            values,
            &mut state.strings,
        );

        let active = state.active_buffer;
        state.buffers[active].push_span(record);
    });
}

#[inline(always)]
pub(crate) fn observe_metric(callsite: &'static MetricCallsite, value: u64) {
    record_metric(callsite, value, None);
}

fn observe_metric_for_generation(generation: u32, callsite: &'static MetricCallsite, value: u64) {
    record_metric(callsite, value, Some(generation));
}

fn record_metric(callsite: &'static MetricCallsite, value: u64, expected_generation: Option<u32>) {
    if !is_recording() {
        return;
    }

    critical_section::with(|cs| {
        let mut state = TRACE.borrow(cs).borrow_mut();

        let Some(clock) = state.clock else {
            return;
        };

        if let Some(generation) = expected_generation
            && state.generation != generation
        {
            return;
        }

        let at_cycles = clock.now_cycles();
        let active = state.active_buffer;

        if let Some(slot) = state.metric_slot(callsite) {
            state.buffers[active].observe_metric_slot(slot, callsite, value, at_cycles);
        } else {
            state.buffers[active].metric_dropped =
                state.buffers[active].metric_dropped.saturating_add(1);
        }
    });
}

pub struct Span {
    generation: u32,
    callsite: &'static Callsite,
    clock: Option<&'static dyn TraceClock>,
    start_cycles: u64,
    flow: Option<u32>,
    values: [Value; MAX_FIELDS],
    track_id: u8,
    depth: u8,
}

impl Span {
    pub const fn disabled() -> Self {
        Self {
            generation: 0,
            callsite: &EMPTY_CALLSITE,
            clock: None,
            start_cycles: 0,
            flow: None,
            values: [Value::EMPTY; MAX_FIELDS],
            track_id: 0,
            depth: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn start(
        callsite: &'static Callsite,
        flow: Option<u32>,
        values: [Value; MAX_FIELDS],
    ) -> Self {
        if !is_recording() {
            return Self::disabled();
        }

        critical_section::with(|cs| {
            let mut state = TRACE.borrow(cs).borrow_mut();

            let Some(clock) = state.clock else {
                return Self::disabled();
            };

            let track_id = clamp_track(clock.track_id());
            let depth = state.depths[usize::from(track_id)];
            state.depths[usize::from(track_id)] = depth.saturating_add(1);

            Self {
                generation: state.generation,
                callsite,
                clock: Some(clock),
                start_cycles: clock.now_cycles(),
                flow,
                values,
                track_id,
                depth,
            }
        })
    }
}

impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        let Some(clock) = self.clock else {
            return;
        };

        let ended_at = clock.now_cycles();
        let duration_cycles = ended_at.saturating_sub(self.start_cycles);

        critical_section::with(|cs| {
            let mut state = TRACE.borrow(cs).borrow_mut();

            if state.generation != self.generation {
                return;
            }

            state.depths[usize::from(self.track_id)] = self.depth;

            let record = TraceRecord::new(
                SpanKind::Sync,
                self.callsite,
                self.track_id,
                self.depth,
                self.start_cycles,
                duration_cycles,
                self.flow,
                self.values,
                &mut state.strings,
            );

            let active = state.active_buffer;
            state.buffers[active].push_span(record);
        });
    }
}

pub struct AsyncSpan {
    generation: u32,
    callsite: &'static Callsite,
    clock: Option<&'static dyn TraceClock>,
    start_cycles: u64,
    flow: Option<u32>,
    values: [Value; MAX_FIELDS],
    track_id: u8,
}

impl AsyncSpan {
    pub const fn disabled() -> Self {
        Self {
            generation: 0,
            callsite: &EMPTY_CALLSITE,
            clock: None,
            start_cycles: 0,
            flow: None,
            values: [Value::EMPTY; MAX_FIELDS],
            track_id: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn start(
        callsite: &'static Callsite,
        flow: Option<u32>,
        values: [Value; MAX_FIELDS],
    ) -> Self {
        if !is_recording() {
            return Self::disabled();
        }

        critical_section::with(|cs| {
            let state = TRACE.borrow(cs).borrow();

            let Some(clock) = state.clock else {
                return Self::disabled();
            };

            let track_id = clamp_track(clock.track_id());

            Self {
                generation: state.generation,
                callsite,
                clock: Some(clock),
                start_cycles: clock.now_cycles(),
                flow,
                values,
                track_id,
            }
        })
    }
}

impl Drop for AsyncSpan {
    #[inline(always)]
    fn drop(&mut self) {
        let Some(clock) = self.clock else {
            return;
        };

        let ended_at = clock.now_cycles();
        let duration_cycles = ended_at.saturating_sub(self.start_cycles);

        critical_section::with(|cs| {
            let mut state = TRACE.borrow(cs).borrow_mut();

            if state.generation != self.generation {
                return;
            }

            let record = TraceRecord::new(
                SpanKind::Async,
                self.callsite,
                self.track_id,
                0,
                self.start_cycles,
                duration_cycles,
                self.flow,
                self.values,
                &mut state.strings,
            );

            let active = state.active_buffer;
            state.buffers[active].push_span(record);
        });
    }
}

pub struct MetricTimer {
    generation: u32,
    callsite: &'static MetricCallsite,
    clock: Option<&'static dyn TraceClock>,
    start_cycles: u64,
}

impl MetricTimer {
    pub const fn disabled() -> Self {
        Self {
            generation: 0,
            callsite: &EMPTY_METRIC_CALLSITE,
            clock: None,
            start_cycles: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn start(callsite: &'static MetricCallsite) -> Self {
        if !is_recording() {
            return Self::disabled();
        }

        critical_section::with(|cs| {
            let state = TRACE.borrow(cs).borrow();

            let Some(clock) = state.clock else {
                return Self::disabled();
            };

            Self {
                generation: state.generation,
                callsite,
                clock: Some(clock),
                start_cycles: clock.now_cycles(),
            }
        })
    }
}

impl Drop for MetricTimer {
    #[inline(always)]
    fn drop(&mut self) {
        let Some(clock) = self.clock else {
            return;
        };

        let ended_at = clock.now_cycles();
        let duration = ended_at.saturating_sub(self.start_cycles);

        observe_metric_for_generation(self.generation, self.callsite, duration);
    }
}

#[cfg(test)]
pub(crate) static GLOBAL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    GLOBAL_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
fn reset_for_test() {
    set_recording_enabled(false);

    critical_section::with(|cs| {
        *TRACE.borrow(cs).borrow_mut() = TraceState::new();
    });
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};

    use std::string::String;

    use crate::{
        CycleClock, MetricKind, SpanKind, TraceCapture, capture, flush, init,
        recording::test_lock,
    };

    static CYCLE_CLOCK: AtomicU32 = AtomicU32::new(0);
    static MONOTONIC_CLOCK: AtomicU64 = AtomicU64::new(0);
    static TRACK_ID: AtomicU8 = AtomicU8::new(0);
    static FIELD_EVALUATIONS: AtomicU32 = AtomicU32::new(0);
    static FLUSHED_SPANS: AtomicU32 = AtomicU32::new(0);

    fn cycle_clock() -> u32 {
        CYCLE_CLOCK.load(Ordering::Relaxed)
    }

    fn monotonic_clock() -> u64 {
        MONOTONIC_CLOCK.load(Ordering::Relaxed)
    }

    fn track_id() -> u8 {
        TRACK_ID.load(Ordering::Relaxed)
    }

    fn track_name(id: u8) -> &'static str {
        match id {
            0 => "Core 0",
            1 => "Core 1",
            _ => "other",
        }
    }

    static TEST_CLOCK: CycleClock =
        CycleClock::new(cycle_clock, 240_000_000, monotonic_clock, 1_000_000)
            .with_tracks(track_id, track_name);

    static ONE_MHZ_CLOCK: CycleClock =
        CycleClock::new(cycle_clock, 1_000_000, monotonic_clock, 1_000_000);

    fn test_sink(capture: &TraceCapture) {
        FLUSHED_SPANS.fetch_add(capture.spans() as u32, Ordering::Relaxed);
    }

    fn evaluated_field() -> u32 {
        FIELD_EVALUATIONS.fetch_add(1, Ordering::Relaxed);
        7
    }

    fn reset() {
        super::reset_for_test();

        CYCLE_CLOCK.store(0, Ordering::Relaxed);
        MONOTONIC_CLOCK.store(0, Ordering::Relaxed);
        TRACK_ID.store(0, Ordering::Relaxed);
        FIELD_EVALUATIONS.store(0, Ordering::Relaxed);
        FLUSHED_SPANS.store(0, Ordering::Relaxed);
    }

    fn init_trace() {
        init(&TEST_CLOCK, None);
    }

    #[test]
    fn records_nested_spans_continuously() {
        let _test = test_lock();
        reset();
        CYCLE_CLOCK.store(100, Ordering::Relaxed);
        init_trace();

        CYCLE_CLOCK.store(110, Ordering::Relaxed);
        let outer = crate::span!(target: "ui.render", "render", flow: 42u32, frame = 42u32);

        CYCLE_CLOCK.store(120, Ordering::Relaxed);
        let inner = crate::span!(
            target: "ui.text",
            "shape",
            bytes = 12usize,
            cached = true,
            phase = "fast",
            delta = -3i32,
        );

        CYCLE_CLOCK.store(150, Ordering::Relaxed);
        drop(inner);

        CYCLE_CLOCK.store(170, Ordering::Relaxed);
        drop(outer);

        let capture = capture().unwrap();
        assert_eq!(capture.spans(), 2);
        assert_eq!(capture.overwritten(), 0);

        let inner = capture.span(0).unwrap();
        assert_eq!(inner.metadata().target(), "ui.text");
        assert_eq!(inner.start_cycles(), 20);
        assert_eq!(inner.duration_cycles(), 30);
        assert_eq!(inner.depth(), 1);
        assert_eq!(inner.flow_id(), None);
        assert_eq!(inner.field(0).unwrap().value().as_u32(), Some(12));
        assert_eq!(inner.field(1).unwrap().value().as_bool(), Some(true));
        assert_eq!(inner.field(2).unwrap().value().as_str(), Some("fast"));
        assert_eq!(inner.field(3).unwrap().value().as_i32(), Some(-3));

        let outer = capture.span(1).unwrap();
        assert_eq!(outer.start_cycles(), 10);
        assert_eq!(outer.duration_cycles(), 60);
        assert_eq!(outer.depth(), 0);
        assert_eq!(outer.flow_id(), Some(42));
    }

    #[test]
    fn tracks_have_independent_nesting_depths() {
        let _test = test_lock();
        reset();
        init_trace();

        TRACK_ID.store(0, Ordering::Relaxed);
        let core0_outer = crate::span!(target: "ui", "render");

        TRACK_ID.store(1, Ordering::Relaxed);
        let core1_outer = crate::span!(target: "io", "read");
        let core1_inner = crate::span!(target: "io", "dma");

        TRACK_ID.store(0, Ordering::Relaxed);
        let core0_inner = crate::span!(target: "ui", "paint");

        drop(core0_inner);
        drop(core1_inner);
        drop(core1_outer);
        drop(core0_outer);

        let capture = capture().unwrap();
        assert_eq!(capture.spans(), 4);

        let s0 = capture.span(0).unwrap();
        assert_eq!(s0.track_id(), 0);
        assert_eq!(s0.depth(), 1);

        let s1 = capture.span(1).unwrap();
        assert_eq!(s1.track_id(), 1);
        assert_eq!(s1.depth(), 1);

        let s2 = capture.span(2).unwrap();
        assert_eq!(s2.track_id(), 1);
        assert_eq!(s2.depth(), 0);

        let s3 = capture.span(3).unwrap();
        assert_eq!(s3.track_id(), 0);
        assert_eq!(s3.depth(), 0);
        assert_eq!(capture.track_name(0), "Core 0");
        assert_eq!(capture.track_name(1), "Core 1");
    }

    #[test]
    fn records_instant_events_with_flow_and_strings() {
        let _test = test_lock();
        reset();
        init_trace();

        CYCLE_CLOCK.store(50, Ordering::Relaxed);
        crate::event!(target: "input", "button", flow: 7u32, key = "right");

        let capture = capture().unwrap();
        assert_eq!(capture.spans(), 1);

        let ev = capture.span(0).unwrap();
        assert_eq!(ev.kind(), SpanKind::Instant);
        assert_eq!(ev.start_cycles(), 50);
        assert_eq!(ev.duration_cycles(), 0);
        assert_eq!(ev.flow_id(), Some(7));
        assert_eq!(ev.field(0).unwrap().name(), "key");
        assert_eq!(ev.field(0).unwrap().value().as_str(), Some("right"));
    }

    #[test]
    fn flush_skips_empty_captures_and_invokes_sink() {
        let _test = test_lock();
        reset();
        init(&TEST_CLOCK, Some(test_sink));

        assert!(!flush());
        assert_eq!(FLUSHED_SPANS.load(Ordering::Relaxed), 0);

        {
            let _s = crate::span!(target: "test", "work");
        }

        assert!(flush());
        assert_eq!(FLUSHED_SPANS.load(Ordering::Relaxed), 1);

        assert!(!flush());
        assert_eq!(FLUSHED_SPANS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn capture_does_not_stop_recording() {
        let _test = test_lock();
        reset();
        init_trace();

        CYCLE_CLOCK.store(10, Ordering::Relaxed);
        let first = crate::span!(target: "test", "first");
        CYCLE_CLOCK.store(20, Ordering::Relaxed);
        drop(first);

        let first_capture = capture().unwrap();
        assert_eq!(first_capture.spans(), 1);

        CYCLE_CLOCK.store(30, Ordering::Relaxed);
        let second = crate::span!(target: "test", "second");
        CYCLE_CLOCK.store(40, Ordering::Relaxed);
        drop(second);

        assert!(capture().is_none());
        drop(first_capture);

        let second_capture = capture().unwrap();
        assert_eq!(second_capture.spans(), 1);
        assert_eq!(second_capture.span(0).unwrap().metadata().name(), "second");
    }

    #[test]
    fn span_can_cross_capture_boundary() {
        let _test = test_lock();
        reset();
        init_trace();

        CYCLE_CLOCK.store(10, Ordering::Relaxed);
        let span = crate::span!(target: "test", "cross_boundary");
        CYCLE_CLOCK.store(20, Ordering::Relaxed);

        let first_capture = capture().unwrap();
        assert_eq!(first_capture.spans(), 0);

        CYCLE_CLOCK.store(40, Ordering::Relaxed);
        drop(span);
        drop(first_capture);

        let second_capture = capture().unwrap();
        let span = second_capture.span(0).unwrap();
        assert_eq!(span.start_cycles(), 10);
        assert_eq!(span.duration_cycles(), 30);
    }

    #[test]
    fn ring_keeps_most_recent_spans() {
        let _test = test_lock();
        reset();
        init_trace();

        for index in 0..=super::TRACE_CAPACITY {
            let start = u32::try_from(index * 2).unwrap();
            CYCLE_CLOCK.store(start, Ordering::Relaxed);

            let span = crate::span!(
                target: "test",
                "ring",
                index = u32::try_from(index).unwrap(),
            );

            CYCLE_CLOCK.store(start + 1, Ordering::Relaxed);
            drop(span);
        }

        let capture = capture().unwrap();
        assert_eq!(capture.spans(), super::TRACE_CAPACITY);
        assert_eq!(capture.overwritten(), 1);

        let oldest = capture.span(0).unwrap();
        assert_eq!(oldest.field(0).unwrap().value().as_u32(), Some(1));
    }

    #[test]
    fn long_idle_across_multiple_cycle_wraps_is_preserved() {
        let _test = test_lock();
        reset();

        CYCLE_CLOCK.store(100, Ordering::Relaxed);
        MONOTONIC_CLOCK.store(1_000, Ordering::Relaxed);
        init(&ONE_MHZ_CLOCK, None);

        let elapsed = 2 * (1u64 << 32) + 50;
        MONOTONIC_CLOCK.store(1_000 + elapsed, Ordering::Relaxed);
        CYCLE_CLOCK.store(150, Ordering::Relaxed);

        let span = crate::span!(target: "test", "after_idle");

        MONOTONIC_CLOCK.store(1_000 + elapsed + 10, Ordering::Relaxed);
        CYCLE_CLOCK.store(160, Ordering::Relaxed);
        drop(span);

        let capture = capture().unwrap();
        let span = capture.span(0).unwrap();
        assert_eq!(span.start_cycles(), elapsed);
        assert_eq!(span.duration_cycles(), 10);
    }

    #[test]
    fn aggregates_metrics_with_timestamps_and_units() {
        let _test = test_lock();
        reset();
        init_trace();

        fn record_bytes(value: u32) {
            crate::counter!(target: "display.io", "bytes", value, unit: "bytes");
        }

        CYCLE_CLOCK.store(10, Ordering::Relaxed);
        record_bytes(100);
        CYCLE_CLOCK.store(25, Ordering::Relaxed);
        record_bytes(300);

        let capture = capture().unwrap();
        assert_eq!(capture.metrics(), 1);

        let metric = capture.metric(0).unwrap();
        assert_eq!(metric.kind(), MetricKind::Counter);
        assert_eq!(metric.unit(), "bytes");
        assert_eq!(metric.count(), 2);
        assert_eq!(metric.sum(), 400);
        assert_eq!(metric.max(), 300);
        assert_eq!(metric.last_cycles(), 25);
    }

    #[test]
    fn metric_timer_survives_capture_boundary() {
        let _test = test_lock();
        reset();
        init_trace();

        CYCLE_CLOCK.store(10, Ordering::Relaxed);
        let timer = crate::timer!(target: "reader.pagination", "measure_text");

        CYCLE_CLOCK.store(20, Ordering::Relaxed);
        let first = capture().unwrap();
        assert_eq!(first.metrics(), 0);

        CYCLE_CLOCK.store(50, Ordering::Relaxed);
        drop(timer);
        drop(first);

        let second = capture().unwrap();
        let metric = second.metric(0).unwrap();
        assert_eq!(metric.count(), 1);
        assert_eq!(metric.sum(), 40);
        assert_eq!(metric.last_cycles(), 50);
    }

    #[test]
    fn values_are_not_evaluated_before_init() {
        let _test = test_lock();
        reset();

        let span = crate::span!(target: "test", "disabled", value = evaluated_field());
        drop(span);

        crate::event!(target: "test", "disabled_event", value = evaluated_field());
        crate::counter!(target: "test", "disabled_counter", evaluated_field());
        crate::gauge!(target: "test", "disabled_gauge", evaluated_field());

        assert_eq!(FIELD_EVALUATIONS.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn gauge_keeps_latest_u64_value() {
        let _test = test_lock();
        reset();
        init_trace();

        fn record_bytes(value: u64) {
            crate::gauge!(target: "test.gauge", "bytes", value, unit: "bytes");
        }

        record_bytes(12);
        let large = u64::from(u32::MAX).saturating_add(123);
        record_bytes(large);

        let capture = capture().unwrap();
        assert_eq!(capture.metrics(), 1);

        let metric = capture.metric(0).unwrap();
        assert_eq!(metric.kind(), MetricKind::Gauge);
        assert_eq!(metric.unit(), "bytes");
        assert_eq!(metric.count(), 1);
        assert_eq!(metric.sum(), large);
        assert_eq!(metric.max(), large);
    }

    #[test]
    fn text_transport_reuses_run_scoped_definitions() {
        let _test = test_lock();
        reset();
        init_trace();

        fn record() {
            let span = crate::span!(target: "test.transport", "work", value = 7u32);
            drop(span);
        }

        record();
        let first_capture = capture().unwrap();
        let mut first_text = String::new();
        crate::write_text_capture(&first_capture, &mut first_text).unwrap();
        drop(first_capture);

        assert!(first_text.contains("trace/v5 track id=0 name=6:Core 0"));
        assert!(first_text.contains("trace/v5 define id=0"));

        record();
        let second_capture = capture().unwrap();
        let mut second_text = String::new();
        crate::write_text_capture(&second_capture, &mut second_text).unwrap();

        assert!(!second_text.contains("trace/v5 track "));
        assert!(!second_text.contains("trace/v5 define "));
        assert!(second_text.contains("trace/v5 span id=0"));
    }

    #[cfg(feature = "std")]
    #[test]
    fn text_reset_starts_standalone_session_after_truncated_capture() {
        let _test = test_lock();
        reset();
        init_trace();

        fn record_work() {
            let span = crate::span!(target: "test.attach", "render", frame = 1u32);
            drop(span);
            crate::counter!(target: "test.attach", "ops", 3u32);
        }

        // First capture emits definitions.
        record_work();
        let first = capture().unwrap();
        let mut discarded = String::new();
        crate::write_text_capture(&first, &mut discarded).unwrap();
        drop(first);

        // Simulate buffered pre-attach work that should be discarded on clear().
        record_work();
        crate::clear();

        // Simulate an RTT log containing a truncated earlier capture with undefined callsite
        // followed by a reset boundary and a fresh post-reset capture.
        let mut log = String::from(
            "trace/v5 capture id=3 hz=240000000 at=100 spans=5 overwritten=0 metrics=0 metric_dropped=0\n\
             21:45:18.403: trace/v5 span id=9 kind=instant track=0 depth=0 start=10 cycles=0 flow=- values=0\n",
        );

        crate::write_text_reset(&mut log).unwrap();

        record_work();
        let post_reset = capture().unwrap();
        crate::write_text_capture(&post_reset, &mut log).unwrap();
        drop(post_reset);

        let parsed = crate::parse_captures(&log).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].spans.len(), 1);
        assert_eq!(parsed[0].metrics.len(), 1);
        assert_eq!(parsed[0].tracks.get(&0).map(String::as_str), Some("Core 0"));
        assert_eq!(parsed[0].callsites[&0].name, "render");
        assert_eq!(parsed[0].metric_definitions[&0].name, "ops");
    }
}
