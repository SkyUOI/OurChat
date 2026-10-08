//! Resolving a Matrix server name to the base URL of its federation port.

use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

/// Dev/test overrides: server name -> base URL. Lets in-process tests point
/// remote server names at plain-HTTP local listeners (real federation
/// requires TLS; deployments don't need this map).
static OVERRIDES: LazyLock<RwLock<BTreeMap<String, String>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

#[doc(hidden)]
pub fn register_override(server_name: impl Into<String>, base_url: impl Into<String>) {
    OVERRIDES
        .write()
        .expect("federation override lock")
        .insert(server_name.into(), base_url.into());
}

#[doc(hidden)]
pub fn clear_overrides() {
    OVERRIDES.write().expect("federation override lock").clear();
}

/// The base URL of a server's federation port.
///
/// Order: test override → explicit-port names connect directly →
/// `/.well-known/matrix/server` delegation → default port 8448. (SRV record
/// lookups are not implemented yet.)
pub async fn federation_base_url(server_name: &ruma::ServerName) -> String {
    if let Some(url) = OVERRIDES
        .read()
        .expect("federation override lock")
        .get(server_name.as_str())
        .cloned()
    {
        return url;
    }

    // Names with an explicit port are addressed directly.
    if server_name.port().is_some() {
        return format!("https://{server_name}");
    }

    // Well-known delegation; any failure falls back to the default port.
    if let Ok(response) = reqwest::Client::new()
        .get(format!("https://{server_name}/.well-known/matrix/server"))
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        && response.status().is_success()
        && let Ok(json) = response.json::<serde_json::Value>().await
        && let Some(delegated) = json.get("m.server").and_then(|s| s.as_str())
    {
        return format!("https://{delegated}");
    }

    format!("https://{server_name}:8448")
}
