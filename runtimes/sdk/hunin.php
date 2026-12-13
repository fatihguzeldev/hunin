<?php
declare(strict_types=1);

final class Hunin {
    private int $start;
    private array $events = [];
    private array $counters = [];
    private int $dropped = 0;

    public function __construct() { $this->start = hrtime(true); }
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
        return ["version"=>1, "duration_ns"=>hrtime(true)-$this->start,
                "events"=>$this->events, "dropped"=>$this->dropped, "output"=>$output];
    }
}
