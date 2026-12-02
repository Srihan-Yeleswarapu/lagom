// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The local package registry (20.1, 28.4): content-addressed packs, a JSON
//! index, and `lagom publish`.
//!
//! Layout of a registry root:
//!
//! ```text
//! <root>/
//!   index/
//!     cards.json          # name, versions, each version's pack hash
//!   packs/
//!     cards-0.1.0/        # Lagom.toml + the package's .lagom sources
//! ```
//!
//! A pack's hash covers its manifest and sources in sorted name order, with
//! each file's name and byte length included, so renaming, reordering, or
//! editing any byte changes it. `lagom add`/`lagom build` verify the hash
//! after copying; a mismatch leaves nothing behind and records nothing.
//!
//! Honest boundary: this is the *local transport* of the registry design —
//! a directory a team can share (a git repository of packs works as one).
//! There is no hosted index, no authentication, and no signature: `LAGOM_
//! REGISTRY` names the directory. The hosted `lagom.land` service, 2FA, and
//! signed publishes remain operational work, not something this tool
//! pretends to provide (00 §20.3, §28.4).

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::args::{CliError, CliResult};
use super::packages::{self, context, Context, MANIFEST};

/// The registry a command should use, if one is configured: an explicit
/// `--registry` path (publish), `LAGOM_REGISTRY`, or a user-level
/// `~/.lagom/registry` that already has an `index/` directory.
pub fn configured(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return Some(dir.to_path_buf());
    }
    if let Some(dir) = std::env::var_os("LAGOM_REGISTRY") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let dir = PathBuf::from(home).join(".lagom").join("registry");
    dir.join("index").is_dir().then_some(dir)
}

/// The pack directory name inside `packs/`.
fn pack_name(name: &str, version: &str) -> String {
    format!("{name}-{version}")
}

/// The index file for one package.
fn index_path(root: &Path, name: &str) -> PathBuf {
    root.join("index").join(format!("{name}.json"))
}

/// The result of resolving a registry pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// The verified content address (`sha256:…`).
    pub hash: String,
    /// Whether this call copied the pack (false: it was already present
    /// and verified).
    pub copied: bool,
}

/// The files a pack carries: the manifest and the top-level `.lagom`
/// sources, exactly the set a build merges. Symlinks and nested
/// directories are refused: a pack is plain text, never a way to smuggle
/// files outside the package.
fn pack_files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let entries = std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let is_manifest = name == MANIFEST;
        let is_source = path.extension().and_then(|s| s.to_str()) == Some("lagom");
        if !is_manifest && !is_source {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("inspecting {}: {e}", path.display()))?;
        if !meta.file_type().is_file() {
            return Err(format!(
                "`{name}` is not a regular file — a registry pack is plain files only (no symlinks or directories)"
            ));
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        files.push((name, bytes));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

/// The content address of a pack: `sha256:` over its sorted files, each
/// contributing its name, byte length, and bytes.
pub fn pack_hash(dir: &Path) -> Result<String, String> {
    let files = pack_files(dir)?;
    let mut canonical: Vec<u8> = Vec::new();
    for (name, bytes) in &files {
        canonical.extend_from_slice(name.as_bytes());
        canonical.push(0);
        canonical.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        canonical.extend_from_slice(bytes);
    }
    Ok(format!("sha256:{}", sha256_hex(&canonical)))
}

/// Copy the pack's files into `dest` (created), leaving any other file
/// alone. The caller verifies the hash afterwards.
fn copy_pack_files(files: &[(String, Vec<u8>)], dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("creating {}: {e}", dest.display()))?;
    for (name, bytes) in files {
        std::fs::write(dest.join(name), bytes)
            .map_err(|e| format!("writing {}: {e}", dest.join(name).display()))?;
    }
    Ok(())
}

fn value_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// Read an index file, returning `None` when the package is not in the
/// registry. A malformed index is an error, never an empty registry.
fn read_index(root: &Path, name: &str) -> Result<Option<Value>, String> {
    let path = index_path(root, name);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("registry index {} is not JSON: {e}", path.display()))?;
    if value.get("versions").and_then(|v| v.as_array()).is_none() {
        return Err(format!(
            "registry index {} has no `versions` array — it is not a registry index",
            path.display()
        ));
    }
    Ok(Some(value))
}

fn version_triple(text: &str) -> Option<[u64; 3]> {
    let core = text.split(['-', '+']).next()?.trim();
    let mut out = [0u64; 3];
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        out[i] = part.parse().ok()?;
    }
    Some(out)
}

/// The version recorded for `version`, when the index is present.
fn indexed_hash(index: &Value, version: &str) -> Option<String> {
    index
        .get("versions")?
        .as_array()?
        .iter()
        .find(|v| value_str(v, "version") == Some(version))
        .and_then(|v| value_str(v, "hash").map(str::to_string))
}

/// Publish the package in the current directory to a local registry.
pub fn cmd_publish(rest: &[String]) -> CliResult {
    let mut registry: Option<PathBuf> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--registry" | "--to" => {
                i += 1;
                registry = Some(PathBuf::from(rest.get(i).cloned().ok_or_else(|| {
                    CliError::Message(
                        "`--registry` needs a directory after it (try `lagom publish --help`)."
                            .to_string(),
                    )
                })?));
            }
            "--help" | "-h" => {
                println!(
                    "lagom publish [--registry DIR]\n\n\
                     Package the current directory (Lagom.toml + its .lagom sources)\n\
                     into a content-addressed registry pack. The version comes from\n\
                     `[package] version`; publishing the same version twice with\n\
                     different content is refused — bump the version.\n\n\
                     --registry DIR   registry root (default: $LAGOM_REGISTRY, or\n\
                                      ~/.lagom/registry when it exists)"
                );
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(CliError::Message(format!(
                    "unknown publish flag `{other}` (try `lagom publish --help`)."
                )));
            }
            other => {
                return Err(CliError::Message(format!(
                    "`lagom publish` works from the package directory and takes no file argument (`{other}`)."
                )));
            }
        }
        i += 1;
    }

    let ctx = context(Path::new("."));
    if ctx.is_virtual_workspace() {
        return Err(packages::workspace_error(&ctx));
    }
    let name = packages::manifest_name(&ctx.package).ok_or_else(|| {
        CliError::Message(format!(
            "no `[package] name` in {MANIFEST} — a registry package needs a name and a version."
        ))
    })?;
    if !packages::valid_package_name(&name) {
        return Err(CliError::Message(format!(
            "`{name}` is not a valid package name — a registry name is one path component, never a separator or a leading dot."
        )));
    }
    let version = packages::manifest_version(&ctx.package).ok_or_else(|| {
        CliError::Message(format!(
            "no `[package] version` in {MANIFEST} — add one under [package] before publishing (for example `version = \"0.1.0\"`)."
        ))
    })?;
    if !packages::looks_like_version(&version) {
        return Err(CliError::Message(format!(
            "`{version}` is not a registry version — use dotted numbers (for example 0.1.0).\n\
             Prerelease and build-metadata suffixes are not supported yet: they need a resolver that can order them."
        )));
    }
    let registry = configured(registry.as_deref()).ok_or_else(|| {
        CliError::Message(
            "no registry configured — pass `--registry <dir>` or set `LAGOM_REGISTRY`.\n\
             A local registry is an ordinary directory; a shared one can be a git repository."
                .to_string(),
        )
    })?;

    let files = pack_hash_files(&ctx.package)?;
    let staging = registry.join("packs").join(format!(
        ".tmp-{}-{}",
        pack_name(&name, &version),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&staging);
    copy_pack_files(&files, &staging)
        .map_err(|e| CliError::Message(format!("staging the pack: {e}")))?;
    let hash =
        pack_hash(&staging).map_err(|e| CliError::Message(format!("hashing the pack: {e}")))?;

    let existing = read_index(&registry, &name)
        .map_err(|e| CliError::Message(format!("reading the registry index: {e}")))?;
    if let Some(index) = &existing {
        if let Some(old) = indexed_hash(index, &version) {
            if old == hash {
                let _ = std::fs::remove_dir_all(&staging);
                println!("{name} {version} is already published with the same content ({hash})");
                return Ok(());
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(CliError::Message(format!(
                "{name} {version} is already published with different content.\n\
                 A version is immutable once published — bump `version` in {MANIFEST} and publish again.\n\
                 (registry: {})",
                registry.display()
            )));
        }
    }

    let pack_dir = registry.join("packs").join(pack_name(&name, &version));
    if pack_dir.exists() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(CliError::Message(format!(
            "{} already exists but is not in the index — remove it or bump the version.",
            pack_dir.display()
        )));
    }
    std::fs::create_dir_all(pack_dir.parent().unwrap_or(&registry))
        .map_err(|e| CliError::Message(format!("creating the registry: {e}")))?;
    std::fs::rename(&staging, &pack_dir)
        .map_err(|e| CliError::Message(format!("installing the pack: {e}")))?;

    let mut index = existing.unwrap_or_else(|| json!({"name": name, "versions": []}));
    if let Some(versions) = index.get_mut("versions").and_then(|v| v.as_array_mut()) {
        versions.push(json!({
            "version": version,
            "hash": hash,
        }));
        versions.sort_by(|a, b| {
            let av = value_str(a, "version").and_then(version_triple);
            let bv = value_str(b, "version").and_then(version_triple);
            av.cmp(&bv)
        });
    }
    write_index(&registry, &name, &index)?;
    println!(
        "published {name} {version} to {} ({hash})",
        registry.display()
    );
    Ok(())
}

fn pack_hash_files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>, CliError> {
    pack_files(dir).map_err(|e| CliError::Message(format!("packaging {}: {e}", dir.display())))
}

fn write_index(root: &Path, name: &str, index: &Value) -> CliResult {
    let path = index_path(root, name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CliError::Message(format!("creating {}: {e}", parent.display())))?;
    }
    let text = serde_json::to_string_pretty(index)
        .map_err(|e| CliError::Message(format!("writing the registry index: {e}")))?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, text + "\n")
        .map_err(|e| CliError::Message(format!("writing {}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| CliError::Message(format!("installing {}: {e}", path.display())))?;
    Ok(())
}

/// Fetch `name version` from a configured registry into the vendored pack
/// directory. Returns `Ok(None)` when no registry (or no index entry) is
/// configured — the caller then reports the missing pack honestly.
///
/// `expected` is the hash the lock pins. When present it must equal the
/// index's hash before anything is copied, so a registry that replaced a
/// pack under the same version cannot silently change a locked build. A
/// pack already present is verified against the same hash; a mismatch
/// removes it so the next call can refetch, and is an error rather than a
/// silent substitution.
///
/// `ctx` is used for the shared vendor directory; the registry comes from
/// `LAGOM_REGISTRY`/the user-level default.
pub fn fetch_pack(
    ctx: &Context,
    name: &str,
    version: &str,
    expected: Option<&str>,
) -> Result<Option<Fetched>, String> {
    if !packages::valid_package_name(name) || !packages::looks_like_version(version) {
        return Err(format!(
            "`{name}` `{version}` is not a safe registry reference (name and dotted version only)"
        ));
    }
    let dest = ctx.vendor().join(pack_name(name, version));
    let Some(root) = configured(None) else {
        return Ok(None);
    };
    let Some(index) = read_index(&root, name)? else {
        return Ok(None);
    };
    let Some(indexed) = indexed_hash(&index, version) else {
        return Err(format!(
            "the registry at {} has {name}, but not version {version}",
            root.display()
        ));
    };
    if let Some(pinned) = expected {
        if pinned != indexed {
            return Err(format!(
                "{name} {version} is pinned to {pinned} in {LOCK}, but the registry index now says {indexed}.\n\
                 The registry changed a published version; remove the pin and re-add the dependency deliberately.",
                LOCK = packages::LOCK
            ));
        }
    }
    let want = expected.unwrap_or(&indexed);
    if dest.is_dir() {
        let actual = pack_hash(&dest)?;
        if actual == want {
            return Ok(Some(Fetched {
                hash: actual,
                copied: false,
            }));
        }
        let _ = std::fs::remove_dir_all(&dest);
        return Err(format!(
            "the vendored pack {} does not match the pinned content ({actual} vs {want}); it was removed — run the command again to refetch",
            dest.display()
        ));
    }
    let source = root.join("packs").join(pack_name(name, version));
    if !source.is_dir() {
        return Err(format!(
            "the registry index lists {name} {version} but its pack is missing: {}",
            source.display()
        ));
    }
    let files = pack_files(&source)?;
    let staging = ctx.vendor().join(format!(
        ".tmp-{}-{}",
        pack_name(name, version),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&staging);
    copy_pack_files(&files, &staging)?;
    let actual = pack_hash(&staging)?;
    if actual != want {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "{name} {version} failed its content check ({actual} vs {want}); nothing was recorded"
        ));
    }
    std::fs::create_dir_all(&ctx.vendor()).map_err(|e| format!("creating .lagom: {e}"))?;
    std::fs::rename(&staging, &dest).map_err(|e| format!("installing {}: {e}", dest.display()))?;
    Ok(Some(Fetched {
        hash: actual,
        copied: true,
    }))
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4), used for content addresses only
// ---------------------------------------------------------------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// The lowercase hex SHA-256 digest of `input`.
pub fn sha256_hex(input: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut data = input.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in data.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    state.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn pack_hash_is_order_independent_but_content_sensitive() {
        let dir = std::env::temp_dir().join(format!("lagom_packhash_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Lagom.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("a.lagom"), "say 1\n").unwrap();
        let first = pack_hash(&dir).unwrap();
        std::fs::write(dir.join("b.lagom"), "say 2\n").unwrap();
        let second = pack_hash(&dir).unwrap();
        assert_ne!(first, second);
        std::fs::write(dir.join("a.lagom"), "say 3\n").unwrap();
        let third = pack_hash(&dir).unwrap();
        assert_ne!(second, third);
        assert!(third.starts_with("sha256:"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
