package main

import (
	"fmt"
	"os"
	"time"
)

//go:noinline
func measuredLoop(deadline time.Time) int {
	n := 0
	for time.Now().Before(deadline) {
		n++
	}
	if n == 0 {
		panic("no work")
	}
	return 1777
}
func main() {
	finish, err := ArmCPU()
	if err != nil {
		panic(err)
	}
	start := time.Now()
	observe := func(kind, name string, value any, unit string) {
		if err := Observe(kind, name, value, unit, "work-1"); err != nil {
			fmt.Fprintln(os.Stderr, err)
		}
	}
	observe("start", "work", nil, "")
	checksum := measuredLoop(start.Add(400 * time.Millisecond))
	observe("end", "work", time.Since(start).Nanoseconds(), "ns")
	if err := ObserveWith("custom", "batch", map[string]int{"items": 1}, "", "work-1", SignalContext{
		Fields: map[string]any{"value.items": map[string]string{"unit": "count", "meaning": "completed items"}},
	}); err != nil {
		fmt.Fprintln(os.Stderr, err)
	}
	observe("value", "checksum", checksum, "count")
	fmt.Println(checksum)
	if err = finish(); err != nil {
		fmt.Fprintln(os.Stderr, err)
	}
}
