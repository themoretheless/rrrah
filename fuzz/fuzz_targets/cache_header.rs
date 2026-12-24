#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() <= (1 << 20) + 64 {
        let _ = rrrah_cache::validate_cache_blob_bytes(data);
    }
});
