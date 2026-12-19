# development

follow [architecture and boundaries](architecture.md) when designing or changing code.

keep changes within the task and preserve unrelated work. add or update meaningful tests when changed behavior needs coverage.

choose verification based on the affected behavior and its callers. start with focused tests and checks for the changed package. broaden checks when shared contracts, dependencies, workspace configuration, or behavior across packages are affected, or when the impact is unclear. documentation-only changes usually need source and link checks.

run workspace checks from the repository root when the change warrants them:

```sh
cargo build --workspace --locked
python3 scripts/test.py default
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

the default suite uses cargo-nextest, cargo doctests and node. `python3 scripts/test.py list` shows the host's opt-in tests by suite. run a suite with its name, or select one case with `python3 scripts/test.py sdk --exact compiled::rust`. child entries are private to their parent tests. a missing selection or an unassigned ignored test fails the command.

on push, [check selection](../.github/scripts/checks.py) runs the default checks on all platforms unless every changed path has a narrower rule. keep those rules aligned with rust's `cfg` gates. use the manual tests workflow to provision a runner for a selected suite and platform.

locally, the runner looks for installed tools on `PATH` and accepts explicit `HUNIN_*` paths. the browser suite captures missing recordings with headless chromium. safari runs separately on macos. the benchmark suite runs serially in release mode and prints a new report directory for each run.

for runtime helpers, run the checks for the languages you changed. `gofmt -l` should print no paths.

```sh
deno fmt --no-config --single-quote --line-width 100 --check 'runtimes/helpers/**/*.cjs' 'runtimes/helpers/**/*.mjs' 'runtimes/tests/node/*.cjs' 'runtimes/tests/fixtures/control/*.cjs'
deno lint --no-config runtimes/helpers runtimes/sdk 'runtimes/tests/node/*.cjs' runtimes/tests/fixtures/control
node --test runtimes/tests/node/*.cjs
gofmt -l $(git ls-files '*.go')
ruff check --no-cache --isolated --select E4,E7,E9,F runtimes app/tests/fixtures scripts .github/scripts
ruff format --no-cache --isolated --line-length 100 --check runtimes/helpers runtimes/tests/fixtures runtimes/sdk/python/sample.py app/tests/fixtures scripts .github/scripts
```

sdk bundle bytes contribute to workspace identity. review changes to bundled files separately from helper formatting. preserve source locations in fixtures used for attribution tests.

fix failures introduced by the change. report what was checked and any relevant gaps.
