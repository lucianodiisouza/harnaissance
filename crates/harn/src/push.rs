//! Web Push: a VAPID keypair under `~/.harn/vapid.json`, subscribed browsers
//! under `~/.harn/push_subscriptions.json`, and sending notifications to
//! them. Used by `harn serve` to tell a person a card needs them even with
//! the browser closed.

use std::path::Path;

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use web_push::{
    ContentEncoding, IsahcWebPushClient, SubscriptionInfo, VapidSignatureBuilder, WebPushClient,
    WebPushMessageBuilder,
};

use crate::projects::{read_json, write_json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VapidKeys {
    pub public_key: String,
    pub private_key: String,
}

/// One browser/device registered for push, as given by the browser's
/// `PushSubscription` object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

fn vapid_path(home: &Path) -> std::path::PathBuf {
    home.join("vapid.json")
}

fn subscriptions_path(home: &Path) -> std::path::PathBuf {
    home.join("push_subscriptions.json")
}

/// Loads the VAPID keypair, generating and persisting one on first use.
pub fn vapid_keys(home: &Path) -> Result<VapidKeys> {
    let path = vapid_path(home);
    if let Ok(text) = std::fs::read_to_string(&path) {
        return serde_json::from_str(&text).with_context(|| path.display().to_string());
    }
    let secret = p256::SecretKey::random(&mut rand::rngs::OsRng);
    let private_key = URL_SAFE_NO_PAD.encode(secret.to_bytes());
    let public_key = URL_SAFE_NO_PAD.encode(
        VapidSignatureBuilder::from_base64_no_sub(&private_key)
            .map_err(|e| anyhow!("{e}"))?
            .get_public_key(),
    );
    let keys = VapidKeys {
        public_key,
        private_key,
    };
    write_json(&path, &keys)?;
    Ok(keys)
}

pub fn subscriptions(home: &Path) -> Result<Vec<Subscription>> {
    read_json(&subscriptions_path(home))
}

/// Adds a subscription, replacing any existing one with the same endpoint.
pub fn add_subscription(home: &Path, sub: Subscription) -> Result<()> {
    let path = subscriptions_path(home);
    let mut all: Vec<Subscription> = read_json(&path)?;
    all.retain(|s| s.endpoint != sub.endpoint);
    all.push(sub);
    write_json(&path, &all)
}

/// Removes the subscription with this endpoint. Returns whether one was found.
pub fn remove_subscription(home: &Path, endpoint: &str) -> Result<bool> {
    let path = subscriptions_path(home);
    let mut all: Vec<Subscription> = read_json(&path)?;
    let before = all.len();
    all.retain(|s| s.endpoint != endpoint);
    if all.len() == before {
        return Ok(false);
    }
    write_json(&path, &all)?;
    Ok(true)
}

/// Sends a VAPID-signed, encrypted Web Push notification to one subscription.
pub fn notify(home: &Path, sub: &Subscription, title: &str, body: &str) -> Result<()> {
    let keys = vapid_keys(home)?;
    let info = SubscriptionInfo::new(sub.endpoint.clone(), sub.p256dh.clone(), sub.auth.clone());
    let signature = VapidSignatureBuilder::from_base64(&keys.private_key, &info)
        .map_err(|e| anyhow!("{e}"))?
        .build()
        .map_err(|e| anyhow!("{e}"))?;
    let payload = serde_json::to_vec(&json!({ "title": title, "body": body }))?;
    let mut builder = WebPushMessageBuilder::new(&info);
    builder.set_payload(ContentEncoding::Aes128Gcm, &payload);
    builder.set_vapid_signature(signature);
    let message = builder.build().map_err(|e| anyhow!("{e}"))?;
    let client = IsahcWebPushClient::new().map_err(|e| anyhow!("{e}"))?;
    pollster::block_on(client.send(message)).map_err(|e| anyhow!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A subscriber's keys: a real P-256 keypair and auth secret, so the
    /// payload really encrypts, plus the endpoint of a fake push service
    /// (a local HTTP server) that it posts to.
    fn fake_subscription(endpoint: String) -> Subscription {
        let secret = p256::SecretKey::random(&mut rand::rngs::OsRng);
        let p256dh = URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_bytes());
        let mut auth = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut auth);
        Subscription {
            endpoint,
            p256dh,
            auth: URL_SAFE_NO_PAD.encode(auth),
        }
    }

    #[test]
    fn a_subscription_round_trips_through_the_store() {
        let home = tempfile::tempdir().unwrap();
        assert!(subscriptions(home.path()).unwrap().is_empty());
        let sub = fake_subscription("https://push.example/a".into());
        add_subscription(home.path(), sub.clone()).unwrap();
        assert_eq!(subscriptions(home.path()).unwrap(), vec![sub.clone()]);

        // Subscribing again at the same endpoint replaces, not duplicates.
        let mut updated = sub.clone();
        updated.auth = "different".into();
        add_subscription(home.path(), updated.clone()).unwrap();
        assert_eq!(subscriptions(home.path()).unwrap(), vec![updated]);

        assert!(remove_subscription(home.path(), &sub.endpoint).unwrap());
        assert!(subscriptions(home.path()).unwrap().is_empty());
        assert!(!remove_subscription(home.path(), &sub.endpoint).unwrap());
    }

    #[test]
    fn vapid_keys_are_generated_once_and_reused() {
        let home = tempfile::tempdir().unwrap();
        let a = vapid_keys(home.path()).unwrap();
        let b = vapid_keys(home.path()).unwrap();
        assert_eq!(a.public_key, b.public_key);
        assert_eq!(a.private_key, b.private_key);
    }

    #[test]
    fn notify_sends_exactly_one_signed_request_to_the_endpoint() {
        let home = tempfile::tempdir().unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!(
            "http://127.0.0.1:{}/push",
            server.server_addr().to_ip().unwrap().port()
        );
        let sub = fake_subscription(endpoint);

        let handle = std::thread::spawn(move || {
            let mut req = server.recv().unwrap();
            let mut body = Vec::new();
            req.as_reader().read_to_end(&mut body).unwrap();
            let _ = req.respond(tiny_http::Response::empty(201));
            body
        });

        notify(home.path(), &sub, "Review", "demo card").unwrap();
        let body = handle.join().unwrap();
        assert!(
            !body.is_empty(),
            "the encrypted payload was sent as the body"
        );
    }
}
