require "json"

def step(value)
  (33 * value + 17) & 65535
end

def run(h)
  checksum = 11
  start = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
  STEPS.times do
    checksum = step(checksum)
    # dense: h.counter("steps")
  end
  # once: h.counter("steps", STEPS)
  elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - start
  {checksum: checksum, work_ns: elapsed}
end

# plain: puts JSON.generate(run(nil))
# local: require_relative "hunin"
# local: recorder = Hunin.new
# local: puts JSON.generate(recorder.finish(run(recorder)))
