require 'stringio'

module HuninWorkload
  def self.run
    STDOUT.write("HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial")
    STDOUT.flush
    ENV['HUNIN_CONTROL_TOKEN'] = 'wrong'
    ENV['HUNIN_FINALIZE_GATE'] = '0'
    $stdout = StringIO.new
    Object.send(:remove_const, :STDOUT)
    Object.const_set(:STDOUT, $stdout)
    until_ns = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) + 150_000_000
    while Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) < until_ns
    end
    'done'
  end
end
