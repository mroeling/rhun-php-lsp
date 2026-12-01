//! The language server's answers (LSP JSON) as rhun's types. Positions convert through the text
//! they were made for: an open document's, or a file's on disk.

use crate::text::{utf16_to_byte, Lines};
use crate::uri;
use rhun_ext::{
    CompletionItem, CompletionList, Diagnostic, DiagnosticTag, Doc, Field, Kind, Location, Pos,
    PreparedSnippet, Range, Severity, SignatureHelp, Symbol, SymbolKind, Target, TextEdit,
    WorkspaceEdit,
};
use serde_json::Value;

/// A file's text as the server saw it: an open document (with its version) or the bytes on disk.
pub struct Source {
    pub open: Option<(Doc, i64)>,
    pub text: Vec<u8>,
}

impl Source {
    /// A file that is not open, as rhun would read it: CR before LF dropped.
    pub fn disk(bytes: Vec<u8>) -> Source {
        let mut text = Vec::with_capacity(bytes.len());
        for (i, &b) in bytes.iter().enumerate() {
            if !(b == b'\r' && bytes.get(i + 1) == Some(&b'\n')) {
                text.push(b);
            }
        }
        Source { open: None, text }
    }
}

/// Plain or Markdown text of a hover's `contents` or an item's `documentation`: a string, a
/// `MarkupContent`, a `MarkedString` or a list of them.
pub fn markup(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let parts: Vec<String> = parts.iter().map(markup).filter(|s| !s.is_empty()).collect();
            parts.join("\n\n")
        }
        Value::Object(o) => {
            let value = o.get("value").and_then(Value::as_str).unwrap_or("");
            match o.get("language").and_then(Value::as_str) {
                Some(lang) => format!("```{lang}\n{value}\n```"),
                None => value.to_string(),
            }
        }
        _ => String::new(),
    }
}

/// `Location`, `Location[]` or `LocationLink[]`, in the server's order; places in files that are
/// not `file://` (the server's built-in stubs) or cannot be read are left out.
pub fn locations(v: &Value, source: &mut impl FnMut(&str) -> Option<Source>) -> Vec<Location> {
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(_) => vec![v],
        _ => vec![],
    };
    let mut out = Vec::new();
    for item in items {
        // a LocationLink has targetUri and targetSelectionRange (the name), a Location uri and range
        let (u, r) = match item.get("targetUri") {
            Some(u) => (u, &item["targetSelectionRange"]),
            None => (&item["uri"], &item["range"]),
        };
        let Some(path) = u.as_str().and_then(uri::to_path) else {
            continue;
        };
        let Some(src) = source(&path) else { continue };
        let lines = Lines::new(&src.text);
        let range = lines.range(r);
        let preview = String::from_utf8_lossy(lines.line(range.start.line as usize - 1));
        let target = match src.open {
            Some((doc, _)) => Target::Doc(doc),
            None => Target::Path(path),
        };
        out.push(Location::new(target, range).text(preview.trim()));
    }
    out
}

/// `DocumentSymbol[]` (a tree, flattened depth first with depths) or `SymbolInformation[]`
/// (flat), in document order.
pub fn symbols(v: &Value, lines: &Lines) -> Vec<Symbol> {
    let mut out = Vec::new();
    if let Some(items) = v.as_array() {
        add_symbols(items, 0, lines, &mut out);
    }
    out
}

fn add_symbols(items: &[Value], depth: u32, lines: &Lines, out: &mut Vec<Symbol>) {
    let mut items: Vec<(Range, &Value)> = items
        .iter()
        .map(|s| {
            let r = s.get("location").map_or(&s["range"], |l| &l["range"]);
            (lines.range(r), s)
        })
        .collect();
    items.sort_by_key(|(r, _)| (r.start.line, r.start.col));
    for (range, s) in items {
        let name = s["name"].as_str().unwrap_or("");
        let kind = symbol_kind(s["kind"].as_u64().unwrap_or(0));
        let detail = s["detail"].as_str().unwrap_or("");
        out.push(Symbol::new(range, kind, depth, name).detail(detail));
        if let Some(children) = s["children"].as_array() {
            add_symbols(children, depth + 1, lines, out);
        }
    }
}

fn symbol_kind(n: u64) -> SymbolKind {
    use SymbolKind::*;
    match n {
        1 => File,
        2 => Module,
        3 => Namespace,
        4 => Package,
        5 => Class,
        6 => Method,
        7 => Property,
        8 => Field,
        9 => Constructor,
        10 => Enum,
        11 => Interface,
        13 => Variable,
        14 => Constant,
        15 => String,
        16 => Number,
        17 => Boolean,
        18 => Array,
        19 => Object,
        20 => Key,
        21 => Null,
        22 => EnumMember,
        23 => Struct,
        24 => Event,
        25 => Operator,
        26 => TypeParameter,
        _ => Function,
    }
}

fn completion_kind(n: u64) -> Kind {
    use Kind::*;
    match n {
        2 => Method,
        3 | 4 => Function, // function, constructor
        5 => Field,
        6 => Variable,
        7 => Class,
        8 => Interface,
        9 => Module,
        10 => Property,
        13 => Enum,
        14 => Keyword,
        15 => Snippet,
        17 => File,
        19 => Folder,
        20 | 21 => Constant, // enum member, constant
        22 => Struct,
        12 => Value,
        _ => Text,
    }
}

pub fn text_edits(v: &Value, lines: &Lines) -> Vec<TextEdit> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|e| {
                    TextEdit::new(
                        lines.range(&e["range"]),
                        e["newText"].as_str().unwrap_or(""),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A `WorkspaceEdit` (`changes` or `documentChanges`). Creating, renaming or deleting files is
/// refused: this version of the extension does not ask rhun for file operations.
pub fn workspace_edit(
    v: &Value,
    source: &mut impl FnMut(&str) -> Option<Source>,
) -> Result<WorkspaceEdit, String> {
    let mut per_file: Vec<(String, &Value)> = Vec::new();
    if let Some(dc) = v["documentChanges"].as_array() {
        for c in dc {
            if c.get("kind").is_some() {
                return Err(
                    "the change creates, renames or deletes files, which is not supported yet"
                        .into(),
                );
            }
            per_file.push((
                c["textDocument"]["uri"].as_str().unwrap_or("").to_string(),
                &c["edits"],
            ));
        }
    } else if let Some(ch) = v["changes"].as_object() {
        for (u, edits) in ch {
            per_file.push((u.clone(), edits));
        }
    }
    let mut out = WorkspaceEdit::new();
    for (u, edits) in per_file {
        let path = uri::to_path(&u).ok_or_else(|| format!("cannot change {u}"))?;
        let src = source(&path).ok_or_else(|| format!("cannot read {path}"))?;
        let edits = text_edits(edits, &Lines::new(&src.text));
        out = match src.open {
            Some((doc, version)) => out.doc(doc, version, edits),
            None => out.file(&path, None, edits),
        };
    }
    Ok(out)
}

pub fn diagnostics(v: &Value, lines: &Lines) -> Vec<Diagnostic> {
    let Some(items) = v.as_array() else {
        return vec![];
    };
    items
        .iter()
        .map(|d| Diagnostic {
            range: lines.range(&d["range"]),
            severity: match d["severity"].as_u64() {
                Some(1) => Severity::Error,
                Some(2) => Severity::Warning,
                _ => Severity::Info, // information, hint, or none given
            },
            source: d["source"].as_str().unwrap_or("phpantom").to_string(),
            message: d["message"].as_str().unwrap_or("").to_string(),
            code: match &d["code"] {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            },
            href: d["codeDescription"]["href"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            tags: d["tags"]
                .as_array()
                .map(|t| {
                    t.iter()
                        .filter_map(|t| match t.as_u64() {
                            Some(1) => Some(DiagnosticTag::Unnecessary),
                            Some(2) => Some(DiagnosticTag::Deprecated),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            ..Default::default()
        })
        .collect()
}

/// `SignatureHelp` as rhun's one signature: the active one, its active parameter located in the
/// label (a parameter label is a substring or UTF-16 offsets into it).
pub fn signature(v: &Value) -> Option<SignatureHelp> {
    let sigs = v["signatures"].as_array().filter(|s| !s.is_empty())?;
    let active = v["activeSignature"].as_u64().unwrap_or(0) as usize;
    let sig = sigs.get(active).unwrap_or(&sigs[0]);
    let label = sig["label"].as_str().unwrap_or("");
    let mut help = SignatureHelp::new(label).doc(&markup(&sig["documentation"]));
    let param = sig["activeParameter"]
        .as_u64()
        .or(v["activeParameter"].as_u64());
    let params = sig["parameters"].as_array();
    if let (Some(p), Some(params)) = (param, params) {
        if let Some(pl) = params.get(p as usize).map(|p| &p["label"]) {
            help.active = match pl {
                Value::String(s) => label.find(s.as_str()).map(|at| (at, at + s.len())),
                Value::Array(a) if a.len() == 2 => {
                    let from = utf16_to_byte(label.as_bytes(), a[0].as_u64().unwrap_or(0) as usize);
                    let to = utf16_to_byte(label.as_bytes(), a[1].as_u64().unwrap_or(0) as usize);
                    (from < to).then_some((from, to))
                }
                _ => None,
            };
        }
    }
    Some(help)
}

/// The start of the PHP word that ends at `col` (1-based byte column) in `line`: letters,
/// digits, `_` and non-ASCII bytes.
pub fn word_start(line: &[u8], col: u32) -> u32 {
    let mut i = (col as usize - 1).min(line.len());
    while i > 0
        && (line[i - 1].is_ascii_alphanumeric() || line[i - 1] == b'_' || line[i - 1] >= 0x80)
    {
        i -= 1;
    }
    i as u32 + 1
}

/// A completion answer (`CompletionList` or `CompletionItem[]`) at `at` in `lines`.
/// `resolve` adds each item's JSON as its resolve data (feature `complete-items`); `snippets`
/// sends a snippet's tab stops as rhun's fields (feature `snippets`), else its plain text.
pub fn completion(
    v: &Value,
    lines: &Lines,
    at: Pos,
    resolve: bool,
    snippets: bool,
) -> CompletionList {
    let (items, incomplete) = match v {
        Value::Array(a) => (a.as_slice(), false),
        Value::Object(_) => (
            v["items"].as_array().map_or(&[][..], |a| a.as_slice()),
            v["isIncomplete"].as_bool().unwrap_or(false),
        ),
        _ => (&[][..], false),
    };
    let line = lines.line(at.line as usize - 1);
    let start = word_start(line, at.col);
    let mut out = Vec::with_capacity(items.len());
    for it in items.iter().take(4096) {
        let label = it["label"].as_str().unwrap_or("");
        let edit = &it["textEdit"];
        // a TextEdit has range; an InsertReplaceEdit has insert (the range typing replaces)
        let edit_range = edit.get("range").or_else(|| edit.get("insert"));
        let raw = edit["newText"]
            .as_str()
            .or(it["insertText"].as_str())
            .unwrap_or(label);
        // PHPantom sends snippets (a call's arguments) even to a client without snippet support
        let snippet = (it["insertTextFormat"].as_u64() == Some(2)).then(|| prepare_snippet(raw));
        let insert = snippet.as_ref().map_or(raw, |s| s.text.as_str());
        let range = match edit_range {
            Some(r) => lines.range(r),
            None => {
                // a variable's insert text keeps its $, which is not part of the word
                let s = if insert.starts_with('$') && start > 1 && line[start as usize - 2] == b'$'
                {
                    start - 1
                } else {
                    start
                };
                Range::new(Pos::new(at.line, s), at)
            }
        };
        let mut detail = it["detail"].as_str().unwrap_or("").to_string();
        if detail.is_empty() {
            detail = it["labelDetails"]["description"]
                .as_str()
                .unwrap_or("")
                .to_string();
        }
        let mut item = CompletionItem::new(
            range,
            completion_kind(it["kind"].as_u64().unwrap_or(1)),
            label,
        )
        .insert(insert)
        .detail(&detail)
        .doc(&markup(&it["documentation"]));
        match snippet {
            Some(s) if snippets && s.validate().is_ok() => item = item.snippet(s),
            // without fields, the cursor goes where the first one would have been
            Some(s) => {
                let first = s
                    .fields
                    .iter()
                    .filter(|f| f.group > 0)
                    .min_by_key(|f| f.group);
                if let Some(f) = first.or_else(|| s.fields.iter().find(|f| f.group == 0)) {
                    item = item.cursor(f.start);
                }
            }
            None => {}
        }
        for e in text_edits(&it["additionalTextEdits"], lines) {
            item = item.edit(e.range, &e.text);
        }
        if resolve {
            if let Some(f) = it["filterText"].as_str() {
                item = item.filter(f);
            }
            // the server may add the `use` import when the item resolves, unless it came with it
            item = item.resolve(it.to_string().as_bytes(), !has_edits(it));
        }
        out.push(item);
    }
    let mut list = CompletionList::new(out);
    list.incomplete = incomplete || items.len() > 4096;
    list
}

/// Whether a completion item already holds its additional edits (a `use` import): its
/// resolution may not add them again (LSP: resolve only fills in what the item lacks).
pub fn has_edits(item: &Value) -> bool {
    item["additionalTextEdits"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
}

/// An LSP snippet as rhun's prepared snippet: the text with every placeholder's default, and a
/// field for each tab stop. A tab stop's later occurrences mirror its first one's text, a choice
/// starts as its first option, and a variable (`${NAME:default}`) is its default text.
pub fn prepare_snippet(src: &str) -> PreparedSnippet {
    let mut p = Prepare::default();
    p.run(src.as_bytes(), 0, false);
    PreparedSnippet {
        text: p.out,
        fields: p.fields,
    }
}

/// The end of a field whose text is still being written.
const OPEN: usize = usize::MAX;

#[derive(Default)]
struct Prepare {
    out: String,
    fields: Vec<Field>,
    /// Each group's first field record (0-based), for its mirrors.
    primaries: std::collections::HashMap<u32, usize>,
    /// Inside a mirror's or a variable's default: text only, no fields.
    plain: bool,
}

impl Prepare {
    /// Copies `s`; inside a placeholder (`nested`) up to its closing brace, whose index it
    /// returns. `parent` is the 1-based field record of the enclosing primary, or 0.
    fn run(&mut self, s: &[u8], parent: usize, nested: bool) -> usize {
        let mut i = 0;
        while i < s.len() {
            match s[i] {
                b'\\'
                    if i + 1 < s.len() && matches!(s[i + 1], b'$' | b'}' | b'\\' | b',' | b'|') =>
                {
                    self.out.push(s[i + 1] as char);
                    i += 2;
                }
                b'}' if nested => return i, // the end of the enclosing placeholder
                b'$' => i = self.dollar(s, i, parent),
                _ => {
                    // a run of ordinary bytes (keeps UTF-8 sequences whole)
                    let run = s[i..]
                        .iter()
                        .take_while(|&&b| !matches!(b, b'\\' | b'}' | b'$'))
                        .count()
                        .max(1);
                    self.out.push_str(&String::from_utf8_lossy(&s[i..i + run]));
                    i += run;
                }
            }
        }
        i
    }

    /// A `$` at `s[i]`: a tab stop, a placeholder, a choice, a variable or a plain `$`; the index
    /// after it.
    fn dollar(&mut self, s: &[u8], i: usize, parent: usize) -> usize {
        let digits = |from: usize| {
            s[from.min(s.len())..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count()
        };
        let number = |from: usize, n: usize| {
            std::str::from_utf8(&s[from..from + n])
                .ok()?
                .parse::<u32>()
                .ok()
        };
        let d = digits(i + 1);
        if d > 0 {
            // $1: an empty tab stop
            if let Some(group) = number(i + 1, d) {
                self.stop(group, parent, |_| {});
            }
            return i + 1 + d;
        }
        if s.get(i + 1) != Some(&b'{') {
            self.out.push('$');
            return i + 1;
        }
        let d = digits(i + 2);
        let mut j = i + 2 + d;
        let Some(group) = (d > 0).then(|| number(i + 2, d)).flatten() else {
            // ${NAME} or ${NAME:default}: a variable this client does not know, its default
            let name = s[j..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                .count();
            j += name;
            if s.get(j) == Some(&b':') {
                let plain = std::mem::replace(&mut self.plain, true);
                j += 1 + self.run(&s[j + 1..], parent, true);
                self.plain = plain;
            }
            return j + 1;
        };
        match s.get(j) {
            Some(b':') => {
                let mut end = j;
                self.stop(group, parent, |p| {
                    end += 1 + p.run(&s[end + 1..], p.fields.len(), true)
                });
                end + 1
            }
            Some(b'|') => {
                // a choice: its first option (escapes kept simple: up to the next , or |)
                let close = s[j + 1..]
                    .iter()
                    .position(|&b| b == b'|')
                    .map_or(s.len(), |p| j + 1 + p);
                let first = s[j + 1..close].split(|&b| b == b',').next().unwrap_or(&[]);
                let first = String::from_utf8_lossy(first).into_owned();
                self.stop(group, parent, |p| p.out.push_str(&first));
                close + 2 // past "|}"
            }
            Some(b'}') => {
                // ${1}: an empty tab stop, as $1
                self.stop(group, parent, |_| {});
                j + 1
            }
            _ => j + 1, // malformed: dropped
        }
    }

    /// One occurrence of tab stop `group`: `body` writes its default text. The first occurrence
    /// is a field whose nested fields name it as parent; a later one is a mirror with the first's
    /// text (its own default is dropped).
    fn stop(&mut self, group: u32, parent: usize, body: impl FnOnce(&mut Prepare)) {
        let start = self.out.len();
        if self.plain {
            body(self);
            return;
        }
        if let Some(k) = self.primaries.get(&group).copied() {
            // the default goes nowhere: parse it into a throwaway buffer
            let mut scratch = Prepare {
                plain: true,
                ..Default::default()
            };
            body(&mut scratch);
            let f = &self.fields[k];
            if f.end != OPEN {
                let text = self.out[f.start..f.end].to_string();
                self.out.push_str(&text);
                self.fields.push(Field {
                    group,
                    start,
                    end: self.out.len(),
                    parent,
                });
            }
            return;
        }
        let k = self.fields.len();
        self.fields.push(Field {
            group,
            start,
            end: OPEN,
            parent,
        });
        self.primaries.insert(group, k);
        body(self);
        self.fields[k].end = self.out.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(l1: u32, c1: u32, l2: u32, c2: u32) -> Range {
        Range::new(Pos::new(l1, c1), Pos::new(l2, c2))
    }

    #[test]
    fn markup_takes_every_shape() {
        assert_eq!(markup(&json!("a")), "a");
        assert_eq!(
            markup(&json!({"kind": "markdown", "value": "**b**"})),
            "**b**"
        );
        assert_eq!(
            markup(&json!([{"language": "php", "value": "x()"}, "doc"])),
            "```php\nx()\n```\n\ndoc"
        );
        assert_eq!(markup(&Value::Null), "");
    }

    #[test]
    fn locations_take_links_and_skip_stubs() {
        let text = b"<?php\nfunction f() {}\n".to_vec();
        let v = json!([
            {"uri": "file:///p/a.php", "range": {"start": {"line": 1, "character": 9}, "end": {"line": 1, "character": 10}}},
            {"targetUri": "file:///p/b.php", "targetRange": {}, "targetSelectionRange": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 8}}},
            {"uri": "phpantom://stubs/Core.php", "range": {}}
        ]);
        let mut src = |p: &str| match p {
            "/p/a.php" => Some(Source {
                open: Some((7, 3)),
                text: text.clone(),
            }),
            "/p/b.php" => Some(Source::disk(b"<?php\r\nfunction g() {}\r\n".to_vec())),
            _ => None,
        };
        let got = locations(&v, &mut src);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].target, Target::Doc(7));
        assert_eq!(got[0].range, r(2, 10, 2, 11));
        assert_eq!(got[0].text, "function f() {}");
        assert_eq!(got[1].target, Target::Path("/p/b.php".into()));
        assert_eq!(got[1].text, "function g() {}");
    }

    #[test]
    fn symbols_flatten_the_tree_in_document_order() {
        // the shape phpantom answers documentSymbol with
        let text = b"<?php\nnamespace App;\n\nclass Greeter {\n    public function greet() {}\n}\nfunction main() {}\n";
        let lines = Lines::new(text);
        let pos = |l: u32, c: u32| json!({"line": l, "character": c});
        let v = json!([
            {"name": "main", "detail": "(): void", "kind": 12, "range": {"start": pos(6, 0), "end": pos(6, 18)}},
            {"name": "Greeter", "kind": 5, "range": {"start": pos(3, 0), "end": pos(5, 1)},
             "children": [{"name": "greet", "detail": "public (): void", "kind": 6, "range": {"start": pos(4, 4), "end": pos(4, 30)}}]}
        ]);
        let got = symbols(&v, &lines);
        let names: Vec<(&str, u32)> = got.iter().map(|s| (s.name.as_str(), s.depth)).collect();
        assert_eq!(names, [("Greeter", 0), ("greet", 1), ("main", 0)]);
        assert_eq!(got[0].kind, SymbolKind::Class);
        assert_eq!(got[1].kind, SymbolKind::Method);
        assert_eq!(got[2].detail, "(): void");
    }

    #[test]
    fn signature_locates_the_parameter_from_utf16_offsets() {
        // phpantom's answer inside greet("x")
        let v = json!({"signatures": [{"label": "(string $é, int $n): string", "parameters": [{"label": [1, 10]}, {"label": [12, 18]}]}],
                       "activeSignature": 0, "activeParameter": 1});
        let s = signature(&v).unwrap();
        assert_eq!(
            &s.signature[s.active.unwrap().0..s.active.unwrap().1],
            "int $n"
        );
        let v = json!({"signatures": [{"label": "f(a, b)", "parameters": [{"label": "a"}, {"label": "b"}], "activeParameter": 0}]});
        assert_eq!(signature(&v).unwrap().active, Some((2, 3)));
        assert!(signature(&json!({"signatures": []})).is_none());
    }

    #[test]
    fn diagnostics_map_severity_code_and_tags() {
        let lines = Lines::new(b"<?php\n$g->nope();\n");
        let v = json!([{"range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 8}},
                         "severity": 2, "code": "unknown_member", "source": "phpantom", "message": "Method nope() not found", "tags": [1, 9]}]);
        let d = &diagnostics(&v, &lines)[0];
        assert_eq!(d.range, r(2, 5, 2, 9));
        assert!(matches!(d.severity, Severity::Warning));
        assert_eq!(
            (d.code.as_str(), d.source.as_str()),
            ("unknown_member", "phpantom")
        );
        assert_eq!(d.tags, [DiagnosticTag::Unnecessary]);
    }

    #[test]
    fn completion_ranges_cover_the_word_and_a_variables_dollar() {
        let lines = Lines::new(b"<?php\n$g->gr\n$na\n");
        // phpantom's method item: no textEdit, insertText without the arrow
        let v = json!([{"label": "greet($name)", "kind": 2, "detail": "string", "filterText": "greet", "insertText": "greet", "data": {"m": "greet"}}]);
        let l = completion(&v, &lines, Pos::new(2, 7), true, false);
        let it = &l.items[0];
        assert_eq!(
            (it.range, it.insert.as_str(), it.kind),
            (r(2, 5, 2, 7), "greet", Kind::Method)
        );
        assert_eq!(it.filter, "greet");
        assert!(it.resolve.is_some() && it.resolve_edits);
        let v = json!({"isIncomplete": true, "items": [{"label": "$name", "kind": 6}]});
        let l = completion(&v, &lines, Pos::new(3, 4), false, false);
        assert!(l.incomplete);
        assert_eq!(
            (l.items[0].range, l.items[0].insert.as_str()),
            (r(3, 1, 3, 4), "$name")
        );
    }

    #[test]
    fn completion_takes_text_edits_and_imports() {
        let lines = Lines::new(b"<?php\nnamespace A;\nnew Gre\n");
        let pos = |l: u32, c: u32| json!({"line": l, "character": c});
        let v = json!([{"label": "Greeter", "kind": 7,
            "textEdit": {"range": {"start": pos(2, 4), "end": pos(2, 7)}, "newText": "Greeter($1)"}, "insertTextFormat": 2,
            "additionalTextEdits": [{"range": {"start": pos(1, 12), "end": pos(1, 12)}, "newText": "\n\nuse B\\Greeter;"}]}]);
        let it = &completion(&v, &lines, Pos::new(3, 8), false, false).items[0];
        assert_eq!(
            (it.range, it.insert.as_str(), it.cursor),
            (r(3, 5, 3, 8), "Greeter()", Some(8))
        );
        assert!(it.snippet.is_none());
        // with the snippets feature the tab stop is a field instead
        let it = &completion(&v, &lines, Pos::new(3, 8), false, true).items[0];
        assert_eq!((it.insert.as_str(), it.cursor), ("Greeter()", None));
        assert_eq!(it.snippet.as_ref().map(|s| s.fields.len()), Some(1));
        assert_eq!(
            it.edits,
            [(r(2, 13, 2, 13), "\n\nuse B\\Greeter;".to_string())]
        );
        // its resolution may not add the import again, so accepting it need not wait
        let it = &completion(&v, &lines, Pos::new(3, 8), true, true).items[0];
        assert!(it.resolve.is_some() && !it.resolve_edits);
    }

    fn fields(s: &PreparedSnippet) -> Vec<(u32, &str, usize)> {
        s.fields
            .iter()
            .map(|f| (f.group, &s.text[f.start..f.end], f.parent))
            .collect()
    }

    #[test]
    fn snippets_become_prepared_fields() {
        // PHPantom's call completion
        let s = prepare_snippet("greet(${1:\\$name})$0");
        assert_eq!(s.text, "greet($name)");
        assert_eq!(fields(&s), [(1, "$name", 0), (0, "", 0)]);
        assert!(s.validate().is_ok());

        let s = prepare_snippet("f(${1:a ${2:b}}, $1, ${3|x,y|}) {}");
        assert_eq!(s.text, "f(a b, a b, x) {}");
        assert_eq!(
            fields(&s),
            [(1, "a b", 0), (2, "b", 1), (1, "a b", 0), (3, "x", 0)]
        );
        assert!(s.validate().is_ok());

        // a variable is its default; a plain $ and a top-level } are text
        let s = prepare_snippet("${TM_FILENAME:file}: $ 5 é}");
        assert_eq!((s.text.as_str(), s.fields.len()), ("file: $ 5 é}", 0));

        // braces without a default are tab stops too
        let s = prepare_snippet("f(${1}, ${2})${0}");
        assert_eq!(s.text, "f(, )");
        assert_eq!(fields(&s), [(1, "", 0), (2, "", 0), (0, "", 0)]);
        assert!(s.validate().is_ok());

        // a mirror inside its own primary gets no field
        let s = prepare_snippet("${1:a $1}");
        assert_eq!(fields(&s), [(1, "a ", 0)]);
    }

    #[test]
    fn workspace_edits_target_open_documents_and_files() {
        let pos = |l: u32, c: u32| json!({"line": l, "character": c});
        let e = |l| json!([{"range": {"start": pos(l, 0), "end": pos(l, 2)}, "newText": "$x"}]);
        let v = json!({"changes": {"file:///p/a.php": e(1), "file:///p/b.php": e(0)}});
        let mut src = |p: &str| match p {
            "/p/a.php" => Some(Source {
                open: Some((1, 5)),
                text: b"<?php\n$g;\n".to_vec(),
            }),
            _ => Some(Source::disk(b"$g\n".to_vec())),
        };
        let we = workspace_edit(&v, &mut src).unwrap();
        assert_eq!(we.files.len(), 2);
        let a = we
            .files
            .iter()
            .find(|f| f.target == Target::Doc(1))
            .unwrap();
        assert_eq!((a.version, a.edits[0].range), (Some(5), r(2, 1, 2, 3)));
        let b = we
            .files
            .iter()
            .find(|f| f.target == Target::Path("/p/b.php".into()))
            .unwrap();
        assert_eq!(b.version, None);
        let ops = json!({"documentChanges": [{"kind": "create", "uri": "file:///p/c.php"}]});
        assert!(workspace_edit(&ops, &mut src).is_err());
    }

    #[test]
    fn word_start_stops_at_non_word_bytes() {
        assert_eq!(word_start(b"$g->gr", 7), 5);
        assert_eq!(word_start("é_x1".as_bytes(), 6), 1);
        assert_eq!(word_start(b"a b", 3), 3);
    }
}
