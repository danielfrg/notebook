package vault

// The recorder of the pure logic: what each function answers for inputs that are
// invented here, written to tests/fixtures/go for the port to replay.
//
//	NOTEBOOK_RECORD=$PWD/tests/fixtures/go TZ=UTC go test ./internal/vault -run TestRecordLogic -count=1

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"unicode"
	"unicode/utf8"
)

func recordDir(t *testing.T) string {
	dir := os.Getenv("NOTEBOOK_RECORD")
	if dir == "" {
		t.Skip("NOTEBOOK_RECORD is not set")
	}
	return dir
}

func writeFixture(t *testing.T, name string, value any) {
	t.Helper()
	data, err := json.MarshalIndent(value, "", " ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(recordDir(t), name), append(data, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}

// text is a string that may not be UTF-8: JSON cannot hold those, so they go as hex.
type text struct {
	Text string `json:"text,omitempty"`
	Hex  string `json:"hex,omitempty"`
}

func asText(s string) text {
	if utf8.ValidString(s) {
		return text{Text: s}
	}
	return text{Hex: hex.EncodeToString([]byte(s))}
}

// writeChars records what the functions that look at one character at a time say
// of every character: its classes, and what it folds to. The classes go as runs
// of characters that have the same ones, and the foldings one to a line, for the
// characters that do not fold to themselves. A character that this version of
// Unicode does not have yet has no "a": the port may know a newer or an older
// one, and compares the characters that both have.
func writeChars(t *testing.T) {
	var classes, folds strings.Builder
	flagsOf := func(r rune) string {
		flags := []byte("-------")
		for i, is := range []bool{
			unicode.IsLetter(r), unicode.IsDigit(r), unicode.IsMark(r), unicode.IsSpace(r), unicode.IsControl(r), combiningMarks.Contains(r),
			unicode.In(r, unicode.L, unicode.M, unicode.N, unicode.P, unicode.S, unicode.Z, unicode.C),
		} {
			if is {
				flags[i] = 'x'
			}
		}
		return string(flags)
	}
	start, current := rune(0), flagsOf(0)
	for r := rune(1); r <= unicode.MaxRune+1; r++ {
		flags := ""
		if r <= unicode.MaxRune {
			flags = flagsOf(r)
		}
		if flags != current {
			fmt.Fprintf(&classes, "%04X %04X %s\n", start, r-1, current)
			start, current = r, flags
		}
	}
	hangul := sha256.New()
	for r := rune(0); r <= unicode.MaxRune; r++ {
		if r >= 0xD800 && r <= 0xDFFF {
			continue
		}
		s := string(r)
		folded, name := Fold(s), foldName(s)
		// The syllables of Hangul all fold to their letters, by a rule: their
		// foldings go as one hash.
		if r >= 0xAC00 && r <= 0xD7A3 {
			fmt.Fprintf(hangul, "%x %x\n", folded, name)
			continue
		}
		if folded != s || name != s {
			fmt.Fprintf(&folds, "%04X %x %x\n", r, folded, name)
		}
	}
	fmt.Fprintf(&folds, "hangul %x\n", hangul.Sum(nil))
	for name, text := range map[string]string{"classes.txt": classes.String(), "folds.txt": folds.String()} {
		if err := os.WriteFile(filepath.Join(recordDir(t), name), []byte(text), 0o644); err != nil {
			t.Fatal(err)
		}
	}
}

func TestRecordLogic(t *testing.T) {
	recordDir(t)

	// Paths.
	long := strings.Repeat("a", 255)
	pathInputs := []string{
		"", "Note.md", "Folder/Note.md", "a/b/c/d.md", ".hidden.md", "Folder/.hidden/Note.md", ".", "..", "../Note.md",
		"Folder/../Note.md", "/Note.md", "Folder//Note.md", "Folder/", "./Note.md", `Folder\Note.md`, "Tab\tName.md",
		"Line\nBreak.md", "Del\x7f.md", "C1\u0085.md", "Nul\x00.md", "Café/Ñandú.md", "emoji 🎉.md", "Notes [draft] 100%, v2.md",
		"\xff.md", "a\xc3.md", long, long + "b", long + "/" + long, strings.Repeat("ab/", 170) + "cd", strings.Repeat("ab/", 170) + "cde",
		"Note.MD", "Note.md ", " Note.md", "Note..md", "a/..b/c.md", "…/x.md", "Folder.md/x", "~/x.md", "C:/x.md",
		"Photo.PNG", "a.jpg", "a.jpeg", "a.gif", "a.webp", "a.avif", "a.svg", "a.png.md", "a.md.png", "png", ".png", "a.txt", "a.Jpeg",
	}
	type pathCase struct {
		Path    text `json:"path"`
		Valid   bool `json:"valid"`
		IsNote  bool `json:"is_note"`
		IsAsset bool `json:"is_asset"`
		Title   text `json:"title"`
	}
	var paths []pathCase
	for _, p := range pathInputs {
		_, err := CleanPath(p)
		paths = append(paths, pathCase{asText(p), err == nil, IsNote(p), IsAsset(p), asText(Title(p))})
	}
	writeFixture(t, "paths.json", paths)

	// Fold, of text and of every character.
	foldInputs := []string{
		"", "Hello World", "PEÑA", "Peña", "pen\u0303a", "Ǆ ǅ ǆ", "ΑΒΓ ΣΊΣΥΦΟΣ", "İstanbul ıi", "STRASSE Straße ẞ", "ﬁnal ﬂow",
		"한글 텍스트", "日本語 テキスト ガギグ", "Ångström Å", "e\u0301\u0302", "\u0301alone", "ŁÓDŹ Łódź", "Ærø Œuvre Ðð Þþ",
		"ᏣᎳᎩ ꭰꭱ", "𝒜𝒷 𐐀𐐨", "bad\xffbytes\xc3", "Ⅷ ⅷ Ⓐⓐ", "ǅ", "ͅ", "Οὐχὶ ταὐτὰ", "\u1e9e\u00df", "Tab\tNew\nLine", "ÀÉÎÕÜ àéîõü",
	}
	type foldCase struct {
		In  text `json:"in"`
		Out text `json:"out"`
	}
	var folds []foldCase
	for _, s := range foldInputs {
		folds = append(folds, foldCase{asText(s), asText(Fold(s))})
	}
	writeFixture(t, "fold.json", folds)
	writeChars(t)
	// The full case folding of x/text, for every character it changes: the port
	// has no library that folds the same way.
	var table strings.Builder
	for r := rune(0); r <= unicode.MaxRune; r++ {
		if r >= 0xD800 && r <= 0xDFFF {
			continue
		}
		if folded := folding.String(string(r)); folded != string(r) {
			fmt.Fprintf(&table, "%04X", r)
			for _, f := range folded {
				fmt.Fprintf(&table, " %04X", f)
			}
			table.WriteByte('\n')
		}
	}
	if err := os.WriteFile(filepath.Join(recordDir(t), "casefold.txt"), []byte(table.String()), 0o644); err != nil {
		t.Fatal(err)
	}

	// Frontmatter and tags.
	type noteCase struct {
		Content     text           `json:"content"`
		Front       text           `json:"front"`
		Body        text           `json:"body"`
		HasFront    bool           `json:"has_front"`
		Values      map[string]any `json:"values"`
		ValuesJSON  string         `json:"values_json"`
		ParsedBody  text           `json:"parsed_body"`
		Tags        []string       `json:"tags"`
		Revision    string         `json:"revision"`
		Lines       []string       `json:"lines"`
		FoldedLines []string       `json:"folded_lines"`
	}
	var notes []noteCase
	for _, content := range noteInputs() {
		front, body, ok := SplitFrontmatter(content)
		values, parsedBody := ParseFrontmatter(content)
		valuesJSON, err := json.Marshal(values)
		if err != nil {
			t.Fatalf("%q: %v", content, err)
		}
		c := noteCase{
			Content: asText(content), Front: asText(front), Body: asText(body), HasFront: ok,
			Values: values, ValuesJSON: string(valuesJSON), ParsedBody: asText(parsedBody),
			Tags: Tags(content), Revision: Revision([]byte(content)),
		}
		if utf8.ValidString(content) {
			var e noteEntry
			e.fill("x.md", content)
			c.Lines, c.FoldedLines = e.lines, e.folded
		}
		notes = append(notes, c)
	}
	writeFixture(t, "notes.json", notes)

	// Globs.
	type globCase struct {
		Pattern string `json:"pattern"`
		Path    string `json:"path"`
		Match   bool   `json:"match"`
	}
	var globs []globCase
	globPaths := []string{
		"Private", "Private/Diary.md", "private/diary.md", "Private/2026/Deep/Note.md", "Projects/Private/x.md", "PrivateNotes.md",
		"transcripts/call.md", "Transcripts/Call.md", "tranſcripts/call.md", "TRANSCRIPTS", "Straße/Plan.md", "STRASSE/plan.md",
		"strasse/plan.md", "ﬁles/a.md", "files/a.md", "Café/Menú.md", "Cafe\u0301/Menu\u0301.md", "CAFÉ/MENÚ.MD", "a.md", "ab.md", "abc.md",
		"a/b/c/d.md", "a/x/c/d.md", "a/c/d.md", "a/b/d.md", "Notes [draft].md", "100%.md", "a,b.md", "x/secret-plan.md", "secret-plan.md",
		"x/y/secret-1.md", "x/secret/plan.md", "ΟΔΟΣ/σοφός.md", "οδοσ/ΣΟΦΟΣ.md", "ᏣᎳᎩ/x.md", "ꮳꮃꭹ/x.md", "İstanbul.md", "i̇stanbul.md", "istanbul.md",
		"Daily/2026-07-01.md", "Daily/2026-07-01/extra.md", "?.md", "*.md", "**", "a/**/b",
	}
	globPatterns := []string{
		"Private", "private", "Private/**", "**/Private", "Private/*", "*", "**", "*.md", "**/*.md", "transcripts", "strasse", "straße",
		"stra??e", "stra?e", "files", "ﬁles", "café", "cafe\u0301/menu\u0301.md", "a?.md", "a*.md", "?.md", "a/**/d.md", "a/*/c/d.md", "a/**",
		"**/d.md", "Notes [draft].md", "notes [*", "100%.md", "a,b.md", "**/secret-*.md", "**/secret-*", "*/secret-*.md", "οδος", "ΟΔΟΣ/ΣΟΦΟΣ.md",
		"ᏣᎳᎩ", "ꮳꮃꭹ", "istanbul.md", "İstanbul.md", "Daily/2026-07-0?.md", "Daily/*", "daily/2026-*", "**/**", "a/**/**/d.md", "*/*", "***", "a/***/d.md", "*a*", "**a",
	}
	for _, pattern := range globPatterns {
		for _, p := range globPaths {
			globs = append(globs, globCase{pattern, p, MatchGlob(pattern, p)})
		}
	}
	type normalizeCase struct {
		Pattern   string `json:"pattern"`
		Canonical string `json:"canonical"`
		Error     string `json:"error"`
	}
	var normalized []normalizeCase
	for _, pattern := range []string{
		"Private", " Private ", "Private/", "Private//", "/Private", "", "  ", "/", "a//b", "a/./b", "a/../b", ".", "..", `a\b`, "a/b/", "**",
		"\tPrivate/**\n", ".hidden", "a/.b", "Private/ ", "a\"b",
	} {
		canonical, err := NormalizeGlob(pattern)
		c := normalizeCase{Pattern: pattern, Canonical: canonical}
		if err != nil {
			c.Error = err.Error()
		}
		normalized = append(normalized, c)
	}
	writeFixture(t, "globs.json", map[string]any{"matches": globs, "normalize": normalized})

	// Queries and snippets.
	type queryCase struct {
		Query string   `json:"query"`
		Terms []string `json:"terms"`
	}
	var queries []queryCase
	for _, q := range []string{
		"", "   ", "plan", "Plan ROADMAP", `"quarterly plan"`, `"quarterly   plan" costs`, `"open quote runs on`, `a"b c"d`, `""`, `" "`,
		"café CAFE cafe\u0301", "plan plan", "tab\tseparated\nwords", "nbsp\u00a0space", "ideographic\u3000space", `"  padded  "`, "Ñandú", `x "" y`,
		"e\u0301", "\u0301", "#tag", "a/b", `"`, `"""`,
	} {
		terms := parseQuery(q)
		if terms == nil {
			terms = []string{}
		}
		queries = append(queries, queryCase{q, terms})
	}
	type snippetCase struct {
		Line   string `json:"line"`
		Term   string `json:"term"`
		Text   string `json:"text"`
		At     int    `json:"at"`
		Length int    `json:"length"`
	}
	var snippets []snippetCase
	pad := strings.Repeat("lorem ipsum dolor sit amet ", 12)
	for _, c := range [][2]string{
		{"  short line with needle  ", "needle"},
		{pad + "needle" + pad, "needle"},
		{"needle " + pad + pad, "needle"},
		{pad + pad + " needle", "needle"},
		{strings.Repeat("ñandú café ", 30) + "Needle" + strings.Repeat(" ünïcödé", 30), "needle"},
		{strings.Repeat("한글 ", 80) + "needle" + strings.Repeat(" 텍스트", 80), "needle"},
		{strings.Repeat("e\u0301 ", 120) + "needle" + strings.Repeat(" a\u0308", 100), "needle"},
		{strings.Repeat("x", 199) + "needle", "needle"},
		{strings.Repeat("x", 194) + "needle", "needle"},
		{strings.Repeat("x", 195) + "needle", "needle"},
		{strings.Repeat("é", 300) + "CAFÉ" + strings.Repeat("é", 300), "cafe"},
		{strings.Repeat("a ", 150) + strings.Repeat("long term ", 30) + strings.Repeat(" b", 150), strings.TrimSpace(strings.Repeat("long term ", 25))},
		{strings.Repeat("🎉", 150) + "needle" + strings.Repeat("🎉", 150), "needle"},
		{strings.Repeat("ǅ ", 110) + "needle" + strings.Repeat(" ﬁ", 110), "needle"},
		{strings.Repeat(" ", 150) + "needle" + strings.Repeat(" ", 150), "needle"},
	} {
		line, term := c[0], c[1]
		folded := Fold(line)
		at := strings.Index(folded, term)
		if at < 0 {
			t.Fatalf("%q is not in %q", term, folded)
		}
		snippets = append(snippets, snippetCase{line, term, snippetText(line, folded, at, len(term)), at, len(term)})
	}
	writeFixture(t, "search.json", map[string]any{"queries": queries, "snippets": snippets})
}

// noteInputs are the texts of invented notes: every shape of frontmatter and of tag.
func noteInputs() []string {
	yamlBlocks := []string{
		"title: Plan", "title: \"Quoted: yes\"\ntags: [a, b]", "tags:\n  - one\n  - two/three\n  - \"#four\"", "tags: one, two , #three,, ",
		"tag: single", "tags: 2026", "tags: [1, 2.5, true, null, [nested], {a: b}]", "tags: {a: b}", "tags:\ntag: x", "tags: true",
		"date: 2026-07-10", "date: 2026-07-10T12:30:00Z", "date: 2026-07-10 12:30:00", "date: 2026-07-10T12:30:00.123456789+02:00",
		"date: 2026-7-1", "date: 2026-07-10t12:30:00-05:30", "date: \"2026-07-10\"", "date: 2026-13-45", "when: 12:30:00", "date: 2026-07-10 12:30",
		"date: 2026-07-10T12:30:00.5", "date: 2026-07-10 12:30:00 +2", "date: 2026-07-10    12:30:00   -01:00",
		"count: 12", "count: -7", "count: +7", "count: 0x1F", "count: 0o17", "count: 017", "count: 0b101", "count: 1_000", "count: 08", "count: 0x_1",
		"count: 18446744073709551615", "count: 18446744073709551616", "count: -9223372036854775808", "count: -9223372036854775809", "count: 9223372036854775808",
		"ratio: 1.5", "ratio: 1e3", "ratio: 1.0", "ratio: .5", "ratio: 5.", "ratio: 1e400", "ratio: -1.5e-7", "ratio: 1E+21", "ratio: 100000000000000000000.0",
		"ratio: 0.000001", "ratio: 0.0000001", "ratio: 1.7976931348623157e308", "ratio: .inf", "ratio: -.Inf", "ratio: +.INF", "ratio: .nan", "ratio: .NaN", "ratio: 6.02e23",
		"ratio: 1_000.5", "ratio: 0x1p4", "ratio: 190:20:30", "ratio: 1:30.5", "ratio: -0", "ratio: -0.0", "ratio: 12e03", "ratio: 3.", "ratio: 1e5", "ratio: 123456789012345678901234567890",
		"flag: true", "flag: True", "flag: TRUE", "flag: false", "flag: yes", "flag: No", "flag: on", "flag: OFF", "flag: y", "flag: n", "flag: tRue",
		"empty:", "empty: ~", "empty: null", "empty: Null", "empty: NULL", "empty: \"\"", "empty: ''", "empty: nUll",
		"text: plain words here", "text: 'single ''quoted'''", "text: \"double \\\"quoted\\\" \\n \\t \\u00e9 \\x41\"", "text: |\n  literal\n  block\n", "text: >\n  folded\n  block\n\n  second\n",
		"text: |-\n  stripped", "text: |+\n  kept\n\n", "text: >-\n  a\n  b", "text: multi\n  line plain\n  scalar", "text: \"multi\n  line \\\n  double\"",
		"nested:\n  inner:\n    deep: 1\n  list:\n    - a\n    - b: 2", "list:\n- a\n- b", "list: []", "map: {}", "mixed: [a, {b: c}, [d]]",
		"1: one\n2: two", "true: yes\nnull: nothing\n1.5: float", "? [a, b]\n: complex", "{a: b}: value", "? |\n  block key\n: value", "~: tilde",
		"a: 1\na: 2", "a: &x 1\nb: *x", "base: &base\n  x: 1\n  y: 2\nderived:\n  <<: *base\n  y: 3", "a: &x [1, 2]\nb: *x\nc: *x", "b: *missing",
		"m: {<<: {a: 1}, b: 2}", "m:\n  <<: [{a: 1}, {a: 2, b: 3}]\n  c: 4", "<<: {merged: top}",
		"s: !!str 123", "i: !!int \"42\"", "f: !!float 1", "b: !!binary aGVsbG8=", "t: !!timestamp 2026-07-10", "n: !!null x", "x: !custom value", "b: !!bool yes", "i: !!int 0x10",
		"s: !!str", "b: !!binary \"/w==\"", "f: !!float .inf", "i: !!int 1.5", "m: !!map {a: 1}", "q: !!seq [a]", "s: !!set {a, b}",
		"html: <b>bold</b> & more", "sep: \"line\u2028sep\"", "uni: ñandú 🎉", "url: https://example.com/a?b=c#d", "time: 12:30", "ver: 1.2.3", "path: C:\\notes",
		"- just\n- a list", "plain scalar only", "42", "", "   ", "# only a comment", "key: value # comment", "key: [unclosed", "key: \"unclosed", "\tkey: tab indented",
		"key: value\n\tbad: tab", "a: b: c", "a:\n  - b\n c: d", ": no key", "key:value", "key: 'it''s'", "key: @reserved", "key: `backtick`", "key: %percent",
		"key: [a, b,]", "key: {a: 1,}", "key: !!str\n", "key: |\n\ttab block", "---\ninner: doc", "a: 1\n---\nb: 2", "a: 1\n...\nb: 2", "%YAML 1.1\n---\na: 1",
		"long: " + strings.Repeat("word ", 40), "a: 1\r\nb: two\r\nc:\r\n  - x\r\n  - y", "k: \"\\ud83c\\udf89\"", "k: \"\\U0001F389\"", "k: \"\\q\"", "k: 0o8", "k: 0b2", "k: 0xZ",
		"k: 1__0", "k: _1", "k: 1_", "k: +.5", "k: -.5e3", "k: 1e", "k: e5", "k: 0.", "k: .", "k: -", "k: +", "k: 00", "k: 0", "k: -0x1A", "k: +0b11", "k: 0o_7",
		"k: 1.e5", "k: .e5", "k: 1.5e", "k: 0x", "k: 0b", "k: 0o", "k: 1,000", "k: Infinity", "k: NaN", "k: nan", "k: inf", "k: .Inf", "k: .INF", "k: .iNf", "k: -.inf", "k: .NAN",
		"aliases: [A, B]\ncssclasses: []\npublish: false\ncreated: 2026-07-01\nrating: 4.5",
	}
	var inputs []string
	for _, block := range yamlBlocks {
		inputs = append(inputs, "---\n"+block+"\n---\nBody text #body-tag\n")
	}
	inputs = append(inputs,
		"", "No frontmatter at all.\n", "---\n", "---", "---\n---\n", "---\n---", "---\n\n---\nbody", "---\ntitle: x\n", "---\ntitle: x\n...\nafter dots\n",
		"---\r\ntitle: CRLF\r\ntags: [a]\r\n---\r\nBody\r\n#crlf-tag\r\n", "\xef\xbb\xbf---\ntitle: BOM\ntags: bom\n---\n#after-bom\n",
		"\xef\xbb\xbf#bom-first tag\n", "\xef\xbb\xbf\xef\xbb\xbf---\na: 1\n---\n", " ---\ntitle: indented fence\n---\n", "--- \ntitle: space after fence\n---\n",
		"----\ntitle: four\n----\n", "---\ntitle: x\n--- \nnot closed by space\n", "---\ntitle: x\n---\n---\nsecond fence in body\n", "text\n---\ntitle: late\n---\n",
		"---\ntitle: x\n ---\nindented closer\n---\nreal\n", "---\ntitle: only cr\r---\rbody", "---\ntitle: x\n---", "---\ntitle: x\n---\n\n\n#spaced\n",
		"---\ntags: [fm]\n---\n#one #two/three #four-five #six_seven #a/b/c/ #/bad #123 #1a #a1 # heading\n##double #ñandú #日本 #e\u0301x\n",
		"word#notatag (#paren) [#bracket] \"#quoted\" #end.\n#dot.tag #semi;colon #excl! #q? a\t#tabbed\u00a0#nbsp\u3000#ideo\n",
		"`#code` and ``#double `tick` #inside`` then #real\n` #unclosed tick #visible\n``` not a fence ``` #inline\n",
		"```\n#in-fence\n```\n#after-fence\n~~~\n#in-tilde\n~~~\n#after-tilde\n",
		"```js\n#lang-fence\n````\n#still-in\n```\n#out\n", "````\n```\n#nested\n```\n````\n#done\n", "  ```\n#indented-fence\n  ```\n#x\n",
		"~~~\n```\n#mixed\n~~~\n#y\n", "```\n#never-closed\n#still\n", "~~\n#two-tildes\n", "```a`b\n#not-a-fence\n", "~~~a~b\n#tilde-fence\n~~~ \n#closed-with-space\n",
		"```\n#f\n``` x\n#not-closed-by-text\n```\n#z\n", "#a #A #a #b\n#b\n", "#-dash #_under #a- #a/ #a//b #a/1 #1/a #12/34\n", "\t #lead-tab\n    #indented\n",
		"#tag\r\n#crlf\r\n\r#cr-only\r", "#𝒜math #🎉emoji #a🎉b #٣ #٣a #a٣ #Ⅷ\n", "text #a#b #c,d #e.f #g'h #i\"j\n", "#tag1\n\n\n#tag2", "#",
		"line one\nline two\r\nline three\rline four\n\nlast", "trailing newline\n", "\n\n", "\r\n\r\n", "\r", "a\rb\r\nc\n\rd", "bad \xff bytes #tag\n",
		"---\ntags:\n  - Alpha\n  - alpha\n  - ALPHA/beta\ntag: [gamma, 7, 1.5, false]\n---\n#delta #Alpha\n",
		"---\ntags: \"quoted, list\"\n---\n", "---\ntags: |\n  block, of\n  tags\n---\n", "---\ntags:\n  - \"  spaced  \"\n  - \"#hash\"\n  - \"##two\"\n  - \"\"\n  - \"#\"\n  - ~\n---\n",
		"---\ntags: 2026-07-10\n---\n", "---\ntags: [2026-07-10, 0x10, 1e3, .inf, yes]\n---\n", "---\ntags: 1.0\ntag: 100000000000000000000000\n---\n", "---\nTags: [upper]\nTAG: x\n---\n",
	)
	return inputs
}
