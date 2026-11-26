#!/bin/sh
# Puts the pinned phpantom_lsp release for a rhun target into DIR, gzip-compressed (as
# DIR/phpantom_lsp.gz, or DIR/phpantom_lsp.exe.gz for windows-x64), after checking the archive
# against the digest pinned here. Compressed, because rhun refuses an extension archive that
# unpacks to more than 64 MB and the Linux server alone is 69 MB; the extension decompresses it
# on its first start. The release workflow packs it beside the extension's program;
# tests/run.sh and tests/check.sh lay it out the same way. A new release: its version and the
# assets' digests (gh release view VERSION -R PHPantom-dev/phpantom_lsp --json assets
# --jq '.assets[] | .name, .digest').
# usage: tools/fetch-phpantom.sh TARGET DIR; PHPANTOM_CACHE=DIR keeps the archives between runs.
set -e
target=$1
dest=$2
[ -n "$target" ] && [ -n "$dest" ] || { echo "usage: tools/fetch-phpantom.sh TARGET DIR" >&2; exit 2; }

version=1.1.0
case $target in
    linux-x86_64)
        asset=phpantom_lsp-x86_64-unknown-linux-gnu.tar.gz
        sum=f374e72ebd51d5e991bb0e7e395ec3a49b3dc75f101e69e4743f908515e9d7e7 ;;
    macos-arm64)
        asset=phpantom_lsp-aarch64-apple-darwin.tar.gz
        sum=7ce64bbb0aea4e421cbc055f1b5b0cde36eaeb0ccb14da235f136447d29c6b70 ;;
    windows-x64)
        asset=phpantom_lsp-x86_64-pc-windows-msvc.zip
        sum=9b5b93400171881517a36dc34ac330db733399a6faaec7e88eec18d3189d11bd ;;
    *) echo "phpantom_lsp has no release for $target" >&2; exit 2 ;;
esac

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
    else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
archive=$work/$asset
if [ -n "$PHPANTOM_CACHE" ] && [ -f "$PHPANTOM_CACHE/$version/$asset" ]; then
    cp "$PHPANTOM_CACHE/$version/$asset" "$archive"
else
    curl -fsSL --retry 3 -o "$archive" \
        "https://github.com/PHPantom-dev/phpantom_lsp/releases/download/$version/$asset"
fi
got=$(sha256 "$archive")
if [ "$got" != "$sum" ]; then
    echo "$asset: digest $got, not the pinned $sum" >&2
    exit 1
fi
if [ -n "$PHPANTOM_CACHE" ]; then
    mkdir -p "$PHPANTOM_CACHE/$version"
    cp "$archive" "$PHPANTOM_CACHE/$version/$asset"
fi

mkdir -p "$work/x" "$dest"
case $asset in
    *.tar.gz) tar -xzf "$archive" -C "$work/x" phpantom_lsp; program=phpantom_lsp ;;
    *.zip)
        if command -v unzip >/dev/null 2>&1; then unzip -q -o "$archive" phpantom_lsp.exe -d "$work/x"
        else 7z e -y -o"$work/x" "$archive" phpantom_lsp.exe >/dev/null; fi
        program=phpantom_lsp.exe ;;
esac
# -n: no name or time stamp in the header, so the same release always packs the same bytes
gzip -9 -n -c "$work/x/$program" > "$dest/$program.gz"
