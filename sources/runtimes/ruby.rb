require "fiber"
require 'json'
script = File.expand_path(ARGV.shift)
$0 = script
name = ENV.fetch('HUNIN_FUNCTION')
counts = Hash.new(0)
clock = -> { Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) }
trace = TracePoint.new(:call, :c_call) do |event|
  if event.method_id.to_s == name
    counts[[event.event, event.path, event.lineno, Thread.current.object_id, Fiber.current.object_id]] += 1
  end
end
ready, release = ENV.fetch('HUNIN_READY'), ENV.fetch('HUNIN_GO')
deadline = clock.call + Integer(ENV.fetch('HUNIN_PREPARATION_MS')) * 1_000_000
raise 'stale recording gate' if File.exist?(release)
File.open(ready, 'wx') { |io| io.write(RUBY_DESCRIPTION) }
until File.exist?(release) && File.read(release) == 'release'
  raise 'recording gate expired' if clock.call >= deadline || !File.exist?(ready)
  sleep 0.001
end
complete = false
begin
  start = clock.call
  trace.enable { load script }
  complete = true
ensure
  finish = clock.call
  sites = counts.map do |(kind, file, line, thread, fiber), n|
    { event: kind, file: file, line: line, thread: thread, fiber: fiber, calls: n }
  end
  File.open(ENV.fetch('HUNIN_STREAM'), 'a') do |io|
    io.puts JSON.generate(pid: Process.pid, name: name, kind: 'total', value: counts.values.sum,
                          unit: 'calls', sites: sites, start_source_ns: start,
                          end_source_ns: finish, complete: complete)
  end
end
