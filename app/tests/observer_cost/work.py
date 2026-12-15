import json
from time import perf_counter_ns


def step(value):
    return (33 * value + 17) & 65535


def run(h):
    checksum = 11
    start = perf_counter_ns()
    for _ in range(STEPS):
        checksum = step(checksum)
        # dense: h.counter("steps")
    # once: h.counter("steps", STEPS)
    return dict(checksum=checksum, work_ns=perf_counter_ns() - start)


# plain: print(json.dumps(run(None)))
# local: from hunin import Hunin
# local: recorder = Hunin()
# local: print(json.dumps(recorder.finish(run(recorder))))
