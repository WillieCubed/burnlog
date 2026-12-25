use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "burnlog",
    version = burnlog_core::VERSION,
    about = "Token spend, active hours, context bloat, and ROI profiler for AI coding agents"
)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}
