// Both streams are live when the second one completes. The server observes the
// first stream being cancelled, independently of the client's trace callbacks.
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/http/httptrace"
	"os"
	"sync/atomic"
	"time"
)

func main() {
	ready, stopped := make(chan struct{}), make(chan struct{})
	payload := bytes.Repeat([]byte("x"), 1777)
	log, err := os.OpenFile("peer.jsonl", os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		panic(err)
	}
	defer log.Close()
	s := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		note := func(result string, n int) {
			err := json.NewEncoder(log).Encode(map[string]any{
				"path": r.URL.Path, "peer": r.RemoteAddr, "protocol": r.Proto, "result": result, "written": n,
			})
			if err != nil {
				panic(err)
			}
		}
		if r.URL.Path == "/slow" {
			note("started", 0)
			close(ready)
			<-r.Context().Done()
			note("cancelled", 0)
			close(stopped)
		} else {
			n, err := w.Write(payload)
			if err != nil {
				panic(err)
			}
			note("sent", n)
		}
	}))
	s.EnableHTTP2 = true
	s.StartTLS()
	defer s.Close()
	recursive := &HTTPTrace{}
	recursive.Base = recursive
	if _, err := recursive.RoundTrip(&http.Request{}); err == nil {
		panic("accepted recursive transport")
	}
	recursive.CloseIdleConnections()
	tracer := &HTTPTrace{Base: s.Client().Transport, ReadSizes: true, Task: func(r *http.Request) string {
		return r.URL.Path[1:]
	}}
	client := &http.Client{Transport: tracer}
	defer client.CloseIdleConnections()
	limit, finish := context.WithTimeout(context.Background(), 6*time.Second)
	defer finish()
	ctx, cancel := context.WithCancel(limit)
	defer cancel()
	result := make(chan error, 1)
	go func() {
		req, err := http.NewRequestWithContext(ctx, "GET", s.URL+"/slow?private_parameter", nil)
		if err != nil {
			panic(err)
		}
		_, err = client.Do(req)
		result <- err
	}()
	wait := func(done chan struct{}) {
		select {
		case <-done:
		case <-limit.Done():
			panic(limit.Err())
		}
	}
	wait(ready)
	var assigned atomic.Int32
	hooks := &httptrace.ClientTrace{GotConn: func(httptrace.GotConnInfo) { assigned.Add(1) }}
	req, err := http.NewRequestWithContext(httptrace.WithClientTrace(limit, hooks), "GET", s.URL+"/fast", nil)
	if err != nil {
		panic(err)
	}
	req.Header.Set("X-Probe", "private_header")
	response, err := client.Do(req)
	if err != nil {
		panic(err)
	}
	data, err := io.ReadAll(response.Body)
	if err != nil || !bytes.Equal(data, payload) {
		panic("payload mismatch")
	}
	if err := response.Body.Close(); err != nil {
		panic(err)
	}
	cancel()
	if !errors.Is(<-result, context.Canceled) {
		panic("request not cancelled")
	}
	wait(stopped)
	// Reuse the returned context as well as the connection. Only the caller's
	// hooks should be inherited by the next request.
	next := response.Request.Clone(response.Request.Context())
	next.URL.Path = "/again"
	again, err := client.Do(next)
	if err != nil {
		panic(err)
	}
	more, err := io.ReadAll(again.Body)
	if err != nil || !bytes.Equal(more, payload) {
		panic("second payload mismatch")
	}
	if err := again.Body.Close(); err != nil {
		panic(err)
	}
	if assigned.Load() != 2 {
		panic("missing caller trace")
	}

	if err := tracer.Err(); err != nil {
		panic(err)
	}
	fmt.Println(len(data))
}
