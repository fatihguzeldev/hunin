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
load ARGV.fetch(0)
h = Hunin.new
report = h.finish(sampler ? sampler.invoke { run(h) } : run(h))
sampler&.export
File.open(ENV.fetch("HUNIN_SDK_REPORT"), "wx", 0600) { |file| file.write(JSON.generate(report)) }
gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
