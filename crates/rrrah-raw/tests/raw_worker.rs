//! Integration tests for the isolated `rrrah-raw-worker` child process.

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rrrah_core::MemoryBudget;
use rrrah_raw::{
    DecodeError, DecodeRequest, GenerationToken, NativeRawDecoder, RawDecoder, RawWorkerPolicy,
    SandboxedRawDecoder,
};

const WORKER_BIN: &str = env!("CARGO_BIN_EXE_rrrah-raw-worker");

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn temp_path(name: &str) -> TempFile {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    TempFile(std::env::temp_dir().join(format!("rrrah-raw-worker-{}-{stamp}-{name}", std::process::id())))
}

fn synthetic_dng(width: u32, height: u32) -> Vec<u8> {
    let strip_bytes = (width * height * 2) as usize;
    let entry_count = 17_u16;
    let ifd_start = 8_usize;
    let data_start = ifd_start + 2 + usize::from(entry_count) * 12 + 4;
    let mut out = vec![0_u8; data_start];
    out[0..4].copy_from_slice(b"II\x2A\x00");
    out[4..8].copy_from_slice(&u32::try_from(ifd_start).unwrap().to_le_bytes());
    out[ifd_start..ifd_start + 2].copy_from_slice(&entry_count.to_le_bytes());

    let strip_off = u32::try_from(out.len()).unwrap();
    for i in 0..(width * height) {
        let sample = ((i * 257 + 19) & 0xffff) as u16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    assert_eq!(out.len() - strip_off as usize, strip_bytes);
    let model_off = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(b"WORKER_TEST\0");
    let matrix_off = u32::try_from(out.len()).unwrap();
    for value in [6000_i32, -1000, -1000, -5000, 15000, 1000, -1000, 2000, 6000] {
        out.extend_from_slice(&value.to_le_bytes());
        out.extend_from_slice(&10000_i32.to_le_bytes());
    }
    let neutral_off = u32::try_from(out.len()).unwrap();
    for &(num, den) in &[(1_u32, 2_u32), (1, 1), (2, 3)] {
        out.extend_from_slice(&num.to_le_bytes());
        out.extend_from_slice(&den.to_le_bytes());
    }

    let mut entries: Vec<(u16, u16, u32, [u8; 4])> = vec![
        (254, 4, 1, 0_u32.to_le_bytes()),
        (256, 4, 1, width.to_le_bytes()),
        (257, 4, 1, height.to_le_bytes()),
        (258, 3, 1, 16_u32.to_le_bytes()),
        (259, 3, 1, 1_u32.to_le_bytes()),
        (262, 3, 1, 32_803_u32.to_le_bytes()),
        (273, 4, 1, strip_off.to_le_bytes()),
        (274, 3, 1, 1_u32.to_le_bytes()),
        (277, 3, 1, 1_u32.to_le_bytes()),
        (278, 4, 1, height.to_le_bytes()),
        (279, 4, 1, u32::try_from(strip_bytes).unwrap().to_le_bytes()),
        (33_421, 3, 2, [2, 0, 2, 0]),
        (33_422, 1, 4, [0, 1, 1, 2]),
        (50_706, 1, 4, [1, 4, 0, 0]),
        (50_708, 2, 12, model_off.to_le_bytes()),
        (50_721, 10, 9, matrix_off.to_le_bytes()),
        (50_728, 5, 3, neutral_off.to_le_bytes()),
    ];
    entries.sort_unstable_by_key(|e| e.0);
    for (i, &(tag, ty, count, raw)) in entries.iter().enumerate() {
        let cursor = ifd_start + 2 + i * 12;
        out[cursor..cursor + 2].copy_from_slice(&tag.to_le_bytes());
        out[cursor + 2..cursor + 4].copy_from_slice(&ty.to_le_bytes());
        out[cursor + 4..cursor + 8].copy_from_slice(&count.to_le_bytes());
        out[cursor + 8..cursor + 12].copy_from_slice(&raw);
    }
    out
}

#[test]
fn sandboxed_probe_and_decode_match_in_process_decoder_bit_for_bit() {
    let file = temp_path("valid.dng");
    let dng = synthetic_dng(16, 12);
    std::fs::write(&file.0, &dng).unwrap();

    let sandbox = SandboxedRawDecoder::with_default_policy(WORKER_BIN);
    let reference_probe = NativeRawDecoder.probe(&DecodeRequest::new(&file.0)).unwrap();
    let reference_decode = NativeRawDecoder.decode(&DecodeRequest::new(&file.0)).unwrap();

    let zero_budget = MemoryBudget::new(0);
    let mut probe_req = DecodeRequest::new(&file.0);
    probe_req.memory_budget = Some(zero_budget.clone());
    let probed = sandbox.probe(&probe_req).unwrap();
    assert_eq!(zero_budget.peak(), 0);
    assert_eq!(probed.sample_count, reference_probe.sample_count);
    assert_eq!(probed.metadata, reference_probe.metadata);

    let decode_budget = MemoryBudget::new(1024 * 1024);
    let mut decode_req = DecodeRequest::new(&file.0);
    decode_req.memory_budget = Some(decode_budget.clone());
    let decoded = sandbox.decode(&decode_req).unwrap();
    assert_eq!(decoded.mosaic.metadata, reference_decode.mosaic.metadata);
    assert_eq!(&*decoded.mosaic.pixels, &*reference_decode.mosaic.pixels);
    assert_eq!(decode_budget.used(), 16 * 12 * 2);
    drop(decoded);
    assert_eq!(decode_budget.used(), 0);
}

#[test]
fn sandboxed_worker_isolates_malformed_input_and_recovers_on_next_request() {
    let bad = temp_path("corrupt.dng");
    let good = temp_path("good.dng");
    std::fs::write(&bad.0, b"II*\0corrupted-dng-payload").unwrap();
    std::fs::write(&good.0, synthetic_dng(8, 8)).unwrap();

    let sandbox = SandboxedRawDecoder::with_default_policy(WORKER_BIN);
    let err = sandbox.decode(&DecodeRequest::new(&bad.0)).unwrap_err();
    assert!(matches!(
        err,
        DecodeError::NativeCamera {
            format: "RAW worker",
            ..
        }
    ));

    let recovered = sandbox.decode(&DecodeRequest::new(&good.0)).unwrap();
    let reference = NativeRawDecoder.decode(&DecodeRequest::new(&good.0)).unwrap();
    assert_eq!(&*recovered.mosaic.pixels, &*reference.mosaic.pixels);
}

#[test]
fn sandboxed_worker_enforces_cancellation_and_nonzero_index_before_spawn() {
    let sandbox = SandboxedRawDecoder::with_default_policy("/nonexistent/rrrah-raw-worker");
    let budget = MemoryBudget::new(0);
    let mut req = DecodeRequest::new("/nonexistent/input.dng");
    req.memory_budget = Some(budget.clone());
    req.image_index = 1;
    assert!(matches!(
        sandbox.decode(&req),
        Err(DecodeError::UnsupportedImageIndex { index: 1 })
    ));

    req.image_index = 0;
    req.cancellation = Some(GenerationToken::new(Arc::new(AtomicU64::new(5)), 4));
    assert!(matches!(sandbox.decode(&req), Err(DecodeError::Cancelled)));
    assert_eq!(budget.peak(), 0);
}

#[cfg(unix)]
#[test]
fn sandboxed_worker_kills_timed_out_and_failing_child_cleanly() {
    use std::os::unix::fs::PermissionsExt;

    let slow_script = temp_path("slow.sh");
    std::fs::write(&slow_script.0, "#!/bin/sh\nsleep 5\n").unwrap();
    std::fs::set_permissions(&slow_script.0, std::fs::Permissions::from_mode(0o755)).unwrap();

    let slow = SandboxedRawDecoder::new(
        &slow_script.0,
        RawWorkerPolicy {
            deadline: Duration::from_millis(80),
            poll_interval: Duration::from_millis(5),
            ..RawWorkerPolicy::default()
        },
    );
    let input = temp_path("input.dng");
    std::fs::write(&input.0, synthetic_dng(4, 4)).unwrap();

    let started = Instant::now();
    let err = slow.decode(&DecodeRequest::new(&input.0)).unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timed-out worker must be killed promptly, took {:?}",
        started.elapsed()
    );
    assert!(err.to_string().contains("timed out"), "unexpected error: {err}");

    let fail_script = temp_path("fail.sh");
    std::fs::write(&fail_script.0, "#!/bin/sh\nexit 7\n").unwrap();
    std::fs::set_permissions(&fail_script.0, std::fs::Permissions::from_mode(0o755)).unwrap();
    let fail = SandboxedRawDecoder::with_default_policy(&fail_script.0);
    let err = fail.decode(&DecodeRequest::new(&input.0)).unwrap_err();
    assert!(matches!(
        err,
        DecodeError::NativeCamera {
            format: "RAW worker",
            ..
        }
    ));
}

#[test]
fn sandboxed_worker_enforces_max_output_bytes_cap() {
    let file = temp_path("capped.dng");
    std::fs::write(&file.0, synthetic_dng(16, 12)).unwrap();

    let sandbox = SandboxedRawDecoder::new(
        WORKER_BIN,
        RawWorkerPolicy {
            max_output_bytes: 32,
            ..RawWorkerPolicy::default()
        },
    );
    let budget = MemoryBudget::new(1024 * 1024);
    let mut req = DecodeRequest::new(&file.0);
    req.memory_budget = Some(budget.clone());
    let err = sandbox.decode(&req).unwrap_err();
    assert!(
        err.to_string().contains("exceeds limit"),
        "unexpected error: {err}"
    );
    assert_eq!(budget.used(), 0);
}
