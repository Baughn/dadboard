use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{DerSignature, SigningKey, VerifyingKey};
use p256::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use rand_core::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

/// Signed manifest embedded alongside a bundle zip.
///
/// The ECDSA signature (`SHA256withECDSA`, ASN.1 DER, base64-encoded) is computed
/// over the **exact UTF-8 bytes** of `manifest_json` so both Rust and Android/Kotlin
/// verify identical bytes without JSON re-serialization drift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifest {
    pub version: String,
    pub manifest_seq: u64,
    pub min_shell_version: u32,
    pub created_at_epoch: i64,
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct SignedBundle {
    pub manifest: BundleManifest,
    pub manifest_json: String,
    pub manifest_sig_b64: String,
    pub zip_bytes: Vec<u8>,
    pub zip_sha256: String,
}

pub fn generate_signing_key() -> SigningKey {
    SigningKey::random(&mut OsRng)
}

pub fn signing_key_to_pem(key: &SigningKey) -> Result<String> {
    let pem = key
        .to_pkcs8_pem(LineEnding::LF)
        .context("encode P-256 signing key to PKCS8 PEM")?;
    Ok(pem.to_string())
}

pub fn signing_key_from_pem(pem: &str) -> Result<SigningKey> {
    SigningKey::from_pkcs8_pem(pem).context("decode P-256 signing key from PKCS8 PEM")
}

pub fn verifying_key_to_spki_b64(key: &VerifyingKey) -> Result<String> {
    let der = key
        .to_public_key_der()
        .context("encode P-256 verifying key to SPKI DER")?;
    Ok(B64.encode(der.as_bytes()))
}

pub fn verifying_key_from_spki_b64(b64: &str) -> Result<VerifyingKey> {
    let der = B64.decode(b64.trim()).context("decode base64 SPKI public key")?;
    VerifyingKey::from_public_key_der(&der).context("parse P-256 SPKI DER public key")
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Validates a relative bundle file path against traversal, backslashes, or empty segments.
pub fn validate_bundle_path(path: &str) -> Result<()> {
    if path.is_empty() || path.starts_with('/') || path.starts_with('\\') {
        bail!("invalid bundle path (empty or absolute): {path:?}");
    }
    if path.contains('\\') || path.contains('\0') {
        bail!("invalid bundle path (backslash or NUL): {path:?}");
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            bail!("invalid bundle path segment in {path:?}");
        }
    }
    Ok(())
}

/// Builds a deterministic ZIP archive and signs its manifest with P-256 `SHA256withECDSA` (ASN.1 DER).
pub fn pack_and_sign_bundle(
    files: &BTreeMap<String, Vec<u8>>,
    version: impl Into<String>,
    manifest_seq: u64,
    min_shell_version: u32,
    created_at_epoch: i64,
    signing_key: &SigningKey,
) -> Result<SignedBundle> {
    if files.is_empty() {
        bail!("bundle must contain at least one file");
    }
    if manifest_seq == 0 {
        bail!("manifest_seq must be >= 1");
    }

    let mut hashes = BTreeMap::new();
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        // Fixed deterministic timestamp (1980-01-01 00:00:00) so identical inputs yield identical zips.
        let fixed_dt = DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0)
            .expect("valid DOS epoch timestamp");
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(fixed_dt)
            .unix_permissions(0o644);

        for (rel_path, content) in files {
            validate_bundle_path(rel_path)?;
            hashes.insert(rel_path.clone(), sha256_hex(content));
            zip.start_file(rel_path, options)
                .with_context(|| format!("start zip entry {rel_path}"))?;
            zip.write_all(content)
                .with_context(|| format!("write zip entry {rel_path}"))?;
        }
        zip.finish().context("finish zip archive")?;
    }

    let zip_bytes = cursor.into_inner();
    let zip_sha256 = sha256_hex(&zip_bytes);

    let manifest = BundleManifest {
        version: version.into(),
        manifest_seq,
        min_shell_version,
        created_at_epoch,
        files: hashes,
    };
    let manifest_json = serde_json::to_string(&manifest).context("serialize manifest json")?;
    let sig: DerSignature = signing_key.sign(manifest_json.as_bytes());
    let manifest_sig_b64 = B64.encode(sig.as_bytes());

    Ok(SignedBundle {
        manifest,
        manifest_json,
        manifest_sig_b64,
        zip_bytes,
        zip_sha256,
    })
}

/// Reads all files recursively from a directory (ignoring hidden dotfiles) and packs + signs them.
pub fn pack_directory(
    dir: &Path,
    version: impl Into<String>,
    manifest_seq: u64,
    min_shell_version: u32,
    created_at_epoch: i64,
    signing_key: &SigningKey,
) -> Result<SignedBundle> {
    let mut files = BTreeMap::new();
    collect_dir_files(dir, dir, &mut files)?;
    pack_and_sign_bundle(
        &files,
        version,
        manifest_seq,
        min_shell_version,
        created_at_epoch,
        signing_key,
    )
}

fn collect_dir_files(root: &Path, current: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(current)
        .with_context(|| format!("read directory {}", current.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_dir_files(root, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .context("strip root prefix")?
                .to_string_lossy()
                .replace('\\', "/");
            let data = std::fs::read(&path)
                .with_context(|| format!("read bundle file {}", path.display()))?;
            out.insert(rel, data);
        }
    }
    Ok(())
}

/// Verifies a signed bundle identically to the Android Kotlin shell verifier:
/// 1. `SHA256withECDSA` (ASN.1 DER) signature over exact `manifest_json` bytes.
/// 2. `manifest.manifest_seq > current_seq` (strictly monotonic, prevents replay/downgrade).
/// 3. `manifest.min_shell_version <= shell_version`.
/// 4. Safe zip paths + exact 1-to-1 file set match + per-file SHA-256 verification.
pub fn verify_bundle(
    manifest_json: &str,
    manifest_sig_b64: &str,
    zip_bytes: &[u8],
    verifying_key: &VerifyingKey,
    current_seq: u64,
    shell_version: u32,
) -> Result<(BundleManifest, BTreeMap<String, Vec<u8>>)> {
    let sig_bytes = B64
        .decode(manifest_sig_b64.trim())
        .context("decode base64 signature")?;
    let sig = DerSignature::from_bytes(&sig_bytes).context("parse ASN.1 DER ECDSA signature")?;
    verifying_key
        .verify(manifest_json.as_bytes(), &sig)
        .context("ECDSA signature verification failed")?;

    let manifest: BundleManifest =
        serde_json::from_str(manifest_json).context("parse manifest json")?;
    if manifest.manifest_seq <= current_seq {
        bail!(
            "manifest_seq {} is not strictly greater than current_seq {}",
            manifest.manifest_seq,
            current_seq
        );
    }
    if manifest.min_shell_version > shell_version {
        bail!(
            "bundle requires min_shell_version {}, current shell is {}",
            manifest.min_shell_version,
            shell_version
        );
    }
    if manifest.files.is_empty() {
        bail!("manifest declares zero files");
    }
    for path in manifest.files.keys() {
        validate_bundle_path(path)?;
    }

    let mut archive = ZipArchive::new(Cursor::new(zip_bytes)).context("open zip archive")?;
    let mut extracted = BTreeMap::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("read zip entry")?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        validate_bundle_path(&name)?;
        if extracted.contains_key(&name) {
            bail!("duplicate zip entry: {name}");
        }
        let Some(expected_hash) = manifest.files.get(&name) else {
            bail!("unlisted file in zip archive: {name}");
        };
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).with_context(|| format!("extract {name}"))?;
        let actual_hash = sha256_hex(&buf);
        if actual_hash != *expected_hash {
            bail!("sha256 mismatch for {name}: expected {expected_hash}, got {actual_hash}");
        }
        extracted.insert(name, buf);
    }

    if extracted.len() != manifest.files.len() {
        bail!(
            "missing files from zip: expected {}, extracted {}",
            manifest.files.len(),
            extracted.len()
        );
    }

    Ok((manifest, extracted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample_files() -> BTreeMap<String, Vec<u8>> {
        BTreeMap::from([
            ("index.html".to_string(), b"<!doctype html><h1>Hei</h1>".to_vec()),
            ("app.js".to_string(), b"console.log('dadboard');".to_vec()),
            ("assets/style.css".to_string(), b"body{background:#FAF8F4;}".to_vec()),
        ])
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let sk = generate_signing_key();
        let vk = *sk.verifying_key();
        let bundle = pack_and_sign_bundle(&sample_files(), "v1", 1, 1, 1766491200, &sk).unwrap();
        let (manifest, files) = verify_bundle(
            &bundle.manifest_json,
            &bundle.manifest_sig_b64,
            &bundle.zip_bytes,
            &vk,
            0,
            1,
        )
        .unwrap();
        assert_eq!(manifest.version, "v1");
        assert_eq!(files.len(), 3);
    }

    #[test]
    fn rejects_replay_downgrade_and_incompatible_shell() {
        let sk = generate_signing_key();
        let vk = *sk.verifying_key();
        let bundle = pack_and_sign_bundle(&sample_files(), "v5", 5, 2, 1766491200, &sk).unwrap();

        // Replay / downgrade
        assert!(verify_bundle(&bundle.manifest_json, &bundle.manifest_sig_b64, &bundle.zip_bytes, &vk, 5, 2).is_err());
        assert!(verify_bundle(&bundle.manifest_json, &bundle.manifest_sig_b64, &bundle.zip_bytes, &vk, 6, 2).is_err());
        // Older shell
        assert!(verify_bundle(&bundle.manifest_json, &bundle.manifest_sig_b64, &bundle.zip_bytes, &vk, 4, 1).is_err());
        // Valid
        assert!(verify_bundle(&bundle.manifest_json, &bundle.manifest_sig_b64, &bundle.zip_bytes, &vk, 4, 2).is_ok());
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(validate_bundle_path("../evil.js").is_err());
        assert!(validate_bundle_path("a/../b.js").is_err());
        assert!(validate_bundle_path("/etc/passwd").is_err());
        assert!(validate_bundle_path("a\\b.js").is_err());
        assert!(validate_bundle_path("assets/app.js").is_ok());
    }

    #[test]
    fn rejects_unlisted_or_missing_zip_files() {
        let sk = generate_signing_key();
        let vk = *sk.verifying_key();
        let files = sample_files();
        let bundle = pack_and_sign_bundle(&files, "v1", 1, 1, 1766491200, &sk).unwrap();

        // Build another zip with an extra file not in manifest
        let mut extra = files.clone();
        extra.insert("extra.js".to_string(), b"evil()".to_vec());
        let bundle_extra = pack_and_sign_bundle(&extra, "v1", 1, 1, 1766491200, &sk).unwrap();
        assert!(verify_bundle(&bundle.manifest_json, &bundle.manifest_sig_b64, &bundle_extra.zip_bytes, &vk, 0, 1).is_err());

        // Missing file
        let mut fewer = files;
        fewer.remove("app.js");
        let bundle_fewer = pack_and_sign_bundle(&fewer, "v1", 1, 1, 1766491200, &sk).unwrap();
        assert!(verify_bundle(&bundle.manifest_json, &bundle.manifest_sig_b64, &bundle_fewer.zip_bytes, &vk, 0, 1).is_err());
    }

    #[test]
    fn spki_and_pkcs8_pem_roundtrip() {
        let sk = generate_signing_key();
        let pem = signing_key_to_pem(&sk).unwrap();
        let sk2 = signing_key_from_pem(&pem).unwrap();
        let spki = verifying_key_to_spki_b64(sk2.verifying_key()).unwrap();
        let vk = verifying_key_from_spki_b64(&spki).unwrap();
        assert_eq!(vk, *sk.verifying_key());
    }

    proptest! {
        #[test]
        fn prop_arbitrary_bundles_verify_and_any_manifest_mutation_fails(
            entries in prop::collection::btree_map("[a-z]{1,8}(/[a-z]{1,8})?\\.(html|js|css|json)", prop::collection::vec(any::<u8>(), 0..256), 1..8),
            seq in 1u64..10_000,
            flip_idx in 0usize..1024,
        ) {
            let sk = generate_signing_key();
            let vk = *sk.verifying_key();
            let bundle = pack_and_sign_bundle(&entries, format!("v{seq}"), seq, 1, 1766491200, &sk).unwrap();

            // Unmodified verifies and matches exact bytes
            let (m, extracted) = verify_bundle(
                &bundle.manifest_json,
                &bundle.manifest_sig_b64,
                &bundle.zip_bytes,
                &vk,
                seq - 1,
                1,
            ).unwrap();
            prop_assert_eq!(m.manifest_seq, seq);
            prop_assert_eq!(extracted, entries);

            // Mutating any byte in manifest_json must break ECDSA verification
            let mut tampered = bundle.manifest_json.clone().into_bytes();
            let idx = flip_idx % tampered.len();
            tampered[idx] ^= 0x01;
            if let Ok(tampered_str) = String::from_utf8(tampered) {
                prop_assert!(verify_bundle(
                    &tampered_str,
                    &bundle.manifest_sig_b64,
                    &bundle.zip_bytes,
                    &vk,
                    seq - 1,
                    1,
                ).is_err());
            }
        }
    }
}
