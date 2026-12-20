pub(super) struct Signal {
    pub need: &'static str,
    pub source: &'static str,
    pub unit: &'static str,
    pub basis: &'static str,
    pub groups: &'static [&'static str],
    pub limit: &'static str,
}

const fn signal(
    need: &'static str,
    source: &'static str,
    unit: &'static str,
    limit: &'static str,
) -> Signal {
    Signal {
        need,
        source,
        unit,
        basis: "",
        groups: &[],
        limit,
    }
}

const fn profile(
    source: &'static str,
    unit: &'static str,
    basis: &'static str,
    groups: &'static [&'static str],
    limit: &'static str,
) -> Signal {
    Signal {
        need: "profile",
        source,
        unit,
        basis,
        groups,
        limit,
    }
}

const FUNCTIONS: &[&str] = &["function", "stack", "location"];

const PROCESS: &[Signal] = &[
    signal(
        "snapshot",
        "platform.process_resources",
        "bytes",
        "resident memory observed in an acquisition window, excluding children",
    ),
    signal(
        "delta",
        "platform.process_resources",
        "ns",
        "same process instance, user and system CPU, excluding children",
    ),
];
const TIMER: Signal = signal(
    "elapsed",
    "launch.timer",
    "ns",
    "workload interval, or the native command interval. inspect elapsed_scope before comparison",
);
const V8: Signal = profile(
    "v8.sample",
    "samples",
    "cpu_samples",
    FUNCTIONS,
    "runtime frames, unresolved locations and short calls may affect samples",
);
const WALL: Signal = profile(
    "wall.stack",
    "observations",
    "wall_samples",
    FUNCTIONS,
    "includes sleeping threads",
);
const fn http(need: &'static str) -> Signal {
    signal(
        need,
        "node.http.request",
        "ms",
        "requires prepared request instrumentation. pg and ioredis dispatches within one request, overlapping times unresolved. inspect dropped calls and missing completions",
    )
}
const fn calls(basis: &'static str, unit: &'static str) -> Signal {
    profile(
        "python.cprofile-function",
        unit,
        basis,
        &["function"],
        "thread coverage unknown, no per-call timeline",
    )
}
const fn costs(basis: &'static str, unit: &'static str) -> Signal {
    profile(
        "xdebug.cost",
        unit,
        basis,
        &["function", "location"],
        "exclusive costs, Xdebug instrumentation changes timing",
    )
}

const NODE: &[Signal] = &[http("events"), http("intervals"), V8];
const JS: &[Signal] = &[V8];
const PYTHON: &[Signal] = &[WALL, calls("elapsed", "seconds"), calls("calls", "calls")];
const RUBY: &[Signal] = &[
    WALL,
    signal(
        "events",
        "ruby.event",
        "events",
        "TracePoint callback order, buffered VM events only",
    ),
];
const PHP: &[Signal] = &[
    costs("elapsed", "10ns"),
    costs("allocations", "bytes"),
    signal(
        "exact_count",
        "php.monitor",
        "count",
        "one case-sensitive monitored function during run(h), requires successful completion and no loss",
    ),
];
const JAVA: &[Signal] = &[profile(
    "jfr.sample",
    "samples",
    "cpu_samples",
    FUNCTIONS,
    "inspect truncation before attributing samples",
)];
const DOTNET: &[Signal] = &[
    signal(
        "events",
        "eventpipe.event",
        "events",
        "raw eventpipe events include setup and teardown. use during_work to restrict the interval",
    ),
    profile(
        "eventpipe.stack",
        "samples",
        "thread_samples",
        FUNCTIONS,
        "sampleprofiler stacks during work, no scheduler-confirmed cpu ownership",
    ),
];
const GO: &[Signal] = &[profile(
    "pprof.sample",
    "samples",
    "cpu_samples",
    FUNCTIONS,
    "confirm actual sample type and weights",
)];
const NATIVE: &[Signal] = &[profile(
    "native.sample",
    "samples",
    "cpu_samples",
    FUNCTIONS,
    "platform permissions and symbol mapping required",
)];

pub(super) fn signals(mode: &str, runtime: Option<&str>) -> impl Iterator<Item = &'static Signal> {
    let process = match mode {
        "launch" | "observe" | "attach" => PROCESS,
        _ => &[],
    };
    let launch = mode == "launch";
    let runtime = match runtime.filter(|_| launch) {
        Some("node") => NODE,
        Some("deno" | "bun") => JS,
        Some("python" | "pypy") => PYTHON,
        Some("ruby") => RUBY,
        Some("php") => PHP,
        Some("java") => JAVA,
        Some("dotnet") => DOTNET,
        Some("go") => GO,
        Some("native" | "c" | "cpp" | "rust") => NATIVE,
        _ => &[],
    };
    process
        .iter()
        .chain(launch.then_some(&TIMER))
        .chain(runtime)
}
