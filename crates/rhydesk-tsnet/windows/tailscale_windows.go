// Copyright (c) rhYdesk contributors
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The Windows half of the embedded mesh client (task rk3m, issue #5).
//
// libtailscale's own tailscale.go hands connections to its caller as Unix
// socketpair descriptors and installs a peer's descriptor with SCM_RIGHTS; Go's
// syscall package on Windows has none of that (no Socketpair, no Sendmsg, no
// UnixRights), so the pinned source does not compile for GOOS=windows at all.
// scripts/build-tsnet.sh therefore excludes tailscale.go on Windows and builds
// with this file instead: the same tsnet node, the same exports rhYdesk calls,
// and connections handed back as real Winsock sockets over a loopback TCP pair
// inside the process.
//
// The wire path is unchanged - tsnet still speaks WireGuard to the owner's
// Headscale - the extra cost is one localhost copy per connection.
//
// Go's net.Conn has a finalizer that closes its descriptor when the value is
// collected, so every object this file hands out is kept in winTables until
// rhYdesk closes it.

//go:build windows

package main

/*
#include "tailscale.h"
*/
import "C"

import (
	"context"
	"fmt"
	"io"
	"math"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"
	"unsafe"

	"tailscale.com/hostinfo"
	"tailscale.com/tsnet"
	"tailscale.com/types/logger"
)

func main() {}

// servers tracks the allocated tsnet servers, exactly as the Unix build does.
var servers struct {
	mu   sync.Mutex
	next C.int
	m    map[C.int]*server
}

type server struct {
	s       *tsnet.Server
	lastErr string
	started bool
}

func getServer(sd C.int) *server {
	servers.mu.Lock()
	defer servers.mu.Unlock()
	return servers.m[sd]
}

func (s *server) recErr(err error) C.int {
	if err == nil {
		s.lastErr = ""
		return 0
	}
	s.lastErr = err.Error()
	return -1
}

// winTables keeps every object Go owns alive for as long as rhYdesk holds its
// handle, and maps a listener handle to its tsnet listener and hand-off queue.
var winTables struct {
	mu        sync.Mutex
	listeners map[C.longlong]*winListener
	conns     map[C.longlong]net.Conn
}

// winListener is one tsnet listener plus the loopback listener that hands its
// accepted connections to rhYdesk, and the queue of tailnet connections still
// waiting for a caller of RhydeskTsnetAcceptSocket.
type winListener struct {
	tailnet net.Listener
	hub     net.Listener
	pending chan net.Conn
}

func winInit() {
	if winTables.listeners == nil {
		winTables.listeners = map[C.longlong]*winListener{}
		winTables.conns = map[C.longlong]net.Conn{}
	}
}

// winKeep remembers a connection under the handle rhYdesk was given, so the
// Go runtime never collects (and closes) it behind rhYdesk's back.
func winKeep(fd C.longlong, conn net.Conn) {
	winInit()
	winTables.mu.Lock()
	winTables.conns[fd] = conn
	winTables.mu.Unlock()
}

// winForget drops a connection rhYdesk has closed.
func winForget(fd C.longlong) {
	winTables.mu.Lock()
	delete(winTables.conns, fd)
	winTables.mu.Unlock()
}

// winSocket is the Winsock handle of a TCP connection or listener, as the
// 64-bit integer rhYdesk holds. A Winsock SOCKET is wider than a C int on
// 64-bit Windows, so it crosses the boundary as a long long (task rk3n step
// 1): a C.int would truncate it. INVALID_SOCKET is rejected, not handed over.
func winSocket(conn net.Conn) (C.longlong, error) {
	tcp, ok := conn.(*net.TCPConn)
	if !ok {
		return -1, fmt.Errorf("the connection is not a TCP socket")
	}
	raw, err := tcp.SyscallConn()
	if err != nil {
		return -1, err
	}
	var fd uintptr
	if err := raw.Control(func(handle uintptr) {
		fd = handle
	}); err != nil {
		return -1, err
	}
	if fd == ^uintptr(0) || fd > math.MaxInt64 {
		return -1, fmt.Errorf("the socket handle is INVALID_SOCKET")
	}
	return C.longlong(fd), nil
}

// winListenerSocket is the Winsock handle of a listening TCP socket, as a
// 64-bit integer (task rk3n step 1): same widening and INVALID_SOCKET rule
// as winSocket.
func winListenerSocket(listener net.Listener) (C.longlong, error) {
	tcp, ok := listener.(*net.TCPListener)
	if !ok {
		return -1, fmt.Errorf("the listener is not a TCP socket")
	}
	raw, err := tcp.SyscallConn()
	if err != nil {
		return -1, err
	}
	var fd uintptr
	if err := raw.Control(func(handle uintptr) {
		fd = handle
	}); err != nil {
		return -1, err
	}
	if fd == ^uintptr(0) || fd > math.MaxInt64 {
		return -1, fmt.Errorf("the socket handle is INVALID_SOCKET")
	}
	return C.longlong(fd), nil
}

// winProxy copies both ways until either side ends, then closes the pair.
func winProxy(a, b net.Conn) {
	done := make(chan struct{}, 2)
	go func() {
		_, _ = io.Copy(a, b)
		done <- struct{}{}
	}()
	go func() {
		_, _ = io.Copy(b, a)
		done <- struct{}{}
	}()
	<-done
	_ = a.Close()
	_ = b.Close()
	<-done
}

// winHubPair connects a loopback socket to the listener and pairs it with the
// tailnet side; the returned connection is the one rhYdesk uses.
func winHubPair(tailnet net.Conn, hub net.Listener) (net.Conn, error) {
	local, err := net.Dial("tcp", hub.Addr().String())
	if err != nil {
		return nil, err
	}
	go func() {
		accepted, err := hub.Accept()
		if err != nil {
			_ = tailnet.Close()
			_ = local.Close()
			return
		}
		winProxy(tailnet, accepted)
		if fd, err := winSocket(local); err == nil {
			winForget(fd)
		}
	}()
	return local, nil
}

// TsnetNewServer allocates a node.
//
//export TsnetNewServer
func TsnetNewServer() C.int {
	servers.mu.Lock()
	defer servers.mu.Unlock()

	if servers.m == nil {
		servers.m = map[C.int]*server{}
		hostinfo.SetApp("libtailscale")
	}
	if servers.next == 0 {
		servers.next = 42<<16 + 1
	}
	sd := servers.next
	servers.next++
	servers.m[sd] = &server{s: &tsnet.Server{}}
	return sd
}

// TsnetUp registers the node and waits for its tailnet address.
//
//export TsnetUp
func TsnetUp(sd C.int) C.int {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	_, err := s.s.Up(context.Background())
	if err == nil {
		s.started = true
	}
	return s.recErr(err)
}

// TsnetClose shuts the node down.
//
//export TsnetClose
func TsnetClose(sd C.int) C.int {
	servers.mu.Lock()
	s := servers.m[sd]
	if s != nil {
		delete(servers.m, sd)
	}
	servers.mu.Unlock()

	if s == nil {
		return -1
	}
	if !s.started {
		return 0
	}
	if err := s.s.Close(); err != nil {
		return -1
	}
	return 0
}

// TsnetGetIps writes the node's addresses as "ip4,ip6", NUL-terminated.
//
//export TsnetGetIps
func TsnetGetIps(sd C.int, buf *C.char, buflen C.size_t) C.int {
	if buf == nil || buflen == 0 {
		return -1
	}
	servers.mu.Lock()
	s := servers.m[sd]
	servers.mu.Unlock()

	out := unsafe.Slice((*byte)(unsafe.Pointer(buf)), buflen)
	if s == nil {
		out[0] = '\x00'
		return -1
	}
	ip4, ip6 := s.s.TailscaleIPs()
	joined := strings.Join([]string{ip4.String(), ip6.String()}, ",")
	n := copy(out, joined)
	if n >= len(out) {
		out[len(out)-1] = '\x00'
		return -1
	}
	out[n] = '\x00'
	return 0
}

// TsnetErrmsg writes the node's last error, NUL-terminated. It never contains
// the auth key: tsnet's errors do not echo it.
//
//export TsnetErrmsg
func TsnetErrmsg(sd C.int, buf *C.char, buflen C.size_t) C.int {
	if buf == nil || buflen == 0 {
		return -1
	}
	servers.mu.Lock()
	s := servers.m[sd]
	servers.mu.Unlock()

	out := unsafe.Slice((*byte)(unsafe.Pointer(buf)), buflen)
	if s == nil {
		out[0] = '\x00'
		return -1
	}
	n := copy(out, s.lastErr)
	if n >= len(out) {
		out[len(out)-1] = '\x00'
		return -1
	}
	out[n] = '\x00'
	return 0
}

// TsnetSetDir points the node at its private state directory.
//
//export TsnetSetDir
func TsnetSetDir(sd C.int, str *C.char) C.int {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	s.s.Dir = C.GoString(str)
	return 0
}

// TsnetSetHostname names the node on the owner's mesh.
//
//export TsnetSetHostname
func TsnetSetHostname(sd C.int, str *C.char) C.int {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	s.s.Hostname = C.GoString(str)
	return 0
}

// TsnetSetAuthKey gives the node the owner's single-use preauth key.
//
//export TsnetSetAuthKey
func TsnetSetAuthKey(sd C.int, str *C.char) C.int {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	s.s.AuthKey = C.GoString(str)
	return 0
}

// TsnetSetControlURL points the node at the owner's own Headscale.
//
//export TsnetSetControlURL
func TsnetSetControlURL(sd C.int, str *C.char) C.int {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	s.s.ControlURL = C.GoString(str)
	return 0
}

// TsnetSetEphemeral marks the node as not keeping its key.
//
//export TsnetSetEphemeral
func TsnetSetEphemeral(sd C.int, e C.int) C.int {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	s.s.Ephemeral = e != 0
	return 0
}

// TsnetSetLogFD silences the node's logger (fd -1 discards every line).
//
//export TsnetSetLogFD
func TsnetSetLogFD(sd, fd C.int) C.int {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	if fd == -1 {
		s.s.Logf = logger.Discard
		return 0
	}
	f := os.NewFile(uintptr(fd), "logfd")
	s.s.Logf = func(format string, args ...any) {
		fmt.Fprintf(f, format, args...)
		fmt.Fprintf(f, "\n")
	}
	return 0
}

// RhydeskTsnetDialSocket connects through the node and returns the local end
// of a loopback pair carrying the connection, as a Winsock socket (64-bit,
// task rk3n step 1). -1 means failure.
//
//export RhydeskTsnetDialSocket
func RhydeskTsnetDialSocket(sd C.int, network, addr *C.char) C.longlong {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	tailnet, err := s.s.Dial(context.Background(), C.GoString(network), C.GoString(addr))
	if err != nil {
		s.recErr(err)
		return -1
	}
	hub, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		s.recErr(err)
		_ = tailnet.Close()
		return -1
	}
	local, err := winHubPair(tailnet, hub)
	if err != nil {
		s.recErr(err)
		_ = hub.Close()
		_ = tailnet.Close()
		return -1
	}
	fd, err := winSocket(local)
	if err != nil {
		s.recErr(err)
		_ = hub.Close()
		_ = tailnet.Close()
		_ = local.Close()
		return -1
	}
	winKeep(fd, local)
	return fd
}

// RhydeskTsnetListenSocket listens on the tailnet port and returns the handle
// RhydeskTsnetAcceptSocket accepts on, as a 64-bit Winsock socket (task rk3n
// step 1). -1 means failure.
//
//export RhydeskTsnetListenSocket
func RhydeskTsnetListenSocket(sd C.int, port C.int) C.longlong {
	s := getServer(sd)
	if s == nil {
		return -1
	}
	tailnet, err := s.s.Listen("tcp", ":"+strconv.Itoa(int(port)))
	if err != nil {
		s.recErr(err)
		return -1
	}
	hub, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		s.recErr(err)
		_ = tailnet.Close()
		return -1
	}
	listener := &winListener{
		tailnet: tailnet,
		hub:     hub,
		pending: make(chan net.Conn),
	}
	go func() {
		for {
			conn, err := tailnet.Accept()
			if err != nil {
				_ = hub.Close()
				close(listener.pending)
				return
			}
			listener.pending <- conn
		}
	}()
	fd, err := winListenerSocket(hub)
	if err != nil {
		s.recErr(err)
		_ = hub.Close()
		_ = tailnet.Close()
		return -1
	}
	winInit()
	winTables.mu.Lock()
	winTables.listeners[fd] = listener
	winTables.mu.Unlock()
	return fd
}

// RhydeskTsnetAcceptSocket takes the next tailnet connection of the listener
// and returns its local end as a Winsock socket, blocking until one arrives.
//
//export RhydeskTsnetAcceptSocket
func RhydeskTsnetAcceptSocket(listener C.longlong, connOut *C.longlong) C.int {
	winInit()
	winTables.mu.Lock()
	entry := winTables.listeners[listener]
	winTables.mu.Unlock()
	if entry == nil {
		return -1
	}
	tailnet, ok := <-entry.pending
	if !ok {
		return -1
	}
	local, err := winHubPair(tailnet, entry.hub)
	if err != nil {
		_ = tailnet.Close()
		return -1
	}
	fd, err := winSocket(local)
	if err != nil {
		_ = tailnet.Close()
		_ = local.Close()
		return -1
	}
	winKeep(fd, local)
	*connOut = fd
	return 0
}

// RhydeskTsnetCloseListener closes a listener handle rhYdesk is done with.
//
//export RhydeskTsnetCloseListener
func RhydeskTsnetCloseListener(fd C.longlong) C.int {
	winInit()
	winTables.mu.Lock()
	entry := winTables.listeners[fd]
	delete(winTables.listeners, fd)
	winTables.mu.Unlock()
	if entry == nil {
		return -1
	}
	_ = entry.hub.Close()
	_ = entry.tailnet.Close()
	return 0
}