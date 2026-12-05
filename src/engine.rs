use crate::format::{Digest, Manifest, parity_name};
use crate::{
    BlockIssue, BlockState, Config, Error, Estimate, IntegrityMap, JobControl, MANIFEST_NAME,
    Phase, Report, estimate,
};
use reed_solomon_erasure::galois_8::ReedSolomon;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tempfile::NamedTempFile;

const ISSUE_PREVIEW: usize = 256;

struct Input {
    file: File,
    path: PathBuf,
    length: u64,
    modified: Option<SystemTime>,
}

impl Input {
    fn open(path: &Path) -> Result<Option<Self>, Error> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(Error::io("Inspecting", path, source)),
        };
        if !metadata.is_file() {
            return Err(Error::Path(format!(
                "“{}” must be a regular file.",
                path.display()
            )));
        }
        let file = File::open(path).map_err(|source| Error::io("Opening", path, source))?;
        let metadata = file
            .metadata()
            .map_err(|source| Error::io("Inspecting", path, source))?;
        if !metadata.is_file() {
            return Err(Error::Path(format!(
                "“{}” must be a regular file.",
                path.display()
            )));
        }
        Ok(Some(Self {
            file,
            path: path.to_path_buf(),
            length: metadata.len(),
            modified: metadata.modified().ok(),
        }))
    }

    fn required(path: &Path) -> Result<Self, Error> {
        Self::open(path)?
            .ok_or_else(|| Error::Path(format!("File not found at “{}”.", path.display())))
    }

    fn read_block(&mut self, offset: u64, bytes: &mut [u8]) -> Result<bool, Error> {
        if self.length.saturating_sub(offset) < bytes.len() as u64 {
            return Ok(false);
        }
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|source| Error::io("Seeking", &self.path, source))?;
        match self.file.read_exact(bytes) {
            Ok(()) => Ok(true),
            Err(source) if source.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(source) => Err(Error::io("Reading block from", &self.path, source)),
        }
    }
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn resolved_leaf(path: &Path) -> Result<PathBuf, Error> {
    let leaf = path.file_name().ok_or_else(|| {
        Error::Path(format!(
            "Choose a file or directory name for “{}”.",
            path.display()
        ))
    })?;
    #[cfg(windows)]
    {
        let name = leaf.to_string_lossy();
        if name.contains(':') || name.ends_with([' ', '.']) {
            return Err(Error::Path(format!(
                "Choose a Windows filename without a colon or trailing dot or space. “{}” cannot be used.",
                path.display()
            )));
        }
    }
    let directory = parent(path);
    let canonical = fs::canonicalize(directory)
        .map_err(|source| Error::io("Resolving destination folder", directory, source))?;
    Ok(canonical.join(leaf))
}

fn same_path(first: &Path, second: &Path) -> bool {
    #[cfg(windows)]
    {
        first.to_string_lossy().to_lowercase() == second.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        first == second
    }
}

struct PendingFile {
    file: NamedTempFile,
    destination: PathBuf,
}

impl PendingFile {
    fn create(path: &Path) -> Result<Self, Error> {
        let destination = resolved_leaf(path)?;
        match fs::symlink_metadata(&destination) {
            Ok(_) => {
                return Err(Error::Path(format!(
                    "“{}” already exists. Choose a new destination.",
                    destination.display()
                )));
            }
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(Error::io("Inspecting destination", &destination, source)),
        }
        let file = tempfile::Builder::new()
            .prefix(".parity-tmp-")
            .tempfile_in(parent(&destination))
            .map_err(|source| Error::io("Creating temporary output for", &destination, source))?;
        Ok(Self { file, destination })
    }

    fn check_contents(
        &mut self,
        layout: Estimate,
        started: Instant,
        control: &JobControl<'_>,
    ) -> Result<blake3::Hash, Error> {
        let file = self.file.as_file_mut();
        file.sync_all()
            .map_err(|source| Error::io("Synchronizing replacement", &self.destination, source))?;
        file.rewind()
            .map_err(|source| Error::io("Rewinding replacement", &self.destination, source))?;
        let mut buffer = vec![0; 256 * 1024];
        let mut digest = blake3::Hasher::new();
        let mut bytes_done = 0;
        control.update(
            Phase::CheckingReplacement,
            layout,
            bytes_done,
            layout.stripes,
            started,
        )?;
        while bytes_done < layout.original_bytes {
            let count = (layout.original_bytes - bytes_done).min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count]).map_err(|source| {
                Error::io("Reading back replacement", &self.destination, source)
            })?;
            digest.update(&buffer[..count]);
            bytes_done += count as u64;
            control.update(
                Phase::CheckingReplacement,
                layout,
                bytes_done,
                layout.stripes,
                started,
            )?;
        }
        let mut extra = [0];
        if file
            .read(&mut extra)
            .map_err(|source| Error::io("Checking replacement size", &self.destination, source))?
            != 0
        {
            return Err(Error::Path(
                "The temporary replacement has an unexpected size.".into(),
            ));
        }
        Ok(digest.finalize())
    }

    fn publish(self, control: &JobControl<'_>) -> Result<PathBuf, Error> {
        self.file
            .as_file()
            .sync_all()
            .map_err(|source| Error::io("Synchronizing", &self.destination, source))?;
        control.check()?;
        self.file
            .persist_noclobber(&self.destination)
            .map_err(|error| {
                Error::io(
                    "Publishing without overwrite",
                    &self.destination,
                    error.error,
                )
            })?;
        Ok(self.destination)
    }
}

struct Bundle {
    directory: PathBuf,
    files: Vec<PathBuf>,
    committed: bool,
}

impl Bundle {
    fn create(directory: &Path) -> Result<Self, Error> {
        let directory = resolved_leaf(directory)?;
        fs::create_dir(&directory)
            .map_err(|source| Error::io("Creating new recovery folder", &directory, source))?;
        Ok(Self {
            directory,
            files: Vec::new(),
            committed: false,
        })
    }

    fn create_parity(&mut self, lane: usize) -> Result<(File, PathBuf), Error> {
        let path = self.directory.join(parity_name(lane));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|source| Error::io("Creating parity file", &path, source))?;
        self.files.push(path.clone());
        Ok((file, path))
    }
}

impl Drop for Bundle {
    fn drop(&mut self) {
        if !self.committed {
            for path in &self.files {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_dir(&self.directory);
        }
    }
}

fn new_report(config: Config, layout: Estimate, input: Option<u64>) -> Report {
    let lanes = u64::from(config.data_blocks) + u64::from(config.parity_blocks);
    Report {
        config,
        layout,
        elapsed: Duration::ZERO,
        observed_input_bytes: input,
        observed_bundle_bytes: layout.manifest_bytes,
        original_hash: blake3::hash(&[]),
        hash_matches: None,
        damaged_data_blocks: 0,
        damaged_parity_blocks: 0,
        recovered_blocks: 0,
        reconstructed_parity_blocks: 0,
        unrecoverable_stripes: 0,
        first_unrecoverable: Vec::new(),
        parity_size_issues: Vec::new(),
        issues: Vec::new(),
        map: IntegrityMap::new(layout.stripes * lanes),
        output: None,
        issue_report: None,
    }
}

pub fn protect(
    input: &Path,
    bundle_directory: &Path,
    config: Config,
    control: &JobControl<'_>,
) -> Result<Report, Error> {
    let started = Instant::now();
    control.check()?;
    let mut input = Input::required(input)?;
    let layout = estimate(input.length, config)?;
    let mut report = new_report(config, layout, Some(input.length));
    let data_lanes = usize::from(config.data_blocks);
    let parity_lanes = usize::from(config.parity_blocks);
    let codec = ReedSolomon::new(data_lanes, parity_lanes)?;
    let mut bundle = Bundle::create(bundle_directory)?;
    let manifest_path = bundle.directory.join(MANIFEST_NAME);
    let mut pending_manifest = PendingFile::create(&manifest_path)?;
    let mut manifest = Manifest::new(BufWriter::new(pending_manifest.file.as_file_mut()));
    manifest
        .write_header(input.length, config)
        .map_err(|source| Error::io("Writing manifest", &manifest_path, source))?;
    let mut parity_files = (0..parity_lanes)
        .map(|lane| bundle.create_parity(lane))
        .collect::<Result<Vec<_>, _>>()?;
    let mut shards = vec![vec![0; config.block_size as usize]; data_lanes + parity_lanes];
    let mut digest = blake3::Hasher::new();
    let mut bytes_done = 0;
    control.update(Phase::Processing, layout, bytes_done, 0, started)?;
    for stripe in 0..layout.stripes {
        for shard in &mut shards[..data_lanes] {
            control.check()?;
            shard.fill(0);
            let count = (input.length - bytes_done).min(u64::from(config.block_size)) as usize;
            if let Err(source) = input.file.read_exact(&mut shard[..count]) {
                return Err(if source.kind() == io::ErrorKind::UnexpectedEof {
                    Error::InputChanged
                } else {
                    Error::io("Reading", &input.path, source)
                });
            }
            digest.update(&shard[..count]);
            bytes_done += count as u64;
        }
        codec.encode(&mut shards)?;
        for (shard, (file, path)) in shards[data_lanes..].iter().zip(&mut parity_files) {
            file.write_all(shard)
                .map_err(|source| Error::io("Writing parity to", path, source))?;
        }
        for shard in &shards {
            manifest
                .write_hash(&blake3::hash(shard))
                .map_err(|source| Error::io("Writing manifest", &manifest_path, source))?;
        }
        control.update(Phase::Processing, layout, bytes_done, stripe + 1, started)?;
    }
    let mut extra = [0];
    if input
        .file
        .read(&mut extra)
        .map_err(|source| Error::io("Checking input length", &input.path, source))?
        != 0
    {
        return Err(Error::InputChanged);
    }
    for (file, path) in parity_files {
        control.check()?;
        file.sync_all()
            .map_err(|source| Error::io("Synchronizing parity file", &path, source))?;
        let bytes = file
            .metadata()
            .map_err(|source| Error::io("Checking parity size", &path, source))?
            .len();
        if bytes != layout.bytes_per_parity_file {
            return Err(Error::Path(format!(
                "Parity file size changed while writing “{}”.",
                path.display()
            )));
        }
        report.observed_bundle_bytes += bytes;
    }
    report.original_hash = digest.finalize();
    manifest
        .finish_write(&report.original_hash)
        .map_err(|source| Error::io("Finishing manifest", &manifest_path, source))?;
    if pending_manifest
        .file
        .as_file()
        .metadata()
        .map_err(|source| Error::io("Checking manifest size", &manifest_path, source))?
        .len()
        != layout.manifest_bytes
    {
        return Err(Error::Manifest("Its size changed while being written."));
    }
    let current = input
        .file
        .metadata()
        .map_err(|source| Error::io("Checking the original file", &input.path, source))?;
    if current.len() != input.length
        || input
            .modified
            .zip(current.modified().ok())
            .is_some_and(|(before, after)| before != after)
    {
        return Err(Error::InputChanged);
    }
    report.output = Some(pending_manifest.publish(control)?);
    bundle.committed = true;
    report.hash_matches = Some(true);
    report.elapsed = started.elapsed();
    Ok(report)
}

enum Operation<'a> {
    Verify(Option<&'a Path>),
    Recover(&'a Path),
}

pub fn verify(
    input: &Path,
    manifest: &Path,
    issue_report: Option<&Path>,
    control: &JobControl<'_>,
) -> Result<Report, Error> {
    scan(input, manifest, Operation::Verify(issue_report), control)
}

pub fn recover(
    input: &Path,
    manifest: &Path,
    destination: &Path,
    control: &JobControl<'_>,
) -> Result<Report, Error> {
    scan(input, manifest, Operation::Recover(destination), control)
}

fn check_destination(
    destination: &Path,
    input: &Path,
    manifest: &Path,
    parity_lanes: usize,
) -> Result<(), Error> {
    let destination = resolved_leaf(destination)?;
    let matches_source = [input, manifest]
        .iter()
        .any(|path| resolved_leaf(path).is_ok_and(|source| same_path(&destination, &source)));
    let matches_parity = (0..parity_lanes).any(|lane| {
        resolved_leaf(&parent(manifest).join(parity_name(lane)))
            .is_ok_and(|path| same_path(&destination, &path))
    });
    if matches_source || matches_parity {
        return Err(Error::Path(
            "Choose a destination separate from the protected file, manifest, and parity files."
                .into(),
        ));
    }
    Ok(())
}

struct Stripe {
    shards: Vec<(Vec<u8>, bool)>,
    hashes: Vec<Digest>,
    lengths: Vec<usize>,
    original_valid: Vec<bool>,
}

impl Stripe {
    fn new(data_lanes: usize, parity_lanes: usize, block_size: usize) -> Self {
        let lanes = data_lanes + parity_lanes;
        Self {
            shards: vec![(vec![0; block_size], false); lanes],
            hashes: vec![[0; 32]; lanes],
            lengths: vec![0; data_lanes],
            original_valid: vec![false; lanes],
        }
    }

    fn read_blocks(
        &mut self,
        stripe: u64,
        input: &mut Option<Input>,
        parity: &mut [Option<Input>],
        layout: Estimate,
    ) -> Result<(), Error> {
        let data_lanes = self.lengths.len();
        let block_size = self.shards[0].0.len() as u64;
        for (lane, ((bytes, is_valid), expected_hash)) in
            self.shards.iter_mut().zip(&self.hashes).enumerate()
        {
            let available = if lane < data_lanes {
                let data_block = stripe * data_lanes as u64 + lane as u64;
                if data_block >= layout.data_blocks {
                    self.lengths[lane] = 0;
                    bytes.fill(0);
                    if blake3::hash(bytes).as_bytes() != expected_hash {
                        return Err(Error::Manifest(
                            "A virtual padding block has the wrong hash.",
                        ));
                    }
                    true
                } else {
                    let offset = data_block * block_size;
                    let length = (layout.original_bytes - offset).min(block_size) as usize;
                    self.lengths[lane] = length;
                    bytes[length..].fill(0);
                    match input {
                        Some(file) => {
                            file.read_block(offset, &mut bytes[..length])?
                                && blake3::hash(bytes).as_bytes() == expected_hash
                        }
                        None => false,
                    }
                }
            } else {
                match &mut parity[lane - data_lanes] {
                    Some(file) => {
                        file.read_block(stripe * block_size, bytes)?
                            && blake3::hash(bytes).as_bytes() == expected_hash
                    }
                    None => false,
                }
            };
            *is_valid = available;
            self.original_valid[lane] = available;
        }
        Ok(())
    }

    fn reconstruct(&mut self, codec: &ReedSolomon) -> Result<(bool, u64), Error> {
        codec.reconstruct(&mut self.shards)?;
        let mut data_valid = true;
        let mut rebuilt_parity = 0;
        for (lane, ((bytes, _), expected)) in self.shards.iter().zip(&self.hashes).enumerate() {
            if !self.original_valid[lane] {
                let matches = blake3::hash(bytes).as_bytes() == expected;
                if lane < self.lengths.len() {
                    data_valid &= matches;
                } else {
                    rebuilt_parity += u64::from(matches);
                }
            }
        }
        Ok((data_valid, rebuilt_parity))
    }

    fn record(
        &self,
        stripe: u64,
        unrecoverable: bool,
        recovered: bool,
        report: &mut Report,
        csv: &mut Option<BufWriter<&mut File>>,
    ) -> io::Result<()> {
        let data_lanes = self.lengths.len();
        let lanes = self.shards.len();
        if unrecoverable {
            report.unrecoverable_stripes += 1;
            if report.first_unrecoverable.len() < ISSUE_PREVIEW {
                report.first_unrecoverable.push(stripe);
            }
        }
        for (lane, valid) in self.original_valid.iter().copied().enumerate() {
            if valid {
                continue;
            }
            let parity = lane >= data_lanes;
            let lane_in_kind = if parity { lane - data_lanes } else { lane };
            let block = if parity {
                stripe
            } else {
                stripe * data_lanes as u64 + lane as u64
            };
            let byte_offset = block * u64::from(report.config.block_size);
            if parity {
                report.damaged_parity_blocks += 1;
            } else {
                report.damaged_data_blocks += 1;
            }
            let state = if unrecoverable {
                BlockState::Unrecoverable
            } else if recovered && !parity {
                report.recovered_blocks += 1;
                BlockState::Recovered
            } else {
                BlockState::Damaged
            };
            report
                .map
                .record(stripe * lanes as u64 + lane as u64, state);
            let kind = if parity { "parity" } else { "data" };
            if let Some(csv) = csv {
                writeln!(
                    csv,
                    "{stripe},{kind},{lane_in_kind},{byte_offset},{state:?}"
                )?;
            }
            if report.issues.len() < ISSUE_PREVIEW {
                report.issues.push(BlockIssue {
                    stripe,
                    lane: lane_in_kind as u8,
                    parity,
                    byte_offset,
                    state,
                });
            }
        }
        Ok(())
    }
}

fn scan(
    input_path: &Path,
    manifest_path: &Path,
    operation: Operation<'_>,
    control: &JobControl<'_>,
) -> Result<Report, Error> {
    let started = Instant::now();
    control.check()?;
    if input_path.as_os_str().is_empty() {
        return Err(Error::Path(
            "Enter the original file path, even if that file is missing.".into(),
        ));
    }
    let mut input = Input::open(input_path)?;
    let manifest_input = Input::required(manifest_path)?;
    let mut manifest = Manifest::new(BufReader::new(manifest_input.file));
    let (config, layout) = manifest.read_header(manifest_input.length, manifest_path)?;
    let mut report = new_report(config, layout, input.as_ref().map(|file| file.length));
    let data_lanes = usize::from(config.data_blocks);
    let parity_lanes = usize::from(config.parity_blocks);
    let codec = ReedSolomon::new(data_lanes, parity_lanes)?;
    let mut parity = Vec::with_capacity(parity_lanes);
    for lane in 0..parity_lanes {
        let path = parent(manifest_path).join(parity_name(lane));
        let file = Input::open(&path)?;
        let size = file.as_ref().map(|file| file.length);
        if size != Some(layout.bytes_per_parity_file) {
            report.parity_size_issues.push((lane as u8, size));
        }
        report.observed_bundle_bytes = report
            .observed_bundle_bytes
            .checked_add(size.unwrap_or(0))
            .ok_or(Error::Manifest(
                "The combined on-disk bundle size exceeds supported limits.",
            ))?;
        parity.push(file);
    }
    let mut replacement = None;
    let mut issue_report = None;
    let mut csv_path = None;
    match operation {
        Operation::Recover(path) => {
            check_destination(path, input_path, manifest_path, parity_lanes)?;
            replacement = Some(PendingFile::create(path)?);
        }
        Operation::Verify(Some(path)) => {
            check_destination(path, input_path, manifest_path, parity_lanes)?;
            issue_report = Some(PendingFile::create(path)?);
            csv_path = Some(path);
        }
        Operation::Verify(None) => {}
    }
    let mut csv = issue_report
        .as_mut()
        .map(|pending| BufWriter::new(pending.file.as_file_mut()));
    if let Some(file) = &mut csv {
        writeln!(file, "stripe,kind,lane,byte_offset,state")
            .map_err(|source| Error::io("Writing block report", csv_path.unwrap(), source))?;
    }
    let mut digest = blake3::Hasher::new();
    let mut stripe = Stripe::new(data_lanes, parity_lanes, config.block_size as usize);
    let mut bytes_done = 0;
    let mut data_available = true;
    control.update(Phase::Processing, layout, bytes_done, 0, started)?;
    for index in 0..layout.stripes {
        for hash in &mut stripe.hashes {
            *hash = manifest.read_hash(manifest_path)?;
        }
        stripe.read_blocks(index, &mut input, &mut parity, layout)?;
        let erased_data = stripe.original_valid[..data_lanes].contains(&false);
        let erasures = stripe
            .original_valid
            .iter()
            .filter(|valid| !**valid)
            .count();
        let mut unrecoverable = erased_data && erasures > parity_lanes;
        let mut recovered = false;
        if replacement.is_some() && erasures > 0 && erasures <= parity_lanes {
            control.check()?;
            let (data_valid, rebuilt_parity) = stripe.reconstruct(&codec)?;
            recovered = erased_data && data_valid;
            unrecoverable = erased_data && !data_valid;
            report.reconstructed_parity_blocks += rebuilt_parity;
        }
        stripe
            .record(index, unrecoverable, recovered, &mut report, &mut csv)
            .map_err(|source| {
                Error::io(
                    "Writing block report",
                    csv_path.unwrap_or(manifest_path),
                    source,
                )
            })?;
        data_available &= !erased_data || recovered;
        for ((shard, _), length) in stripe.shards.iter().zip(&stripe.lengths) {
            bytes_done += *length as u64;
            if data_available {
                let bytes = &shard[..*length];
                digest.update(bytes);
                if let Some(output) = &mut replacement {
                    output.file.write_all(bytes).map_err(|source| {
                        Error::io(
                            "Writing temporary replacement for",
                            &output.destination,
                            source,
                        )
                    })?;
                }
            }
        }
        control.update(Phase::Processing, layout, bytes_done, index + 1, started)?;
    }
    report.original_hash = blake3::Hash::from_bytes(manifest.finish_read(manifest_path)?);
    if let Some(file) = &input {
        report.observed_input_bytes = Some(
            file.file
                .metadata()
                .map_err(|source| Error::io("Checking input size", &file.path, source))?
                .len(),
        );
    }
    report.hash_matches = data_available.then(|| digest.finalize() == report.original_hash);
    if let Some(csv) = &mut csv {
        csv.flush()
            .map_err(|source| Error::io("Finishing block report", csv_path.unwrap(), source))?;
    }
    drop(csv);
    if let Some(pending) = issue_report {
        report.issue_report = Some(pending.publish(control)?);
    }
    if let Some(mut pending) = replacement
        && report.hash_matches == Some(true)
    {
        let matches = pending.check_contents(layout, started, control)? == report.original_hash;
        report.hash_matches = Some(matches);
        if matches {
            report.output = Some(pending.publish(control)?);
        }
    }
    if report.output.is_none() && report.issue_report.is_none() {
        control.check()?;
    }
    report.elapsed = started.elapsed();
    Ok(report)
}
