use std::collections::BTreeMap;
use std::path::PathBuf;

use dadboard_server::bundle::{
    pack_and_sign_bundle, verify_bundle, verifying_key_to_spki_b64,
};
use p256::ecdsa::SigningKey;

/// Deterministic test-only P-256 secret scalar (NEVER used in production!).
const TEST_SECRET_SCALAR: [u8; 32] = [
    0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
    0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x01,
    0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10,
    0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe, 0x09,
];

#[test]
fn generate_and_verify_cross_language_signed_bundle_vector() {
    let sk = SigningKey::from_bytes(&TEST_SECRET_SCALAR.into()).expect("valid test scalar");
    let vk = *sk.verifying_key();
    let spki_b64 = verifying_key_to_spki_b64(&vk).expect("spki b64");

    let files = BTreeMap::from([
        (
            "index.html".to_string(),
            b"<!doctype html><html lang=\"no\"><body><h1>Hei pappa!</h1></body></html>\n".to_vec(),
        ),
        (
            "app.js".to_string(),
            b"window.DADBOARD_TEST_VERSION = 'v42';\n".to_vec(),
        ),
        (
            "assets/theme.css".to_string(),
            b"body { background: #FAF8F4; color: #1A1A1A; }\n".to_vec(),
        ),
    ]);

    let bundle = pack_and_sign_bundle(&files, "v42", 42, 1, 1_766_500_000, &sk)
        .expect("pack and sign vector bundle");

    let (manifest, extracted) = verify_bundle(
        &bundle.manifest_json,
        &bundle.manifest_sig_b64,
        &bundle.zip_bytes,
        &vk,
        41,
        1,
    )
    .expect("verify vector bundle in Rust");
    assert_eq!(manifest.version, "v42");
    assert_eq!(extracted, files);

    // Export vector for Kotlin JVM cross-language verifier test
    let vec_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../shared/test-vectors/signed-bundle");
    std::fs::create_dir_all(&vec_dir).expect("create vector dir");
    std::fs::write(vec_dir.join("public_key_spki.b64"), format!("{spki_b64}\n")).unwrap();
    std::fs::write(vec_dir.join("manifest.json"), &bundle.manifest_json).unwrap();
    std::fs::write(
        vec_dir.join("manifest.sig.b64"),
        format!("{}\n", bundle.manifest_sig_b64),
    )
    .unwrap();
    std::fs::write(vec_dir.join("bundle.zip"), &bundle.zip_bytes).unwrap();
}
