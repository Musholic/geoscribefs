use clap::Parser;
use geoscribefs::cli::{Cli, TOKEN_ENV_VAR, run_cli};
use tracing::level_filters::LevelFilter;
use tracing_subscriber::{EnvFilter, FmtSubscriber, fmt::format::FmtSpan};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Configure logging
    let filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::INFO.into())
        .from_env_lossy();
    let subscriber = FmtSubscriber::builder()
        .with_env_filter(filter)
        .with_span_events(FmtSpan::NEW)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("setting default subscriber failed");

    let env_token = std::env::var(TOKEN_ENV_VAR).ok();
    // Print with Display, not the Debug Termination would use: the actionable
    // error messages live in the errors' Display impls (asserted by
    // tests/start_from_config.rs).
    match run_cli(Cli::parse(), env_token).await {
        Ok(result) => println!("{result}"),
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    }

    Ok(())
}
