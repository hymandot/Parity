# Parity v1 — Block erasure recovery for local files

## Scope and contribution

Parity applies systematic Reed–Solomon erasure coding and unkeyed BLAKE3 integrity checks to a single file at a time. The field arithmetic, Vandermonde construction, submatrix inversion, erasure correction, and BLAKE3 are established methods supplied by existing libraries. Parity's engineering contributions are a streaming on-disk format, detached parity lanes, explicit corruption localization, bounded reporting, and a verified, no-overwrite publication workflow. [Reed and Solomon, 1960](https://doi.org/10.1137/0108018)

## Field and generator matrix

Each byte represents an element of GF(256), a finite field of characteristic two. Addition is XOR. Multiplication uses polynomial arithmetic over GF(2), reduced modulo the irreducible polynomial used by `reed-solomon-erasure` for its eight-bit field, \(x^8 + x^4 + x^3 + x^2 + 1\). Every nonzero field element has a multiplicative inverse.

Let \(k\) be the number of data blocks, \(r\) the number of parity blocks, and \(n=k+r\). The library builds an \(n\times k\) Vandermonde matrix \(V\) over distinct field elements and multiplies it on the right by the inverse of its leading \(k\times k\) submatrix. The resulting generator \(G\) has an identity matrix in its first \(k\) rows. At each byte position, multiplying \(G\) by the \(k\)-element input column produces unchanged data bytes followed by \(r\) parity bytes. The same matrix is used across byte positions and stripes with identical geometry.

Every \(k\)-row selection of \(G\) is invertible. For surviving indices \(I\) with \(|I|=k\), the relation \(y_I=G_I d\) yields \(d=G_I^{-1}y_I\). Missing parity can then be recomputed from the corresponding rows of \(G\). The guarantee therefore covers any combination of at most \(r\) erased blocks within a stripe, including damaged parity. The format caps \(n\) at 24. The field itself supplies up to 256 distinct evaluation points. [Reed–Solomon implementation](https://docs.rs/reed-solomon-erasure/6.0.0/reed_solomon_erasure/)

## Detecting and reconstructing erasures

Parity compares each available, padded block against its manifest BLAKE3 digest. A missing block, a short read, or a digest mismatch marks that position as an erasure. Good blocks at their original offsets remain usable in truncated files. The last short block is zero-padded in memory. The remaining virtual data lanes are known zero blocks and their digests must match the manifest. Padding never enters the original-file hash or recovered file.

Verify counts data and parity damage and identifies stripes with unavailable original data beyond their erasure budget. Recover performs reconstruction when enough valid blocks survive and checks reconstructed data against its block digests. It checks regenerated parity in memory, while the stored parity files continue to be inspected as received. Recover checks the reconstructed stream against the original digest, synchronizes the staged file, and reads the staged bytes back for a second complete size and digest check before publication. [BLAKE3 specification and source](https://github.com/BLAKE3-team/BLAKE3)

A manifest checksum detects accidental metadata changes, including changes to expected block or file hashes. The hashes and checksum are unkeyed. A party who supplies a replacement manifest can recompute them. A trusted manifest or an independently authenticated original-file hash is necessary when deliberate modification is in scope.

## On-disk format

All integer fields are unsigned and little-endian. The directory contains one manifest and one raw parity file per parity lane. Manifest records carry no paths. Lane \(j\), numbered from one, uses the fixed name `parity-JJ.rsp`. Block \(i\), numbered from zero, begins at byte offset \(iB\) of its lane file.

| Field | Size | Contents |
| --- | ---: | --- |
| Signature | 8 bytes | ASCII `PARITY` followed by bytes `00 01` |
| Original size | 8 bytes | Exact original size in bytes |
| Block size | 4 bytes | Power of two, 1–1,024 KiB |
| Data lanes | 1 byte | 1–16 |
| Parity lanes | 1 byte | 1–8 |
| Reserved | 2 bytes | Zero |
| Stripe records | \(32nS\) bytes | BLAKE3 digests for all \(k\) padded data lanes, then all \(r\) parity lanes, in stripe order |
| Original BLAKE3 | 32 bytes | Digest of the exact original byte stream |
| Manifest BLAKE3 | 32 bytes | Digest of all preceding manifest bytes |

The reader checks the signature, bounds, reserved bytes, expected manifest length, and checksum. Parity lane lengths are compared separately, so valid blocks in partial lanes remain usable. Extra bytes are reported and excluded from the block geometry. The writer creates a new bundle directory and publishes the manifest after writing and synchronizing the lane files. Temporary outputs sit beside their destinations and use no-clobber publication. Routine errors and cancellation clean up staging files. Process termination and filesystem or power failures may leave staging files or a bundle without a complete manifest. The format offers no filesystem snapshot or power-loss transaction guarantee.

## Storage and computational cost

Let \(L\) denote the original size, \(B\) the fixed block size, and \(S=\lceil \lceil L/B\rceil/k \rceil\) the stripe count. An empty file has \(S=0\).

| Quantity | Bytes |
| --- | ---: |
| Each parity lane | \(SB\) |
| All parity lanes | \(SrB\) |
| Manifest | \(88 + 32S(k+r)\) |
| Total logical recovery overhead | \(SrB + 88 + 32S(k+r)\) |

For large stripe-aligned files, the overhead fraction tends to \(r/k + 32(k+r)/(kB)\). With the default geometry this is approximately 12.5137%. Each short final stripe still costs \(rB\) parity bytes. Filesystem allocation and directory metadata add platform-dependent physical overhead.

Matrix construction costs \(O(k^3 + nk^2)\). Encoding costs \(O(SkrB)\) field operations, plus linear hashing and I/O. A fresh erasure pattern can require an \(O(k^3)\) inversion. Reconstruction of \(e\) missing shards costs up to \(O(k e B)\) field operations per stripe, with matrix reuse where the library cache applies. An additional sequential read of \(L\) bytes verifies a recoverable result. The data working set is \(O((k+r)B)\), plus library matrices, small I/O buffers, a 512-cell map, and the first 256 block issues. The optional full CSV streams directly to disk. Default stripe buffers occupy 4.5 MiB, while the largest engine configuration allocates 24 MiB for stripe bytes.

## Experimental method

The integration suite enumerates all 15 two-erasure and all 20 three-erasure combinations for the four-data, two-parity regression. The two-erasure tests validate reconstruction of both data and parity, then compare the saved replacement byte-for-byte and by BLAKE3. Triple erasures must report an unrecoverable stripe and publish no replacement. Additional cases exercise seeded randomized erasures at each redundancy level, absent and short parity files, empty inputs, padding, truncation, malformed manifests, cancellation, and output collisions. A larger streamed case compares file chunks and digests and verifies that the on-screen preview stays bounded while a full CSV can list all issues.

The release benchmark uses fixed-seed xorshift fixtures of stripe-aligned sizes. It protects and verifies a healthy fixture, then corrupts two shards per stripe. Even stripes lose two data shards. Odd stripes lose a data shard and a parity shard. It verifies the corruption counts, recovers to a new destination, and independently validates the bytes against regenerated data and the original BLAKE3. Timed engine phases exclude fixture creation, damage injection, and the independent comparison. Protect and Recover include synchronization and publication. Recover includes the staged output readback. Throughput divides original input MiB by elapsed time. Linux `VmHWM` includes the benchmark process and its fixture buffers, and excludes system file cache and the GUI process. The benchmark does not flush the OS cache.

## Cloud results

Linux x86-64 benchmarks ran on a hosted Linux system using Rust 1.96.1, an Intel Xeon Platinum 8573C host, a two-CPU cgroup quota, and the workspace overlay filesystem. Each row reports medians over three independent process runs at the default block geometry and the highest engine RSS observed at that size.

| Input | Protect (MiB/s) | Verify healthy (MiB/s) | Verify damaged (MiB/s) | Recover (MiB/s) | Peak RSS (MiB) | Bundle bytes | Overhead |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 MiB | 778.3 | 1,940.4 | 3,249.7 | 424.6 | 6.46 | 8,397,912 | 12.5139% |
| 512 MiB | 774.6 | 2,004.0 | 2,980.9 | 445.1 | 6.48 | 67,182,680 | 12.5137% |

All six benchmark runs recovered byte-identical files and matched the expected BLAKE3. Damaged Verify continues checking individual blocks and skips further whole-file hashing once an input block is unavailable. The rates describe cached Cloud I/O and this particular erasure pattern. They do not characterize cold storage or Windows. The Linux desktop smoke test used Mesa software rendering and recorded a 91.9 MiB peak RSS for the debug GUI process while testing with a 4 MiB fixture.

## Failure boundaries

The model assumes original block alignment and trusted metadata. An arbitrary insertion or deletion can shift the byte offsets of many blocks. Complete file loss generally exceeds the stripe budget. A damaged manifest may prevent recovery regardless of the parity's condition. Reading a damaged storage device can return I/O errors that the application propagates. When a valid replacement cannot be established, the engine publishes no recovered file. The intended use is local accidental-corruption protection alongside independently maintained backups.
