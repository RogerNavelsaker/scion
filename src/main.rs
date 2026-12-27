use clap::Parser;

#[derive(Parser)]
#[command(name = "scion", about = "Git-native live-state handoff and session continuation CLI with libsql index over JSONL")]
struct Cli {}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _cli = Cli::parse();
    Ok(())
}
