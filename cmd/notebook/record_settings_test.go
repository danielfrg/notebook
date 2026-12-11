package main

// The recorder of the settings: what each variable is read as, or the error that
// stops the start, written to tests/fixtures/go for the port to replay.
//
//	NOTEBOOK_RECORD=$PWD/tests/fixtures/go go test ./cmd/notebook -run TestRecordSettings -count=1

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strconv"
	"testing"

	"github.com/danielfrg/notebook/internal/mcp"
)

func TestRecordSettings(t *testing.T) {
	dir := os.Getenv("NOTEBOOK_RECORD")
	if dir == "" {
		t.Skip("NOTEBOOK_RECORD is not set")
	}
	message := func(err error) string {
		if err != nil {
			return err.Error()
		}
		return ""
	}

	type vaultsCase struct {
		Value  string      `json:"value"`
		Vaults []VaultSpec `json:"vaults"`
		Error  string      `json:"error"`
	}
	var vaults []vaultsCase
	for _, value := range []string{
		"", "   ", "notes=/vaults/notes", "notes=/vaults/notes,work=/vaults/work", " notes = /vaults/notes , work=/vaults/work ",
		"notes", "notes=", "=/vaults/notes", "Notes=/vaults/notes", "my notes=/x", "notes=/a,notes=/b", "notes=/a,", ",notes=/a",
		"a=/x=y", "0=/zero", "a_b-c=/x", "-a=/x", "_a=/x", "abcdefghijklmnopqrstuvwxyz012345=/x", "abcdefghijklmnopqrstuvwxyz0123456=/x",
		"notes=/vaults/with space", "notes=/vaults/a/../b", "notes=/vaults/notes/", "ñ=/x", "notes=/a;work=/b",
	} {
		specs, err := parseVaults(value)
		vaults = append(vaults, vaultsCase{value, specs, message(err)})
	}

	type excludesCase struct {
		Value    string              `json:"value"`
		Excludes map[string][]string `json:"excludes"`
		Error    string              `json:"error"`
	}
	known := []VaultSpec{{Name: "notes", Path: "/vaults/notes"}, {Name: "work", Path: "/vaults/work"}}
	var excludes []excludesCase
	for _, value := range []string{
		"", "  ", "notes:Private", "notes:Private/**,work:Meetings", " notes : Private/ , notes:**/secret-*.md ", "notes", "notes:", "nope:Private",
		"notes:/Private", `notes:a\b`, "notes:a//b", "notes:../x", "notes:a/./b", "notes:Private,", "notes:a:b", "notes:Private,notes:Private",
		"Notes:Private", "notes:  ", "notes:.", "work:**",
	} {
		parsed, err := parseExcludes(value, known)
		excludes = append(excludes, excludesCase{value, parsed, message(err)})
	}

	type hostsCase struct {
		Value string   `json:"value"`
		Hosts []string `json:"hosts"`
		Error string   `json:"error"`
	}
	var hosts []hostsCase
	for _, value := range []string{
		"", "  ", "notes.example.com", "Notes.Example.COM, 192.0.2.10", "[::1]", "::1", "2001:db8::1", "https://notes.example.com", "notes.example.com:8080",
		"*.example.com", "a,,b", "a,", "-a.example.com", "a-.example.com", "a..b", "localhost", "a_b.example.com", "notes.example.com.", "[notes.example.com]",
		"192.0.2.10:80", "[::1]:80", "xn--caf-dma.example.com", "café.example.com", "a b",
	} {
		parsed, err := mcp.ParseAllowedHosts(value)
		hosts = append(hosts, hostsCase{value, parsed, message(err)})
	}

	type boolCase struct {
		Value string `json:"value"`
		Bool  bool   `json:"bool"`
		Error string `json:"error"`
	}
	var bools []boolCase
	for _, value := range []string{"true", "false", "1", "0", "t", "f", "T", "F", "TRUE", "FALSE", "True", "False", "yes", "no", "on", "tRue", " true", "2", "y"} {
		parsed, err := strconv.ParseBool(value)
		bools = append(bools, boolCase{value, parsed, message(err)})
	}

	data, err := json.MarshalIndent(map[string]any{"vaults": vaults, "excludes": excludes, "hosts": hosts, "bools": bools}, "", " ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "settings.json"), append(data, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}
