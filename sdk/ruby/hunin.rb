require 'json'
require 'securerandom'
module Hunin
  @lock = Mutex.new
  def self.observe(kind, name, value = nil, unit = '', operation = '', fields: nil, links: nil, task: nil)
    path = ENV['HUNIN_SDK']
    return unless path

    @lock.synchronize do
      writer = Thread.current.thread_variable_get(:hunin_writer)
      unless writer
        writer = { producer: SecureRandom.uuid, sequence: 0 }
        Thread.current.thread_variable_set(:hunin_writer, writer)
      end
      writer[:sequence] += 1
      row = { kind: kind, name: name, value: value, unit: unit, operation: operation,
              pid: Process.pid, worker: Thread.current.object_id.to_s,
              source_ns: Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond),
              clock: 'CLOCK_MONOTONIC', unix_ns: Process.clock_gettime(Process::CLOCK_REALTIME, :nanosecond) }
      row.merge!(writer)
      row[:fields] = fields unless fields.nil?
      row[:links] = links unless links.nil?
      row[:task] = task unless task.nil?
      File.open(path, 'a') { |io| io.puts JSON.generate(row) }
    end
  end
end
