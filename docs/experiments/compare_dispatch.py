"""Run the routing bench in disposable source copies, printing CSV to stdout."""
from pathlib import Path
from shutil import copy2, copytree
import json
from subprocess import run
from tempfile import TemporaryDirectory
import os

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def compare(work):
    for folder in ("src", "benches"):
        copytree(ROOT / folder, work / folder)
    copytree(ROOT / "tests/support", work / "tests/support")
    for name in ("README.md", "Cargo.toml", "Cargo.lock"):
        if (ROOT / name).exists():
            copy2(ROOT / name, work / name)
    adapter = work / "src/router/matcher.rs"
    print("round,engine,routes,case,allocations,requested_bytes,p50_ns,p99_ns,requests_per_second,build_ns,retained_bytes")
    binaries = []
    for engine in ("current", "legacy", "matchit"):
        if engine != "current":
            copy2(HERE / f"{engine}_adapter.rs", adapter)
            # A fresh timestamp also invalidates Cargo's cached target.
            adapter.touch()
        if engine == "legacy":
            with (work / "Cargo.toml").open("a") as manifest:
                manifest.write('\n[dependencies.route-recognizer]\nversion = "=0.3.1"\n')
        if engine == "matchit":
            with (work / "Cargo.toml").open("a") as manifest:
                manifest.write('\n[dependencies.matchit]\nversion = "=0.9.2"\n')
        result = run(
            ["cargo", "bench", "--bench", "routing", "--no-run", "--message-format=json"],
            cwd=work, check=True, text=True, stdout=-1,
            env={**os.environ, "CARGO_TARGET_DIR": str(work / "target")},
        )
        artifacts = (json.loads(line) for line in result.stdout.splitlines())
        binary = next(a["executable"] for a in artifacts
                      if a.get("executable") and a["target"]["name"] == "routing")
        binaries.append((engine, copy2(binary, work / engine)))

    for i in range(len(binaries)):
        for engine, binary in binaries[i:] + binaries[:i]:
            result = run([binary], cwd=work, check=True, text=True, stdout=-1)
            rows = result.stdout.splitlines()[1:]
            if len(rows) != 21:
                raise RuntimeError(result.stdout)
            for row in rows:
                print(f"{i+1},{engine},{row}", flush=True)


if __name__ == "__main__":
    with TemporaryDirectory() as directory:
        compare(Path(directory))
