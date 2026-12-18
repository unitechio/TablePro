package oracle

import (
	"context"
	"errors"
	"net"
	"sync"
	"time"
)

var errDialerSevered = errors.New("the connection was severed")

// trackingDialer records every socket go-ora opens so a forced sever can
// close the TCP connection itself. Closing the sql.Conn alone does not
// interrupt a statement the server never answers.
type trackingDialer struct {
	mu      sync.Mutex
	conns   map[net.Conn]struct{}
	severed bool
}

func newTrackingDialer() *trackingDialer {
	return &trackingDialer{conns: map[net.Conn]struct{}{}}
}

func (d *trackingDialer) DialContext(ctx context.Context, network, address string) (net.Conn, error) {
	d.mu.Lock()
	severed := d.severed
	d.mu.Unlock()
	if severed {
		return nil, errDialerSevered
	}
	dialer := &net.Dialer{Timeout: 30 * time.Second}
	conn, err := dialer.DialContext(ctx, network, address)
	if err != nil {
		return nil, err
	}
	d.mu.Lock()
	if d.severed {
		d.mu.Unlock()
		_ = conn.Close()
		return nil, errDialerSevered
	}
	d.conns[conn] = struct{}{}
	d.mu.Unlock()
	return &trackedConn{Conn: conn, owner: d}, nil
}

func (d *trackingDialer) sever() {
	if d == nil {
		return
	}
	d.mu.Lock()
	d.severed = true
	conns := make([]net.Conn, 0, len(d.conns))
	for conn := range d.conns {
		conns = append(conns, conn)
	}
	clear(d.conns)
	d.mu.Unlock()
	for _, conn := range conns {
		_ = conn.Close()
	}
}

func (d *trackingDialer) forget(conn net.Conn) {
	d.mu.Lock()
	delete(d.conns, conn)
	d.mu.Unlock()
}

type trackedConn struct {
	net.Conn
	owner *trackingDialer
}

func (c *trackedConn) Close() error {
	c.owner.forget(c.Conn)
	return c.Conn.Close()
}
