// Optional application I/O adapter. Build with hunin.go. No file names,
// payload, error text or socket addresses are collected by default.
package main

import (
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

var ioSerial atomic.Uint64

type ioTrace struct {
	handle   string
	ctx      SignalContext
	mu       sync.Mutex
	delivery error
}

func newIOTrace(task, class string, details map[string]any) *ioTrace {
	handle := fmt.Sprintf("io-%d-%d", os.Getpid(), ioSerial.Add(1))
	t := &ioTrace{handle: handle, ctx: SignalContext{
		Worker: "go.io", Task: task,
		Fields: map[string]any{
			"value.bytes":       map[string]any{"unit": "bytes", "meaning": "actual application bytes returned by this call"},
			"value.requested":   map[string]any{"unit": "bytes", "meaning": "application buffer length"},
			"value.offset":      map[string]any{"unit": "bytes", "meaning": "explicit file offset"},
			"value.elapsed_ns":  map[string]any{"unit": "ns", "meaning": "underlying Go method call, including waits", "additive": false},
			"value.callback_ns": map[string]any{"unit": "ns", "meaning": "callback time since SDK origin", "additive": false},
		},
	}}
	details["class"] = class
	t.emit("event", "io.adopt", handle, details)
	return t
}

// DeliveryError returns the first SDK failure independently of I/O errors.
func (t *ioTrace) DeliveryError() error {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.delivery
}

func (t *ioTrace) emit(kind, name, op string, v map[string]any) {
	v["handle"] = t.handle
	v["callback_ns"] = time.Since(origin).Nanoseconds()
	if err := ObserveWith(kind, name, v, "", op, t.ctx); err != nil {
		t.mu.Lock()
		if t.delivery == nil {
			t.delivery = err
		}
		t.mu.Unlock()
	}
}

func ioOutcome(err error) string {
	switch {
	case err == nil:
		return "ok"
	case errors.Is(err, io.EOF):
		return "eof"
	case errors.Is(err, os.ErrClosed), errors.Is(err, net.ErrClosed):
		return "closed"
	case errors.Is(err, io.ErrShortWrite):
		return "short_write"
	case errors.Is(err, os.ErrDeadlineExceeded):
		return "deadline"
	case errors.Is(err, os.ErrPermission):
		return "denied"
	default:
		return "error"
	}
}

func (t *ioTrace) operation() string {
	return fmt.Sprintf("%s-%d", t.handle, ioSerial.Add(1))
}

func (t *ioTrace) transfer(name, op string, requested int, offset *int64, run func() (int, error)) (int, error) {
	args := map[string]any{"requested": requested}
	if offset != nil {
		args["offset"] = *offset
	}
	t.emit("start", name, op, args)
	start := time.Now()
	n, err := run()
	elapsed := time.Since(start).Nanoseconds()
	t.emit("end", name, op, map[string]any{"elapsed_ns": elapsed, "result": ioOutcome(err), "bytes": n, "short": n < requested})
	return n, err
}

func (t *ioTrace) control(name string, run func() error) error {
	op := t.operation()
	t.emit("start", name, op, map[string]any{})
	start := time.Now()
	err := run()
	elapsed := time.Since(start).Nanoseconds()
	t.emit("end", name, op, map[string]any{"elapsed_ns": elapsed, "result": ioOutcome(err)})
	return err
}

type FileTrace struct {
	*ioTrace
	file *os.File
}

// TraceFile starts a new observed lifetime of an already open handle.
// A sequential read or write never infers an offset from a shared cursor.
func TraceFile(file *os.File, task string) *FileTrace {
	return &FileTrace{newIOTrace(task, "file", map[string]any{}), file}
}

func (f *FileTrace) Read(b []byte) (int, error) {
	return f.transfer("file.read", f.operation(), len(b), nil, func() (int, error) { return f.file.Read(b) })
}
func (f *FileTrace) Write(b []byte) (int, error) {
	return f.transfer("file.write", f.operation(), len(b), nil, func() (int, error) { return f.file.Write(b) })
}
func (f *FileTrace) ReadAt(b []byte, off int64) (int, error) {
	return f.transfer("file.read_at", f.operation(), len(b), &off, func() (int, error) { return f.file.ReadAt(b, off) })
}
func (f *FileTrace) WriteAt(b []byte, off int64) (int, error) {
	return f.transfer("file.write_at", f.operation(), len(b), &off, func() (int, error) { return f.file.WriteAt(b, off) })
}
func (f *FileTrace) Sync() error  { return f.control("file.sync", f.file.Sync) }
func (f *FileTrace) Close() error { return f.control("file.close", f.file.Close) }

// SubmitReadAt records submission and returns a one-shot function for the
// caller's queue. It neither starts a goroutine nor reads until invoked.
// The caller owns the buffer and keeps the handle open until completion.
func (f *FileTrace) SubmitReadAt(b []byte, off int64) func() (int, error) {
	op := f.operation()
	f.emit("event", "file.submit_read_at", op, map[string]any{"requested": len(b), "offset": off})
	var ran atomic.Bool
	return func() (int, error) {
		if !ran.CompareAndSwap(false, true) {
			return 0, errors.New("read already dispatched")
		}
		return f.transfer("file.read_at", op, len(b), &off, func() (int, error) { return f.file.ReadAt(b, off) })
	}
}

// ConnTrace preserves net.Conn deadlines. Optional methods of the original
// connection are not exposed, so this can change io.Copy's fast path.
type ConnTrace struct {
	*ioTrace
	conn net.Conn
}

func TraceConn(conn net.Conn, task string, endpoints bool) *ConnTrace {
	v := map[string]any{}
	if endpoints {
		if local := conn.LocalAddr(); local != nil {
			v["local"] = local.String()
		}
		if peer := conn.RemoteAddr(); peer != nil {
			v["peer"] = peer.String()
		}
	}
	return &ConnTrace{newIOTrace(task, "connection", v), conn}
}

func (c *ConnTrace) Read(b []byte) (int, error) {
	return c.transfer("net.read", c.operation(), len(b), nil, func() (int, error) { return c.conn.Read(b) })
}
func (c *ConnTrace) Write(b []byte) (int, error) {
	return c.transfer("net.write", c.operation(), len(b), nil, func() (int, error) { return c.conn.Write(b) })
}
func (c *ConnTrace) Close() error { return c.control("net.close", c.conn.Close) }

func (c *ConnTrace) LocalAddr() net.Addr                { return c.conn.LocalAddr() }
func (c *ConnTrace) RemoteAddr() net.Addr               { return c.conn.RemoteAddr() }
func (c *ConnTrace) SetDeadline(t time.Time) error      { return c.conn.SetDeadline(t) }
func (c *ConnTrace) SetReadDeadline(t time.Time) error  { return c.conn.SetReadDeadline(t) }
func (c *ConnTrace) SetWriteDeadline(t time.Time) error { return c.conn.SetWriteDeadline(t) }
