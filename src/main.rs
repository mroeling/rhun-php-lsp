//! rhun-php-lsp: PHP language features in rhun from the PHPantom language server
//! (https://github.com/PHPantom-dev/phpantom_lsp), which the release ships beside this program.
//! It keeps the open PHP documents in step with the server, shows its diagnostics and progress,
//! and answers rhun's completion, signature help, hover, definition, references, symbols, rename
//! and format requests by asking the server. The protocol: https://rhun.app/extensions/v1/ and
//! v1.1/; the SDK: rhun-ext (rust/rhun-ext in rhun-editor/extension-protocol).

mod convert;
mod docs;
mod install;
mod server;
mod text;
mod uri;

use convert::Source;
use docs::Docs;
use rhun_ext::complete::Trigger;
use rhun_ext::{
    parse_edits, run, CompleteRequest, CompletionList, Doc, Event, Ext, Feature, FormatRequest,
    Handler, Hover, HoverRequest, Location, Opened, Pos, PosRequest, Range, RenameRequest,
    Resolution, ResolveRequest, SignatureHelp, SignatureRequest, Symbol, WorkspaceEdit,
};
use serde_json::{json, Value};
use server::{Incoming, Server, Writer};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use text::Lines;

/// Deadlines for the server's answers, inside rhun's own limits for each query.
const INITIALIZE: Duration = Duration::from_secs(60);
const QUICK: Duration = Duration::from_millis(900); // completion resolve: rhun waits 1 s
                                                    // completion and signature help: rhun keeps asking while the list or help shows, but rhun's
                                                    // requests wait one at a time, edits included, so no answer may hold them up for long
const TYPING: Duration = Duration::from_secs(3);
const HOVER: Duration = Duration::from_millis(2500); // rhun waits 3 s
const NAVIGATE: Duration = Duration::from_millis(4500); // definition, symbols: 5 s
const SLOW: Duration = Duration::from_secs(9); // references, format: 10 s
const RENAME: Duration = Duration::from_secs(14); // 15 s

#[derive(Default)]
struct State {
    docs: Docs,
    /// The running server, once it answered `initialize`.
    server: Option<Arc<Server>>,
    /// The server's capabilities.
    caps: Value,
    starting: bool,
    /// Counts starts: a server whose start or exit belongs to an older one is ignored.
    generation: u64,
}

type Shared = Arc<Mutex<State>>;

#[derive(Default)]
struct Php {
    state: Shared,
    project: Option<String>,
}

impl Php {
    /// Starts the server on a thread (the first start may download it), unless one runs.
    fn start(&self, ext: &Ext) {
        let generation = {
            let mut st = self.state.lock().unwrap();
            if st.starting || st.server.is_some() {
                return;
            }
            st.starting = true;
            st.generation += 1;
            st.generation
        };
        let (ext, state, project) = (ext.clone(), self.state.clone(), self.project.clone());
        thread::spawn(move || {
            if let Err(e) = start_server(&ext, &state, project, generation) {
                eprintln!("php-lsp: {e}");
                let _ = ext.status(&format!("PHPantom: {e}"));
                let mut st = state.lock().unwrap();
                if st.generation == generation {
                    st.starting = false;
                }
            }
        });
    }

    /// Stops the server, if one runs; `grace` for it to leave by itself.
    fn stop(&self, grace: Duration) {
        let server = {
            let mut st = self.state.lock().unwrap();
            st.generation += 1; // its exit is expected now
            st.starting = false;
            st.server.take()
        };
        if let Some(s) = server {
            s.stop(grace);
        }
    }

    /// The server and a snapshot of a document for a query; `None` before the server is ready
    /// or for a document it was not told about.
    fn query(&self, doc: Doc) -> Option<(Arc<Server>, Value, Vec<u8>)> {
        let st = self.state.lock().unwrap();
        let server = st.server.clone()?;
        let d = st.docs.get(doc)?;
        Some((server, docs::text_document(d), d.text.clone()))
    }

    /// The common shape of a positional query: the result, and the text it refers to.
    fn ask_at(
        &self,
        doc: Doc,
        at: Pos,
        method: &str,
        extra: Value,
        timeout: Duration,
    ) -> Option<(Value, Vec<u8>)> {
        let (server, td, text) = self.query(doc)?;
        let mut params = json!({ "textDocument": td, "position": Lines::new(&text).to_lsp(at) });
        if let (Value::Object(p), Value::Object(e)) = (&mut params, extra) {
            p.extend(e);
        }
        match server.request(method, params, timeout) {
            Ok(v) if !v.is_null() => Some((v, text)),
            Ok(_) => None,
            Err(e) => {
                eprintln!("php-lsp: {method}: {e}");
                None
            }
        }
    }

    /// A file's text for converting the server's positions: the open document's, else the disk's.
    fn source(&self) -> impl FnMut(&str) -> Option<Source> + '_ {
        move |path: &str| {
            {
                let st = self.state.lock().unwrap();
                if let Some((doc, d)) = st.docs.by_uri(&uri::from_path(path)) {
                    return Some(Source {
                        open: Some((doc, d.version)),
                        text: d.text.clone(),
                    });
                }
            }
            std::fs::read(path).ok().map(Source::disk)
        }
    }

    fn opened(&mut self, ext: &Ext, o: &Opened) {
        if !docs::is_php(&o.path) {
            return;
        }
        // the text as it is now: edits events up to this version are skipped when they come
        let Ok((text, version)) = ext.text(o.doc) else {
            return;
        };
        let mut st = self.state.lock().unwrap();
        let server = st.server.clone();
        if let (Some(d), Some(s)) = (st.docs.open(o.doc, &o.path, text, version), server) {
            s.notify("textDocument/didOpen", docs::did_open(d));
        }
    }

    fn edits(&mut self, ext: &Ext, ev: &Event) {
        let (doc, version) = (ev.num(0) as Doc, ev.num(1));
        let result = match parse_edits(&ev.body) {
            Ok(edits) => self.state.lock().unwrap().docs.edit(doc, version, &edits),
            Err(e) => Err(e),
        };
        match result {
            Ok(Some(params)) => self.notify("textDocument/didChange", params),
            Ok(None) => {}
            Err(e) => {
                eprintln!("php-lsp: edits of document {doc}: {e}; fetching its text again");
                self.resync(ext, doc);
            }
        }
    }

    fn resync(&mut self, ext: &Ext, doc: Doc) {
        let Ok((text, version)) = ext.text(doc) else {
            return;
        };
        let params = self.state.lock().unwrap().docs.replace(doc, version, text);
        if let Some(p) = params {
            self.notify("textDocument/didChange", p);
        }
    }

    fn notify(&self, method: &str, params: Value) {
        if let Some(s) = &self.state.lock().unwrap().server {
            s.notify(method, params);
        }
    }

    fn locations(
        &self,
        req: &PosRequest,
        method: &str,
        extra: Value,
        timeout: Duration,
    ) -> Vec<Location> {
        match self.ask_at(req.doc, req.at, method, extra, timeout) {
            Some((v, _)) => convert::locations(&v, &mut self.source()),
            None => vec![],
        }
    }
}

impl Handler for Php {
    fn ready(&mut self, ext: &Ext, project: Option<&str>) {
        self.project = project.map(str::to_string);
        self.start(ext);
    }

    fn event(&mut self, ext: &Ext, ev: &Event) {
        match ev.name.as_str() {
            "opened" => {
                if let Some(o) = Opened::parse(ev) {
                    self.opened(ext, &o);
                }
            }
            "edits" => self.edits(ext, ev),
            "resync" => self.resync(ext, ev.num(0) as Doc),
            "saved" => {
                let st = self.state.lock().unwrap();
                if let (Some(s), Some(d)) = (&st.server, st.docs.get(ev.num(0) as Doc)) {
                    s.notify(
                        "textDocument/didSave",
                        json!({ "textDocument": docs::text_document(d) }),
                    );
                }
            }
            "closed" => {
                let mut st = self.state.lock().unwrap();
                if let Some(d) = st.docs.close(ev.num(0) as Doc) {
                    if let Some(s) = &st.server {
                        s.notify(
                            "textDocument/didClose",
                            json!({ "textDocument": docs::text_document(&d) }),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn command(&mut self, ext: &Ext, name: &str, _doc: Doc) {
        if name == "restart" {
            self.stop(Duration::from_secs(2));
            let _ = ext.status("PHPantom: restarting…");
            self.start(ext);
        }
    }

    fn complete(&mut self, ext: &Ext, req: &CompleteRequest) -> CompletionList {
        let context = match req.trigger {
            Trigger::Char(c) => json!({ "triggerKind": 2, "triggerCharacter": c.to_string() }),
            Trigger::Incomplete => json!({ "triggerKind": 3 }),
            _ => json!({ "triggerKind": 1 }),
        };
        let Some((v, text)) = self.ask_at(
            req.doc,
            req.at,
            "textDocument/completion",
            json!({ "context": context }),
            TYPING,
        ) else {
            return CompletionList::default();
        };
        let resolve = ext.has(Feature::CompleteItems)
            && self.state.lock().unwrap().caps["completionProvider"]["resolveProvider"] == true;
        convert::completion(
            &v,
            &Lines::new(&text),
            req.at,
            resolve,
            ext.has(Feature::Snippets),
        )
    }

    fn complete_resolve(&mut self, _ext: &Ext, req: &ResolveRequest) -> Resolution {
        let mut out = Resolution::default();
        let Some((server, _, text)) = self.query(req.doc) else {
            return out;
        };
        let Ok(item) = serde_json::from_slice::<Value>(&req.data) else {
            return out;
        };
        match server.request("completionItem/resolve", item.clone(), QUICK) {
            Ok(v) => {
                out.doc = convert::markup(&v["documentation"]);
                out.detail = v["detail"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .map(str::to_string);
                if !convert::has_edits(&item) {
                    out.edits = convert::text_edits(&v["additionalTextEdits"], &Lines::new(&text));
                }
            }
            Err(e) => eprintln!("php-lsp: completionItem/resolve: {e}"),
        }
        out
    }

    fn signature(&mut self, _ext: &Ext, req: &SignatureRequest) -> Option<SignatureHelp> {
        let (v, _) = self.ask_at(
            req.doc,
            req.at,
            "textDocument/signatureHelp",
            json!({}),
            TYPING,
        )?;
        convert::signature(&v)
    }

    fn hover(&mut self, _ext: &Ext, req: &HoverRequest) -> Option<Hover> {
        let (v, text) = self.ask_at(req.doc, req.at, "textDocument/hover", json!({}), HOVER)?;
        let body = convert::markup(&v["contents"]);
        if body.trim().is_empty() {
            return None;
        }
        let range = match v.get("range") {
            Some(r) => Lines::new(&text).range(r),
            None => Range::new(Pos::new(0, 0), Pos::new(0, 0)), // the position only
        };
        Some(Hover::new(range, &body))
    }

    fn definition(&mut self, _ext: &Ext, req: &PosRequest) -> Vec<Location> {
        self.locations(req, "textDocument/definition", json!({}), NAVIGATE)
    }

    fn references(&mut self, _ext: &Ext, req: &PosRequest) -> Vec<Location> {
        let context = json!({ "context": { "includeDeclaration": true } });
        self.locations(req, "textDocument/references", context, SLOW)
    }

    fn symbols(&mut self, _ext: &Ext, req: &PosRequest) -> Vec<Symbol> {
        let Some((server, td, text)) = self.query(req.doc) else {
            return vec![];
        };
        match server.request(
            "textDocument/documentSymbol",
            json!({ "textDocument": td }),
            NAVIGATE,
        ) {
            Ok(v) => convert::symbols(&v, &Lines::new(&text)),
            Err(e) => {
                eprintln!("php-lsp: documentSymbol: {e}");
                vec![]
            }
        }
    }

    fn rename(&mut self, _ext: &Ext, req: &RenameRequest) -> Result<WorkspaceEdit, String> {
        let Some((server, td, text)) = self.query(req.doc) else {
            return Err("PHPantom is not running".into());
        };
        let lines = Lines::new(&text);
        let params =
            json!({ "textDocument": td, "position": lines.to_lsp(req.at), "newName": req.name });
        match server.request("textDocument/rename", params, RENAME) {
            Ok(v) if v.is_null() => Err("Nothing to rename here".into()),
            Ok(v) => convert::workspace_edit(&v, &mut self.source()),
            Err(e) => Err(e),
        }
    }

    fn format(&mut self, _ext: &Ext, req: &FormatRequest) -> WorkspaceEdit {
        let Some((server, td, text)) = self.query(req.doc) else {
            return WorkspaceEdit::new();
        };
        let options = json!({ "tabSize": req.tab_width, "insertSpaces": req.spaces });
        match server.request(
            "textDocument/formatting",
            json!({ "textDocument": td, "options": options }),
            SLOW,
        ) {
            Ok(v) => {
                let edits = convert::text_edits(&v, &Lines::new(&text));
                if edits.is_empty() {
                    WorkspaceEdit::new()
                } else {
                    WorkspaceEdit::new().doc(req.doc, req.version, edits)
                }
            }
            Err(e) => {
                eprintln!("php-lsp: formatting: {e}");
                WorkspaceEdit::new()
            }
        }
    }

    fn bye(&mut self, _ext: &Ext) {
        // rhun waits a second
        self.stop(Duration::from_millis(300));
    }
}

/// Gets the program ready, starts it, says `initialize`, then tells it about the open documents.
fn start_server(
    ext: &Ext,
    state: &Shared,
    project: Option<String>,
    generation: u64,
) -> Result<(), String> {
    let _ = ext.status("PHPantom: starting…");
    let dir = std::env::var_os("RHUN_STATE").ok_or("RHUN_STATE is not set")?;
    let exe = std::env::current_exe().map_err(|e| format!("this program's path: {e}"))?;
    let bundled = exe.with_file_name(install::bundled_name());
    let program = install::ensure(&bundled, &PathBuf::from(dir))?;

    let on_message = {
        let (ext, state, project) = (ext.clone(), state.clone(), project.clone());
        let mut progress = Progress::default();
        move |msg: Incoming, w: &Writer| match msg {
            Incoming::Notification { method, params } => {
                notification(&ext, &state, &mut progress, &method, &params)
            }
            Incoming::Request { id, method, params } => {
                request(&ext, project.as_deref(), w, id, &method, &params)
            }
        }
    };
    let on_exit = {
        let (ext, state) = (ext.clone(), state.clone());
        move || {
            let mut st = state.lock().unwrap();
            if st.generation == generation {
                st.server = None;
                st.starting = false;
                drop(st);
                eprintln!("php-lsp: phpantom_lsp stopped");
                let _ = ext.status("PHPantom stopped: Restart PHP Language Server starts it again");
            }
        }
    };
    let server = Server::start(&program, project.as_deref(), on_message, on_exit)
        .map_err(|e| format!("starting {}: {e}", program.display()))?;

    let root = project.as_deref().map(uri::from_path);
    let folders = root
        .as_ref()
        .map(|u| json!([{ "uri": u, "name": folder_name(project.as_deref()) }]));
    let params = json!({
        "processId": std::process::id(),
        "clientInfo": { "name": "rhun-php-lsp", "version": env!("CARGO_PKG_VERSION") },
        "rootUri": root,
        "workspaceFolders": folders,
        "capabilities": client_capabilities(),
    });
    let result = server
        .request("initialize", params, INITIALIZE)
        .map_err(|e| {
            server.stop(Duration::from_millis(300));
            format!("initialize: {e}")
        })?;
    let caps = result["capabilities"].clone();
    if let Some(enc) = caps["positionEncoding"].as_str().filter(|&e| e != "utf-16") {
        server.stop(Duration::from_millis(300));
        return Err(format!("the server chose the position encoding {enc}"));
    }
    server.notify("initialized", json!({}));

    let server = Arc::new(server);
    let mut st = state.lock().unwrap();
    if st.generation != generation {
        // restarted or stopped meanwhile
        drop(st);
        server.stop(Duration::from_millis(300));
        return Ok(());
    }
    for d in st.docs.all() {
        server.notify("textDocument/didOpen", docs::did_open(d));
    }
    st.server = Some(server);
    st.caps = caps;
    st.starting = false;
    drop(st);
    let _ = ext.status("PHPantom");
    Ok(())
}

fn folder_name(project: Option<&str>) -> String {
    let p = project.unwrap_or("").trim_end_matches(['/', '\\']);
    p.rsplit(['/', '\\']).next().unwrap_or(p).to_string()
}

/// What this client handles: plain text insertions (no snippets), Markdown, push diagnostics
/// with tags, hierarchical symbols, and work done progress in the status bar.
fn client_capabilities() -> Value {
    json!({
        "general": { "positionEncodings": ["utf-16"] },
        "window": { "workDoneProgress": true, "showMessage": { "messageActionItem": {} } },
        "workspace": { "workspaceFolders": true, "configuration": true },
        "textDocument": {
            "synchronization": { "didSave": true, "dynamicRegistration": false },
            "publishDiagnostics": { "versionSupport": true, "tagSupport": { "valueSet": [1, 2] }, "codeDescriptionSupport": true },
            "completion": {
                "contextSupport": true,
                "completionItem": {
                    "snippetSupport": false,
                    "documentationFormat": ["markdown", "plaintext"],
                    "labelDetailsSupport": true,
                    "resolveSupport": { "properties": ["documentation", "detail", "additionalTextEdits"] },
                },
            },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "signatureHelp": { "signatureInformation": {
                "documentationFormat": ["markdown", "plaintext"],
                "parameterInformation": { "labelOffsetSupport": true },
                "activeParameterSupport": true,
            }},
            "definition": { "linkSupport": true },
            "references": {},
            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
            "formatting": {},
            "rename": { "prepareSupport": false },
        },
    })
}

/// The server's work in the status bar: its title, message and percentage while it works.
#[derive(Default)]
struct Progress {
    title: String,
    last: Option<Instant>,
}

fn notification(ext: &Ext, state: &Shared, progress: &mut Progress, method: &str, params: &Value) {
    match method {
        "textDocument/publishDiagnostics" => {
            let Some(u) = params["uri"].as_str() else {
                return;
            };
            let marks = {
                let st = state.lock().unwrap();
                let Some((doc, d)) = st.docs.by_uri(u) else {
                    return;
                };
                // diagnostics for an older text than the one rhun has would land on wrong places;
                // the server sends them again for the newer one
                if params["version"].as_i64().is_some_and(|v| v != d.version) {
                    return;
                }
                (
                    doc,
                    d.version,
                    convert::diagnostics(&params["diagnostics"], &Lines::new(&d.text)),
                )
            };
            if let Err(e) = ext.diagnostics(marks.0, marks.1, &marks.2) {
                eprintln!("php-lsp: diagnostics: {e}");
            }
        }
        "$/progress" => {
            let v = &params["value"];
            let kind = v["kind"].as_str().unwrap_or("");
            if kind == "begin" {
                progress.title = v["title"].as_str().unwrap_or("PHPantom").to_string();
            }
            let text = match kind {
                "end" => "PHPantom".to_string(),
                _ => {
                    // reports come often: at most four a second reach the status bar
                    let now = Instant::now();
                    if kind == "report"
                        && progress
                            .last
                            .is_some_and(|t| now - t < Duration::from_millis(250))
                    {
                        return;
                    }
                    progress.last = Some(now);
                    let mut t = progress.title.clone();
                    if let Some(m) = v["message"].as_str() {
                        t += &format!(": {m}");
                    }
                    if let Some(p) = v["percentage"].as_u64() {
                        t += &format!(" ({p}%)");
                    }
                    t
                }
            };
            let _ = ext.status(&text);
        }
        "window/showMessage" => {
            let msg = params["message"].as_str().unwrap_or("");
            match params["type"].as_u64() {
                Some(1) | Some(2) => {
                    let _ = ext.toast(&format!("PHPantom: {msg}"));
                }
                _ => eprintln!("phpantom: {msg}"),
            }
        }
        "window/logMessage" => eprintln!("phpantom: {}", params["message"].as_str().unwrap_or("")),
        _ => {}
    }
}

fn request(ext: &Ext, project: Option<&str>, w: &Writer, id: Value, method: &str, params: &Value) {
    match method {
        "window/workDoneProgress/create" | "client/registerCapability" | "client/unregisterCapability" => {
            w.respond(id, Value::Null)
        }
        // no settings of its own: the server's defaults and the project's .phpantom.toml
        "workspace/configuration" => {
            let n = params["items"].as_array().map_or(0, Vec::len);
            w.respond(id, Value::Array(vec![Value::Null; n]))
        }
        "workspace/workspaceFolders" => {
            let folders = project.map(|p| json!([{ "uri": uri::from_path(p), "name": folder_name(Some(p)) }]));
            w.respond(id, folders.unwrap_or(Value::Null))
        }
        // a question (PHPantom asks before it runs a project's tools): a picker, on a thread of
        // its own so the server's other messages keep flowing
        "window/showMessageRequest" => {
            let (ext, w, params) = (ext.clone(), w.clone(), params.clone());
            thread::spawn(move || {
                let actions: Vec<String> = params["actions"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x["title"].as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let prompt = format!("PHPantom: {}", params["message"].as_str().unwrap_or(""));
                let items: Vec<&str> = actions.iter().map(String::as_str).collect();
                let answer = if items.is_empty() {
                    let _ = ext.toast(&prompt);
                    Value::Null
                } else {
                    match ext.choose(&prompt, &items) {
                        Ok(Some(i)) => json!({ "title": actions[i] }),
                        _ => Value::Null,
                    }
                };
                w.respond(id, answer);
            });
        }
        "workspace/applyEdit" => w.respond(
            id,
            json!({ "applied": false, "failureReason": "rhun-php-lsp does not apply server edits yet" }),
        ),
        "window/showDocument" => w.respond(id, json!({ "success": false })),
        _ => w.respond_error(id, -32601, &format!("{method} is not supported")),
    }
}

fn main() {
    let features = [
        Feature::Complete,
        Feature::CompleteItems,
        Feature::Snippets,
        Feature::Signature,
        Feature::HoverQuery,
        Feature::Markdown,
        Feature::Definition,
        Feature::References,
        Feature::Symbols,
        Feature::Rename,
        Feature::Format,
        Feature::DiagnosticTags,
    ];
    if let Err(e) = run(&features, Php::default()) {
        eprintln!("php-lsp: {e}");
    }
}
