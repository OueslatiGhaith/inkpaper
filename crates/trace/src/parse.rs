use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, format,
    string::{String, ToString},
    vec::Vec,
};

use crate::{MetricKind, SpanKind, TraceCapture, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCapture {
    pub capture_id: u32,
    pub clock_hz: u32,
    pub captured_at_cycles: u64,

    pub overwritten: u64,
    pub metric_dropped: u32,

    pub tracks: BTreeMap<u8, String>,
    pub callsites: BTreeMap<u16, ParsedCallsite>,
    pub spans: Vec<ParsedSpan>,
    pub metric_definitions: BTreeMap<u16, ParsedMetricDefinition>,
    pub metrics: BTreeMap<u16, ParsedMetric>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCallsite {
    pub id: u16,
    pub target: String,
    pub name: String,
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSpan {
    pub callsite_id: u16,
    pub kind: SpanKind,
    pub track_id: u8,
    pub depth: u8,
    pub start_cycles: u64,
    pub duration_cycles: u64,
    pub flow_id: Option<u32>,
    pub values: Vec<ParsedValue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMetricDefinition {
    pub id: u16,
    pub target: String,
    pub name: String,
    pub kind: MetricKind,
    pub unit: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedMetric {
    pub id: u16,
    pub at_cycles: u64,
    pub count: u32,
    pub sum: u64,
    pub max: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedValue {
    Unsigned(u32),
    Signed(i32),
    Bool(bool),
    Str(String),
}

impl From<Value> for ParsedValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Unsigned(v) => Self::Unsigned(v),
            Value::Signed(v) => Self::Signed(v),
            Value::Bool(v) => Self::Bool(v),
            Value::Str(s) => Self::Str(s.to_string()),
        }
    }
}

/// Converts a live frozen `TraceCapture` directly into an owned `ParsedCapture`
/// without round-tripping through text encoding.
pub fn capture_to_parsed(capture: &TraceCapture) -> ParsedCapture {
    let mut tracks = BTreeMap::new();
    let mut callsites = BTreeMap::new();
    let mut spans = Vec::with_capacity(capture.spans());

    for index in 0..capture.spans() {
        let Some(span) = capture.span(index) else {
            break;
        };

        let track_id = span.track_id();
        tracks
            .entry(track_id)
            .or_insert_with(|| capture.track_name(track_id).to_string());

        let callsite_id = span.callsite_id().get();
        let meta = span.metadata();
        callsites
            .entry(callsite_id)
            .or_insert_with(|| ParsedCallsite {
                id: callsite_id,
                target: meta.target().to_string(),
                name: meta.name().to_string(),
                fields: meta
                    .fields()
                    .iter()
                    .map(|field| field.name().to_string())
                    .collect(),
            });

        let values = (0..meta.fields().len())
            .filter_map(|i| span.field(i))
            .map(|field| ParsedValue::from(field.value()))
            .collect();

        spans.push(ParsedSpan {
            callsite_id,
            kind: span.kind(),
            track_id,
            depth: span.depth(),
            start_cycles: span.start_cycles(),
            duration_cycles: span.duration_cycles(),
            flow_id: span.flow_id(),
            values,
        });
    }

    let mut metric_definitions = BTreeMap::new();
    let mut metrics = BTreeMap::new();

    for index in 0..capture.metrics() {
        let Some(metric) = capture.metric(index) else {
            break;
        };

        let id = metric.id().get();
        let meta = metric.metadata();

        metric_definitions.insert(
            id,
            ParsedMetricDefinition {
                id,
                target: meta.target().to_string(),
                name: meta.name().to_string(),
                kind: metric.kind(),
                unit: metric.unit().to_string(),
            },
        );

        metrics.insert(
            id,
            ParsedMetric {
                id,
                at_cycles: metric.last_cycles(),
                count: metric.count(),
                sum: metric.sum(),
                max: metric.max(),
            },
        );
    }

    ParsedCapture {
        capture_id: capture.id(),
        clock_hz: capture.clock_hz(),
        captured_at_cycles: capture.captured_at_cycles(),
        overwritten: capture.overwritten(),
        metric_dropped: capture.metric_dropped(),
        tracks,
        callsites,
        spans,
        metric_definitions,
        metrics,
    }
}

struct OpenCapture {
    capture: ParsedCapture,
    expected_spans: usize,
    expected_metrics: usize,
}

/// Parses all `trace/v5` captures from a raw log or RTT channel capture.
///
/// If one or more `trace/v5 reset` session boundaries appear (for example when
/// attaching to an already-running device), parsing begins after the last
/// reset marker so pre-attach or truncated earlier captures are ignored.
pub fn parse_captures(log: &str) -> Result<Vec<ParsedCapture>, ParseError> {
    let mut captures = Vec::new();
    let mut current: Option<OpenCapture> = None;
    let mut capture_ids = BTreeSet::new();

    let mut tracks: BTreeMap<u8, String> = BTreeMap::new();
    let mut callsites: BTreeMap<u16, ParsedCallsite> = BTreeMap::new();
    let mut metric_definitions: BTreeMap<u16, ParsedMetricDefinition> = BTreeMap::new();

    let start_line_index = log
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let (_, record) = line.split_once("trace/v5 ")?;
            (record.trim() == "reset").then_some(idx + 1)
        })
        .last()
        .unwrap_or(0);

    for (line_index, line) in log.lines().enumerate().skip(start_line_index) {
        let Some((_, record)) = line.split_once("trace/v5 ") else {
            continue;
        };

        let line_number = line_index + 1;

        if let Some(payload) = record.strip_prefix("capture ") {
            if let Some(open) = current.as_ref() {
                return Err(ParseError::new(format!(
                    "trace capture {} did not end before a new capture started on line {}",
                    open.capture.capture_id, line_number,
                )));
            }

            let open = parse_capture_header(payload)
                .map_err(|e| ParseError::new(format!("line {line_number}: {e}")))?;

            if !capture_ids.insert(open.capture.capture_id) {
                return Err(ParseError::new(format!(
                    "duplicate trace capture {} on line {}",
                    open.capture.capture_id, line_number,
                )));
            }

            current = Some(open);
            continue;
        }

        if let Some(payload) = record.strip_prefix("track ") {
            parse_track_definition(payload, &mut tracks)
                .map_err(|e| ParseError::new(format!("line {line_number}: {e}")))?;
            continue;
        }

        if let Some(payload) = record.strip_prefix("define ") {
            parse_definition(payload, &mut callsites)
                .map_err(|e| ParseError::new(format!("line {line_number}: {e}")))?;
            continue;
        }

        if let Some(payload) = record.strip_prefix("span ") {
            let open = current.as_mut().ok_or_else(|| {
                ParseError::new(format!("trace span outside a capture on line {line_number}"))
            })?;

            parse_span(payload, open, &tracks, &callsites)
                .map_err(|e| ParseError::new(format!("line {line_number}: {e}")))?;
            continue;
        }

        if let Some(payload) = record.strip_prefix("metric_define ") {
            parse_metric_definition(payload, &mut metric_definitions)
                .map_err(|e| ParseError::new(format!("line {line_number}: {e}")))?;
            continue;
        }

        if let Some(payload) = record.strip_prefix("metric ") {
            let open = current.as_mut().ok_or_else(|| {
                ParseError::new(format!(
                    "trace metric outside a capture on line {line_number}"
                ))
            })?;

            parse_metric(payload, open, &metric_definitions)
                .map_err(|e| ParseError::new(format!("line {line_number}: {e}")))?;
            continue;
        }

        if let Some(payload) = record.strip_prefix("end ") {
            let open = current.take().ok_or_else(|| {
                ParseError::new(format!("trace end outside a capture on line {line_number}"))
            })?;

            let end_id = parse_end(payload)
                .map_err(|e| ParseError::new(format!("line {line_number}: {e}")))?;

            if end_id != open.capture.capture_id {
                return Err(ParseError::new(format!(
                    "trace capture {} ended as capture {} on line {}",
                    open.capture.capture_id, end_id, line_number,
                )));
            }

            validate_capture(&open)?;
            captures.push(open.capture);
            continue;
        }

        if let Some(payload) = record.strip_prefix("encode_error ") {
            return Err(ParseError::new(format!(
                "firmware reported trace encoding failure on line {line_number}: {payload}"
            )));
        }

        return Err(ParseError::new(format!(
            "unknown trace/v5 record on line {line_number}: {record}"
        )));
    }

    if let Some(open) = current {
        return Err(ParseError::new(format!(
            "trace capture {} is incomplete: missing matching trace/v5 end",
            open.capture.capture_id,
        )));
    }

    if captures.is_empty() {
        return Err(ParseError::new("no trace/v5 captures found in input"));
    }

    Ok(captures)
}

fn parse_capture_header(payload: &str) -> Result<OpenCapture, ParseError> {
    let mut parser = LineParser::new(payload);

    let capture_id = parser.number("id=")?;
    let clock_hz = parser.number("hz=")?;
    let captured_at_cycles = parser.number("at=")?;
    let expected_spans = parser.number("spans=")?;
    let overwritten = parser.number("overwritten=")?;
    let expected_metrics = parser.number("metrics=")?;
    let metric_dropped = parser.number("metric_dropped=")?;
    parser.finish()?;

    if clock_hz == 0 {
        return Err(ParseError::new("trace clock frequency must be non-zero"));
    }

    Ok(OpenCapture {
        capture: ParsedCapture {
            capture_id,
            clock_hz,
            captured_at_cycles,
            overwritten,
            metric_dropped,
            tracks: BTreeMap::new(),
            callsites: BTreeMap::new(),
            spans: Vec::with_capacity(expected_spans),
            metric_definitions: BTreeMap::new(),
            metrics: BTreeMap::new(),
        },
        expected_spans,
        expected_metrics,
    })
}

fn parse_track_definition(
    payload: &str,
    tracks: &mut BTreeMap<u8, String>,
) -> Result<(), ParseError> {
    let mut parser = LineParser::new(payload);
    let id = parser.number("id=")?;
    let name = parser.component("name=")?;
    parser.finish()?;

    if tracks.contains_key(&id) {
        return Err(ParseError::new(format!(
            "trace defines track {id} more than once"
        )));
    }

    tracks.insert(id, name);
    Ok(())
}

fn parse_definition(
    payload: &str,
    definitions: &mut BTreeMap<u16, ParsedCallsite>,
) -> Result<(), ParseError> {
    let mut parser = LineParser::new(payload);

    let id = parser.number("id=")?;
    let target = parser.component("target=")?;
    let name = parser.component("name=")?;
    let field_count: usize = parser.number("fields=")?;

    let mut fields = Vec::with_capacity(field_count);
    for _ in 0..field_count {
        fields.push(parser.component("")?);
    }
    parser.finish()?;

    if definitions.contains_key(&id) {
        return Err(ParseError::new(format!(
            "trace defines callsite {id} more than once"
        )));
    }

    definitions.insert(
        id,
        ParsedCallsite {
            id,
            target,
            name,
            fields,
        },
    );

    Ok(())
}

fn parse_span(
    payload: &str,
    open: &mut OpenCapture,
    tracks: &BTreeMap<u8, String>,
    definitions: &BTreeMap<u16, ParsedCallsite>,
) -> Result<(), ParseError> {
    let mut parser = LineParser::new(payload);

    let callsite_id = parser.number("id=")?;
    let kind = parse_span_kind(parser.token("kind=")?)?;
    let track_id = parser.number("track=")?;
    let depth = parser.number("depth=")?;
    let start_cycles = parser.number("start=")?;
    let duration_cycles = parser.number("cycles=")?;
    let flow_token = parser.token("flow=")?;
    let flow_id = if flow_token == "-" {
        None
    } else {
        Some(flow_token.parse::<u32>().map_err(|_| {
            ParseError::new(format!("invalid flow id `{flow_token}` in `{payload}`"))
        })?)
    };
    let value_count: usize = parser.number("values=")?;

    let callsite = definitions.get(&callsite_id).ok_or_else(|| {
        ParseError::new(format!(
            "trace capture {} uses undefined callsite {}",
            open.capture.capture_id, callsite_id,
        ))
    })?;

    if callsite.fields.len() != value_count {
        return Err(ParseError::new(format!(
            "callsite {} declares {} fields but span contains {} values",
            callsite_id,
            callsite.fields.len(),
            value_count,
        )));
    }

    if kind == SpanKind::Async && depth != 0 {
        return Err(ParseError::new(format!(
            "async span {callsite_id} has non-zero depth {depth}"
        )));
    }

    let mut values = Vec::with_capacity(value_count);
    for _ in 0..value_count {
        values.push(parser.value()?);
    }
    parser.finish()?;

    if open.capture.spans.len() >= open.expected_spans {
        return Err(ParseError::new(format!(
            "trace capture {} contains more spans than its header declared",
            open.capture.capture_id,
        )));
    }

    if let Some(track_name) = tracks.get(&track_id) {
        open.capture
            .tracks
            .entry(track_id)
            .or_insert_with(|| track_name.clone());
    }

    open.capture
        .callsites
        .entry(callsite_id)
        .or_insert_with(|| callsite.clone());

    open.capture.spans.push(ParsedSpan {
        callsite_id,
        kind,
        track_id,
        depth,
        start_cycles,
        duration_cycles,
        flow_id,
        values,
    });

    Ok(())
}

fn parse_metric_definition(
    payload: &str,
    definitions: &mut BTreeMap<u16, ParsedMetricDefinition>,
) -> Result<(), ParseError> {
    let mut parser = LineParser::new(payload);

    let id = parser.number("id=")?;
    let target = parser.component("target=")?;
    let name = parser.component("name=")?;
    let kind = parse_metric_kind(parser.token("kind=")?)?;
    let unit = parser.component("unit=")?;
    parser.finish()?;

    if definitions.contains_key(&id) {
        return Err(ParseError::new(format!(
            "trace defines metric {id} more than once"
        )));
    }

    definitions.insert(
        id,
        ParsedMetricDefinition {
            id,
            target,
            name,
            kind,
            unit,
        },
    );

    Ok(())
}

fn parse_metric(
    payload: &str,
    open: &mut OpenCapture,
    definitions: &BTreeMap<u16, ParsedMetricDefinition>,
) -> Result<(), ParseError> {
    let mut parser = LineParser::new(payload);

    let id = parser.number("id=")?;
    let at_cycles = parser.number("at=")?;

    let definition = definitions.get(&id).ok_or_else(|| {
        ParseError::new(format!(
            "trace capture {} uses undefined metric {}",
            open.capture.capture_id, id,
        ))
    })?;

    if open.capture.metrics.contains_key(&id) {
        return Err(ParseError::new(format!(
            "trace capture {} records metric {} more than once",
            open.capture.capture_id, id,
        )));
    }

    let metric = match definition.kind {
        MetricKind::Gauge => {
            let value = parser.number("value=")?;
            ParsedMetric {
                id,
                at_cycles,
                count: 1,
                sum: value,
                max: value,
            }
        }

        MetricKind::Counter | MetricKind::Distribution => {
            let count = parser.number("count=")?;
            let sum = parser.number("sum=")?;
            let max = parser.number("max=")?;

            if count == 0 {
                return Err(ParseError::new(format!("metric {id} has zero observations")));
            }
            if max > sum {
                return Err(ParseError::new(format!(
                    "metric {id} has max {max} greater than sum {sum}"
                )));
            }

            ParsedMetric {
                id,
                at_cycles,
                count,
                sum,
                max,
            }
        }
    };

    parser.finish()?;

    open.capture
        .metric_definitions
        .insert(id, definition.clone());
    open.capture.metrics.insert(id, metric);

    Ok(())
}

fn parse_end(payload: &str) -> Result<u32, ParseError> {
    let mut parser = LineParser::new(payload);
    let capture_id = parser.number("id=")?;
    parser.finish()?;
    Ok(capture_id)
}

fn validate_capture(open: &OpenCapture) -> Result<(), ParseError> {
    if open.expected_spans != open.capture.spans.len() {
        return Err(ParseError::new(format!(
            "trace capture {} declares {} spans but contains {}",
            open.capture.capture_id,
            open.expected_spans,
            open.capture.spans.len(),
        )));
    }

    if open.expected_metrics != open.capture.metrics.len() {
        return Err(ParseError::new(format!(
            "trace capture {} declares {} metrics but contains {}",
            open.capture.capture_id,
            open.expected_metrics,
            open.capture.metrics.len(),
        )));
    }

    Ok(())
}

fn parse_span_kind(value: &str) -> Result<SpanKind, ParseError> {
    match value {
        "sync" => Ok(SpanKind::Sync),
        "async" => Ok(SpanKind::Async),
        "instant" => Ok(SpanKind::Instant),
        _ => Err(ParseError::new(format!("unknown span kind `{value}`"))),
    }
}

fn parse_metric_kind(value: &str) -> Result<MetricKind, ParseError> {
    match value {
        "counter" => Ok(MetricKind::Counter),
        "distribution" => Ok(MetricKind::Distribution),
        "gauge" => Ok(MetricKind::Gauge),
        _ => Err(ParseError::new(format!("unknown metric kind `{value}`"))),
    }
}

struct LineParser<'a> {
    original: &'a str,
    rest: &'a str,
}

impl<'a> LineParser<'a> {
    fn new(line: &'a str) -> Self {
        Self {
            original: line,
            rest: line,
        }
    }

    fn number<T>(&mut self, prefix: &str) -> Result<T, ParseError>
    where
        T: core::str::FromStr,
    {
        let token = self.token(prefix)?;
        token.parse().map_err(|_| {
            ParseError::new(format!(
                "invalid numeric value `{token}` after `{prefix}` in `{}`",
                self.original,
            ))
        })
    }

    fn component(&mut self, prefix: &str) -> Result<String, ParseError> {
        self.skip_whitespace();

        let rest = self.rest.strip_prefix(prefix).ok_or_else(|| {
            ParseError::new(format!(
                "expected `{prefix}` in trace record `{}`",
                self.original
            ))
        })?;

        let colon = rest.find(':').ok_or_else(|| {
            ParseError::new(format!(
                "missing length separator after `{prefix}` in `{}`",
                self.original
            ))
        })?;

        let length_text = &rest[..colon];
        if length_text.is_empty() {
            return Err(ParseError::new(format!(
                "missing component length after `{prefix}` in `{}`",
                self.original
            )));
        }

        let length: usize = length_text.parse().map_err(|_| {
            ParseError::new(format!(
                "invalid component length `{length_text}` in `{}`",
                self.original
            ))
        })?;

        let contents = &rest[colon + 1..];
        let value = contents.get(..length).ok_or_else(|| {
            ParseError::new(format!(
                "component after `{prefix}` declares {length} bytes but record is shorter or splits UTF-8 in `{}`",
                self.original
            ))
        })?;

        let tail = contents.get(length..).ok_or_else(|| {
            ParseError::new(format!(
                "component after `{prefix}` does not end on a UTF-8 boundary in `{}`",
                self.original
            ))
        })?;

        self.rest = tail;
        Ok(value.to_string())
    }

    fn value(&mut self) -> Result<ParsedValue, ParseError> {
        self.skip_whitespace();

        if self.rest.starts_with("s:") {
            let value = self.component("s:")?;
            return Ok(ParsedValue::Str(value));
        }

        let token = self.token("")?;

        if let Some(value) = token.strip_prefix("u:") {
            let parsed = value.parse::<u32>().map_err(|_| {
                ParseError::new(format!(
                    "invalid unsigned trace value `{token}` in `{}`",
                    self.original
                ))
            })?;
            return Ok(ParsedValue::Unsigned(parsed));
        }

        if let Some(value) = token.strip_prefix("i:") {
            let parsed = value.parse::<i32>().map_err(|_| {
                ParseError::new(format!(
                    "invalid signed trace value `{token}` in `{}`",
                    self.original
                ))
            })?;
            return Ok(ParsedValue::Signed(parsed));
        }

        if let Some(value) = token.strip_prefix("b:") {
            return match value {
                "0" => Ok(ParsedValue::Bool(false)),
                "1" => Ok(ParsedValue::Bool(true)),
                _ => Err(ParseError::new(format!(
                    "boolean trace value must be b:0 or b:1, got `{token}` in `{}`",
                    self.original
                ))),
            };
        }

        Err(ParseError::new(format!(
            "unknown trace value encoding `{token}` in `{}`",
            self.original
        )))
    }

    fn token(&mut self, prefix: &str) -> Result<&'a str, ParseError> {
        self.skip_whitespace();

        let rest = self.rest.strip_prefix(prefix).ok_or_else(|| {
            ParseError::new(format!(
                "expected `{prefix}` in trace record `{}`",
                self.original
            ))
        })?;

        let end = rest
            .char_indices()
            .find_map(|(index, character)| character.is_ascii_whitespace().then_some(index))
            .unwrap_or(rest.len());

        let token = &rest[..end];
        if token.is_empty() {
            return Err(ParseError::new(format!(
                "missing value after `{prefix}` in `{}`",
                self.original
            )));
        }

        self.rest = &rest[end..];
        Ok(token)
    }

    fn finish(mut self) -> Result<(), ParseError> {
        self.skip_whitespace();
        if !self.rest.is_empty() {
            return Err(ParseError::new(format!(
                "unexpected trailing data `{}` in `{}`",
                self.rest, self.original
            )));
        }
        Ok(())
    }

    fn skip_whitespace(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t']);
    }
}
