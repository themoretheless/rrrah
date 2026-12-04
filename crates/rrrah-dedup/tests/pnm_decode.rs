#![cfg(feature = "decode")]

use rrrah_core::MemoryBudget;
use rrrah_decode::DecodeRequest;
use rrrah_dedup::decode::decode_selected_frame;

#[test]
fn pnm_selected_frames_agree_after_exact_rescaling_and_detect_low_bits() {
    let dir = tempfile::tempdir().unwrap();
    let budget = MemoryBudget::new(1024 * 1024);
    let files = [
        ("scaled.pgm", &b"P2\n1 1\n1000\n857\n"[..]),
        ("full.pgm", &b"P5\n1 1\n65535\n\xdb\x63"[..]),
        ("changed.pgm", &b"P5\n1 1\n65535\n\xdb\x64"[..]),
    ];
    let mut frames = Vec::new();
    for (name, bytes) in files {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        frames.push(decode_selected_frame(&DecodeRequest::new(path), 1, &budget, || false).unwrap());
    }
    assert!(frames[0].same_selected_frame(&frames[1], || false).unwrap());
    assert_eq!(
        frames[0].selected_frame_digest(|| false).unwrap(),
        frames[1].selected_frame_digest(|| false).unwrap()
    );
    assert!(!frames[0].same_selected_frame(&frames[2], || false).unwrap());
    assert_ne!(
        frames[0].selected_frame_digest(|| false).unwrap(),
        frames[2].selected_frame_digest(|| false).unwrap()
    );
    drop(frames);
    assert_eq!(budget.used(), 0);
}

#[test]
fn pam_selected_frames_preserve_untyped_channels_under_explicit_color_assumption() {
    let dir = tempfile::tempdir().unwrap();
    let budget = MemoryBudget::new(1024 * 1024);
    for (depth, tuple) in [
        (1, "GRAYSCALE"),
        (2, "GRAYSCALE_ALPHA"),
        (3, "RGB"),
        (4, "RGB_ALPHA"),
    ] {
        let mut frames = Vec::new();
        for typed in [false, true] {
            let path = dir.path().join(format!("{depth}-{typed}.pam"));
            let line = if typed {
                format!("TUPLTYPE {tuple}\n")
            } else {
                String::new()
            };
            let mut bytes =
                format!("P7\nWIDTH 1\nHEIGHT 1\nDEPTH {depth}\nMAXVAL 65535\n{line}ENDHDR\n").into_bytes();
            for value in &[0x1234_u16, 0x5678, 0x9abc, 0xdef0][..depth] {
                bytes.extend_from_slice(&value.to_be_bytes());
            }
            std::fs::write(&path, bytes).unwrap();
            let mut request = DecodeRequest::new(path);
            request.assume_untagged_srgb = true;
            frames.push(decode_selected_frame(&request, 1, &budget, || false).unwrap());
        }
        assert!(
            frames[0].same_selected_frame(&frames[1], || false).unwrap(),
            "depth={depth}"
        );
        assert_eq!(
            frames[0].selected_frame_digest(|| false).unwrap(),
            frames[1].selected_frame_digest(|| false).unwrap()
        );
        drop(frames);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn pnm_invalid_samples_release_budget_and_allow_healthy_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retry.pgm");
    let request = DecodeRequest::new(&path);
    let budget = MemoryBudget::new(1024 * 1024);
    for invalid in [&b"P2\n1 1\n3\n4\n"[..], &b"P5\n1 1\n65535\n\x00"[..]] {
        std::fs::write(&path, invalid).unwrap();
        assert!(decode_selected_frame(&request, 1, &budget, || false).is_err());
        assert_eq!(budget.used(), 0);
        std::fs::write(&path, b"P2\n1 1\n3\n2\n").unwrap();
        let frame = decode_selected_frame(&request, 1, &budget, || false).unwrap();
        drop(frame);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn pnm_folder_search_finds_rescaled_pair_and_reports_corrupt_file() {
    use rrrah_dedup::{
        decode::FingerprintPolicy,
        scan::{PixelSearchPolicy, scan_equal_pixel_roots},
    };
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    // Distinct source paths must stay distinct even when basenames coincide.
    let scaled = dir.path().join("same.pgm");
    let full = nested.join("same.pgm");
    let changed = dir.path().join("changed.pgm");
    let broken = nested.join("broken.pgm");
    for (path, bytes) in [
        (&scaled, &b"P2\n1 1\n1000\n857\n"[..]),
        (&full, &b"P5\n1 1\n65535\n\xdb\x63"[..]),
        (&changed, &b"P5\n1 1\n65535\n\xdb\x64"[..]),
        (&broken, &b"P5\n1 1\n65535\n\xdb"[..]),
    ] {
        std::fs::write(path, bytes).unwrap();
    }
    let budget = MemoryBudget::new(1024 * 1024);
    let report = scan_equal_pixel_roots(
        &[dir.path().to_path_buf()],
        &rrrah_dedup::exact::Options::default(),
        PixelSearchPolicy {
            decode: FingerprintPolicy {
                recipe: [0; 32],
                max_frames: 1,
                max_pixels: 1,
                max_file_bytes: 1024,
                max_cache_entries: 0,
            },
            max_files: 4,
            max_pairs: 6,
        },
        &budget,
        || false,
    )
    .unwrap();
    assert_eq!(report.files.len(), 4);
    assert!(report.aliases.is_empty());
    assert!(report.traversal_issues.is_empty());
    assert!(report.search.source_issues.is_empty());
    let id = |path: &std::path::Path| report.files.iter().find(|(_, p)| p == path).unwrap().0;
    let pair = |a, b| if a < b { (a, b) } else { (b, a) };
    assert_eq!(report.search.pixels.equal, [pair(id(&scaled), id(&full))]);
    let different: std::collections::BTreeSet<_> = report.search.pixels.different.iter().copied().collect();
    assert_eq!(
        different,
        [pair(id(&scaled), id(&changed)), pair(id(&full), id(&changed))].into()
    );
    assert_eq!(report.search.pixels.issues.len(), 3);
    assert!(
        report
            .search
            .pixels
            .issues
            .iter()
            .all(|issue| issue.left == id(&broken) || issue.right == id(&broken))
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn pnm_pair_ids_remain_correct_for_every_input_permutation() {
    use rrrah_dedup::{
        decode::FingerprintPolicy,
        scan::{PixelSearchPolicy, scan_equal_pixels},
    };
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (90, "a.pgm", &b"P2\n1 1\n1000\n857\n"[..]),
        (7, "b.pgm", &b"P5\n1 1\n65535\n\xdb\x63"[..]),
        (42, "c.pgm", &b"P5\n1 1\n65535\n\xdb\x64"[..]),
        (3, "broken.pgm", &b"P5\n1 1\n65535\n\xdb"[..]),
    ];
    for (_, name, bytes) in files {
        std::fs::write(dir.path().join(name), bytes).unwrap();
    }
    let budget = MemoryBudget::new(1024 * 1024);
    let mut permutations = 0;
    for a in 0..4 {
        for b in 0..4 {
            for c in 0..4 {
                for d in 0..4 {
                    if [a, b, c, d]
                        .into_iter()
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                        != 4
                    {
                        continue;
                    }
                    let report = scan_equal_pixels(
                        [a, b, c, d].map(|i| (files[i].0, DecodeRequest::new(dir.path().join(files[i].1)))),
                        PixelSearchPolicy {
                            decode: FingerprintPolicy {
                                recipe: [0; 32],
                                max_frames: 1,
                                max_pixels: 1,
                                max_file_bytes: 1024,
                                max_cache_entries: 0,
                            },
                            max_files: 4,
                            max_pairs: 6,
                        },
                        &budget,
                        || false,
                    )
                    .unwrap();
                    assert!(report.source_issues.is_empty());
                    assert_eq!(report.pixels.equal, [(7, 90)]);
                    assert_eq!(
                        report
                            .pixels
                            .different
                            .iter()
                            .copied()
                            .collect::<std::collections::BTreeSet<_>>(),
                        [(7, 42), (42, 90)].into()
                    );
                    assert_eq!(report.pixels.issues.len(), 3);
                    assert_eq!(
                        report
                            .pixels
                            .issues
                            .iter()
                            .map(|issue| (issue.left, issue.right))
                            .collect::<std::collections::BTreeSet<_>>(),
                        [(3, 7), (3, 42), (3, 90)].into()
                    );
                    assert_eq!(budget.used(), 0);
                    permutations += 1;
                }
            }
        }
    }
    assert_eq!(permutations, 24);
}
