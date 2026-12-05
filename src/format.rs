use crate::Error;
use std::io::{Read, Write};
use std::path::Path;

pub const MANIFEST_NAME: &str = "manifest.parity";
const MAGIC: &[u8; 8] = b"PARITY\0\x01";
const HEADER_LEN: usize = 24;
const TRAILER_LEN: u64 = 64;
pub(crate) type Digest = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub block_size: u32,
    pub data_blocks: u8,
    pub parity_blocks: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            block_size: 256 * 1024,
            data_blocks: 16,
            parity_blocks: 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate {
    pub original_bytes: u64,
    pub data_blocks: u64,
    pub stripes: u64,
    pub bytes_per_parity_file: u64,
    pub parity_bytes: u64,
    pub manifest_bytes: u64,
    pub overhead_bytes: u64,
}

pub fn estimate(size: u64, config: Config) -> Result<Estimate, Error> {
    if !(1024..=1024 * 1024).contains(&config.block_size) || !config.block_size.is_power_of_two() {
        return Err(Error::Config(
            "Block size must be a power of two from 1 KiB through 1 MiB.",
        ));
    }
    if !(1..=16).contains(&config.data_blocks) || !(1..=8).contains(&config.parity_blocks) {
        return Err(Error::Config(
            "Use 1–16 data blocks and 1–8 parity blocks per stripe.",
        ));
    }
    let block_size = u64::from(config.block_size);
    let data_blocks = size.div_ceil(block_size);
    let stripes = data_blocks.div_ceil(u64::from(config.data_blocks));
    let overflow = Error::Config("The file and its recovery data exceed supported size limits.");
    let bytes_per_parity_file = stripes.checked_mul(block_size).ok_or(overflow)?;
    let parity_bytes = bytes_per_parity_file
        .checked_mul(u64::from(config.parity_blocks))
        .ok_or(Error::Config("Parity size exceeds supported limits."))?;
    let manifest_bytes = stripes
        .checked_mul((u64::from(config.data_blocks) + u64::from(config.parity_blocks)) * 32)
        .and_then(|records| records.checked_add(HEADER_LEN as u64 + TRAILER_LEN))
        .ok_or(Error::Config("Manifest size exceeds supported limits."))?;
    let overhead_bytes = parity_bytes
        .checked_add(manifest_bytes)
        .ok_or(Error::Config("Recovery overhead exceeds supported limits."))?;
    Ok(Estimate {
        original_bytes: size,
        data_blocks,
        stripes,
        bytes_per_parity_file,
        parity_bytes,
        manifest_bytes,
        overhead_bytes,
    })
}

pub(crate) fn parity_name(lane: usize) -> String {
    format!("parity-{:02}.rsp", lane + 1)
}

pub(crate) struct Manifest<T> {
    stream: T,
    digest: blake3::Hasher,
}

impl<T> Manifest<T> {
    pub(crate) fn new(stream: T) -> Self {
        Self {
            stream,
            digest: blake3::Hasher::new(),
        }
    }
}

impl<T: Write> Manifest<T> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(bytes)?;
        self.digest.update(bytes);
        Ok(())
    }

    pub(crate) fn write_header(&mut self, size: u64, config: Config) -> std::io::Result<()> {
        let mut header = [0; HEADER_LEN];
        header[..8].copy_from_slice(MAGIC);
        header[8..16].copy_from_slice(&size.to_le_bytes());
        header[16..20].copy_from_slice(&config.block_size.to_le_bytes());
        header[20] = config.data_blocks;
        header[21] = config.parity_blocks;
        self.write(&header)
    }

    pub(crate) fn write_hash(&mut self, hash: &blake3::Hash) -> std::io::Result<()> {
        self.write(hash.as_bytes())
    }

    pub(crate) fn finish_write(mut self, root_hash: &blake3::Hash) -> std::io::Result<()> {
        self.write_hash(root_hash)?;
        self.stream.write_all(self.digest.finalize().as_bytes())?;
        self.stream.flush()
    }
}

impl<T: Read> Manifest<T> {
    fn read<const N: usize>(&mut self, path: &Path) -> Result<[u8; N], Error> {
        let mut bytes = [0; N];
        self.stream.read_exact(&mut bytes).map_err(|source| {
            if source.kind() == std::io::ErrorKind::UnexpectedEof {
                Error::Manifest("The file is truncated.")
            } else {
                Error::io("Reading manifest", path, source)
            }
        })?;
        Ok(bytes)
    }

    pub(crate) fn read_header(
        &mut self,
        length: u64,
        path: &Path,
    ) -> Result<(Config, Estimate), Error> {
        let header = self.read::<HEADER_LEN>(path)?;
        if &header[..8] != MAGIC || header[22..] != [0, 0] {
            return Err(Error::Manifest(
                "The signature, version, or reserved bytes are unsupported.",
            ));
        }
        let size = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let config = Config {
            block_size: u32::from_le_bytes(header[16..20].try_into().unwrap()),
            data_blocks: header[20],
            parity_blocks: header[21],
        };
        let layout = estimate(size, config)
            .map_err(|_| Error::Manifest("The block geometry or size is invalid."))?;
        if layout.manifest_bytes != length {
            return Err(Error::Manifest(
                "Its length does not match its declared geometry.",
            ));
        }
        self.digest.update(&header);
        Ok((config, layout))
    }

    pub(crate) fn read_hash(&mut self, path: &Path) -> Result<Digest, Error> {
        let hash = self.read(path)?;
        self.digest.update(&hash);
        Ok(hash)
    }

    pub(crate) fn finish_read(mut self, path: &Path) -> Result<Digest, Error> {
        let root = self.read_hash(path)?;
        let checksum = self.read::<32>(path)?;
        if self.digest.finalize().as_bytes() != &checksum {
            return Err(Error::Manifest("Its BLAKE3 checksum does not match."));
        }
        let mut extra = [0];
        if self
            .stream
            .read(&mut extra)
            .map_err(|source| Error::io("Reading manifest", path, source))?
            != 0
        {
            return Err(Error::Manifest("Unexpected bytes follow the checksum."));
        }
        Ok(root)
    }
}
