//! The network, behind a small trait so tests replay saved answers instead.

use std::collections::HashMap;
use std::time::Duration;

/// An HTTP status and the body exactly as received, or why nothing came back.
pub type Answer = std::result::Result<(u16, Vec<u8>), String>;

pub trait Transport: Send {
    fn get(&self, url: &str) -> Answer;
    fn post(&self, url: &str, json_body: &[u8]) -> Answer;
}

/// The real network.
pub struct Http {
    agent: ureq::Agent,
}

impl Default for Http {
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .user_agent("DualBook")
            .build();
        Self {
            agent: config.into(),
        }
    }
}

const MAX_BODY: u64 = 64 * 1024 * 1024;

impl Transport for Http {
    fn get(&self, url: &str) -> Answer {
        let mut resp = self.agent.get(url).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        Ok((status, body))
    }

    fn post(&self, url: &str, json_body: &[u8]) -> Answer {
        let mut resp = self
            .agent
            .post(url)
            .header("content-type", "application/json")
            .send(json_body)
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        Ok((status, body))
    }
}

/// Saved answers for tests, with no network.
#[derive(Default)]
pub struct Replay {
    gets: HashMap<String, String>,
    posts: HashMap<(String, String), String>,
    post_any: HashMap<String, String>,
}

impl Replay {
    pub fn on_get(&mut self, url: &str, body: &str) {
        self.gets.insert(url.to_string(), body.to_string());
    }

    /// An answer to one JSON-RPC method and params, as `{"method":..,"params":..}`.
    pub fn on_rpc(&mut self, url: &str, method: &str, params: serde_json::Value, body: &str) {
        let key = serde_json::json!({ "method": method, "params": params }).to_string();
        self.posts.insert((url.to_string(), key), body.to_string());
    }

    pub fn on_any_post(&mut self, url: &str, body: &str) {
        self.post_any.insert(url.to_string(), body.to_string());
    }
}

impl Transport for Replay {
    fn get(&self, url: &str) -> Answer {
        self.gets
            .get(url)
            .map(|b| (200, b.clone().into_bytes()))
            .ok_or_else(|| format!("no saved answer for GET {url}"))
    }

    fn post(&self, url: &str, json_body: &[u8]) -> Answer {
        let v: serde_json::Value = serde_json::from_slice(json_body).map_err(|e| e.to_string())?;
        let key = serde_json::json!({ "method": v["method"], "params": v["params"] }).to_string();
        if let Some(b) = self.posts.get(&(url.to_string(), key.clone())) {
            return Ok((200, b.clone().into_bytes()));
        }
        self.post_any
            .get(url)
            .map(|b| (200, b.clone().into_bytes()))
            .ok_or_else(|| format!("no saved answer for POST {url} {key}"))
    }
}
