//! Standalone probe binary for Track 2 full-year synthetic replay verification.
//! Arguments:
//! - `old|new DUMP SCENARIO_FILE`: prints one JSON object of observations.
//! - `verify-report OLD_JSON NEW_JSON [--write-sanitized OLD_OUT NEW_OUT]`:
//!   semantically checks both observation maps and optionally writes sanitized copies.
use baskrel_store_full_year::replay::{ProbeExit, run_probe_cli};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match run_probe_cli(&args).await {
        ProbeExit::Ok(json) => println!("{json}"),
        ProbeExit::SemanticFailure(json, violations) => {
            for violation in violations {
                eprintln!("SEMANTIC FAILURE {violation}");
            }
            println!("{json}");
            std::process::exit(1);
        }
        ProbeExit::Error(error) => {
            eprintln!("full-year-probe: {error}");
            std::process::exit(2);
        }
    }
}
