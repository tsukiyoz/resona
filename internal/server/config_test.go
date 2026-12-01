package server

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"fmt"
	"strings"
	"testing"
	"time"

	w "github.com/tsukiyoz/resona/internal/nativewire"
	"github.com/tsukiyoz/resona/internal/noiseudp"
)

func TestVoiceQueueConfiguration(t *testing.T) {
	for _, slots := range []int{0, 1, 32, MaxVoiceQueueSlots} {
		t.Run(fmt.Sprint(slots), func(t *testing.T) {
			s, err := Listen("127.0.0.1:0", Config{
				Store: testStore(t, t.TempDir()), Name: "Queue test",
				NoiseKey: []byte(strings.Repeat("k", 32)), VoiceQueueSlots: slots,
			})
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = s.listener.Close() })
			want := slots
			if want == 0 {
				want = 16
			}
			if s.config.VoiceQueueSlots != want {
				t.Fatalf("effective slots=%d want=%d", s.config.VoiceQueueSlots, want)
			}
		})
	}
	for _, slots := range []int{-1, MaxVoiceQueueSlots + 1} {
		if _, err := Listen("invalid-address", Config{VoiceQueueSlots: slots}); err == nil || !strings.Contains(err.Error(), "voice queue slots") {
			t.Fatalf("invalid capacity %d was not rejected before startup: %v", slots, err)
		}
	}
}

func TestAllocateMemberIDWrapsAndSkipsOnlinePeers(t *testing.T) {
	s := &Server{
		next:  65534,
		peers: map[uint16]*peer{1: {}, 3: {}},
	}
	id1, epoch1, ok := s.allocateMemberIDLocked()
	if !ok || id1 != 65535 || epoch1 != 1 {
		t.Fatalf("expected 65535 epoch 1, got %d epoch %d (%v)", id1, epoch1, ok)
	}
	id2, epoch2, ok := s.allocateMemberIDLocked()
	if !ok || id2 != 2 || epoch2 != 1 {
		t.Fatalf("expected wrap skipping online peer 1 to 2, got %d epoch %d (%v)", id2, epoch2, ok)
	}
	id3, epoch3, ok := s.allocateMemberIDLocked()
	if !ok || id3 != 4 || epoch3 != 1 {
		t.Fatalf("expected skip online peer 3 to 4, got %d epoch %d (%v)", id3, epoch3, ok)
	}
	s.next = 65534
	id4, epoch4, ok := s.allocateMemberIDLocked()
	if !ok || id4 != 65535 || epoch4 != 2 {
		t.Fatalf("expected reused 65535 epoch 2, got %d epoch %d (%v)", id4, epoch4, ok)
	}
}

func TestReusedMemberIDAdvancesEpochAgainstLateVoice(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	key := []byte(strings.Repeat("k", 32))
	s, err := Listen("127.0.0.1:0", Config{
		Store:    testStore(t, t.TempDir()),
		Name:     "Epoch reuse test",
		NoiseKey: key,
	})
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() { done <- s.Serve(ctx) }()
	t.Cleanup(func() {
		cancel()
		<-done
	})
	public, err := noiseudp.PublicKey(key)
	if err != nil {
		t.Fatal(err)
	}
	connect := func(name string) (w.Connection, w.Stream, w.State) {
		t.Helper()
		c, err := w.DialServer(ctx, s.Addr().String(), public, "")
		if err != nil {
			t.Fatal(err)
		}
		stream, err := c.OpenStreamSync(ctx)
		if err != nil {
			_ = c.CloseWithError(0, "failed")
			t.Fatal(err)
		}
		_ = stream.SetDeadline(time.Now().Add(5 * time.Second))
		_, priv, err := ed25519.GenerateKey(rand.Reader)
		if err != nil {
			t.Fatal(err)
		}
		hello := w.Hello{Nickname: name}
		if err := w.SignHello(c, priv, &hello); err != nil {
			t.Fatal(err)
		}
		if err := w.Write(stream, w.HelloKind, 0, hello); err != nil {
			t.Fatal(err)
		}
		f, err := w.Read(stream)
		var welcome w.State
		if err != nil || f.Kind != w.WelcomeKind || w.Decode(f, &welcome) != nil {
			t.Fatalf("welcome failed: %v", err)
		}
		return c, stream, welcome
	}
	readMemberState := func(stream w.Stream, wantID uint16, wantInstance string, wantPresent bool) w.Member {
		t.Helper()
		for {
			f, err := w.Read(stream)
			if err != nil {
				t.Fatal(err)
			}
			if f.Kind != w.StateKind {
				continue
			}
			var st w.State
			if err := w.Decode(f, &st); err != nil {
				t.Fatal(err)
			}
			var found *w.Member
			for i := range st.Members {
				if st.Members[i].ID == wantID {
					found = &st.Members[i]
					break
				}
			}
			if !wantPresent && found == nil {
				return w.Member{}
			}
			if wantPresent && found != nil && (wantInstance == "" || found.Instance == wantInstance) {
				return *found
			}
		}
	}

	listenerConn, listenerStream, listenerWelcome := connect("listener")
	t.Cleanup(func() { _ = listenerConn.CloseWithError(0, "done") })

	s.mu.Lock()
	s.next = 65534
	s.mu.Unlock()

	oldConn, oldStream, oldWelcome := connect("old-speaker")
	if oldWelcome.Self != 65535 {
		t.Fatalf("expected wrapped slot 65535, got %d", oldWelcome.Self)
	}
	var oldInstance string
	for _, m := range oldWelcome.Members {
		if m.ID == 65535 {
			oldInstance = m.Instance
		}
	}
	oldMember := readMemberState(listenerStream, 65535, oldInstance, true)
	if err := w.Write(oldStream, w.VoiceStateKind, 1, w.Command{Muted: false, Deafened: false}); err != nil {
		t.Fatal(err)
	}
	for {
		f, err := w.Read(oldStream)
		if err != nil {
			t.Fatal(err)
		}
		if f.Kind == w.ReplyKind && f.Request == 1 {
			break
		}
	}
	rawVoice, err := w.EncodeVoice(w.Voice{Epoch: oldWelcome.Epoch, Sequence: 1, Data: []byte("late-opus")}, false)
	if err != nil {
		t.Fatal(err)
	}
	if err := oldConn.SendDatagram(rawVoice); err != nil {
		t.Fatal(err)
	}
	relayedBytes, err := listenerConn.ReceiveDatagram(ctx)
	if err != nil {
		t.Fatal(err)
	}
	lateVoice, err := w.DecodeVoice(relayedBytes, true)
	if err != nil {
		t.Fatal(err)
	}
	if lateVoice.Sender != 65535 || lateVoice.SenderEpoch != oldMember.Epoch || lateVoice.Epoch != listenerWelcome.Epoch {
		t.Fatalf("unexpected relayed voice header: %+v", lateVoice)
	}

	_ = oldConn.CloseWithError(0, "bye")
	readMemberState(listenerStream, 65535, "", false)

	s.mu.Lock()
	s.next = 65534
	s.mu.Unlock()

	newConn, _, newWelcome := connect("new-member")
	t.Cleanup(func() { _ = newConn.CloseWithError(0, "done") })
	if newWelcome.Self != 65535 {
		t.Fatalf("expected reused slot 65535, got %d", newWelcome.Self)
	}
	var newInstance string
	for _, m := range newWelcome.Members {
		if m.ID == 65535 {
			newInstance = m.Instance
		}
	}
	newMember := readMemberState(listenerStream, 65535, newInstance, true)
	if newMember.Channel != oldMember.Channel {
		t.Fatalf("expected same default channel %d, got %d", oldMember.Channel, newMember.Channel)
	}
	if newMember.Epoch <= lateVoice.SenderEpoch {
		t.Fatalf("reused member ID 65535 did not advance epoch: late SenderEpoch=%d new Member.Epoch=%d", lateVoice.SenderEpoch, newMember.Epoch)
	}
}
