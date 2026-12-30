"""Exercise the published tutorial commands in disposable shops without binding a port."""
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile


def run(directory, args, **expected):
    if "--json" not in args:
        args = [*args, "--json"]
    print("baskrel", *args, flush=True)
    result = subprocess.run(["baskrel", *args], cwd=directory, stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise SystemExit(result.stdout or f"CLI exited with {result.returncode}")
    report = json.loads(result.stdout)
    for key, value in expected.items():
        if report.get(key) != value:
            raise SystemExit(f"Expected {key}={value}, got {report}")
    return report


def commands(page):
    # Only pass CLI arguments to the executable. Never run Markdown through a shell.
    blocks = re.findall(r"^```sh\n(.*?)^```", page, re.M | re.S)
    return [shlex.split(line)[1:] for block in blocks for line in block.splitlines()
            if line.startswith(("baskrel new ", "baskrel doctor", "baskrel import "))]


tutorials = Path("docs/pages/tutorials")
with tempfile.TemporaryDirectory() as work:
    root = Path(work)
    os.environ.setdefault("CARGO_TARGET_DIR", str(root / "target"))
    create, = commands(Path("README.md").read_text())
    run(root, create, products=0, checkout="no_stock")

    for guide in (Path("docs/getting-started.md"), tutorials / "pickup.md"):
        directory = root / guide.stem
        directory.mkdir()
        create, doctor = commands(guide.read_text())
        demo = run(directory, create, products=18)
        run(demo["path"], doctor, products=18, checkout="passed")

    page = (tutorials / "import.md").read_text()
    csv, = re.findall(r"<<'CSV'\n(.*?)^CSV$", page, re.M | re.S)
    (root / "stock.csv").write_text(csv)
    create, preview, select, doctor = commands(page)
    shop = run(root, create, products=0, checkout="no_stock")["path"]
    run(shop, preview, rows=3, products=2, dry_run=True)
    run(shop, doctor, products=0, checkout="no_stock")
    run(shop, select, products=2)
    run(shop, doctor, products=2, checkout="passed")
