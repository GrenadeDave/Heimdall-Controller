//! Workshop thumbnails for the Mods page (L3-11).
//!
//! Steam's public `GetPublishedFileDetails` answer (see [`crate::app::steam`])
//! carries each item's `preview_url`. The image behind it is downloaded once
//! and kept on disk as `<cache>\thumbs\<workshop id>-<time_updated>.img`, so
//! it is fetched again only when the item's `time_updated` changes.
//!
//! What the Mods page shows, in order:
//! 1. the cached Workshop image (even an out-of-date one, until the new one
//!    has arrived);
//! 2. a thumb image in the local mod folder (`thumb.png` etc., read by the
//!    folder scan);
//! 3. the generic tile (the mod's initial on a colour).
//!
//! Everything here runs on a worker thread. A missing, refused or broken
//! image is skipped and never holds up the list.

use crate::app::steam::Lookup;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Thumbnail edge in pixels (the tiles are 44 px; 64 keeps them sharp).
pub const SIZE: u32 = 64;
/// Largest preview image accepted (Workshop previews are under 1 MB).
pub const MAX_IMAGE: usize = 2 * 1024 * 1024;

/// Hosts Steam serves Workshop preview images from. Anything else in a
/// `preview_url` is not fetched.
const HOSTS: &[&str] = &[
    "images.steamusercontent.com",
    "steamuserimages-a.akamaihd.net",
    "shared.steamstatic.com",
    "shared.akamai.steamstatic.com",
    "shared.cloudflare.steamstatic.com",
    "shared.fastly.steamstatic.com",
];

/// `https://<steam image host>/<path>` → (host, path); `None` for any other
/// scheme, host, port, user info or a path with spaces or control characters.
pub fn split_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host = host.to_ascii_lowercase();
    let known = HOSTS.contains(&host.as_str()) || host.ends_with(".steamusercontent.com");
    if !known
        || host.contains([':', '@'])
        || path.len() > 2048
        || path
            .chars()
            .any(|c| c.is_control() || c == ' ' || c == '\\')
    {
        return None;
    }
    Some((host, path.to_string()))
}

/// PNG, JPEG or GIF (what GDI+ decodes and Steam serves).
pub fn is_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xff, 0xd8, 0xff])
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cached {
    pub path: PathBuf,
    /// The Workshop `time_updated` the image was downloaded for (0: unknown).
    pub updated: u64,
}

fn parse_name(name: &str) -> Option<(u64, u64)> {
    let stem = name.strip_suffix(".img")?;
    let (id, updated) = stem.split_once('-')?;
    Some((id.parse().ok()?, updated.parse().ok()?))
}

/// The cached images in `dir`, one per Workshop ID (the newest stamp).
pub fn index(dir: &Path) -> BTreeMap<u64, Cached> {
    let mut out: BTreeMap<u64, Cached> = BTreeMap::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some((id, updated)) = name.to_str().and_then(parse_name) else {
            continue;
        };
        if out.get(&id).is_none_or(|c| c.updated < updated) {
            out.insert(
                id,
                Cached {
                    path: entry.path(),
                    updated,
                },
            );
        }
    }
    out
}

/// Writes an image for `id` (temporary file, then rename) and removes the
/// item's older images.
pub fn store(dir: &Path, id: u64, updated: u64, bytes: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{id}-{updated}.img"));
    let partial = dir.join(format!("{id}-{updated}.part"));
    std::fs::write(&partial, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&partial, &path).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        e.to_string()
    })?;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if let Some((other, stamp)) = entry.file_name().to_str().and_then(parse_name)
            && other == id
            && stamp != updated
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(path)
}

/// Where the images come from; swapped out in tests (no network there).
pub struct Sources<'a> {
    /// Workshop details for these IDs (Steam, through its 24 h cache).
    pub details: &'a dyn Fn(&[u64]) -> BTreeMap<u64, Lookup>,
    /// Downloads one preview image.
    pub get: &'a dyn Fn(&str) -> Result<Vec<u8>, String>,
    /// Decodes an image file into SIZE×SIZE ARGB pixels.
    pub decode: &'a dyn Fn(&Path) -> Option<Vec<u32>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// Shown from the disk cache.
    pub cached: usize,
    /// Downloaded because there was none, or `time_updated` changed.
    pub downloaded: usize,
    /// Items with a preview that could not be downloaded or decoded.
    pub failed: usize,
}

/// Finds a thumbnail for each of `ids`, calling `show` as soon as one is
/// ready: cached images first (no network needed), then downloads for
/// those with none or an out-of-date one.
pub fn refresh(
    ids: &[u64],
    cache_dir: &Path,
    from: &Sources,
    show: &mut dyn FnMut(u64, Vec<u32>),
) -> Report {
    let dir = cache_dir.join("thumbs");
    let have = index(&dir);
    let mut report = Report::default();
    for id in ids {
        if let Some(c) = have.get(id)
            && let Some(pixels) = (from.decode)(&c.path)
        {
            show(*id, pixels);
            report.cached += 1;
        }
    }
    if ids.is_empty() {
        return report;
    }
    let details = (from.details)(ids);
    for id in ids {
        let Some(Lookup::Found(d)) = details.get(id) else {
            continue;
        };
        let Some(url) = d.preview_url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let stamp = d.updated_unix.unwrap_or(0);
        if have.get(id).is_some_and(|c| c.updated == stamp) {
            continue;
        }
        let fetched = match split_url(url) {
            Some(_) => (from.get)(url),
            None => Err("not a Steam image address".into()),
        };
        let shown = fetched
            .ok()
            .filter(|b| b.len() <= MAX_IMAGE && is_image(b))
            .and_then(|b| store(&dir, *id, stamp, &b).ok())
            .and_then(|p| (from.decode)(&p));
        match shown {
            Some(pixels) => {
                show(*id, pixels);
                report.downloaded += 1;
            }
            None => report.failed += 1,
        }
    }
    report
}

/// Which pixels a tile shows: the Workshop image, else the local folder's
/// thumb, else none (the generic tile).
pub fn pick<'a>(workshop: Option<&'a Vec<u32>>, local: Option<&'a Vec<u32>>) -> Option<&'a [u32]> {
    let ok = |p: &&Vec<u32>| p.len() == (SIZE * SIZE) as usize;
    workshop.filter(ok).or(local.filter(ok)).map(Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::WorkshopDetails;
    use std::cell::RefCell;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("heimdall-l3-thumbs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn found(id: u64, url: &str, updated: u64) -> (u64, Lookup) {
        (
            id,
            Lookup::Found(WorkshopDetails {
                id,
                preview_url: Some(url.into()),
                updated_unix: Some(updated),
                ..Default::default()
            }),
        )
    }

    /// A decode that reads the file's first byte as the pixel colour.
    fn decode(p: &Path) -> Option<Vec<u32>> {
        let b = std::fs::read(p).ok()?;
        is_image(&b).then(|| vec![b.len() as u32; (SIZE * SIZE) as usize])
    }

    #[test]
    fn only_steam_image_hosts_over_https_are_fetched() {
        assert_eq!(
            split_url("https://images.steamusercontent.com/ugc/123/ABC/"),
            Some(("images.steamusercontent.com".into(), "/ugc/123/ABC/".into()))
        );
        assert!(split_url("https://steamuserimages-a.akamaihd.net/ugc/1/2/").is_some());
        for bad in [
            "http://images.steamusercontent.com/ugc/1/",
            "https://example.com/ugc/1/",
            "https://images.steamusercontent.com.evil.net/x",
            "https://user@images.steamusercontent.com/x",
            "https://images.steamusercontent.com:8443/x",
            "https://images.steamusercontent.com/a b",
            "file:///C:/x.png",
            "",
        ] {
            assert!(split_url(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_cache_keeps_one_image_per_item_and_its_stamp() {
        let dir = temp("store");
        store(&dir, 11, 100, PNG).unwrap();
        store(&dir, 11, 200, PNG).unwrap();
        store(&dir, 22, 0, PNG).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let idx = index(&dir);
        assert_eq!(idx.len(), 2);
        assert_eq!(idx[&11].updated, 200);
        assert!(!dir.join("11-100.img").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn with_no_network_cached_images_still_show_and_nothing_blocks() {
        let dir = temp("offline");
        store(&dir.join("thumbs"), 11, 100, PNG).unwrap();
        let calls = RefCell::new(0);
        let from = Sources {
            details: &|ids| {
                ids.iter()
                    .map(|id| (*id, Lookup::Failed("Steam not reached".into())))
                    .collect()
            },
            get: &|_| {
                *calls.borrow_mut() += 1;
                Err("Steam not reached".into())
            },
            decode: &decode,
        };
        let mut shown = Vec::new();
        let r = refresh(&[11, 22], &dir, &from, &mut |id, _| shown.push(id));
        assert_eq!(shown, [11]);
        assert_eq!(
            r,
            Report {
                cached: 1,
                downloaded: 0,
                failed: 0
            }
        );
        assert_eq!(*calls.borrow(), 0, "no image download without details");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn images_download_once_and_again_only_when_the_item_changes() {
        let dir = temp("refresh");
        let url = "https://images.steamusercontent.com/ugc/1/";
        let updated = RefCell::new(100u64);
        let gets = RefCell::new(0);
        let details = |ids: &[u64]| -> BTreeMap<u64, Lookup> {
            ids.iter()
                .map(|id| found(*id, url, *updated.borrow()))
                .collect()
        };
        let get = |_: &str| -> Result<Vec<u8>, String> {
            *gets.borrow_mut() += 1;
            Ok(PNG.to_vec())
        };
        let from = Sources {
            details: &details,
            get: &get,
            decode: &decode,
        };
        let r = refresh(&[11], &dir, &from, &mut |_, _| {});
        assert_eq!((r.cached, r.downloaded), (0, 1));
        // Next launch: from the cache, no download.
        let r = refresh(&[11], &dir, &from, &mut |_, _| {});
        assert_eq!((r.cached, r.downloaded, *gets.borrow()), (1, 0, 1));
        // The mod was updated on the Workshop: the old image shows first,
        // then the new one replaces it.
        *updated.borrow_mut() = 200;
        let mut shown = 0;
        let r = refresh(&[11], &dir, &from, &mut |_, _| shown += 1);
        assert_eq!(
            (r.cached, r.downloaded, shown, *gets.borrow()),
            (1, 1, 2, 2)
        );
        assert_eq!(index(&dir.join("thumbs"))[&11].updated, 200);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_answers_are_skipped_and_keep_the_old_image() {
        let dir = temp("bad");
        store(&dir.join("thumbs"), 11, 100, PNG).unwrap();
        let details = |ids: &[u64]| -> BTreeMap<u64, Lookup> {
            ids.iter()
                .map(|id| match id {
                    11 => found(11, "https://images.steamusercontent.com/ugc/new/", 200),
                    22 => found(22, "https://example.com/tracker.png", 1),
                    _ => found(*id, "https://images.steamusercontent.com/ugc/x/", 1),
                })
                .collect()
        };
        let gets = RefCell::new(Vec::new());
        let get = |u: &str| -> Result<Vec<u8>, String> {
            gets.borrow_mut().push(u.to_string());
            Ok(b"<html>not an image</html>".to_vec())
        };
        let from = Sources {
            details: &details,
            get: &get,
            decode: &decode,
        };
        let r = refresh(&[11, 22, 33], &dir, &from, &mut |_, _| {});
        assert_eq!(
            r,
            Report {
                cached: 1,
                downloaded: 0,
                failed: 3
            }
        );
        assert!(!gets.borrow().iter().any(|u| u.contains("example.com")));
        assert_eq!(index(&dir.join("thumbs"))[&11].updated, 100);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tiles_prefer_the_workshop_image_then_the_local_thumb() {
        let w = vec![1u32; (SIZE * SIZE) as usize];
        let l = vec![2u32; (SIZE * SIZE) as usize];
        let short = vec![3u32; 4];
        assert_eq!(pick(Some(&w), Some(&l)).unwrap()[0], 1);
        assert_eq!(pick(None, Some(&l)).unwrap()[0], 2);
        assert_eq!(pick(Some(&short), Some(&l)).unwrap()[0], 2);
        assert!(pick(None, None).is_none());
    }

    #[test]
    fn wide_and_tall_previews_fit_the_tile_without_stretching() {
        use crate::terrain::fit;
        assert_eq!(fit(1920, 1080, SIZE), (64, 36));
        assert_eq!(fit(512, 512, SIZE), (64, 64));
        assert_eq!(fit(300, 900, SIZE), (21, 64));
        assert_eq!(fit(5000, 1, SIZE), (64, 1));
        assert_eq!(fit(0, 0, SIZE), (64, 64));
    }
}
