use std::path::PathBuf;

use clap::{Parser, Subcommand};

mod bench;
mod device;
mod fixtures;
mod text_quality;
mod trace;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// generate EPUB fixtures
    Fixtures,

    /// measure reader text as the device draws it
    TextQuality {
        /// name of this run, written to target/text-quality/<label>
        #[arg(short, long, default_value = "latest")]
        label: String,

        /// label of an earlier run to compare against
        #[arg(short, long)]
        compare: Option<String>,

        /// least glyph coverage (0-255) that inks a pixel, instead of the device default
        #[arg(long)]
        min_ink_coverage: Option<u8>,

        /// draw autohinted glyphs, as firmware built with the `hinting` feature does
        #[arg(long)]
        hinted: bool,
    },

    /// convert a trace/v5 capture to Perfetto (or open an existing .pftrace directly)
    Trace {
        /// trace/v5 capture file (or an existing .pftrace/.perfetto-trace)
        input: PathBuf,

        /// output Perfetto trace file (defaults to <input>.pftrace)
        #[arg(short, long)]
        output: Option<PathBuf>,

        /// open the resulting trace directly in https://ui.perfetto.dev
        #[arg(long)]
        open: bool,
    },

    /// control a connected X4 Pro over USB-Serial-JTAG CDC
    Device(device::DeviceArgs),

    /// run a reproducible TOML scenario against X4 Pro with Perfetto trace capture
    Bench(bench::BenchArgs),
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Fixtures => fixtures::generate()?,
        Command::TextQuality {
            label,
            compare,
            min_ink_coverage,
            hinted,
        } => text_quality::run(&label, compare.as_deref(), min_ink_coverage, hinted)?,
        Command::Trace {
            input,
            output,
            open,
        } => trace::run(&input, output.as_deref(), open)?,
        Command::Device(args) => device::run(args)?,
        Command::Bench(args) => bench::run(args)?,
    }

    Ok(())
}
