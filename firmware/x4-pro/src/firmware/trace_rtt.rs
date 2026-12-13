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
}

impl<'a, const N: usize> RttLineWriter<'a, N> {
    fn new(channel: &'a mut UpChannel) -> Self {
        Self {
            channel,
            bytes: [0; N],
            len: 0,
        }
    }

    fn flush(&mut self) {
        if self.len > 0 {
            self.channel.write(&self.bytes[..self.len]);
            self.len = 0;
        }
    }
}

impl<const N: usize> Write for RttLineWriter<'_, N> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        for byte in value.as_bytes() {
            if self.len == self.bytes.len() {
                self.flush();
            }
            self.bytes[self.len] = *byte;
            self.len += 1;
            if *byte == b'\n' {
                self.flush();
            }
        }
        Ok(())
    }
}

fn rtt_sink(capture: &TraceCapture) {
    let mut channel = critical_section::with(|cs| TRACE_CHANNEL.borrow(cs).borrow_mut().take());

    if let Some(ref mut channel) = channel {
        let mut writer = RttLineWriter::<512>::new(channel);
        if inkpaper_trace::write_text_capture(capture, &mut writer).is_ok() {
            writer.flush();
        } else {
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
