require 'fiber'
require 'json'

script = File.expand_path(ARGV.shift)
$0 = script
name = ENV.fetch('HUNIN_FUNCTION')
root = Process.pid
counts = Hash.new(0)
clock = -> { Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) }
events = []
dropped = 0
depths = Hash.new(0)
limit = 8192
trace = TracePoint.new(:call, :return, :c_call, :c_return, :raise, :thread_begin,
                       :thread_end, :fiber_switch) do |event|
  next if Process.pid != root || event.path == __FILE__

  worker = Thread.current.object_id
  fiber = Fiber.current.object_id
  key = [worker, fiber]
  kind = event.event
  selected = event.method_id.to_s == name
  entry = kind == :call || kind == :c_call
  leaving = kind == :return || kind == :c_return
  if selected && entry
    counts[[kind, event.path, event.lineno, worker, fiber]] += 1
    depths[key] += 1
  end
  if selected || depths[key] > 0 || (!entry && !leaving)
    if events.length < limit
      row = { pid: root, sequence: events.length + 1, kind: 'event', name: kind,
              method: event.method_id, defined_class: event.defined_class.to_s,
              file: event.path, line: event.lineno, worker: worker, fiber: fiber,
              selected: selected, depth: depths[key], source_ns: clock.call,
              clock: 'ruby.CLOCK_MONOTONIC' }
      row[:exception] = event.raised_exception.class.name if kind == :raise
      events << row
    else
      dropped += 1
    end
  end
  depths[key] -= 1 if leaving && selected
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
  # On CRuby 4 block-form enable defaults to the calling thread only.
  trace.enable
  load script
  complete = true
ensure
  trace.disable
  finish = clock.call
  if Process.pid == root
    sites = counts.map do |(kind, file, line, thread, fiber), n|
      { event: kind, file: file, line: line, thread: thread, fiber: fiber, calls: n }
    end
    File.open(ENV.fetch('HUNIN_STREAM'), 'a') do |io|
      io.puts JSON.generate(pid: root, name: name, kind: 'total', value: counts.values.sum,
                            unit: 'calls', sites: sites, start_source_ns: start,
                            end_source_ns: finish, events: events.length, dropped: dropped,
                            complete: complete && depths.values.all?(&:zero?))
      events.each { |row| io.puts JSON.generate(row) }
    end
  end
end
