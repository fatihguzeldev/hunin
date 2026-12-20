require 'json'
require 'fiber'

control_token = ENV.fetch('HUNIN_CONTROL_TOKEN')
finalize_gate = ENV['HUNIN_FINALIZE_GATE'] == '1'
control_write, control_flush, control_read = STDOUT.method(:write), STDOUT.method(:flush), STDIN.method(:gets)
control_line = ->(name) do
  control_write.call(name + " " + control_token + "\n")
  control_flush.call
end

control_line.call('HUNIN_STARTED') if ENV['HUNIN_CONTROL_PROTOCOL'] == 'nonce-start-lines'
workload, profile_path, report_path = ARGV
raise 'expected CRuby' unless RUBY_ENGINE == 'ruby'
sdk_probe = ARGV[3] == '--sdk-v1'
require_relative 'hunin' if sdk_probe
unless [workload, profile_path, report_path].all? { |p| p && File.absolute_path?(p) }
  raise 'helper paths must be absolute'
end

stream = File.open(profile_path, 'wx')
stream.write('{"events":[')
block = +''
lock = Mutex.new
threads = ObjectSpace::WeakMap.new
fibers = ObjectSpace::WeakMap.new
next_thread = next_fiber = 0
first = true
lost = 0
helper = File.expand_path(__FILE__)
workload_file = File.expand_path(workload)
selected = [:call, :return, :raise, :thread_begin, :thread_end, :fiber_switch]
trace = TracePoint.new(*selected) do |point|
  path = point.path
  # simple vm labels cannot name the helper. resolve relative aliases after each chdir.
  unless path == workload_file || path&.match?(/\A<internal:\w+>\z/)
    next if File.expand_path(path || '') == helper
  end
  lock.synchronize do
    thread = Thread.current
    fiber = Fiber.current
    threads[thread] ||= (next_thread += 1)
    fibers[fiber] ||= (next_fiber += 1)
    event = {
      'event' => point.event.to_s,
      'timestamp_ns' => Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond),
      'thread' => threads[thread], 'fiber' => fibers[fiber],
      'file' => path, 'line' => point.lineno,
      'method' => point.method_id && point.method_id.to_s,
    }
    block << ',' unless first
    first = false
    block << JSON.generate(event)
    if block.bytesize >= 256 * 1024
      stream.write(block)
      block.clear
    end
  end
end

output = nil
application_error = nil
outcome = 'stopped_before_work'
work_start_ns = nil
work_end_ns = nil
control_line.call('HUNIN_READY')
command = control_read.call
begin
  if command == "HUNIN_GO\n"
    require_relative 'hunin-project' if ARGV.last == '--project'
    if sdk_probe
      load workload
      recorder = Hunin.new
    end
    trace.enable(target_thread: nil) do
      work_start_ns = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
      begin
        if sdk_probe
          output = run(recorder)
        else
          load workload
          output = HuninWorkload.run
        end
      ensure
        work_end_ns = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
      end
    end
    output = recorder.finish(output) if sdk_probe
    outcome = 'completed'
  elsif command && command != "HUNIN_STOP\n"
    raise 'invalid prepared-work gate command'
  end
rescue Exception => error
  application_error = "#{error.class}: #{error.message}"
  outcome = 'application_failed'
end

begin
  stream.write(block)
  stream.write('],')
  stream.write(JSON.generate({
    'runtime' => RUBY_ENGINE, 'version' => RUBY_VERSION, 'pid' => Process.pid,
    'clock' => 'Process::CLOCK_MONOTONIC nanoseconds',
    'event_set' => selected.map(&:to_s), 'lost_events' => lost,
    'coverage' => 'ruby method/exception/thread/fiber events; blocks and native C calls excluded',
  })[1..])
  stream.flush
  stream.fsync
ensure
  stream.close
end
File.open(report_path, 'wx') do |stream|
  stream.write(JSON.generate({'outcome' => outcome, 'output' => output, 'application_error' => application_error,
    'work_start_ns' => work_start_ns, 'work_end_ns' => work_end_ns, 'helper_clock' => 'Process::CLOCK_MONOTONIC nanoseconds'}))
  stream.flush
  stream.fsync
end
if finalize_gate
  control_line.call('HUNIN_WORK_COMPLETE')
  finish = control_read.call
  raise 'invalid finalize gate command' if finish && !["HUNIN_EXIT\n", "HUNIN_STOP\n"].include?(finish)
end
exit(application_error ? 1 : 0)
