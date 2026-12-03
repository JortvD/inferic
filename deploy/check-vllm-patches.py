#!/usr/bin/env python3
"""Apply the worker's patch stack to the exact pinned AMD64 container."""

import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]


def docker_output(*args):
    return subprocess.check_output(["docker", *args], text=True).strip()


def copy_installed_sources(image, files, source):
    tag = ["--platform", "linux/amd64", "--pull=never", "--entrypoint", "sh"]
    probe_file = "entrypoints/openai/responses/serving.py"
    target = docker_output(
        "run", "--rm", "--network", "none", *tag, image, "-c",
        f"find /usr/local /opt -path '*/vllm/{probe_file}' -print -quit",
    )
    if not target.endswith("/" + probe_file) or "\n" in target:
        raise SystemExit("Could not locate the vLLM sources in the pinned container.")
    target = target[: -len(probe_file) - 1]

    container = docker_output("create", *tag, image)
    try:
        for name in files:
            file = source / name
            file.parent.mkdir(parents=True, exist_ok=True)
            subprocess.run(["docker", "cp", f"{container}:{target}/{name}", file], check=True)
    finally:
        subprocess.run(["docker", "rm", "-f", container], check=True, stdout=subprocess.DEVNULL)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-dir", type=Path, help="directory of Python files extracted from the pinned image")
    args = parser.parse_args()
    patch = os.environ.get("PATCH", "patch")
    version = subprocess.check_output([patch, "--version"], text=True).splitlines()[0]
    match = re.fullmatch(r"GNU patch (\d+)\.(\d+)(?:\.\d+)?", version)
    if not match or tuple(map(int, match.groups())) < (2, 7):
        raise SystemExit("Install GNU patch 2.7 or later and set PATCH to its executable.")

    artifacts = (ROOT / "crates/artifacts/src/lib.rs").read_text()
    image = re.search(r'pub const IMAGE: &str = "([^"]+)"', artifacts).group(1)
    worker = ROOT / "crates/worker"
    runtime = (worker / "src/runtime_image.rs").read_text()
    files = re.findall(r'"([^"]+\.py)"', runtime.split("const ORIGINALS:")[1].split("];")[0])
    patches = re.findall(
        r'include_str!\("\.\./([^"]+\.patch)"\)', runtime.split("const PATCHES:")[1].split("];")[0]
    )
    if not files or not patches:
        raise SystemExit("Could not read the vLLM patch stack from the worker source.")

    with tempfile.TemporaryDirectory(prefix="inferic-vllm-") as directory:
        source = Path(directory)
        if args.source_dir is None:
            copy_installed_sources(image, files, source)
        else:
            for name in files:
                file = source / name
                file.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(args.source_dir / name, file)

        for name in patches:
            subprocess.run(
                [patch, "--batch", "--forward", "--fuzz=0", "-p1", "-i", worker / name],
                cwd=source,
                check=True,
            )
        for file in source.rglob("*.py"):
            compile(file.read_bytes(), str(file), "exec")
    print(f"Verified {len(patches)} patches against {args.source_dir or image}.")


if __name__ == "__main__":
    main()
