#![no_main]

use std::sync::{Arc, atomic::AtomicU64};

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() == 16 {
        let current = u64::from_le_bytes(data[..8].try_into().unwrap());
        let expected = u64::from_le_bytes(data[8..16].try_into().unwrap());
        let shared = Arc::new(AtomicU64::new(current));
        let token = rrrah_decode_common::GenerationToken::new(shared, expected);
        assert_eq!(token.is_cancelled(), current != expected);
    }
});
