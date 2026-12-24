#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() <= (1 << 20)
        && let Ok(meta) = serde_json::from_slice::<rrrah_core::RawMetadata>(data)
    {
        let _ = meta.validate();
    }
});
