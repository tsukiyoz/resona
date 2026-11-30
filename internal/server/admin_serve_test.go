package server

import (
	"context"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	w "github.com/tsukiyoz/resona/internal/nativewire"
)

func TestServeWithAdminSeparatesAndReleasesListeners(t *testing.T) {
	store := testStore(t, t.TempDir())
	s, err := Listen("127.0.0.1:0", Config{Store: store, Name: "test", NoiseKey: []byte(strings.Repeat("k", 32)), Channels: []w.Channel{{ID: 1, Name: "Lobby"}}})
	if err != nil {
		t.Fatal(err)
	}
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	address := l.Addr().String()
	d, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		l.Close()
		t.Fatal(err)
	}
	docs := d.Addr().String()
	l.Close()
	d.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- s.ServeWithAdmin(ctx, address, "", docs) }()
	deadline := time.Now().Add(2 * time.Second)
	for {
		conn, err := net.DialTimeout("tcp", docs, 20*time.Millisecond)
		if err == nil {
			conn.Close()
			break
		}
		if time.Now().After(deadline) {
			cancel()
			t.Fatal("HTTP listener did not start")
		}
		time.Sleep(5 * time.Millisecond)
	}
	client := &http.Client{Timeout: time.Second}
	defer client.CloseIdleConnections()
	for _, tc := range []struct {
		address, path string
		status        int
	}{
		{address, "/admin/", 200},
		{address, adminBase + "/openapi.json", 404},
		{address, "/openapi.json", 404},
		{docs, "/", 200},
		{docs, "/openapi.json", 200},
		{docs, "/admin/", 404},
	} {
		response, err := client.Get("http://" + tc.address + tc.path)
		if err != nil {
			t.Fatal(err)
		}
		response.Body.Close()
		if response.StatusCode != tc.status {
			t.Errorf("GET %s%s: got %d, want %d", tc.address, tc.path, response.StatusCode, tc.status)
		}
	}
	cancel()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(4 * time.Second):
		t.Fatal("shutdown did not join workers")
	}
	for _, address := range []string{address, docs} {
		reopened, err := net.Listen("tcp", address)
		if err != nil {
			t.Fatal("HTTP listener leaked", err)
		}
		reopened.Close()
	}
}

func TestAdminStaticAssetsAreLocalAndProtectedByOrigin(t *testing.T) {
	s, owner, _ := channelTestServer(t)
	a, _, _ := testAdminLogin(t, s, owner.identity)
	for _, asset := range []string{"index.html", "app.js", "app.css", "icons.svg", "logo.svg"} {
		// The web assets intentionally need no session; private API data does.
		path := asset
		if asset == "index.html" {
			path = ""
		}
		response := httptest.NewRecorder()
		a.ServeHTTP(response, httptest.NewRequest("GET", testAdminOrigin+"/admin/"+path, nil))
		if response.Code != 200 || response.Header().Get("Content-Security-Policy") == "" {
			t.Fatal(asset, response.Code)
		}
		data, err := adminAssets.ReadFile("web/" + asset)
		if err != nil || len(data) == 0 {
			t.Fatal(asset, err)
		}
		if asset == "index.html" && strings.Contains(string(data), "https://") {
			t.Fatal("runtime CDN dependency")
		}
	}
}
