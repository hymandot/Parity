# Parity

Parity is an offline desktop application for checking important files and recovering from limited block corruption. It generates a separate recovery bundle for each file and can save a verified replacement at a new path. Encoding, verification, and reconstruction run on the CPU.

The default layout uses 256 KiB blocks, 16 data blocks, and two parity blocks per stripe. Each stripe can tolerate up to two erased blocks across its data and parity, independently of every other stripe. Choose one to eight parity blocks to trade storage and processing time for greater capacity.

## Use Parity

### Protect

1. Browse for the original file, drop it onto the window, or enter its path.
2. Choose the parent folder for the recovery bundle and set the number of parity blocks. Parity shows estimated overhead when it can read the file size.
3. Select **Generate recovery files**. The new `<filename>.parity` directory contains `manifest.parity` and `parity-01.rsp` through the last configured lane. Keep the bundle together and retain a trusted copy of its manifest.

### Verify

1. Choose the file and `manifest.parity`. You can drop the file and the manifest, or drop the bundle directory.
2. Optionally choose a new path for a CSV listing every damaged block.
3. Select **Verify integrity**. Inspect the integrity map, file and parity length checks, and the affected block list. Map tooltips show the block or block range. The CSV uses zero-based stripe and lane indices. A parity byte offset refers to its lane's `.rsp` file.

### Recover

1. Choose the damaged file and manifest. If the file is missing, type its original path. For a healthy copy with trailing bytes, Recover can save the original-length prefix if it passes verification.
2. Choose a new destination and select **Recover a copy**.
3. Wait for **Verified copy saved**. Parity reads the staged replacement back, checks its exact length and full BLAKE3 hash, and then publishes the file. Its original file and recovery bundle are opened read-only.

A stripe marked **Unrecoverable** has too few valid blocks for the original data or produced bytes that failed its block checks. Parity lists affected stripes and withholds the replacement if it cannot verify the entire file. Cancellation is cooperative. It normally takes effect at the next block or stripe boundary, after any synchronous read, write, or coding operation in progress.

## Architecture

The Rust recovery library uses BLAKE3 to identify corrupted blocks and Reed–Solomon parity to reconstruct erasures within a stripe. [`src/format.rs`](src/format.rs) defines the manifest, [`src/engine.rs`](src/engine.rs) performs streaming encode and recovery, and [`src/desktop/`](src/desktop) implements the egui workflow. Set the parity count when generating a bundle. Verification reads the layout from that bundle’s manifest.

## Build

The project pins Rust 1.96.1 with rustfmt and Clippy in `rust-toolchain.toml` and resolves dependencies from the committed `Cargo.lock`.

### Windows x86-64

Install Rust via rustup and Visual Studio Build Tools with the Desktop development with C++ workload, an x64 MSVC toolset, and a Windows SDK. In PowerShell, run these commands from the repository root.

```powershell
rustup target add x86_64-pc-windows-msvc
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo test --locked --all-targets --target x86_64-pc-windows-msvc
cargo build --locked --release --target x86_64-pc-windows-msvc --bin parity
.\target\x86_64-pc-windows-msvc\release\parity.exe
```

The Windows GitHub Actions job builds and tests on a native Windows runner. A successful run publishes `Parity-Windows-x86_64` in the run's Artifacts section. Extract the ZIP and run `parity.exe`. The package contains the license, dependency notices, and a SHA-256 checksum for the executable.

### Linux x86-64

Use rustup, a C toolchain, and an X11 or Wayland desktop. The window uses OpenGL through Glow. Mesa software rendering is sufficient. Linux includes a file picker that runs inside Parity.

```sh
cargo build --locked --release --bin parity
./target/release/parity
```

For a cached build, add `--offline` to Cargo commands. Parity itself works offline without accounts, a server, or a database. The desktop window requires a working OpenGL implementation. The independent recovery engine has no graphics dependencies.

## Test and measure

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --no-default-features
python3 scripts/benchmark.py --repetitions 3 64 512
```

The benchmark measures each engine workflow with generated data, damages two shards per stripe, and independently compares the restored bytes and hash. It prints peak engine-process RSS on Linux. Allow about 2.13 times the largest fixture size in the benchmark's temporary directory. Set `TMPDIR` on Linux or `TEMP` on Windows to pick the filesystem under test. Use the [technical paper](TECHNICAL_PAPER.md) for the format, coding method, and measured results.

For a small manual fixture, generate and protect `sample.bin`, then create `damaged.bin` and Verify or Recover it against the original bundle. Blocks 0 and 5 are in the first stripe and block 16 begins the final stripe. To exceed the default capacity, use blocks 0, 1, and 2.

```sh
python3 scripts/corruption_fixture.py create sample.bin
python3 scripts/corruption_fixture.py damage sample.bin damaged.bin 0 5 16
```

## Limits and operational safety

- Parity corrects erasures at their original block offsets. Arbitrary byte insertions or deletions can shift later blocks, and complete file loss generally erases more blocks than the parity can reconstruct. A short final stripe can sometimes survive complete loss because its virtual padding blocks are known.
- Damaged or missing parity reduces the budget in its stripe. Recovery never promises more than the available valid blocks can support. Small files and short final stripes can have substantially higher percentage overhead because parity blocks are stored at full size.
- The manifest checksum detects accidental metadata corruption. BLAKE3 hashes detect differences relative to a trusted manifest. Anyone who can replace the manifest can compute new hashes, so the format provides no authentication for an untrusted manifest.
- Keep selected inputs stable while a job runs. The engine detects many size and content changes, but it does not take a filesystem snapshot. A force-quit or power loss can leave a temporary file or a bundle directory without a manifest. A partial bundle cannot serve as a valid recovery bundle.
- Recovery preserves exact file bytes and size. File permissions, alternate data streams, timestamps, and other filesystem metadata are outside the format. Use independent backups for whole-file, whole-drive, and recovery-metadata loss.

Parity source is under the [MIT License](LICENSE). See the [dependency notices](THIRD_PARTY_NOTICES.md) for third-party components.
