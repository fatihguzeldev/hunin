# observer cost

run from the workspace root on a quiet host. each case starts disposable release servers over stdio. no user project or running server is needed. the session cases compile the bundled rust probe with `rustc`.

```sh
out=$(mktemp -d)
echo "$out"
observer_case() {
  HUNIN_BENCH_OUTPUT="$out/$1.jsonl" cargo test --locked --release \
    -p hunin-app --test observer_cost -- --ignored --exact "$2"
}

observer_case idle idle
HUNIN_BENCH_ITERATIONS=512 observer_case repeat session::repeated_captures
observer_case pairs session::concurrent_captures

HUNIN_BENCH_RUNTIME=node HUNIN_BENCH_EXECUTABLE="$(command -v node)" \
  observer_case node workload::observer_effect
```

use a fresh output name for each run. set the runtime to `node`, `bun`, `deno`, `python` (cpython or pypy), `ruby` or `php` and provide the absolute path to its executable. each jsonl starts with build identity. require a final `{"complete":true}` and exclude rows with `warmup: true` from summaries. keep incomplete runs for debugging.

- `idle` samples the server before and after five one-second windows. a zero cpu delta is bounded by clock resolution.
- `repeat` checks the first result after each capture and after restart. the default is 32 measured captures. file lengths include reusable sqlite files. memory readings are point samples with platform-specific definitions.
- `pairs` alternates shared and separate project stores. compare the slower of the two clients within each pair, matching by iteration. this measures contention across the whole request path.
- `observer_effect` rotates order within blocks. every invocation starts a fresh target and checks its checksum. `plain` and `repeat` run identical work without the sdk. `sdk` and `capture` update one counter after the loop, locally and through the full server path respectively. their `_dense` variants update it every step and must return the same total. `empty` captures without counter calls. `profile` also requires retained runtime records on node and cpython.

compare `work_ns` within the same runtime and block. check the plain repeat spread before interpreting small differences. `rpc_ns` covers prepare and measure as seen by the caller. it includes launch and persistence. `server_cpu_ns` covers only the sidecar. `capture_ns`, `target_cpu_ns` and `probe_ns` come from the capture and recorder. these intervals overlap. use a separate run for external profiling.

the [native collector suite](../../../platforms/tests/overhead.rs) exercises c, c++ and rust with the platform toolchain. it writes its own results and checks fixed image outputs.

```sh
HUNIN_NATIVE_BENCH_OUTPUT="$out/native" cargo test --locked --release \
  -p hunin-platforms --test overhead -- --ignored --exact \
  native_observation_overhead_preserves_fixed_outputs
```
