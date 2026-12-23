require 'fiber'
require 'json'

script = File.expand_path(ARGV.shift)
$0 = script
name = ENV.fetch('HUNIN_FUNCTION')
root = Process.pid
clock = -> { Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) }
native_tid = ->(thread) { thread.native_thread_id if thread.respond_to?(:native_thread_id) }
deadline = clock.call + Integer(ENV.fetch('HUNIN_PREPARATION_MS')) * 1_000_000
gate = lambda do |message = RUBY_DESCRIPTION|
  ready, release = ENV.fetch('HUNIN_READY'), ENV.fetch('HUNIN_GO')
  raise 'stale recording gate' if File.exist?(release)
  File.open(ready, 'wx') { |io| io.write(message) }
  loop do
    raise 'recording gate expired' if clock.call >= deadline || !File.exist?(ready)
    break if File.exist?(release) && File.read(release) == 'release'
    sleep 0.001
  end
end
unavailable = lambda do |source, reason|
  raise reason unless ENV['HUNIN_OPTIONAL'] == source
  gate.call("!#{source} #{reason}\n")
  load script
  exit
end

if name.empty?
  unless Thread.current.respond_to?(:backtrace_locations)
    unavailable.call('ruby.wall', 'thread snapshots unavailable')
  end
  released = Queue.new
  mutex = Mutex.new
  wake = ConditionVariable.new
  period = Integer(ENV.fetch('HUNIN_INTERVAL_MS')) / 1000.0
  finished = complete = clean_stop = false
  emitted = dropped = bytes = 0
  failure = nil
  File.open(ENV.fetch('HUNIN_STREAM'), 'a') do |io|
    io.sync = true
    sample = proc do
      released.pop
      loop do
        break if mutex.synchronize do
          wake.wait(mutex, period) unless finished
          finished
        end
        Thread.list.each do |thread|
          next if thread == Thread.current
          stamp = clock.call
          frames = thread.backtrace_locations(0, 513)
          if !frames || frames.empty?
            dropped += 1
            next
          end
          path = frames.take(512).reverse.map do |entry|
            { name: entry.base_label, label: entry.label, file: entry.path, line: entry.lineno }
          end
          line = JSON.generate(pid: root, name: 'wall', kind: 'sample', value: 1, unit: 'count',
                                worker: thread.object_id, native_tid: native_tid.call(thread),
                                stack: path, stack_order: 'root_to_leaf', truncated: frames.length > 512,
                                sequence: emitted + 1, source_ns: stamp, clock: 'ruby.CLOCK_MONOTONIC')
          bytes += line.bytesize + 1
          if bytes > 15 * 1024 * 1024
            dropped += 1
            failure = 'Ruby wall sample byte limit'
            break
          end
          io.puts line
          emitted += 1
        end
        break if failure
      end
      clean_stop = finished
    rescue StandardError => e
      failure = e.class.name
    end
    begin
      sampler = Thread.new(&sample)
    rescue ThreadError
      unavailable.call('ruby.wall', 'sampling thread unavailable')
    end
    gate.call
    released << true
    begin
      load script
      complete = true
    ensure
      if Process.pid == root
        mutex.synchronize do
          finished = true
          wake.signal
        end
        sampler.join
        io.puts JSON.generate(pid: root, name: 'wall_end', kind: 'event', samples: emitted,
                              sequence: emitted + 1, source_ns: clock.call, clock: 'ruby.CLOCK_MONOTONIC',
                              dropped: dropped, error: failure, complete: complete && clean_stop && !failure && emitted.positive?)
      end
    end
  end
  return
end

counts = Hash.new(0)
events = []
dropped = omitted = 0
depths = Hash.new(0)
limit = 8192
measuring = false
trace = TracePoint.new(:call, :return, :c_call, :c_return, :raise, :thread_begin,
                       :thread_end, :fiber_switch) do |event|
  next if !measuring || Process.pid != root || event.path == __FILE__

  worker = Thread.current.object_id
  fiber = Fiber.current.object_id
  key = [worker, fiber]
  kind = event.event
  selected = event.method_id.to_s == name
  entry = kind == :call || kind == :c_call
  leaving = kind == :return || kind == :c_return
  if selected && entry
    site = [kind, event.path, event.lineno, worker, fiber]
    if counts.length < limit || counts.key?(site)
      counts[site] += 1
    else
      omitted += 1
    end
    depths[key] += 1
  end
  if selected || depths[key] > 0 || (!entry && !leaving)
    if events.length < limit
      row = { pid: root, sequence: events.length + 1, kind: 'event', name: kind,
              method: event.method_id, defined_class: event.defined_class.to_s,
              file: event.path, line: event.lineno, worker: worker, fiber: fiber,
              selected: selected, native_tid: native_tid.call(Thread.current),
              depth: depths[key], source_ns: clock.call,
              clock: 'ruby.CLOCK_MONOTONIC' }
      row[:exception] = event.raised_exception.class.name if kind == :raise
      events << row
    else
      dropped += 1
    end
  end
  if leaving && selected
    depths[key] -= 1
    depths.delete(key) if depths[key].zero?
  end
end
begin
  # On CRuby 4 block-form enable defaults to the calling thread only.
  trace.enable
  raise 'inactive TracePoint' unless trace.enabled?
rescue StandardError
  trace.disable if trace.enabled?
  unavailable.call('ruby.calls', 'TracePoint unavailable')
end
gate.call
complete = false
begin
  start = clock.call
  measuring = true
  load script
  complete = true
ensure
  measuring = false
  active = trace.enabled?
  trace.disable
  finish = clock.call
  if Process.pid == root
    complete &&= active && depths.empty?
    sites = counts.map do |(kind, file, line, thread, fiber), n|
      { event: kind, file: file, line: line, thread: thread, fiber: fiber, calls: n }
    end
    File.open(ENV.fetch('HUNIN_STREAM'), 'a') do |io|
      io.puts JSON.generate(pid: root, name: name, kind: 'total', value: counts.values.sum + omitted,
                            calls_without_location: omitted,
                            unit: 'calls', sites: sites, start_source_ns: start,
                            end_source_ns: finish, events: events.length, dropped: dropped,
                            trace_active_at_close: active, events_complete: complete && dropped.zero?,
                            complete: complete)
      events.each { |row| io.puts JSON.generate(row) }
    end
  end
end
