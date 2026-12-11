package vault_test

// The recorder of the HTTP API and of MCP: requests sent in order to the real
// handler over invented vaults, with what it answered and what was on disk after
// each one, written to tests/fixtures/go for the port to replay.
//
//	NOTEBOOK_RECORD=$PWD/tests/fixtures/go TZ=UTC go test ./internal/vault -run TestRecordExchanges -count=1

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"testing"
	"testing/fstest"
	"time"
	"unicode/utf8"

	"github.com/danielfrg/notebook/internal/httpapi"
	"github.com/danielfrg/notebook/internal/vault"
)

// The moment the files of the invented vaults were last changed, and the one
// that the files an exchange touches are stamped from, a second apart.
var (
	vaultTime = time.Date(2026, 7, 10, 12, 0, 0, 0, time.UTC)
	stampTime = time.Date(2026, 7, 10, 13, 0, 0, 0, time.UTC)
	clockTime = time.Date(2026, 7, 10, 14, 0, 0, 0, time.UTC)
)

type fill struct {
	Prefix string `json:"prefix"`
	Fill   string `json:"fill"`
	Size   int    `json:"size"`
	Suffix string `json:"suffix"`
}

func (f fill) bytes() []byte {
	return []byte(f.Prefix + strings.Repeat(f.Fill, f.Size) + f.Suffix)
}

// entry is a file, a folder or a link of an invented vault.
type entry struct {
	Path   string `json:"path"`
	Type   string `json:"type"` // file, dir or symlink
	Mode   string `json:"mode,omitempty"`
	Text   string `json:"text,omitempty"`
	Base64 string `json:"base64,omitempty"`
	Fill   *fill  `json:"fill,omitempty"`
	Target string `json:"target,omitempty"`
	// Seconds and nanoseconds after vaultTime.
	Seconds int `json:"seconds,omitempty"`
	Nanos   int `json:"nanos,omitempty"`
}

func (e entry) data() []byte {
	switch {
	case e.Fill != nil:
		return e.Fill.bytes()
	case e.Base64 != "":
		data, _ := base64.StdEncoding.DecodeString(e.Base64)
		return data
	}
	return []byte(e.Text)
}

func mode(s string, fallback fs.FileMode) fs.FileMode {
	if s == "" {
		return fallback
	}
	var m uint32
	fmt.Sscanf(s, "%o", &m)
	return fs.FileMode(m)
}

func build(t *testing.T, root string, entries []entry) {
	t.Helper()
	for _, e := range entries {
		p := filepath.Join(root, filepath.FromSlash(e.Path))
		switch e.Type {
		case "dir":
			if err := os.MkdirAll(p, 0o755); err != nil {
				t.Fatal(err)
			}
		case "symlink":
			os.MkdirAll(filepath.Dir(p), 0o755)
			if err := os.Symlink(e.Target, p); err != nil {
				t.Fatal(err)
			}
		default:
			os.MkdirAll(filepath.Dir(p), 0o755)
			if err := os.WriteFile(p, e.data(), 0o644); err != nil {
				t.Fatal(err)
			}
			at := vaultTime.Add(time.Duration(e.Seconds)*time.Second + time.Duration(e.Nanos))
			if err := os.Chtimes(p, at, at); err != nil {
				t.Fatal(err)
			}
		}
	}
	// Modes last: a folder that cannot be written is filled first.
	for _, e := range slices.Backward(entries) {
		if e.Mode != "" && e.Type != "symlink" {
			if err := os.Chmod(filepath.Join(root, filepath.FromSlash(e.Path)), mode(e.Mode, 0)); err != nil {
				t.Fatal(err)
			}
		}
	}
}

// op is something done to the disk between two requests, by another program as it were.
type op struct {
	Do     string `json:"do"` // write, remove, chmod, mkdir, symlink, rename, remove_vault, make_vault
	Vault  string `json:"vault"`
	Path   string `json:"path,omitempty"`
	Text   string `json:"text,omitempty"`
	Mode   string `json:"mode,omitempty"`
	Target string `json:"target,omitempty"`
}

type diskEntry struct {
	Vault  string `json:"vault"`
	Path   string `json:"path"`
	Type   string `json:"type"`
	Mode   string `json:"mode,omitempty"`
	Size   int64  `json:"size,omitempty"`
	SHA256 string `json:"sha256,omitempty"`
	Text   string `json:"text,omitempty"`
	Target string `json:"target,omitempty"`
}

type exchange struct {
	Name string `json:"name"`
	// Hold keeps the clock where it is; otherwise it moves on by three seconds first.
	Hold bool `json:"hold,omitempty"`
	Op   *op  `json:"op,omitempty"`

	Method     string      `json:"method,omitempty"`
	Path       string      `json:"path,omitempty"`
	Host       string      `json:"host,omitempty"`
	Headers    [][2]string `json:"headers,omitempty"`
	Body       string      `json:"body,omitempty"`
	BodyBase64 string      `json:"body_base64,omitempty"`
	BodyFill   *fill       `json:"body_fill,omitempty"`

	Status          int                 `json:"status,omitempty"`
	ResponseHeaders map[string][]string `json:"response_headers,omitempty"`
	ResponseBody    string              `json:"response_body,omitempty"`
	ResponseBase64  string              `json:"response_base64,omitempty"`
	// An answer too long to keep as it is: what is before and after its long run
	// of one character.
	ResponseFill *fill `json:"response_fill,omitempty"`

	// Disk is everything in the vaults after the exchange, when it is not what it was.
	Disk []diskEntry `json:"disk,omitempty"`
}

type recorder struct {
	t         *testing.T
	dirs      map[string]string
	order     []string
	server    *httptest.Server
	client    *http.Client
	clock     time.Time
	stamps    int
	exchanges []exchange
	lastDisk  string
}

func (r *recorder) snapshot() []diskEntry {
	var out []diskEntry
	for _, name := range r.order {
		root := r.dirs[name]
		filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
			if err != nil {
				return nil
			}
			rel, _ := filepath.Rel(root, p)
			rel = filepath.ToSlash(rel)
			info, err := os.Lstat(p)
			if err != nil {
				return nil
			}
			e := diskEntry{Vault: name, Path: rel}
			switch {
			case info.Mode()&fs.ModeSymlink != 0:
				e.Type = "symlink"
				e.Target, _ = os.Readlink(p)
			case info.IsDir():
				e.Type = "dir"
				e.Mode = fmt.Sprintf("%04o", info.Mode().Perm())
			default:
				e.Type = "file"
				e.Mode = fmt.Sprintf("%04o", info.Mode().Perm())
				e.Size = info.Size()
				data, err := os.ReadFile(p)
				if err != nil {
					e.SHA256 = "unreadable"
				} else if utf8.Valid(data) && len(data) < 4096 {
					e.Text = string(data)
					sum := sha256.Sum256(data)
					e.SHA256 = hex.EncodeToString(sum[:])
				} else {
					sum := sha256.Sum256(data)
					e.SHA256 = hex.EncodeToString(sum[:])
				}
			}
			out = append(out, e)
			return nil
		})
	}
	return out
}

// restamp gives every file that an exchange wrote a modification time that the
// replay can give it too: the next second after stampTime, in the order of the
// vaults and of the paths.
func (r *recorder) restamp() {
	for _, name := range r.order {
		root := r.dirs[name]
		var files []string
		filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
			if err == nil && d.Type().IsRegular() {
				files = append(files, p)
			}
			return nil
		})
		sort.Strings(files)
		for _, p := range files {
			info, err := os.Lstat(p)
			if err != nil {
				continue
			}
			if at := info.ModTime().UTC(); at.Year() == 2026 && at.Month() == 7 && at.Day() == 10 {
				continue
			}
			r.stamps++
			at := stampTime.Add(time.Duration(r.stamps) * time.Second)
			os.Chtimes(p, at, at)
		}
	}
}

func (r *recorder) finish(e exchange) {
	r.restamp()
	disk := r.snapshot()
	encoded, _ := json.Marshal(disk)
	if string(encoded) != r.lastDisk {
		r.lastDisk = string(encoded)
		e.Disk = disk
		if e.Disk == nil {
			e.Disk = []diskEntry{}
		}
	}
	r.exchanges = append(r.exchanges, e)
}

func (r *recorder) tick(hold bool) {
	if !hold {
		r.clock = r.clock.Add(3 * time.Second)
	}
}

func (r *recorder) do(name string, o op) {
	r.t.Helper()
	r.tick(false)
	p := filepath.Join(r.dirs[o.Vault], filepath.FromSlash(o.Path))
	var err error
	switch o.Do {
	case "write":
		err = os.WriteFile(p, []byte(o.Text), mode(o.Mode, 0o644))
	case "remove":
		err = os.RemoveAll(p)
	case "chmod":
		err = os.Chmod(p, mode(o.Mode, 0))
	case "mkdir":
		err = os.MkdirAll(p, 0o755)
	case "symlink":
		err = os.Symlink(o.Target, p)
	case "rename":
		err = os.Rename(p, filepath.Join(r.dirs[o.Vault], filepath.FromSlash(o.Target)))
	case "remove_vault":
		err = os.RemoveAll(r.dirs[o.Vault])
	case "make_vault":
		err = os.MkdirAll(r.dirs[o.Vault], 0o755)
	default:
		r.t.Fatalf("unknown op %q", o.Do)
	}
	if err != nil {
		r.t.Fatalf("%s: %v", name, err)
	}
	r.finish(exchange{Name: name, Op: &o})
}

type request struct {
	name    string
	method  string
	path    string
	host    string
	headers [][2]string
	body    string
	raw     []byte
	fill    *fill
	hold    bool
}

// The headers of an answer that are recorded. Date and Content-Length of JSON are
// the server's own business; Content-Length is kept for the files.
var recorded = []string{
	"Content-Type", "Cache-Control", "Allow", "Etag", "Location", "Referrer-Policy", "X-Content-Type-Options",
	"Content-Security-Policy", "Last-Modified", "Accept-Ranges", "Content-Range", "Content-Length", "Vary",
	"Access-Control-Allow-Origin", "Mcp-Session-Id", "Mcp-Protocol-Version", "Www-Authenticate", "Link", "Set-Cookie",
}

func (r *recorder) send(q request) *http.Response {
	r.t.Helper()
	r.tick(q.hold)
	body := []byte(q.body)
	if q.raw != nil {
		body = q.raw
	}
	if q.fill != nil {
		body = q.fill.bytes()
	}
	var reader io.Reader
	if len(body) > 0 {
		reader = bytes.NewReader(body)
	}
	req, err := http.NewRequest(q.method, r.server.URL, reader)
	if err != nil {
		r.t.Fatalf("%s: %v", q.name, err)
	}
	// The path goes as it is written here, whatever a URL parser makes of it.
	req.URL.Opaque = q.path
	if q.host == "" {
		q.host = "notes.example.com"
	}
	req.Host = q.host
	for _, h := range q.headers {
		req.Header.Add(h[0], h[1])
	}
	res, err := r.client.Do(req)
	if err != nil {
		r.t.Fatalf("%s: %v", q.name, err)
	}
	defer res.Body.Close()
	answer, err := io.ReadAll(res.Body)
	if err != nil {
		r.t.Fatalf("%s: %v", q.name, err)
	}
	e := exchange{
		Name: q.name, Hold: q.hold, Method: q.method, Path: q.path, Host: q.host, Headers: q.headers,
		Status: res.StatusCode, ResponseHeaders: map[string][]string{},
	}
	switch {
	case q.fill != nil:
		e.BodyFill = q.fill
	case q.raw != nil:
		e.BodyBase64 = base64.StdEncoding.EncodeToString(q.raw)
	default:
		e.Body = q.body
	}
	for _, name := range recorded {
		if values := res.Header.Values(name); len(values) > 0 {
			e.ResponseHeaders[name] = values
		}
	}
	if len(answer) > 64<<10 {
		e.ResponseFill = longRun(answer)
	} else if utf8.Valid(answer) {
		e.ResponseBody = string(answer)
	} else {
		e.ResponseBase64 = base64.StdEncoding.EncodeToString(answer)
	}
	r.finish(e)
	return res
}

// longRun writes a long answer as what is around its longest run of one byte.
func longRun(answer []byte) *fill {
	best, bestLen := 0, 0
	for i := 0; i < len(answer); {
		j := i
		for j < len(answer) && answer[j] == answer[i] {
			j++
		}
		if j-i > bestLen {
			best, bestLen = i, j-i
		}
		i = j
	}
	return &fill{Prefix: string(answer[:best]), Fill: string(answer[best : best+1]), Size: bestLen, Suffix: string(answer[best+bestLen:])}
}

type setup struct {
	Options httpapi.Options    `json:"-"`
	Vaults  map[string][]entry `json:"vaults"`
	Order   []string           `json:"order"`
}

func newRecorder(t *testing.T, options httpapi.Options, order []string, vaults map[string][]entry) *recorder {
	t.Helper()
	base, err := os.MkdirTemp(os.Getenv("NOTEBOOK_RECORD_TMP"), "nbrec")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		filepath.WalkDir(base, func(p string, d fs.DirEntry, err error) error {
			if err == nil && d.IsDir() {
				os.Chmod(p, 0o755)
			}
			return nil
		})
		os.RemoveAll(base)
	})
	r := &recorder{t: t, dirs: map[string]string{}, order: order, clock: clockTime}
	vault.SetNow(func() time.Time { return r.clock })
	t.Cleanup(func() { vault.SetNow(time.Now) })
	var opened []*vault.Vault
	for _, name := range order {
		r.dirs[name] = filepath.Join(base, name)
		if err := os.MkdirAll(r.dirs[name], 0o755); err != nil {
			t.Fatal(err)
		}
		build(t, r.dirs[name], vaults[name])
		v, err := vault.Open(name, r.dirs[name], vault.Options{ReadOnly: options.ReadOnly})
		if err != nil {
			t.Fatal(err)
		}
		opened = append(opened, v)
	}
	reg, err := vault.NewRegistry(opened...)
	if err != nil {
		t.Fatal(err)
	}
	assets := fstest.MapFS{
		"index.html":    {Data: []byte("<!doctype html><title>Notebook</title><main>Notebook</main>")},
		"assets/app.js": {Data: []byte("console.log('app')")},
	}
	r.server = httptest.NewServer(httpapi.NewHandler(assets, reg, options))
	t.Cleanup(func() {
		r.server.Close()
		reg.Close()
	})
	r.client = &http.Client{
		Transport:     &http.Transport{DisableCompression: true},
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}
	r.lastDisk = ""
	disk := r.snapshot()
	encoded, _ := json.Marshal(disk)
	r.lastDisk = string(encoded)
	return r
}

func (r *recorder) write(name string, options httpapi.Options, vaults map[string][]entry) {
	r.t.Helper()
	dir := os.Getenv("NOTEBOOK_RECORD")
	file := map[string]any{
		"settings": map[string]any{
			"readonly":          options.ReadOnly,
			"mcp_write":         options.MCPWrite,
			"mcp_allowed_hosts": options.MCPAllowedHosts,
			"mcp_exclude":       options.MCPExclude,
		},
		"order":     r.order,
		"vaults":    vaults,
		"exchanges": r.exchanges,
	}
	var out bytes.Buffer
	enc := json.NewEncoder(&out)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	if err := enc.Encode(file); err != nil {
		r.t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, name), out.Bytes(), 0o644); err != nil {
		r.t.Fatal(err)
	}
	r.t.Logf("%s: %d exchanges", name, len(r.exchanges))
}

// A one-pixel PNG, and bytes that are no image at all under an image's name.
var pixel, _ = base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==")

func b64(data []byte) string { return base64.StdEncoding.EncodeToString(data) }

func inventedVaults() map[string][]entry {
	longLine := strings.Repeat("lorem ipsum dolor sit amet ", 10) + "the needle is here" + strings.Repeat(" consectetur adipiscing elit", 10)
	return map[string][]entry{
		"notes": {
			{Path: "Welcome.md", Type: "file", Text: "\ufeff---\r\ntags: [demo, start]\r\naliases: [Home]\r\n---\r\n# Welcome\r\n\r\nNotebook synthetic fixture.\r\nSee [[Plan]] and [[Café Menu]].\r\n", Seconds: 10},
			{Path: "Projects/Plan.md", Type: "file", Text: "---\ntitle: \"Quarterly: Plan\"\ndate: 2026-07-01\ntags:\n  - project\n  - project/alpha\ncount: 3\nratio: 0.5\ndone: false\nowner: ~\nlinks: {wiki: \"https://example.com/a?b=<c>&d\"}\n---\n# Plan\n\nThe quarterly plan for the garden. #planning\n\n- [ ] Order seeds\n- [x] Draw the beds\n", Seconds: 20, Nanos: 500000000},
			{Path: "Projects/2026/Roadmap.md", Type: "file", Text: "# Roadmap\n\nPlan the roadmap. Plan again. plan plan plan.\n#project/beta #roadmap\n", Seconds: 30, Nanos: 123456789},
			{Path: "Projects/2026/Costs.md", Type: "file", Text: "---\ntags: finance, project\n---\nCosts of the plan: 100 & <200>.\n", Seconds: 31, Nanos: 120000000},
			{Path: "Daily/2026-07-01.md", Type: "file", Text: "Morning notes #daily\n\n```sh\n# not a tag\necho #also-not\n```\n\nWatered the tomatoes. `#inline-code` #garden\n", Seconds: 40},
			{Path: "Daily/2026-07-02.md", Type: "file", Text: "Second day. Nothing about gardens.\n#daily\n", Seconds: 41},
			{Path: "Ideas/Café Menu.md", Type: "file", Text: "# Café Menu\n\nCrème brûlée, jalapeño and PIÑA colada.\nEl ñandú corre.\n", Seconds: 50},
			{Path: "Ideas/Long Line.md", Type: "file", Text: "first line\n" + longLine + "\nñ" + strings.Repeat("é", 250) + " needle " + strings.Repeat("ü", 250) + "\nlast needle line\nfifth needle\n", Seconds: 51},
			{Path: "Ideas/Notes [draft] 100%, v2+.md", Type: "file", Text: "A name with marks: #odd-name\n", Seconds: 52},
			{Path: "Ideas/emoji 🎉.md", Type: "file", Text: "Party notes 🎉 #party\n", Seconds: 53},
			{Path: "Private/Diary.md", Type: "file", Text: "ExcludedSentinel: a private plan.\n#private-tag\n", Seconds: 60},
			{Path: "Private/Deep/More.md", Type: "file", Text: "ExcludedSentinel again.\n", Seconds: 61},
			{Path: "Projects/secret-plan.md", Type: "file", Text: "ExcludedSentinel by pattern. plan\n", Seconds: 62},
			{Path: "Modes/ReadOnly.md", Type: "file", Text: "A note nobody may write.\n", Mode: "0444", Seconds: 70},
			{Path: "Modes/Owner.md", Type: "file", Text: "A note only its owner reads.\n", Mode: "0600", Seconds: 71},
			{Path: "Modes/Group.md", Type: "file", Text: "A note the group writes.\n", Mode: "0664", Seconds: 72},
			{Path: "Modes/Everyone.md", Type: "file", Text: "A note everyone writes.\n", Mode: "0666", Seconds: 73},
			{Path: "Empty.md", Type: "file", Text: "", Seconds: 80},
			{Path: "NoNewline.md", Type: "file", Text: "no final newline", Seconds: 81},
			{Path: "Big.md", Type: "file", Fill: &fill{Prefix: "# Big\n", Fill: "0123456789abcdef", Size: 131072, Suffix: "\n"}, Seconds: 82},
			{Path: "Exact.md", Type: "file", Fill: &fill{Fill: "x", Size: 2 << 20}, Seconds: 83},
			{Path: "Binary.md", Type: "file", Base64: b64([]byte("not utf-8: \xff\xfe\n")), Seconds: 84},
			{Path: "Folder.md", Type: "dir"},
			{Path: "Folder.md/Inside.md", Type: "file", Text: "In a folder named like a note.\n", Seconds: 85},
			{Path: "Pics.png", Type: "dir"},
			{Path: "EmptyFolder", Type: "dir"},
			{Path: "EmptyFolder/Nested", Type: "dir"},
			{Path: "Attachments/pixel.png", Type: "file", Base64: b64(pixel), Seconds: 90},
			{Path: "Attachments/Photo.JPG", Type: "file", Base64: b64([]byte("\xff\xd8\xff\xe0 not really a jpeg")), Seconds: 91},
			{Path: "Attachments/page.png", Type: "file", Text: "<html><script>alert(1)</script></html>", Seconds: 92},
			{Path: "Attachments/anim.gif", Type: "file", Text: "GIF89a", Seconds: 93},
			{Path: "Attachments/vector.svg", Type: "file", Text: "<svg xmlns=\"http://www.w3.org/2000/svg\"/>", Seconds: 94},
			{Path: "Attachments/readme.txt", Type: "file", Text: "A text file the app does not list.\n", Seconds: 95},
			{Path: ".obsidian/app.json", Type: "file", Text: "{}\n", Seconds: 96},
			{Path: ".hidden.md", Type: "file", Text: "hidden plan\n", Seconds: 97},
			{Path: "Projects/.archive/Old.md", Type: "file", Text: "old plan\n", Seconds: 98},
			{Path: "Linked.md", Type: "symlink", Target: "Welcome.md"},
			{Path: "LinkedFolder", Type: "symlink", Target: "Projects"},
			{Path: "Outside.md", Type: "symlink", Target: "/etc/hosts"},
			{Path: "Attachments/linked.png", Type: "symlink", Target: "pixel.png"},
			{Path: "Dangling.md", Type: "symlink", Target: "nowhere.md"},
		},
		"work": {
			{Path: "Plan.md", Type: "file", Text: "# Work plan\n\nThe quarterly plan for the office.\n#project\n", Seconds: 20, Nanos: 500000000},
			{Path: "Meetings/Standup.md", Type: "file", Text: "---\ntags: [meeting]\n---\nStandup notes. Nothing planned.\n", Seconds: 100},
			{Path: "Meetings/Retro.md", Type: "file", Text: "Retro notes #meeting #retro\n", Seconds: 101},
		},
	}
}

const (
	jsonType = "application/json"
	mcpHost  = "localhost"
)

func (r *recorder) get(name, path string, headers ...[2]string) *http.Response {
	return r.send(request{name: name, method: "GET", path: path, headers: headers})
}

// change sends a request that changes something the way the app does: with its header and JSON.
func (r *recorder) change(name, method, path, body string, headers ...[2]string) *http.Response {
	all := [][2]string{{"X-Notebook", "1"}}
	if body != "" || method != "DELETE" {
		all = append(all, [2]string{"Content-Type", jsonType})
	}
	return r.send(request{name: name, method: method, path: path, headers: append(all, headers...), body: body})
}

func obj(pairs ...any) string {
	var b strings.Builder
	b.WriteByte('{')
	for i := 0; i < len(pairs); i += 2 {
		if i > 0 {
			b.WriteByte(',')
		}
		key, _ := json.Marshal(pairs[i])
		var value bytes.Buffer
		enc := json.NewEncoder(&value)
		enc.SetEscapeHTML(false)
		enc.Encode(pairs[i+1])
		b.Write(key)
		b.WriteByte(':')
		b.WriteString(strings.TrimSuffix(value.String(), "\n"))
	}
	b.WriteByte('}')
	return b.String()
}

func rev(content string) string {
	sum := sha256.Sum256([]byte(content))
	return hex.EncodeToString(sum[:])
}

func (r *recorder) mcp(name, body string, headers ...[2]string) *http.Response {
	all := [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json, text/event-stream"}}
	return r.send(request{name: name, method: "POST", path: "/mcp", host: mcpHost, headers: append(all, headers...), body: body})
}

var rpcID = 0

func (r *recorder) call(name, tool string, arguments string) *http.Response {
	rpcID++
	body := fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":"tools/call","params":{"name":%q,"arguments":%s}}`, rpcID, tool, arguments)
	return r.mcp("mcp "+tool+": "+name, body)
}

func (r *recorder) readRequests() {
	// Probes, the page and what the mux answers on its own.
	r.get("health", "/healthz")
	r.send(request{name: "health by address", method: "GET", path: "/healthz", host: "192.0.2.10:8080"})
	r.send(request{name: "health head", method: "HEAD", path: "/healthz"})
	r.send(request{name: "health post", method: "POST", path: "/healthz"})
	r.get("health with query", "/healthz?x=1")
	r.get("health trailing slash", "/healthz/")
	r.get("ready", "/readyz")
	r.send(request{name: "ready by address", method: "GET", path: "/readyz", host: "192.0.2.10:8080"})
	r.send(request{name: "ready head", method: "HEAD", path: "/readyz"})
	r.send(request{name: "ready delete", method: "DELETE", path: "/readyz"})
	r.get("page", "/")
	r.send(request{name: "page head", method: "HEAD", path: "/"})
	r.send(request{name: "page post", method: "POST", path: "/"})
	r.get("page with query", "/?vault=notes")
	r.get("index file", "/index.html")
	r.get("asset", "/assets/app.js")
	r.get("asset missing", "/assets/missing.js")
	r.get("favicon missing", "/favicon.svg")
	r.get("unknown path", "/notes/Welcome.md")
	r.send(request{name: "unknown path post", method: "POST", path: "/notes"})
	r.get("api root", "/api")
	r.get("api root slash", "/api/")
	r.get("api unknown", "/api/nothing")
	r.get("double slash", "/api//vaults")
	r.get("dot segment", "/api/./vaults")
	r.get("dot dot segment", "/api/vaults/../vaults")
	r.get("docs", "/api/docs")
	r.get("openapi", "/api/openapi.json")
	r.send(request{name: "options vaults", method: "OPTIONS", path: "/api/vaults"})
	r.send(request{name: "options with cors preflight", method: "OPTIONS", path: "/api/vaults/notes/note", headers: [][2]string{
		{"Origin", "https://other.example.com"}, {"Access-Control-Request-Method", "PUT"}, {"Access-Control-Request-Headers", "x-notebook"}}})
	r.get("get with foreign origin", "/api/vaults", [2]string{"Origin", "https://other.example.com"})

	// Vaults and listings.
	r.get("vaults", "/api/vaults")
	r.send(request{name: "vaults head", method: "HEAD", path: "/api/vaults"})
	r.get("vaults trailing slash", "/api/vaults/")
	r.get("vault alone", "/api/vaults/notes")
	res := r.get("files", "/api/vaults/notes/files")
	etag := res.Header.Get("Etag")
	r.get("files unchanged", "/api/vaults/notes/files", [2]string{"If-None-Match", etag})
	r.get("files unchanged weak", "/api/vaults/notes/files", [2]string{"If-None-Match", "W/" + etag})
	r.get("files unchanged in list", "/api/vaults/notes/files", [2]string{"If-None-Match", `"other", ` + etag + ` , "third"`})
	r.get("files star", "/api/vaults/notes/files", [2]string{"If-None-Match", "*"})
	r.get("files other tag", "/api/vaults/notes/files", [2]string{"If-None-Match", `"0000"`})
	r.get("files unquoted tag", "/api/vaults/notes/files", [2]string{"If-None-Match", strings.Trim(etag, `"`)})
	r.get("files empty tag", "/api/vaults/notes/files", [2]string{"If-None-Match", ""})
	r.get("files of work", "/api/vaults/work/files")
	r.get("files of unknown vault", "/api/vaults/nope/files")
	r.get("files of vault in capitals", "/api/vaults/Notes/files")
	r.get("files of escaped vault", "/api/vaults/no%74es/files")
	r.send(request{name: "files post without header", method: "POST", path: "/api/vaults/notes/files"})
	r.change("files post", "POST", "/api/vaults/notes/files", "{}")

	// Reading notes.
	note := func(name, query string) { r.get("note: "+name, "/api/vaults/notes/note"+query) }
	note("bom and crlf", "?path=Welcome.md")
	note("in folders", "?path=Projects/2026/Roadmap.md")
	note("escaped slash", "?path=Projects%2FPlan.md")
	note("spaces as plus", "?path=Ideas/Long+Line.md")
	note("spaces escaped", "?path=Ideas/Long%20Line.md")
	note("accents", "?path=Ideas/Caf%C3%A9%20Menu.md")
	note("accents decomposed", "?path=Ideas/Cafe%CC%81%20Menu.md")
	note("marks in the name", "?path=Ideas%2FNotes%20%5Bdraft%5D%20100%25%2C%20v2%2B.md")
	note("emoji", "?path=Ideas/emoji%20%F0%9F%8E%89.md")
	note("empty", "?path=Empty.md")
	note("no final newline", "?path=NoNewline.md")
	note("exactly 2 MiB", "?path=Exact.md")
	note("no path", "")
	note("empty path", "?path=")
	note("path twice", "?path=Welcome.md&path=Empty.md")
	note("other parameters", "?x=1&path=Welcome.md&y=2")
	note("missing", "?path=Missing.md")
	note("missing folder", "?path=Nowhere/Missing.md")
	note("under a note", "?path=Welcome.md/Inner.md")
	note("hidden", "?path=.hidden.md")
	note("hidden folder", "?path=Projects/.archive/Old.md")
	note("obsidian folder", "?path=.obsidian/app.json")
	note("dot dot", "?path=../Welcome.md")
	note("dot dot inside", "?path=Projects/../Welcome.md")
	note("dot dot escaped", "?path=%2e%2e%2FWelcome.md")
	note("dot", "?path=./Welcome.md")
	note("absolute", "?path=/Welcome.md")
	note("absolute outside", "?path=/etc/hosts")
	note("double slash", "?path=Projects//Plan.md")
	note("trailing slash", "?path=Projects/")
	note("backslash", "?path=Projects%5CPlan.md")
	note("control character", "?path=Wel%09come.md")
	note("line break", "?path=Welcome.md%0A")
	note("nul", "?path=Welcome.md%00")
	note("not utf-8", "?path=%FF.md")
	note("bad escape", "?path=%zz.md")
	note("path of 512 bytes", "?path="+strings.Repeat("ab/", 169)+"cd.md")
	note("path of 513 bytes", "?path="+strings.Repeat("ab/", 169)+"cde.md")
	note("name of 255 bytes", "?path="+strings.Repeat("a", 252)+".md")
	note("name of 256 bytes", "?path="+strings.Repeat("a", 253)+".md")
	note("not markdown", "?path=Attachments/readme.txt")
	note("image", "?path=Attachments/pixel.png")
	note("capital extension", "?path=Welcome.MD")
	note("folder", "?path=Projects")
	note("folder named like a note", "?path=Folder.md")
	note("inside folder named like a note", "?path=Folder.md/Inside.md")
	note("symlink", "?path=Linked.md")
	note("symlink to outside", "?path=Outside.md")
	note("dangling symlink", "?path=Dangling.md")
	note("through symlinked folder", "?path=LinkedFolder/Plan.md")
	note("over 2 MiB", "?path=Big.md")
	note("not utf-8 content", "?path=Binary.md")
	note("read only file", "?path=Modes/ReadOnly.md")
	note("semicolon in query", "?path=Welcome.md;x=1")
	r.get("note of unknown vault", "/api/vaults/nope/note?path=Welcome.md")
	r.get("note of work", "/api/vaults/work/note?path=Plan.md")
	r.send(request{name: "note head", method: "HEAD", path: "/api/vaults/notes/note?path=Welcome.md"})

	// Revisions.
	r.get("revision", "/api/vaults/notes/revision?path=Welcome.md")
	r.get("revision missing", "/api/vaults/notes/revision?path=Missing.md")
	r.get("revision hidden", "/api/vaults/notes/revision?path=.hidden.md")
	r.get("revision no path", "/api/vaults/notes/revision")
	r.get("revision over 2 MiB", "/api/vaults/notes/revision?path=Big.md")
	r.get("revision not utf-8", "/api/vaults/notes/revision?path=Binary.md")
	r.get("revision symlink", "/api/vaults/notes/revision?path=Linked.md")
	r.get("revision unknown vault", "/api/vaults/nope/revision?path=Welcome.md")
	r.change("revision post", "POST", "/api/vaults/notes/revision?path=Welcome.md", "{}")

	// Search.
	search := func(name, query string) { r.get("search: "+name, "/api/vaults/notes/search"+query) }
	search("one word", "?q=plan")
	search("capitals", "?q=PLAN")
	search("two words", "?q=plan+garden")
	search("phrase", "?q=%22quarterly+plan%22")
	search("phrase not there", "?q=%22plan+quarterly%22")
	search("accents", "?q=cafe+pina")
	search("accents typed", "?q=Caf%C3%A9")
	search("name and path", "?q=projects")
	search("name only", "?q=roadmap")
	search("long line", "?q=needle")
	search("frontmatter", "?q=finance")
	search("html in text", "?q=costs")
	search("nothing", "?q=zzzzzz")
	search("hidden notes", "?q=hidden")
	search("excluded are found by the api", "?q=ExcludedSentinel")
	search("limit 1", "?q=plan&limit=1")
	search("limit 0", "?q=plan&limit=0")
	search("limit negative", "?q=plan&limit=-3")
	search("limit 500", "?q=plan&limit=500")
	search("limit not a number", "?q=plan&limit=abc")
	search("limit decimal", "?q=plan&limit=1.5")
	search("limit empty", "?q=plan&limit=")
	search("empty", "?q=")
	search("blank", "?q=+++")
	search("quotes only", "?q=%22%22")
	search("no query", "")
	search("emoji", "?q=%F0%9F%8E%89")
	search("tag", "?q=%23daily")
	r.get("search of unknown vault", "/api/vaults/nope/search?q=plan")
	r.get("search of work", "/api/vaults/work/search?q=plan")

	// Images.
	raw := func(name, query string, headers ...[2]string) *http.Response {
		return r.get("raw: "+name, "/api/vaults/notes/raw"+query, headers...)
	}
	res = raw("png", "?path=Attachments/pixel.png")
	modified := res.Header.Get("Last-Modified")
	r.send(request{name: "raw: head", method: "HEAD", path: "/api/vaults/notes/raw?path=Attachments/pixel.png"})
	raw("capital extension", "?path=Attachments/Photo.JPG")
	raw("page under an image name", "?path=Attachments/page.png")
	raw("gif", "?path=Attachments/anim.gif")
	raw("range", "?path=Attachments/pixel.png", [2]string{"Range", "bytes=0-7"})
	raw("range suffix", "?path=Attachments/pixel.png", [2]string{"Range", "bytes=-4"})
	raw("range open", "?path=Attachments/pixel.png", [2]string{"Range", "bytes=60-"})
	raw("range beyond", "?path=Attachments/pixel.png", [2]string{"Range", "bytes=500-600"})
	raw("range malformed", "?path=Attachments/pixel.png", [2]string{"Range", "bytes=a-b"})
	raw("ranges", "?path=Attachments/anim.gif", [2]string{"Range", "bytes=0-1,4-5"})
	raw("not modified since", "?path=Attachments/pixel.png", [2]string{"If-Modified-Since", modified})
	raw("modified since long ago", "?path=Attachments/pixel.png", [2]string{"If-Modified-Since", "Mon, 01 Jan 2024 00:00:00 GMT"})
	raw("unmodified since long ago", "?path=Attachments/pixel.png", [2]string{"If-Unmodified-Since", "Mon, 01 Jan 2024 00:00:00 GMT"})
	raw("if none match star", "?path=Attachments/pixel.png", [2]string{"If-None-Match", "*"})
	raw("if range date", "?path=Attachments/pixel.png", [2]string{"Range", "bytes=0-3"}, [2]string{"If-Range", modified})
	raw("if range old date", "?path=Attachments/pixel.png", [2]string{"Range", "bytes=0-3"}, [2]string{"If-Range", "Mon, 01 Jan 2024 00:00:00 GMT"})
	raw("svg", "?path=Attachments/vector.svg")
	raw("text file", "?path=Attachments/readme.txt")
	raw("note", "?path=Welcome.md")
	raw("missing", "?path=Attachments/missing.png")
	raw("no path", "")
	raw("hidden", "?path=.obsidian/icon.png")
	raw("dot dot", "?path=../pixel.png")
	raw("folder named like an image", "?path=Pics.png")
	raw("symlink", "?path=Attachments/linked.png")
	raw("through symlinked folder", "?path=LinkedFolder/pixel.png")
	raw("path twice", "?path=Attachments/pixel.png&path=Attachments/anim.gif")
	raw("plus in path", "?path=Attachments/pi+xel.png")
	r.get("raw of unknown vault", "/api/vaults/nope/raw?path=Attachments/pixel.png")
	r.send(request{name: "raw post", method: "POST", path: "/api/vaults/notes/raw?path=Attachments/pixel.png", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}}, body: "{}"})
}

func (r *recorder) guardRequests() {
	welcome := "\ufeff---\r\ntags: [demo, start]\r\naliases: [Home]\r\n---\r\n# Welcome\r\n\r\nNotebook synthetic fixture.\r\nSee [[Plan]] and [[Café Menu]].\r\n"
	path := "/api/vaults/notes/note?path=Welcome.md"
	// Nothing below may write: the body would be a save without edits anyway.
	body := obj("content", welcome, "revision", rev(welcome))
	put := func(name string, headers ...[2]string) {
		r.send(request{name: "guard: " + name, method: "PUT", path: path, headers: headers, body: body})
	}
	x := [2]string{"X-Notebook", "1"}
	ct := [2]string{"Content-Type", jsonType}
	put("no header")
	put("no header but json", ct)
	put("header 0", [2]string{"X-Notebook", "0"}, ct)
	put("header true", [2]string{"X-Notebook", "true"}, ct)
	put("header with spaces", [2]string{"X-Notebook", " 1 "}, ct)
	put("header twice", x, [2]string{"X-Notebook", "2"}, ct)
	put("header in lower case", [2]string{"x-notebook", "1"}, ct)
	put("allowed", x, ct)
	put("same origin http", x, ct, [2]string{"Origin", "http://notes.example.com"})
	put("same origin https", x, ct, [2]string{"Origin", "https://notes.example.com"})
	put("same origin capitals", x, ct, [2]string{"Origin", "https://NOTES.example.COM"})
	put("same origin with slash", x, ct, [2]string{"Origin", "https://notes.example.com/"})
	put("origin with path", x, ct, [2]string{"Origin", "https://notes.example.com/page"})
	put("origin with query", x, ct, [2]string{"Origin", "https://notes.example.com?x=1"})
	put("origin with empty query", x, ct, [2]string{"Origin", "https://notes.example.com?"})
	put("origin with fragment", x, ct, [2]string{"Origin", "https://notes.example.com#x"})
	put("origin with user", x, ct, [2]string{"Origin", "https://user@notes.example.com"})
	put("origin with port", x, ct, [2]string{"Origin", "https://notes.example.com:8443"})
	put("origin other host", x, ct, [2]string{"Origin", "https://other.example.com"})
	put("origin subdomain", x, ct, [2]string{"Origin", "https://sub.notes.example.com"})
	put("origin null", x, ct, [2]string{"Origin", "null"})
	put("origin no scheme", x, ct, [2]string{"Origin", "notes.example.com"})
	put("origin other scheme", x, ct, [2]string{"Origin", "ftp://notes.example.com"})
	put("origin not a url", x, ct, [2]string{"Origin", "https://notes.example.com:port"})
	put("origin with spaces", x, ct, [2]string{"Origin", " https://notes.example.com"})
	put("origin twice", x, ct, [2]string{"Origin", "https://notes.example.com"}, [2]string{"Origin", "https://other.example.com"})
	r.send(request{name: "guard: host with port", method: "PUT", path: path, host: "notes.example.com:8080", body: body,
		headers: [][2]string{x, ct, {"Origin", "http://notes.example.com:8080"}}})
	r.send(request{name: "guard: host with port, origin without", method: "PUT", path: path, host: "notes.example.com:8080", body: body,
		headers: [][2]string{x, ct, {"Origin", "http://notes.example.com"}}})
	r.send(request{name: "guard: address host", method: "PUT", path: path, host: "192.0.2.10:8080", body: body,
		headers: [][2]string{x, ct, {"Origin", "http://192.0.2.10:8080"}}})
	put("no content type", x)
	put("text", x, [2]string{"Content-Type", "text/plain"})
	put("form", x, [2]string{"Content-Type", "application/x-www-form-urlencoded"})
	put("json with charset", x, [2]string{"Content-Type", "application/json; charset=utf-8"})
	put("json in capitals", x, [2]string{"Content-Type", "APPLICATION/JSON"})
	put("json with space", x, [2]string{"Content-Type", "application/json ; charset=utf-8"})
	put("problem json", x, [2]string{"Content-Type", "application/problem+json"})
	put("json with broken parameter", x, [2]string{"Content-Type", "application/json; charset"})
	put("json twice", x, [2]string{"Content-Type", "application/json, application/json"})
	put("empty content type", x, [2]string{"Content-Type", ""})

	// Bodies.
	send := func(name, method, p string, q request) {
		q.name, q.method, q.path = "guard: "+name, method, p
		if q.headers == nil {
			q.headers = [][2]string{x, ct}
		}
		r.send(q)
	}
	send("over 4 MiB", "PUT", path, request{fill: &fill{Prefix: `{"content":"`, Fill: "a", Size: 4 << 20, Suffix: `","revision":"x"}`}})
	send("exactly 4 MiB", "PUT", path, request{fill: &fill{Prefix: `{"content":"`, Fill: "a", Size: 4<<20 - 29, Suffix: `","revision":"x"}`}})
	send("over 4 MiB without header", "PUT", path, request{headers: [][2]string{ct}, fill: &fill{Prefix: `{"content":"`, Fill: "a", Size: 4 << 20, Suffix: `"}`}})
	send("not utf-8", "PUT", path, request{raw: []byte("{\"content\":\"\xff\",\"revision\":\"x\"}")})
	send("escaped lone surrogate", "PUT", path, request{body: `{"content":"\ud800","revision":"x"}`})
	send("delete without body or type", "DELETE", "/api/vaults/notes/entry?path=Missing.md", request{headers: [][2]string{x}})
	send("delete with body and no type", "DELETE", "/api/vaults/notes/entry?path=Missing.md", request{headers: [][2]string{x}, body: "{}"})
	send("delete with json body", "DELETE", "/api/vaults/notes/entry?path=Missing.md", request{body: "{}"})
	send("delete without header", "DELETE", "/api/vaults/notes/entry?path=Welcome.md", request{headers: [][2]string{}})
	send("post without body", "POST", "/api/vaults/notes/notes", request{})
	send("post without body or type", "POST", "/api/vaults/notes/notes", request{headers: [][2]string{x}})
	send("unknown api path without header", "POST", "/api/nothing", request{headers: [][2]string{ct}, body: "{}"})
	send("unknown api path", "POST", "/api/nothing", request{body: "{}"})
	send("api root", "POST", "/api", request{body: "{}"})
	send("patch", "PATCH", path, request{body: body})
	send("patch without header", "PATCH", path, request{headers: [][2]string{ct}, body: body})
	send("put on vaults", "PUT", "/api/vaults", request{body: "{}"})
	send("delete on note", "DELETE", path, request{headers: [][2]string{x}})
	send("post on docs", "POST", "/api/docs", request{body: "{}"})
	send("unknown method", "PURGE", path, request{body: body})
	send("unknown vault", "PUT", "/api/vaults/nope/note?path=Welcome.md", request{body: body})
	send("mcp is not guarded by the header", "POST", "/mcp", request{headers: [][2]string{ct}, body: "{}"})
}

func (r *recorder) writeRequests() {
	const notes = "/api/vaults/notes"
	put := func(name, p, body string) { r.change("save: "+name, "PUT", notes+"/note?path="+p, body) }
	roadmap := "# Roadmap\n\nPlan the roadmap. Plan again. plan plan plan.\n#project/beta #roadmap\n"
	edited := "# Roadmap\n\nEdited: <b>bold</b> & more \u2028 line.\r\nMixed endings\rhere\n\ttab ñandú 🎉\n"

	// What is wrong with the body.
	put("no body", "Projects/2026/Roadmap.md", "")
	put("not json", "Projects/2026/Roadmap.md", "content=x")
	put("cut json", "Projects/2026/Roadmap.md", `{"content":"x"`)
	put("null", "Projects/2026/Roadmap.md", "null")
	put("array", "Projects/2026/Roadmap.md", "[]")
	put("text", "Projects/2026/Roadmap.md", `"text"`)
	put("empty object", "Projects/2026/Roadmap.md", "{}")
	put("no revision", "Projects/2026/Roadmap.md", obj("content", edited))
	put("no content", "Projects/2026/Roadmap.md", obj("revision", rev(roadmap)))
	put("content is a number", "Projects/2026/Roadmap.md", `{"content":1,"revision":"x"}`)
	put("content is null", "Projects/2026/Roadmap.md", `{"content":null,"revision":"x"}`)
	put("revision is null", "Projects/2026/Roadmap.md", `{"content":"x","revision":null}`)
	put("another property", "Projects/2026/Roadmap.md", obj("content", edited, "revision", rev(roadmap), "extra", true))
	put("property in capitals", "Projects/2026/Roadmap.md", obj("Content", "caps\n", "Revision", rev(roadmap)))
	put("property in two cases", "Projects/2026/Roadmap.md", `{"content":"lower","CONTENT":"upper","revision":"x","Extra":1}`)
	put("property twice", "Projects/2026/Roadmap.md", `{"content":"first","content":"second","revision":"x"}`)
	put("text after the object", "Projects/2026/Roadmap.md", obj("content", edited, "revision", "x")+" trailing")
	put("two errors", "Projects/2026/Roadmap.md", `{"content":1,"extra":2}`)

	// Revisions.
	put("empty revision", "Projects/2026/Roadmap.md", obj("content", edited, "revision", ""))
	put("wrong revision", "Projects/2026/Roadmap.md", obj("content", edited, "revision", strings.Repeat("0", 64)))
	put("revision in capitals", "Projects/2026/Roadmap.md", obj("content", edited, "revision", strings.ToUpper(rev(roadmap))))
	put("without edits", "Projects/2026/Roadmap.md", obj("content", "caps\n", "revision", rev("caps\n")))
	put("saved", "Projects/2026/Roadmap.md", obj("content", edited, "revision", rev("caps\n")))
	r.get("save: read back", notes+"/note?path=Projects/2026/Roadmap.md")
	put("stale revision after the save", "Projects/2026/Roadmap.md", obj("content", "lost\n", "revision", rev(roadmap)))
	put("to empty", "Projects/2026/Roadmap.md", obj("content", "", "revision", rev(edited)))
	put("from empty", "Projects/2026/Roadmap.md", obj("content", "back\n", "revision", rev("")))
	r.do("save: another program changes the note", op{Do: "write", Vault: "notes", Path: "Projects/2026/Roadmap.md", Text: "changed elsewhere\n"})
	put("conflict with another program", "Projects/2026/Roadmap.md", obj("content", "mine\n", "revision", rev("back\n")))
	put("over the other program", "Projects/2026/Roadmap.md", obj("content", "mine\n", "revision", rev("changed elsewhere\n")))

	// Bytes are kept.
	welcome := "\ufeff---\r\ntags: [demo, start]\r\naliases: [Home]\r\n---\r\n# Welcome\r\n\r\nNotebook synthetic fixture.\r\nSee [[Plan]] and [[Café Menu]].\r\n"
	put("bom and crlf without edits", "Welcome.md", obj("content", welcome, "revision", rev(welcome)))
	put("bom and crlf edited", "Welcome.md", obj("content", welcome+"One more line.\r\n", "revision", rev(welcome)))
	put("no final newline kept", "NoNewline.md", obj("content", "still no final newline", "revision", rev("no final newline")))
	put("escapes in json", "Empty.md", `{"content":"tab\t quote\" backslash\\ slash\/ unicode \u00e9 \ud83c\udf89 nul \u0000 end","revision":"`+rev("")+`"}`)
	r.get("save: escapes read back", notes+"/note?path=Empty.md")

	// Modes are kept.
	put("read only file", "Modes/ReadOnly.md", obj("content", "Written anyway.\n", "revision", rev("A note nobody may write.\n")))
	put("owner only file", "Modes/Owner.md", obj("content", "Still the owner's.\n", "revision", rev("A note only its owner reads.\n")))
	put("group file", "Modes/Group.md", obj("content", "Still the group's.\n", "revision", rev("A note the group writes.\n")))
	put("everyone file", "Modes/Everyone.md", obj("content", "Still everyone's.\n", "revision", rev("A note everyone writes.\n")))

	// What cannot be saved.
	put("missing", "Missing.md", obj("content", "x", "revision", rev("")))
	put("no path", "", obj("content", "x", "revision", "x"))
	put("hidden", ".hidden.md", obj("content", "x", "revision", rev("hidden plan\n")))
	put("dot dot", "../Welcome.md", obj("content", "x", "revision", "x"))
	put("not markdown", "Attachments/readme.txt", obj("content", "x", "revision", "x"))
	put("image", "Attachments/pixel.png", obj("content", "x", "revision", "x"))
	put("folder named like a note", "Folder.md", obj("content", "x", "revision", "x"))
	put("symlink", "Linked.md", obj("content", "x", "revision", rev(welcome)))
	put("through symlinked folder", "LinkedFolder/Plan.md", obj("content", "x", "revision", "x"))
	put("symlink to outside", "Outside.md", obj("content", "x", "revision", "x"))
	put("over a note over 2 MiB", "Big.md", obj("content", "x", "revision", "x"))
	put("over a note that is not utf-8", "Binary.md", obj("content", "x", "revision", "x"))
	r.send(request{name: "save: content over 2 MiB", method: "PUT", path: notes + "/note?path=Empty.md", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}},
		fill: &fill{Prefix: `{"content":"`, Fill: "a", Size: 2<<20 + 1, Suffix: `","revision":"x"}`}})
	r.send(request{name: "save: content of exactly 2 MiB with a wrong revision", method: "PUT", path: notes + "/note?path=Empty.md", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}},
		fill: &fill{Prefix: `{"content":"`, Fill: "a", Size: 2 << 20, Suffix: `","revision":"x"}`}})
	r.send(request{name: "save: content over 2 MiB to a missing note", method: "PUT", path: notes + "/note?path=Missing.md", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}},
		fill: &fill{Prefix: `{"content":"`, Fill: "a", Size: 2<<20 + 1, Suffix: `","revision":"x"}`}})
	r.send(request{name: "save: content over 2 MiB to a text file", method: "PUT", path: notes + "/note?path=a.txt", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}},
		fill: &fill{Prefix: `{"content":"`, Fill: "a", Size: 2<<20 + 1, Suffix: `","revision":"x"}`}})

	// A folder that cannot be written.
	r.do("save: the folder is made read-only", op{Do: "chmod", Vault: "notes", Path: "Daily", Mode: "0555"})
	put("in a read-only folder", "Daily/2026-07-02.md", obj("content", "cannot\n", "revision", rev("Second day. Nothing about gardens.\n#daily\n")))
	r.change("create: in a read-only folder", "POST", notes+"/notes", obj("path", "Daily/New.md", "content", "x"))
	r.change("folder: in a read-only folder", "POST", notes+"/folders", obj("path", "Daily/Sub"))
	r.change("move: out of a read-only folder", "POST", notes+"/move", obj("from", "Daily/2026-07-02.md", "to", "Moved.md"))
	r.change("delete: in a read-only folder", "DELETE", notes+"/entry?path=Daily/2026-07-02.md", "")
	r.do("save: the folder is writable again", op{Do: "chmod", Vault: "notes", Path: "Daily", Mode: "0755"})

	// Creating notes.
	create := func(name, body string) { r.change("create: "+name, "POST", notes+"/notes", body) }
	create("with content", obj("path", "New.md", "content", "# New\r\n\r\nWith CRLF and no end"))
	create("without content", obj("path", "Blank.md"))
	create("empty content", obj("path", "Blank2.md", "content", ""))
	create("null content", `{"path":"Blank3.md","content":null}`)
	create("in new folders", obj("path", "New Folder/Sub/Deep.md", "content", "deep\n"))
	create("in a folder that is there", obj("path", "Projects/Extra.md", "content", "extra #project\n"))
	create("accents and emoji", obj("path", "Ideas/Ñandú 🎉.md", "content", "ñ\n"))
	create("exists", obj("path", "New.md", "content", "again"))
	create("folder is there", obj("path", "Folder.md", "content", "x"))
	create("under a note", obj("path", "New.md/Inner.md", "content", "x"))
	create("under a note, deeper", obj("path", "New.md/a/b/Inner.md", "content", "x"))
	create("symlink is there", obj("path", "Linked.md", "content", "x"))
	create("dangling symlink is there", obj("path", "Dangling.md", "content", "x"))
	create("under symlinked folder", obj("path", "LinkedFolder/New.md", "content", "x"))
	create("no path", obj("content", "x"))
	create("empty object", "{}")
	create("no path and content is a number", `{"content":1}`)
	create("content is a list", `{"path":"List.md","content":["a",1.5,{"b":null}]}`)
	create("path is an object", `{"path":{"z":1e21,"a":0.0000001,"m":12345678901234567890},"content":"x"}`)
	create("empty path", obj("path", "", "content", "x"))
	create("path is a number", `{"path":1}`)
	create("another property", obj("path", "Other.md", "revision", "x"))
	create("hidden", obj("path", ".secret.md", "content", "x"))
	create("in hidden folder", obj("path", ".obsidian/New.md", "content", "x"))
	create("in trash", obj("path", ".trash/New.md", "content", "x"))
	create("dot dot", obj("path", "../Escape.md", "content", "x"))
	create("dot dot inside", obj("path", "Projects/../../Escape.md", "content", "x"))
	create("absolute", obj("path", "/tmp/Escape.md", "content", "x"))
	create("backslash", obj("path", `Projects\Escape.md`, "content", "x"))
	create("double slash", obj("path", "Projects//Escape.md", "content", "x"))
	create("trailing slash", obj("path", "Projects/Escape.md/", "content", "x"))
	create("control character", obj("path", "Bad\u0001.md", "content", "x"))
	create("not markdown", obj("path", "New.txt", "content", "x"))
	create("image", obj("path", "New.png", "content", "x"))
	create("capital extension", obj("path", "New.MD", "content", "x"))
	create("name of 255 bytes", obj("path", strings.Repeat("n", 252)+".md", "content", "long name\n"))
	create("name of 256 bytes", obj("path", strings.Repeat("n", 253)+".md", "content", "x"))
	r.send(request{name: "create: content over 2 MiB", method: "POST", path: notes + "/notes", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}},
		fill: &fill{Prefix: `{"path":"Huge.md","content":"`, Fill: "a", Size: 2<<20 + 1, Suffix: `"}`}})
	r.send(request{name: "create: content of exactly 2 MiB", method: "POST", path: notes + "/notes", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}},
		fill: &fill{Prefix: `{"path":"Full.md","content":"`, Fill: "b", Size: 2 << 20, Suffix: `"}`}})
	r.change("create: unknown vault", "POST", "/api/vaults/nope/notes", obj("path", "New.md"))
	r.change("create: in work", "POST", "/api/vaults/work/notes", obj("path", "New.md", "content", "work\n"))

	// Creating folders.
	folder := func(name, body string) { r.change("folder: "+name, "POST", notes+"/folders", body) }
	folder("new", obj("path", "Archive"))
	folder("nested", obj("path", "Archive/2025/Q1"))
	folder("named like a note", obj("path", "Archive/Named.md"))
	folder("exists", obj("path", "Archive"))
	folder("note is there", obj("path", "New.md"))
	folder("under a note", obj("path", "New.md/Sub"))
	folder("symlink is there", obj("path", "LinkedFolder"))
	folder("under symlinked folder", obj("path", "LinkedFolder/Sub"))
	folder("hidden", obj("path", ".hidden"))
	folder("dot dot", obj("path", "../Outside"))
	folder("trailing slash", obj("path", "Archive/Slash/"))
	folder("no path", "{}")
	folder("empty path", obj("path", ""))
	folder("another property", obj("path", "Other", "content", "x"))
	r.change("folder: unknown vault", "POST", "/api/vaults/nope/folders", obj("path", "New"))

	// Moving.
	move := func(name, from, to string) {
		r.change("move: "+name, "POST", notes+"/move", obj("from", from, "to", to))
	}
	move("rename", "New.md", "Renamed.md")
	move("into new folders", "Renamed.md", "Moved/Here/Renamed.md")
	move("only the case", "Moved/Here/Renamed.md", "Moved/Here/RENAMED.md")
	move("onto a note", "Blank.md", "Blank2.md")
	move("onto a folder", "Blank.md", "Archive")
	move("onto itself", "Blank.md", "Blank.md")
	move("onto a symlink", "Blank.md", "Linked.md")
	move("missing", "Missing.md", "Found.md")
	move("missing folder", "Nowhere/Missing.md", "Found.md")
	move("note to another kind", "Blank.md", "Blank.txt")
	move("note to an image", "Blank.md", "Blank.png")
	move("note to no extension", "Blank.md", "Blank")
	move("image", "Attachments/anim.gif", "Attachments/moved.gif")
	move("image to another image kind", "Attachments/moved.gif", "Attachments/moved.webp")
	move("image to a note", "Attachments/moved.webp", "Attachments/moved.md")
	move("text file", "Attachments/readme.txt", "Attachments/readme.md")
	move("svg", "Attachments/vector.svg", "Attachments/vector.png")
	move("folder", "Archive", "Old Archive")
	move("folder into itself", "Old Archive", "Old Archive/Inside")
	move("folder into a folder", "Old Archive", "Moved/Old Archive")
	move("folder to a note's name", "EmptyFolder", "EmptyFolder.md")
	move("folder onto an empty folder", "Moved/Old Archive", "Pics.png")
	move("hidden from", ".hidden.md", "Shown.md")
	move("hidden to", "Blank.md", ".Blank.md")
	move("to trash", "Blank.md", ".trash/Blank.md")
	move("dot dot to", "Blank.md", "../Blank.md")
	move("dot dot from", "../Blank.md", "Blank9.md")
	move("symlink", "Linked.md", "Unlinked.md")
	move("symlinked folder", "LinkedFolder", "Unlinked")
	move("through symlinked folder", "LinkedFolder/Plan.md", "Plan.md")
	move("into symlinked folder", "Blank.md", "LinkedFolder/Blank.md")
	move("under a note", "Blank.md", "Blank2.md/Blank.md")
	move("empty from", "", "Blank9.md")
	move("empty to", "Blank.md", "")
	r.change("move: empty object", "POST", notes+"/move", "{}")
	r.change("move: no to", "POST", notes+"/move", obj("from", "Blank.md"))
	r.change("move: no from", "POST", notes+"/move", obj("to", "Blank9.md"))
	r.change("move: another property", "POST", notes+"/move", obj("from", "Blank.md", "to", "Blank9.md", "overwrite", true))
	r.change("move: unknown vault", "POST", "/api/vaults/nope/move", obj("from", "a.md", "to", "b.md"))
	r.get("move: listing after", notes+"/files")

	// Deleting.
	remove := func(name, p string) { r.change("delete: "+name, "DELETE", notes+"/entry?path="+p, "") }
	remove("note", "Blank.md")
	r.change("create: the deleted name again", "POST", notes+"/notes", obj("path", "Blank.md", "content", "second\n"))
	r.send(request{name: "delete: same name in the same second", method: "DELETE", path: notes + "/entry?path=Blank.md", headers: [][2]string{{"X-Notebook", "1"}}, hold: true})
	r.send(request{name: "create: the deleted name a third time", method: "POST", path: notes + "/notes", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}}, body: obj("path", "Blank.md", "content", "third\n"), hold: true})
	r.send(request{name: "delete: same name a third time in the same second", method: "DELETE", path: notes + "/entry?path=Blank.md", headers: [][2]string{{"X-Notebook", "1"}}, hold: true})
	remove("note in a folder with the same name as one in the trash", "Blank2.md")
	remove("image", "Attachments/moved.webp")
	remove("folder with notes", "Moved")
	remove("empty folder", "EmptyFolder.md")
	remove("folder named like an image", "Pics.png")
	remove("name of 255 bytes", strings.Repeat("n", 252)+".md")
	remove("accents and emoji", "Ideas/%C3%91and%C3%BA%20%F0%9F%8E%89.md")
	remove("read only file", "Modes/ReadOnly.md")
	remove("missing", "Missing.md")
	remove("already deleted", "Blank.md")
	remove("no path", "")
	remove("hidden", ".hidden.md")
	remove("the trash", ".trash")
	remove("in the trash", ".trash/x.md")
	remove("dot dot", "../Welcome.md")
	remove("symlink", "Linked.md")
	remove("symlinked folder", "LinkedFolder")
	remove("through symlinked folder", "LinkedFolder/Plan.md")
	remove("text file", "Attachments/readme.txt")
	remove("svg", "Attachments/vector.svg")
	r.change("delete: unknown vault", "DELETE", "/api/vaults/nope/entry?path=Welcome.md", "")
	r.get("delete: listing after", notes+"/files")
	r.get("delete: deleted note is gone", notes+"/note?path=Blank.md")

	// The search snapshot is at most two seconds old.
	r.get("snapshot: search", notes+"/search?q=snapshotword")
	r.send(request{name: "snapshot: a note with the word", method: "POST", path: notes + "/notes", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}}, body: obj("path", "Snapshot.md", "content", "snapshotword\n"), hold: true})
	r.send(request{name: "snapshot: not found within two seconds", method: "GET", path: notes + "/search?q=snapshotword", hold: true})
	r.get("snapshot: found three seconds later", notes+"/search?q=snapshotword")

	// A trash that is not a folder.
	r.do("trash: a file is where the trash goes", op{Do: "write", Vault: "work", Path: ".trash", Text: "not a folder\n"})
	r.change("trash: delete with a file as trash", "DELETE", "/api/vaults/work/entry?path=New.md", "")
	r.do("trash: the file is removed", op{Do: "remove", Vault: "work", Path: ".trash"})
	r.do("trash: a symlink is where the trash goes", op{Do: "symlink", Vault: "work", Path: ".trash", Target: "Meetings"})
	r.change("trash: delete with a symlink as trash", "DELETE", "/api/vaults/work/entry?path=New.md", "")
	r.do("trash: the symlink is removed", op{Do: "remove", Vault: "work", Path: ".trash"})
	r.change("trash: delete with no trash yet", "DELETE", "/api/vaults/work/entry?path=New.md", "")
}

func (r *recorder) mcpRequests(write bool) {
	init := `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"recorder","version":"1"}}}`
	r.mcp("mcp: initialize", init)
	r.mcp("mcp: initialize with an old version", `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"recorder","version":"1"}}}`)
	r.mcp("mcp: initialize with an unknown version", `{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"1999-01-01","capabilities":{},"clientInfo":{"name":"recorder","version":"1"}}}`)
	r.mcp("mcp: initialize without params", `{"jsonrpc":"2.0","id":1,"method":"initialize"}`)
	r.mcp("mcp: initialized notification", `{"jsonrpc":"2.0","method":"notifications/initialized"}`)
	r.mcp("mcp: ping", `{"jsonrpc":"2.0","id":2,"method":"ping"}`)
	r.mcp("mcp: tools list", `{"jsonrpc":"2.0","id":3,"method":"tools/list"}`)
	r.mcp("mcp: tools list with params", `{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}`)
	r.mcp("mcp: tools list with a cursor", `{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"cursor":"x"}}`)
	r.mcp("mcp: tools list with a protocol header", `{"jsonrpc":"2.0","id":3,"method":"tools/list"}`, [2]string{"Mcp-Protocol-Version", "2025-06-18"})
	r.mcp("mcp: tools list with an unknown protocol header", `{"jsonrpc":"2.0","id":3,"method":"tools/list"}`, [2]string{"Mcp-Protocol-Version", "1999-01-01"})
	r.mcp("mcp: tools list with a session header", `{"jsonrpc":"2.0","id":3,"method":"tools/list"}`, [2]string{"Mcp-Session-Id", "abc"})
	r.mcp("mcp: resources list", `{"jsonrpc":"2.0","id":4,"method":"resources/list"}`)
	r.mcp("mcp: prompts list", `{"jsonrpc":"2.0","id":5,"method":"prompts/list"}`)
	r.mcp("mcp: resource templates list", `{"jsonrpc":"2.0","id":5,"method":"resources/templates/list"}`)
	r.mcp("mcp: logging level", `{"jsonrpc":"2.0","id":6,"method":"logging/setLevel","params":{"level":"info"}}`)
	r.mcp("mcp: unknown method", `{"jsonrpc":"2.0","id":7,"method":"nothing/here"}`)
	r.mcp("mcp: unknown notification", `{"jsonrpc":"2.0","method":"notifications/nothing"}`)
	r.mcp("mcp: cancelled notification", `{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}`)
	r.mcp("mcp: text id", `{"jsonrpc":"2.0","id":"abc","method":"ping"}`)
	r.mcp("mcp: null id", `{"jsonrpc":"2.0","id":null,"method":"ping"}`)
	r.mcp("mcp: decimal id", `{"jsonrpc":"2.0","id":1.5,"method":"ping"}`)
	r.mcp("mcp: no jsonrpc version", `{"id":1,"method":"ping"}`)
	r.mcp("mcp: wrong jsonrpc version", `{"jsonrpc":"1.0","id":1,"method":"ping"}`)
	r.mcp("mcp: no method", `{"jsonrpc":"2.0","id":1}`)
	r.mcp("mcp: a response", `{"jsonrpc":"2.0","id":1,"result":{}}`)
	r.mcp("mcp: batch", `[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","id":2,"method":"tools/list"}]`)
	r.mcp("mcp: empty batch", `[]`)
	r.mcp("mcp: not json", `not json`)
	r.mcp("mcp: empty object", `{}`)
	r.mcp("mcp: text", `"ping"`)
	r.mcp("mcp: no body", "")
	r.mcp("mcp: cut json", `{"jsonrpc":"2.0","id":1,"method":"ping"`)
	r.mcp("mcp: call without params", `{"jsonrpc":"2.0","id":8,"method":"tools/call"}`)
	r.mcp("mcp: call without a name", `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"arguments":{}}}`)
	r.mcp("mcp: call of an unknown tool", `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"delete_note","arguments":{}}}`)
	r.mcp("mcp: call without arguments", `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_vaults"}}`)
	r.mcp("mcp: call with null arguments", `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_vaults","arguments":null}}`)
	r.mcp("mcp: call with arguments that are a list", `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_vaults","arguments":[]}}`)
	r.mcp("mcp: call with arguments that are text", `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_vaults","arguments":"x"}}`)
	r.mcp("mcp: call with a meta", `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_vaults","arguments":{},"_meta":{"progressToken":"t"}}}`)

	// The policy of hosts and origins.
	policy := func(name, method, host string, headers ...[2]string) {
		all := [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json, text/event-stream"}}
		body := `{"jsonrpc":"2.0","id":2,"method":"ping"}`
		if method != "POST" {
			body = ""
		}
		r.send(request{name: "mcp policy: " + name, method: method, path: "/mcp", host: host, headers: append(all, headers...), body: body})
	}
	policy("localhost", "POST", "localhost")
	policy("localhost with port", "POST", "localhost:8080")
	policy("localhost in capitals", "POST", "LOCALHOST:8080")
	policy("loopback", "POST", "127.0.0.1:8080")
	policy("loopback v6", "POST", "[::1]:8080")
	policy("loopback v6 without port", "POST", "[::1]")
	policy("allowed host", "POST", "notes.example.com")
	policy("allowed host with port", "POST", "notes.example.com:443")
	policy("allowed address", "POST", "192.0.2.10:8080")
	policy("other host", "POST", "other.example.com")
	policy("subdomain of allowed host", "POST", "sub.notes.example.com")
	policy("other address", "POST", "192.0.2.99:8080")
	policy("other loopback", "POST", "127.0.0.2")
	policy("host with empty port", "POST", "localhost:")
	policy("host with port 0", "POST", "localhost:0")
	policy("host with port too large", "POST", "localhost:65536")
	policy("host with text port", "POST", "localhost:http")
	policy("host with user", "POST", "user@localhost")
	policy("host with trailing dot", "POST", "localhost.")
	policy("v6 without brackets", "POST", "::1")
	policy("same origin", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:8080"})
	policy("same origin https", "POST", "notes.example.com", [2]string{"Origin", "https://notes.example.com"})
	policy("same origin capitals", "POST", "notes.example.com", [2]string{"Origin", "https://NOTES.EXAMPLE.COM"})
	policy("origin with slash", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:8080/"})
	policy("origin with path", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:8080/x"})
	policy("origin with query", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:8080?x"})
	policy("origin with empty query", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:8080?"})
	policy("origin with fragment", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:8080#"})
	policy("origin with user", "POST", "localhost:8080", [2]string{"Origin", "http://u@localhost:8080"})
	policy("origin other port", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:9090"})
	policy("origin other host", "POST", "localhost:8080", [2]string{"Origin", "https://other.example.com"})
	policy("origin null", "POST", "localhost:8080", [2]string{"Origin", "null"})
	policy("origin empty", "POST", "localhost:8080", [2]string{"Origin", ""})
	policy("origin other scheme", "POST", "localhost:8080", [2]string{"Origin", "ftp://localhost:8080"})
	policy("origin twice", "POST", "localhost:8080", [2]string{"Origin", "http://localhost:8080"}, [2]string{"Origin", "http://localhost:8080"})
	policy("other host and other origin", "POST", "other.example.com", [2]string{"Origin", "https://evil.example.com"})
	policy("get", "GET", "localhost")
	policy("get from other host", "GET", "other.example.com")
	policy("get with other origin", "GET", "localhost", [2]string{"Origin", "https://other.example.com"})
	policy("head", "HEAD", "localhost")
	policy("delete", "DELETE", "localhost")
	policy("put", "PUT", "localhost")
	policy("options", "OPTIONS", "localhost")
	r.send(request{name: "mcp policy: no accept", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: accept json only", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: accept event stream only", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "text/event-stream"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: accept anything", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "*/*"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: accept application wildcard", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "application/*, text/*"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: no content type", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Accept", "application/json, text/event-stream"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: text content type", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", "text/plain"}, {"Accept", "application/json, text/event-stream"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: json with charset", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", "application/json; charset=utf-8"}, {"Accept", "application/json, text/event-stream"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: over 1 MiB", method: "POST", path: "/mcp", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json, text/event-stream"}},
		fill: &fill{Prefix: `{"jsonrpc":"2.0","id":2,"method":"ping","params":{"pad":"`, Fill: "a", Size: 1 << 20, Suffix: `"}}`}})
	r.send(request{name: "mcp policy: trailing slash", method: "POST", path: "/mcp/", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json, text/event-stream"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	r.send(request{name: "mcp policy: below mcp", method: "POST", path: "/mcp/x", host: "localhost", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json, text/event-stream"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})

	// The tools that read.
	r.call("all", "list_vaults", `{}`)
	r.call("with a property it does not take", "list_vaults", `{"vault":"notes"}`)
	r.call("all", "list_tags", `{}`)
	r.call("of a vault", "list_tags", `{"vault":"work"}`)
	r.call("of an unknown vault", "list_tags", `{"vault":"nope"}`)
	r.call("vault is a number", "list_tags", `{"vault":1}`)
	r.call("first page", "list_notes", `{"vault":"notes"}`)
	r.call("page of 3", "list_notes", `{"vault":"notes","limit":3}`)
	r.call("second page of 3", "list_notes", `{"vault":"notes","limit":3,"offset":3}`)
	r.call("past the end", "list_notes", `{"vault":"notes","offset":500}`)
	r.call("limit 100", "list_notes", `{"vault":"notes","limit":100}`)
	r.call("limit 0", "list_notes", `{"vault":"notes","limit":0}`)
	r.call("limit 101", "list_notes", `{"vault":"notes","limit":101}`)
	r.call("offset negative", "list_notes", `{"vault":"notes","offset":-1}`)
	r.call("limit as text", "list_notes", `{"vault":"notes","limit":"3"}`)
	r.call("limit decimal", "list_notes", `{"vault":"notes","limit":2.5}`)
	r.call("limit whole decimal", "list_notes", `{"vault":"notes","limit":2.0}`)
	r.call("limit null", "list_notes", `{"vault":"notes","limit":null}`)
	r.call("offset null", "list_notes", `{"vault":"notes","offset":null}`)
	r.call("limit huge", "list_notes", `{"vault":"notes","limit":1e30}`)
	r.call("folder", "list_notes", `{"vault":"notes","folder":"Projects"}`)
	r.call("folder with slash", "list_notes", `{"vault":"notes","folder":"Projects/2026/"}`)
	r.call("folder in another case", "list_notes", `{"vault":"notes","folder":"projects"}`)
	r.call("folder that is not there", "list_notes", `{"vault":"notes","folder":"Nowhere"}`)
	r.call("folder excluded", "list_notes", `{"vault":"notes","folder":"Private"}`)
	r.call("folder hidden", "list_notes", `{"vault":"notes","folder":".obsidian"}`)
	r.call("folder dot dot", "list_notes", `{"vault":"notes","folder":"../x"}`)
	r.call("folder is a slash", "list_notes", `{"vault":"notes","folder":"/"}`)
	r.call("folder with two slashes", "list_notes", `{"vault":"notes","folder":"Projects//"}`)
	r.call("tag", "list_notes", `{"vault":"notes","tag":"project"}`)
	r.call("tag with hash and capitals", "list_notes", `{"vault":"notes","tag":" #PROJECT "}`)
	r.call("nested tag", "list_notes", `{"vault":"notes","tag":"project/alpha"}`)
	r.call("tag prefix is not a tag", "list_notes", `{"vault":"notes","tag":"proj"}`)
	r.call("tag of an excluded note", "list_notes", `{"vault":"notes","tag":"private-tag"}`)
	r.call("folder and tag", "list_notes", `{"vault":"notes","folder":"Projects/2026","tag":"project"}`)
	r.call("no vault", "list_notes", `{}`)
	r.call("empty vault", "list_notes", `{"vault":""}`)
	r.call("unknown vault", "list_notes", `{"vault":"nope"}`)
	r.call("unknown vault and bad paging", "list_notes", `{"vault":"nope","limit":0}`)
	r.call("another property", "list_notes", `{"vault":"notes","sort":"name"}`)
	r.call("two properties it does not take", "list_notes", `{"vault":"notes","zeta":1,"alpha":2}`)

	r.call("bom, crlf and frontmatter", "get_note", `{"vault":"notes","path":"Welcome.md"}`)
	r.call("frontmatter of every kind", "get_note", `{"vault":"notes","path":"Projects/Plan.md"}`)
	r.call("no frontmatter", "get_note", `{"vault":"notes","path":"Daily/2026-07-01.md"}`)
	r.call("html in the text", "get_note", `{"vault":"notes","path":"Projects/2026/Costs.md"}`)
	r.call("empty", "get_note", `{"vault":"notes","path":"Empty.md"}`)
	r.call("accents", "get_note", `{"vault":"notes","path":"Ideas/Café Menu.md"}`)
	r.call("of work", "get_note", `{"vault":"work","path":"Meetings/Standup.md"}`)
	r.call("missing", "get_note", `{"vault":"notes","path":"Missing.md"}`)
	r.call("excluded", "get_note", `{"vault":"notes","path":"Private/Diary.md"}`)
	r.call("excluded in another case", "get_note", `{"vault":"notes","path":"private/diary.md"}`)
	r.call("excluded by pattern", "get_note", `{"vault":"notes","path":"Projects/secret-plan.md"}`)
	r.call("excluded and missing", "get_note", `{"vault":"notes","path":"Private/Missing.md"}`)
	r.call("excluded and not markdown", "get_note", `{"vault":"notes","path":"Private/x.txt"}`)
	r.call("hidden", "get_note", `{"vault":"notes","path":".hidden.md"}`)
	r.call("dot dot", "get_note", `{"vault":"notes","path":"../Welcome.md"}`)
	r.call("not markdown", "get_note", `{"vault":"notes","path":"Attachments/readme.txt"}`)
	r.call("symlink", "get_note", `{"vault":"notes","path":"Linked.md"}`)
	r.call("over 2 MiB", "get_note", `{"vault":"notes","path":"Big.md"}`)
	r.call("not utf-8", "get_note", `{"vault":"notes","path":"Binary.md"}`)
	r.call("folder named like a note", "get_note", `{"vault":"notes","path":"Folder.md"}`)
	r.call("empty path", "get_note", `{"vault":"notes","path":""}`)
	r.call("no path", "get_note", `{"vault":"notes"}`)
	r.call("no vault", "get_note", `{"path":"Welcome.md"}`)
	r.call("nothing", "get_note", `{}`)
	r.call("unknown vault", "get_note", `{"vault":"nope","path":"Welcome.md"}`)
	r.call("path is a number", "get_note", `{"vault":"notes","path":5}`)
	r.call("path is a list", "get_note", `{"vault":"notes","path":["a","b"]}`)
	r.call("path is an object", "get_note", `{"vault":"notes","path":{"b":1,"a":"x"}}`)
	r.call("path is true", "get_note", `{"vault":"notes","path":true}`)
	r.call("path is null", "get_note", `{"vault":"notes","path":null}`)
	r.call("path is a decimal", "get_note", `{"vault":"notes","path":1.5}`)

	r.call("one word in every vault", "search_notes", `{"query":"plan"}`)
	r.call("in one vault", "search_notes", `{"query":"plan","vault":"work"}`)
	r.call("phrase", "search_notes", `{"query":"\"quarterly plan\""}`)
	r.call("accents", "search_notes", `{"query":"cafe pina"}`)
	r.call("long line", "search_notes", `{"query":"needle"}`)
	r.call("page of 2", "search_notes", `{"query":"plan","limit":2}`)
	r.call("second page of 2", "search_notes", `{"query":"plan","limit":2,"offset":2}`)
	r.call("past the end", "search_notes", `{"query":"plan","offset":99}`)
	r.call("excluded are not found", "search_notes", `{"query":"ExcludedSentinel"}`)
	r.call("nothing found", "search_notes", `{"query":"zzzzzz"}`)
	r.call("with tag", "search_notes", `{"query":"plan","tag":"project"}`)
	r.call("with nested tag", "search_notes", `{"query":"plan","tag":"#project/beta"}`)
	r.call("with a tag nothing has", "search_notes", `{"query":"plan","tag":"nothing"}`)
	r.call("empty query", "search_notes", `{"query":""}`)
	r.call("blank query", "search_notes", `{"query":"   "}`)
	r.call("no query", "search_notes", `{}`)
	r.call("unknown vault", "search_notes", `{"query":"plan","vault":"nope"}`)
	r.call("limit 0", "search_notes", `{"query":"plan","limit":0}`)
	r.call("empty query and bad limit", "search_notes", `{"query":"","limit":0}`)
	r.call("query is a number", "search_notes", `{"query":7}`)

	// The tools that write: they answer the same way whether they are there or not.
	plan := "---\ntitle: \"Quarterly: Plan\"\ndate: 2026-07-01\ntags:\n  - project\n  - project/alpha\ncount: 3\nratio: 0.5\ndone: false\nowner: ~\nlinks: {wiki: \"https://example.com/a?b=<c>&d\"}\n---\n# Plan\n\nThe quarterly plan for the garden. #planning\n\n- [ ] Order seeds\n- [x] Draw the beds\n"
	arg := func(pairs ...any) string { return obj(pairs...) }
	r.call("new", "create_note", arg("vault", "notes", "path", "Agent/Created.md", "content", "---\ntags: [agent]\n---\nMade by an agent.\r\nNo end"))
	r.call("exists", "create_note", arg("vault", "notes", "path", "Agent/Created.md", "content", "again"))
	r.call("empty content", "create_note", arg("vault", "notes", "path", "Agent/Empty.md", "content", ""))
	r.call("no content", "create_note", arg("vault", "notes", "path", "Agent/None.md"))
	r.call("excluded", "create_note", arg("vault", "notes", "path", "Private/New.md", "content", "x"))
	r.call("excluded where one exists", "create_note", arg("vault", "notes", "path", "Private/Diary.md", "content", "x"))
	r.call("excluded by pattern", "create_note", arg("vault", "notes", "path", "Agent/secret-new.md", "content", "x"))
	r.call("excluded and not markdown", "create_note", arg("vault", "notes", "path", "Private/New.txt", "content", "x"))
	r.call("hidden", "create_note", arg("vault", "notes", "path", ".agent.md", "content", "x"))
	r.call("dot dot", "create_note", arg("vault", "notes", "path", "../Agent.md", "content", "x"))
	r.call("not markdown", "create_note", arg("vault", "notes", "path", "Agent/New.txt", "content", "x"))
	r.call("under symlinked folder", "create_note", arg("vault", "notes", "path", "LinkedFolder/Agent.md", "content", "x"))
	r.call("unknown vault", "create_note", arg("vault", "nope", "path", "Agent.md", "content", "x"))
	rpcID++
	r.send(request{name: "mcp create_note: content over 1 MiB is too much for a request", method: "POST", path: "/mcp", host: mcpHost,
		headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json, text/event-stream"}},
		fill:    &fill{Prefix: fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":"tools/call","params":{"name":"create_note","arguments":{"vault":"notes","path":"Agent/Huge.md","content":"`, rpcID), Fill: "a", Size: 1 << 20, Suffix: `"}}}`}})

	r.call("saved", "update_note", arg("vault", "notes", "path", "Projects/Plan.md", "content", plan+"\nAdded by an agent.\n", "revision", rev(plan)))
	r.call("stale revision", "update_note", arg("vault", "notes", "path", "Projects/Plan.md", "content", "lost", "revision", rev(plan)))
	r.call("without edits", "update_note", arg("vault", "notes", "path", "Projects/Plan.md", "content", plan+"\nAdded by an agent.\n", "revision", rev(plan+"\nAdded by an agent.\n")))
	r.call("empty revision", "update_note", arg("vault", "notes", "path", "Projects/Plan.md", "content", "x", "revision", ""))
	r.call("no revision", "update_note", arg("vault", "notes", "path", "Projects/Plan.md", "content", "x"))
	r.call("missing", "update_note", arg("vault", "notes", "path", "Missing.md", "content", "x", "revision", "x"))
	r.call("excluded", "update_note", arg("vault", "notes", "path", "Private/Diary.md", "content", "x", "revision", rev("ExcludedSentinel: a private plan.\n#private-tag\n")))
	r.call("symlink", "update_note", arg("vault", "notes", "path", "Linked.md", "content", "x", "revision", "x"))
	r.call("over 2 MiB", "update_note", arg("vault", "notes", "path", "Big.md", "content", "x", "revision", "x"))
	r.call("unknown vault", "update_note", arg("vault", "nope", "path", "Plan.md", "content", "x", "revision", "x"))

	r.call("to a note that ends in a newline", "append_to_note", arg("vault", "notes", "path", "Daily/2026-07-02.md", "text", "Appended line.\n"))
	r.call("to a note without a final newline", "append_to_note", arg("vault", "notes", "path", "NoNewline.md", "text", "appended"))
	r.call("to an empty note", "append_to_note", arg("vault", "work", "path", "Meetings/Retro.md", "text", "\n- one more\r\n"))
	r.call("to a note with crlf", "append_to_note", arg("vault", "notes", "path", "Welcome.md", "text", "Appended to CRLF.\r\n"))
	r.call("to the created note", "append_to_note", arg("vault", "notes", "path", "Agent/Empty.md", "text", "first text"))
	r.call("empty text", "append_to_note", arg("vault", "notes", "path", "Daily/2026-07-02.md", "text", ""))
	r.call("empty text to a missing note", "append_to_note", arg("vault", "nope", "path", "Missing.md", "text", ""))
	r.call("no text", "append_to_note", arg("vault", "notes", "path", "Daily/2026-07-02.md"))
	r.call("missing", "append_to_note", arg("vault", "notes", "path", "Missing.md", "text", "x"))
	r.call("excluded", "append_to_note", arg("vault", "notes", "path", "Private/Diary.md", "text", "x"))
	r.call("owner only file", "append_to_note", arg("vault", "notes", "path", "Modes/Owner.md", "text", "x"))
	r.call("to exactly 2 MiB makes it too large", "append_to_note", arg("vault", "notes", "path", "Exact.md", "text", "x"))
	r.call("unknown vault", "append_to_note", arg("vault", "nope", "path", "Missing.md", "text", "x"))
	r.call("after the writes", "list_notes", `{"vault":"notes","limit":5}`)
	r.call("after the writes", "list_tags", `{}`)
	r.call("after the writes", "list_vaults", `{}`)
	_ = write
}

func (r *recorder) unavailableRequests() {
	const work = "/api/vaults/work"
	r.do("vault: the directory of work is removed", op{Do: "remove_vault", Vault: "work"})
	r.get("vault removed: ready", "/readyz")
	r.get("vault removed: health", "/healthz")
	r.get("vault removed: vaults", "/api/vaults")
	r.get("vault removed: files", work+"/files")
	r.get("vault removed: note", work+"/note?path=Plan.md")
	r.get("vault removed: search", work+"/search?q=plan")
	r.get("vault removed: raw", work+"/raw?path=a.png")
	r.change("vault removed: create", "POST", work+"/notes", obj("path", "New.md", "content", "x"))
	r.change("vault removed: folder", "POST", work+"/folders", obj("path", "New"))
	r.change("vault removed: delete", "DELETE", work+"/entry?path=Plan.md", "")
	r.change("vault removed: move", "POST", work+"/move", obj("from", "Plan.md", "to", "b.md"))
	r.get("vault removed: the other vault still answers", "/api/vaults/notes/note?path=Welcome.md")
	r.call("with a vault removed", "list_vaults", `{}`)
	r.call("in the removed vault", "get_note", `{"vault":"work","path":"Plan.md"}`)
	r.call("in every vault with one removed", "search_notes", `{"query":"plan"}`)
	r.call("in the vault that is there", "search_notes", `{"query":"plan","vault":"notes","limit":1}`)
	r.do("vault: another directory is put where work was", op{Do: "make_vault", Vault: "work"})
	r.do("vault: with a note in it", op{Do: "write", Vault: "work", Path: "Other.md", Text: "another directory\n"})
	r.get("vault replaced: ready", "/readyz")
	r.get("vault replaced: files", work+"/files")
	r.get("vault replaced: note", work+"/note?path=Other.md")
	r.get("vault replaced: search", work+"/search?q=another")
	r.change("vault replaced: create", "POST", work+"/notes", obj("path", "New.md", "content", "x"))
}

func options(readOnly, mcpWrite bool) httpapi.Options {
	return httpapi.Options{
		ReadOnly:        readOnly,
		MCPWrite:        mcpWrite,
		MCPAllowedHosts: []string{"notes.example.com", "192.0.2.10"},
		MCPExclude:      map[string][]string{"notes": {"Private", "**/secret-*.md"}},
	}
}

func TestRecordExchanges(t *testing.T) {
	if os.Getenv("NOTEBOOK_RECORD") == "" {
		t.Skip("NOTEBOOK_RECORD is not set")
	}
	order := []string{"notes", "work"}

	// Everything on: the API, MCP with its write tools, excludes and allowed hosts.
	{
		vaults := inventedVaults()
		opts := options(false, true)
		r := newRecorder(t, opts, order, vaults)
		r.readRequests()
		r.guardRequests()
		r.writeRequests()
		r.mcpRequests(true)
		r.unavailableRequests()
		r.write("exchanges.json", opts, vaults)
	}

	// A small vault for the other settings.
	small := func() map[string][]entry {
		return map[string][]entry{
			"notes": {
				{Path: "Welcome.md", Type: "file", Text: "# Welcome\n\nA plan. #start\n", Seconds: 10},
				{Path: "Private/Diary.md", Type: "file", Text: "ExcludedSentinel plan\n", Seconds: 20},
				{Path: "Attachments/pixel.png", Type: "file", Base64: b64(pixel), Seconds: 30},
			},
			"work": {{Path: "Plan.md", Type: "file", Text: "Work plan\n", Seconds: 40}},
		}
	}
	welcome := "# Welcome\n\nA plan. #start\n"
	common := func(r *recorder) {
		rpcID = 100
		r.get("health", "/healthz")
		r.get("ready", "/readyz")
		r.get("vaults", "/api/vaults")
		r.get("files", "/api/vaults/notes/files")
		r.get("note", "/api/vaults/notes/note?path=Welcome.md")
		r.get("search", "/api/vaults/notes/search?q=plan")
		r.get("raw", "/api/vaults/notes/raw?path=Attachments/pixel.png")
		r.change("save", "PUT", "/api/vaults/notes/note?path=Welcome.md", obj("content", welcome+"more\n", "revision", rev(welcome)))
		r.change("create", "POST", "/api/vaults/notes/notes", obj("path", "New.md", "content", "new\n"))
		r.change("folder", "POST", "/api/vaults/notes/folders", obj("path", "Folder"))
		r.change("move", "POST", "/api/vaults/notes/move", obj("from", "Welcome.md", "to", "Moved.md"))
		r.change("delete", "DELETE", "/api/vaults/work/entry?path=Plan.md", "")
		r.send(request{name: "save without the header", method: "PUT", path: "/api/vaults/notes/note?path=Welcome.md", headers: [][2]string{{"Content-Type", jsonType}}, body: "{}"})
		r.send(request{name: "save from another origin", method: "PUT", path: "/api/vaults/notes/note?path=Welcome.md", headers: [][2]string{{"X-Notebook", "1"}, {"Content-Type", jsonType}, {"Origin", "https://other.example.com"}}, body: "{}"})
		r.change("save to an unknown vault", "PUT", "/api/vaults/nope/note?path=Welcome.md", "{}")
		r.change("post to an unknown path", "POST", "/api/nothing", "{}")
		r.send(request{name: "options", method: "OPTIONS", path: "/api/vaults/notes/note?path=Welcome.md"})
		r.mcp("mcp: initialize", `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"recorder","version":"1"}}}`)
		r.mcp("mcp: tools list", `{"jsonrpc":"2.0","id":3,"method":"tools/list"}`)
		r.call("all", "list_vaults", `{}`)
		r.call("read", "get_note", `{"vault":"notes","path":"Welcome.md"}`)
		r.call("excluded", "get_note", `{"vault":"notes","path":"Private/Diary.md"}`)
		r.call("search", "search_notes", `{"query":"plan"}`)
		r.call("create", "create_note", obj("vault", "notes", "path", "Agent.md", "content", "x"))
		r.call("update", "update_note", obj("vault", "notes", "path", "Welcome.md", "content", "x", "revision", rev(welcome)))
		r.call("append", "append_to_note", obj("vault", "notes", "path", "Welcome.md", "text", "x"))
		r.call("append nothing", "append_to_note", obj("vault", "notes", "path", "Welcome.md", "text", ""))
		r.send(request{name: "mcp from a host that is not allowed", method: "POST", path: "/mcp", host: "notes.example.com", headers: [][2]string{{"Content-Type", jsonType}, {"Accept", "application/json, text/event-stream"}}, body: `{"jsonrpc":"2.0","id":2,"method":"ping"}`})
	}

	// Read-only, with the MCP write tools asked for: read-only wins.
	{
		vaults := small()
		opts := httpapi.Options{ReadOnly: true, MCPWrite: true, MCPExclude: map[string][]string{"notes": {"Private"}}}
		r := newRecorder(t, opts, order, vaults)
		common(r)
		r.write("exchanges-readonly.json", opts, vaults)
	}

	// The defaults: MCP reads only, nothing excluded, localhost only.
	{
		vaults := small()
		opts := httpapi.Options{}
		r := newRecorder(t, opts, order, vaults)
		common(r)
		r.write("exchanges-defaults.json", opts, vaults)
	}
}
