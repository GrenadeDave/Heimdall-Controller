use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{Mutex, OnceLock},
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipBitmapGetPixel, GdipCreateBitmapFromFile, GdipDisposeImage, GdipGetImageHeight,
    GdipGetImageThumbnail, GdipGetImageWidth, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput,
    GpBitmap,
};

const FACE: usize = 64;
pub const SIDE: usize = 144;

type PreviewKey = (PathBuf, String, i64);
type PreviewCache = Mutex<HashMap<PreviewKey, Vec<u32>>>;

fn preview_cache() -> &'static PreviewCache {
    static CACHE: OnceLock<PreviewCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Loads a square preview for setup mod cards. The caller owns the pixels and
/// can draw them with GDI+ without keeping the source file open.
pub fn thumbnail(path: &Path, size: u32) -> Option<Vec<u32>> {
    let size = size.clamp(16, 128);
    if std::fs::metadata(path).ok()?.len() > 4 * 1024 * 1024 {
        return None;
    }
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        ..Default::default()
    };
    let mut token = 0;
    if unsafe { GdiplusStartup(&mut token, &input, null_mut()) } != 0 {
        return None;
    }
    let result = unsafe {
        let mut original = null_mut();
        if GdipCreateBitmapFromFile(wide.as_ptr(), &mut original) != 0 {
            None
        } else {
            // Fit inside the square, keeping the aspect ratio (Workshop
            // previews are often wide); the rest stays transparent.
            let (mut w, mut h) = (0u32, 0u32);
            GdipGetImageWidth(original.cast(), &mut w);
            GdipGetImageHeight(original.cast(), &mut h);
            let (tw, th) = fit(w, h, size);
            let mut thumb = null_mut();
            let result = GdipGetImageThumbnail(original.cast(), tw, th, &mut thumb, 0, null_mut());
            GdipDisposeImage(original.cast());
            if result != 0 {
                None
            } else {
                let (left, top) = ((size - tw) / 2, (size - th) / 2);
                let mut pixels = vec![0u32; (size * size) as usize];
                for y in 0..th {
                    for x in 0..tw {
                        let mut pixel = 0;
                        GdipBitmapGetPixel(
                            thumb.cast::<GpBitmap>(),
                            x as i32,
                            y as i32,
                            &mut pixel,
                        );
                        pixels[((top + y) * size + left + x) as usize] = pixel;
                    }
                }
                GdipDisposeImage(thumb);
                Some(pixels)
            }
        }
    };
    unsafe { GdiplusShutdown(token) };
    result
}

/// The size of a `w`×`h` image scaled to fit a `size` square (at least 1 px).
pub fn fit(w: u32, h: u32, size: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (size, size);
    }
    let scale = |a: u32, b: u32| ((a as u64 * size as u64) / b as u64).clamp(1, size as u64) as u32;
    if w >= h {
        (size, scale(h, w))
    } else {
        (scale(w, h), size)
    }
}

/// Reads the local front face as an approximation of the visible hemisphere.
/// Use the reduced material map as a palette hint for this preview.
pub fn preview(root: &Path, definition: &str, seed: i64) -> Option<Vec<u32>> {
    if definition.is_empty()
        || definition.len() > 128
        || !definition
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let cache_key = (root.to_path_buf(), definition.to_owned(), seed);
    if let Some(pixels) = preview_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&cache_key).cloned())
    {
        return Some(pixels);
    }
    let folder = root.join("Data").join("PlanetDataFiles").join(definition);
    let root = root.canonicalize().ok()?;
    let folder = folder.canonicalize().ok()?;
    if !folder.starts_with(root) {
        return None;
    }
    let mut token = 0;
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        ..Default::default()
    };
    if unsafe { GdiplusStartup(&mut token, &input, null_mut()) } != 0 {
        return None;
    }
    let height = face(&folder, "front.png");
    let materials = face(&folder, "front_mat.png");
    unsafe {
        GdiplusShutdown(token);
    }
    let height = height?;
    let pixels = shade(&height, materials.as_deref(), definition, seed);
    if let Ok(mut cache) = preview_cache().lock() {
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(cache_key, pixels.clone());
    }
    Some(pixels)
}

fn face(folder: &Path, name: &str) -> Option<Vec<u8>> {
    let path = folder.join(name).canonicalize().ok()?;
    if !path.starts_with(folder) || std::fs::metadata(&path).ok()?.len() > 32 * 1024 * 1024 {
        return None;
    }
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let mut original = null_mut();
        if GdipCreateBitmapFromFile(path.as_ptr(), &mut original) != 0 {
            return None;
        }
        let (mut width, mut height) = (0, 0);
        if GdipGetImageWidth(original.cast(), &mut width) != 0
            || GdipGetImageHeight(original.cast(), &mut height) != 0
            || width > 4096
            || height > 4096
        {
            GdipDisposeImage(original.cast());
            return None;
        }
        let mut thumb = null_mut();
        let result = GdipGetImageThumbnail(
            original.cast(),
            FACE as u32,
            FACE as u32,
            &mut thumb,
            0,
            null_mut(),
        );
        GdipDisposeImage(original.cast());
        if result != 0 {
            return None;
        }
        let mut pixels = Vec::with_capacity(FACE * FACE);
        for y in 0..FACE {
            for x in 0..FACE {
                let mut pixel = 0;
                GdipBitmapGetPixel(thumb.cast::<GpBitmap>(), x as i32, y as i32, &mut pixel);
                pixels.push((pixel >> 16) as u8);
            }
        }
        GdipDisposeImage(thumb);
        Some(pixels)
    }
}

fn shade(heights: &[u8], materials: Option<&[u8]>, definition: &str, seed: i64) -> Vec<u32> {
    let palette = match definition.to_ascii_lowercase().as_str() {
        "mars" => ([155., 76., 44.], [213., 145., 94.]),
        "europa" | "triton" | "moon" | "titan" => ([92., 115., 129.], [201., 211., 214.]),
        _ => ([35., 83., 110.], [128., 157., 111.]),
    };
    let turn = seed.rem_euclid(1009) as f64 * 0.0062;
    let (sin, cos) = turn.sin_cos();
    let uv = |n: f64| {
        ((0.5 + n * 0.49) * (FACE - 1) as f64)
            .round()
            .clamp(1., 62.) as usize
    };
    (0..SIDE * SIDE)
        .map(|i| {
            let n = (SIDE - 1) as f64;
            let x = 2. * (i % SIDE) as f64 / n - 1.;
            let y = 2. * (i / SIDE) as f64 / n - 1.;
            let r = x * x + y * y;
            if r >= 1. {
                return 0;
            }
            let z = (1. - r).sqrt();
            // Rotate the visible face around the viewing axis using the placed seed.
            let u = uv(x * cos - y * sin);
            let v = uv(x * sin + y * cos);
            let k = v * FACE + u;
            let elevation = f64::from(heights[k]) / 255.;
            let relief = f64::from(heights[k - FACE]) - f64::from(heights[k + FACE]);
            let biome = materials.map_or(0., |face| f64::from(face[k] & 31) / 31.);
            let blend = (elevation * 0.77 + biome * 0.23).clamp(0., 1.);
            let light = 0.22 + 0.9 * (z * 0.72 - x * 0.57 - y * 0.32).max(0.);
            let channel = |c: usize| {
                ((palette.0[c] * (1. - blend) + palette.1[c] * blend + relief * 0.23) * light
                    + (1. - z).powi(3) * [7., 16., 22.][c])
                    .clamp(0., 255.) as u32
            };
            let alpha = ((1. - r) * 180. * 255.).min(255.) as u32;
            alpha << 24 | channel(0) << 16 | channel(1) << 8 | channel(2)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placed_seed_rotates_a_repeatable_texture_preview() {
        let map: Vec<_> = (0..FACE * FACE)
            .map(|i| ((i * 11 + i / FACE) % 251) as u8)
            .collect();
        let preview = shade(&map, None, "EarthLike", 42);
        assert_eq!(preview, shade(&map, None, "EarthLike", 42));
        assert_ne!(preview, shade(&map, None, "EarthLike", 43));
        assert_eq!(preview[0], 0);
    }
}
