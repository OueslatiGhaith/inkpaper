use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;

use crate::{
    device::{client::DeviceClient, screenshot::write_portrait_png},
    trace,
};

pub mod scenario;

use scenario::{Scenario, Step};

const X4_PRO_TARGET: &str = "xtensa-esp32s3-none-elf";
const X4_PRO_PACKAGE: &str = "inkpaper-x4-pro";
const PROFILING_ELF: &str = "target/xtensa-esp32s3-none-elf/profiling/inkpaper-x4-pro";

#[derive(Debug, Args)]
pub struct BenchArgs {
    /// Path to a TOML benchmark scenario file
    pub scenario: PathBuf,

    /// Output directory for trace, Perfetto file, device logs, screenshots, and summary.json
    #[arg(short, long)]
    pub out_dir: Option<PathBuf>,

    /// Explicit serial port path (auto-detects ESP32-S3 USB-Serial-JTAG if omitted)
    #[arg(short, long)]
    pub port: Option<String>,

    /// Skip rebuilding the profiling firmware before flashing
    #[arg(long)]
    pub no_build: bool,

    /// Drive an already-running device over USB serial without launching probe-rs
    #[arg(long, conflicts_with = "attach")]
    pub no_flash: bool,

    /// Attach probe-rs to already-running firmware to capture traces without reflashing
    #[arg(long)]
    pub attach: bool,

    /// Max time to wait for firmware boot + ping after flash/reboot (ms)
    #[arg(long, default_value_t = 90_000)]
    pub boot_timeout_ms: u64,

    /// Per-command serial I/O timeout (ms)
    #[arg(long, default_value_t = 15_000)]
    pub timeout_ms: u64,

    /// Open the resulting .pftrace in https://ui.perfetto.dev
    #[arg(long)]
    pub open: bool,

    /// Print the final run summary as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Serialize)]
struct StepReport {
    index: usize,
    action: String,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    screen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Debug, Serialize)]
struct BenchSummary {
    scenario: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    out_dir: PathBuf,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_log: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pftrace: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_log: Option<PathBuf>,
    screenshots: Vec<PathBuf>,
    steps: Vec<StepReport>,
}

struct ProbeSession {
    child: Child,
    ready: Arc<AtomicBool>,
    readers: Vec<JoinHandle<()>>,
}

impl ProbeSession {
    fn spawn(attach: bool, elf: &Path, trace_log: &Path, device_log: &Path) -> Result<Self> {
        let log_file = Arc::new(Mutex::new(
            File::create(device_log)
                .with_context(|| format!("failed to create {}", device_log.display()))?,
        ));

        let mut cmd = Command::new("probe-rs");
        cmd.arg(if attach { "attach" } else { "run" })
            .arg("--chip=esp32s3");
        if !attach {
            cmd.arg("--preverify");
        }
        cmd.arg("--always-print-stacktrace")
            .arg("--target-output-file")
            .arg(format!("rtt:trace={}", trace_log.display()))
            .arg(elf)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .context("failed to spawn `probe-rs`; is it installed on PATH?")?;

        let ready = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(spawn_log_tee(
                stdout,
                Arc::clone(&log_file),
                Arc::clone(&ready),
                attach,
            ));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(spawn_log_tee(
                stderr,
                Arc::clone(&log_file),
                Arc::clone(&ready),
                attach,
            ));
        }

        Ok(Self {
            child,
            ready,
            readers,
        })
    }

    fn wait_for_flash(&mut self, timeout: Duration, device_log: &Path) -> Result<()> {
        let start = Instant::now();
        while !self.ready.load(Ordering::Acquire) {
            self.ensure_alive(device_log)?;
            if start.elapsed() >= timeout {
                bail!(
                    "timed out waiting for probe-rs to finish flashing; inspect {}",
                    device_log.display()
                );
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// Waits for `probe-rs attach` to connect to RTT, drains any pre-attach
    /// bytes, and verifies that a `trace/v5 reset` marker has landed in
    /// `trace_log` so subsequent captures form a standalone trace session.
    fn wait_for_attach(
        &mut self,
        client: &mut DeviceClient,
        trace_log: &Path,
        timeout: Duration,
        device_log: &Path,
    ) -> Result<()> {
        let start = Instant::now();
        let mut last_reset = None;
        while start.elapsed() < timeout {
            self.ensure_alive(device_log)?;

            let should_send_reset = match last_reset {
                None => true,
                Some(at) => Instant::now().saturating_duration_since(at) >= Duration::from_millis(400),
            };
            if should_send_reset {
                client.trace_reset()?;
                last_reset = Some(Instant::now());
            }

            if file_contains_trace_reset(trace_log) {
                return Ok(());
            }

            thread::sleep(Duration::from_millis(50));
        }

        bail!(
            "timed out waiting for probe-rs attach to record `trace/v5 reset` in {}; inspect {}",
            trace_log.display(),
            device_log.display()
        );
    }

    fn ensure_alive(&mut self, device_log: &Path) -> Result<()> {
        if let Some(status) = self.child.try_wait().context("failed polling probe-rs")? {
            bail!(
                "probe-rs exited early with status {status}; inspect {}",
                device_log.display()
            );
        }
        Ok(())
    }

    fn stop_gracefully(mut self) -> Result<()> {
        // Send SIGINT on Unix so probe-rs flushes `--target-output-file` before exiting.
        #[cfg(unix)]
        {
            let pid = self.child.id().to_string();
            let _ = Command::new("kill")
                .args(["-INT", &pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();

            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if self.child.try_wait()?.is_some() {
                    for handle in self.readers.drain(..) {
                        let _ = handle.join();
                    }
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(50));
            }
        }

        let _ = self.child.kill();
        let _ = self.child.wait();
        for handle in self.readers.drain(..) {
            let _ = handle.join();
        }
        Ok(())
    }
}

fn file_contains_trace_reset(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    raw.lines().any(|line| {
        line.split_once("trace/v5 ")
            .is_some_and(|(_, record)| record.trim() == "reset")
    })
}

fn spawn_log_tee<R: std::io::Read + Send + 'static>(
    reader: R,
    log_file: Arc<Mutex<File>>,
    ready: Arc<AtomicBool>,
    attach: bool,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf_reader = BufReader::new(reader);
        let mut line = Vec::new();
        while let Ok(n) = buf_reader.read_until(b'\n', &mut line) {
            if n == 0 {
                break;
            }
            if !ready.load(Ordering::Relaxed) {
                let text = String::from_utf8_lossy(&line);
                let is_ready = if attach {
                    text.contains("[defmt]")
                        || text.contains("[trace]")
                        || text.contains("control cmd:")
                        || text.contains("trace/v5")
                } else {
                    text.contains("Finished in")
                        || text.contains("USB serial control task started")
                        || text.contains("InkPaper X4 Pro boot")
                };
                if is_ready {
                    ready.store(true, Ordering::Release);
                }
            }
            if let Ok(mut file) = log_file.lock() {
                let _ = file.write_all(&line);
            }
            line.clear();
        }
    })
}

impl Drop for ProbeSession {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub fn run(args: BenchArgs) -> Result<()> {
    let scenario = Scenario::load(&args.scenario)?;
    let out_dir = args
        .out_dir
        .clone()
        .unwrap_or_else(|| default_out_dir(&scenario.name));
    fs::create_dir_all(&out_dir)
        .with_context(|| format!("failed to create {}", out_dir.display()))?;

    let elf_path = PathBuf::from(PROFILING_ELF);
    let capture_trace = !args.no_flash;

    if capture_trace && !args.attach && !args.no_build {
        build_profiling_firmware()?;
    }
    if capture_trace && !elf_path.exists() {
        bail!(
            "profiling ELF not found at {}; build it first or omit --no-build/--attach",
            elf_path.display()
        );
    }

    let trace_log_path = out_dir.join("trace.log");
    let device_log_path = out_dir.join("device.log");
    let mut probe = if capture_trace {
        eprintln!(
            "[bench] starting probe-rs {} (logs: {})",
            if args.attach { "attach" } else { "run" },
            device_log_path.display()
        );
        Some(ProbeSession::spawn(
            args.attach,
            &elf_path,
            &trace_log_path,
            &device_log_path,
        )?)
    } else {
        None
    };

    let cmd_timeout = Duration::from_millis(args.timeout_ms);
    let boot_timeout = Duration::from_millis(args.boot_timeout_ms);

    if let Some(session) = probe.as_mut()
        && !args.attach
    {
        eprintln!("[bench] flashing firmware via probe-rs...");
        session.wait_for_flash(boot_timeout, &device_log_path)?;
    }

    let run_start = Instant::now();
    eprintln!("[bench] waiting for device control port...");
    let (mut client, pong) =
        DeviceClient::connect_when_ready(args.port.as_deref(), cmd_timeout, boot_timeout)?;
    if let Some(session) = probe.as_mut() {
        session.ensure_alive(&device_log_path)?;
    }

    let initial_idle = client.wait_idle()?;
    eprintln!(
        "[bench] connected {} (uptime={}ms trace={} screen={} frame={})",
        client.port_path(),
        pong.uptime_ms,
        pong.trace,
        initial_idle.screen,
        initial_idle.frame,
    );

    if let Some(session) = probe.as_mut()
        && args.attach
        && pong.trace
    {
        eprintln!("[bench] syncing RTT trace session for --attach...");
        session.wait_for_attach(&mut client, &trace_log_path, boot_timeout, &device_log_path)?;
    }

    let mut screenshots = Vec::new();
    let mut step_reports = Vec::with_capacity(scenario.steps.len());

    for (index, step) in scenario.steps.iter().enumerate() {
        if let Some(session) = probe.as_mut() {
            session.ensure_alive(&device_log_path)?;
        }
        let report = execute_step(
            index,
            step,
            &mut client,
            &args,
            &out_dir,
            &mut screenshots,
        )?;
        eprintln!(
            "[bench] step {}/{}: {} ({}ms){}",
            index + 1,
            scenario.steps.len(),
            report.action,
            report.elapsed_ms,
            report
                .detail
                .as_deref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default(),
        );
        step_reports.push(report);
    }

    if capture_trace {
        let _ = client.trace_flush();
        // Give probe-rs a moment to drain the final RTT trace bytes to disk.
        std::thread::sleep(Duration::from_millis(250));
    }

    drop(client);
    if let Some(session) = probe.take() {
        session.stop_gracefully()?;
    }

    let (trace_log, pftrace) = if capture_trace && trace_log_path.exists() {
        let raw = fs::read_to_string(&trace_log_path).unwrap_or_default();
        if raw.trim().is_empty() {
            eprintln!(
                "[bench] warning: {} is empty (was firmware built with --features trace?)",
                trace_log_path.display()
            );
            (Some(trace_log_path), None)
        } else {
            let pf_path = out_dir.join("trace.pftrace");
            let written = trace::convert_to_perfetto(&trace_log_path, Some(&pf_path))?;
            (Some(trace_log_path), Some(written))
        }
    } else {
        (None, None)
    };

    let summary = BenchSummary {
        scenario: scenario.name,
        description: scenario.description,
        out_dir: out_dir.clone(),
        elapsed_ms: run_start.elapsed().as_millis() as u64,
        trace_log,
        pftrace: pftrace.clone(),
        device_log: capture_trace.then_some(device_log_path),
        screenshots,
        steps: step_reports,
    };

    let summary_path = out_dir.join("summary.json");
    fs::write(&summary_path, serde_json::to_string_pretty(&summary)?)
        .with_context(|| format!("failed to write {}", summary_path.display()))?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!(
            "bench `{}` complete in {}ms -> {}",
            summary.scenario,
            summary.elapsed_ms,
            summary.out_dir.display()
        );
        if let Some(pf) = &summary.pftrace {
            println!("  pftrace: {}", pf.display());
        }
        println!("  screenshots: {}", summary.screenshots.len());
        println!("  summary: {}", summary_path.display());
    }

    if args.open {
        let Some(pf) = pftrace else {
            bail!("--open requested, but no Perfetto trace was captured");
        };
        trace::open_in_perfetto_ui(&pf)?;
    }

    Ok(())
}

fn execute_step(
    index: usize,
    step: &Step,
    client: &mut DeviceClient,
    args: &BenchArgs,
    out_dir: &Path,
    screenshots: &mut Vec<PathBuf>,
) -> Result<StepReport> {
    let started = Instant::now();
    let mut screen = None;
    let mut frame = None;
    let mut detail = None;

    let action = match step {
        Step::WaitIdle => {
            let idle = client.wait_idle()?;
            screen = Some(idle.screen);
            frame = Some(idle.frame);
            "wait_idle".to_owned()
        }
        Step::Sleep { ms } => {
            std::thread::sleep(Duration::from_millis(*ms));
            detail = Some(format!("{ms}ms"));
            "sleep".to_owned()
        }
        Step::Status => {
            let st = client.status()?;
            detail = Some(format!("screen={} heap_free={}", st.screen, st.heap_free));
            screen = Some(st.screen);
            frame = Some(st.frame);
            "status".to_owned()
        }
        Step::AssertScreen { screen: expected } => {
            let st = client.status()?;
            if st.screen != *expected {
                bail!(
                    "step #{}: expected screen `{expected}`, got `{}` (frame={})",
                    index + 1,
                    st.screen,
                    st.frame
                );
            }
            screen = Some(st.screen);
            frame = Some(st.frame);
            detail = Some(format!("matched `{expected}`"));
            "assert_screen".to_owned()
        }
        Step::Screenshot { name } => {
            let path = out_dir.join("screenshots").join(name);
            let shot = client.screenshot()?;
            write_portrait_png(&path, shot.format, &shot.bytes)?;
            frame = Some(shot.frame);
            detail = Some(path.display().to_string());
            screenshots.push(path);
            "screenshot".to_owned()
        }
        Step::UiTree { save } => {
            let tree = client.ui_tree()?;
            screen = Some(tree.screen.clone());
            frame = Some(tree.frame);
            if let Some(rel) = save {
                let path = out_dir.join(rel);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&path, serde_json::to_string_pretty(&tree)?)?;
                detail = Some(format!("{} items -> {}", tree.items.len(), path.display()));
            } else {
                detail = Some(format!("{} items", tree.items.len()));
            }
            "ui_tree".to_owned()
        }
        Step::Button {
            button,
            repeat,
            wait_idle,
        } => {
            for _ in 0..(*repeat).max(1) {
                client.button(button.wire_name())?;
                if *wait_idle {
                    let idle = client.wait_idle()?;
                    screen = Some(idle.screen);
                    frame = Some(idle.frame);
                }
            }
            detail = Some(format!("{} x{}", button.wire_name(), (*repeat).max(1)));
            "button".to_owned()
        }
        Step::Tap {
            x,
            y,
            repeat,
            wait_idle,
        } => {
            for _ in 0..(*repeat).max(1) {
                client.tap(*x, *y)?;
                if *wait_idle {
                    let idle = client.wait_idle()?;
                    screen = Some(idle.screen);
                    frame = Some(idle.frame);
                }
            }
            detail = Some(format!("({x},{y}) x{}", (*repeat).max(1)));
            "tap".to_owned()
        }
        Step::TapId {
            id,
            repeat,
            wait_idle,
        } => {
            for _ in 0..(*repeat).max(1) {
                client.tap_id(id)?;
                if *wait_idle {
                    let idle = client.wait_idle()?;
                    screen = Some(idle.screen);
                    frame = Some(idle.frame);
                }
            }
            detail = Some(format!("id={id}"));
            "tap_id".to_owned()
        }
        Step::TapText {
            text,
            repeat,
            wait_idle,
        } => {
            for _ in 0..(*repeat).max(1) {
                client.tap_text(text)?;
                if *wait_idle {
                    let idle = client.wait_idle()?;
                    screen = Some(idle.screen);
                    frame = Some(idle.frame);
                }
            }
            detail = Some(format!("text={text:?}"));
            "tap_text".to_owned()
        }
        Step::LongPress { x, y, wait_idle } => {
            client.long_press(*x, *y)?;
            if *wait_idle {
                let idle = client.wait_idle()?;
                screen = Some(idle.screen);
                frame = Some(idle.frame);
            }
            detail = Some(format!("({x},{y})"));
            "long_press".to_owned()
        }
        Step::Drag {
            x1,
            y1,
            x2,
            y2,
            steps,
            wait_idle,
        } => {
            client.drag(*x1, *y1, *x2, *y2, *steps)?;
            if *wait_idle {
                let idle = client.wait_idle()?;
                screen = Some(idle.screen);
                frame = Some(idle.frame);
            }
            detail = Some(format!("({x1},{y1})->({x2},{y2})"));
            "drag".to_owned()
        }
        Step::TraceMark { label } => {
            let traced = client.trace_mark(label)?;
            detail = Some(format!("{label:?} (trace={traced})"));
            "trace_mark".to_owned()
        }
        Step::TraceFlush => {
            client.trace_flush()?;
            "trace_flush".to_owned()
        }
        Step::TraceReset => {
            client.trace_reset()?;
            "trace_reset".to_owned()
        }
        Step::Reboot { wait_boot_ms } => {
            client.reboot()?;
            std::thread::sleep(Duration::from_millis(400));
            let wait = Duration::from_millis(wait_boot_ms.unwrap_or(args.boot_timeout_ms));
            let cmd_timeout = Duration::from_millis(args.timeout_ms);
            let (reconnected, _) =
                DeviceClient::connect_when_ready(args.port.as_deref(), cmd_timeout, wait)?;
            *client = reconnected;
            let idle = client.wait_idle()?;
            screen = Some(idle.screen);
            frame = Some(idle.frame);
            "reboot".to_owned()
        }
    };

    Ok(StepReport {
        index,
        action,
        elapsed_ms: started.elapsed().as_millis() as u64,
        screen,
        frame,
        detail,
    })
}

fn build_profiling_firmware() -> Result<()> {
    eprintln!("[bench] building {X4_PRO_PACKAGE} (profiling, features=trace,control)...");
    let status = Command::new("cargo")
        .args([
            "+inkpaper-esp",
            "build",
            "-p",
            X4_PRO_PACKAGE,
            "--target",
            X4_PRO_TARGET,
            "--profile",
            "profiling",
            "--features",
            "trace,control",
        ])
        .status()
        .context("failed to invoke `cargo +inkpaper-esp build`")?;

    if !status.success() {
        bail!("firmware build failed with status {status}");
    }
    Ok(())
}

fn default_out_dir(scenario_name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let safe_name: String = scenario_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    PathBuf::from("target/perf/bench").join(format!("{safe_name}-{stamp}"))
}
