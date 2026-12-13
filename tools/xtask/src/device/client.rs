use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serialport::{ClearBuffer, SerialPort, SerialPortType};

use super::screenshot::{FramebufferFormat, PHYSICAL_HEIGHT, PHYSICAL_WIDTH};

/// Espressif ESP32-S3 built-in USB-Serial-JTAG USB identifiers.
pub const ESP32S3_USB_JTAG_VID: u16 = 0x303a;
pub const ESP32S3_USB_JTAG_PID: u16 = 0x1001;

#[derive(Debug, Clone, Serialize)]
pub struct DetectedPort {
    pub path: String,
    pub esp32s3_jtag: bool,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub product: Option<String>,
    pub serial_number: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PingResponse {
    pub uptime_ms: u64,
    pub trace: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusResponse {
    pub screen: String,
    pub control_center: bool,
    pub frame: u32,
    pub uptime_ms: u64,
    pub heap_free: usize,
    pub heap_used: usize,
    pub internal_free: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct IdleResponse {
    pub screen: String,
    pub frame: u32,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct PointResponse {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiTreeItem {
    pub id: Option<String>,
    pub interactive: bool,
    pub focusable: bool,
    pub scrollable: bool,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub center_x: i32,
    pub center_y: i32,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiTreeResponse {
    pub screen: String,
    pub frame: u32,
    pub items: Vec<UiTreeItem>,
}

#[derive(Debug, Clone)]
pub struct ScreenshotResponse {
    pub frame: u32,
    pub format: FramebufferFormat,
    pub bytes: Vec<u8>,
}

pub fn list_ports() -> Result<Vec<DetectedPort>> {
    let ports = serialport::available_ports().context("failed to enumerate serial ports")?;
    let mut detected = Vec::new();
    for info in ports {
        let (vid, pid, product, serial_number) = match info.port_type {
            SerialPortType::UsbPort(usb) => (Some(usb.vid), Some(usb.pid), usb.product, usb.serial_number),
            _ => (None, None, None, None),
        };
        let esp32s3_jtag = vid == Some(ESP32S3_USB_JTAG_VID) && pid == Some(ESP32S3_USB_JTAG_PID);
        detected.push(DetectedPort {
            path: info.port_name,
            esp32s3_jtag,
            vid,
            pid,
            product,
            serial_number,
        });
    }
    Ok(detected)
}

/// Auto-detects the ESP32-S3 USB-Serial-JTAG port, preferring `/dev/cu.*` on macOS.
pub fn resolve_port(explicit: Option<&str>) -> Result<String> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }

    let ports = list_ports()?;
    let matches: Vec<&DetectedPort> = ports.iter().filter(|p| p.esp32s3_jtag).collect();

    if matches.is_empty() {
        bail!(
            "no ESP32-S3 USB-Serial-JTAG port found (VID {:04x} PID {:04x}); pass --port or run `cargo xtask device ports`",
            ESP32S3_USB_JTAG_VID,
            ESP32S3_USB_JTAG_PID,
        );
    }

    // On macOS IOKit reports both `/dev/tty.*` and `/dev/cu.*` for the same device;
    // prefer `/dev/cu.*` so opening never blocks waiting for DCD.
    if let Some(cu) = matches.iter().find(|p| p.path.starts_with("/dev/cu.")) {
        return Ok(cu.path.clone());
    }

    Ok(matches[0].path.clone())
}

pub struct DeviceClient {
    port_path: String,
    reader: BufReader<Box<dyn SerialPort>>,
}

impl DeviceClient {
    pub fn connect(explicit_port: Option<&str>, timeout: Duration) -> Result<Self> {
        let port_path = resolve_port(explicit_port)?;
        let mut port = serialport::new(&port_path, 115_200)
            .timeout(timeout)
            .open()
            .with_context(|| format!("failed to open serial port `{port_path}`"))?;
        drain_startup_rx(&mut *port, timeout)?;
        Ok(Self {
            port_path,
            reader: BufReader::new(port),
        })
    }

    /// Waits for the device serial port to appear and answer `ping` within `wait_for_boot`.
    pub fn connect_when_ready(
        explicit_port: Option<&str>,
        timeout: Duration,
        wait_for_boot: Duration,
    ) -> Result<(Self, PingResponse)> {
        let start = Instant::now();
        let mut last_err = anyhow!("timed out waiting for device");

        while start.elapsed() < wait_for_boot {
            match Self::connect(explicit_port, timeout.min(Duration::from_millis(1500))) {
                Ok(mut client) => match client.ping() {
                    Ok(pong) => {
                        client.set_timeout(timeout)?;
                        return Ok((client, pong));
                    }
                    Err(err) => {
                        last_err = err;
                    }
                },
                Err(err) => {
                    last_err = err;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        Err(last_err.context("device did not respond to ping before timeout"))
    }

    pub fn set_timeout(&mut self, timeout: Duration) -> Result<()> {
        self.reader
            .get_mut()
            .set_timeout(timeout)
            .context("failed to update serial port timeout")
    }

    pub fn port_path(&self) -> &str {
        &self.port_path
    }

    fn send_command(&mut self, cmd: &str) -> Result<()> {
        let port = self.reader.get_mut();
        port.write_all(cmd.as_bytes())
            .with_context(|| format!("failed to send `{cmd}` to {}", self.port_path))?;
        port.write_all(b"\n")
            .with_context(|| format!("failed to send newline to {}", self.port_path))?;
        port.flush()
            .with_context(|| format!("failed to flush serial port {}", self.port_path))?;
        Ok(())
    }

    fn read_response_line(&mut self) -> Result<String> {
        let mut line = String::new();
        loop {
            line.clear();
            let read = self
                .reader
                .read_line(&mut line)
                .with_context(|| format!("failed reading response from {}", self.port_path))?;
            if read == 0 {
                bail!("unexpected EOF from serial port {}", self.port_path);
            }
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_owned());
            }
        }
    }

    fn request_line(&mut self, cmd: &str) -> Result<String> {
        self.send_command(cmd)?;
        let line = self.read_response_line()?;
        parse_ok_line(&line).map(str::to_owned)
    }

    pub fn ping(&mut self) -> Result<PingResponse> {
        let rest = self.request_line("ping")?;
        let kv = parse_kv(&rest);
        Ok(PingResponse {
            uptime_ms: parse_req(&kv, "uptime_ms")?,
            trace: parse_req_bool(&kv, "trace")?,
        })
    }

    pub fn status(&mut self) -> Result<StatusResponse> {
        let rest = self.request_line("status")?;
        let kv = parse_kv(&rest);
        Ok(StatusResponse {
            screen: parse_req_str(&kv, "screen")?.to_owned(),
            control_center: parse_req_bool(&kv, "control_center")?,
            frame: parse_req(&kv, "frame")?,
            uptime_ms: parse_req(&kv, "uptime_ms")?,
            heap_free: parse_req(&kv, "heap_free")?,
            heap_used: parse_req(&kv, "heap_used")?,
            internal_free: parse_req(&kv, "internal_free")?,
        })
    }

    pub fn wait_idle(&mut self) -> Result<IdleResponse> {
        let rest = self.request_line("wait-idle")?;
        let kv = parse_kv(&rest);
        Ok(IdleResponse {
            screen: parse_req_str(&kv, "screen")?.to_owned(),
            frame: parse_req(&kv, "frame")?,
        })
    }

    pub fn button(&mut self, button: &str) -> Result<()> {
        let _ = self.request_line(&format!("button {button}"))?;
        Ok(())
    }

    pub fn tap(&mut self, x: i32, y: i32) -> Result<PointResponse> {
        let rest = self.request_line(&format!("tap {x} {y}"))?;
        parse_point_response(&rest)
    }

    pub fn long_press(&mut self, x: i32, y: i32) -> Result<PointResponse> {
        let rest = self.request_line(&format!("long-press {x} {y}"))?;
        parse_point_response(&rest)
    }

    pub fn drag(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, steps: u32) -> Result<()> {
        let _ = self.request_line(&format!("drag {x1} {y1} {x2} {y2} {steps}"))?;
        Ok(())
    }

    pub fn tap_id(&mut self, id: &str) -> Result<PointResponse> {
        let rest = self.request_line(&format!("tap-id {id}"))?;
        parse_point_response(&rest)
    }

    pub fn tap_text(&mut self, needle: &str) -> Result<PointResponse> {
        let rest = self.request_line(&format!("tap-text {needle}"))?;
        parse_point_response(&rest)
    }

    pub fn ui_tree(&mut self) -> Result<UiTreeResponse> {
        let rest = self.request_line("ui-tree")?;
        let kv = parse_kv(&rest);
        let count: usize = parse_req(&kv, "count")?;
        let screen = parse_req_str(&kv, "screen")?.to_owned();
        let frame: u32 = parse_req(&kv, "frame")?;

        let mut items = Vec::with_capacity(count);
        for idx in 0..count {
            let line = self.read_response_line()?;
            let item = parse_ui_tree_item(&line)
                .with_context(|| format!("invalid ui-tree line #{idx}: `{line}`"))?;
            items.push(item);
        }

        Ok(UiTreeResponse {
            screen,
            frame,
            items,
        })
    }

    pub fn screenshot(&mut self) -> Result<ScreenshotResponse> {
        let rest = self.request_line("screenshot")?;
        let kv = parse_kv(&rest);
        let byte_len: usize = parse_req(&kv, "bytes")?;
        let format = FramebufferFormat::parse(parse_req_str(&kv, "format")?)?;
        let phys_w: usize = parse_req(&kv, "phys_w")?;
        let phys_h: usize = parse_req(&kv, "phys_h")?;
        if phys_w != PHYSICAL_WIDTH || phys_h != PHYSICAL_HEIGHT {
            bail!(
                "unexpected physical dimensions {phys_w}x{phys_h}, expected {PHYSICAL_WIDTH}x{PHYSICAL_HEIGHT}"
            );
        }
        let frame: u32 = parse_req(&kv, "frame")?;

        let mut bytes = vec![0u8; byte_len];
        self.reader
            .read_exact(&mut bytes)
            .with_context(|| format!("failed reading {byte_len} screenshot bytes"))?;

        Ok(ScreenshotResponse {
            frame,
            format,
            bytes,
        })
    }

    pub fn trace_mark(&mut self, label: &str) -> Result<bool> {
        let rest = self.request_line(&format!("trace-mark {label}"))?;
        let kv = parse_kv(&rest);
        parse_req_bool(&kv, "trace")
    }

    pub fn trace_flush(&mut self) -> Result<()> {
        let _ = self.request_line("trace-flush")?;
        Ok(())
    }

    pub fn trace_reset(&mut self) -> Result<()> {
        let _ = self.request_line("trace-reset")?;
        Ok(())
    }

    pub fn reboot(&mut self) -> Result<()> {
        let _ = self.request_line("reboot")?;
        Ok(())
    }
}

/// Discards stale bytes buffered in the host TTY or ESP32-S3 USB-Serial-JTAG
/// hardware TX FIFO (such as ROM/2nd-stage bootloader logs) right after open.
fn drain_startup_rx(port: &mut dyn SerialPort, restore_timeout: Duration) -> Result<()> {
    let _ = port.clear(ClearBuffer::Input);
    port.set_timeout(Duration::from_millis(25))
        .context("failed to configure serial drain timeout")?;

    let deadline = Instant::now() + Duration::from_millis(250);
    let mut buf = [0u8; 256];
    let mut drained = 0usize;
    while Instant::now() < deadline && drained < 16 * 1024 {
        match port.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                drained += n;
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    let _ = port.clear(ClearBuffer::Input);
    port.set_timeout(restore_timeout)
        .context("failed to restore serial port timeout")?;
    Ok(())
}

fn parse_ok_line(line: &str) -> Result<&str> {
    if line == "ok" {
        return Ok("");
    }
    if let Some(rest) = line.strip_prefix("ok ") {
        return Ok(rest.trim());
    }
    if let Some(err) = line.strip_prefix("err ") {
        bail!("device error: {}", err.trim());
    }
    bail!("unexpected device response: `{line}`")
}

fn parse_kv(rest: &str) -> BTreeMap<&str, &str> {
    let mut map = BTreeMap::new();
    for token in rest.split_whitespace() {
        if let Some((k, v)) = token.split_once('=') {
            map.insert(k, v);
        }
    }
    map
}

fn parse_req_str<'a>(kv: &BTreeMap<&str, &'a str>, key: &str) -> Result<&'a str> {
    kv.get(key)
        .copied()
        .ok_or_else(|| anyhow!("missing `{key}` in device response"))
}

fn parse_req<T: std::str::FromStr>(kv: &BTreeMap<&str, &str>, key: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    let raw = parse_req_str(kv, key)?;
    raw.parse::<T>()
        .map_err(|err| anyhow!("invalid `{key}={raw}`: {err}"))
}

fn parse_req_bool(kv: &BTreeMap<&str, &str>, key: &str) -> Result<bool> {
    match parse_req_str(kv, key)? {
        "0" | "false" => Ok(false),
        "1" | "true" => Ok(true),
        other => bail!("invalid boolean `{key}={other}`"),
    }
}

fn parse_point_response(rest: &str) -> Result<PointResponse> {
    let kv = parse_kv(rest);
    Ok(PointResponse {
        x: parse_req(&kv, "x")?,
        y: parse_req(&kv, "y")?,
    })
}

fn parse_ui_tree_item(line: &str) -> Result<UiTreeItem> {
    let rest = line
        .strip_prefix("item ")
        .ok_or_else(|| anyhow!("expected `item ` prefix"))?;

    let (head, text) = match rest.split_once(" text=") {
        Some((head, text)) => (head, text),
        None => (rest, ""),
    };

    let kv = parse_kv(head);
    let id = match parse_req_str(&kv, "id")? {
        "-" => None,
        other => Some(other.to_owned()),
    };
    let x: i32 = parse_req(&kv, "x")?;
    let y: i32 = parse_req(&kv, "y")?;
    let w: i32 = parse_req(&kv, "w")?;
    let h: i32 = parse_req(&kv, "h")?;

    Ok(UiTreeItem {
        id,
        interactive: parse_req_bool(&kv, "interactive")?,
        focusable: parse_req_bool(&kv, "focusable")?,
        scrollable: parse_req_bool(&kv, "scrollable")?,
        x,
        y,
        w,
        h,
        center_x: x + w / 2,
        center_y: y + h / 2,
        text: text.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ui_tree_item_with_spaces_in_text() {
        let line = "item id=settings-text:0 interactive=1 focusable=1 scrollable=0 x=0 y=98 w=480 h=64 text=Text Settings";
        let item = parse_ui_tree_item(line).unwrap();
        assert_eq!(item.id.as_deref(), Some("settings-text:0"));
        assert!(item.interactive);
        assert!(item.focusable);
        assert!(!item.scrollable);
        assert_eq!((item.x, item.y, item.w, item.h), (0, 98, 480, 64));
        assert_eq!((item.center_x, item.center_y), (240, 130));
        assert_eq!(item.text, "Text Settings");
    }

    #[test]
    fn parses_ok_and_error_lines() {
        assert_eq!(parse_ok_line("ok").unwrap(), "");
        assert_eq!(parse_ok_line("ok frame=3").unwrap(), "frame=3");
        let err = parse_ok_line("err element id not found").unwrap_err();
        assert!(err.to_string().contains("element id not found"));
    }
}
