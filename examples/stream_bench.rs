use parity_recovery::{Config, JobControl, MANIFEST_NAME, protect, recover, verify};
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

const MIB: u64 = 1024 * 1024;
const SEED: u64 = 0x2f6a_d58e_99a4_2e17;

fn fill(buffer: &mut [u8], state: &mut u64) {
    for chunk in buffer.chunks_mut(8) {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
    }
}

fn fixture(path: &Path, size: u64, buffer: &mut [u8]) -> io::Result<blake3::Hash> {
    let mut file = File::create(path)?;
    let mut digest = blake3::Hasher::new();
    let mut state = SEED;
    for offset in (0..size).step_by(buffer.len()) {
        let length = (size - offset).min(buffer.len() as u64) as usize;
        let bytes = &mut buffer[..length];
        fill(bytes, &mut state);
        digest.update(bytes);
        file.write_all(bytes)?;
    }
    file.sync_all()?;
    Ok(digest.finalize())
}

fn damage(path: &Path, bundle: &Path, stripes: u64, config: Config) -> io::Result<()> {
    let mut input = OpenOptions::new().read(true).write(true).open(path)?;
    let mut parity = OpenOptions::new()
        .read(true)
        .write(true)
        .open(bundle.join("parity-01.rsp"))?;
    let block = u64::from(config.block_size);
    let stripe_bytes = block * u64::from(config.data_blocks);
    for stripe in 0..stripes {
        let alternating_offset = if stripe % 2 == 0 { 0 } else { block };
        flip(&mut input, stripe * stripe_bytes + alternating_offset)?;
        if stripe % 2 == 0 {
            flip(&mut input, stripe * stripe_bytes + block * 3)?;
        } else {
            flip(&mut parity, stripe * block)?;
        }
    }
    input.sync_all()?;
    parity.sync_all()
}

fn flip(file: &mut File, offset: u64) -> io::Result<()> {
    let mut byte = [0];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut byte)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(&[byte[0] ^ 0x5b])
}

fn check(path: &Path, mut size: u64, buffer: &mut [u8]) -> io::Result<blake3::Hash> {
    let mut file = File::open(path)?;
    let mut state = SEED;
    let mut actual = vec![0; buffer.len()];
    let mut digest = blake3::Hasher::new();
    while size > 0 {
        let length = size.min(buffer.len() as u64) as usize;
        fill(&mut buffer[..length], &mut state);
        file.read_exact(&mut actual[..length])?;
        assert_eq!(actual[..length], buffer[..length]);
        digest.update(&actual[..length]);
        size -= length as u64;
    }
    assert_eq!(file.read(&mut actual[..1])?, 0);
    Ok(digest.finalize())
}

fn print_rate(label: &str, size: u64, duration: Duration) {
    println!(
        "{label:17} {:9.3} s {:10.2} MiB/s",
        duration.as_secs_f64(),
        size as f64 / MIB as f64 / duration.as_secs_f64()
    );
}

fn main() -> Result<(), Box<dyn Error>> {
    let size_mib: u64 = std::env::args()
        .nth(1)
        .ok_or("usage: stream_bench SIZE_MIB (multiple of 4)")?
        .parse()?;
    if size_mib == 0 || !size_mib.is_multiple_of(4) {
        return Err("SIZE_MIB must be a positive multiple of four".into());
    }
    let size = size_mib.checked_mul(MIB).ok_or("input too large")?;
    let fixture_dir = tempfile::Builder::new().prefix("parity-bench-").tempdir()?;
    let input = fixture_dir.path().join("input.bin");
    let bundle = fixture_dir.path().join("bundle");
    let output = fixture_dir.path().join("recovered.bin");
    let manifest = bundle.join(MANIFEST_NAME);
    let mut buffer = vec![0; 256 * 1024];
    let expected = fixture(&input, size, &mut buffer)?;
    let config = Config::default();
    let quiet = JobControl::quiet();
    let protected = protect(&input, &bundle, config, &quiet)?;
    let healthy = verify(&input, &manifest, None, &quiet)?;
    assert!(healthy.is_healthy());
    damage(&input, &bundle, protected.layout.stripes, config)?;
    let damaged = verify(&input, &manifest, None, &quiet)?;
    assert_eq!(
        damaged.damaged_data_blocks + damaged.damaged_parity_blocks,
        protected.layout.stripes * 2
    );
    assert_eq!(damaged.unrecoverable_stripes, 0);
    let recovered = recover(&input, &manifest, &output, &quiet)?;
    assert_eq!(recovered.original_hash, expected);
    assert_eq!(recovered.hash_matches, Some(true));
    assert_eq!(recovered.recovered_blocks, damaged.damaged_data_blocks);
    assert_eq!(
        recovered.reconstructed_parity_blocks,
        damaged.damaged_parity_blocks
    );
    assert_eq!(check(&output, size, &mut buffer)?, expected);
    println!(
        "Input {size_mib} MiB, {} stripes, recovered byte-for-byte",
        protected.layout.stripes
    );
    print_rate("Protect", size, protected.elapsed);
    print_rate("Verify healthy", size, healthy.elapsed);
    print_rate("Verify damaged", size, damaged.elapsed);
    print_rate("Recover", size, recovered.elapsed);
    println!(
        "Measured overhead {} bytes ({:.4}%)",
        protected.observed_bundle_bytes,
        100.0 * protected.observed_bundle_bytes as f64 / size as f64
    );
    if let Ok(status) = fs::read_to_string("/proc/self/status")
        && let Some(line) = status.lines().find(|line| line.starts_with("VmHWM:"))
    {
        println!(
            "Peak engine benchmark RSS {}",
            line.trim_start_matches("VmHWM:").trim()
        );
    }
    println!("Original BLAKE3 {expected}");
    Ok(())
}
