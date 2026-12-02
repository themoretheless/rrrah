//! In-process descriptor ownership checks; process exit must not hide leaks.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use rrrah_dedup::exact::{Options, SnapshotError, compare_files, scan, scan_verified};
use std::{cell::Cell, fs};

fn descriptor_count() -> usize {
    let directory = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    fs::read_dir(directory)
        .expect("descriptor directory available")
        .fold(0, |count, entry| {
            entry.expect("descriptor entry");
            count + 1
        })
}

#[test]
fn exact_operations_release_descriptors_on_success_error_and_cancellation() {
    let temporary = tempfile::tempdir().unwrap();
    let a = temporary.path().join("a");
    let b = temporary.path().join("b");
    let negative = temporary.path().join("negative");
    let missing = temporary.path().join("missing");
    let bytes = vec![37_u8; 128 * 1024];
    fs::write(&a, &bytes).unwrap();
    fs::write(&b, &bytes).unwrap();
    let mut changed = bytes.clone();
    changed[65_537] ^= 1;
    fs::write(&negative, changed).unwrap();
    let baseline = descriptor_count();

    // Positive control: ensure this observation detects a genuinely held file.
    let held = fs::File::open(&a).unwrap();
    assert_eq!(descriptor_count(), baseline + 1);
    drop(held);
    assert_eq!(descriptor_count(), baseline);

    for _ in 0..32 {
        assert!(compare_files(&a, &b, u64::MAX, || false).unwrap());
        assert!(!compare_files(&a, &negative, u64::MAX, || false).unwrap());
        assert!(compare_files(&a, &missing, u64::MAX, || false).is_err());
        assert_eq!(descriptor_count(), baseline);
        for verified in [false, true] {
            let roots = [temporary.path().to_path_buf(), missing.clone()];
            let report = if verified {
                scan_verified(&roots, &Options::default(), || false)
            } else {
                scan(&roots, &Options::default(), || false)
            };
            assert!(!report.complete());
            assert_eq!(report.groups.len(), 1);
            assert_eq!(report.groups[0].paths.len(), 2);
            drop(report);
            assert_eq!(descriptor_count(), baseline);
        }
    }

    let calls = Cell::new(0);
    assert!(
        compare_files(&a, &b, u64::MAX, || {
            calls.set(calls.get() + 1);
            false
        })
        .unwrap()
    );
    for stop in 1..=calls.get() {
        let observed = Cell::new(0);
        let result = compare_files(&a, &b, u64::MAX, || {
            observed.set(observed.get() + 1);
            observed.get() == stop
        });
        assert!(matches!(result, Err(SnapshotError::Cancelled)));
        assert_eq!(descriptor_count(), baseline, "cancel checkpoint {stop}");
    }

    for verified in [false, true] {
        let roots = [temporary.path().to_path_buf()];
        let run = |cancel: &dyn Fn() -> bool| {
            if verified {
                scan_verified(&roots, &Options::default(), cancel)
            } else {
                scan(&roots, &Options::default(), cancel)
            }
        };
        let calls = Cell::new(0);
        let complete = run(&|| {
            calls.set(calls.get() + 1);
            false
        });
        assert!(complete.complete());
        drop(complete);
        for stop in 1..=calls.get() {
            let observed = Cell::new(0);
            let cancelled = run(&|| {
                observed.set(observed.get() + 1);
                observed.get() == stop
            });
            assert!(cancelled.cancelled && !cancelled.complete());
            drop(cancelled);
            assert_eq!(descriptor_count(), baseline, "scan={verified}, stop={stop}");
        }
    }
}
