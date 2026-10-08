//! The server's ed25519 event-signing key.
//!
//! The key is generated on first use, stored hex-encoded as PKCS#8 DER in
//! `server_info.json` alongside the other per-server secrets, and never
//! rotated automatically (federation key rotation is a later concern).

use std::sync::LazyLock;

use pkcs8::der::Decode;
use ruma::signatures::Ed25519KeyPair;

use crate::{ARG_PARSER, SERVER_INFO};

pub static MATRIX_SIGNING_KEY: LazyLock<Ed25519KeyPair> =
    LazyLock::new(load_or_generate_signing_key);

fn load_or_generate_signing_key() -> Ed25519KeyPair {
    if let Some(hex_key) = SERVER_INFO.matrix_signing_key.clone()
        && let Ok(der) = hex::decode(&hex_key)
        && let Ok(info) = pkcs8::PrivateKeyInfoRef::from_der(&der)
        && let Ok(key) = Ed25519KeyPair::from_pkcs8(info, "0".to_owned())
    {
        return key;
    }

    let der = Ed25519KeyPair::generate();
    let hex_key = hex::encode(der.as_ref() as &[u8]);
    persist_signing_key(&hex_key);

    parse_signing_key(&hex_key).expect("just-generated key parses")
}

fn parse_signing_key(hex_key: &str) -> Option<Ed25519KeyPair> {
    let der = hex::decode(hex_key).ok()?;
    let info = pkcs8::PrivateKeyInfoRef::from_der(&der).ok()?;
    Ed25519KeyPair::from_pkcs8(info, "0".to_owned()).ok()
}

/// Write the key back into server_info.json (read-modify-write on the raw
/// JSON so an older on-disk version doesn't matter).
fn persist_signing_key(hex_key: &str) {
    let path = &ARG_PARSER.server_info;
    let result = (|| -> std::io::Result<()> {
        let mut value: serde_json::Value = match std::fs::File::open(path) {
            Ok(file) => serde_json::from_reader(file)
                .unwrap_or_else(|e| panic!("server info file is corrupt: {e}")),
            Err(e) => {
                tracing::error!("cannot open {} to persist matrix key: {e}", path.display());
                return Err(e);
            }
        };
        value["matrix_signing_key"] = serde_json::Value::String(hex_key.to_owned());
        let bytes = serde_json::to_vec_pretty(&value).map_err(std::io::Error::from)?;
        std::fs::write(path, bytes)?;
        Ok(())
    })();
    if let Err(e) = result {
        // Without persistence the key changes on every restart, which would
        // invalidate event signatures; that is a fatal misconfiguration.
        panic!(
            "failed to persist matrix signing key to {}: {e}",
            path.display()
        );
    }
}
