// Optional runtime/pprof adapter. No dependency on the observation writer.
package main

import (
	"errors"
	"os"
	"runtime"
	"runtime/pprof"
	"time"
)

func ArmCPU() (func() error, error) {
	path := os.Getenv("HUNIN_PPROF")
	if path == "" {
		return func() error { return nil }, nil
	}
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return nil, err
	}
	if err = pprof.StartCPUProfile(f); err != nil {
		f.Close()
		return nil, err
	}
	finish := func() error { pprof.StopCPUProfile(); return f.Close() }
	if err = os.WriteFile(os.Getenv("HUNIN_READY"), []byte(runtime.Version()), 0600); err != nil {
		finish()
		return nil, err
	}
	for {
		goFile, err := os.ReadFile(os.Getenv("HUNIN_GO"))
		if err == nil && string(goFile) == "release" {
			return finish, nil
		}
		if !errors.Is(err, os.ErrNotExist) && err != nil {
			finish()
			return nil, err
		}
		if _, err = os.Stat(os.Getenv("HUNIN_READY")); err != nil {
			finish()
			return nil, err
		}
		time.Sleep(time.Millisecond)
	}
}
