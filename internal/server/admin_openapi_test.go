package server

import (
	"bytes"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestAdminOpenAPI(t *testing.T) {
	s, owner, _ := channelTestServer(t)
	a, cookie, _ := testAdminLogin(t, s, owner.identity)
	docs := newAdminDocs(a.openAPI)
	got := httptest.NewRecorder()
	docs.ServeHTTP(got, httptest.NewRequest("GET", "http://localhost/openapi.json", nil))
	if got.Code != http.StatusOK || got.Header().Get("Content-Type") != "application/openapi+json" {
		t.Fatalf("spec: %d %v", got.Code, got.Header())
	}
	var spec struct {
		OpenAPI    string `json:"openapi"`
		Components struct {
			Schemas map[string]json.RawMessage `json:"schemas"`
		} `json:"components"`
		Paths map[string]map[string]struct {
			ID          string                     `json:"operationId"`
			Security    []map[string][]string      `json:"security"`
			RequestBody json.RawMessage            `json:"requestBody"`
			Responses   map[string]json.RawMessage `json:"responses"`
		} `json:"paths"`
	}
	if err := json.Unmarshal(got.Body.Bytes(), &spec); err != nil {
		t.Fatal(err)
	}
	wantPaths := map[string][]string{
		"/state": {"get"}, "/events": {"get"}, "/session": {"get"}, "/login": {"post"}, "/logout": {"post"},
		"/channels": {"post"}, "/channels/{id}": {"patch", "delete"}, "/channels/{id}/order": {"post"},
		"/roles/{identity}": {"put"}, "/members/{id}/{action}": {"post"}, "/bans/{identity}": {"post", "delete"},
		"/settings": {"put"}, "/server-password": {"put", "post"},
	}
	if spec.OpenAPI != "3.1.0" || len(spec.Paths) != len(wantPaths) {
		t.Fatalf("spec version=%s paths=%d, want 3.1.0 and %d paths", spec.OpenAPI, len(spec.Paths), len(wantPaths))
	}
	replace := strings.NewReplacer("{id}", "2", "{identity}", "account-uid", "{action}", "kick")
	ids := make(map[string]bool)
	for suffix, methods := range wantPaths {
		path := adminBase + suffix
		if len(spec.Paths[path]) != len(methods) {
			t.Errorf("%s: got %d operations, want %v", path, len(spec.Paths[path]), methods)
		}
		for _, method := range methods {
			op := spec.Paths[path][method]
			if op.ID == "" || ids[op.ID] || len(op.Responses["200"]) == 0 {
				t.Errorf("%s %s: missing or duplicate operation ID or success response", method, path)
			}
			ids[op.ID] = true
			upper := strings.ToUpper(method)
			if _, pattern := a.mux.Handler(httptest.NewRequest(upper, replace.Replace(path), nil)); pattern != upper+" "+path {
				t.Errorf("%s %s: live route matched %q", method, path, pattern)
			}
			if suffix == "/login" {
				if len(op.Security) != 0 || !bytes.Contains(op.Responses["200"], []byte("Set-Cookie")) {
					t.Error("login must be public and document its session cookie")
				}
				continue
			}
			if len(op.Security) != 1 {
				t.Errorf("%s %s: expected a single security requirement", method, path)
				continue
			}
			_, session := op.Security[0]["adminSession"]
			_, csrf := op.Security[0]["adminCSRF"]
			if !session || csrf != (method != "get") {
				t.Errorf("%s %s: incorrect session or CSRF requirement", method, path)
			}
		}
	}
	state := spec.Paths[adminBase+"/state"]["get"]
	patch := spec.Paths[adminBase+"/channels/{id}"]["patch"]
	if !bytes.Contains(spec.Paths[adminBase+"/events"]["get"].Responses["200"], []byte("text/event-stream")) {
		t.Fatal("events must document the streaming response")
	}
	if !bytes.Contains(patch.RequestBody, []byte("AdminChannelInput")) || !bytes.Contains(patch.Responses["409"], []byte("AdminErrorBody")) || !bytes.Contains(state.Responses["200"], []byte("AdminSnapshot")) {
		t.Fatal("missing request or response schema")
	}
	for _, typ := range []string{"AdminSnapshot", "AdminMember"} {
		if !bytes.Contains(spec.Components.Schemas[typ], []byte(`"voice_queue_drops":{"$ref":"#/components/schemas/VoiceQueueDrops"`)) &&
			!bytes.Contains(spec.Components.Schemas[typ], []byte(`"#/components/schemas/VoiceQueueDrops"`)) {
			t.Fatalf("%s is missing queue counters: %s", typ, spec.Components.Schemas[typ])
		}
	}

	got = adminRequest(a, "GET", "/state", "", "", cookie)
	want := httptest.NewRecorder()
	adminJSON(want, http.StatusOK, a.snapshot(t.Context(), owner.identity))
	if got.Code != want.Code || got.Header().Get("Content-Type") != want.Header().Get("Content-Type") || !bytes.Equal(got.Body.Bytes(), want.Body.Bytes()) {
		t.Fatalf("state response differs: %d %s", got.Code, got.Body)
	}
}

func TestAdminDocsOnlyServesDocumentation(t *testing.T) {
	docs := newAdminDocs([]byte(`{"openapi":"3.1.0"}`))
	for _, tc := range []struct {
		method, path, contains string
		status                 int
	}{
		{"GET", "/", `src="/swagger-ui-bundle.js"`, 200},
		{"GET", "/docs.js", "supportedSubmitMethods: []", 200},
		{"GET", "/swagger-ui.css", ".swagger-ui", 200},
		{"GET", "/swagger-ui-bundle.js", "SwaggerUIBundle", 200},
		{"GET", "/admin/", "", 404},
		{"GET", adminBase + "/state", "", 404},
		{"GET", adminBase + "/events", "", 404},
		{"POST", adminBase + "/login", "", 404},
		{"PATCH", adminBase + "/channels/2", "", 404},
		{"POST", "/openapi.json", "", 405},
	} {
		got := httptest.NewRecorder()
		docs.ServeHTTP(got, httptest.NewRequest(tc.method, tc.path, nil))
		if got.Code != tc.status || !strings.Contains(got.Body.String(), tc.contains) {
			t.Errorf("%s %s: got %d, want %d with %q", tc.method, tc.path, got.Code, tc.status, tc.contains)
		}
	}
}

func TestAdminHumaChannelPreservesHTTPContract(t *testing.T) {
	s, owner, _ := channelTestServer(t)
	a, cookie, csrf := testAdminLogin(t, s, owner.identity)
	_, revision := s.config.Store.state()
	valid := fmt.Sprintf(`{"revision":%d,"name":"Renamed","bitrate":32000}`, revision)
	for _, tc := range []struct {
		name, path, body, contentType, token string
		cookie                               *http.Cookie
		status                               int
	}{
		{"no session", "2", "{", "text/plain", csrf, nil, 401},
		{"bad CSRF", "2", "{", "text/plain", "wrong", cookie, 403},
		{"wrong content type", "2", valid, "text/plain", csrf, cookie, 415},
		{"unknown field", "2", fmt.Sprintf(`{"revision":%d,"unknown":true}`, revision), "application/json", csrf, cookie, 400},
		{"trailing value", "2", valid + "{}", "application/json", csrf, cookie, 400},
		{"over body limit", "2", valid + strings.Repeat(" ", 32<<10), "application/json", csrf, cookie, 400},
		{"invalid id", "65536", valid, "application/json", csrf, cookie, 400},
		{"updated", "2", valid, "application/json; charset=utf-8", csrf, cookie, 200},
		{"stale revision", "2", valid, "application/json", csrf, cookie, 409},
	} {
		t.Run(tc.name, func(t *testing.T) {
			r := httptest.NewRequest("PATCH", testAdminOrigin+adminBase+"/channels/"+tc.path, strings.NewReader(tc.body))
			r.Header.Set("Origin", testAdminOrigin)
			r.Header.Set("Content-Type", tc.contentType)
			r.Header.Set("X-CSRF-Token", tc.token)
			if tc.cookie != nil {
				r.AddCookie(tc.cookie)
			}
			got := httptest.NewRecorder()
			a.ServeHTTP(got, r)
			if got.Code != tc.status || got.Header().Get("Content-Type") != "application/json; charset=utf-8" {
				t.Fatalf("response: %d %v %s", got.Code, got.Header(), got.Body)
			}
			if tc.status == 200 {
				if got.Body.String() != "{\"ok\":true}\n" {
					t.Fatalf("success body: %s", got.Body)
				}
				return
			}
			var body map[string]string
			if err := json.Unmarshal(got.Body.Bytes(), &body); err != nil || len(body) != 1 || body["error"] == "" {
				t.Fatalf("error body: %s", got.Body)
			}
		})
	}
}
