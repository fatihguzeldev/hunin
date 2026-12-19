"""capture fresh inputs for the browser extraction tests."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess


FIXTURES = Path("runtimes/tests/fixtures/browser").resolve()


def capture(area, page, driver=None, **extra):
    area.mkdir()
    env = os.environ.copy()
    env["HUNIN_CONTROL_TOKEN"] = "browser-fixture"
    for key in ("HUNIN_BROWSER_DRIVER", "HUNIN_BROWSER_DRIVER_SHA256", "HUNIN_FINALIZE_GATE"):
        env.pop(key, None)
    if driver:
        path = FIXTURES / driver
        env["HUNIN_BROWSER_DRIVER"] = str(path)
        env["HUNIN_BROWSER_DRIVER_SHA256"] = hashlib.sha256(path.read_bytes()).hexdigest()
    result = subprocess.run(
        [
            env["HUNIN_NODE"],
            "runtimes/helpers/browser/browser.cjs",
            "chromium",
            env["HUNIN_CHROMIUM"],
            "-",
            page,
            area,
        ],
        env=env | extra,
        input=b"HUNIN_GO\n",
        stdout=subprocess.PIPE,
        timeout=120,
        check=True,
    )
    report = json.loads((area / "browser-report.json").read_bytes())
    if (
        b"HUNIN_READY browser-fixture" not in result.stdout.splitlines()
        or report["outcome"] != "completed"
    ):
        raise RuntimeError(f"browser fixture did not complete: {page.name}")
    return str(area / "browser-profile.json")


def prepare(root, names):
    env = os.environ
    for name in names:
        if name.startswith("profiles::") and not env.get("HUNIN_BROWSER_RECORDING"):
            env["HUNIN_BROWSER_RECORDING"] = capture(
                root / "preview", FIXTURES / "preview/browser-preview.html"
            )
        elif name.startswith("scope::actual_") and not env.get("HUNIN_BROWSER_SCOPE_RECORDING"):
            env["HUNIN_BROWSER_SCOPE_RECORDING"] = capture(
                root / "scope", FIXTURES / "scope/browser-scope.html"
            )
            env["HUNIN_BROWSER_SCOPE_REPORT"] = str(root / "scope/browser-report.json")
        elif name.startswith("scope::terminated_") and not env.get(
            "HUNIN_BROWSER_TERMINATED_WORKER_RECORDING"
        ):
            env["HUNIN_BROWSER_TERMINATED_WORKER_RECORDING"] = capture(
                root / "terminated", FIXTURES / "scope/browser-scope.html", "scope/driver.cjs"
            )
        elif name.startswith("mapping::") and not env.get("HUNIN_BROWSER_MAPPING_RECORDING"):
            prepare_mapping(root)


def prepare_mapping(root):
    source = root / "browser-assets.ts"
    shutil.copyfile(FIXTURES / "assets" / source.name, source)
    subprocess.run(
        [
            os.environ["HUNIN_TSC"],
            "--target",
            "ES2022",
            "--module",
            "preserve",
            "--moduleDetection",
            "legacy",
            "--sourceMap",
            "--inlineSources",
            source,
        ],
        cwd=root,
        timeout=60,
        check=True,
    )
    page = root / "browser-assets.html"
    page.write_text(
        '<!doctype html><meta charset="utf-8"><script src="browser-assets.js"></script>'
    )
    inputs, outputs = root / "images", root / "out"
    inputs.mkdir()
    outputs.mkdir()
    pixels = bytes(range(256)) * 48
    (inputs / "test.ppm").write_bytes(b"P6\n64 64\n255\n" + pixels)
    os.environ["HUNIN_BROWSER_MAPPING_RECORDING"] = capture(
        root / "mapping",
        page,
        "assets/driver.cjs",
        PREVIEW_INPUT=str(inputs),
        PREVIEW_OUTPUT=str(outputs),
    )
    os.environ["HUNIN_BROWSER_GENERATED"] = str(source.with_suffix(".js"))
    os.environ["HUNIN_BROWSER_MAP"] = str(source.with_suffix(".js.map"))
