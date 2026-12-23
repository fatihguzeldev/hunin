require 'json'
module Hunin
  @lock = Mutex.new
  @seq = 0

  def self.observe(kind, name, value = nil, unit = '', operation = '')
    path = ENV['HUNIN_SDK']
    return unless path

    @lock.synchronize do
      @seq += 1
      row = { kind: kind, name: name, value: value, unit: unit, operation: operation,
              pid: Process.pid, worker: Thread.current.object_id.to_s,
              sequence: @seq, unix_ns: Process.clock_gettime(Process::CLOCK_REALTIME, :nanosecond) }
      File.open(path, 'a') { |io| io.puts JSON.generate(row) }
    end
  end
end
