// Independent entry log and pre-existing process profiler for preparation tests.
package main

import (
	"fmt"
	"os"
	"runtime/pprof"
	"time"
)

func marker(file string) {
	f, err := os.OpenFile(file, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0600)
	if err != nil {
		panic(err)
	}
	if _, err = fmt.Fprintln(f, os.Getpid()); err != nil {
		panic(err)
	}
	if err = f.Close(); err != nil {
		panic(err)
	}
}

//go:noinline
func measured(deadline time.Time) {
	for time.Now().Before(deadline) {
	}
}

func main() {
	marker("starts")
	failure := os.Getenv("FAIL")
	if failure == "busy" {
		profile, err := os.Create("prior.pprof")
		if err != nil {
			panic(err)
		}
		defer profile.Close()
		if err = pprof.StartCPUProfile(profile); err != nil {
			panic(err)
		}
		defer pprof.StopCPUProfile()
	}
	finish, err := ArmCPU()
	if err != nil {
		panic(err)
	}
	marker("entries")
	measured(time.Now().Add(240 * time.Millisecond))
	if failure != "sdk" {
		if err = Observe("value", "checksum", 1777, "count", "work"); err != nil {
			panic(err)
		}
	}
	if err = finish(); err != nil {
		panic(err)
	}
	if failure == "corrupt" {
		if err = os.WriteFile(os.Getenv("HUNIN_PPROF"), []byte("damaged"), 0600); err != nil {
			panic(err)
		}
	}
	fmt.Println(1777)
}
