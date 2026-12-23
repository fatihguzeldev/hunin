// A separate start witness and a recursive workload for runtime/pprof.
package main

import (
	"context"
	"fmt"
	"os"
	"runtime/pprof"
	"time"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

var result uint64

//go:noinline
func measured(depth int) int {
	if depth > 0 {
		return 1 + measured(depth-1)
	}
	deadline := time.Now().Add(500 * time.Millisecond)
	for time.Now().Before(deadline) {
		for i := 0; i < 4096; i++ {
			result = result*31 + uint64(i)
		}
	}
	return 1774
}

func main() {
	f, err := os.OpenFile("starts", os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0600)
	check(err)
	_, err = fmt.Fprintln(f, os.Getpid())
	check(err)
	check(f.Close())

	finish, err := ArmCPU()
	check(err)
	pprof.Do(context.Background(), pprof.Labels("phase", "recursive"), func(context.Context) {
		value := measured(3)
		check(Observe("value", "checksum", value, "count", "work"))
		fmt.Println(value)
	})
	check(finish())
	if os.Getenv("DAMAGE_PROFILE") == "1" {
		check(os.Truncate(os.Getenv("HUNIN_PPROF"), 10))
	}
}
