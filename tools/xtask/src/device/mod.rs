use std::{path::PathBuf, time::Duration};

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;

pub mod client;
pub mod screenshot;

use client::{DeviceClient, IdleResponse, PointResponse, list_ports};
use screenshot::write_portrait_png;

#[derive(Debug, Args)]
pub struct DeviceArgs {
    /// Serial port path (auto-detects ESP32-S3 USB-Serial-JTAG if omitted)
    #[arg(short, long, global = true)]
    pub port: Option<String>,

    /// Serial I/O timeout per command in milliseconds
    #[arg(long, global = true, default_value_t = 15_000)]
    pub timeout_ms: u64,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: DeviceCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DeviceButton {
    Left,
    Right,
    Home,
    PowerShort,
    PowerLong,
}

impl DeviceButton {
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Home => "home",
            Self::PowerShort => "power-short",
            Self::PowerLong => "power-long",
        }
    }
}

#[derive(Debug, Args)]
pub struct ActionOptions {
    /// Wait for the device to finish processing, rendering, and presenting before returning
    #[arg(long)]
    pub wait: bool,

    /// Capture a PNG screenshot after waiting for idle
    #[arg(long)]
    pub screenshot: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum DeviceCommand {
    /// List available serial ports and highlight ESP32-S3 USB-Serial-JTAG devices
    Ports,

    /// Verify USB serial control link is alive
    Ping,

    /// Query current screen, frame id, uptime, and heap statistics
    Status,

    /// Block until pending inputs, deferred work, and e-ink presentation finish
    WaitIdle,

    /// Dump visible interactive, identified, and text UI elements with logical bounds
    UiTree,

    /// Capture the current framebuffer to a Portrait 480x800 PNG
    Screenshot {
        /// Output PNG path
        output: PathBuf,
    },

    /// Inject a hardware button or Home/Power press
    Button {
        button: DeviceButton,
        #[command(flatten)]
        opts: ActionOptions,
    },

    /// Tap logical screen coordinates (480x800 portrait)
    Tap {
        x: i32,
        y: i32,
        #[command(flatten)]
        opts: ActionOptions,
    },

    /// Tap the center of a visible UI element by ElementId (e.g. `settings-text:0`)
    TapId {
        id: String,
        #[command(flatten)]
        opts: ActionOptions,
    },

    /// Tap the center of the topmost visible UI element matching a text substring
    TapText {
        text: String,
        #[command(flatten)]
        opts: ActionOptions,
    },

    /// Long-press logical screen coordinates (480x800 portrait)
    LongPress {
        x: i32,
        y: i32,
        #[command(flatten)]
        opts: ActionOptions,
    },

    /// Drag from (x1, y1) to (x2, y2) in logical screen coordinates
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[arg(long, default_value_t = 4)]
        steps: u32,
        #[command(flatten)]
        opts: ActionOptions,
    },

    /// Emit a Perfetto instant marker on the device and flush trace buffers
    TraceMark { label: String },

    /// Flush buffered trace records on the device to RTT
    TraceFlush,

    /// Discard buffered trace records, reset definitions, and emit a `trace/v5 reset` marker
    TraceReset,

    /// Trigger a software reset on the device
    Reboot,
}

#[derive(Debug, Serialize)]
struct ActionOutcome {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    point: Option<PointResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle: Option<IdleResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    screenshot: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    screenshot_frame: Option<u32>,
}

pub fn run(args: DeviceArgs) -> Result<()> {
    if matches!(args.command, DeviceCommand::Ports) {
        let ports = list_ports()?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&ports)?);
        } else if ports.is_empty() {
            println!("no serial ports detected");
        } else {
            for port in &ports {
                let tag = if port.esp32s3_jtag { " [ESP32-S3]" } else { "" };
                let product = port.product.as_deref().unwrap_or("");
                println!("{}{tag}  {product}", port.path);
            }
        }
        return Ok(());
    }

    let timeout = Duration::from_millis(args.timeout_ms);
    let mut client = DeviceClient::connect(args.port.as_deref(), timeout)?;

    match args.command {
        DeviceCommand::Ports => unreachable!(),
        DeviceCommand::Ping => {
            let pong = client.ping()?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&pong)?);
            } else {
                println!(
                    "pong ({}) uptime={}ms trace={}",
                    client.port_path(),
                    pong.uptime_ms,
                    pong.trace
                );
            }
        }
        DeviceCommand::Status => {
            let status = client.status()?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!(
                    "screen={} control_center={} frame={} uptime={}ms heap_free={} heap_used={} internal_free={}",
                    status.screen,
                    status.control_center,
                    status.frame,
                    status.uptime_ms,
                    status.heap_free,
                    status.heap_used,
                    status.internal_free,
                );
            }
        }
        DeviceCommand::WaitIdle => {
            let idle = client.wait_idle()?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&idle)?);
            } else {
                println!("idle screen={} frame={}", idle.screen, idle.frame);
            }
        }
        DeviceCommand::UiTree => {
            let tree = client.ui_tree()?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&tree)?);
            } else {
                println!(
                    "screen={} frame={} items={}",
                    tree.screen,
                    tree.frame,
                    tree.items.len()
                );
                for item in &tree.items {
                    let id = item.id.as_deref().unwrap_or("-");
                    let kind = if item.interactive { "btn" } else { "txt" };
                    println!(
                        "  [{kind}] id={id} rect=({},{},{}x{}) center=({},{}) {:?}",
                        item.x, item.y, item.w, item.h, item.center_x, item.center_y, item.text
                    );
                }
            }
        }
        DeviceCommand::Screenshot { output } => {
            let shot = client.screenshot()?;
            write_portrait_png(&output, shot.format, &shot.bytes)?;
            if args.json {
                let info = serde_json::json!({
                    "path": output,
                    "frame": shot.frame,
                    "width": screenshot::LOGICAL_WIDTH,
                    "height": screenshot::LOGICAL_HEIGHT,
                    "bytes": shot.bytes.len(),
                });
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!(
                    "wrote {} (frame={}, {}x{}, {} raw bytes)",
                    output.display(),
                    shot.frame,
                    screenshot::LOGICAL_WIDTH,
                    screenshot::LOGICAL_HEIGHT,
                    shot.bytes.len(),
                );
            }
        }
        DeviceCommand::Button { button, opts } => {
            client.button(button.wire_name())?;
            finish_action(&mut client, None, opts, args.json)?;
        }
        DeviceCommand::Tap { x, y, opts } => {
            let pt = client.tap(x, y)?;
            finish_action(&mut client, Some(pt), opts, args.json)?;
        }
        DeviceCommand::TapId { id, opts } => {
            let pt = client.tap_id(&id)?;
            finish_action(&mut client, Some(pt), opts, args.json)?;
        }
        DeviceCommand::TapText { text, opts } => {
            let pt = client.tap_text(&text)?;
            finish_action(&mut client, Some(pt), opts, args.json)?;
        }
        DeviceCommand::LongPress { x, y, opts } => {
            let pt = client.long_press(x, y)?;
            finish_action(&mut client, Some(pt), opts, args.json)?;
        }
        DeviceCommand::Drag {
            x1,
            y1,
            x2,
            y2,
            steps,
            opts,
        } => {
            client.drag(x1, y1, x2, y2, steps)?;
            finish_action(&mut client, None, opts, args.json)?;
        }
        DeviceCommand::TraceMark { label } => {
            let traced = client.trace_mark(&label)?;
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "label": label,
                        "trace": traced,
                    }))?
                );
            } else {
                println!("trace-mark {:?} (trace={traced})", label);
            }
        }
        DeviceCommand::TraceFlush => {
            client.trace_flush()?;
            if args.json {
                println!("{}", serde_json::json!({ "ok": true }));
            } else {
                println!("flushed");
            }
        }
        DeviceCommand::TraceReset => {
            client.trace_reset()?;
            if args.json {
                println!("{}", serde_json::json!({ "ok": true }));
            } else {
                println!("reset");
            }
        }
        DeviceCommand::Reboot => {
            client.reboot()?;
            if args.json {
                println!("{}", serde_json::json!({ "ok": true }));
            } else {
                println!("rebooting");
            }
        }
    }

    Ok(())
}

fn finish_action(
    client: &mut DeviceClient,
    point: Option<PointResponse>,
    opts: ActionOptions,
    json: bool,
) -> Result<()> {
    let idle = if opts.wait || opts.screenshot.is_some() {
        Some(client.wait_idle()?)
    } else {
        None
    };

    let (screenshot_path, screenshot_frame) = if let Some(path) = opts.screenshot {
        let shot = client.screenshot()?;
        write_portrait_png(&path, shot.format, &shot.bytes)?;
        (Some(path), Some(shot.frame))
    } else {
        (None, None)
    };

    if json {
        let outcome = ActionOutcome {
            ok: true,
            point,
            idle,
            screenshot: screenshot_path,
            screenshot_frame,
        };
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        let mut summary = String::from("ok");
        if let Some(pt) = point {
            summary.push_str(&format!(" ({},{})", pt.x, pt.y));
        }
        if let Some(idle) = idle {
            summary.push_str(&format!(" screen={} frame={}", idle.screen, idle.frame));
        }
        if let Some(path) = screenshot_path {
            summary.push_str(&format!(" screenshot={}", path.display()));
        }
        println!("{summary}");
    }

    Ok(())
}
