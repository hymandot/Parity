use parity_recovery::{
    BlockState, Config, Error, JobControl, MANIFEST_NAME, Phase, estimate, protect, recover, verify,
};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

const BLOCK: u32 = 1024;
const REGRESSION: Config = Config {
    block_size: BLOCK,
    data_blocks: 4,
    parity_blocks: 2,
};

struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn fill(&mut self, bytes: &mut [u8]) {
        for chunk in bytes.chunks_mut(8) {
            chunk.copy_from_slice(&self.next().to_le_bytes()[..chunk.len()]);
        }
    }
}

struct Fixture {
    root: TempDir,
    input: PathBuf,
    bundle: PathBuf,
    manifest: PathBuf,
    output: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("sample.bin");
        let bundle = root.path().join("sample.bin.parity");
        let manifest = bundle.join(MANIFEST_NAME);
        let output = root.path().join("recovered.bin");
        Self {
            root,
            input,
            bundle,
            manifest,
            output,
        }
    }

    fn prepare(&self, size: usize, config: Config) -> Vec<u8> {
        let mut original = vec![0; size];
        Sequence(0x8794_ac51_202f_11b7).fill(&mut original);
        fs::write(&self.input, &original).unwrap();
        let report = protect(&self.input, &self.bundle, config, &JobControl::quiet()).unwrap();
        assert!(report.is_healthy());
        assert_eq!(report.original_hash, blake3::hash(&original));
        assert_eq!(report.observed_bundle_bytes, report.layout.overhead_bytes);
        original
    }

    fn parity(&self, lane: u8) -> PathBuf {
        self.bundle.join(format!("parity-{:02}.rsp", lane + 1))
    }

    fn verify(&self) -> parity_recovery::Report {
        verify(&self.input, &self.manifest, None, &JobControl::quiet()).unwrap()
    }

    fn recover(&self) -> parity_recovery::Report {
        recover(
            &self.input,
            &self.manifest,
            &self.output,
            &JobControl::quiet(),
        )
        .unwrap()
    }

    fn erase_lane(&self, lane: u8, stripe: u64, config: Config) {
        let block = u64::from(config.block_size);
        if lane < config.data_blocks {
            let offset = (stripe * u64::from(config.data_blocks) + u64::from(lane)) * block;
            flip(&self.input, offset);
        } else {
            flip(&self.parity(lane - config.data_blocks), stripe * block);
        }
    }

    fn check_output(&self, original: &[u8]) {
        let restored = fs::read(&self.output).unwrap();
        assert_eq!(restored, original);
        assert_eq!(blake3::hash(&restored), blake3::hash(original));
        self.no_temp_outputs();
    }

    fn no_temp_outputs(&self) {
        for directory in [self.root.path(), &self.bundle] {
            if directory.is_dir() {
                assert!(fs::read_dir(directory).unwrap().all(|entry| {
                    !entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".parity-tmp-")
                }));
            }
        }
    }
}

fn flip(path: &Path, offset: u64) {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    let mut byte = [0];
    file.read_exact(&mut byte).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&[byte[0] ^ 0xe7]).unwrap();
}

#[test]
fn four_data_two_parity_every_pair_and_every_triple() {
    for first in 0..6 {
        for second in first + 1..6 {
            let fixture = Fixture::new();
            let original = fixture.prepare(4 * BLOCK as usize, REGRESSION);
            fixture.erase_lane(first, 0, REGRESSION);
            fixture.erase_lane(second, 0, REGRESSION);
            let damaged = fs::read(&fixture.input).unwrap();
            let verified = fixture.verify();
            assert_eq!(
                verified.damaged_data_blocks + verified.damaged_parity_blocks,
                2
            );
            assert_eq!(verified.unrecoverable_stripes, 0);
            let recovered = fixture.recover();
            assert_eq!(recovered.hash_matches, Some(true));
            assert_eq!(
                recovered.recovered_blocks + recovered.reconstructed_parity_blocks,
                2
            );
            fixture.check_output(&original);
            assert_eq!(fs::read(&fixture.input).unwrap(), damaged);
            for third in second + 1..6 {
                fixture.erase_lane(third, 0, REGRESSION);
                fs::remove_file(&fixture.output).unwrap_or_else(|error| {
                    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
                });
                let rejected = fixture.recover();
                assert_eq!(rejected.unrecoverable_stripes, 1);
                assert_eq!(rejected.first_unrecoverable, [0]);
                assert!(rejected.output.is_none());
                assert!(!fixture.output.exists());
                assert!(rejected.map.cells.contains(&BlockState::Unrecoverable));
                fixture.no_temp_outputs();
                fixture.erase_lane(third, 0, REGRESSION);
            }
        }
    }
}

#[test]
fn seeded_random_erasure_patterns_for_all_redundancies() {
    let mut random = Sequence(0x9d11_41e6_db07_3ad2);
    for parity_blocks in 1..=8 {
        let config = Config {
            data_blocks: 9,
            parity_blocks,
            ..REGRESSION
        };
        let fixture = Fixture::new();
        let stripes = 19;
        let original = fixture.prepare(stripes * 9 * BLOCK as usize - 33, config);
        let mut erasures = 0;
        for stripe in 0..stripes {
            let mut lanes: Vec<u8> = (0..9 + parity_blocks).collect();
            let count = 1 + random.next() % u64::from(parity_blocks);
            for pick in 0..count as usize {
                let candidate = pick + random.next() as usize % (lanes.len() - pick);
                lanes.swap(pick, candidate);
                fixture.erase_lane(lanes[pick], stripe as u64, config);
                erasures += 1;
            }
        }
        let verified = fixture.verify();
        assert_eq!(
            verified.damaged_data_blocks + verified.damaged_parity_blocks,
            erasures
        );
        assert_eq!(verified.unrecoverable_stripes, 0);
        assert_eq!(fixture.recover().hash_matches, Some(true));
        fixture.check_output(&original);
    }
}

#[test]
fn missing_corrupted_and_truncated_parity_are_located() {
    let fixture = Fixture::new();
    let config = Config {
        parity_blocks: 3,
        ..REGRESSION
    };
    let original = fixture.prepare(10 * BLOCK as usize - 5, config);
    fixture.erase_lane(1, 0, config);
    fixture.erase_lane(5, 0, config);
    fs::remove_file(fixture.parity(0)).unwrap();
    OpenOptions::new()
        .write(true)
        .open(fixture.parity(2))
        .unwrap()
        .set_len(2 * u64::from(BLOCK) + 10)
        .unwrap();
    let report = fixture.verify();
    assert_eq!(report.damaged_data_blocks, 1);
    assert_eq!(report.damaged_parity_blocks, 5);
    assert_eq!(report.parity_size_issues, [(0, None), (2, Some(2058))]);
    assert_eq!(report.unrecoverable_stripes, 0);
    assert_eq!(fixture.recover().recovered_blocks, 1);
    fixture.check_output(&original);
}

#[test]
fn empty_partial_and_aligned_files_preserve_exact_length() {
    for length in [0, 1, 1023, 1024, 1025, 4096, 4097, 6148, 8192] {
        let fixture = Fixture::new();
        let original = fixture.prepare(length, REGRESSION);
        assert!(fixture.verify().is_healthy());
        if length > 0 {
            flip(&fixture.input, length as u64 - 1);
        }
        assert_eq!(fixture.recover().hash_matches, Some(true));
        fixture.check_output(&original);
    }
}

#[test]
fn truncation_within_capacity_and_missing_short_inputs() {
    for (original_len, truncated_len) in [(4099, Some(4094)), (1900, None), (7580, Some(6300))] {
        let fixture = Fixture::new();
        let original = fixture.prepare(original_len, REGRESSION);
        if let Some(length) = truncated_len {
            OpenOptions::new()
                .write(true)
                .open(&fixture.input)
                .unwrap()
                .set_len(length)
                .unwrap();
        } else {
            fs::remove_file(&fixture.input).unwrap();
        }
        assert!(!fixture.verify().input_size_matches());
        assert_eq!(fixture.recover().hash_matches, Some(true));
        fixture.check_output(&original);
        assert_eq!(
            fixture.input.metadata().ok().map(|metadata| metadata.len()),
            truncated_len
        );
    }
}

#[test]
fn truncation_past_capacity_and_inserted_bytes_are_detected() {
    let fixture = Fixture::new();
    let original = fixture.prepare(9000, REGRESSION);
    OpenOptions::new()
        .write(true)
        .open(&fixture.input)
        .unwrap()
        .set_len(1030)
        .unwrap();
    assert!(fixture.recover().unrecoverable_stripes > 0);
    assert!(!fixture.output.exists());
    let mut inserted = original.clone();
    inserted.insert(5, 42);
    fs::write(&fixture.input, inserted).unwrap();
    assert!(fixture.verify().damaged_data_blocks > 2);
    assert!(fixture.recover().unrecoverable_stripes > 0);
    assert!(!fixture.output.exists());
    let mut extended = original.clone();
    extended.push(42);
    fs::write(&fixture.input, extended).unwrap();
    assert!(!fixture.verify().input_size_matches());
    assert_eq!(fixture.recover().hash_matches, Some(true));
    fixture.check_output(&original);
}

#[test]
fn malformed_manifests_are_rejected_without_publication() {
    let fixture = Fixture::new();
    fixture.prepare(7000, REGRESSION);
    let preserved = fs::read(&fixture.manifest).unwrap();
    let mut malformed = vec![vec![], preserved[..preserved.len() - 1].to_vec()];
    for offset in [0, 7, 8, 17, 20, 21, 22, 24, preserved.len() - 1] {
        let mut edited = preserved.clone();
        edited[offset] ^= 0x80;
        malformed.push(edited);
    }
    let mut too_long = preserved;
    too_long.push(1);
    malformed.push(too_long);
    let csv = fixture.root.path().join("issues.csv");
    for bytes in malformed {
        fs::write(&fixture.manifest, bytes).unwrap();
        assert!(matches!(
            verify(
                &fixture.input,
                &fixture.manifest,
                Some(&csv),
                &JobControl::quiet()
            ),
            Err(Error::Manifest(_))
        ));
        assert!(matches!(
            recover(
                &fixture.input,
                &fixture.manifest,
                &fixture.output,
                &JobControl::quiet()
            ),
            Err(Error::Manifest(_))
        ));
        assert!(!fixture.output.exists());
        assert!(!csv.exists());
        fixture.no_temp_outputs();
    }
}

#[test]
fn checksum_consistent_wrong_original_hash_prevents_recovery() {
    let fixture = Fixture::new();
    fixture.prepare(5000, REGRESSION);
    let mut bytes = fs::read(&fixture.manifest).unwrap();
    let root = bytes.len() - 64;
    let checksum = bytes.len() - 32;
    bytes[root] ^= 1;
    let forged = blake3::hash(&bytes[..checksum]);
    bytes[checksum..].copy_from_slice(forged.as_bytes());
    fs::write(&fixture.manifest, bytes).unwrap();
    assert_eq!(fixture.verify().hash_matches, Some(false));
    assert_eq!(fixture.recover().hash_matches, Some(false));
    assert!(!fixture.output.exists());
}

#[test]
fn cancellation_cleans_up_protect_recover_and_csv() {
    let fixture = Fixture::new();
    fs::write(&fixture.input, vec![41; 15000]).unwrap();
    let cancel = AtomicBool::new(false);
    let stop_after_first = |progress: parity_recovery::Progress| {
        if progress.stripes_done == 1 {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let control = JobControl::new(&cancel, &stop_after_first);
    assert!(matches!(
        protect(&fixture.input, &fixture.bundle, REGRESSION, &control),
        Err(Error::Cancelled)
    ));
    assert!(!fixture.bundle.exists());
    fixture.prepare(15000, REGRESSION);
    cancel.store(false, Ordering::Relaxed);
    assert!(matches!(
        recover(&fixture.input, &fixture.manifest, &fixture.output, &control),
        Err(Error::Cancelled)
    ));
    assert!(!fixture.output.exists());
    let csv = fixture.root.path().join("issues.csv");
    cancel.store(false, Ordering::Relaxed);
    assert!(matches!(
        verify(&fixture.input, &fixture.manifest, Some(&csv), &control),
        Err(Error::Cancelled)
    ));
    assert!(!csv.exists());
    cancel.store(false, Ordering::Relaxed);
    let stop_during_readback = |progress: parity_recovery::Progress| {
        if progress.phase == Phase::CheckingReplacement {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let control = JobControl::new(&cancel, &stop_during_readback);
    assert!(matches!(
        recover(&fixture.input, &fixture.manifest, &fixture.output, &control),
        Err(Error::Cancelled)
    ));
    assert!(!fixture.output.exists());
    fixture.no_temp_outputs();
}

#[test]
fn protecting_a_concurrently_modified_input_cleans_up() {
    let fixture = Fixture::new();
    fs::write(&fixture.input, vec![83; 8192]).unwrap();
    let cancel = AtomicBool::new(false);
    let edit = |progress: parity_recovery::Progress| {
        if progress.stripes_done == 1 {
            flip(&fixture.input, 0);
            let old_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
            OpenOptions::new()
                .write(true)
                .open(&fixture.input)
                .unwrap()
                .set_modified(old_time)
                .unwrap();
        }
    };
    let result = protect(
        &fixture.input,
        &fixture.bundle,
        REGRESSION,
        &JobControl::new(&cancel, &edit),
    );
    assert!(matches!(result, Err(Error::InputChanged)));
    assert!(!fixture.bundle.exists());
    fixture.no_temp_outputs();
}

#[test]
fn publication_refuses_existing_and_racing_destinations() {
    let fixture = Fixture::new();
    let original = fixture.prepare(8192, REGRESSION);
    let quiet = JobControl::quiet();
    assert!(protect(&fixture.input, &fixture.bundle, REGRESSION, &quiet).is_err());
    assert!(recover(&fixture.input, &fixture.manifest, &fixture.input, &quiet).is_err());
    assert!(recover(&fixture.input, &fixture.manifest, &fixture.manifest, &quiet).is_err());
    assert!(
        recover(
            &fixture.input,
            &fixture.manifest,
            &fixture.parity(0),
            &quiet
        )
        .is_err()
    );
    fs::remove_file(fixture.parity(0)).unwrap();
    assert!(
        recover(
            &fixture.input,
            &fixture.manifest,
            &fixture.parity(0),
            &quiet
        )
        .is_err()
    );
    fs::remove_file(&fixture.input).unwrap();
    assert!(recover(&fixture.input, &fixture.manifest, &fixture.input, &quiet).is_err());
    fs::write(&fixture.input, original).unwrap();
    let flag = AtomicBool::new(false);
    let collision = |progress: parity_recovery::Progress| {
        if progress.phase == Phase::CheckingReplacement && progress.bytes_done == 0 {
            fs::write(&fixture.output, b"keep this existing file").unwrap();
        }
    };
    let control = JobControl::new(&flag, &collision);
    assert!(matches!(
        recover(&fixture.input, &fixture.manifest, &fixture.output, &control),
        Err(Error::Io { .. })
    ));
    assert_eq!(
        fs::read(&fixture.output).unwrap(),
        b"keep this existing file"
    );
    fixture.no_temp_outputs();
}

#[test]
fn interrupted_protection_without_manifest_is_rejected() {
    let fixture = Fixture::new();
    fs::create_dir(&fixture.bundle).unwrap();
    fs::write(fixture.parity(0), [42; 17]).unwrap();
    assert!(
        verify(
            &fixture.input,
            &fixture.manifest,
            None,
            &JobControl::quiet()
        )
        .is_err()
    );
    assert!(
        recover(
            &fixture.input,
            &fixture.manifest,
            &fixture.output,
            &JobControl::quiet()
        )
        .is_err()
    );
    assert!(!fixture.output.exists());
    fixture.no_temp_outputs();
}

#[test]
fn config_arithmetic_and_output_errors_are_checked() {
    for config in [
        Config {
            block_size: 0,
            ..REGRESSION
        },
        Config {
            block_size: 2049,
            ..REGRESSION
        },
        Config {
            data_blocks: 17,
            ..REGRESSION
        },
        Config {
            parity_blocks: 0,
            ..REGRESSION
        },
        Config {
            parity_blocks: 9,
            ..REGRESSION
        },
    ] {
        assert!(matches!(estimate(100, config), Err(Error::Config(_))));
    }
    assert!(
        estimate(
            u64::MAX,
            Config {
                data_blocks: 1,
                parity_blocks: 8,
                ..REGRESSION
            }
        )
        .is_err()
    );
    let fixture = Fixture::new();
    fixture.prepare(1700, REGRESSION);
    let impossible = fixture.root.path().join("missing-folder/recovered.bin");
    assert!(matches!(
        recover(
            &fixture.input,
            &fixture.manifest,
            &impossible,
            &JobControl::quiet()
        ),
        Err(Error::Io { .. })
    ));
    assert!(!impossible.exists());
    assert!(fixture.verify().is_healthy());
}

#[test]
fn large_stream_and_full_csv_have_bounded_previews() {
    let fixture = Fixture::new();
    let config = Config {
        parity_blocks: 1,
        ..REGRESSION
    };
    let stripes = 17_000;
    let block = vec![93; config.block_size as usize * usize::from(config.data_blocks)];
    let mut original = File::create(&fixture.input).unwrap();
    let mut expected = blake3::Hasher::new();
    for _ in 0..stripes {
        original.write_all(&block).unwrap();
        expected.update(&block);
    }
    drop(original);
    let expected = expected.finalize();
    let result = protect(
        &fixture.input,
        &fixture.bundle,
        config,
        &JobControl::quiet(),
    )
    .unwrap();
    assert_eq!(result.original_hash, expected);
    assert_eq!(result.layout.stripes, stripes);
    fs::remove_file(fixture.parity(0)).unwrap();
    let csv = fixture.root.path().join("integrity.csv");
    let report = verify(
        &fixture.input,
        &fixture.manifest,
        Some(&csv),
        &JobControl::quiet(),
    )
    .unwrap();
    assert_eq!(report.damaged_parity_blocks, stripes);
    assert_eq!(report.issues.len(), 256);
    assert_eq!(report.map.cells.len(), 512);
    assert_eq!(*report.map.slot_range(0).start(), 0);
    assert_eq!(*report.map.slot_range(511).end(), stripes * 5 - 1);
    assert_eq!(
        fs::read_to_string(csv).unwrap().lines().count(),
        stripes as usize + 1
    );
    let recovered = fixture.recover();
    assert_eq!(recovered.hash_matches, Some(true));
    assert_eq!(recovered.original_hash, expected);
    let mut original = File::open(&fixture.input).unwrap();
    let mut output = File::open(&fixture.output).unwrap();
    let mut first = vec![0; 64 * 1024];
    let mut second = vec![0; first.len()];
    let mut digest = blake3::Hasher::new();
    let mut remaining = stripes * block.len() as u64;
    while remaining > 0 {
        let count = remaining.min(first.len() as u64) as usize;
        original.read_exact(&mut first[..count]).unwrap();
        output.read_exact(&mut second[..count]).unwrap();
        assert_eq!(&first[..count], &second[..count]);
        digest.update(&second[..count]);
        remaining -= count as u64;
    }
    assert_eq!(output.read(&mut second[..1]).unwrap(), 0);
    assert_eq!(digest.finalize(), expected);
}
