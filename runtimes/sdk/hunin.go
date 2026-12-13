package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"os"
	"time"
)

// A single goroutine owns the recorder during run.
type Hunin struct {
	start    time.Time
	events   [][4]any
	counters map[string]int
	dropped  uint64
	open     uint64
}

func (h *Hunin) add(kind, name string, value any, unit string) {
	if len(h.events) >= 1024 {
		h.dropped++
		return
	}
	h.events = append(h.events, [4]any{kind, name, value, unit})
}
func (h *Hunin) Measure(name string, value float64, unit string) { h.add("measure", name, value, unit) }
func (h *Hunin) Mark(name string)                                { h.add("mark", name, time.Since(h.start).Nanoseconds(), "ns") }
func (h *Hunin) Counter(name string, delta int64) {
	if i, ok := h.counters[name]; ok {
		n := h.events[i][2].(int64)
		if (delta > 0 && n+delta < n) || (delta < 0 && n+delta > n) {
			panic("counter overflow")
		}
		h.events[i][2] = n + delta
		return
	}
	if len(h.events) < 1024 {
		h.counters[name] = len(h.events)
	}
	h.add("counter", name, delta, "count")
}
func (h *Hunin) Span(name string) func() {
	start := time.Now()
	h.open++
	return func() {
		if start.IsZero() {
			panic("span already ended")
		}
		h.add("span", name, time.Since(start).Nanoseconds(), "ns")
		h.open--
		start = time.Time{}
	}
}
func main() {
	input := bufio.NewScanner(os.Stdin)
	gate := func(label, expected string) {
		fmt.Println(label, os.Getenv("HUNIN_CONTROL_TOKEN"))
		if !input.Scan() || input.Text() != expected {
			panic("invalid work gate")
		}
	}
	gate("HUNIN_READY", "HUNIN_GO")
	h := &Hunin{events: make([][4]any, 0), counters: make(map[string]int)}
	h.start = time.Now()
	output := run(h)
	duration := time.Since(h.start).Nanoseconds()
	f, err := os.OpenFile(os.Getenv("HUNIN_SDK_REPORT"), os.O_CREATE|os.O_WRONLY|os.O_EXCL, 0600)
	if err != nil {
		panic(err)
	}
	if err = json.NewEncoder(f).Encode(map[string]any{"version": 1, "duration_ns": duration, "events": h.events, "dropped": h.dropped + h.open, "output": output}); err != nil {
		panic(err)
	}
	if err = f.Close(); err != nil {
		panic(err)
	}
	gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
}
