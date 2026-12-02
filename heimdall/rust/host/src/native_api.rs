use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use reqwest::{Method, Url, blocking::Client, redirect::Policy};
use serde::Deserialize;
use sha1::Sha1;
use std::io::Read;
use std::time::{Duration, SystemTime};

pub struct NativeApi {
    client: Client,
    port: u16,
    key: Vec<u8>,
    nonce: u64,
}

#[derive(Deserialize)]
struct Envelope {
    data: Server,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Server {
    pub world_name: String,
    pub is_ready: bool,
    /// Seconds of simulated game time (`MySandboxGame.TotalTimeInMilliseconds
    /// / 1000` on build 26815074). It only advances when the game thread
    /// ticks, so it is the watchdog's tick counter.
    #[serde(default)]
    pub total_time: Option<f64>,
    /// `Sync.ServerSimulationRatio`.
    #[serde(default)]
    pub sim_speed: Option<f64>,
}

impl NativeApi {
    pub fn new(port: u16, encoded_key: &str) -> Result<Self, String> {
        let key = STANDARD
            .decode(encoded_key.trim())
            .map_err(|_| "invalid native API key")?;
        if key.len() != 20 {
            return Err("the native API key must decode to 20 bytes".into());
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(4))
            // A fresh loopback connection per request: a pooled connection
            // can go stale across a frozen or restarted server.
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|_| "could not initialize the native API client")?;
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| "system clock precedes the UNIX epoch")?
            .as_nanos();
        Ok(Self {
            client,
            port,
            key,
            nonce: (nanos % 1_000_000_000) as u64,
        })
    }

    pub fn server(&mut self) -> Result<Server, String> {
        let mut response = self.request(Method::GET, "/vrageremote/v1/server")?;
        let mut body = Vec::new();
        (&mut response)
            .take(65_537)
            .read_to_end(&mut body)
            .map_err(|_| "could not read the native status response")?;
        if body.len() > 65_536 {
            return Err("the native status response exceeds its size limit".into());
        }
        let envelope: Envelope =
            serde_json::from_slice(&body).map_err(|_| "invalid native status response")?;
        Ok(envelope.data)
    }

    pub fn stop(&mut self) -> Result<(), String> {
        self.request(Method::DELETE, "/vrageremote/v1/server")?;
        Ok(())
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.request(Method::PATCH, "/vrageremote/v1/session")?;
        Ok(())
    }

    /// Broadcast to global chat (`POST /v1/session/chat`, `MyChatController.
    /// SendChatMessage(string)`). Keen answers 204 when no session is ready
    /// and 200 after queueing the message on the game thread.
    pub fn chat(&mut self, message: &str) -> Result<(), String> {
        let body = serde_json::to_string(message).map_err(|_| "cannot encode the chat message")?;
        let response = self.send(Method::POST, "/vrageremote/v1/session/chat", Some(body))?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!(
                "the native chat route returned {}",
                response.status()
            ));
        }
        Ok(())
    }

    fn request(
        &mut self,
        method: Method,
        route: &str,
    ) -> Result<reqwest::blocking::Response, String> {
        self.send(method, route, None)
    }

    fn send(
        &mut self,
        method: Method,
        route: &str,
        body: Option<String>,
    ) -> Result<reqwest::blocking::Response, String> {
        self.nonce += 1;
        let date = httpdate::fmt_http_date(SystemTime::now());
        let auth = authorization(&self.key, route, self.nonce, &date);
        let url = Url::parse(&format!("http://127.0.0.1:{}{route}", self.port))
            .map_err(|_| "invalid loopback native endpoint")?;
        let mut request = self
            .client
            .request(method, url)
            .header("Date", date)
            .header("Authorization", auth);
        if let Some(body) = body {
            request = request
                .header("Content-Type", "application/json")
                .body(body);
        }
        let response = request
            .send()
            .map_err(|_| "the native API did not return a response")?;
        if !response.status().is_success() {
            return Err(format!("the native API returned {}", response.status()));
        }
        Ok(response)
    }
}

pub fn authorization(key: &[u8], path: &str, nonce: u64, date: &str) -> String {
    let mut hmac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC accepts keys of any size");
    hmac.update(format!("{path}\r\n{nonce}\r\n{date}\r\n").as_bytes());
    format!("{nonce}:{}", STANDARD.encode(hmac.finalize().into_bytes()))
}
