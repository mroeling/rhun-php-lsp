//! The phpantom_lsp the release ships beside this program (`bin/`, gzip-compressed by
//! tools/fetch-phpantom.sh), decompressed into the extension's state folder before it runs:
//! rhun's sandbox runs programs from the state folder (`[needs] run = @build`), not from the
//! extension's own folder, and refuses archives that unpack to more than 64 MB.

use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One decompression at a time: a restart while the first start decompresses starts another.
static DECOMPRESSING: Mutex<()> = Mutex::new(());

#[cfg(windows)]
pub const PROGRAM: &str = "phpantom_lsp.exe";
#[cfg(not(windows))]
pub const PROGRAM: &str = "phpantom_lsp";

/// The bundled, compressed program's name in `bin/`.
pub fn bundled_name() -> String {
    format!("{PROGRAM}.gz")
}

/// The runnable copy of `bundled` (a gzip file) under `state`: `state/phpantom/VERSION/` for this
/// extension's version, decompressed again when its size differs from the one the gzip file
/// records (another build), copies of other versions removed.
pub fn ensure(bundled: &Path, state: &Path) -> Result<PathBuf, String> {
    let what = |e: io::Error| format!("the bundled phpantom_lsp ({}): {e}", bundled.display());
    let size = gzip_size(bundled).map_err(what)?;
    let _one = DECOMPRESSING.lock().unwrap_or_else(|e| e.into_inner());
    let root = state.join("phpantom");
    let dir = root.join(env!("CARGO_PKG_VERSION"));
    let program = dir.join(PROGRAM);
    if fs::metadata(&program).is_ok_and(|m| m.len() == size) {
        return Ok(program);
    }
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // write beside it and rename, so a half-written program is never taken for the real one
    let part = dir.join(format!("{PROGRAM}.part"));
    let mut out = File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let mut gz = GzDecoder::new(File::open(bundled).map_err(what)?);
    io::copy(&mut gz, &mut out).map_err(what)?; // a damaged file fails its CRC here
    drop(out);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&part, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", part.display()))?;
    }
    fs::rename(&part, &program).map_err(|e| format!("{}: {e}", program.display()))?;
    if let Ok(entries) = fs::read_dir(&root) {
        for e in entries.flatten() {
            if e.file_name() != env!("CARGO_PKG_VERSION") {
                let _ = fs::remove_dir_all(e.path()); // only costs disk space when it fails
            }
        }
    }
    Ok(program)
}

/// The uncompressed size a gzip file records in its last four bytes (modulo 4 GiB).
fn gzip_size(path: &Path) -> io::Result<u64> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::End(-4))?;
    let mut b = [0; 4];
    f.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gzip(path: &Path, data: &[u8]) {
        let mut gz =
            flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::fast());
        gz.write_all(data).unwrap();
        gz.finish().unwrap();
    }

    #[test]
    fn decompresses_once_then_again_when_the_bundle_changes() {
        let tmp = std::env::temp_dir().join(format!("php-lsp-install-{}", std::process::id()));
        let (bin, state) = (tmp.join("bin"), tmp.join("state"));
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(state.join("phpantom/0.0.1")).unwrap(); // an older version's copy
        let bundled = bin.join(bundled_name());
        gzip(&bundled, b"v1");

        let got = ensure(&bundled, &state).unwrap();
        assert_eq!(
            got,
            state
                .join("phpantom")
                .join(env!("CARGO_PKG_VERSION"))
                .join(PROGRAM)
        );
        assert_eq!(fs::read(&got).unwrap(), b"v1");
        assert!(!state.join("phpantom/0.0.1").exists());

        // the size the bundle records: taken as it is
        fs::write(&got, b"xx").unwrap();
        assert_eq!(fs::read(ensure(&bundled, &state).unwrap()).unwrap(), b"xx");
        // another size: decompressed again
        gzip(&bundled, b"v2 longer");
        assert_eq!(
            fs::read(ensure(&bundled, &state).unwrap()).unwrap(),
            b"v2 longer"
        );

        // a damaged bundle fails and leaves the copy as it was
        let mut damaged = fs::read(&bundled).unwrap();
        let mid = damaged.len() / 2;
        damaged[mid] ^= 0xff;
        damaged.truncate(damaged.len() - 4);
        damaged.extend_from_slice(&3u32.to_le_bytes()); // a size that differs, so it decompresses
        fs::write(&bundled, &damaged).unwrap();
        assert!(ensure(&bundled, &state).is_err());
        assert_eq!(fs::read(&got).unwrap(), b"v2 longer");

        let missing = ensure(&bin.join("nothing.gz"), &state).unwrap_err();
        assert!(missing.contains("the bundled phpantom_lsp"), "{missing}");
        fs::remove_dir_all(&tmp).unwrap();
    }
}
