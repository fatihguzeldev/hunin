package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"os"
	"strings"
	"time"
	"unicode/utf8"
)

// a single goroutine owns the recorder during run.
type Hunin struct {
	start             time.Time
	events            [][4]any
	counters          map[string]int
	dropped           uint64
	open              uint64
	rows              [][2]any
	status            map[string]*rowStatus
	remaining         int
	invalid, finished bool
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

type rowStatus struct {
	Retained uint64 `json:"retained"`
	Dropped  uint64 `json:"dropped"`
	Complete bool   `json:"complete"`
	many     bool
}

func (h *Hunin) fail() bool { h.invalid = true; return false }

// reject unsupported types before encoding/json can invoke a custom marshaler,
// replace invalid utf-8 or silently turn a nil collection into null.
func check(value any, depth int, left *int) bool {
	if *left <= 0 {
		return false
	}
	switch v := value.(type) {
	case []any:
		if depth > 8 || v == nil {
			return false
		}
		*left -= 2
		for i, item := range v {
			if i > 0 {
				*left--
			}
			if !check(item, depth+1, left) {
				return false
			}
		}
	case map[string]any:
		if depth > 8 || v == nil {
			return false
		}
		*left -= 2
		first := true
		for key, item := range v {
			if !first {
				*left--
			}
			first = false
			*left--
			if !check(key, depth, left) || !check(item, depth+1, left) {
				return false
			}
		}
	case string:
		if len(v) > *left || !utf8.ValidString(v) {
			return false
		}
		*left -= len(v) + 2
	case nil, bool, int, int8, int16, int32, int64, uint, uint8, uint16, uint32, uint64, float32, float64:
		*left--
	default:
		return false
	}
	return *left >= 0
}
func (h *Hunin) Record(name string, payload map[string]any) bool {
	if h.finished || h.invalid {
		return false
	}
	s := h.status[name]
	left := 65536
	if s == nil || s.Complete || (!s.many && s.Dropped != 0) || !check(payload, 1, &left) {
		return h.fail()
	}
	data, err := json.Marshal(payload)
	if err != nil || len(data) > 65536 {
		return h.fail()
	}
	key, _ := json.Marshal(name)
	size := len(data) + len(key) + 4
	if len(h.rows) == 256 || size > h.remaining {
		s.Dropped++
		if s.Dropped == 0 {
			return h.fail()
		}
		return false
	}
	h.remaining -= size
	h.rows = append(h.rows, [2]any{name, json.RawMessage(data)})
	s.Retained++
	s.Complete = !s.many
	return true
}
func (h *Hunin) Complete(name string) bool {
	if h.finished || h.invalid {
		return false
	}
	s := h.status[name]
	if s == nil || !s.many || s.Complete {
		return h.fail()
	}
	s.Complete = true
	return true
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
	h.rows = make([][2]any, 0)
	h.status = make(map[string]*rowStatus)
	h.remaining = 960 * 1024
	for _, line := range strings.Split(os.Getenv("HUNIN_RECORDS"), "\n") {
		if line != "" {
			h.status[line[1:]] = &rowStatus{many: line[0] == '+'}
		}
	}
	h.start = time.Now()
	output := run(h)
	duration := time.Since(h.start).Nanoseconds()
	f, err := os.OpenFile(os.Getenv("HUNIN_SDK_REPORT"), os.O_CREATE|os.O_WRONLY|os.O_EXCL, 0600)
	if err != nil {
		panic(err)
	}
	h.finished = true
	report := map[string]any{"version": 1, "duration_ns": duration, "events": h.events, "dropped": h.dropped + h.open, "output": output}
	if h.invalid {
		report["custom"] = nil
	} else if len(h.status) > 0 {
		report["custom"] = map[string]any{"rows": h.rows, "status": h.status}
	}
	if err = json.NewEncoder(f).Encode(report); err != nil {
		panic(err)
	}
	if err = f.Close(); err != nil {
		panic(err)
	}
	gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
}
