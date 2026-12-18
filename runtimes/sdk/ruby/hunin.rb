require "json"

class Hunin
  def initialize
    @events = []
    @counters = {}
    @dropped = 0
    @status, @many, @rows = {}, {}, []
    @remaining = 960 * 1024
    ENV.fetch("HUNIN_RECORDS", "").split("\n").each do |line|
      @status[line[1..-1]] = { retained: 0, dropped: 0, complete: false }
      @many[line[1..-1]] = line[0] == "+"
    end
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

  def record(name, payload)
    return false if @finished || @invalid
    s = @status[name] if name.instance_of?(String)
    return invalid unless s && !s[:complete] && (@many[name] || s[:dropped].zero?) && payload.instance_of?(Hash)
    @budget = 65536
    data = snapshot(payload, 1)
    size = 65536 - @budget + JSON.generate(name).bytesize + 4
    if @rows.size == 256 || size > @remaining
      s[:dropped] += 1
      return false
    end
    @remaining -= size
    @rows << [name.dup, data]
    s[:retained] += 1
    s[:complete] = !@many[name]
    true
  rescue ArgumentError, JSON::GeneratorError, EncodingError
    invalid
  end

  def complete(name)
    return false if @finished || @invalid
    return invalid unless name.instance_of?(String) && @many[name] && !@status[name][:complete]
    @status[name][:complete] = true
  end

  def finish(output)
    report = {version: 1, duration_ns: now - @start, events: @events, dropped: @dropped, output: output}
    @finished = true
    report[:custom] = {rows: @rows, status: @status} unless @status.empty?
    report[:custom] = nil if @invalid
    report
  end

  private

  def invalid
    @invalid = true
    false
  end

  def charge(n)
    @budget -= n
    raise ArgumentError if @budget < 0
  end

  def snapshot(value, depth)
    if value.instance_of?(Hash) || value.instance_of?(Array)
      raise ArgumentError if depth > 8
      charge(2 + [value.size - 1, 0].max)
      return value.map { |x| snapshot(x, depth + 1) } if value.instance_of?(Array)
      return value.each_with_object({}) do |(k, v), copy|
        raise ArgumentError unless k.instance_of?(String)
        charge(1)
        key = snapshot(k, depth)
        raise ArgumentError if copy.key?(key)
        copy[key] = snapshot(v, depth + 1)
      end
    end
    if value.instance_of?(String)
      raise ArgumentError if value.bytesize > @budget || !value.valid_encoding?
      value = value.encode("UTF-8")
    elsif value.instance_of?(Integer)
      raise ArgumentError unless (-(2**63)...(2**64)).cover?(value)
    elsif ![TrueClass, FalseClass, NilClass, Float].include?(value.class)
      raise ArgumentError
    end
    charge(JSON.generate(value).bytesize)
    value
  end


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
