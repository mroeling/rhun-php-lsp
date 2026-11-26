# PHP (PHPantom) for rhun

PHP language features in [rhun](https://rhun.app) from
[PHPantom](https://github.com/PHPantom-dev/phpantom_lsp), a fast PHP language server with deep
type intelligence (generics, PHPStan annotations, Laravel, Symfony, WordPress and more). The
extension brings phpantom_lsp 1.1.0 along: there is nothing else to install.

| Feature | Where |
| --- | --- |
| Problems | marks in the editor and the Problems panel (`ctrl+shift+m`), for open PHP files |
| Completion | as you type and `ctrl+space`; documentation and `use` imports come with the selected item; a call's arguments are fields you fill in and leave with Tab |
| Signature help | inside a call's parentheses, `ctrl+shift+space` |
| Hover | the pointer resting on a symbol: its documentation and signature |
| Go to Definition | F12 (also into files that are not open) |
| Find All References | shift+F12, in the Results panel |
| Go to Symbol in File | ctrl+r |
| Rename Symbol | F2 (a variable's new name may leave out the `$`) |
| Format Document | shift+alt+f |

It serves `*.php` and `*.phtml` files, Blade templates (`*.blade.php`) included, and starts when
the first of them opens. Indexing progress shows in the status bar. **Restart PHP Language
Server** in the command palette starts a fresh server.

## Install

The extensions button in rhun's title bar, then **Install from GitHub**, then
`mroeling/rhun-php-lsp`. Releases are built for Linux x86-64, macOS (Apple silicon) and Windows
x64, and need rhun 0.18 or later (protocol 1.1); they are tested with rhun 0.20.

## What it may do

The install dialog lists the extension's permissions, which are:

- **Read and change the files you have open**: formatting and rename change documents.
- **Read the files in your project**: the server indexes it (`composer.json`, `vendor/`, the PHP
  files).
- **Run programs it brings** (`@build`): rhun runs an extension's own programs only from its
  state folder. The release ships phpantom_lsp compressed in `bin/phpantom_lsp.gz`, and the
  first start decompresses it into the state folder (about 65 MB) and runs it from there.

It does not use the network and cannot read the rest of your home folder.

## Configuration

PHPantom reads `.phpantom.toml` from the project's root (`phpantom_lsp init` writes a starter;
see [PHPantom's configuration reference](https://phpantom-dev.github.io/phpantom_lsp/)). The
server runs with the extension's state folder as its home, so a global configuration goes in
`STATE/.config/phpantom_lsp/.phpantom.toml` (rhun's Settings > Extensions shows the state folder),
not in your own `~/.config`.

## Not yet supported

Code actions and quick fixes, diagnostics of files that are not open (PHPantom's workspace-wide
pass), semantic colors, inlay hints, code lens, folding, call and type hierarchies, Go to
Implementation / Type Definition / Declaration, Go to Symbol in Project, document highlights,
formatting as you type, and PHPantom's external tools (PHPStan, PHP_CodeSniffer, PHPMD, Mago),
which would need permission to run them. A rename that would also rename or move a file is
refused.

## Development

```sh
cargo clippy --all-targets -- -D warnings && cargo test
sh tests/run.sh      # the headless test: rhun on PATH, tests/proj as the project
sh tests/check.sh    # the conformance checker
```

To try a build in your own rhun, put the program and the server in `bin/` and use **Install >
Link a Folder (development)** on the Extensions page, then **Restart** after each build:

```sh
cargo build --release && mkdir -p bin
cp target/release/rhun-php-lsp bin/rhun-php-lsp-linux-x86_64   # or -macos-arm64
sh tools/fetch-phpantom.sh linux-x86_64 bin                    # or macos-arm64
```

A release: the same version in `extension.ini` and `Cargo.toml`, commit, tag `vVERSION`; the
release workflow builds the three targets and packs the pinned phpantom_lsp into each archive.

## License

MIT (`LICENSE`, as it came with rhun's extension template). The bundled phpantom_lsp is MIT
licensed too, by the PHPantom contributors: its license ships in `licenses/phpantom_lsp.txt`.
