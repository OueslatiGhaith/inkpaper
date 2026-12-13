#![cfg(feature = "recording")]

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use inkpaper_trace::{CycleClock, MetricKind, TraceMetrics, capture, init};

static CYCLE_CLOCK: AtomicU32 = AtomicU32::new(0);
static MONOTONIC_CLOCK: AtomicU64 = AtomicU64::new(0);

fn cycle_clock() -> u32 {
    CYCLE_CLOCK.load(Ordering::Relaxed)
}

fn monotonic_clock() -> u64 {
    MONOTONIC_CLOCK.load(Ordering::Relaxed)
}

static CLOCK: CycleClock = CycleClock::new(cycle_clock, 240_000_000, monotonic_clock, 1_000_000);

#[derive(Default, TraceMetrics)]
#[trace(target = "ui", skip_zero)]
struct SampleMetrics {
    #[trace(group = "render")]
    nodes_mounted: u64,
    #[trace(group = "render")]
    zero_skipped: u64,
    #[trace(group = "glyph_cache", unit = "bytes", always)]
    bytes_used: usize,
    #[trace(target = "custom.ops", name = "dispatches", counter)]
    calls: u32,
    #[trace(skip)]
    internal: bool,
}

#[test]
fn derive_trace_metrics_emits_configured_fields() {
    CYCLE_CLOCK.store(100, Ordering::Relaxed);
    MONOTONIC_CLOCK.store(0, Ordering::Relaxed);
    init(&CLOCK, None);

    let metrics = SampleMetrics {
        nodes_mounted: 12,
        zero_skipped: 0,
        bytes_used: 0,
        calls: 3,
        internal: true,
    };

    assert!(metrics.internal);
    inkpaper_trace::record_metrics(&metrics);

    let capture = capture().unwrap();
    assert_eq!(capture.metrics(), 3);

    let m0 = capture.metric(0).unwrap();
    assert_eq!(m0.metadata().target(), "ui.render");
    assert_eq!(m0.metadata().name(), "nodes_mounted");
    assert_eq!(m0.kind(), MetricKind::Gauge);
    assert_eq!(m0.sum(), 12);

    let m1 = capture.metric(1).unwrap();
    assert_eq!(m1.metadata().target(), "ui.glyph_cache");
    assert_eq!(m1.metadata().name(), "bytes_used");
    assert_eq!(m1.kind(), MetricKind::Gauge);
    assert_eq!(m1.unit(), "bytes");
    assert_eq!(m1.sum(), 0);

    let m2 = capture.metric(2).unwrap();
    assert_eq!(m2.metadata().target(), "custom.ops");
    assert_eq!(m2.metadata().name(), "dispatches");
    assert_eq!(m2.kind(), MetricKind::Counter);
    assert_eq!(m2.sum(), 3);
}
