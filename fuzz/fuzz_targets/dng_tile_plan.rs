#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() <= (1 << 20) {
        let _ = rrrah_raw::probe_dng_bytes(data);
    }
});
