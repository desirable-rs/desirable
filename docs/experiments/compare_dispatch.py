"""Run the routing bench in disposable source copies, printing CSV to stdout."""
from pathlib import Path
from shutil import copy2, copytree
from subprocess import run
from tempfile import TemporaryDirectory
import os

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def compare(work):
    for folder in ("src", "benches"):
        copytree(ROOT / folder, work / folder)
    for name in ("README.md", "Cargo.toml", "Cargo.lock"):
        if (ROOT / name).exists():
            copy2(ROOT / name, work / name)
    adapter = work / "src/router/matcher.rs"
    print("engine,routes,case,allocations,requested_bytes,p50_ns,p99_ns,requests_per_second")
    for engine in ("current", "segment", "matchit"):
        if engine != "current":
            copy2(HERE / f"{engine}_adapter.rs", adapter)
            # A fresh timestamp also invalidates Cargo's cached target.
            adapter.touch()
        if engine == "segment":
            copy2(HERE / "segment_index.rs", adapter.with_name("segment_index.rs"))
        if engine == "matchit":
            with (work / "Cargo.toml").open("a") as manifest:
                manifest.write('\n[dependencies.matchit]\nversion = "=0.9.2"\n')
        result = run(
            ["cargo", "bench", "--bench", "routing"],
            cwd=work, check=True, text=True, stdout=-1,
            env={**os.environ, "CARGO_TARGET_DIR": str(work / "target")},
        )
        rows = [line for line in result.stdout.splitlines() if line[:1].isdigit()]
        if len(rows) != 15:
            raise RuntimeError(result.stdout)
        for row in rows:
            print(f"{engine},{row}", flush=True)


if __name__ == "__main__":
    with TemporaryDirectory() as directory:
        compare(Path(directory))
