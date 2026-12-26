//! Stock corrections arrived after 0.43.0. Migrations are append-only, so the
//! counts table marks every revision whose probe must call `correct`. If that
//! API is then missing or renamed, the build fails instead of skipping it.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(baskrel_counts)");
    let migrations = std::path::Path::new("../../crates/baskrel-inventory-postgres/migrations");
    println!("cargo::rerun-if-changed={}", migrations.display());
    for file in std::fs::read_dir(migrations).expect("inventory migrations") {
        let sql = std::fs::read_to_string(file.unwrap().path()).unwrap();
        if sql.contains("CREATE TABLE baskrel_inventory.counts") {
            println!("cargo::rustc-cfg=baskrel_counts");
        }
    }
}
