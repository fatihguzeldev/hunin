"""stage browser and source map compilers outside the project."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile


suite = os.environ["SUITE"]
root = Path(tempfile.mkdtemp(dir=os.environ["RUNNER_TEMP"]))
packages = []
if suite in ("runtime", "browser"):
    packages.append("typescript@7.0.2")
if suite in ("safari", "browser") and os.environ["RUNNER_OS"] == "macOS":
    packages.extend(f"@babel/{name}@8.1.0" for name in ("core", "parser", "generator", "traverse"))
subprocess.run(
    [shutil.which("npm"), "install", "--ignore-scripts", "--no-audit", "--no-fund", *packages],
    cwd=root,
    check=True,
)
with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
    if suite in ("runtime", "browser"):
        binary = "tsc.exe" if os.name == "nt" else "tsc"
        (compiler,) = (root / "node_modules/@typescript").glob(f"typescript-*/lib/{binary}")
        subprocess.run([compiler, "--version"], check=True)
        print(f"HUNIN_TSC={compiler}", file=env)
    if os.environ["RUNNER_OS"] == "macOS":
        print(f"HUNIN_BABEL_ROOT={root}", file=env)
