use core::{
    cell::RefCell,
    fmt::{self, Write},
};

use critical_section::Mutex;
use esp_hal::{system::Cpu, time::Instant, xtensa_lx::timer::get_cycle_count};
use inkpaper_trace::{CycleClock, TraceCapture};
use rtt_target::UpChannel;

const CLOCK_HZ: u32 = 240_000_000;
const MONOTONIC_HZ: u32 = 1_000_000;

fn monotonic_ticks() -> u64 {
    Instant::now().duration_since_epoch().as_micros()
}

fn current_core_id() -> u8 {
    match Cpu::current() {
        Cpu::ProCpu => 0,
        Cpu::AppCpu => 1,
    }
}

fn core_name(id: u8) -> &'static str {
    match id {
        0 => "Core 0 (UI & App)",
        1 => "Core 1 (IO & Input)",
        _ => "Core",
    }
}

static TRACE_CLOCK: CycleClock =
    CycleClock::new(get_cycle_count, CLOCK_HZ, monotonic_ticks, MONOTONIC_HZ)
        .with_tracks(current_core_id, core_name);

static TRACE_CHANNEL: Mutex<RefCell<Option<UpChannel>>> = Mutex::new(RefCell::new(None));

struct RttLineWriter<'a, const N: usize> {
    channel: &'a mut UpChannel,
    bytes: [u8; N],
    len: usize,
    /// Set once the host fails to drain the RTT channel within the bounded wait,
    /// avoiding repeated stalls when running without a connected debugger.
    stalled: bool,
}

impl<'a, const N: usize> RttLineWriter<'a, N> {
    const DRAIN_WAIT_MICROS: u64 = 150_000;

    fn new(channel: &'a mut UpChannel) -> Self {
        Self {
            channel,
            bytes: [0; N],
            len: 0,
            stalled: false,
        }
    }

    fn flush(&mut self) -> fmt::Result {
        if self.len == 0 {
            return Ok(());
        }
        if self.stalled {
            self.len = 0;
            return Err(fmt::Error);
        }
        let mut written = self.channel.write(&self.bytes[..self.len]);
        if written == 0 {
            let start = Instant::now();
            while written == 0 && start.elapsed().as_micros() < Self::DRAIN_WAIT_MICROS {
                written = self.channel.write(&self.bytes[..self.len]);
            }
            if written == 0 {
                self.stalled = true;
                self.len = 0;
                return Err(fmt::Error);
            }
        }
        self.len = 0;
        Ok(())
    }
}

impl<const N: usize> Write for RttLineWriter<'_, N> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        for byte in value.as_bytes() {
            if self.len == self.bytes.len() {
                self.flush()?;
            }
            self.bytes[self.len] = *byte;
            self.len += 1;
            if *byte == b'\n' {
                self.flush()?;
            }
        }
        Ok(())
    }
}

fn rtt_sink(capture: &TraceCapture) {
    let mut channel = critical_section::with(|cs| TRACE_CHANNEL.borrow(cs).borrow_mut().take());

    if let Some(ref mut channel) = channel {
        let mut writer = RttLineWriter::<512>::new(channel);
        let ok = inkpaper_trace::write_text_capture(capture, &mut writer).is_ok()
            && writer.flush().is_ok();
        if !ok && !writer.stalled {
            channel.write(b"trace/v5 encode_error id=0\n");
        }
    }

    if let Some(channel) = channel {
        critical_section::with(|cs| {
            *TRACE_CHANNEL.borrow(cs).borrow_mut() = Some(channel);
        });
    }
}

pub(super) fn init(channel: UpChannel) {
    critical_section::with(|cs| {
        *TRACE_CHANNEL.borrow(cs).borrow_mut() = Some(channel);
    });
    inkpaper_trace::init(&TRACE_CLOCK, Some(rtt_sink));
}

/// Discards buffered trace data, resets text definitions, and emits a
/// `trace/v5 reset` marker on the RTT trace channel so attached sessions
/// produce standalone traces.
#[cfg(feature = "control")]
pub(super) fn reset_session() {
    inkpaper_trace::clear();

    let mut channel = critical_section::with(|cs| TRACE_CHANNEL.borrow(cs).borrow_mut().take());

    if let Some(ref mut channel) = channel {
        let mut writer = RttLineWriter::<64>::new(channel);
        let _ = inkpaper_trace::write_text_reset(&mut writer);
        let _ = writer.flush();
    } else {
        inkpaper_trace::reset_text_definitions();
    }

    if let Some(channel) = channel {
        critical_section::with(|cs| {
            *TRACE_CHANNEL.borrow(cs).borrow_mut() = Some(channel);
        });
    }
}
