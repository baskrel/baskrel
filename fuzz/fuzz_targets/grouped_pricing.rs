#![no_main]
#[path = "../../crates/baskrel-cart/tests/pricing/mod.rs"]
mod pricing;
libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    if let Ok(data) = input.try_into() {
        pricing::check(data);
    }
});
