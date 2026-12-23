// Optional runtime/pprof adapter. No dependency on the observation writer.
package main

import (
	"errors"
	"os"
	"runtime"
	"runtime/pprof"
	"strconv"
	"time"
)

// Keep one byte beyond the import limit so overflow cannot look like a
// valid, complete profile. Continue consuming runtime output on overflow.
type capProfile struct {
	file *os.File
	left int
}

func (w *capProfile) Write(p []byte) (int, error) {
	n := len(p)
	if w.left == 0 {
		return n, nil
	}
	kept, err := w.file.Write(p[:min(n, w.left)])
	w.left -= kept
	if err != nil {
		return kept, err
	}
	return n, nil
}

func ArmCPU() (func() error, error) {
	path := os.Getenv("HUNIN_PPROF")
	if path == "" {
		return func() error { return nil }, nil
	}
	ms, err := strconv.Atoi(os.Getenv("HUNIN_PREPARATION_MS"))
	ready, release := os.Getenv("HUNIN_READY"), os.Getenv("HUNIN_GO")
	if err != nil || ms <= 0 || ms > 86400000 || ready == "" || release == "" {
		return nil, errors.New("invalid recording gate")
	}
	if _, err = os.Stat(release); !errors.Is(err, os.ErrNotExist) {
		return nil, errors.New("stale recording gate")
	}
	deadline := time.Now().Add(time.Duration(ms) * time.Millisecond)
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return nil, err
	}
	notice := runtime.Version()
	finish := func() error { pprof.StopCPUProfile(); return f.Close() }
	if err = pprof.StartCPUProfile(&capProfile{file: f, left: (64 << 20) + 1}); err != nil {
		// This invocation never owned the active profiler. Leave it running.
		if closeErr := f.Close(); closeErr != nil {
			return nil, closeErr
		}
		if os.Getenv("HUNIN_OPTIONAL") != "go.cpu" {
			return nil, err
		}
		finish = func() error { return nil }
		notice = "!go.cpu runtime CPU profiler already active\n"
	}
	flag, err := os.OpenFile(ready, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err == nil {
		_, err = flag.WriteString(notice)
		if closeErr := flag.Close(); err == nil {
			err = closeErr
		}
	}
	if err != nil {
		finish()
		return nil, err
	}
	for time.Now().Before(deadline) {
		if _, err = os.Stat(ready); err != nil {
			finish()
			return nil, err
		}
		goFile, err := os.ReadFile(release)
		if err == nil && string(goFile) == "release" {
			return finish, nil
		}
		if !errors.Is(err, os.ErrNotExist) && err != nil {
			finish()
			return nil, err
		}
		time.Sleep(time.Millisecond)
	}
	finish()
	return nil, errors.New("recording gate expired")
}
