package server

import (
	"context"
	"crypto/rand"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"reflect"
	"sort"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/tsukiyoz/resona/internal/accounts"
	"github.com/tsukiyoz/resona/internal/nativeidentity"
	w "github.com/tsukiyoz/resona/internal/nativewire"
	"github.com/tsukiyoz/resona/internal/serverauth"
)

const (
	DefaultVoiceQueueSlots = 16
	MaxVoiceQueueSlots     = 256
)

type Config struct {
	Chat            ChatConfig
	Store           *Store
	NoiseKey        []byte
	Name            string
	Channels        []w.Channel
	MaxClients      int
	VoiceQueueSlots int
}
type Server struct {
	passwordAuth      *serverauth.Server
	passwordMu        sync.Mutex
	passwordStatus    ConnectionPasswordStatus
	accountGate       chan struct{}
	accountBucket     bucket
	chat              *chatStore
	channelMu         sync.Mutex
	deletingChannel   uint16
	defaultChannel    uint16
	resourceRevision  uint64
	listener          w.Listener
	config            Config
	mu                sync.Mutex
	peers             map[uint16]*peer
	slotEpochs        map[uint16]uint32
	next              uint32
	wg                sync.WaitGroup
	adminObservers    map[chan struct{}]struct{}
	pendingMaxClients int
}
type peer struct {
	temporaryChannel uint16
	logger           *slog.Logger
	receivePokes     bool
	pokeSend         bucket
	pokeReceive      bucket
	account          accounts.Proof
	accountExpires   time.Time
	accountBucket    bucket
	removed          bool
	chatGeneration   uint64
	chatCancel       context.CancelFunc
	chatWake         chan struct{}
	chatOut          chan []byte
	watch            w.WatchResources
	lastState        *w.State
	revision         uint64
	identity         string
	conn             w.Connection
	stream           w.Stream
	member           w.Member
	epoch            uint32
	out              chan []byte
	voiceOut         *w.VoiceRing
	done             chan struct{}
	commandBucket    bucket
	voiceBucket      bucket
}
type bucket struct {
	at     time.Time
	tokens float64
}

func (b *bucket) take(rate, burst float64) bool {
	now := time.Now()
	if b.at.IsZero() {
		b.tokens = burst
	} else {
		b.tokens = min(burst, b.tokens+now.Sub(b.at).Seconds()*rate)
	}
	b.at = now
	if b.tokens < 1 {
		return false
	}
	b.tokens--
	return true
}

func Listen(address string, cfg Config) (*Server, error) {
	if cfg.VoiceQueueSlots == 0 {
		cfg.VoiceQueueSlots = DefaultVoiceQueueSlots
	}
	if cfg.VoiceQueueSlots < 1 || cfg.VoiceQueueSlots > MaxVoiceQueueSlots {
		return nil, fmt.Errorf("voice queue slots must be between 1 and %d", MaxVoiceQueueSlots)
	}
	if cfg.Store != nil {
		cfg.Channels = cfg.Store.snapshot().Channels.Channels
	}
	if cfg.MaxClients == 0 {
		cfg.MaxClients = w.MaxMembers
	}
	if cfg.MaxClients < 1 || cfg.MaxClients > w.MaxMembers || !validName(cfg.Name, 100) || len(cfg.Channels) == 0 || len(cfg.Channels) > w.MaxChannels {
		return nil, errors.New("invalid server configuration")
	}
	seen := map[uint16]bool{}
	channelBytes := 0
	for _, ch := range cfg.Channels {
		if ch.ID == 0 || seen[ch.ID] || !validName(ch.Name, 100) || !utf8.ValidString(ch.Description) || len(ch.Description) > 1024 {
			return nil, errors.New("invalid channel configuration")
		}
		seen[ch.ID] = true
		channelBytes += len(ch.Name) + len(ch.Description)
	}
	// Leave room for the largest bounded membership snapshot in a control frame.
	if channelBytes > 16*1024 {
		return nil, errors.New("channel configuration exceeds snapshot budget")
	}
	cfg.Channels = append([]w.Channel(nil), cfg.Channels...)
	owned := cfg.Store == nil
	if owned {
		var err error
		cfg.Store, err = OpenStore(cfg.Chat, "", cfg.Channels)
		if err != nil {
			return nil, err
		}
	}
	authCtx, cancelAuth := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancelAuth()
	password, err := cfg.Store.readPassword(authCtx)
	if err != nil {
		if owned {
			cfg.Store.Close()
		}
		return nil, err
	}
	if err := cfg.Store.initializeSettings(cfg.Name, cfg.MaxClients); err != nil {
		if owned {
			cfg.Store.Close()
		}
		return nil, err
	}
	persisted := cfg.Store.snapshot().Settings
	cfg.Name, cfg.MaxClients = persisted.Name, persisted.MaxClients
	l, err := w.ListenNoise(address, cfg.NoiseKey, w.MaxMembers)
	if err != nil {
		if owned {
			cfg.Store.Close()
		}
		return nil, err
	}
	cfg.Channels = cfg.Store.snapshot().Channels.Channels
	return &Server{listener: l, config: cfg, passwordAuth: password.auth, passwordStatus: password.status(), chat: cfg.Store.chat, defaultChannel: cfg.Store.snapshot().Channels.Default, peers: map[uint16]*peer{}, accountGate: make(chan struct{}, 1)}, nil
}
func (s *Server) Addr() net.Addr { return s.listener.Addr() }

// Serve owns every accepted connection and joins all relay workers on shutdown.
func (s *Server) Serve(ctx context.Context) error {
	ctx, cancelAll := context.WithCancel(ctx)
	slots := make(chan struct{}, w.MaxMembers)
	stop := context.AfterFunc(ctx, func() { _ = s.listener.Close() })
	defer stop()
	watchDone := make(chan error, 1)
	go func() {
		err := s.config.Store.watch(ctx, s.applyResources)
		watchDone <- err
		if err != nil {
			cancelAll()
		}
	}()
	defer func() { cancelAll(); _ = s.listener.Close(); s.wg.Wait(); s.config.Store.Close() }()
	for {
		c, err := s.listener.Accept(ctx)
		if err != nil {
			canceled := ctx.Err() != nil
			cancelAll()
			watchErr := <-watchDone
			if watchErr != nil {
				return watchErr
			}
			if canceled {
				return nil
			}
			return err
		}
		select {
		case slots <- struct{}{}:
		default:
			_ = c.CloseWithError(1, "server full")
			continue
		}
		s.wg.Add(1)
		go func() { defer s.wg.Done(); defer func() { <-slots }(); s.servePeer(ctx, c) }()
	}
}

func (s *Server) allocateMemberIDLocked() (uint16, uint32, bool) {
	for range 65535 {
		if s.next >= 65535 {
			s.next = 0
		}
		s.next++
		id := uint16(s.next)
		if _, busy := s.peers[id]; busy {
			continue
		}
		prev := s.slotEpochs[id]
		if prev == ^uint32(0) {
			continue
		}
		if s.slotEpochs == nil {
			s.slotEpochs = map[uint16]uint32{}
		}
		epoch := prev + 1
		s.slotEpochs[id] = epoch
		return id, epoch, true
	}
	return 0, 0, false
}

func (s *Server) servePeer(ctx context.Context, c w.Connection) {
	stop := context.AfterFunc(ctx, func() { _ = c.CloseWithError(0, "server stopping") })
	defer stop()
	defer c.CloseWithError(0, "session ended")
	setup, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	stream, err := c.AcceptStream(setup)
	if err != nil {
		return
	}
	_ = stream.SetDeadline(time.Now().Add(5 * time.Second))
	s.mu.Lock()
	auth := s.passwordAuth
	s.mu.Unlock()
	if auth == nil {
		_ = c.CloseWithError(w.AuthenticationFailed, "server authentication unavailable")
		return
	}
	if err = authenticateServer(auth, c, stream); err != nil {
		_ = c.CloseWithError(w.AuthenticationFailed, "server authentication failed")
		return
	}
	f, err := w.Read(stream)
	var hello w.Hello
	if err != nil || f.Kind != w.HelloKind || f.Request != 0 || w.Decode(f, &hello) != nil || !validName(hello.Nickname, 30) {
		return
	}
	if w.VerifyHello(c, hello) != nil {
		_ = c.CloseWithError(w.AuthenticationFailed, "identity authentication failed")
		return
	}
	if !c.SupportsDatagrams() {
		return
	}
	_ = stream.SetDeadline(time.Time{})
	p := &peer{conn: c, stream: stream, out: make(chan []byte, 16), voiceOut: w.NewVoiceRing(s.config.VoiceQueueSlots), done: make(chan struct{}), chatWake: make(chan struct{}, 1), chatOut: make(chan []byte, 4)}
	p.identity = nativeidentity.UID(hello.PublicKey)
	p.receivePokes = hello.ReceivePokes
	// Bootstrap only the current channel; the client explicitly lists what its UI needs.
	s.mu.Lock()
	// Admission and password publication share this short critical section;
	// neither network authentication nor secret-file IO holds the voice lock.
	if auth != s.passwordAuth {
		s.mu.Unlock()
		_ = c.CloseWithError(w.AuthenticationFailed, "server password changed")
		return
	}
	// Member IDs advance monotonically and wrap around 65535 while skipping online
	// peers; per-slot monotonic epochs and random Instances isolate reused IDs
	// across sessions and delayed voice datagrams.
	limit := s.config.MaxClients
	if settings := s.config.Store.snapshot().Settings; settings != nil {
		limit = settings.MaxClients
	}
	if s.pendingMaxClients > 0 {
		limit = min(limit, s.pendingMaxClients)
	}
	if len(s.peers) >= limit {
		s.mu.Unlock()
		_ = c.CloseWithError(5, "server full")
		return
	}
	if s.config.Store.Banned(p.identity) {
		s.mu.Unlock()
		_ = c.CloseWithError(w.MemberBanned, "membership revoked")
		return
	}
	memberID, epoch, ok := s.allocateMemberIDLocked()
	if !ok {
		s.mu.Unlock()
		_ = c.CloseWithError(5, "server full")
		return
	}
	p.epoch = epoch
	p.member = w.Member{ID: memberID, Channel: s.defaultChannel, Nickname: hello.Nickname, Instance: rand.Text(), Muted: true, Epoch: epoch}
	p.logger = connectionLogger(c, p.member)
	s.peers[p.member.ID] = p
	s.sendStateLocked(p, w.WelcomeKind, true)
	s.restartChatLocked(p)
	s.broadcastLocked(p)
	logger := p.identityLoggerLocked()
	s.mu.Unlock()
	connectedAt := time.Now()
	logger.Info("client connected")
	var workers sync.WaitGroup
	workers.Add(4)
	go func() { defer workers.Done(); s.chatLoop(p) }()
	go func() { defer workers.Done(); s.writeLoop(p) }()
	go func() { defer workers.Done(); s.voiceLoop(p) }()
	go func() { defer workers.Done(); w.SendVoiceRing(p.conn, p.voiceOut) }()
	defer func() {
		p.voiceOut.Close()
		_ = c.CloseWithError(0, "session ended")
		close(p.done)
		workers.Wait()
		s.mu.Lock()
		logger := p.identityLoggerLocked()
		if s.slotEpochs == nil {
			s.slotEpochs = map[uint16]uint32{}
		}
		s.slotEpochs[p.member.ID] = max(s.slotEpochs[p.member.ID], p.epoch)
		delete(s.peers, p.member.ID)
		s.broadcastLocked(nil)
		s.mu.Unlock()
		logPeerDisconnected(logger, connectedAt, p.voiceOut.Drops())
	}()
	for {
		f, err := w.Read(stream)
		if err != nil {
			return
		}
		if f.Request == 0 {
			return
		}
		s.mu.Lock()
		active := !p.removed && (p.account.UID == "" || time.Now().Before(p.accountExpires))
		s.mu.Unlock()
		if !active {
			_ = c.CloseWithError(w.AccountRevoked, "account session ended")
			return
		}
		if f.Kind == w.AccountKind {
			if !s.accountCommand(p, f) {
				return
			}
			continue
		}
		if f.Kind == w.PokeKind {
			if !s.pokeCommand(p, f) {
				return
			}
			continue
		}
		if f.Kind == w.ModerateMemberKind {
			if !s.moderationCommand(p, f) {
				return
			}
			continue
		}
		if f.Kind == w.WatchResourcesKind {
			var watch w.WatchResources
			if w.Decode(f, &watch) != nil || (watch.AllMembers && !watch.AllChannels) {
				return
			}
			s.mu.Lock()
			if !p.removed && p.commandBucket.take(10, 20) {
				p.watch = watch
				s.sendStateLocked(p, w.StateKind, true)
				s.enqueueLocked(p, w.ReplyKind, f.Request, w.Reply{Code: w.OK})
			} else {
				s.enqueueLocked(p, w.ReplyKind, f.Request, w.Reply{Code: w.RateLimited})
			}
			s.mu.Unlock()
			continue
		}
		if (f.Kind >= w.CreateChannelKind && f.Kind <= w.DeleteChannelKind) || f.Kind == w.ReorderChannelKind {
			if !s.channelCommand(p, f) {
				return
			}
			continue
		}
		if f.Kind == w.ClaimOwnerKind {
			var claim w.ClaimOwner
			if w.Decode(f, &claim) != nil {
				return
			}
			if !p.commandBucket.take(1, 3) {
				s.mu.Lock()
				s.enqueueLocked(p, w.ReplyKind, f.Request, w.Reply{Code: w.RateLimited})
				s.mu.Unlock()
				continue
			}
			code := uint8(w.OK)
			if p.principal() == "" || s.config.Store.claim(c.Context(), p.principal(), claim.Token) != nil {
				code = w.Rejected
			}
			s.mu.Lock()
			s.broadcastLocked(nil)
			s.enqueueLocked(p, w.ReplyKind, f.Request, w.Reply{Code: code})
			s.mu.Unlock()
			continue
		}
		var cmd w.Command
		if w.Decode(f, &cmd) != nil {
			return
		}
		if f.Kind == w.ChatKind {
			s.chatCommand(p, f, cmd)
			continue
		}
		if f.Kind == w.ChatSyncKind && cmd.Before != 0 {
			s.chatHistory(p, f, cmd)
			continue
		}
		s.mu.Lock()
		if p.removed {
			s.mu.Unlock()
			return
		}
		if !p.commandBucket.take(10, 20) {
			s.enqueueLocked(p, w.ReplyKind, f.Request, w.Reply{Code: w.RateLimited})
			s.mu.Unlock()
			continue
		}
		code := uint8(w.OK)
		switch f.Kind {
		case w.MoveKind:
			r := s.config.Store.snapshot()
			ch, found := channelByID(r, cmd.Channel)
			if !found || cmd.Channel == s.deletingChannel {
				code = w.WrongChannel
			} else if !canEnterChannel(r, p, ch) {
				code = w.PermissionDenied
			} else if p.member.Channel != cmd.Channel {
				if !s.movePeerLocked(p, cmd.Channel, false) {
					s.mu.Unlock()
					return
				}
				s.broadcastLocked(nil)
			}
		case w.ChatSyncKind:
			if cmd.Channel != p.member.Channel {
				code = w.WrongChannel
			} else {
				s.restartChatLocked(p)
			}
		case w.VoiceStateKind:
			if p.member.Muted != cmd.Muted || p.member.Deafened != cmd.Deafened {
				p.member.Muted = cmd.Muted
				p.member.Deafened = cmd.Deafened
				s.broadcastLocked(nil)
			}
		default:
			s.mu.Unlock()
			return
		}
		s.enqueueLocked(p, w.ReplyKind, f.Request, w.Reply{Code: code})
		s.mu.Unlock()
	}
}

func authenticateServer(auth *serverauth.Server, c w.Connection, stream w.Stream) error {
	binding, err := w.ChannelBinding(c)
	if err != nil {
		return err
	}
	return auth.Accept(stream, binding)
}

func (s *Server) stateLocked(p *peer) w.State {
	members := make([]w.Member, 0, len(s.peers))
	resources := s.config.Store.snapshot()
	for _, v := range s.peers {
		if v.removed {
			continue
		}
		if p.watch.AllMembers || v.member.Channel == p.member.Channel {
			member := v.member
			member.AccountUID = v.principal()
			member.ServerRole = roleOf(resources, v.principal())
			members = append(members, member)
		}
	}
	sort.Slice(members, func(i, j int) bool { return members[i].ID < members[j].ID })
	role, canClaim := s.config.Store.Status(p.principal())
	canClaim = canClaim && p.principal() != ""
	channels := s.config.Channels
	if !p.watch.AllChannels {
		channels = nil
		for _, ch := range s.config.Channels {
			if ch.ID == p.member.Channel {
				channels = append(channels, ch)
			}
		}
	}
	manage := s.config.Store.Allowed(p.principal(), "channels", "write", "*")
	return w.State{
		Name: s.config.Name, Self: p.member.ID, Epoch: p.epoch, Channels: channels, Members: members, IdentityUID: p.identity, AccountUID: p.principal(), AccountName: p.account.Username, ServerRole: role, CanClaimOwner: canClaim, CanManageChannels: manage, CanReorderChannels: manage, CanConfigureChannelAudio: manage, CanWatchResources: true, AllChannels: p.watch.AllChannels, AllMembers: p.watch.AllMembers, DefaultChannel: s.defaultChannel, CanPoke: true,
		CanModerateMembers: authorized(resources, p.principal(), "members", "write", "member"),
		CanKickAdmins:      authorized(resources, p.principal(), "members", "write", "admin"),
	}
}

// One shared KV informer feeds the existing per-session interest projection.
// Future admin transports must use the same validated mutation methods; raw KV
// edits that would orphan active members fail closed instead of breaking voice.
func (s *Server) applyResources(r resourceRecord, revision uint64) error {
	s.channelMu.Lock()
	defer s.channelMu.Unlock()
	s.mu.Lock()
	defer func() { s.mu.Unlock(); s.disconnectBanned() }()
	if revision <= s.resourceRevision {
		return nil
	}
	if err := s.config.Store.install(r, revision); err != nil {
		return err
	}
	// A local writer can already have observed a newer revision. Project the
	// newest cache, not the stale watch payload, even after a rejected command.
	r, revision = s.config.Store.state()
	if r.Settings != nil {
		s.mu.Unlock()
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		err := s.chat.configureRetention(ctx, *r.Settings)
		cancel()
		s.mu.Lock()
		if err != nil {
			return err
		}
		s.config.Name, s.config.MaxClients = r.Settings.Name, r.Settings.MaxClients
	}
	for _, p := range s.peers {
		found := false
		for _, ch := range r.Channels.Channels {
			found = found || ch.ID == p.member.Channel
		}
		if !found {
			return errors.New("resource update removed an occupied channel")
		}
	}
	s.config.Channels, s.resourceRevision = r.Channels.Channels, revision
	s.defaultChannel = r.Channels.Default
	s.enforceChannelAccessLocked(r)
	s.broadcastLocked(nil)
	return nil
}

// A scoped snapshot replaces prior resource state. Reliable stream ordering plus
// a per-session revision avoids a gap between listing and starting the watch.
func (s *Server) sendStateLocked(p *peer, kind uint8, force bool) {
	state := s.stateLocked(p)
	if !force && p.lastState != nil && reflect.DeepEqual(*p.lastState, state) {
		return
	}
	p.revision++
	state.Revision = p.revision
	s.enqueueLocked(p, kind, 0, state)
	// Keep the comparison snapshot immutable and independent of the wire revision.
	copy := state
	copy.Revision = 0
	p.lastState = &copy
}

func (s *Server) broadcastLocked(except *peer) {
	for _, p := range s.peers {
		if p != except && !p.removed {
			s.sendStateLocked(p, w.StateKind, false)
		}
	}
	s.signalAdminLocked()
}

func (s *Server) signalAdminLocked() {
	for wake := range s.adminObservers {
		select {
		case wake <- struct{}{}:
		default:
		}
	}
}

func (s *Server) enqueueLocked(p *peer, kind uint8, id uint32, value any) {
	b, err := w.Pack(kind, id, value)
	if err != nil {
		_ = p.conn.CloseWithError(1, "state limit")
		return
	}
	select {
	case p.out <- b:
	default:
		_ = p.conn.CloseWithError(1, "slow control consumer")
	}
}

func (s *Server) writeLoop(p *peer) {
	for {
		select {
		case <-p.done:
			return
		case <-p.conn.Context().Done():
			return
		default:
		}
		var b []byte
		// Catch-up cannot fill the critical control queue. Reuse this writer and
		// prefer queued state/replies before taking another bounded chat frame.
		select {
		case b = <-p.out:
		default:
			select {
			case <-p.done:
				return
			case <-p.conn.Context().Done():
				return
			case b = <-p.out:
			case b = <-p.chatOut:
			}
		}
		_ = p.stream.SetWriteDeadline(time.Now().Add(5 * time.Second))
		for len(b) > 0 {
			n, err := p.stream.Write(b)
			if err != nil || n == 0 {
				_ = p.conn.CloseWithError(1, "control write failed")
				return
			}
			b = b[n:]
		}
	}
}

func (s *Server) voiceLoop(p *peer) {
	type target struct {
		queue *w.VoiceRing
		epoch uint32
	}
	for {
		data, err := p.conn.ReceiveDatagram(p.conn.Context())
		if err != nil {
			return
		}
		at := time.Now()
		v, err := w.DecodeVoice(data, false)
		if err != nil {
			continue
		}
		s.mu.Lock()
		if p.principal() != "" && !at.Before(p.accountExpires) {
			s.mu.Unlock()
			_ = p.conn.CloseWithError(w.AccountRevoked, "account session expired")
			return
		}
		if p.removed || v.Epoch != p.epoch || p.member.Muted || !p.voiceBucket.take(60, 10) {
			s.mu.Unlock()
			continue
		}
		// Snapshot membership under the state lock; encoding and enqueueing belong
		// to the source loop, outside the shared server critical section.
		var targets [w.MaxMembers]target
		count := 0
		sender, epoch := p.member.ID, p.epoch
		for _, other := range s.peers {
			if other == p || other.removed || other.member.Channel != p.member.Channel || other.member.Deafened {
				continue
			}
			targets[count] = target{other.voiceOut, other.epoch}
			count++
		}
		s.mu.Unlock()
		for _, other := range targets[:count] {
			packet, _ := w.EncodeVoice(w.Voice{Epoch: other.epoch, SenderEpoch: epoch, Sender: sender, Sequence: v.Sequence, End: v.End, Data: v.Data}, true)
			other.queue.Push(w.QueuedVoice{Data: packet, At: at})
		}
	}
}

func validName(s string, maxRunes int) bool {
	return utf8.ValidString(s) && strings.TrimSpace(s) != "" && utf8.RuneCountInString(s) <= maxRunes && !strings.ContainsFunc(s, unicode.IsControl)
}
