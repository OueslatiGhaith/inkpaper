use core::fmt::{self, Write};

use crate::{TextEncodeError, TraceCapture, write_text_capture};

const TRACE_LINE_BYTES: usize = 512;

struct DefmtLineWriter<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> DefmtLineWriter<N> {
    const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    fn push(&mut self, value: &str) -> fmt::Result {
        let end = self.len.checked_add(value.len()).ok_or(fmt::Error)?;
        if end > self.bytes.len() {
            return Err(fmt::Error);
        }

        self.bytes[self.len..end].copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }

    fn flush_line(&mut self) -> fmt::Result {
        if self.len == 0 {
            return Ok(());
        }

        let line = core::str::from_utf8(&self.bytes[..self.len]).map_err(|_| fmt::Error)?;
        defmt::info!("{=str}", line);
        self.len = 0;
        Ok(())
    }
}

impl<const N: usize> Write for DefmtLineWriter<N> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let mut remaining = value;

        while let Some(newline) = remaining.find('\n') {
            self.push(&remaining[..newline])?;
            self.flush_line()?;
            remaining = &remaining[newline + 1..];
        }

        self.push(remaining)
    }
}

/// Built-in trace sink that logs `trace/v5` captures via `defmt::info!`.
pub fn defmt_sink(capture: &TraceCapture) {
    let mut writer = DefmtLineWriter::<TRACE_LINE_BYTES>::new();

    let result = write_text_capture(capture, &mut writer)
        .and_then(|_| writer.flush_line().map_err(|_| TextEncodeError::Write));

    if result.is_err() {
        defmt::info!("trace/v5 encode_error id={=u32}", capture.id());
    }
}
