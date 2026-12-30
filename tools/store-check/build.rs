//! Each probe builds against both revisions. Shared migrations mark the
//! APIs introduced alongside them, even within the same version.
use std::path::Path;

fn main() {
    let crates = if env!("CARGO_PKG_NAME") == "baskrel-store-full-year" {
        Path::new("../../../crates")
    } else {
        Path::new("../../crates")
    };
    let orders = crates.join("baskrel-orders-postgres/migrations");
    println!("cargo::rerun-if-changed={}", orders.display());
    println!("cargo::rustc-check-cfg=cfg(baskrel_rate_code)");
    if orders.join("0012_rate_code.sql").is_file() {
        println!("cargo::rustc-cfg=baskrel_rate_code");
    }

    println!("cargo::rustc-check-cfg=cfg(baskrel_counts)");
    let migrations = crates.join("baskrel-inventory-postgres/migrations");
    println!("cargo::rerun-if-changed={}", migrations.display());
    for file in std::fs::read_dir(migrations).expect("inventory migrations") {
        let sql = std::fs::read_to_string(file.unwrap().path()).unwrap();
        if sql.contains("CREATE TABLE baskrel_inventory.counts") {
            println!("cargo::rustc-cfg=baskrel_counts");
        }
    }
}
