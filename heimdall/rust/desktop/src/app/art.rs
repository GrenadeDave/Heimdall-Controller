//! Starfield and illustrative planet bitmaps for the Slint operator app.
//! Folded from `desktop-spike-model` (L3-01). Pure Rust, no toolkit types.

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Opaque RGBA starfield: navy vertical gradient, two soft nebula clouds, and
/// stars whose density is independent of the bitmap size.
pub fn starfield_rgba(width: u32, height: u32, seed: u64) -> Vec<u8> {
    let (w, h) = (width.max(1) as usize, height.max(1) as usize);
    let mut px = vec![[0f32; 3]; w * h];
    let clouds = [
        (0.30f32, 0.62f32, 0.42f32, [0.05f32, 0.14, 0.22]),
        (0.78, 0.30, 0.34, [0.04, 0.09, 0.18]),
    ];
    for y in 0..h {
        let fy = y as f32 / h as f32;
        let base = [0.012 + 0.012 * fy, 0.028 + 0.020 * fy, 0.050 + 0.030 * fy];
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let mut c = base;
            for (cx, cy, r, col) in clouds {
                let d = ((fx - cx).powi(2) * 1.6 + (fy - cy).powi(2)) / (r * r);
                let k = (-d * 2.2).exp() * 0.55;
                for i in 0..3 {
                    c[i] += col[i] * k;
                }
            }
            px[y * w + x] = c;
        }
    }
    let mut rng = Rng(seed | 1);
    let count = (w * h) / 900;
    for _ in 0..count {
        let x = rng.next() * w as f32;
        let y = rng.next() * h as f32;
        let b = rng.next().powf(3.0);
        let size = 0.6 + b * 1.4;
        let tint = rng.next();
        let col = [0.75 + tint * 0.25, 0.85 + tint * 0.1, 1.0];
        let intensity = 0.25 + b * 0.75;
        let r = size.ceil() as i32 + 1;
        for dy in -r..=r {
            for dx in -r..=r {
                let xi = x as i32 + dx;
                let yi = y as i32 + dy;
                if xi < 0 || yi < 0 || xi >= w as i32 || yi >= h as i32 {
                    continue;
                }
                let d2 = (xi as f32 + 0.5 - x).powi(2) + (yi as f32 + 0.5 - y).powi(2);
                let k = (-d2 / (size * size * 0.5)).exp() * intensity;
                let p = &mut px[yi as usize * w + xi as usize];
                for i in 0..3 {
                    p[i] += col[i] * k;
                }
            }
        }
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for p in px {
        for c in p {
            out.push((c.clamp(0.0, 1.0) * 255.0) as u8);
        }
        out.push(255);
    }
    out
}

fn hash2(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(374_761_393)
        ^ (y as u32).wrapping_mul(668_265_263)
        ^ seed.wrapping_mul(2_246_822_519);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    (h ^ (h >> 16)) as f32 / u32::MAX as f32
}

fn noise(x: f32, y: f32, seed: u32) -> f32 {
    let (xi, yi) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - xi as f32, y - yi as f32);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let a = hash2(xi, yi, seed);
    let b = hash2(xi + 1, yi, seed);
    let c = hash2(xi, yi + 1, seed);
    let d = hash2(xi + 1, yi + 1, seed);
    a + (b - a) * sx + (c - a) * sy + (a - b - c + d) * sx * sy
}

fn fbm(x: f32, y: f32, seed: u32) -> f32 {
    let (mut sum, mut amp, mut freq) = (0.0, 0.5, 1.0);
    for octave in 0..5 {
        sum += noise(x * freq, y * freq, seed + octave) * amp;
        amp *= 0.5;
        freq *= 2.0;
    }
    sum
}

/// Unpremultiplied RGBA earth-like planet with lit limb and atmosphere rim.
/// Labelled "illustrative" in both spikes; it is not a terrain-derived preview.
pub fn planet_rgba(size: u32, seed: u32) -> Vec<u8> {
    let n = size.max(8) as usize;
    let mut out = vec![0u8; n * n * 4];
    let light = {
        let l = [-0.55f32, -0.45, 0.70];
        let m = (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
        [l[0] / m, l[1] / m, l[2] / m]
    };
    let c = n as f32 / 2.0;
    let r = c * 0.86;
    for y in 0..n {
        for x in 0..n {
            let dx = (x as f32 + 0.5 - c) / r;
            let dy = (y as f32 + 0.5 - c) / r;
            let d2 = dx * dx + dy * dy;
            let i = (y * n + x) * 4;
            if d2 <= 1.0 {
                let dz = (1.0 - d2).sqrt();
                let lambert = (dx * light[0] + dy * light[1] + dz * light[2]).max(0.0);
                let u = dx / (dz + 0.6) * 2.2 + 3.0;
                let v = dy / (dz + 0.6) * 2.2 + 3.0;
                let land = fbm(u, v, seed);
                let cloud = fbm(u * 1.7 + 9.0, v * 2.6, seed + 77);
                let mut col = if land > 0.53 {
                    let t = ((land - 0.53) * 4.0).min(1.0);
                    [0.20 + 0.25 * t, 0.42 - 0.08 * t, 0.20 + 0.02 * t]
                } else {
                    let t = land / 0.53;
                    [0.03 + 0.05 * t, 0.16 + 0.18 * t, 0.38 + 0.22 * t]
                };
                let cl = ((cloud - 0.55) * 3.5).clamp(0.0, 0.85);
                for k in col.iter_mut() {
                    *k = *k * (1.0 - cl) + 0.92 * cl;
                }
                let shade = 0.08 + 1.05 * lambert;
                let rim = (1.0 - dz).powf(3.0) * 0.6;
                let rgb = [
                    col[0] * shade + 0.25 * rim,
                    col[1] * shade + 0.55 * rim,
                    col[2] * shade + 0.95 * rim,
                ];
                let edge = ((1.0 - d2.sqrt()) * r).clamp(0.0, 1.0);
                for k in 0..3 {
                    out[i + k] = (rgb[k].clamp(0.0, 1.0) * 255.0) as u8;
                }
                out[i + 3] = (edge * 255.0) as u8;
            } else {
                // Atmosphere halo outside the disc.
                let d = d2.sqrt();
                let glow = (1.0 - (d - 1.0) / 0.14).clamp(0.0, 1.0).powf(2.0) * 0.55;
                let lit = (dx * light[0] + dy * light[1]).max(0.0) * 0.6 + 0.4;
                out[i] = (0.35 * 255.0) as u8;
                out[i + 1] = (0.70 * 255.0) as u8;
                out[i + 2] = 255;
                out[i + 3] = (glow * lit * 255.0) as u8;
            }
        }
    }
    out
}
