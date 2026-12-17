<?php
declare(strict_types=1);

final class Hunin {
    private int $start;
    private array $events = [];
    private array $counters = [];
    private int $dropped = 0;

    private array $status = [], $many = [], $rows = [];
    private int $remaining = 983040, $budget;
    private bool $invalid = false, $finished = false;

    public function __construct() {
        foreach (explode("\n", getenv("HUNIN_RECORDS") ?: "") as $line) {
            if ($line === "") continue;
            $name = substr($line, 1);
            $this->many[$name] = $line[0] === "+";
            $this->status[$name] = ["retained"=>0, "dropped"=>0, "complete"=>false];
        }
        $this->start = hrtime(true);
    }
    private function fail(): bool {
        $this->invalid = true;
        return false;
    }
    private function charge(int $bytes): void {
        if (($this->budget -= $bytes) < 0) throw new InvalidArgumentException();
    }
    private function snapshot(mixed $value, int $depth): mixed {
        if (is_array($value) || $value instanceof stdClass) {
            if ($depth > 8 || (is_object($value) && get_class($value) !== stdClass::class))
                throw new InvalidArgumentException();
            $list = is_array($value) && array_is_list($value);
            $this->charge(2);
            $result = [];
            foreach ($value as $key => $item) {
                if ($result) $this->charge(1);
                if (!$list) {
                    if (!is_string($key)) throw new InvalidArgumentException();
                    $this->charge(1);
                    $this->snapshot($key, $depth);
                }
                $result[$key] = $this->snapshot($item, $depth + 1);
            }
            return $list ? $result : (object)$result;
        }
        if ((!is_scalar($value) && $value !== null) || (is_string($value) && strlen($value) > $this->budget))
            throw new InvalidArgumentException();
        $this->charge(strlen(json_encode($value, JSON_THROW_ON_ERROR|JSON_PRESERVE_ZERO_FRACTION|JSON_UNESCAPED_SLASHES|JSON_UNESCAPED_UNICODE)));
        return $value;
    }
    public function record(mixed $name, mixed $payload): bool {
        if ($this->finished || $this->invalid) return false;
        if (!is_string($name) || !isset($this->status[$name])) return $this->fail();
        $s =& $this->status[$name];
        if ($s["complete"] || (!$this->many[$name] && $s["dropped"])) return $this->fail();
        try {
            $this->budget = 65536;
            $data = $this->snapshot($payload, 1);
            if (!is_object($data)) return $this->fail();
        } catch (Throwable $e) { return $this->fail(); }
        $size = 65536 - $this->budget + strlen(json_encode($name)) + 4;
        if (count($this->rows) === 256 || $size > $this->remaining) {
            $s["dropped"]++;
            return false;
        }
        $this->remaining -= $size;
        $this->rows[] = [$name, $data];
        $s["retained"]++;
        $s["complete"] = !$this->many[$name];
        return true;
    }
    public function complete(mixed $name): bool {
        if ($this->finished || $this->invalid) return false;
        if (!is_string($name) || empty($this->many[$name]) || $this->status[$name]["complete"]) return $this->fail();
        return $this->status[$name]["complete"] = true;
    }
    private function add(string $kind, string $name, int|float $value, string $unit): void {
        if (count($this->events) >= 1024) { $this->dropped++; return; }
        $this->events[] = [$kind, $name, $value, $unit];
    }
    public function measure(string $name, int|float $value, string $unit = "1"): void {
        $this->add("measure", $name, $value, $unit);
    }
    public function counter(string $name, int $delta = 1): void {
        if (isset($this->counters[$name])) {
            $this->events[$this->counters[$name]][2] += $delta;
            return;
        }
        if (count($this->events) < 1024) $this->counters[$name] = count($this->events);
        $this->add("counter", $name, $delta, "count");
    }
    public function mark(string $name): void {
        $this->add("mark", $name, hrtime(true) - $this->start, "ns");
    }
    public function span(string $name, callable $work): mixed {
        $start = hrtime(true);
        try { return $work(); }
        finally { $this->add("span", $name, hrtime(true) - $start, "ns"); }
    }
    public function finish(mixed $output): array {
        $report = ["version"=>1, "duration_ns"=>hrtime(true)-$this->start,
                "events"=>$this->events, "dropped"=>$this->dropped, "output"=>$output];
        $this->finished = true;
        if ($this->invalid) $report["custom"] = null;
        elseif ($this->status) $report["custom"] = ["rows"=>$this->rows, "status"=>(object)$this->status];
        return $report;
    }
}
