use std::sync::LazyLock;

pub static CONTEXT_KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut key = [0; 32];
    getrandom::fill(&mut key).unwrap();
    key
});
