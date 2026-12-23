"""Fixed JS work shared by runtime and browser cost controls."""

from matrix import build_probe, cli

COUNT = 3200 * 65536 + 1777
LOOP = """
function measured() {
  let i = 0, x = 7;
  for (; i < COUNT; i++) x = (33*x + 17) & 65535;
  return [i, x];
}
""".replace("COUNT", str(COUNT))

WITNESS = """
import { appendFileSync } from 'node:fs';
import process from 'node:process';
appendFileSync("work.log", process.pid+"\\n");
await new Promise(done => setTimeout(done, 10));
const started = process.hrtime.bigint();
const [count, result] = measured();
const elapsed = process.hrtime.bigint() - started;
appendFileSync("work.log", count+" "+result+" "+elapsed+"\\n");
"""


def build(root, runtime):
    guide = cli(root, "sdk", language=runtime)
    files = guide["files"]
    files["probe.mjs"] = files["probe.mjs"].replace("let checksum", LOOP + WITNESS + "let checksum")
    if runtime == "deno":
        guide["plan"]["argv"].insert(-1, "--allow-sys=inspector")
    plan, details = build_probe(root, runtime, guide)
    return plan, details, COUNT
