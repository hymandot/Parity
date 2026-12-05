# Third-party notices

Parity is distributed under the MIT license. The dependency and bundled asset licenses listed below apply to their respective components. The Windows portable package includes a target-specific runtime dependency inventory and upstream notice files from the locked crates.

| Direct crate | Locked version | License |
| --- | --- | --- |
| BLAKE3 | 1.8.9 | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception |
| reed-solomon-erasure | 6.0.0 | MIT |
| tempfile | 3.27.0 | MIT OR Apache-2.0 |
| eframe | 0.33.3 | MIT OR Apache-2.0 |
| rfd | 0.15.4 | MIT |

The epaint default font package embeds Hack, Ubuntu Light, Noto Emoji, and emoji-icon-font. Their upstream files include the Hack notice, Ubuntu Font Licence, SIL Open Font License, and the emoji-icon-font MIT license. Keep these notices with redistributed builds.

To recreate the inventory and collect the notices from the resolved dependency sources, run the command below for the target you intend to distribute.

```text
python scripts/package_notices.py x86_64-pc-windows-msvc path/to/portable-package
```
