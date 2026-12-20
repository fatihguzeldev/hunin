require_relative "hunin"
def gate(label, expected)
  STDOUT.puts("#{label} #{ENV.fetch('HUNIN_CONTROL_TOKEN')}")
  STDOUT.flush
  raise "invalid work gate" unless STDIN.gets&.strip == expected
end
if ENV["HUNIN_STACK_SAMPLING"] == "1"
  require_relative "sample"
  sampler = HuninWallSampler.new
end
gate("HUNIN_READY", "HUNIN_GO")
require_relative 'hunin-project' if ARGV.last == '--project'
load ARGV.fetch(0)
if sampler
  report = sampler.invoke do
    h = Hunin.new
    h.finish(run(h))
  end
  sampler.export
else
  h = Hunin.new
  report = h.finish(run(h))
end
File.open(ENV.fetch("HUNIN_SDK_REPORT"), "wx", 0600) { |file| file.write(JSON.generate(report)) }
gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
