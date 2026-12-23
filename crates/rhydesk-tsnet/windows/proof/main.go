// Copyright (c) rhYdesk contributors
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The Windows proof of the embedded mesh client (task rk3m, issue #5): one
// process, two tsnet nodes, the owner's own Headscale on the loopback
// interface, and one byte exchange over the mesh through the DLL rhYdesk
// ships - listen, dial, accept, echo, close. It links tailscale.dll by the
// same exports the Rust crate uses, so what it proves is the shipped binary,
// not a re-implementation.
//
// scripts/win-mesh-proof.sh stands the owner's Headscale up and runs this
// under wine; the exit code is the verdict.

//go:build windows

package main

/*
#include <stdlib.h>
#include "proof.h"

extern int RhydeskTsnetDialSocket(int sd, char *network, char *addr);
extern int RhydeskTsnetListenSocket(int sd, int port);
extern int RhydeskTsnetAcceptSocket(int listener, int *connOut);
extern int RhydeskTsnetCloseListener(int fd);
*/
import "C"

import (
	"fmt"
	"os"
	"strings"
	"syscall"
	"time"
	"unsafe"
)

// The proof talks to the Winsock handles the DLL hands back directly: Go's
// syscall package on Windows exposes no send/recv, so ws2_32 is called the way
// rhYdesk's own code does through its socket handles.
var (
	ws2      = syscall.NewLazyDLL("ws2_32.dll")
	sendProc = ws2.NewProc("send")
	recvProc = ws2.NewProc("recv")
)

func send(h syscall.Handle, b []byte) (int, error) {
	r, _, e := sendProc.Call(uintptr(h), uintptr(unsafe.Pointer(&b[0])), uintptr(len(b)), 0)
	if int(r) < 0 {
		return 0, e
	}
	return int(r), nil
}

func recv(h syscall.Handle, b []byte) (int, error) {
	r, _, e := recvProc.Call(uintptr(h), uintptr(unsafe.Pointer(&b[0])), uintptr(len(b)), 0)
	if int(r) < 0 {
		return 0, e
	}
	return int(r), nil
}

func main() {
	if len(os.Args) != 7 {
		fmt.Fprintf(os.Stderr, "usage: proof <dir-a> <dir-b> <control-url> <key-a> <key-b> <port>\n")
		os.Exit(2)
	}
	dirA, dirB, control, keyA, keyB := os.Args[1], os.Args[2], os.Args[3], os.Args[4], os.Args[5]
	port := atoi(os.Args[6])

	a := join(control, keyA, dirA, "mesh-a")
	b := join(control, keyB, dirB, "mesh-b")

	ipA := up(a, "the first node")
	listener := C.RhydeskTsnetListenSocket(a.sd, C.int(port))
	if listener < 0 {
		fail(a.sd, "the first node could not listen on the mesh")
	}
	up(b, "the second node")

	conn := C.RhydeskTsnetDialSocket(b.sd, C.CString("tcp"), C.CString(fmt.Sprintf("%s:%d", ipA, port)))
	if conn < 0 {
		fail(b.sd, "the second node could not dial the first over the mesh")
	}
	if _, err := send(syscall.Handle(conn), []byte("rhYdesk-mesh")); err != nil {
		fmt.Fprintf(os.Stderr, "the dial send failed: %v\n", err)
		os.Exit(1)
	}

	var accepted C.int
	if rc := C.RhydeskTsnetAcceptSocket(listener, &accepted); rc != 0 {
		fail(a.sd, "the first node could not accept the second's connection")
	}
	buf := make([]byte, 64)
	n, err := recv(syscall.Handle(accepted), buf)
	if err != nil || n <= 0 {
		fmt.Fprintf(os.Stderr, "the accept read failed: %v (n=%d)\n", err, n)
		os.Exit(1)
	}
	if string(buf[:n]) != "rhYdesk-mesh" {
		fmt.Fprintf(os.Stderr, "the bytes came back wrong: %q\n", buf[:n])
		os.Exit(1)
	}
	if _, err := send(syscall.Handle(accepted), buf[:n]); err != nil {
		fmt.Fprintf(os.Stderr, "the echo send failed: %v\n", err)
		os.Exit(1)
	}
	echo := make([]byte, 64)
	deadline := time.Now().Add(30 * time.Second)
	for {
		m, err := recv(syscall.Handle(conn), echo)
		if err == nil && m == len("rhYdesk-mesh") {
			break
		}
		if time.Now().After(deadline) {
			fmt.Fprintf(os.Stderr, "the echo never came back: %v (m=%d)\n", err, m)
			os.Exit(1)
		}
	}
	fmt.Printf("PROOF OK %s -> %s:%d over %s\n", ipA, ipA, port, control)
	C.RhydeskTsnetCloseListener(listener)
	closeNode(a)
	closeNode(b)
}

// node is one joined tsnet server, as the DLL hands it out.
type node struct {
	sd  C.int
	dir string
}

func join(control, key, dir, hostname string) node {
	sd := C.TsnetNewServer()
	if sd < 0 {
		fmt.Fprintf(os.Stderr, "no node could be allocated\n")
		os.Exit(1)
	}
	C.TsnetSetDir(sd, C.CString(dir))
	C.TsnetSetHostname(sd, C.CString(hostname))
	C.TsnetSetControlURL(sd, C.CString(control))
	C.TsnetSetAuthKey(sd, C.CString(key))
	return node{sd: sd, dir: dir}
}

// up registers the node and returns its tailnet address.
func up(n node, what string) string {
	if rc := C.TsnetUp(n.sd); rc != 0 {
		fail(n.sd, what+" could not join the owner's mesh")
	}
	buf := C.malloc(64)
	defer C.free(buf)
	if rc := C.TsnetGetIps(n.sd, (*C.char)(buf), 64); rc != 0 {
		fail(n.sd, what+" has no tailnet address")
	}
	ips := C.GoString((*C.char)(buf))
	ip := ips
	if comma := strings.IndexByte(ips, ','); comma >= 0 {
		ip = ips[:comma]
	}
	if ip == "" {
		fail(n.sd, what+" has no tailnet address")
	}
	return ip
}

func closeNode(n node) {
	_ = C.TsnetClose(n.sd)
}

func fail(sd C.int, what string) {
	buf := C.malloc(512)
	defer C.free(buf)
	C.TsnetErrmsg(sd, (*C.char)(buf), 512)
	fmt.Fprintf(os.Stderr, "%s: %s\n", what, C.GoString((*C.char)(buf)))
	os.Exit(1)
}

func atoi(s string) int {
	n := 0
	for _, c := range s {
		if c < '0' || c > '9' {
			fmt.Fprintf(os.Stderr, "the port must be a number: %s\n", s)
			os.Exit(2)
		}
		n = n*10 + int(c-'0')
	}
	return n
}