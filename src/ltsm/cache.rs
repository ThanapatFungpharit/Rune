//! The compiled form of `ltsm.wasm`, kept between runs.
//!
//! Compiling the module takes most of start-up and tens of megabytes, so the
//! machine code wasmtime made is saved as `ltsm.compiled` in rune's cache
//! directory. wasmtime runs such code unchecked, so a file is used only when
//! it is a regular file of this user that nobody else can read or write (Unix;
//! Windows relies on the profile folder's ACLs), was made from exactly this
//! wasm, and is undamaged. It is read into memory first, so later changes to
//! the file do not reach the running module. wasmtime itself refuses code from
//! another version of it, other settings or CPU features this machine lacks.
//! In every other case the module is compiled again and the file replaced.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use wasmtime::{Engine, Module};

/// First bytes of the file; then SHA-256 of the wasm, SHA-256 of the code, the code.
const MAGIC: &[u8; 16] = b"rune-ltsm-code1\n";
const HASH: usize = 32;
const HEADER: usize = MAGIC.len() + 2 * HASH;

/// Where the compiled module is kept.
pub(super) fn default_path() -> Option<PathBuf> {
    crate::dirs::cache().map(|d| d.join("ltsm.compiled"))
}

/// The module `wasm`, from the file at `path` if that is usable, else compiled (and
/// saved there; failing to save only costs the next start its head start).
pub(super) fn module(engine: &Engine, wasm: &[u8], path: &Path) -> wasmtime::Result<Module> {
    match load(engine, wasm, path) {
        Ok(module) => return Ok(module),
        Err(why) => tracing::debug!("compiling ltsm.wasm: {}: {why}", path.display()),
    }
    let module = Module::new(engine, wasm)?;
    if let Err(e) = save(&module, wasm, path) {
        tracing::warn!("cannot keep the compiled ltsm.wasm in {}: {e}", path.display());
    }
    Ok(module)
}

fn load(engine: &Engine, wasm: &[u8], path: &Path) -> Result<Module, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    // Checked on the open file, so it cannot be swapped in between.
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err("belongs to another user".into());
        }
        if meta.mode() & 0o077 != 0 {
            return Err("open to other users".into());
        }
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.read_to_end(&mut data).map_err(|e| e.to_string())?;
    let code = data.get(HEADER..).ok_or("cut short")?;
    if data[..HEADER] != header(wasm, code) {
        return Err("damaged, or made from another wasm".into());
    }
    // SAFETY: the code is what `save` wrote (checksum), in a file only this user can
    // write; `deserialize` copies it and checks wasmtime's version and settings.
    unsafe { Module::deserialize(engine, code) }.map_err(|e| format!("{e:#}"))
}

fn save(module: &Module, wasm: &[u8], path: &Path) -> Result<(), String> {
    let code = module.serialize().map_err(|e| format!("{e:#}"))?;
    if let Some(dir) = path.parent() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir).map_err(|e| e.to_string())?;
    }
    let mut data = header(wasm, &code);
    data.extend_from_slice(&code);
    crate::private_files::write_atomically(path, &data).map_err(|e| e.to_string())
}

fn header(wasm: &[u8], code: &[u8]) -> Vec<u8> {
    let mut header = MAGIC.to_vec();
    header.extend_from_slice(&Sha256::digest(wasm));
    header.extend_from_slice(&Sha256::digest(code));
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(module (func (export "f") (result i32) i32.const N))`.
    fn wasm(n: u8) -> Vec<u8> {
        let mut bytes =
            b"\0asm\x01\0\0\0\x01\x05\x01\x60\0\x01\x7f\x03\x02\x01\0\x07\x05\x01\x01f\0\0".to_vec();
        bytes.extend_from_slice(&[0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, n, 0x0b]);
        bytes
    }

    fn run(engine: &Engine, module: &Module) -> i32 {
        let mut store = wasmtime::Store::new(engine, ());
        let instance = wasmtime::Instance::new(&mut store, module, &[]).unwrap();
        let f = instance.get_typed_func::<(), i32>(&mut store, "f").unwrap();
        f.call(&mut store, ()).unwrap()
    }

    #[test]
    fn compiled_code_is_reused_only_when_it_is_ours_and_intact() {
        let dir = std::env::temp_dir().join(format!("rune-ltsm-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("made").join("ltsm.compiled");
        let engine = Engine::default();
        assert!(load(&engine, &wasm(7), &path).is_err());
        assert_eq!(run(&engine, &module(&engine, &wasm(7), &path).unwrap()), 7);
        assert_eq!(run(&engine, &load(&engine, &wasm(7), &path).unwrap()), 7);

        // Another wasm is compiled, and takes the file over.
        assert!(load(&engine, &wasm(8), &path).is_err());
        assert_eq!(run(&engine, &module(&engine, &wasm(8), &path).unwrap()), 8);
        assert!(load(&engine, &wasm(7), &path).is_err());

        // Damaged or cut short: refused, then replaced.
        let good = std::fs::read(&path).unwrap();
        let mut bad = good.clone();
        *bad.last_mut().unwrap() ^= 1;
        for data in [&bad[..], &good[..good.len() / 2], &good[..10], b""] {
            std::fs::write(&path, data).unwrap();
            assert!(load(&engine, &wasm(8), &path).is_err());
        }
        assert_eq!(run(&engine, &module(&engine, &wasm(8), &path).unwrap()), 8);
        assert!(load(&engine, &wasm(8), &path).is_ok());

        // Code made with other settings is wasmtime's to refuse.
        let mut config = wasmtime::Config::new();
        config.consume_fuel(true);
        assert!(load(&Engine::new(&config).unwrap(), &wasm(8), &path).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o620)).unwrap();
            assert!(load(&engine, &wasm(8), &path).is_err());
            module(&engine, &wasm(8), &path).unwrap();
            assert!(load(&engine, &wasm(8), &path).is_ok());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_place_that_cannot_be_written_only_costs_the_compile() {
        let engine = Engine::default();
        let file = std::env::temp_dir().join(format!("rune-ltsm-cache-file-{}", std::process::id()));
        std::fs::write(&file, b"").unwrap();
        let module = module(&engine, &wasm(3), &file.join("ltsm.compiled")).unwrap();
        assert_eq!(run(&engine, &module), 3);
        std::fs::remove_file(&file).unwrap();
    }
}
