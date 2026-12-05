use crate::{Config, Error, Estimate};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum BlockState {
    #[default]
    Healthy,
    Recovered,
    Damaged,
    Unrecoverable,
}

#[derive(Debug)]
pub struct IntegrityMap {
    pub cells: Vec<BlockState>,
    pub total_slots: u64,
}

impl IntegrityMap {
    pub(crate) fn new(total_slots: u64) -> Self {
        Self {
            cells: vec![BlockState::Healthy; total_slots.min(512) as usize],
            total_slots,
        }
    }

    pub fn slot_range(&self, cell: usize) -> std::ops::RangeInclusive<u64> {
        let slots = u128::from(self.total_slots);
        let cells = self.cells.len() as u128;
        if cell >= self.cells.len() {
            return 0..=0;
        }
        let first = (cell as u128 * slots).div_ceil(cells);
        let end = ((cell as u128 + 1) * slots).div_ceil(cells);
        first as u64..=(end - 1) as u64
    }

    pub(crate) fn record(&mut self, slot: u64, state: BlockState) {
        let cell =
            (u128::from(slot) * self.cells.len() as u128 / u128::from(self.total_slots)) as usize;
        self.cells[cell] = self.cells[cell].max(state);
    }
}

#[derive(Debug)]
pub struct BlockIssue {
    pub stripe: u64,
    pub lane: u8,
    pub parity: bool,
    pub byte_offset: u64,
    pub state: BlockState,
}

#[derive(Debug)]
pub struct Report {
    pub config: Config,
    pub layout: Estimate,
    pub elapsed: Duration,
    pub observed_input_bytes: Option<u64>,
    pub observed_bundle_bytes: u64,
    pub original_hash: blake3::Hash,
    pub hash_matches: Option<bool>,
    pub damaged_data_blocks: u64,
    pub damaged_parity_blocks: u64,
    pub recovered_blocks: u64,
    pub reconstructed_parity_blocks: u64,
    pub unrecoverable_stripes: u64,
    pub first_unrecoverable: Vec<u64>,
    pub parity_size_issues: Vec<(u8, Option<u64>)>,
    pub issues: Vec<BlockIssue>,
    pub map: IntegrityMap,
    pub output: Option<PathBuf>,
    pub issue_report: Option<PathBuf>,
}

impl Report {
    pub fn input_size_matches(&self) -> bool {
        self.observed_input_bytes == Some(self.layout.original_bytes)
    }

    pub fn is_healthy(&self) -> bool {
        self.hash_matches == Some(true)
            && self.input_size_matches()
            && self.damaged_data_blocks == 0
            && self.damaged_parity_blocks == 0
            && self.parity_size_issues.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Processing,
    CheckingReplacement,
}

#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub phase: Phase,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub stripes_done: u64,
    pub total_stripes: u64,
    pub elapsed: Duration,
}

pub struct JobControl<'a> {
    cancellation: Option<&'a AtomicBool>,
    progress: Option<&'a dyn Fn(Progress)>,
}

impl<'a> JobControl<'a> {
    pub fn quiet() -> Self {
        Self {
            cancellation: None,
            progress: None,
        }
    }

    pub fn new(cancellation: &'a AtomicBool, progress: &'a dyn Fn(Progress)) -> Self {
        Self {
            cancellation: Some(cancellation),
            progress: Some(progress),
        }
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        if self
            .cancellation
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub(crate) fn update(
        &self,
        phase: Phase,
        layout: Estimate,
        bytes_done: u64,
        stripes_done: u64,
        started: Instant,
    ) -> Result<(), Error> {
        if let Some(progress) = self.progress {
            progress(Progress {
                phase,
                bytes_done,
                total_bytes: layout.original_bytes,
                stripes_done,
                total_stripes: layout.stripes,
                elapsed: started.elapsed(),
            });
        }
        self.check()
    }
}
