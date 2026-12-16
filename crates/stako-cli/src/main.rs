use clap::Parser;

/// Run many isolated copies of a dev stack on one machine.
#[derive(Parser)]
#[command(name = "stako", version, about)]
struct Cli {}

fn main() {
    Cli::parse();
}
