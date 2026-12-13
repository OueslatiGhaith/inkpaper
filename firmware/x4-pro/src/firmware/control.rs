#[cfg(feature = "trace")]
use alloc::boxed::Box;
use alloc::{format, string::String, vec::Vec};
use core::fmt::Write as _;

use defmt::{debug, info, warn};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{Read as _, Write as _};
use esp_alloc::MemoryCapability;
use esp_hal::{
    peripherals::USB_DEVICE,
    usb::usb_serial_jtag::{UsbSerialJtag, UsbSerialJtagTx},
};
use inkpaper_app::{AppInputEvent, InkPaperApp};
use inkpaper_ui::{ElementId, Entity, Point, Rect, px};

use crate::firmware::{
    framebuffer::{
        FramebufferStorage, LOGICAL_HEIGHT, LOGICAL_WIDTH, PHYSICAL_HEIGHT, PHYSICAL_WIDTH,
    },
    input::{
        Button, ButtonEdge, ButtonEvent, INPUT_EVENTS, InputEvent, POWER_BUTTON_EVENTS,
        PowerButtonEvent, TouchEvent,
    },
    presenter::{Presenter, UiRuntime},
    rpc::{self, Reply},
};

const MAX_COMMAND_LINE_BYTES: usize = 512;
const MAX_UI_TEXT_BYTES: usize = 96;
const TX_TIMEOUT: Duration = Duration::from_secs(5);
const RPC_CHANNEL_CAPACITY: usize = 2;

static CONTROL_COMMANDS: Channel<CriticalSectionRawMutex, ControlRequest, RPC_CHANNEL_CAPACITY> =
    Channel::new();

/// Requests serviced by the Core 0 main loop at idle boundaries.
pub(crate) enum ControlRequest {
    Status(Reply<StatusInfo>),
    WaitIdle(Reply<IdleInfo>),
    Screenshot(Reply<ScreenshotData>),
    UiTree(Reply<UiTreeSnapshot>),
    FindElement {
        query: String,
        by_text: bool,
        reply: Reply<Option<(i32, i32)>>,
    },
    TraceMark {
        label: String,
        reply: Reply<bool>,
    },
    TraceFlush(Reply<()>),
    TraceReset(Reply<()>),
}

pub(crate) struct StatusInfo {
    screen: &'static str,
    control_center: bool,
    frame_id: u32,
}

pub(crate) struct IdleInfo {
    screen: &'static str,
    frame_id: u32,
}

pub(crate) struct ScreenshotData {
    frame_id: u32,
    grayscale: bool,
    bytes: Vec<u8>,
}

pub(crate) struct UiTreeItem {
    id: Option<ElementId>,
    interactive: bool,
    focusable: bool,
    scrollable: bool,
    bounds: Rect,
    text: String,
}

pub(crate) struct UiTreeSnapshot {
    screen: &'static str,
    frame_id: u32,
    items: Vec<UiTreeItem>,
}

/// Waits for the next Core 0 control request from `control_task`.
pub(crate) async fn next_request() -> ControlRequest {
    CONTROL_COMMANDS.receive().await
}

/// Handles one Core 0 control request at a main-loop idle boundary (after all
/// pending input, deferred work, rendering, and display presentation finished).
pub(crate) fn handle_request(
    request: ControlRequest,
    runtime: &UiRuntime,
    app: Entity<InkPaperApp>,
    presenter: &Presenter,
    frame: &FramebufferStorage,
) {
    let frame_id = presenter.last_frame_id();
    let (screen, control_center) = runtime
        .update(app, |app, _| {
            (app.screen_name(), app.is_control_center_open())
        })
        .unwrap_or(("unknown", false));

    match request {
        ControlRequest::Status(reply) => {
            reply.send(StatusInfo {
                screen,
                control_center,
                frame_id,
            });
        }
        ControlRequest::WaitIdle(reply) => {
            reply.send(IdleInfo { screen, frame_id });
        }
        ControlRequest::Screenshot(reply) => {
            let grayscale = frame.has_grayscale();
            let (lsb, msb) = frame.planes();
            let mut bytes = Vec::with_capacity(if grayscale {
                lsb.len() + msb.len()
            } else {
                lsb.len()
            });
            bytes.extend_from_slice(lsb);
            if grayscale {
                bytes.extend_from_slice(msb);
            }
            reply.send(ScreenshotData {
                frame_id,
                grayscale,
                bytes,
            });
        }
        ControlRequest::UiTree(reply) => {
            let items = collect_ui_tree(runtime);
            reply.send(UiTreeSnapshot {
                screen,
                frame_id,
                items,
            });
        }
        ControlRequest::FindElement {
            query,
            by_text,
            reply,
        } => {
            let found = if by_text {
                find_by_text(runtime, &query)
            } else {
                find_by_id(runtime, &query)
            };
            reply.send(found);
        }
        ControlRequest::TraceMark { label, reply } => {
            let traced = emit_trace_mark(&label);
            reply.send(traced);
        }
        ControlRequest::TraceFlush(reply) => {
            inkpaper_trace::flush();
            reply.send(());
        }
        ControlRequest::TraceReset(reply) => {
            reset_trace_session();
            reply.send(());
        }
    }
}

#[embassy_executor::task]
pub(crate) async fn control_task(usb_device: USB_DEVICE<'static>) -> ! {
    let usb_serial = UsbSerialJtag::new(usb_device).into_async();
    let (mut rx, mut tx) = usb_serial.split();

    info!("USB serial control task started");

    let mut line_buf: Vec<u8> = Vec::with_capacity(MAX_COMMAND_LINE_BYTES);
    let mut read_buf = [0u8; 64];
    let mut line_overflow = false;
    // Terminate any partial bootloader log left in the USB-Serial-JTAG TX FIFO
    // before emitting our first protocol response line.
    let mut needs_sync_newline = true;

    loop {
        let count = match rx.read(&mut read_buf).await {
            Ok(n) => n,
            Err(_) => {
                Timer::after(Duration::from_millis(20)).await;
                continue;
            }
        };

        for &byte in &read_buf[..count] {
            if byte == b'\n' {
                if line_overflow {
                    line_overflow = false;
                    line_buf.clear();
                    let _ = send_line(&mut tx, "err command line too long\n").await;
                    continue;
                }

                if line_buf.last() == Some(&b'\r') {
                    line_buf.pop();
                }

                if let Ok(line) = core::str::from_utf8(&line_buf) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if needs_sync_newline {
                            needs_sync_newline = false;
                            let _ = send_line(&mut tx, "\n").await;
                        }
                        handle_command(&mut tx, trimmed).await;
                    }
                } else {
                    let _ = send_line(&mut tx, "err invalid utf-8\n").await;
                }

                line_buf.clear();
            } else if line_buf.len() < MAX_COMMAND_LINE_BYTES {
                line_buf.push(byte);
            } else {
                line_overflow = true;
            }
        }
    }
}

async fn handle_command(tx: &mut UsbSerialJtagTx<'static, esp_hal::Async>, line: &str) {
    debug!("control cmd: {}", line);

    let (cmd, rest) = split_command(line);
    match cmd {
        "ping" => {
            let uptime_ms = Instant::now().as_millis();
            let trace = usize::from(cfg!(feature = "trace"));
            let resp = format!("ok pong uptime_ms={uptime_ms} trace={trace}\n");
            let _ = send_line(tx, &resp).await;
        }
        "status" => {
            let info = rpc::call(&CONTROL_COMMANDS, ControlRequest::Status).await;
            let uptime_ms = Instant::now().as_millis();
            let heap_free = esp_alloc::HEAP.free();
            let heap_used = esp_alloc::HEAP.used();
            let internal_free = esp_alloc::HEAP.free_caps(MemoryCapability::Internal.into());
            let cc = usize::from(info.control_center);
            let resp = format!(
                "ok screen={} control_center={} frame={} uptime_ms={} heap_free={} heap_used={} internal_free={}\n",
                info.screen, cc, info.frame_id, uptime_ms, heap_free, heap_used, internal_free,
            );
            let _ = send_line(tx, &resp).await;
        }
        "wait-idle" => {
            let info = rpc::call(&CONTROL_COMMANDS, ControlRequest::WaitIdle).await;
            let resp = format!("ok screen={} frame={}\n", info.screen, info.frame_id);
            let _ = send_line(tx, &resp).await;
        }
        "button" => match rest {
            "left" => {
                inject_button(Button::Left).await;
                let _ = send_line(tx, "ok\n").await;
            }
            "right" => {
                inject_button(Button::Right).await;
                let _ = send_line(tx, "ok\n").await;
            }
            "home" => {
                INPUT_EVENTS
                    .send(InputEvent::Touch(TouchEvent::HomeTap))
                    .await;
                let _ = send_line(tx, "ok\n").await;
            }
            "power-short" => {
                POWER_BUTTON_EVENTS.signal(PowerButtonEvent::ShortPress);
                let _ = send_line(tx, "ok\n").await;
            }
            "power-long" => {
                POWER_BUTTON_EVENTS.signal(PowerButtonEvent::LongPress);
                let _ = send_line(tx, "ok\n").await;
            }
            _ => {
                let _ = send_line(
                    tx,
                    "err expected button <left|right|home|power-short|power-long>\n",
                )
                .await;
            }
        },
        "tap" => match parse_point(rest) {
            Some((x, y)) => {
                inject_tap(x, y).await;
                let resp = format!("ok x={x} y={y}\n");
                let _ = send_line(tx, &resp).await;
            }
            None => {
                let _ = send_line(tx, "err expected tap <x> <y> in 0..480 x 0..800\n").await;
            }
        },
        "long-press" => match parse_point(rest) {
            Some((x, y)) => {
                inject_long_press(x, y).await;
                let resp = format!("ok x={x} y={y}\n");
                let _ = send_line(tx, &resp).await;
            }
            None => {
                let _ = send_line(tx, "err expected long-press <x> <y> in 0..480 x 0..800\n").await;
            }
        },
        "drag" => match parse_drag(rest) {
            Some((x1, y1, x2, y2, steps)) => {
                inject_drag(x1, y1, x2, y2, steps).await;
                let _ = send_line(tx, "ok\n").await;
            }
            None => {
                let _ = send_line(tx, "err expected drag <x1> <y1> <x2> <y2> [steps]\n").await;
            }
        },
        "tap-id" => {
            if rest.is_empty() {
                let _ = send_line(tx, "err expected tap-id <id>\n").await;
                return;
            }
            let found = rpc::call(&CONTROL_COMMANDS, |reply| ControlRequest::FindElement {
                query: String::from(rest),
                by_text: false,
                reply,
            })
            .await;
            match found {
                Some((x, y)) => {
                    inject_tap(x, y).await;
                    let resp = format!("ok x={x} y={y}\n");
                    let _ = send_line(tx, &resp).await;
                }
                None => {
                    let _ = send_line(tx, "err element id not found\n").await;
                }
            }
        }
        "tap-text" => {
            if rest.is_empty() {
                let _ = send_line(tx, "err expected tap-text <text>\n").await;
                return;
            }
            let found = rpc::call(&CONTROL_COMMANDS, |reply| ControlRequest::FindElement {
                query: String::from(rest),
                by_text: true,
                reply,
            })
            .await;
            match found {
                Some((x, y)) => {
                    inject_tap(x, y).await;
                    let resp = format!("ok x={x} y={y}\n");
                    let _ = send_line(tx, &resp).await;
                }
                None => {
                    let _ = send_line(tx, "err element text not found\n").await;
                }
            }
        }
        "ui-tree" => {
            let snapshot = rpc::call(&CONTROL_COMMANDS, ControlRequest::UiTree).await;
            let mut out = String::with_capacity(128 + snapshot.items.len() * 80);
            let _ = writeln!(
                out,
                "ok count={} screen={} frame={}",
                snapshot.items.len(),
                snapshot.screen,
                snapshot.frame_id,
            );
            for item in &snapshot.items {
                let _ = write!(out, "item id=");
                match item.id {
                    Some(id) => {
                        let _ = write!(out, "{id}");
                    }
                    None => out.push('-'),
                }
                let _ = writeln!(
                    out,
                    " interactive={} focusable={} scrollable={} x={} y={} w={} h={} text={}",
                    usize::from(item.interactive),
                    usize::from(item.focusable),
                    usize::from(item.scrollable),
                    item.bounds.x().get(),
                    item.bounds.y().get(),
                    item.bounds.width().get(),
                    item.bounds.height().get(),
                    item.text,
                );
            }
            let _ = send_bytes(tx, out.as_bytes()).await;
        }
        "screenshot" => {
            let shot = rpc::call(&CONTROL_COMMANDS, ControlRequest::Screenshot).await;
            let format_name = if shot.grayscale { "planar2" } else { "binary1" };
            let header = format!(
                "ok bytes={} format={} phys_w={} phys_h={} frame={}\n",
                shot.bytes.len(),
                format_name,
                PHYSICAL_WIDTH,
                PHYSICAL_HEIGHT,
                shot.frame_id,
            );
            if send_bytes(tx, header.as_bytes()).await.is_ok() {
                let _ = send_bytes(tx, &shot.bytes).await;
            }
        }
        "trace-mark" => {
            if rest.is_empty() {
                let _ = send_line(tx, "err expected trace-mark <label>\n").await;
                return;
            }
            let traced = rpc::call(&CONTROL_COMMANDS, |reply| ControlRequest::TraceMark {
                label: String::from(rest),
                reply,
            })
            .await;
            let resp = format!("ok trace={}\n", usize::from(traced));
            let _ = send_line(tx, &resp).await;
        }
        "trace-flush" => {
            rpc::call(&CONTROL_COMMANDS, ControlRequest::TraceFlush).await;
            let _ = send_line(tx, "ok\n").await;
        }
        "trace-reset" => {
            rpc::call(&CONTROL_COMMANDS, ControlRequest::TraceReset).await;
            let _ = send_line(tx, "ok\n").await;
        }
        "reboot" => {
            let _ = send_line(tx, "ok\n").await;
            Timer::after(Duration::from_millis(50)).await;
            esp_hal::system::software_reset();
        }
        _ => {
            let _ = send_line(tx, "err unknown command\n").await;
        }
    }
}

async fn inject_button(button: Button) {
    INPUT_EVENTS
        .send(InputEvent::Button(ButtonEvent::new(
            button,
            ButtonEdge::Pressed,
        )))
        .await;
    INPUT_EVENTS
        .send(InputEvent::Button(ButtonEvent::new(
            button,
            ButtonEdge::Released,
        )))
        .await;
}

async fn inject_tap(x: i32, y: i32) {
    let point = Point::new(px(x), px(y));
    INPUT_EVENTS
        .send(InputEvent::Touch(TouchEvent::Pointer(
            AppInputEvent::PointerDown(point),
        )))
        .await;
    INPUT_EVENTS
        .send(InputEvent::Touch(TouchEvent::Pointer(
            AppInputEvent::PointerUp(point),
        )))
        .await;
}

async fn inject_long_press(x: i32, y: i32) {
    let point = Point::new(px(x), px(y));
    INPUT_EVENTS
        .send(InputEvent::Touch(TouchEvent::Pointer(
            AppInputEvent::PointerDown(point),
        )))
        .await;
    INPUT_EVENTS
        .send(InputEvent::Touch(TouchEvent::Pointer(
            AppInputEvent::PointerLongPress(point),
        )))
        .await;
    INPUT_EVENTS
        .send(InputEvent::Touch(TouchEvent::Pointer(
            AppInputEvent::PointerUp(point),
        )))
        .await;
}

async fn inject_drag(x1: i32, y1: i32, x2: i32, y2: i32, steps: u32) {
    let origin = Point::new(px(x1), px(y1));
    let end = Point::new(px(x2), px(y2));
    INPUT_EVENTS
        .send(InputEvent::Touch(TouchEvent::Pointer(
            AppInputEvent::PointerDown(origin),
        )))
        .await;

    for step in 1..=steps {
        let cur_x = x1 + (x2 - x1) * (step as i32) / (steps as i32);
        let cur_y = y1 + (y2 - y1) * (step as i32) / (steps as i32);
        INPUT_EVENTS
            .send(InputEvent::Touch(TouchEvent::Pointer(
                AppInputEvent::PointerDrag {
                    origin,
                    position: Point::new(px(cur_x), px(cur_y)),
                },
            )))
            .await;
    }

    INPUT_EVENTS
        .send(InputEvent::Touch(TouchEvent::Pointer(
            AppInputEvent::PointerUp(end),
        )))
        .await;
}

async fn send_line(
    tx: &mut UsbSerialJtagTx<'static, esp_hal::Async>,
    text: &str,
) -> Result<(), ()> {
    send_bytes(tx, text.as_bytes()).await
}

async fn send_bytes(
    tx: &mut UsbSerialJtagTx<'static, esp_hal::Async>,
    bytes: &[u8],
) -> Result<(), ()> {
    send_bytes_no_flush(tx, bytes).await?;
    if !bytes.is_empty() && bytes.len().is_multiple_of(64) {
        if with_timeout(TX_TIMEOUT, tx.flush()).await.is_err() {
            warn!("USB control TX flush timed out");
            return Err(());
        }
    }
    Ok(())
}

async fn send_bytes_no_flush(
    tx: &mut UsbSerialJtagTx<'static, esp_hal::Async>,
    bytes: &[u8],
) -> Result<(), ()> {
    match with_timeout(TX_TIMEOUT, tx.write_all(bytes)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => {
            warn!("USB control TX failed or timed out");
            Err(())
        }
    }
}

fn split_command(line: &str) -> (&str, &str) {
    match line.split_once(char::is_whitespace) {
        Some((cmd, rest)) => (cmd, rest.trim()),
        None => (line, ""),
    }
}

fn parse_point(args: &str) -> Option<(i32, i32)> {
    let mut parts = args.split_whitespace();
    let x: i32 = parts.next()?.parse().ok()?;
    let y: i32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    validate_logical_point(x, y)
}

fn parse_drag(args: &str) -> Option<(i32, i32, i32, i32, u32)> {
    let mut parts = args.split_whitespace();
    let x1: i32 = parts.next()?.parse().ok()?;
    let y1: i32 = parts.next()?.parse().ok()?;
    let x2: i32 = parts.next()?.parse().ok()?;
    let y2: i32 = parts.next()?.parse().ok()?;
    let steps: u32 = match parts.next() {
        Some(s) => s.parse().ok()?,
        None => 4,
    };
    if parts.next().is_some() {
        return None;
    }
    validate_logical_point(x1, y1)?;
    validate_logical_point(x2, y2)?;
    Some((x1, y1, x2, y2, steps.clamp(1, 16)))
}

fn validate_logical_point(x: i32, y: i32) -> Option<(i32, i32)> {
    if (0..LOGICAL_WIDTH as i32).contains(&x) && (0..LOGICAL_HEIGHT as i32).contains(&y) {
        Some((x, y))
    } else {
        None
    }
}

fn rect_center(rect: Rect) -> (i32, i32) {
    let cx = (rect.x().get() + rect.width().get() / 2).clamp(0, LOGICAL_WIDTH as i32 - 1);
    let cy = (rect.y().get() + rect.height().get() / 2).clamp(0, LOGICAL_HEIGHT as i32 - 1);
    (cx, cy)
}

fn find_by_id(runtime: &UiRuntime, query: &str) -> Option<(i32, i32)> {
    let mut matched = None;
    runtime.visit_visual_nodes(|node| {
        if let (Some(id), Some(bounds)) = (node.id, node.visible_bounds)
            && id.matches_str(query)
        {
            matched = Some(rect_center(bounds));
        }
    });
    matched
}

fn find_by_text(runtime: &UiRuntime, needle: &str) -> Option<(i32, i32)> {
    let items = collect_ui_tree(runtime);
    // Prefer the topmost interactive element matching the text; fall back to any item.
    if let Some(item) = items
        .iter()
        .rev()
        .find(|item| item.interactive && contains_ascii_case_insensitive(&item.text, needle))
    {
        return Some(rect_center(item.bounds));
    }

    items
        .iter()
        .rev()
        .find(|item| contains_ascii_case_insensitive(&item.text, needle))
        .map(|item| rect_center(item.bounds))
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    h.windows(n.len())
        .any(|window| window.eq_ignore_ascii_case(n))
}

fn collect_ui_tree(runtime: &UiRuntime) -> Vec<UiTreeItem> {
    let mut items: Vec<UiTreeItem> = Vec::new();
    let mut open_ancestors: Vec<(u16, usize)> = Vec::new();

    runtime.visit_visual_nodes(|node| {
        while open_ancestors
            .last()
            .is_some_and(|&(depth, _)| depth >= node.depth)
        {
            open_ancestors.pop();
        }

        let Some(bounds) = node.visible_bounds else {
            return;
        };

        if node.interactive || node.id.is_some() {
            let mut text = String::new();
            if let Some(raw) = node.text {
                append_sanitized_text(&mut text, raw);
            }
            let idx = items.len();
            items.push(UiTreeItem {
                id: node.id,
                interactive: node.interactive,
                focusable: node.focusable,
                scrollable: node.scrollable,
                bounds,
                text,
            });
            open_ancestors.push((node.depth, idx));
        } else if let Some(raw) = node.text {
            if let Some(&(_, parent_idx)) = open_ancestors.last() {
                append_sanitized_text(&mut items[parent_idx].text, raw);
            } else {
                let mut text = String::new();
                append_sanitized_text(&mut text, raw);
                if !text.is_empty() {
                    items.push(UiTreeItem {
                        id: None,
                        interactive: false,
                        focusable: false,
                        scrollable: false,
                        bounds,
                        text,
                    });
                }
            }
        }
    });

    items
}

fn append_sanitized_text(dest: &mut String, raw: &str) {
    let mut needs_space = !dest.is_empty();
    let mut last_was_space = false;

    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };

        if mapped == ' ' {
            if !dest.is_empty() && !last_was_space {
                needs_space = true;
            }
            last_was_space = true;
            continue;
        }

        let extra = usize::from(needs_space) + mapped.len_utf8();
        if dest.len() + extra > MAX_UI_TEXT_BYTES {
            break;
        }
        if needs_space {
            dest.push(' ');
            needs_space = false;
        }
        dest.push(mapped);
        last_was_space = false;
    }
}

#[cfg(feature = "trace")]
fn emit_trace_mark(label: &str) -> bool {
    let static_label = intern_mark_label(label);
    inkpaper_trace::event!(target: "control", "mark", label = static_label);
    inkpaper_trace::flush();
    true
}

#[cfg(not(feature = "trace"))]
fn emit_trace_mark(_label: &str) -> bool {
    false
}

#[cfg(feature = "trace")]
fn reset_trace_session() {
    crate::firmware::trace_rtt::reset_session();
}

#[cfg(not(feature = "trace"))]
fn reset_trace_session() {}

/// Interns up to 64 distinct control trace-mark labels into static PSRAM strings
/// so `inkpaper_trace::event!` can carry dynamic host-provided labels safely.
#[cfg(feature = "trace")]
fn intern_mark_label(label: &str) -> &'static str {
    use core::cell::RefCell;

    const MAX_INTERNED_LABELS: usize = 64;
    const MAX_LABEL_BYTES: usize = 64;

    static LABELS: critical_section::Mutex<RefCell<Vec<&'static str>>> =
        critical_section::Mutex::new(RefCell::new(Vec::new()));

    let mut truncated = String::new();
    for ch in label.chars() {
        if ch.is_control() {
            continue;
        }
        if truncated.len() + ch.len_utf8() > MAX_LABEL_BYTES {
            break;
        }
        truncated.push(ch);
    }

    critical_section::with(|cs| {
        let mut table = LABELS.borrow_ref_mut(cs);
        if let Some(&existing) = table.iter().find(|&&s| s == truncated.as_str()) {
            return existing;
        }
        if table.len() >= MAX_INTERNED_LABELS {
            return "<overflow>";
        }
        let leaked: &'static str = Box::leak(truncated.into_boxed_str());
        table.push(leaked);
        leaked
    })
}
