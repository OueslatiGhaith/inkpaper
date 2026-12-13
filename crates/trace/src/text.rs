use core::{
    cell::RefCell,
    fmt::{self, Write},
    ptr,
};

use critical_section::Mutex;

use crate::{
    CapturedMetric, CapturedSpan, METRIC_CAPACITY, Metadata, MetricKind, TRACE_CAPACITY,
    TraceCapture, Value,
};

const METRIC_WORDS: usize = METRIC_CAPACITY / 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncodeError {
    StaleCapture,
    DefinitionCapacity,
    Write,
}

impl From<fmt::Error> for TextEncodeError {
    fn from(_: fmt::Error) -> Self {
        Self::Write
    }
}

struct DefinitionTable<const N: usize> {
    entries: [Option<&'static Metadata>; N],
    len: usize,
}

impl<const N: usize> DefinitionTable<N> {
    const fn new() -> Self {
        Self {
            entries: [None; N],
            len: 0,
        }
    }

    fn id_for(&mut self, metadata: &'static Metadata) -> Result<(u16, bool), TextEncodeError> {
        for index in 0..self.len {
            let Some(existing) = self.entries[index] else {
                continue;
            };

            if ptr::eq(existing, metadata) {
                let id = u16::try_from(index).map_err(|_| TextEncodeError::DefinitionCapacity)?;
                return Ok((id, false));
            }
        }

        if self.len >= N {
            return Err(TextEncodeError::DefinitionCapacity);
        }

        let id = u16::try_from(self.len).map_err(|_| TextEncodeError::DefinitionCapacity)?;
        self.entries[self.len] = Some(metadata);
        self.len += 1;
        Ok((id, true))
    }
}

struct TextDefinitions {
    tracks_emitted: u8,
    spans: DefinitionTable<TRACE_CAPACITY>,
    metrics_emitted: [u64; METRIC_WORDS],
}

impl TextDefinitions {
    const fn new() -> Self {
        Self {
            tracks_emitted: 0,
            spans: DefinitionTable::new(),
            metrics_emitted: [0; METRIC_WORDS],
        }
    }

    fn mark_track(&mut self, track_id: u8) -> bool {
        let bit = 1u8 << (track_id & 7);
        let newly_defined = (self.tracks_emitted & bit) == 0;
        self.tracks_emitted |= bit;
        newly_defined
    }

    fn mark_metric(&mut self, metric_id: u16) -> Result<bool, TextEncodeError> {
        let index = usize::from(metric_id);
        let word = index / 64;
        if word >= METRIC_WORDS {
            return Err(TextEncodeError::DefinitionCapacity);
        }
        let mask = 1u64 << (index % 64);
        let newly_defined = (self.metrics_emitted[word] & mask) == 0;
        self.metrics_emitted[word] |= mask;
        Ok(newly_defined)
    }
}

static DEFINITIONS: Mutex<RefCell<TextDefinitions>> =
    Mutex::new(RefCell::new(TextDefinitions::new()));

pub(crate) fn reset_definitions() {
    critical_section::with(|cs| {
        *DEFINITIONS.borrow(cs).borrow_mut() = TextDefinitions::new();
    });
}

/// Clears emitted track, callsite, and metric definitions so the next
/// text-encoded capture re-emits every definition it references.
pub fn reset_text_definitions() {
    reset_definitions();
}

/// Emits a `trace/v5 reset` session boundary and clears emitted definitions so
/// subsequent captures form a standalone trace stream.
pub fn write_text_reset<W>(writer: &mut W) -> fmt::Result
where
    W: Write,
{
    reset_definitions();
    writeln!(writer, "\ntrace/v5 reset")
}

fn mark_track_defined(track_id: u8) -> bool {
    critical_section::with(|cs| DEFINITIONS.borrow(cs).borrow_mut().mark_track(track_id))
}

fn span_definition_id(metadata: &'static Metadata) -> Result<(u16, bool), TextEncodeError> {
    critical_section::with(|cs| DEFINITIONS.borrow(cs).borrow_mut().spans.id_for(metadata))
}

fn mark_metric_defined(metric_id: u16) -> Result<bool, TextEncodeError> {
    critical_section::with(|cs| DEFINITIONS.borrow(cs).borrow_mut().mark_metric(metric_id))
}

pub fn write_text_capture<W>(capture: &TraceCapture, writer: &mut W) -> Result<(), TextEncodeError>
where
    W: Write,
{
    writeln!(
        writer,
        "trace/v5 capture id={} hz={} at={} spans={} overwritten={} metrics={} metric_dropped={}",
        capture.id(),
        capture.clock_hz(),
        capture.captured_at_cycles(),
        capture.spans(),
        capture.overwritten(),
        capture.metrics(),
        capture.metric_dropped(),
    )?;

    for index in 0..capture.spans() {
        let span = capture.span(index).ok_or(TextEncodeError::StaleCapture)?;

        if mark_track_defined(span.track_id()) {
            write_track_definition(writer, span.track_id(), capture.track_name(span.track_id()))?;
        }

        let metadata = span.metadata();
        let (id, newly_defined) = span_definition_id(metadata)?;

        if newly_defined {
            write_definition(writer, id, metadata)?;
        }

        write_span(writer, id, span)?;
    }

    for index in 0..capture.metrics() {
        let metric = capture.metric(index).ok_or(TextEncodeError::StaleCapture)?;
        let id = metric.id().get();

        if mark_metric_defined(id)? {
            write_metric_definition(writer, id, metric)?;
        }

        write_metric(writer, id, metric)?;
    }

    writeln!(writer, "trace/v5 end id={}", capture.id())?;

    Ok(())
}

fn write_track_definition<W>(writer: &mut W, track_id: u8, name: &str) -> fmt::Result
where
    W: Write,
{
    write!(writer, "trace/v5 track id={} name=", track_id)?;
    write_component(writer, name)?;
    writeln!(writer)
}

fn write_definition<W>(writer: &mut W, id: u16, metadata: &'static Metadata) -> fmt::Result
where
    W: Write,
{
    write!(writer, "trace/v5 define id={} target=", id)?;
    write_component(writer, metadata.target())?;

    write!(writer, " name=")?;
    write_component(writer, metadata.name())?;

    write!(writer, " fields={}", metadata.fields().len())?;

    for field in metadata.fields() {
        write!(writer, " ")?;
        write_component(writer, field.name())?;
    }

    writeln!(writer)
}

fn write_span<W>(writer: &mut W, id: u16, span: CapturedSpan) -> fmt::Result
where
    W: Write,
{
    let field_count = span.metadata().fields().len();

    write!(
        writer,
        "trace/v5 span id={} kind={} track={} depth={} start={} cycles={}",
        id,
        span.kind().as_str(),
        span.track_id(),
        span.depth(),
        span.start_cycles(),
        span.duration_cycles(),
    )?;

    match span.flow_id() {
        Some(flow) => write!(writer, " flow={}", flow)?,
        None => write!(writer, " flow=-")?,
    }

    write!(writer, " values={}", field_count)?;

    for index in 0..field_count {
        let field = span
            .field(index)
            .expect("trace field metadata and values must agree");

        match field.value() {
            Value::Unsigned(value) => write!(writer, " u:{}", value)?,
            Value::Signed(value) => write!(writer, " i:{}", value)?,
            Value::Bool(value) => write!(writer, " b:{}", u8::from(value))?,
            Value::Str(value) => {
                write!(writer, " s:")?;
                write_component(writer, value)?;
            }
        }
    }

    writeln!(writer)
}

fn write_metric_definition<W>(writer: &mut W, id: u16, metric: CapturedMetric) -> fmt::Result
where
    W: Write,
{
    let metadata = metric.metadata();

    write!(writer, "trace/v5 metric_define id={} target=", id)?;
    write_component(writer, metadata.target())?;

    write!(writer, " name=")?;
    write_component(writer, metadata.name())?;

    write!(writer, " kind={} unit=", metric.kind().as_str())?;
    write_component(writer, metric.unit())?;

    writeln!(writer)
}

fn write_metric<W>(writer: &mut W, id: u16, metric: CapturedMetric) -> fmt::Result
where
    W: Write,
{
    match metric.kind() {
        MetricKind::Gauge => {
            writeln!(
                writer,
                "trace/v5 metric id={} at={} value={}",
                id,
                metric.last_cycles(),
                metric.sum(),
            )
        }

        MetricKind::Counter | MetricKind::Distribution => {
            writeln!(
                writer,
                "trace/v5 metric id={} at={} count={} sum={} max={}",
                id,
                metric.last_cycles(),
                metric.count(),
                metric.sum(),
                metric.max(),
            )
        }
    }
}

fn write_component<W>(writer: &mut W, value: &str) -> fmt::Result
where
    W: Write,
{
    write!(writer, "{}:{}", value.len(), value)
}
