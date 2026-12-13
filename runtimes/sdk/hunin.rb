require "json"

class Hunin
  def initialize
    @events = []
    @counters = {}
    @dropped = 0
    @start = now
  end

  def measure(name, value, unit = "1")
    add("measure", name, value, unit)
  end

  def counter(name, delta = 1)
    raise TypeError unless delta.is_a?(Integer)
    if (row = @counters[name])
      row[2] += delta
    elsif (row = add("counter", name, delta, "count"))
      @counters[name] = row
    end
  end

  def mark(name)
    add("mark", name, now - @start, "ns")
  end

  def span(name)
    start = now
    begin
      yield
    ensure
      add("span", name, now - start, "ns")
    end
  end

  def finish(output)
    {version: 1, duration_ns: now - @start, events: @events, dropped: @dropped, output: output}
  end

  private

  def add(kind, name, value, unit)
    if @events.length >= 1024
      @dropped += 1
      return
    end
    @events << [kind, name.dup.freeze, value, unit.dup.freeze]
    @events.last
  end

  def now
    Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
  end
end
