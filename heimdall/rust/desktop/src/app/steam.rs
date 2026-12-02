//! Optional, read-only Workshop details from Steam's public
//! `ISteamRemoteStorage/GetPublishedFileDetails/v1` (no API key).
//!
//! * Runs off the UI thread (the caller spawns a thread).
//! * Sends only `itemcount` and the published file IDs: no Steam account,
//!   key, user name, path or machine data. WinHTTP adds its own User-Agent.
//! * Downloads the JSON details and, for the Mods page, each item's preview
//!   image (see [`crate::app::thumbs`]); mods are never fetched here.
//! * Results are cached as JSON in a cache folder chosen by the caller.

use crate::setup::WorkshopDetails;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const HOST: &str = "api.steampowered.com";
const PATH: &str = "/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const BATCH: usize = 100;
/// Cached details older than this are fetched again.
pub const CACHE_TTL_SECS: u64 = 24 * 3600;

#[derive(Clone, Debug, PartialEq)]
pub enum Lookup {
    Found(WorkshopDetails),
    /// Steam answered but has no public item (removed, private, wrong ID).
    NotFound,
    /// Steam could not be reached or answered with an error.
    Failed(String),
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn form_body(ids: &[u64]) -> String {
    let mut body = format!("itemcount={}", ids.len());
    for (i, id) in ids.iter().enumerate() {
        body.push_str(&format!("&publishedfileids%5B{i}%5D={id}"));
    }
    body
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// Parses a GetPublishedFileDetails response into per-ID results.
pub fn parse_response(value: &Value, asked: &[u64]) -> BTreeMap<u64, Lookup> {
    let mut out = BTreeMap::new();
    for item in value["response"]["publishedfiledetails"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(id) = as_u64(&item["publishedfileid"]) else {
            continue;
        };
        if item["result"].as_u64() != Some(1) {
            out.insert(id, Lookup::NotFound);
            continue;
        }
        let tags = item["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["tag"].as_str().map(str::to_owned))
            .collect();
        out.insert(
            id,
            Lookup::Found(WorkshopDetails {
                id,
                title: item["title"].as_str().map(str::to_owned),
                size_bytes: as_u64(&item["file_size"]),
                updated_unix: as_u64(&item["time_updated"]),
                tags,
                preview_url: item["preview_url"]
                    .as_str()
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned),
            }),
        );
    }
    for id in asked {
        out.entry(*id)
            .or_insert_with(|| Lookup::Failed("Steam did not return this item".into()));
    }
    out
}

// ---- cache ----------------------------------------------------------------

pub struct Cache {
    path: PathBuf,
    entries: BTreeMap<u64, (u64, Lookup)>,
}

impl Cache {
    pub fn open(folder: &Path) -> Self {
        let path = folder.join("workshop-details.json");
        let mut entries = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(value) = serde_json::from_str::<Value>(&text)
        {
            for (key, item) in value["items"].as_object().into_iter().flatten() {
                let (Ok(id), Some(fetched)) = (key.parse::<u64>(), item["fetchedUnix"].as_u64())
                else {
                    continue;
                };
                // Version 1 entries have no preview address: look them up again.
                if item["found"] == true && item.get("previewUrl").is_none() {
                    continue;
                }
                let lookup = if item["found"] == true {
                    Lookup::Found(WorkshopDetails {
                        id,
                        title: item["title"].as_str().map(str::to_owned),
                        size_bytes: item["sizeBytes"].as_u64(),
                        updated_unix: item["updatedUnix"].as_u64(),
                        tags: item["tags"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|t| t.as_str().map(str::to_owned))
                            .collect(),
                        preview_url: item["previewUrl"].as_str().map(str::to_owned),
                    })
                } else {
                    Lookup::NotFound
                };
                entries.insert(id, (fetched, lookup));
            }
        }
        Self { path, entries }
    }

    /// Fresh cached answers only; failures are never cached.
    pub fn get(&self, id: u64) -> Option<&Lookup> {
        self.entries
            .get(&id)
            .filter(|(fetched, _)| now().saturating_sub(*fetched) < CACHE_TTL_SECS)
            .map(|(_, l)| l)
    }

    pub fn store(&mut self, results: &BTreeMap<u64, Lookup>) -> Result<(), String> {
        let t = now();
        for (id, lookup) in results {
            if !matches!(lookup, Lookup::Failed(_)) {
                self.entries.insert(*id, (t, lookup.clone()));
            }
        }
        let mut items = serde_json::Map::new();
        for (id, (fetched, lookup)) in &self.entries {
            let item = match lookup {
                Lookup::Found(d) => json!({
                    "found": true, "fetchedUnix": fetched, "title": d.title,
                    "sizeBytes": d.size_bytes, "updatedUnix": d.updated_unix, "tags": d.tags,
                    "previewUrl": d.preview_url,
                }),
                _ => json!({ "found": false, "fetchedUnix": fetched }),
            };
            items.insert(id.to_string(), item);
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        crate::universe::write_json_atomic(
            &self.path,
            &json!({ "schemaVersion": 2, "source": "steam-public-details", "items": items }),
        )
    }
}

/// Looks up `ids`, using the cache for fresh answers and Steam for the rest.
/// Blocking: call from a worker thread.
pub fn lookup(ids: &[u64], cache_dir: &Path) -> BTreeMap<u64, Lookup> {
    let mut cache = Cache::open(cache_dir);
    let mut out = BTreeMap::new();
    let mut ask = Vec::new();
    for id in ids {
        match cache.get(*id) {
            Some(hit) => {
                out.insert(*id, hit.clone());
            }
            None => ask.push(*id),
        }
    }
    let mut fetched = BTreeMap::new();
    for chunk in ask.chunks(BATCH) {
        let results = match post(&form_body(chunk)) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(value) => parse_response(&value, chunk),
                Err(_) => failed(chunk, "Steam sent an unreadable answer"),
            },
            Err(reason) => failed(chunk, &reason),
        };
        fetched.extend(results);
    }
    let _ = cache.store(&fetched);
    out.extend(fetched);
    out
}

fn failed(ids: &[u64], reason: &str) -> BTreeMap<u64, Lookup> {
    ids.iter()
        .map(|id| (*id, Lookup::Failed(reason.to_owned())))
        .collect()
}

/// HTTPS POST through WinHTTP (system TLS and proxy settings).
fn post(body: &str) -> Result<String, String> {
    let form = "Content-Type: application/x-www-form-urlencoded\r\n";
    let bytes = https(HOST, PATH, Some((form, body.as_bytes())), 8 * 1024 * 1024)?;
    String::from_utf8(bytes).map_err(|_| "Steam sent an unreadable answer".into())
}

/// Downloads one Workshop preview image, from Steam's image hosts only
/// ([`crate::app::thumbs::split_url`]). Redirects are not followed, so the
/// request cannot be sent on anywhere else. Blocking: call from a worker.
pub fn get_image(url: &str) -> Result<Vec<u8>, String> {
    let (host, path) = crate::app::thumbs::split_url(url).ok_or("not a Steam image address")?;
    https(&host, &path, None, crate::app::thumbs::MAX_IMAGE)
}

/// One HTTPS request through WinHTTP (system TLS and proxy settings): POST
/// with `body` (headers, bytes), else GET. Redirects are refused, and an
/// answer over `limit` bytes is dropped.
fn https(
    host: &str,
    path: &str,
    body: Option<(&str, &[u8])>,
    limit: usize,
) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Networking::WinHttp::*;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }
    let unreachable = || "Steam not reached".to_string();
    unsafe {
        let agent = wide("Heimdall");
        let session = Handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(unreachable());
        }
        WinHttpSetTimeouts(session.0, 5_000, 5_000, 8_000, 8_000);
        let host = wide(host);
        let connect = Handle(WinHttpConnect(session.0, host.as_ptr(), 443, 0));
        if connect.0.is_null() {
            return Err(unreachable());
        }
        let verb = wide(if body.is_some() { "POST" } else { "GET" });
        let path = wide(path);
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(unreachable());
        }
        let never: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&never as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let (headers, bytes): (Option<Vec<u16>>, &[u8]) = match body {
            Some((h, b)) => (Some(wide(h)), b),
            None => (None, &[]),
        };
        if WinHttpSendRequest(
            request.0,
            headers.as_ref().map_or(std::ptr::null(), |h| h.as_ptr()),
            if headers.is_some() { u32::MAX } else { 0 },
            if bytes.is_empty() {
                std::ptr::null()
            } else {
                bytes.as_ptr() as *const _
            },
            bytes.len() as u32,
            bytes.len() as u32,
            0,
        ) == 0
            || WinHttpReceiveResponse(request.0, std::ptr::null_mut()) == 0
        {
            return Err(unreachable());
        }
        let mut status: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut size,
            std::ptr::null_mut(),
        );
        if status != 200 {
            return Err(format!("Steam answered HTTP {status}"));
        }
        let mut out = Vec::new();
        loop {
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(request.0, &mut available) == 0 {
                return Err(unreachable());
            }
            if available == 0 {
                break;
            }
            let start = out.len();
            out.resize(start + available as usize, 0);
            let mut read = 0u32;
            if WinHttpReadData(
                request.0,
                out[start..].as_mut_ptr().cast(),
                available,
                &mut read,
            ) == 0
            {
                return Err(unreachable());
            }
            out.truncate(start + read as usize);
            if out.len() > limit {
                return Err("Steam answer too large".into());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_contains_only_ids() {
        assert_eq!(
            form_body(&[11, 22]),
            "itemcount=2&publishedfileids%5B0%5D=11&publishedfileids%5B1%5D=22"
        );
    }

    #[test]
    fn parses_found_missing_and_unanswered_items() {
        let value = json!({"response": {"result": 1, "resultcount": 2, "publishedfiledetails": [
            {"publishedfileid": "11", "result": 1, "title": "Weapons Pack", "file_size": "123456",
             "time_updated": 1700000000, "tags": [{"tag": "Block"}, {"tag": "NoScripts"}],
             "preview_url": "https://images.steamusercontent.com/ugc/11/A/"},
            {"publishedfileid": "22", "result": 9}
        ]}});
        let out = parse_response(&value, &[11, 22, 33]);
        match &out[&11] {
            Lookup::Found(d) => {
                assert_eq!(d.title.as_deref(), Some("Weapons Pack"));
                assert_eq!(d.size_bytes, Some(123_456));
                assert_eq!(d.tags, ["Block", "NoScripts"]);
                assert_eq!(
                    d.preview_url.as_deref(),
                    Some("https://images.steamusercontent.com/ugc/11/A/")
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(out[&22], Lookup::NotFound);
        assert!(matches!(out[&33], Lookup::Failed(_)));
    }

    #[test]
    fn cache_keeps_answers_but_not_failures() {
        let dir = std::env::temp_dir().join(format!("heimdall-l3-steam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cache = Cache::open(&dir);
        let mut results = BTreeMap::new();
        results.insert(
            11,
            Lookup::Found(WorkshopDetails {
                id: 11,
                title: Some("A".into()),
                ..Default::default()
            }),
        );
        results.insert(22, Lookup::NotFound);
        results.insert(33, Lookup::Failed("Steam not reached".into()));
        cache.store(&results).unwrap();
        let reopened = Cache::open(&dir);
        assert!(matches!(reopened.get(11), Some(Lookup::Found(_))));
        assert_eq!(reopened.get(22), Some(&Lookup::NotFound));
        assert_eq!(reopened.get(33), None);
        // A version 1 cache has no preview addresses: found items are
        // looked up again, so their thumbnails can be fetched.
        let t = now();
        std::fs::write(
            dir.join("workshop-details.json"),
            format!(
                r#"{{"schemaVersion":1,"items":{{"11":{{"found":true,"fetchedUnix":{t},"title":"A"}},"22":{{"found":false,"fetchedUnix":{t}}}}}}}"#
            ),
        )
        .unwrap();
        let old = Cache::open(&dir);
        assert_eq!(old.get(11), None);
        assert_eq!(old.get(22), Some(&Lookup::NotFound));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
