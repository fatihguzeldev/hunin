package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"runtime"
	"runtime/debug"
	"runtime/pprof"
	"strings"
	"time"
)

func writeHuninReport(path string, value any) {
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if err != nil {
		panic(err)
	}
	if err = json.NewEncoder(f).Encode(value); err != nil {
		panic(err)
	}
	if err = f.Sync(); err != nil {
		panic(err)
	}
	if err = f.Close(); err != nil {
		panic(err)
	}
}

// eof before a command cancels work. a partial line must never release it.
func huninCommand(input *bufio.Reader) (string, error) {
	line, err := input.ReadSlice('\n')
	if err == io.EOF && len(line) == 0 {
		return "", nil
	}
	if err != nil {
		return "", fmt.Errorf("invalid gate command: %w", err)
	}
	return strings.TrimSuffix(string(line[:len(line)-1]), "\r"), nil
}

// the helper is the first source passed to go build. report entry into the
// main package before the workload's initializers, without releasing work.
var huninControlLine = func() func(string) {
	controlToken, hasControlToken := os.LookupEnv("HUNIN_CONTROL_TOKEN")
	controlOutput := os.Stdout
	controlLine := func(label string) {
		if hasControlToken {
			label += " " + controlToken
		}
		if _, err := fmt.Fprint(controlOutput, label+"\n"); err != nil {
			panic(err)
		}
	}
	if hasControlToken && os.Getenv("HUNIN_CONTROL_PROTOCOL") == "nonce-start-lines" {
		controlLine("HUNIN_STARTED")
	}
	return controlLine
}()

func main() {
	finalizeGate := os.Getenv("HUNIN_FINALIZE_GATE") == "1"
	profile, err := os.OpenFile(os.Args[1], os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if err != nil {
		panic(err)
	}
	if err = pprof.StartCPUProfile(profile); err != nil {
		panic(err)
	}
	input := bufio.NewReader(os.Stdin)
	huninControlLine("HUNIN_READY")
	command, gateErr := huninCommand(input)
	outcome := "cancelled"
	var output any
	var failure any
	origin := time.Now()
	var workStart, workEnd int64
	switch {
	case gateErr != nil:
		outcome, failure = "failed", gateErr.Error()
	case command == "HUNIN_GO":
		outcome = "completed"
		workStart = time.Since(origin).Nanoseconds()
		func() {
			defer func() {
				if e := recover(); e != nil {
					outcome = "failed"
					failure = fmt.Sprint(e)
				}
			}()
			output = run()
		}()
		workEnd = time.Since(origin).Nanoseconds()
	case command != "" && command != "HUNIN_STOP":
		outcome, failure = "failed", "invalid prepared-work gate command"
	}
	pprof.StopCPUProfile()
	if err = profile.Sync(); err != nil {
		panic(err)
	}
	if err = profile.Close(); err != nil {
		panic(err)
	}
	build, _ := debug.ReadBuildInfo()
	writeHuninReport(os.Args[2], map[string]any{
		"outcome":       outcome,
		"output":        output,
		"failure":       failure,
		"runtime":       runtime.Version(),
		"pid":           os.Getpid(),
		"build":         build,
		"clock":         "time.Since helper origin monotonic nanoseconds; pprof profile uses its own epoch aggregate header",
		"work_start_ns": workStart,
		"work_end_ns":   workEnd,
		"scope":         "process-wide Go runtime CPU sampling; aggregate stacks, not per-call durations; c-archive/c-shared SIGPROF compatibility not claimed",
	})
	if finalizeGate {
		huninControlLine("HUNIN_WORK_COMPLETE")
		final, err := huninCommand(input)
		if err != nil || (final != "HUNIN_EXIT" && final != "HUNIN_STOP" && final != "") {
			panic("invalid final command")
		}
	}
	if failure != nil {
		os.Exit(1)
	}
}
