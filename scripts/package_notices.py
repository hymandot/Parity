import argparse
import json
from pathlib import Path
import shutil
import subprocess


def cargo(*arguments):
    return subprocess.check_output(["cargo", *arguments], text=True, encoding="utf-8")


def notice(path):
    name = path.name.lower()
    return name.startswith(("license", "licence", "notice", "copying", "copyright", "ofl.", "ufl.")) or (
        "font" in {part.lower() for part in path.parts} and "license" in name
    ) or name in {"hack-regular.txt", "emoji-icon-font-mit-license.txt"}


def supplement(name, version):
    egui = {"ecolor", "eframe", "egui", "egui-winit", "egui_glow", "emath", "epaint", "epaint_default_fonts"}
    if name in egui and version == "0.33.3":
        return "egui"
    if (name, version) in {("clipboard-win", "5.5.0"), ("profiling", "1.0.18")}:
        return name
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("target")
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    args.destination.mkdir(parents=True, exist_ok=True)
    supplements = Path(__file__).resolve().parents[1] / "notices"
    metadata = json.loads(cargo("metadata", "--locked", "--format-version=1", "--filter-platform", args.target))
    runtime = {
        tuple(line.split()[:2])
        for line in cargo("tree", "--locked", "--target", args.target, "--edges", "normal", "--prefix", "none", "--format", "{p}").splitlines()
        if line
    }
    packages = sorted(
        (package for package in metadata["packages"] if package["source"] is not None
         and (package["name"], f"v{package['version']}") in runtime),
        key=lambda package: (package["name"], package["version"]),
    )
    if len(packages) != len(runtime) - 1:
        parser.error("the locked dependency inventory did not match the runtime dependency tree")
    inventory = ["# Runtime dependency notices", "", f"Rust target `{args.target}`", "",
                 "| Package | Version | License expression | Upstream text |", "| --- | --- | --- | --- |"]
    for package in packages:
        name = package["name"]
        version = package["version"]
        base = Path(package["manifest_path"]).parent
        files = {file for file in base.rglob("*") if file.is_file() and notice(file.relative_to(base))}
        if package["license_file"]:
            declared = base / package["license_file"]
            if declared.is_file():
                files.add(declared)
        archive = Path("licenses") / f"{name}-{version}"
        sources = [(file.relative_to(base), file) for file in sorted(files)]
        if supplemental := supplement(name, version):
            sources.extend((Path(file.name), file) for file in sorted((supplements / supplemental).iterdir()))
        for relative, file in sources:
            output = args.destination / archive / relative
            output.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(file, output)
        reference = f"[Included files]({archive.as_posix()}/)" if sources else "See the upstream package"
        inventory.append(
            f"| [{name}](https://crates.io/crates/{name}/{version}) | {version} | "
            f"{package['license'] or 'See upstream'} | {reference} |"
        )
    (args.destination / "DEPENDENCIES.md").write_text("\n".join(inventory) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
