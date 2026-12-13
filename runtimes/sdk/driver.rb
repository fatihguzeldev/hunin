require_relative "hunin"
def gate(label, expected)
  STDOUT.puts("#{label} #{ENV.fetch('HUNIN_CONTROL_TOKEN')}")
  STDOUT.flush
  raise "invalid work gate" unless STDIN.gets&.strip == expected
end
gate("HUNIN_READY", "HUNIN_GO")
load ARGV.fetch(0)
h = Hunin.new
report = h.finish(run(h))
File.open(ENV.fetch("HUNIN_SDK_REPORT"), "wx", 0600) { |file| file.write(JSON.generate(report)) }
gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
