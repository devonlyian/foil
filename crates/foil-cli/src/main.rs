use clap::Parser;

/// Headless DSP/MR analysis and plugin parameter compatibility test CLI.
#[derive(Parser)]
#[command(version, about)]
struct Cli {}

fn main() -> anyhow::Result<()> {
    let _cli = Cli::parse();
    Ok(())
}
