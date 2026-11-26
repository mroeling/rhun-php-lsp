# Working on this rhun extension

This repository is an extension for the rhun editor, written in Rust on the `rhun-ext` crate.
rhun starts the program and talks to it over standard input and output with a line protocol;
there is no in-process API. The extension is an LSP client: it runs the PHPantom language server
(phpantom_lsp, bundled) and translates between rhun's protocol and LSP. These are the
instructions for a coding agent working here; README.md is for users.

## Read first
- The protocol, written for agents:
  https://raw.githubusercontent.com/rhun-editor/extension-protocol/main/v1/v1.md: sections 1-3
  always, then the section of each thing you touch (2 manifest, 5 permissions, 6 documents and
  edits, 7 limits, 8 messages, 10 testing, 11 releases, 12 views, completion, signature help, definition, references, symbols, code
  actions, rename, format).
- The SDK reference and recipes: `.claude/skills/rhun-extension/reference/rust.md` (the same
  skill is in `.agents/skills/rhun-extension` for Codex, and in the `rhun` plugin of
  rhun-editor/skills).

## Layout
| Path | What |
| --- | --- |
| `extension.ini` | the manifest: `name` and `owner` equal this repository's; commands, `[keys]`, `[menu.LOCATION]`, `[status]`, `[language.NAME]`, `[subscribe]`, `[provides]`, `[needs]`, `[settings]` |
| `src/main.rs` | the `Handler` (document events, `command` restart, `complete`, `complete_resolve`, `signature`, `hover`, `definition`, `references`, `symbols`, `rename`, `format`, `bye`), the server's start and what it sends (diagnostics, progress, its requests) |
| `src/server.rs` | the server process and JSON-RPC (`Content-Length` framing, requests with deadlines) |
| `src/docs.rs` | the open PHP documents, kept in step with rhun's `edits`, and the LSP sync messages |
| `src/convert.rs` | LSP answers as rhun types (locations, symbols, completion and snippets, edits, diagnostics, signature help) |
| `src/text.rs`, `src/uri.rs` | positions (rhun's byte columns, LSP's UTF-16) and `file://` URIs |
| `src/install.rs` | the bundled `bin/phpantom_lsp.gz` decompressed into `$RHUN_STATE/phpantom/VERSION/` |
| `tools/fetch-phpantom.sh` | the pinned phpantom_lsp release (version and per-target SHA-256) gzipped into a `bin/`; the release workflow and the tests use it |
| `tests/proj/` | the PHP project the headless test opens |
| `licenses/` | the licenses of what ships besides our own code (phpantom_lsp's) |
| `tests/run.sh`, `tests/basic.txt`, `tests/basic.expected` | the headless test: rhun runs `basic.txt`, its output must equal `basic.expected` |
| `tests/check.sh` | the conformance checker against the built extension |
| `tests/layout.sh` | what ships: copies everything but the source, tests and build files into the extension folder (the tests and the release use it); a new source folder goes on its list |
| `.github/workflows/ci.yml`, `release.yml` | tests on push; a `vX.Y.Z` tag publishes the release |

## Loop
1. `cargo clippy --all-targets -- -D warnings && cargo test`
2. `sh tests/run.sh [RHUN]` (rhun on `PATH` or `~/.local/bin/rhun`; install it from
   https://rhun.app). Update `tests/basic.txt` and `tests/basic.expected` with every behavior
   you add: a command's effect shows in `print-doc`, `print-toast`, `print-marks`,
   `print-views`, `print-complete`, `print-palette` (section 10 lists them).
3. `sh tests/check.sh`: every line must be `ok`.
4. For anything drawn (a view, a chart): add `shot PATH` to a script and look at the picture.

## The bundled server
- Why bundled and compressed: rhun runs an extension's own programs only from its state folder
  (`run = @build`), refuses archives that unpack to more than 64 MB (the Linux server is 69 MB),
  and its Linux sandbox cannot resolve DNS on systemd-resolved systems, so downloading at runtime
  fails there.
- A new phpantom_lsp: change `version` and the three digests in `tools/fetch-phpantom.sh`
  (`gh release view VERSION -R PHPantom-dev/phpantom_lsp --json assets`), refresh
  `licenses/phpantom_lsp.txt`, run all tests, and release a new extension version (the state
  folder copy is keyed by the extension's version).
- Probe the server's real answers before mapping a new LSP feature: PHPantom sends snippets even
  to a client without snippet support, and answers differ by context (a call's parentheses
  already there or not).
- Never commit `bin/` (gitignored): it holds builds and the 22 MB server.

## Rules
- Never write to standard output (`println!`): it is the protocol's pipe. Use `eprintln!` for
  logs; rhun keeps them in the extension's state folder.
- Positions are 1-based lines and 1-based **byte** columns. Ranges are half-open.
- An edit names the version it was made for; `stale` means the user typed meanwhile: fetch the
  text again and retry once, never loop.
- Commands in `extension.ini` and in `invoke` must match (the palette shows the manifest's); a
  `[keys]`, `[menu.*]` or `[status]` entry names a command by its local name.
- Ask only for the permissions you use (`[needs]`): the install dialog lists them in plain words.
- Keep messages few: do not answer every keystroke with a request; redraw a view only when what
  it shows changed.
- Tests never touch the user's rhun: every run gets its own `HOME`, `XDG_CONFIG_HOME` and
  `XDG_STATE_HOME` (tests/run.sh does this). Never kill processes by name.
- Releasing: the same version in `extension.ini` and `Cargo.toml`, commit, tag `vVERSION`.
