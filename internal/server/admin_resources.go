package server

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"slices"
	"strconv"
	"time"

	"github.com/tsukiyoz/resona/internal/accounts"
	w "github.com/tsukiyoz/resona/internal/nativewire"
)

type AdminMember struct {
	ID              uint16            `json:"id"`
	Instance        string            `json:"instance"`
	Identity        string            `json:"identity"`
	Nickname        string            `json:"nickname"`
	Channel         uint16            `json:"channel"`
	Role            string            `json:"role"`
	Muted           bool              `json:"muted"`
	VoiceQueueDrops w.VoiceQueueDrops `json:"voice_queue_drops"`
}

type AdminChannel struct {
	ID          uint16 `json:"id"`
	Name        string `json:"name"`
	Description string `json:"description"`
	Bitrate     uint32 `json:"bitrate"`
	AdminOnly   bool   `json:"admin_only"`
}

type AdminSnapshot struct {
	Revision           uint64                   `json:"revision"`
	Identity           string                   `json:"identity"`
	Role               string                   `json:"role"`
	Capabilities       map[string]bool          `json:"capabilities"`
	Name               string                   `json:"name"`
	MaxClients         int                      `json:"max_clients"`
	DefaultChannel     uint16                   `json:"default_channel"`
	Channels           []AdminChannel           `json:"channels"`
	Members            []AdminMember            `json:"members"`
	Owner              string                   `json:"owner"`
	Admins             []string                 `json:"admins"`
	Bans               []Ban                    `json:"bans"`
	Settings           *ServerSettings          `json:"settings"`
	Accounts           []accounts.Account       `json:"accounts"`
	ConnectionPassword ConnectionPasswordStatus `json:"connection_password"`
	VoiceQueueDrops    w.VoiceQueueDrops        `json:"voice_queue_drops" doc:"Sum across currently connected members"`
}

func (s *Server) adminSnapshot(identity string) AdminSnapshot {
	s.mu.Lock()
	defer s.mu.Unlock()
	r, revision := s.config.Store.state()
	state := AdminSnapshot{Revision: revision, Identity: identity, Role: roleOf(r, identity), Name: s.config.Name, MaxClients: s.config.MaxClients, DefaultChannel: r.Channels.Default, Channels: []AdminChannel{}, Members: []AdminMember{}, Owner: r.Owner, Admins: r.Admins, Capabilities: make(map[string]bool)}
	for _, ch := range r.Channels.Channels {
		state.Channels = append(state.Channels, AdminChannel(ch))
	}
	state.Bans = r.Bans
	state.ConnectionPassword = s.passwordStatus
	state.Settings = r.Settings
	if r.Settings != nil {
		state.Name = r.Settings.Name
		state.MaxClients = r.Settings.MaxClients
	}
	for _, object := range []string{"channels", "members", "roles", "settings", "bans"} {
		state.Capabilities[object] = authorized(r, identity, object, "write", "member")
	}
	for _, p := range s.peers {
		if p.removed {
			continue
		}
		identity := p.principal()
		if identity == "" {
			identity = p.identity
		}
		drops := p.voiceOut.Drops()
		state.VoiceQueueDrops.Overwritten += drops.Overwritten
		state.VoiceQueueDrops.Expired += drops.Expired
		state.Members = append(state.Members, AdminMember{ID: p.member.ID, Instance: p.member.Instance, Identity: identity, Nickname: p.member.Nickname, Channel: p.member.Channel, Role: roleOf(r, p.principal()), Muted: p.member.Muted, VoiceQueueDrops: drops})
	}
	slices.SortFunc(state.Members, func(a, b AdminMember) int { return int(a.ID) - int(b.ID) })
	return state
}

func (a *AdminConsole) snapshot(ctx context.Context, identity string) AdminSnapshot {
	state := a.server.adminSnapshot(identity)
	state.Accounts, _ = a.server.config.Store.accounts.List(ctx)
	return state
}

// Register before reading the snapshot; coalescing wakeups always fetch current
// state. Slow browsers cannot accumulate history or block voice delivery.
func (a *AdminConsole) events(wr http.ResponseWriter, r *http.Request) {
	session, ok := a.authenticate(wr, r)
	if !ok {
		return
	}
	s := a.server
	wake := make(chan struct{}, 1)
	s.mu.Lock()
	if len(s.adminObservers) >= 64 {
		s.mu.Unlock()
		adminError(wr, 503, "资源订阅已满")
		return
	}
	if s.adminObservers == nil {
		s.adminObservers = make(map[chan struct{}]struct{})
	}
	s.adminObservers[wake] = struct{}{}
	s.mu.Unlock()
	defer func() { s.mu.Lock(); delete(s.adminObservers, wake); s.mu.Unlock() }()
	wr.Header().Set("Content-Type", "text/event-stream")
	wr.Header().Set("X-Accel-Buffering", "no")
	controller := http.NewResponseController(wr)
	write := func(event string, value any) bool {
		_ = controller.SetWriteDeadline(time.Now().Add(5 * time.Second))
		data, err := json.Marshal(value)
		if err != nil {
			return false
		}
		if _, err = fmt.Fprintf(wr, "event: %s\ndata: %s\n\n", event, data); err != nil {
			return false
		}
		return controller.Flush() == nil
	}
	if !write("state", a.snapshot(r.Context(), session.Identity)) {
		return
	}
	heartbeat := time.NewTicker(20 * time.Second)
	defer heartbeat.Stop()
	expires := time.NewTimer(time.Until(session.Expires))
	defer expires.Stop()
	for {
		select {
		case <-r.Context().Done():
			return
		case <-session.Done:
			write("expired", map[string]string{"error": "已退出登录"})
			return
		case <-expires.C:
			write("expired", map[string]string{"error": "登录已过期"})
			return
		case <-wake:
			if !a.sessionValid(r.Context(), session) {
				write("expired", map[string]string{"error": "权限或凭据已撤销"})
				return
			}
			if !write("state", a.snapshot(r.Context(), session.Identity)) {
				return
			}
		case <-heartbeat.C:
			if !a.sessionValid(r.Context(), session) {
				write("expired", map[string]string{"error": "权限或凭据已撤销"})
				return
			}
			if !write("heartbeat", struct{}{}) {
				return
			}
		}
	}
}

func adminFailure(wr http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, ErrPermission):
		adminError(wr, 403, "权限不足或已撤销")
	case errors.Is(err, ErrConflict):
		adminError(wr, 409, "配置已被其他操作修改，请刷新后重新核对")
	case errors.Is(err, ErrInvalid):
		adminError(wr, 400, "配置无效或已达到数量限制")
	case errors.Is(err, ErrNotFound):
		adminError(wr, 404, "对象已离线或不再存在")
	default:
		adminError(wr, 503, "操作结果尚未确认，请刷新状态后核对")
	}
}

type adminChannelInput struct {
	Revision    uint64 `json:"revision" minimum:"1" doc:"Revision from the last state snapshot."`
	Name        string `json:"name" required:"false"`
	Description string `json:"description" required:"false"`
	Bitrate     uint32 `json:"bitrate" required:"false"`
	AdminOnly   bool   `json:"admin_only" required:"false"`
	BeforeID    uint16 `json:"before_id" required:"false" doc:"Used only when reordering channels."`
}

type adminOKBody struct {
	OK bool `json:"ok"`
}

func (a *AdminConsole) channel(wr http.ResponseWriter, r *http.Request) {
	session, ok := a.authenticate(wr, r)
	if !ok {
		return
	}
	var v adminChannelInput
	if !adminDecode(wr, r, &v) {
		return
	}
	if v.Revision == 0 {
		adminFailure(wr, ErrInvalid)
		return
	}
	var id uint64
	var err error
	kind := uint8(w.CreateChannelKind)
	if path := r.PathValue("id"); path != "" {
		id, err = strconv.ParseUint(path, 10, 16)
		if err != nil || id == 0 {
			adminFailure(wr, ErrInvalid)
			return
		}
		kind = w.UpdateChannelKind
		if r.Method == "DELETE" {
			kind = w.DeleteChannelKind
		}
		if r.Method == "POST" {
			kind = w.ReorderChannelKind
		}
	}
	code, err := a.server.mutateChannelAt(r.Context(), session.Identity, v.Revision, kind, uint16(id), v.BeforeID, v.Name, v.Description, ChannelOptions{Bitrate: v.Bitrate, AdminOnly: v.AdminOnly})
	if code == w.OK {
		adminJSON(wr, 200, adminOKBody{OK: true})
		return
	}
	if errors.Is(err, ErrConflict) {
		adminFailure(wr, err)
		return
	}
	switch code {
	case w.PermissionDenied:
		adminFailure(wr, ErrPermission)
	case w.DefaultChannel:
		adminError(wr, 409, "默认频道必须保持普通且不能删除")
	case w.ChannelNotEmpty:
		adminError(wr, 409, "频道内仍有成员，不能删除")
	case w.WrongChannel:
		adminFailure(wr, ErrNotFound)
	case w.ChannelLimit, w.Rejected:
		adminFailure(wr, ErrInvalid)
	default:
		adminFailure(wr, err)
	}
}
