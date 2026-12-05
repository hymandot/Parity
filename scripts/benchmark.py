import argparse
import json
import os
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("sizes", type=int, nargs="*", default=[64, 512])
    parser.add_argument("--repetitions", type=int, default=1)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    if args.repetitions < 1 or any(size < 1 or size % 4 for size in args.sizes):
        parser.error("use positive repetitions and sizes that are positive multiples of 4 MiB")
    repository = Path(__file__).resolve().parents[1]
    command = [
        "cargo", "build", "--release", "--locked", "--no-default-features",
        "--example", "stream_bench", "--message-format=json",
    ]
    if args.offline:
        command.append("--offline")
    build = subprocess.run(command, cwd=repository, check=True, text=True, stdout=subprocess.PIPE)
    executable = next(
        artifact["executable"]
        for line in build.stdout.splitlines()
        if (artifact := json.loads(line)).get("executable")
        and artifact.get("target", {}).get("name") == "stream_bench"
    )
    print(f"Benchmark temp directory base {os.environ.get('TMPDIR') or os.environ.get('TEMP') or '/tmp'}", flush=True)
    for size in args.sizes:
        for repetition in range(1, args.repetitions + 1):
            print(f"Run {repetition}/{args.repetitions} for {size} MiB", flush=True)
            subprocess.run([executable, str(size)], cwd=repository, check=True)


if __name__ == "__main__":
    main()
