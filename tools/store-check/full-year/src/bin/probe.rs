//! Standalone probe binary for Track 2 full-year synthetic replay verification.
//! Arguments: `old|new DUMP SCENARIO_FILE`. Prints one JSON object of observations.
use baskrel_store_full_year::replay::run_probe;
use serde_json::Value;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match run_probe(&args).await {
        Ok(seen) => println!("{}", Value::Object(seen)),
        Err(error) => {
            eprintln!("full-year-probe: {error}");
            std::process::exit(2);
        }
    }
}
