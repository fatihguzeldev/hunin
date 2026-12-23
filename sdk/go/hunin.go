// Build this file into the measured program. Each write is an independent
// delivery. Callers decide how to handle failed writes.
package main

import (
	"encoding/json"
	"os"
	"sync"
	"time"
)

var writer sync.Mutex
var sequence uint64

func Observe(kind, name string, value any, unit, operation string) error {
	if os.Getenv("HUNIN_SDK") == "" {
		return nil
	}
	writer.Lock()
	defer writer.Unlock()
	sequence++
	f, err := os.OpenFile(os.Getenv("HUNIN_SDK"), os.O_APPEND|os.O_WRONLY, 0600)
	if err != nil {
		return err
	}
	err = json.NewEncoder(f).Encode(map[string]any{
		"pid": os.Getpid(), "sequence": sequence, "unix_ns": time.Now().UnixNano(),
		"kind": kind, "name": name, "value": value, "unit": unit, "operation": operation,
	})
	closeErr := f.Close()
	if err != nil {
		return err
	}
	return closeErr
}
