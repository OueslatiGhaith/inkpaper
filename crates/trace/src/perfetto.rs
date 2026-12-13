use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, format,
    string::{String, ToString},
    vec,
    vec::Vec,
};

use crate::{
    MetricKind, SpanKind,
    parse::{
        ParseError, ParsedCallsite, ParsedCapture, ParsedMetric, ParsedMetricDefinition,
        ParsedSpan, ParsedValue, parse_captures,
    },
};

const PERFETTO_ROOT_TRACK: u64 = 1;
const PERFETTO_ASYNC_TRACK: u64 = 2;
const PERFETTO_METRICS_TRACK: u64 = 3;
const PERFETTO_PACKET_SEQUENCE_ID: u32 = 1;

const PROTO_WIRE_VARINT: u8 = 0;
const PROTO_WIRE_FIXED64: u8 = 1;
const PROTO_WIRE_LENGTH_DELIMITED: u8 = 2;

const COUNTER_UNIT_TIME_NS: u64 = 1;
const COUNTER_UNIT_COUNT: u64 = 2;
const COUNTER_UNIT_SIZE_BYTES: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerfettoError {
    message: String,
}

impl PerfettoError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for PerfettoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PerfettoError {}

impl From<ParseError> for PerfettoError {
    fn from(error: ParseError) -> Self {
        Self::new(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventKind {
    Close,
    Instant,
    Counter,
    Open,
}

#[derive(Debug)]
enum AnnotationValue {
    Unsigned(u64),
    Signed(i64),
    Bool(bool),
    String(String),
}

#[derive(Debug)]
struct TimedEvent {
    kind: EventKind,
    timestamp_ns: u64,
    track_uuid: u64,
    name: Option<String>,
    category: Option<String>,
    flow_id: Option<u64>,
    counter_value: Option<i64>,
    annotations: Vec<(String, AnnotationValue)>,
    depth: u8,
}

#[derive(Debug)]
struct TrackDescriptorEntry {
    uuid: u64,
    parent_uuid: Option<u64>,
    name: String,
    counter: Option<CounterTrackSpec>,
}

#[derive(Debug, Clone)]
enum CounterTrackSpec {
    BuiltinUnit(u64),
    CustomUnit(String),
}

#[derive(Debug)]
struct TrackLayout {
    descriptors: Vec<TrackDescriptorEntry>,
    sync_tracks: BTreeMap<u8, u64>,
    async_span_tracks: BTreeMap<(u32, usize), u64>,
    metric_primary_tracks: BTreeMap<(String, String), u64>,
    metric_calls_tracks: BTreeMap<(String, String), u64>,
}

/// Parses a `trace/v5` log and converts it into a Perfetto `.pftrace` binary.
pub fn convert_log_to_perfetto(log: &str) -> Result<Vec<u8>, PerfettoError> {
    let captures = parse_captures(log)?;
    build_perfetto(&captures)
}

/// Encodes one or more `ParsedCapture`s into a Perfetto `.pftrace` protobuf trace.
pub fn build_perfetto(captures: &[ParsedCapture]) -> Result<Vec<u8>, PerfettoError> {
    let first = captures
        .first()
        .ok_or_else(|| PerfettoError::new("cannot build an empty Perfetto trace"))?;

    let clock_hz = first.clock_hz;
    if clock_hz == 0 {
        return Err(PerfettoError::new("trace clock frequency must be non-zero"));
    }

    if captures.iter().any(|capture| capture.clock_hz != clock_hz) {
        return Err(PerfettoError::new(
            "Perfetto export requires one stable trace clock frequency",
        ));
    }

    let timeline_base = timeline_base(captures)?;
    let layout = build_tracks(captures)?;

    let mut events = Vec::new();

    for capture in captures {
        for (span_index, span) in capture.spans.iter().enumerate() {
            let callsite = capture.callsites.get(&span.callsite_id).ok_or_else(|| {
                PerfettoError::new(format!(
                    "capture {} references missing callsite {}",
                    capture.capture_id, span.callsite_id,
                ))
            })?;

            let start_cycles = span
                .start_cycles
                .checked_sub(timeline_base)
                .ok_or_else(|| PerfettoError::new("span starts before trace timeline base"))?;
            let start_ns = cycles_to_ns(start_cycles, clock_hz);

            match span.kind {
                SpanKind::Sync => {
                    let track_uuid = *layout.sync_tracks.get(&span.track_id).ok_or_else(|| {
                        PerfettoError::new(format!(
                            "missing Perfetto sync track for track {}",
                            span.track_id,
                        ))
                    })?;

                    let end_cycles = start_cycles
                        .checked_add(span.duration_cycles)
                        .ok_or_else(|| PerfettoError::new("trace end timestamp overflow"))?;
                    let end_ns = cycles_to_ns(end_cycles, clock_hz).max(start_ns.saturating_add(1));

                    push_slice(&mut events, track_uuid, callsite, span, start_ns, end_ns);
                }

                SpanKind::Async => {
                    let track_uuid = *layout
                        .async_span_tracks
                        .get(&(capture.capture_id, span_index))
                        .ok_or_else(|| {
                            PerfettoError::new(format!(
                                "missing Perfetto async track for capture {} span {}",
                                capture.capture_id, span_index,
                            ))
                        })?;

                    let end_cycles = start_cycles
                        .checked_add(span.duration_cycles)
                        .ok_or_else(|| PerfettoError::new("trace end timestamp overflow"))?;
                    let end_ns = cycles_to_ns(end_cycles, clock_hz).max(start_ns.saturating_add(1));

                    push_slice(&mut events, track_uuid, callsite, span, start_ns, end_ns);
                }

                SpanKind::Instant => {
                    let track_uuid = *layout.sync_tracks.get(&span.track_id).ok_or_else(|| {
                        PerfettoError::new(format!(
                            "missing Perfetto track for instant event on track {}",
                            span.track_id,
                        ))
                    })?;

                    push_instant(&mut events, track_uuid, callsite, span, start_ns);
                }
            }
        }

        let capture_cycles = capture
            .captured_at_cycles
            .checked_sub(timeline_base)
            .ok_or_else(|| PerfettoError::new("capture timestamp before trace timeline base"))?;
        let capture_ns = cycles_to_ns(capture_cycles, clock_hz);

        for metric in capture.metrics.values() {
            let definition = capture
                .metric_definitions
                .get(&metric.id)
                .ok_or_else(|| {
                    PerfettoError::new(format!(
                        "capture {} references missing metric definition {}",
                        capture.capture_id, metric.id,
                    ))
                })?;

            let metric_cycles = metric.at_cycles.saturating_sub(timeline_base);
            let metric_ns = cycles_to_ns(metric_cycles, clock_hz);

            push_metric_counter(
                &mut events,
                &layout,
                definition,
                metric,
                metric_ns,
                clock_hz,
            )?;
        }

        if capture.overwritten != 0 {
            push_loss_event(
                &mut events,
                "trace.overwritten",
                capture.overwritten,
                capture_ns,
            );
        }

        if capture.metric_dropped != 0 {
            push_loss_event(
                &mut events,
                "trace.metric_dropped",
                u64::from(capture.metric_dropped),
                capture_ns,
            );
        }
    }

    events.sort_by(compare_events);

    let mut trace = Vec::new();

    for descriptor in &layout.descriptors {
        push_track_descriptor(&mut trace, descriptor);
    }

    for event in &events {
        push_track_event(&mut trace, event);
    }

    Ok(trace)
}

fn build_tracks(captures: &[ParsedCapture]) -> Result<TrackLayout, PerfettoError> {
    let mut descriptors = Vec::new();
    let mut next_uuid = 4u64;

    let mut alloc_uuid = || -> Result<u64, PerfettoError> {
        let uuid = next_uuid;
        next_uuid = next_uuid
            .checked_add(1)
            .ok_or_else(|| PerfettoError::new("Perfetto track UUID overflow"))?;
        Ok(uuid)
    };

    descriptors.push(TrackDescriptorEntry {
        uuid: PERFETTO_ROOT_TRACK,
        parent_uuid: None,
        name: "InkPaper".to_string(),
        counter: None,
    });

    // 1. Sync/Instant tracks grouped by execution track (e.g. Core 0, Core 1, main).
    let mut track_names: BTreeMap<u8, String> = BTreeMap::new();
    for capture in captures {
        for (id, name) in &capture.tracks {
            track_names.entry(*id).or_insert_with(|| name.clone());
        }
        for span in &capture.spans {
            if span.kind != SpanKind::Async {
                track_names
                    .entry(span.track_id)
                    .or_insert_with(|| format!("track {}", span.track_id));
            }
        }
    }

    let mut sync_tracks = BTreeMap::new();
    for (track_id, name) in track_names {
        let uuid = alloc_uuid()?;
        sync_tracks.insert(track_id, uuid);
        descriptors.push(TrackDescriptorEntry {
            uuid,
            parent_uuid: Some(PERFETTO_ROOT_TRACK),
            name,
            counter: None,
        });
    }

    // 2. Async tracks grouped by target, with lane packing only when intervals overlap.
    let mut async_by_target: BTreeMap<String, Vec<(u64, u64, u32, usize)>> = BTreeMap::new();
    for capture in captures {
        for (span_index, span) in capture.spans.iter().enumerate() {
            if span.kind != SpanKind::Async {
                continue;
            }
            let callsite = capture.callsites.get(&span.callsite_id).ok_or_else(|| {
                PerfettoError::new(format!(
                    "capture {} references missing callsite {}",
                    capture.capture_id, span.callsite_id,
                ))
            })?;
            let end = span
                .start_cycles
                .checked_add(span.duration_cycles)
                .ok_or_else(|| PerfettoError::new("async span end timestamp overflow"))?;
            async_by_target
                .entry(callsite.target.clone())
                .or_default()
                .push((span.start_cycles, end, capture.capture_id, span_index));
        }
    }

    let mut async_span_tracks = BTreeMap::new();
    if !async_by_target.is_empty() {
        descriptors.push(TrackDescriptorEntry {
            uuid: PERFETTO_ASYNC_TRACK,
            parent_uuid: Some(PERFETTO_ROOT_TRACK),
            name: "Async".to_string(),
            counter: None,
        });

        for (target, mut intervals) in async_by_target {
            intervals.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
                    .then_with(|| a.3.cmp(&b.3))
            });

            let mut lane_ends: Vec<u64> = Vec::new();
            let mut assignments: Vec<(u32, usize, usize)> = Vec::with_capacity(intervals.len());

            for (start, end, capture_id, span_index) in intervals {
                let lane = if let Some(lane) = lane_ends.iter().position(|e| *e <= start) {
                    lane
                } else {
                    let lane = lane_ends.len();
                    lane_ends.push(0);
                    lane
                };
                lane_ends[lane] = end;
                assignments.push((capture_id, span_index, lane));
            }

            let target_uuid = alloc_uuid()?;
            descriptors.push(TrackDescriptorEntry {
                uuid: target_uuid,
                parent_uuid: Some(PERFETTO_ASYNC_TRACK),
                name: target,
                counter: None,
            });

            if lane_ends.len() <= 1 {
                for (capture_id, span_index, _) in assignments {
                    async_span_tracks.insert((capture_id, span_index), target_uuid);
                }
            } else {
                let mut lane_uuids = Vec::with_capacity(lane_ends.len());
                for lane in 0..lane_ends.len() {
                    let uuid = alloc_uuid()?;
                    lane_uuids.push(uuid);
                    descriptors.push(TrackDescriptorEntry {
                        uuid,
                        parent_uuid: Some(target_uuid),
                        name: format!("lane {lane}"),
                        counter: None,
                    });
                }
                for (capture_id, span_index, lane) in assignments {
                    async_span_tracks.insert((capture_id, span_index), lane_uuids[lane]);
                }
            }
        }
    }

    // 3. Native Perfetto Counter Tracks grouped under Metrics/<target>/<name>.
    let mut metric_specs: BTreeMap<(String, String), (MetricKind, String)> = BTreeMap::new();
    let mut metric_targets: BTreeSet<String> = BTreeSet::new();

    for capture in captures {
        for def in capture.metric_definitions.values() {
            metric_targets.insert(def.target.clone());
            metric_specs
                .entry((def.target.clone(), def.name.clone()))
                .or_insert_with(|| (def.kind, def.unit.clone()));
        }
    }

    let mut metric_primary_tracks = BTreeMap::new();
    let mut metric_calls_tracks = BTreeMap::new();

    if !metric_specs.is_empty() {
        descriptors.push(TrackDescriptorEntry {
            uuid: PERFETTO_METRICS_TRACK,
            parent_uuid: Some(PERFETTO_ROOT_TRACK),
            name: "Metrics".to_string(),
            counter: None,
        });

        let mut target_uuids = BTreeMap::new();
        for target in metric_targets {
            let uuid = alloc_uuid()?;
            target_uuids.insert(target.clone(), uuid);
            descriptors.push(TrackDescriptorEntry {
                uuid,
                parent_uuid: Some(PERFETTO_METRICS_TRACK),
                name: target,
                counter: None,
            });
        }

        for ((target, name), (kind, unit)) in metric_specs {
            let parent_uuid = target_uuids[&target];
            let primary_uuid = alloc_uuid()?;
            let counter_spec = counter_spec_for_unit(&unit);

            metric_primary_tracks.insert((target.clone(), name.clone()), primary_uuid);
            descriptors.push(TrackDescriptorEntry {
                uuid: primary_uuid,
                parent_uuid: Some(parent_uuid),
                name: name.clone(),
                counter: Some(counter_spec),
            });

            if kind == MetricKind::Distribution {
                let calls_uuid = alloc_uuid()?;
                metric_calls_tracks.insert((target, name.clone()), calls_uuid);
                descriptors.push(TrackDescriptorEntry {
                    uuid: calls_uuid,
                    parent_uuid: Some(parent_uuid),
                    name: format!("{name}.calls"),
                    counter: Some(CounterTrackSpec::BuiltinUnit(COUNTER_UNIT_COUNT)),
                });
            }
        }
    }

    Ok(TrackLayout {
        descriptors,
        sync_tracks,
        async_span_tracks,
        metric_primary_tracks,
        metric_calls_tracks,
    })
}

fn counter_spec_for_unit(unit: &str) -> CounterTrackSpec {
    match unit {
        "cycles" => CounterTrackSpec::BuiltinUnit(COUNTER_UNIT_TIME_NS),
        "bytes" => CounterTrackSpec::BuiltinUnit(COUNTER_UNIT_SIZE_BYTES),
        "" => CounterTrackSpec::BuiltinUnit(COUNTER_UNIT_COUNT),
        other => CounterTrackSpec::CustomUnit(other.to_string()),
    }
}

fn timeline_base(captures: &[ParsedCapture]) -> Result<u64, PerfettoError> {
    captures
        .iter()
        .flat_map(|capture| {
            core::iter::once(capture.captured_at_cycles)
                .chain(capture.spans.iter().map(|span| span.start_cycles))
                .chain(capture.metrics.values().map(|metric| metric.at_cycles))
        })
        .min()
        .ok_or_else(|| PerfettoError::new("cannot establish trace timeline base"))
}

fn annotations_for_span(
    callsite: &ParsedCallsite,
    span: &ParsedSpan,
) -> Vec<(String, AnnotationValue)> {
    callsite
        .fields
        .iter()
        .cloned()
        .zip(span.values.iter().map(annotation_from_value))
        .collect()
}

fn push_slice(
    events: &mut Vec<TimedEvent>,
    track_uuid: u64,
    callsite: &ParsedCallsite,
    span: &ParsedSpan,
    start_ns: u64,
    end_ns: u64,
) {
    let annotations = annotations_for_span(callsite, span);
    let depth = match span.kind {
        SpanKind::Sync => span.depth,
        SpanKind::Async | SpanKind::Instant => 0,
    };

    events.push(TimedEvent {
        kind: EventKind::Open,
        timestamp_ns: start_ns,
        track_uuid,
        name: Some(callsite.name.clone()),
        category: Some(callsite.target.clone()),
        flow_id: span.flow_id.map(u64::from),
        counter_value: None,
        annotations,
        depth,
    });

    events.push(TimedEvent {
        kind: EventKind::Close,
        timestamp_ns: end_ns,
        track_uuid,
        name: None,
        category: None,
        flow_id: None,
        counter_value: None,
        annotations: Vec::new(),
        depth,
    });
}

fn push_instant(
    events: &mut Vec<TimedEvent>,
    track_uuid: u64,
    callsite: &ParsedCallsite,
    span: &ParsedSpan,
    timestamp_ns: u64,
) {
    events.push(TimedEvent {
        kind: EventKind::Instant,
        timestamp_ns,
        track_uuid,
        name: Some(callsite.name.clone()),
        category: Some(callsite.target.clone()),
        flow_id: span.flow_id.map(u64::from),
        counter_value: None,
        annotations: annotations_for_span(callsite, span),
        depth: 0,
    });
}

fn push_metric_counter(
    events: &mut Vec<TimedEvent>,
    layout: &TrackLayout,
    definition: &ParsedMetricDefinition,
    metric: &ParsedMetric,
    timestamp_ns: u64,
    clock_hz: u32,
) -> Result<(), PerfettoError> {
    let key = (definition.target.clone(), definition.name.clone());
    let primary_uuid = *layout.metric_primary_tracks.get(&key).ok_or_else(|| {
        PerfettoError::new(format!(
            "missing Perfetto counter track for {}/{}",
            definition.target, definition.name,
        ))
    })?;

    let raw_value = if definition.unit == "cycles" {
        cycles_to_ns(metric.sum, clock_hz)
    } else {
        metric.sum
    };
    let counter_value = i64::try_from(raw_value).unwrap_or(i64::MAX);

    events.push(TimedEvent {
        kind: EventKind::Counter,
        timestamp_ns,
        track_uuid: primary_uuid,
        name: None,
        category: None,
        flow_id: None,
        counter_value: Some(counter_value),
        annotations: Vec::new(),
        depth: 0,
    });

    if definition.kind == MetricKind::Distribution
        && let Some(&calls_uuid) = layout.metric_calls_tracks.get(&key)
    {
        events.push(TimedEvent {
            kind: EventKind::Counter,
            timestamp_ns,
            track_uuid: calls_uuid,
            name: None,
            category: None,
            flow_id: None,
            counter_value: Some(i64::from(metric.count)),
            annotations: Vec::new(),
            depth: 0,
        });
    }

    Ok(())
}

fn push_loss_event(events: &mut Vec<TimedEvent>, name: &str, count: u64, timestamp_ns: u64) {
    events.push(TimedEvent {
        kind: EventKind::Instant,
        timestamp_ns,
        track_uuid: PERFETTO_ROOT_TRACK,
        name: Some(name.to_string()),
        category: Some("trace".to_string()),
        flow_id: None,
        counter_value: None,
        annotations: vec![("count".to_string(), AnnotationValue::Unsigned(count))],
        depth: 0,
    });
}

fn annotation_from_value(value: &ParsedValue) -> AnnotationValue {
    match value {
        ParsedValue::Unsigned(v) => AnnotationValue::Unsigned(u64::from(*v)),
        ParsedValue::Signed(v) => AnnotationValue::Signed(i64::from(*v)),
        ParsedValue::Bool(v) => AnnotationValue::Bool(*v),
        ParsedValue::Str(s) => AnnotationValue::String(s.clone()),
    }
}

fn compare_events(left: &TimedEvent, right: &TimedEvent) -> core::cmp::Ordering {
    left.timestamp_ns
        .cmp(&right.timestamp_ns)
        .then_with(|| left.track_uuid.cmp(&right.track_uuid))
        .then_with(|| event_kind_rank(left.kind).cmp(&event_kind_rank(right.kind)))
        .then_with(|| match (left.kind, right.kind) {
            (EventKind::Open, EventKind::Open) => left.depth.cmp(&right.depth),
            (EventKind::Close, EventKind::Close) => right.depth.cmp(&left.depth),
            _ => core::cmp::Ordering::Equal,
        })
}

const fn event_kind_rank(kind: EventKind) -> u8 {
    match kind {
        EventKind::Close => 0,
        EventKind::Counter => 1,
        EventKind::Instant => 2,
        EventKind::Open => 3,
    }
}

fn cycles_to_ns(cycles: u64, clock_hz: u32) -> u64 {
    let nanoseconds = u128::from(cycles) * 1_000_000_000u128 / u128::from(clock_hz);
    u64::try_from(nanoseconds).unwrap_or(u64::MAX)
}

fn push_track_descriptor(trace: &mut Vec<u8>, entry: &TrackDescriptorEntry) {
    let mut descriptor = Vec::new();

    // TrackDescriptor.uuid = 1
    proto_varint_field(&mut descriptor, 1, entry.uuid);

    // TrackDescriptor.name = 2
    proto_bytes_field(&mut descriptor, 2, entry.name.as_bytes());

    // TrackDescriptor.parent_uuid = 5
    if let Some(parent_uuid) = entry.parent_uuid {
        proto_varint_field(&mut descriptor, 5, parent_uuid);
    }

    // TrackDescriptor.counter = 8
    if let Some(counter_spec) = &entry.counter {
        let mut counter = Vec::new();
        match counter_spec {
            CounterTrackSpec::BuiltinUnit(unit) => {
                // CounterDescriptor.unit = 3
                proto_varint_field(&mut counter, 3, *unit);
            }
            CounterTrackSpec::CustomUnit(name) => {
                // CounterDescriptor.unit_name = 6
                proto_bytes_field(&mut counter, 6, name.as_bytes());
            }
        }
        proto_bytes_field(&mut descriptor, 8, &counter);
    }

    let mut packet = Vec::new();
    // TracePacket.track_descriptor = 60
    proto_bytes_field(&mut packet, 60, &descriptor);

    push_packet(trace, &packet);
}

fn push_track_event(trace: &mut Vec<u8>, timed: &TimedEvent) {
    let mut event = Vec::new();

    let event_type = match timed.kind {
        EventKind::Open => 1,
        EventKind::Close => 2,
        EventKind::Instant => 3,
        EventKind::Counter => 4,
    };

    // TrackEvent.type = 9
    proto_varint_field(&mut event, 9, event_type);

    // TrackEvent.track_uuid = 11
    proto_varint_field(&mut event, 11, timed.track_uuid);

    // TrackEvent.categories = 22
    if let Some(category) = &timed.category {
        proto_bytes_field(&mut event, 22, category.as_bytes());
    }

    // TrackEvent.name = 23
    if let Some(name) = &timed.name {
        proto_bytes_field(&mut event, 23, name.as_bytes());
    }

    // TrackEvent.counter_value = 30
    if let Some(counter_value) = timed.counter_value {
        proto_varint_field(&mut event, 30, counter_value as u64);
    }

    // TrackEvent.flow_ids = 47 (repeated fixed64)
    if let Some(flow_id) = timed.flow_id {
        proto_fixed64_field(&mut event, 47, flow_id);
    }

    for (name, value) in &timed.annotations {
        push_debug_annotation(&mut event, name, value);
    }

    let mut packet = Vec::new();

    // TracePacket.timestamp = 8
    proto_varint_field(&mut packet, 8, timed.timestamp_ns);

    // TracePacket.trusted_packet_sequence_id = 10
    proto_varint_field(&mut packet, 10, u64::from(PERFETTO_PACKET_SEQUENCE_ID));

    // TracePacket.track_event = 11
    proto_bytes_field(&mut packet, 11, &event);

    push_packet(trace, &packet);
}

fn push_debug_annotation(event: &mut Vec<u8>, name: &str, value: &AnnotationValue) {
    let mut annotation = Vec::new();

    // DebugAnnotation.name = 10
    proto_bytes_field(&mut annotation, 10, name.as_bytes());

    match value {
        AnnotationValue::Bool(value) => {
            // bool_value = 2
            proto_varint_field(&mut annotation, 2, u64::from(*value));
        }
        AnnotationValue::Unsigned(value) => {
            // uint_value = 3
            proto_varint_field(&mut annotation, 3, *value);
        }
        AnnotationValue::Signed(value) => {
            // int_value = 4
            proto_varint_field(&mut annotation, 4, *value as u64);
        }
        AnnotationValue::String(value) => {
            // string_value = 6
            proto_bytes_field(&mut annotation, 6, value.as_bytes());
        }
    }

    // TrackEvent.debug_annotations = 4
    proto_bytes_field(event, 4, &annotation);
}

fn push_packet(trace: &mut Vec<u8>, packet: &[u8]) {
    // Trace.packet = 1
    proto_bytes_field(trace, 1, packet);
}

fn proto_varint_field(output: &mut Vec<u8>, field: u32, value: u64) {
    proto_key(output, field, PROTO_WIRE_VARINT);
    proto_varint(output, value);
}

fn proto_fixed64_field(output: &mut Vec<u8>, field: u32, value: u64) {
    proto_key(output, field, PROTO_WIRE_FIXED64);
    output.extend_from_slice(&value.to_le_bytes());
}

fn proto_bytes_field(output: &mut Vec<u8>, field: u32, value: &[u8]) {
    proto_key(output, field, PROTO_WIRE_LENGTH_DELIMITED);
    proto_varint(output, value.len() as u64);
    output.extend_from_slice(value);
}

fn proto_key(output: &mut Vec<u8>, field: u32, wire_type: u8) {
    let key = (u64::from(field) << 3) | u64::from(wire_type);
    proto_varint(output, key);
}

fn proto_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        output.push(((value as u8) & 0x7f) | 0x80);
        value >>= 7;
    }
    output.push(value as u8);
}

#[cfg(test)]
mod tests {
    use std::string::String;

    use crate::{
        CycleClock, capture, init,
        parse::{capture_to_parsed, parse_captures},
        perfetto::{build_perfetto, convert_log_to_perfetto},
        write_text_capture,
    };

    use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};

    static CYCLES: AtomicU32 = AtomicU32::new(0);
    static MONO: AtomicU64 = AtomicU64::new(0);
    static TRACK: AtomicU8 = AtomicU8::new(0);

    fn cycles() -> u32 {
        CYCLES.load(Ordering::Relaxed)
    }
    fn mono() -> u64 {
        MONO.load(Ordering::Relaxed)
    }
    fn track() -> u8 {
        TRACK.load(Ordering::Relaxed)
    }
    fn track_name(id: u8) -> &'static str {
        match id {
            0 => "Core 0",
            1 => "Core 1",
            _ => "other",
        }
    }

    static CLOCK: CycleClock =
        CycleClock::new(cycles, 240_000_000, mono, 1_000_000).with_tracks(track, track_name);

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn round_trips_v5_text_and_builds_perfetto_with_tracks_counters_and_flows() {
        let _guard = crate::recording::test_lock();
        CYCLES.store(1000, Ordering::Relaxed);
        MONO.store(0, Ordering::Relaxed);
        TRACK.store(0, Ordering::Relaxed);
        init(&CLOCK, None);

        TRACK.store(1, Ordering::Relaxed);
        CYCLES.store(1100, Ordering::Relaxed);
        crate::event!(target: "input", "button", flow: 5u32, key = "right");

        TRACK.store(0, Ordering::Relaxed);
        CYCLES.store(1200, Ordering::Relaxed);
        let render = crate::span!(target: "ui.render", "render", flow: 5u32, frame = 5u32);
        CYCLES.store(1300, Ordering::Relaxed);
        let paint = crate::span!(target: "ui.paint", "paint");
        CYCLES.store(1500, Ordering::Relaxed);
        crate::counter!(target: "ui.coverage", "pixels", 420u32, unit: "pixels");
        drop(paint);
        CYCLES.store(1600, Ordering::Relaxed);
        drop(render);

        CYCLES.store(1700, Ordering::Relaxed);
        let busy = crate::async_span!(
            target: "display.busy",
            "wait",
            flow: 5u32,
            phase = "binary_fast"
        );
        CYCLES.store(2700, Ordering::Relaxed);
        drop(busy);

        let timer = crate::timer!(target: "display.io", "spi");
        CYCLES.store(2900, Ordering::Relaxed);
        drop(timer);

        let cap = capture().unwrap();
        let direct = capture_to_parsed(&cap);

        let mut text = String::new();
        write_text_capture(&cap, &mut text).unwrap();
        drop(cap);

        let parsed = parse_captures(&text).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].spans.len(), direct.spans.len());
        assert_eq!(parsed[0].metrics.len(), direct.metrics.len());

        let trace_from_text = convert_log_to_perfetto(&text).unwrap();
        let trace_direct = build_perfetto(&[direct]).unwrap();
        assert!(!trace_from_text.is_empty());
        assert!(!trace_direct.is_empty());

        for trace in [&trace_from_text, &trace_direct] {
            assert!(contains_bytes(trace, b"InkPaper"));
            assert!(contains_bytes(trace, b"Core 0"));
            assert!(contains_bytes(trace, b"Core 1"));
            assert!(contains_bytes(trace, b"Async"));
            assert!(contains_bytes(trace, b"display.busy"));
            assert!(contains_bytes(trace, b"binary_fast"));
            assert!(contains_bytes(trace, b"Metrics"));
            assert!(contains_bytes(trace, b"ui.coverage"));
            assert!(contains_bytes(trace, b"pixels"));
            assert!(contains_bytes(trace, b"spi.calls"));
            assert!(contains_bytes(trace, b"button"));
            assert!(contains_bytes(trace, b"right"));
        }
    }

    #[test]
    fn overlapping_async_spans_create_lanes() {
        let log = "\
trace/v5 capture id=1 hz=1000000 at=500 spans=2 overwritten=0 metrics=0 metric_dropped=0
trace/v5 track id=0 name=4:main
trace/v5 define id=0 target=6:reader name=4:load fields=0
trace/v5 span id=0 kind=async track=0 depth=0 start=100 cycles=200 flow=- values=0
trace/v5 span id=0 kind=async track=0 depth=0 start=150 cycles=200 flow=- values=0
trace/v5 end id=1
";
        let trace = convert_log_to_perfetto(log).unwrap();
        assert!(contains_bytes(&trace, b"lane 0"));
        assert!(contains_bytes(&trace, b"lane 1"));
    }
}
