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
var sequences = make(map[string]uint64)
var origin = time.Now()

// Go does not expose a stable goroutine ID. Assign Worker for independent writers.
type SignalContext struct {
	Worker string
	Task   string
	Fields map[string]any
	Links  []map[string]any
}

func Observe(kind, name string, value any, unit, operation string) error {
	return ObserveWith(kind, name, value, unit, operation, SignalContext{})
}

func ObserveWith(kind, name string, value any, unit, operation string, context SignalContext) error {
	if os.Getenv("HUNIN_SDK") == "" {
		return nil
	}
	writer.Lock()
	defer writer.Unlock()
	sequences[context.Worker]++
	f, err := os.OpenFile(os.Getenv("HUNIN_SDK"), os.O_APPEND|os.O_WRONLY, 0600)
	if err != nil {
		return err
	}
	stamp := time.Now()
	row := map[string]any{
		"pid": os.Getpid(), "sequence": sequences[context.Worker], "unix_ns": stamp.UnixNano(),
		"clock": "time.Since", "source_ns": stamp.Sub(origin).Nanoseconds(),
		"kind": kind, "name": name, "value": value, "unit": unit, "operation": operation,
	}
	if context.Worker != "" {
		row["worker"], row["producer"] = context.Worker, context.Worker
	}
	if context.Task != "" {
		row["task"] = context.Task
	}
	if context.Fields != nil {
		row["fields"] = context.Fields
	}
	if context.Links != nil {
		row["links"] = context.Links
	}
	err = json.NewEncoder(f).Encode(row)
	closeErr := f.Close()
	if err != nil {
		return err
	}
	return closeErr
}
