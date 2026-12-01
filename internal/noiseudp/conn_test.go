package noiseudp

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func pair(t testing.TB) (*Conn, *Conn, chan []byte, chan []byte) {
	t.Helper()
	key, err := GenerateKey()
	if err != nil {
		t.Fatal(err)
	}
	pub, _ := PublicKey(key)
	a, _ := handshake(true, pub)
	b, _ := handshake(false, key)
	m, _, _, err := a.WriteMessage(nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, _, err = b.ReadMessage(nil, m); err != nil {
		t.Fatal(err)
	}
	m, ab, ba, err := b.WriteMessage(nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	_, at, ar, err := a.ReadMessage(nil, m)
	if err != nil {
		t.Fatal(err)
	}
	q1, q2 := make(chan []byte, 256), make(chan []byte, 256)
	addr := &net.UDPAddr{}
	c1 := newConn(at, ar, addr, addr, func(p []byte) error { q1 <- append([]byte(nil), p...); return nil }, nil)
	c2 := newConn(ba, ab, addr, addr, func(p []byte) error { q2 <- append([]byte(nil), p...); return nil }, nil)
	t.Cleanup(func() { c1.fail(net.ErrClosed); c2.fail(net.ErrClosed); <-c1.done; <-c2.done })
	return c1, c2, q1, q2
}

func BenchmarkSendDatagram(b *testing.B) {
	for _, size := range []int{80, 1037} {
		b.Run(fmt.Sprint(size), func(b *testing.B) {
			a, _, _, _ := pair(b)
			a.sendRaw = func([]byte) error { return nil }
			data := make([]byte, size)
			b.ReportAllocs()
			b.SetBytes(int64(size))
			for b.Loop() {
				if err := a.SendDatagram(data); err != nil {
					b.Fatal(err)
				}
			}
		})
	}
}

func TestConcurrentDatagramSendPreservesPayloadsAndNonces(t *testing.T) {
	a, b, out, _ := pair(t)
	var writers sync.WaitGroup
	for i := 1; i <= 64; i++ {
		writers.Go(func() {
			data := bytes.Repeat([]byte{byte(i)}, i*16)
			if err := a.SendDatagram(data); err != nil {
				t.Error(err)
			}
			if !bytes.Equal(data, bytes.Repeat([]byte{byte(i)}, i*16)) {
				t.Error("send mutated caller payload")
			}
		})
	}
	writers.Wait()
	seen := make(map[byte]bool)
	for counter := uint32(1); counter <= 64; counter++ {
		packet := takePacket(t, out)
		if binary.BigEndian.Uint32(packet[1:5]) != counter {
			t.Fatal("concurrent sends reused or reordered a nonce")
		}
		data, _, _, ok := b.decryptPacket(packet, time.Now())
		if !ok || len(data) == 0 || seen[data[0]] || len(data) != int(data[0])*16 || !bytes.Equal(data, bytes.Repeat(data[:1], len(data))) {
			t.Fatal("encrypted send buffer was overwritten or payload corrupted")
		}
		seen[data[0]] = true
	}
	data := bytes.Repeat([]byte{0xa5}, maxPacket-21)
	if err := a.SendDatagram(data); err != nil {
		t.Fatal(err)
	}
	got, _, _, ok := b.decryptPacket(takePacket(t, out), time.Now())
	if !ok || !bytes.Equal(got, data) {
		t.Fatal("maximum packet corrupted")
	}
	if err := a.SendDatagram(append(data, 0)); err == nil || len(out) != 0 {
		t.Fatal("oversized datagram sent")
	}
}

func TestDatagramsAuthenticateReorderAndReplay(t *testing.T) {
	a, b, out, _ := pair(t)
	_ = a.SendDatagram([]byte("first"))
	p1 := <-out
	_ = a.SendDatagram([]byte("second"))
	p2 := <-out
	bad := append([]byte(nil), p2...)
	binary.BigEndian.PutUint32(bad[1:5], 900)
	b.receive(bad)
	if b.replay.highest != 0 {
		t.Fatal("unauthenticated counter advanced replay window")
	}
	b.receive(p2)
	b.receive(p1)
	b.receive(p1)
	if len(b.voices) != 2 {
		t.Fatal("lost reordered packet or accepted replay")
	}
	if string(<-b.voices) != "second" || string(<-b.voices) != "first" {
		t.Fatal("bad plaintext")
	}
	bad = append([]byte(nil), p2...)
	bad[0] = closing
	b.receive(bad)
	if b.ctx.Err() != nil {
		t.Fatal("unauthenticated close accepted")
	}
	_, other, _, _ := pair(t)
	other.receive(p1)
	if len(other.voices) != 0 {
		t.Fatal("old session packet accepted")
	}
}

func TestReliableControlRetriesWithoutDuplicateDelivery(t *testing.T) {
	a, b, ab, ba := pair(t)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	var droppedData, droppedACK atomic.Bool
	finished := make(chan struct{}, 2)
	go func() {
		defer func() { finished <- struct{}{} }()
		for {
			select {
			case <-ctx.Done():
				return
			case p := <-ab:
				if p[0] == control && !droppedData.Swap(true) {
					continue
				}
				b.receive(p)
			}
		}
	}()
	go func() {
		defer func() { finished <- struct{}{} }()
		for {
			select {
			case <-ctx.Done():
				return
			case p := <-ba:
				if p[0] == ack && !droppedACK.Swap(true) {
					continue
				}
				a.receive(p)
			}
		}
	}()
	t.Cleanup(func() { cancel(); <-finished; <-finished })
	data := bytes.Repeat([]byte("control-message"), 300)
	_ = a.SetWriteDeadline(time.Now().Add(4 * time.Second))
	_ = b.SetReadDeadline(time.Now().Add(4 * time.Second))
	done := make(chan error, 1)
	go func() { _, e := a.Write(data); done <- e }()
	got := make([]byte, len(data))
	if _, e := io.ReadFull(b, got); e != nil {
		t.Fatal(e)
	}
	if e := <-done; e != nil {
		t.Fatal(e)
	}
	if !bytes.Equal(data, got) || !droppedData.Load() || !droppedACK.Load() {
		t.Fatal("control corruption or missing fault injection")
	}
	_ = b.SetReadDeadline(time.Now().Add(30 * time.Millisecond))
	if _, e := b.Read(make([]byte, 1)); e == nil {
		t.Fatal("duplicate control delivered")
	}
}

func TestNonceBudgetAndReadCancellation(t *testing.T) {
	a, _, out, _ := pair(t)
	a.sendMu.Lock()
	a.counter = maxCounter - 2
	a.txConfirmed = false
	a.updateSent = time.Now()
	a.sendMu.Unlock()
	if e := a.SendDatagram([]byte{1}); e != nil {
		t.Fatal(e)
	}
	last := <-out
	if binary.BigEndian.Uint32(last[1:5]) != maxCounter-1 {
		t.Fatal("bad final counter")
	}
	if e := a.SendDatagram([]byte{2}); e == nil {
		t.Fatal("counter wrapped")
	}
	if len(out) != 0 {
		t.Fatal("packet sent after key limit")
	}
	_, b, _, _ := pair(t)
	done := make(chan error, 1)
	go func() { _, e := b.Read(make([]byte, 1)); done <- e }()
	_ = b.SetReadDeadline(time.Now().Add(10 * time.Millisecond))
	select {
	case e := <-done:
		if e == nil {
			t.Fatal("read deadline ignored")
		}
	case <-time.After(time.Second):
		t.Fatal("deadline did not wake read")
	}
}

func TestCookieAndCancelledHandshake(t *testing.T) {
	key, _ := GenerateKey()
	pub, _ := PublicKey(key)
	l, e := Listen("127.0.0.1:0", key, 2)
	if e != nil {
		t.Fatal(e)
	}
	defer l.Close()
	msg := bytes.Repeat([]byte{1}, 48)
	token := l.cookie("127.0.0.1:1", msg, 1)
	if bytes.Equal(token, l.cookie("127.0.0.1:2", msg, 1)) {
		t.Fatal("cookie not address bound")
	}
	msg[0]++
	if bytes.Equal(token, l.cookie("127.0.0.1:1", msg, 1)) {
		t.Fatal("cookie not handshake bound")
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if c, e := Dial(ctx, l.Addr().String(), pub); e == nil {
		c.Close()
		t.Fatal("cancelled dial succeeded")
	}
	wrong, _ := GenerateKey()
	wrongPub, _ := PublicKey(wrong)
	ctx, cancel = context.WithTimeout(context.Background(), 300*time.Millisecond)
	defer cancel()
	if _, e := Dial(ctx, l.Addr().String(), wrongPub); !errors.Is(e, ErrServerAuthentication) {
		t.Fatalf("wrong server key should fail without retry/fallback: %v", e)
	}
}

func TestPingEchoesEmptyAndEightByteTokensOnly(t *testing.T) {
	a, b, outA, outB := pair(t)
	if err := a.send(ping, nil); err != nil {
		t.Fatal(err)
	}
	b.receive(takePacket(t, outA))
	reply := takePacket(t, outB)
	if reply[0]&^keyPhase != pong {
		t.Fatalf("expected pong, got %d", reply[0]&^keyPhase)
	}
	body, _, _, ok := a.decryptPacket(reply, time.Now())
	if !ok || len(body) != 0 {
		t.Fatalf("expected empty pong, got ok=%v len=%d", ok, len(body))
	}

	token := []byte{1, 2, 3, 4, 5, 6, 7, 8}
	if err := a.send(ping, token); err != nil {
		t.Fatal(err)
	}
	b.receive(takePacket(t, outA))
	reply = takePacket(t, outB)
	body, _, _, ok = a.decryptPacket(reply, time.Now())
	if !ok || !bytes.Equal(body, token) {
		t.Fatalf("expected matching 8-byte pong token, got ok=%v body=%x", ok, body)
	}

	if err := a.send(ping, []byte{1, 2, 3, 4}); err != nil {
		t.Fatal(err)
	}
	b.receive(takePacket(t, outA))
	if len(outB) != 0 {
		t.Fatal("invalid-length ping must not elicit pong")
	}
}
