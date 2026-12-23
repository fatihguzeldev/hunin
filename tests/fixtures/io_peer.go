package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"time"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func must(ok bool) {
	if !ok {
		panic("work mismatch")
	}
}

func main() {
	path := "private_file"
	payload := bytes.Repeat([]byte("private_data"), 64)
	file, err := os.Create(path)
	check(err)
	writer := TraceFile(file, "store")
	n, err := writer.WriteAt(payload, 13)
	check(err)
	must(n == len(payload))
	check(writer.Sync())
	check(writer.Close())
	_, err = writer.Write([]byte("!"))
	must(errors.Is(err, os.ErrClosed))
	check(writer.DeliveryError())

	file, err = os.Open(path)
	check(err)
	reader := TraceFile(file, "load")
	b := make([]byte, len(payload)+11)
	pending := reader.SubmitReadAt(b, 13)
	first := make([]byte, len(payload))
	_, err = reader.ReadAt(first, 13)
	check(err)
	must(bytes.Equal(first, payload))
	must(bytes.Equal(b, make([]byte, len(b))))
	done := make(chan struct{})
	go func() {
		defer close(done)
		n, err := pending()
		must(n == len(payload) && err == io.EOF && bytes.Equal(b[:n], payload))
	}()
	<-done
	_, err = pending()
	must(err != nil)
	check(reader.Close())
	check(reader.DeliveryError())

	conns := make([]*ConnTrace, 2)
	for i := range conns {
		raw, err := net.DialTimeout("tcp", os.Args[1], 3*time.Second)
		check(err)
		conns[i] = TraceConn(raw, fmt.Sprintf("stream-%d", i), i == 1)
		check(conns[i].SetDeadline(time.Now().Add(5 * time.Second)))
	}
	for round := 0; round < 2; round++ {
		for index, c := range conns {
			out := payload[:len(payload)-index*100-round]
			n, err := c.Write(out)
			check(err)
			must(n == len(out))
		}
		for index, c := range conns {
			size := len(payload) - index*100 - round
			_, err := io.ReadFull(c, b[:size])
			check(err)
			must(bytes.Equal(payload[:size], b[:size]))
		}
	}
	for _, c := range conns {
		check(c.Close())
		check(c.DeliveryError())
	}
	client, server := net.Pipe()
	defer server.Close()
	idle := TraceConn(client, "timeout", false)
	check(idle.SetReadDeadline(time.Now().Add(-time.Second)))
	_, err = idle.Read(b)
	must(errors.Is(err, os.ErrDeadlineExceeded))
	check(idle.Close())
	check(idle.DeliveryError())
	fmt.Println(1777)
}
