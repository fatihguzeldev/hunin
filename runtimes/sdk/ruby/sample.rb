# Wall-clock observations across interpreter threads, including blocked work.
require "json"

unless RUBY_ENGINE == "ruby" && ENV.fetch("HUNIN_STACK_RUNTIME") == "ruby"
  raise "selected Ruby runtime does not match wall sampler"
end

class HuninWallSampler
  def initialize
    unless Queue.instance_method(:pop).parameters.include?([:key, :timeout])
      raise "wall sampling requires Queue#pop with timeout"
    end
    @report = ENV.fetch("HUNIN_STACK_REPORT")
    @stacks = {}
    # Allow for the outer document and for the final count on every row.
    @remaining = 4 * 1024 * 1024 - 256
    @ticks = @lost = @truncated = 0
  end

  def invoke
    ready = Queue.new
    stop = Queue.new
    worker = Thread.new do
      ready << true
      until stop.pop(timeout: 0.010)
        @ticks += 1
        Thread.list.each do |thread|
          next if thread == Thread.current
          begin
            observe(thread.backtrace_locations(0, 33))
          rescue StandardError
            @lost += 1
          end
        end
      end
    end
    begin
      ready.pop
      yield
    ensure
      stop << true
      worker.join
    end
  end

  def export
    report = {runtime: "ruby", ticks: @ticks, lost: @lost, truncated: @truncated, stacks: @stacks.values}
    File.open(@report, "wx", 0600) { |file| file.write(JSON.generate(report)) }
  end

  private

  def observe(locations)
    locations = locations&.take_while { |loc| loc.path != __FILE__ }
    if !locations || locations.empty?
      @lost += 1
      return
    end
    frames = locations.take(32).map do |loc|
      {function: loc.base_label.encode("UTF-8"), file: loc.path.encode("UTF-8"), line: loc.lineno}
    end
    unless @stacks.key?(frames)
      if @stacks.length >= 4096 || frames.any? { |f|
        !f[:line].positive? || [f[:function], f[:file]].any? { |s| !s.bytesize.between?(1, 4096) }
      }
        @lost += 1
        return
      end
      size = JSON.generate(frames).bytesize + 64
      if size > @remaining
        @lost += 1
        return
      end
      @remaining -= size
      @stacks[frames] = {count: 0, frames: frames}
    end
    @stacks[frames][:count] += 1
    @truncated += 1 if locations.length > 32
  end
end
