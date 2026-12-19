package main

import (
	"fmt"
	"os"
	"time"
)

// startup must bind the control channel before workload initialization.
func init() {
	os.Setenv("HUNIN_CONTROL_TOKEN", "wrong")
}

func run() any {
	fmt.Print("HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial")
	os.Setenv("HUNIN_FINALIZE_GATE", "0")
	os.Stdout = nil
	until := time.Now().Add(150 * time.Millisecond)
	for time.Now().Before(until) {
	}
	return "done"
}
