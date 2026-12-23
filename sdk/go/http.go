// Optional net/http adapter. Build with hunin.go and add one HTTPTrace per
// underlying transport. It never initiates retries, follows redirects or reads
// a body on its own.
package main

import (
	"context"
	"crypto/tls"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptrace"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

// Set Base, Task and ReadSizes before use. Task optionally associates separate
// round trips (including redirects) with a caller-assigned logical operation.
// ReadSizes wraps ordinary response bodies, hiding optional fast-path methods.
type HTTPTrace struct {
	Base      http.RoundTripper
	Task      func(*http.Request) string
	ReadSizes bool

	mu          sync.Mutex
	connections map[net.Conn]string
	err         error
}

var httpSerial atomic.Uint64

func (t *HTTPTrace) base() http.RoundTripper {
	base := t.Base
	if base == nil {
		base = http.DefaultTransport
	}
	if base == t {
		return nil
	}
	return base
}

func (t *HTTPTrace) CloseIdleConnections() {
	if base, ok := t.base().(interface{ CloseIdleConnections() }); ok {
		base.CloseIdleConnections()
	}
}

// Err reports the first delivery error. Callbacks can outlive RoundTrip.
func (t *HTTPTrace) Err() error {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.err
}

// Keep bounded references so a new socket reusing an address cannot match.
// Only the concrete pointer types used by the standard transport are trusted.
func (t *HTTPTrace) connection(c net.Conn) string {
	switch c.(type) {
	case *net.TCPConn, *tls.Conn:
	default:
		return ""
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if id := t.connections[c]; id != "" {
		return id
	}
	if len(t.connections) >= 256 {
		return ""
	}
	if t.connections == nil {
		t.connections = make(map[net.Conn]string)
	}
	id := fmt.Sprintf("conn-%d-%d", os.Getpid(), httpSerial.Add(1))
	t.connections[c] = id
	return id
}

func httpResult(err error) string {
	switch {
	case err == nil:
		return "ok"
	case errors.Is(err, context.Canceled):
		return "cancelled"
	case errors.Is(err, context.DeadlineExceeded):
		return "deadline"
	case errors.Is(err, io.EOF):
		return "eof"
	default:
		return "error"
	}
}

func (t *HTTPTrace) RoundTrip(req *http.Request) (*http.Response, error) {
	base := t.base()
	if base == nil {
		if req.Body != nil {
			req.Body.Close()
		}
		return nil, errors.New("HTTPTrace needs a separate base transport")
	}
	if os.Getenv("HUNIN_SDK") == "" {
		return base.RoundTrip(req)
	}
	op := fmt.Sprintf("http-%d-%d", os.Getpid(), httpSerial.Add(1))
	task := ""
	if t.Task != nil {
		task = t.Task(req)
	}
	emit := func(kind, name string, v map[string]any) {
		ctx := SignalContext{Worker: "go.http", Task: task, Fields: map[string]any{
			"value.callback_ns": map[string]any{"unit": "ns", "meaning": "callback offset from SDK origin", "additive": false},
		}}
		v["callback_ns"] = time.Since(origin).Nanoseconds()
		if _, ok := v["bytes"]; ok {
			ctx.Fields["value.bytes"] = map[string]any{"unit": "bytes", "meaning": "body bytes returned by Read"}
		}
		if id, ok := v["connection"].(string); ok && id != "" {
			ctx.Links = []map[string]any{{"from": map[string]string{"operation": op},
				"type": "assigned", "to": map[string]string{"connection": id}}}
		}
		if err := ObserveWith(kind, name, v, "", op, ctx); err != nil {
			t.mu.Lock()
			if t.err == nil {
				t.err = err
			}
			t.mu.Unlock()
		}
	}
	mark := func(name string, err error) {
		emit("event", name, map[string]any{"result": httpResult(err)})
	}
	trace := &httptrace.ClientTrace{
		GetConn:  func(string) { mark("http.acquire", nil) },
		DNSStart: func(httptrace.DNSStartInfo) { mark("http.dns_start", nil) },
		DNSDone: func(info httptrace.DNSDoneInfo) {
			emit("event", "http.dns_done", map[string]any{"result": httpResult(info.Err), "coalesced": info.Coalesced})
		},
		ConnectStart: func(network, addr string) {
			emit("event", "http.connect_start", map[string]any{"network": network, "address": addr})
		},
		ConnectDone: func(network, addr string, err error) {
			emit("event", "http.connect_done", map[string]any{"network": network, "address": addr, "result": httpResult(err)})
		},
		TLSHandshakeStart: func() { mark("http.tls_start", nil) },
		TLSHandshakeDone: func(s tls.ConnectionState, err error) {
			emit("event", "http.tls_done", map[string]any{"result": httpResult(err), "version": s.Version, "resumed": s.DidResume})
		},
		GotConn: func(i httptrace.GotConnInfo) {
			v := map[string]any{"reused": i.Reused, "was_idle": i.WasIdle}
			if id := t.connection(i.Conn); id != "" {
				v["connection"] = id
				v["local"] = i.Conn.LocalAddr().String()
				v["peer"] = i.Conn.RemoteAddr().String()
			}
			emit("event", "http.assigned", v)
		},
		WroteRequest:         func(i httptrace.WroteRequestInfo) { mark("http.wrote_request", i.Err) },
		GotFirstResponseByte: func() { mark("http.first_response_byte", nil) },
	}
	emit("start", "http.round_trip", map[string]any{})
	traced := req.WithContext(httptrace.WithClientTrace(req.Context(), trace))
	resp, err := base.RoundTrip(traced)
	v := map[string]any{"result": httpResult(err)}
	if resp != nil {
		// A caller may derive another request from the returned context.
		// Its callbacks must not be charged to this operation.
		if resp.Request == traced {
			resp.Request = req
		}
		v["status"], v["protocol"] = resp.StatusCode, resp.Proto
		v["uncompressed"] = resp.Uncompressed
		if t.ReadSizes && resp.Body != nil && resp.Body != http.NoBody && resp.StatusCode != 101 {
			resp.Body = &httpReads{resp.Body, emit}
			v["read_sizes"] = true
		}
	}
	emit("end", "http.round_trip", v)
	return resp, err
}

type httpReads struct {
	io.ReadCloser
	emit func(string, string, map[string]any)
}

func (r *httpReads) Read(p []byte) (int, error) {
	n, err := r.ReadCloser.Read(p)
	r.emit("event", "http.read", map[string]any{"bytes": n, "result": httpResult(err)})
	return n, err
}

func (r *httpReads) Close() error {
	err := r.ReadCloser.Close()
	r.emit("event", "http.close", map[string]any{"result": httpResult(err)})
	return err
}
