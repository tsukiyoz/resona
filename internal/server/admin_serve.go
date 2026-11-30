package server

import (
	"context"
	"errors"
	"log/slog"
	"net"
	"net/http"
	"time"
)

// ServeWithAdmin binds the optional HTTP listeners before accepting voice clients
// and joins them on exit. An unexpected listener failure cancels the others.
func (s *Server) ServeWithAdmin(parent context.Context, address, origin, docsAddress string) error {
	abort := func(err error) error {
		_ = s.listener.Close()
		s.config.Store.Close()
		return err
	}
	if address == "" {
		if docsAddress != "" {
			return abort(errors.New("--admin-docs-listen requires --admin-listen"))
		}
		return s.Serve(parent)
	}
	listener, err := net.Listen("tcp", address)
	if err != nil {
		return abort(err)
	}
	defer listener.Close()
	if origin == "" {
		origin = "http://" + listener.Addr().String()
	}
	console, err := NewAdminConsole(s, origin)
	if err != nil {
		return abort(err)
	}
	var docs net.Listener
	if docsAddress != "" {
		docs, err = net.Listen("tcp", docsAddress)
		if err != nil {
			return abort(err)
		}
		defer docs.Close()
	}

	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	var servers []*http.Server
	done := make(chan error, 2)
	serve := func(l net.Listener, handler http.Handler) {
		h := &http.Server{Handler: handler, ReadHeaderTimeout: 5 * time.Second, ReadTimeout: 10 * time.Second, IdleTimeout: 60 * time.Second, MaxHeaderBytes: 16 << 10, BaseContext: func(net.Listener) context.Context { return ctx }}
		servers = append(servers, h)
		go func() {
			err := h.Serve(l)
			if errors.Is(err, http.ErrServerClosed) {
				err = nil
			}
			done <- err
			cancel()
		}()
	}
	serve(listener, console)
	slog.Info("admin listening", "address", listener.Addr().String(), "origin", origin)
	if docs != nil {
		serve(docs, newAdminDocs(console.openAPI))
		slog.Info("admin docs listening", "address", docs.Addr().String())
	}
	err = s.Serve(ctx)
	cancel()
	shutdown, stop := context.WithTimeout(context.Background(), 3*time.Second)
	defer stop()
	for _, h := range servers {
		if err := h.Shutdown(shutdown); err != nil {
			_ = h.Close()
		}
		err = errors.Join(err, <-done)
	}
	return err
}
