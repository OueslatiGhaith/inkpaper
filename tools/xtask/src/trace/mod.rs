use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

const PERFETTO_UI_ORIGIN: &str = "https://ui.perfetto.dev";
// Perfetto UI's CSP only allows local fetches on port 9001 (shared with trace_processor --httpd).
const PERFETTO_HTTP_PORT: u16 = 9001;
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);

pub fn run(input: &Path, output: Option<&Path>, open: bool) -> Result<()> {
    let trace_path = if is_perfetto_file(input) && output.is_none() {
        input.to_path_buf()
    } else {
        let converted = convert_to_perfetto(input, output)?;
        println!("wrote {}", converted.display());
        converted
    };

    if open {
        open_in_perfetto_ui(&trace_path)?;
    }

    Ok(())
}

fn is_perfetto_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("pftrace" | "perfetto-trace"),
    )
}

pub fn convert_to_perfetto(input: &Path, output: Option<&Path>) -> Result<PathBuf> {
    let log =
        fs::read_to_string(input).with_context(|| format!("failed to read {}", input.display()))?;

    let trace = inkpaper_trace::convert_log_to_perfetto(&log)
        .with_context(|| format!("failed to convert {} to Perfetto", input.display()))?;

    let output = output
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_output_path(input));

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    fs::write(&output, trace).with_context(|| format!("failed to write {}", output.display()))?;

    Ok(output)
}

fn default_output_path(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("inkpaper-trace");

    input.with_file_name(format!("{stem}.pftrace"))
}

pub fn open_in_perfetto_ui(trace_path: &Path) -> Result<()> {
    let bytes = fs::read(trace_path)
        .with_context(|| format!("failed to read {}", trace_path.display()))?;

    let file_name = trace_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("trace.pftrace")
        .to_owned();

    let bind_addr = format!("127.0.0.1:{PERFETTO_HTTP_PORT}");
    let listener = TcpListener::bind(&bind_addr).with_context(|| {
        format!(
            "failed to bind {bind_addr} for Perfetto UI (port {PERFETTO_HTTP_PORT} is required by Perfetto's CSP; stop any other process using it)"
        )
    })?;

    listener
        .set_nonblocking(true)
        .context("failed to configure Perfetto HTTP server")?;

    let trace_url = format!("http://127.0.0.1:{PERFETTO_HTTP_PORT}/{file_name}");
    let ui_url = format!("{PERFETTO_UI_ORIGIN}/#!/?url={trace_url}&referrer=open_trace_in_ui");

    println!("opening {ui_url}");
    if let Err(err) = launch_browser(&ui_url) {
        eprintln!("could not launch browser automatically ({err}); open the URL above manually");
    }

    let deadline = Instant::now() + OPEN_TIMEOUT;
    let expected_path = format!("/{file_name}");

    while Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, _)) => {
                if handle_request(stream, &expected_path, &bytes)? {
                    return Ok(());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => return Err(err).context("Perfetto HTTP accept failed"),
        }
    }

    bail!("timed out waiting for Perfetto UI to fetch {trace_url}");
}

fn handle_request(mut stream: TcpStream, expected_path: &str, bytes: &[u8]) -> Result<bool> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));

    let mut request_line = String::new();
    {
        let mut reader = BufReader::new(&stream);
        if reader.read_line(&mut request_line)? == 0 {
            return Ok(false);
        }
        // Drain remaining headers before writing response.
        let mut header = String::new();
        loop {
            header.clear();
            let read = reader.read_line(&mut header)?;
            if read == 0 || header == "\r\n" || header == "\n" {
                break;
            }
        }
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("");
    let path = raw_path.split('?').next().unwrap_or("");

    let cors = format!(
        "Access-Control-Allow-Origin: {PERFETTO_UI_ORIGIN}\r\n\
         Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
         Access-Control-Allow-Headers: *\r\n\
         Access-Control-Allow-Private-Network: true\r\n\
         Cache-Control: no-cache\r\n\
         Connection: close\r\n"
    );

    if method == "OPTIONS" {
        write!(stream, "HTTP/1.1 204 No Content\r\n{cors}\r\n")?;
        stream.flush()?;
        return Ok(false);
    }

    if path != expected_path {
        write!(
            stream,
            "HTTP/1.1 404 Not Found\r\n{cors}Content-Length: 0\r\n\r\n"
        )?;
        stream.flush()?;
        return Ok(false);
    }

    write!(
        stream,
        "HTTP/1.1 200 OK\r\n{cors}Content-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
        bytes.len(),
    )?;

    if method == "GET" {
        stream.write_all(bytes)?;
        stream.flush()?;
        let _ = stream.shutdown(Shutdown::Write);
        std::thread::sleep(Duration::from_millis(100));
        return Ok(true);
    }

    stream.flush()?;
    Ok(false)
}

fn launch_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(url).status()?;

    #[cfg(target_os = "linux")]
    let status = Command::new("xdg-open").arg(url).status()?;

    #[cfg(target_os = "windows")]
    let status = Command::new("cmd").args(["/C", "start", "", url]).status()?;

    if !status.success() {
        bail!("browser launcher exited with {status}");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{default_output_path, is_perfetto_file};

    #[test]
    fn defaults_output_to_pftrace_extension() {
        assert_eq!(
            default_output_path(Path::new("target/perf/latest.trace")),
            Path::new("target/perf/latest.pftrace"),
        );
    }

    #[test]
    fn recognizes_existing_perfetto_files() {
        assert!(is_perfetto_file(Path::new("sim.pftrace")));
        assert!(is_perfetto_file(Path::new("old.perfetto-trace")));
        assert!(!is_perfetto_file(Path::new("latest.log")));
    }
}
