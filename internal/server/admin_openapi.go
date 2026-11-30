package server

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"reflect"
	"strconv"

	"github.com/danielgtaylor/huma/v2"
	"github.com/danielgtaylor/huma/v2/adapters/humago"
)

type adminIdentityKey struct{}

type adminStateOutput struct {
	ContentType string        `header:"Content-Type"`
	Body        AdminSnapshot `contentType:"application/json"`
}

func (a *AdminConsole) registerAdminAPI() ([]byte, error) {
	config := huma.DefaultConfig("Resona Admin API", "1.0.0")
	config.OpenAPIPath, config.DocsPath, config.SchemasPath = "", "", ""
	config.CreateHooks = nil // Keep the existing JSON shape, without a $schema field.
	config.OpenAPI.Info.Description = "Manage one Resona server. Send requests to the management listener, not the documentation port. Non-GET requests must match the configured Admin Origin. JSON request bodies are limited to 32 KiB."
	config.OpenAPI.Components.SecuritySchemes = map[string]*huma.SecurityScheme{
		"adminSession": {Type: "apiKey", In: "cookie", Name: "resona_admin"},
		"adminCSRF":    {Type: "apiKey", In: "header", Name: "X-CSRF-Token"},
	}
	api := humago.New(a.mux, config)
	schemas := api.OpenAPI().Components.Schemas
	errorBody := adminJSONContent(schemas.Schema(reflect.TypeFor[adminErrorBody](), true, ""))
	huma.Register(api, huma.Operation{
		OperationID: "get-admin-state",
		Method:      http.MethodGet,
		Path:        adminBase + "/state",
		Summary:     "Get the current server and account management state",
		Tags:        []string{"Server"},
		Security:    []map[string][]string{{"adminSession": {}}},
		Responses:   adminAPIErrorResponses(errorBody, 401, 403, 429),
		Middlewares: huma.Middlewares{func(ctx huma.Context, next func(huma.Context)) {
			r, w := humago.Unwrap(ctx)
			if session, ok := a.authenticate(w, r); ok {
				next(huma.WithValue(ctx, adminIdentityKey{}, session.Identity))
			}
		}},
	}, func(ctx context.Context, _ *struct{}) (*adminStateOutput, error) {
		return &adminStateOutput{
			ContentType: "application/json; charset=utf-8",
			Body:        a.snapshot(ctx, ctx.Value(adminIdentityKey{}).(string)),
		}, nil
	})

	a.registerAdminOperations(api, errorBody)

	spec, err := json.Marshal(api.OpenAPI())
	if err != nil {
		return nil, fmt.Errorf("encode admin OpenAPI: %w", err)
	}
	return spec, nil
}

func (a *AdminConsole) registerAdminOperations(api huma.API, errorBody map[string]*huma.MediaType) {
	schemas := api.OpenAPI().Components.Schemas
	jsonBody := func(t reflect.Type) map[string]*huma.MediaType {
		return adminJSONContent(schemas.Schema(t, true, ""))
	}
	register := func(op *huma.Operation, body reflect.Type, result *huma.Response, handler http.HandlerFunc, status ...int) {
		if op.Security != nil {
			status = append(status, http.StatusUnauthorized)
		}
		status = append(status, http.StatusForbidden)
		if op.Path != "/events" {
			status = append(status, http.StatusTooManyRequests)
		}
		if body != nil {
			op.RequestBody = &huma.RequestBody{Required: true, Content: jsonBody(body)}
			status = append(status, http.StatusBadRequest, http.StatusUnsupportedMediaType)
		}
		op.Path = adminBase + op.Path
		op.Responses = adminAPIErrorResponses(errorBody, status...)
		op.Responses["200"] = result
		api.OpenAPI().AddOperation(op)
		// Preserve the existing HTTP decoder, auth order, streaming and responses.
		api.Adapter().Handle(op, func(ctx huma.Context) {
			r, w := humago.Unwrap(ctx)
			handler(w, r)
		})
	}
	read := []map[string][]string{{"adminSession": {}}}
	write := []map[string][]string{{"adminSession": {}, "adminCSRF": {}}}
	pathParam := func(name, description string, schema *huma.Schema) *huma.Param {
		return &huma.Param{Name: name, In: "path", Required: true, Description: description, Schema: schema}
	}
	id := &huma.Schema{Type: "integer", Minimum: new(1.0), Maximum: new(65535.0)}
	channelID := []*huma.Param{pathParam("id", "Channel ID from the state snapshot.", id)}
	identity := &huma.Schema{Type: "string"}
	accountUID := []*huma.Param{pathParam("identity", "Registered account UID.", identity)}
	banIdentity := []*huma.Param{pathParam("identity", "Account UID or guest device identity.", identity)}
	memberAction := []*huma.Param{
		pathParam("id", "Online member ID from the state snapshot.", id),
		pathParam("action", "Moderation action.", &huma.Schema{Type: "string", Enum: []any{"move", "kick"}}),
	}
	ok := &huma.Response{Description: "Operation completed", Content: jsonBody(reflect.TypeFor[adminOKBody]())}
	session := jsonBody(reflect.TypeFor[adminSessionOutput]())
	cookie := func(description string) map[string]*huma.Param {
		return map[string]*huma.Param{"Set-Cookie": {Description: description, Schema: &huma.Schema{Type: "string"}}}
	}
	register(&huma.Operation{Method: http.MethodPost, Path: "/login", OperationID: "login-admin", Tags: []string{"Session"},
		Summary: "Sign in with an Owner or Admin account"}, reflect.TypeFor[adminLoginInput](),
		&huma.Response{Description: "Management session started", Content: session, Headers: cookie("Sets the HttpOnly management session cookie.")}, a.login, 401, 503)
	register(&huma.Operation{Method: http.MethodGet, Path: "/session", OperationID: "get-admin-session", Tags: []string{"Session"}, Security: read,
		Summary: "Read the active session and CSRF token"}, nil, &huma.Response{Description: "Active management session", Content: session}, a.sessionInfo)
	register(&huma.Operation{Method: http.MethodPost, Path: "/logout", OperationID: "logout-admin", Tags: []string{"Session"}, Security: write,
		Summary: "End the active management session"}, nil,
		&huma.Response{Description: "Management session ended", Content: ok.Content, Headers: cookie("Expires the management session cookie.")}, a.logout)
	register(&huma.Operation{Method: http.MethodGet, Path: "/events", OperationID: "watch-admin-state", Tags: []string{"Server"}, Security: read,
		Summary:     "Subscribe to management snapshots",
		Description: "Server-Sent Events. The initial and subsequent `state` events contain the same JSON as GET /state. `heartbeat` contains an empty object. `expired` contains an error message and ends the stream."}, nil,
		&huma.Response{Description: "Management event stream", Content: map[string]*huma.MediaType{"text/event-stream": {Schema: &huma.Schema{Type: "string"}}}}, a.events, 503)

	channelBody := reflect.TypeFor[adminChannelInput]()
	register(&huma.Operation{Method: http.MethodPost, Path: "/channels", OperationID: "create-admin-channel", Tags: []string{"Channels"}, Security: write,
		Summary: "Create a channel", Description: "Requires Admin or Owner. Supply the state revision and channel name."}, channelBody, ok, a.channel, 409, 503)
	register(&huma.Operation{Method: http.MethodPatch, Path: "/channels/{id}", OperationID: "update-admin-channel", Tags: []string{"Channels"}, Security: write, Parameters: channelID,
		Summary: "Update a channel", Description: "Requires Admin or Owner. Supply the state revision and new channel name. The default channel must remain open to all members."}, channelBody, ok, a.channel, 404, 409, 503)
	register(&huma.Operation{Method: http.MethodDelete, Path: "/channels/{id}", OperationID: "delete-admin-channel", Tags: []string{"Channels"}, Security: write, Parameters: channelID,
		Summary: "Delete an empty channel", Description: "Requires Admin or Owner. Send the state revision in a JSON body. The default channel cannot be deleted."}, channelBody, ok, a.channel, 404, 409, 503)
	register(&huma.Operation{Method: http.MethodPost, Path: "/channels/{id}/order", OperationID: "reorder-admin-channel", Tags: []string{"Channels"}, Security: write, Parameters: channelID,
		Summary: "Change a channel's position", Description: "Requires Admin or Owner. Send the state revision and the ID to place the channel before. Omit before_id or set it to zero to move it to the end."}, channelBody, ok, a.channel, 404, 409, 503)

	register(&huma.Operation{Method: http.MethodPost, Path: "/members/{id}/{action}", OperationID: "moderate-admin-member", Tags: []string{"Members"}, Security: write, Parameters: memberAction,
		Summary: "Move or kick a connected member", Description: "Requires Admin or Owner. Match the member's session instance. Only the Owner can moderate an Admin, and the Owner cannot be moderated."}, reflect.TypeFor[adminMemberInput](), ok, a.member, 404, 409, 503)
	register(&huma.Operation{Method: http.MethodPut, Path: "/roles/{identity}", OperationID: "set-admin-role", Tags: []string{"Roles"}, Security: write, Parameters: accountUID,
		Summary: "Grant or revoke the Admin role", Description: "Owner only. Set role to admin to grant or member to revoke. The Owner role is immutable."}, reflect.TypeFor[adminRoleInput](), ok, a.role, 404, 409, 503)
	register(&huma.Operation{Method: http.MethodPost, Path: "/bans/{identity}", OperationID: "create-admin-ban", Tags: []string{"Bans"}, Security: write, Parameters: banIdentity,
		Summary: "Ban an account or guest device", Description: "Owner only. The Owner cannot be banned."}, reflect.TypeFor[adminBanInput](), ok, a.ban, 409, 503)
	register(&huma.Operation{Method: http.MethodDelete, Path: "/bans/{identity}", OperationID: "delete-admin-ban", Tags: []string{"Bans"}, Security: write, Parameters: banIdentity,
		Summary: "Remove a ban", Description: "Owner only. Send the state revision in a JSON body."}, reflect.TypeFor[adminBanInput](), ok, a.ban, 409, 503)

	register(&huma.Operation{Method: http.MethodPut, Path: "/settings", OperationID: "update-admin-settings", Tags: []string{"Server"}, Security: write,
		Summary: "Update server settings and chat retention", Description: "Owner only. Submit the complete settings object and state revision. The client limit cannot be set below the current number of connections."}, reflect.TypeFor[adminSettingsInput](), ok, a.settings, 409, 503)
	passwordBody := reflect.TypeFor[adminPasswordInput]()
	register(&huma.Operation{Method: http.MethodPut, Path: "/server-password", OperationID: "set-admin-server-password", Tags: []string{"Connection password"}, Security: write,
		Summary: "Set the server connection password", Description: "Owner only. The connection password controls new voice connections and is separate from account passwords."}, passwordBody, ok, a.connectionPassword, 409, 503)
	register(&huma.Operation{Method: http.MethodPost, Path: "/server-password", OperationID: "reset-admin-server-password", Tags: []string{"Connection password"}, Security: write,
		Summary: "Generate a new server connection password", Description: "Owner only. Omit password from the request. The generated password is returned once."}, passwordBody,
		&huma.Response{Description: "Connection password replaced", Content: jsonBody(reflect.TypeFor[adminPasswordOutput]())}, a.connectionPassword, 409, 503)
}

func adminJSONContent(schema *huma.Schema) map[string]*huma.MediaType {
	return map[string]*huma.MediaType{"application/json": {Schema: schema}}
}

func adminAPIErrorResponses(content map[string]*huma.MediaType, statuses ...int) map[string]*huma.Response {
	responses := make(map[string]*huma.Response, len(statuses))
	for _, status := range statuses {
		responses[strconv.Itoa(status)] = &huma.Response{Description: http.StatusText(status), Content: content}
	}
	return responses
}
