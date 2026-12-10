//! 将封面缩小到固定网格后模糊和调色，为主背景与侧栏生成不同宽度的纹理。

use adw::prelude::*;
use gtk::{gdk, glib};

const BLUR_SIZE: usize = 32;
const DRAWER_COLS: usize = 10;
const BLUR_RADIUS: isize = 5;
const BLUR_PASSES: usize = 3;

#[derive(Clone)]
pub(super) struct BlurredCover {
    pixels: Vec<[f32; 3]>,
}

impl BlurredCover {
    pub fn from_texture(texture: &gdk::Texture) -> Option<Self> {
        let width = usize::try_from(texture.width()).ok()?;
        let height = usize::try_from(texture.height()).ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        let stride = width.checked_mul(4)?;
        let len = stride.checked_mul(height)?;
        let mut buf = vec![0_u8; len];
        texture.download(&mut buf, stride);
        Self::from_argb(width, height, &buf)
    }

    fn from_argb(width: usize, height: usize, pixels: &[u8]) -> Option<Self> {
        if width == 0 || height == 0 || pixels.len() < width * height * 4 {
            return None;
        }

        let mut grid = vec![[0.0_f32; 3]; BLUR_SIZE * BLUR_SIZE];
        let mut counts = vec![0_u32; BLUR_SIZE * BLUR_SIZE];
        let mut global_sum = [0.0_f64; 3];
        let mut global_count = 0_u64;

        for dy in 0..BLUR_SIZE {
            let y0 = dy * height / BLUR_SIZE;
            let y1 = ((dy + 1) * height / BLUR_SIZE).max(y0 + 1).min(height);
            for dx in 0..BLUR_SIZE {
                let x0 = dx * width / BLUR_SIZE;
                let x1 = ((dx + 1) * width / BLUR_SIZE).max(x0 + 1).min(width);
                let mut sum = [0.0_f32; 3];
                let mut count = 0_u32;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let idx = (y * width + x) * 4;
                        let px = u32::from_ne_bytes([
                            pixels[idx],
                            pixels[idx + 1],
                            pixels[idx + 2],
                            pixels[idx + 3],
                        ]);
                        let a = ((px >> 24) & 0xff) as f32;
                        if a < 16.0 {
                            continue;
                        }
                        // 纹理通道已经乘过透明度，求平均前还原颜色，避免半透明边缘使背景变暗。
                        let scale = if a < 255.0 { 255.0 / a } else { 1.0 };
                        let r = (((px >> 16) & 0xff) as f32 * scale / 255.0).clamp(0.0, 1.0);
                        let g = (((px >> 8) & 0xff) as f32 * scale / 255.0).clamp(0.0, 1.0);
                        let b = ((px & 0xff) as f32 * scale / 255.0).clamp(0.0, 1.0);
                        sum[0] += r;
                        sum[1] += g;
                        sum[2] += b;
                        count += 1;
                    }
                }
                let cell = dy * BLUR_SIZE + dx;
                if count > 0 {
                    let inv = 1.0 / count as f32;
                    let mean = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
                    grid[cell] = mean;
                    counts[cell] = count;
                    global_sum[0] += f64::from(mean[0]);
                    global_sum[1] += f64::from(mean[1]);
                    global_sum[2] += f64::from(mean[2]);
                    global_count += 1;
                }
            }
        }

        if global_count == 0 {
            return None;
        }
        let fallback = [
            (global_sum[0] / global_count as f64) as f32,
            (global_sum[1] / global_count as f64) as f32,
            (global_sum[2] / global_count as f64) as f32,
        ];
        for (cell, count) in counts.iter().enumerate() {
            if *count == 0 {
                grid[cell] = fallback;
            }
        }

        let mut temp = vec![[0.0_f32; 3]; BLUR_SIZE * BLUR_SIZE];
        let diameter = (BLUR_RADIUS * 2 + 1) as f32;
        let max_idx = BLUR_SIZE as isize - 1;

        for _ in 0..BLUR_PASSES {
            for y in 0..BLUR_SIZE {
                for x in 0..BLUR_SIZE {
                    let mut sum = [0.0_f32; 3];
                    for k in -BLUR_RADIUS..=BLUR_RADIUS {
                        let sx = (x as isize + k).clamp(0, max_idx) as usize;
                        let c = grid[y * BLUR_SIZE + sx];
                        sum[0] += c[0];
                        sum[1] += c[1];
                        sum[2] += c[2];
                    }
                    temp[y * BLUR_SIZE + x] =
                        [sum[0] / diameter, sum[1] / diameter, sum[2] / diameter];
                }
            }
            for y in 0..BLUR_SIZE {
                for x in 0..BLUR_SIZE {
                    let mut sum = [0.0_f32; 3];
                    for k in -BLUR_RADIUS..=BLUR_RADIUS {
                        let sy = (y as isize + k).clamp(0, max_idx) as usize;
                        let c = temp[sy * BLUR_SIZE + x];
                        sum[0] += c[0];
                        sum[1] += c[1];
                        sum[2] += c[2];
                    }
                    grid[y * BLUR_SIZE + x] =
                        [sum[0] / diameter, sum[1] / diameter, sum[2] / diameter];
                }
            }
        }

        Some(Self { pixels: grid })
    }

    fn to_rgba_region(&self, dark: bool, cols: usize) -> Vec<u8> {
        let cols = cols.min(BLUR_SIZE);
        let mut bytes = Vec::with_capacity(BLUR_SIZE * cols * 4);
        for y in 0..BLUR_SIZE {
            for x in 0..cols {
                let [r, g, b] = self.pixels[y * BLUR_SIZE + x];
                let (h, s, l) = rgb_to_hsl(f64::from(r), f64::from(g), f64::from(b));
                let [mr, mg, mb] = if dark {
                    let s = if s > 0.04 {
                        (s * 1.18).clamp(0.0, 0.90)
                    } else {
                        s
                    };
                    let l = l.min(0.45);
                    let [cr, cg, cb] = hsl_to_rgb(h, s, l);
                    [
                        0.44 * cr + 0.56 * 0.13,
                        0.44 * cg + 0.56 * 0.13,
                        0.44 * cb + 0.56 * 0.15,
                    ]
                } else {
                    let s = if s > 0.04 {
                        (s * 1.15).clamp(0.0, 0.90)
                    } else {
                        s
                    };
                    let l = l.max(0.30);
                    let [cr, cg, cb] = hsl_to_rgb(h, s, l);
                    [
                        0.36 * cr + 0.64 * 0.96,
                        0.36 * cg + 0.64 * 0.96,
                        0.36 * cb + 0.64 * 0.965,
                    ]
                };
                bytes.push((mr * 255.0).round().clamp(0.0, 255.0) as u8);
                bytes.push((mg * 255.0).round().clamp(0.0, 255.0) as u8);
                bytes.push((mb * 255.0).round().clamp(0.0, 255.0) as u8);
                bytes.push(255);
            }
        }
        bytes
    }

    pub fn to_texture(&self, dark: bool) -> gdk::MemoryTexture {
        let bytes = self.to_rgba_region(dark, BLUR_SIZE);
        gdk::MemoryTexture::new(
            BLUR_SIZE as i32,
            BLUR_SIZE as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(bytes),
            BLUR_SIZE * 4,
        )
    }

    pub fn to_drawer_texture(&self, dark: bool) -> gdk::MemoryTexture {
        let bytes = self.to_rgba_region(dark, DRAWER_COLS);
        gdk::MemoryTexture::new(
            DRAWER_COLS as i32,
            BLUR_SIZE as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(bytes),
            DRAWER_COLS * 4,
        )
    }
}

fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [f64; 3] {
    if s < 1e-6 {
        return [l, l, l];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |t: f64| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [
        hue_to_rgb(h + 1.0 / 3.0).clamp(0.0, 1.0),
        hue_to_rgb(h).clamp(0.0, 1.0),
        hue_to_rgb(h - 1.0 / 3.0).clamp(0.0, 1.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_argb(
        width: usize,
        height: usize,
        mut color_at: impl FnMut(usize, usize) -> (u8, u8, u8, u8),
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                let (a, r, g, b) = color_at(x, y);
                let px = (u32::from(a) << 24)
                    | (u32::from(r) << 16)
                    | (u32::from(g) << 8)
                    | u32::from(b);
                out.extend_from_slice(&px.to_ne_bytes());
            }
        }
        out
    }

    #[test]
    fn blurs_regions_smoothly_and_tone_maps_light_and_dark() {
        let pixels = make_argb(40, 40, |x, y| {
            if y < 20 && x < 20 {
                (255, 220, 45, 45)
            } else if y < 20 {
                (255, 45, 110, 220)
            } else {
                (255, 220, 175, 55)
            }
        });
        let blurred = BlurredCover::from_argb(40, 40, &pixels).expect("blurred cover");
        assert_eq!(blurred.pixels.len(), BLUR_SIZE * BLUR_SIZE);

        let top_left = blurred.pixels[2 * BLUR_SIZE + 2];
        let top_right = blurred.pixels[2 * BLUR_SIZE + (BLUR_SIZE - 3)];
        let bottom = blurred.pixels[(BLUR_SIZE - 3) * BLUR_SIZE + (BLUR_SIZE / 2)];
        assert!(top_left[0] > top_left[2]);
        assert!(top_right[2] > top_right[0]);
        assert!(bottom[0] > bottom[2]);

        let light = blurred.to_rgba_region(false, BLUR_SIZE);
        let dark = blurred.to_rgba_region(true, BLUR_SIZE);
        let drawer = blurred.to_rgba_region(false, DRAWER_COLS);
        assert_eq!(light.len(), BLUR_SIZE * BLUR_SIZE * 4);
        assert_eq!(dark.len(), BLUR_SIZE * BLUR_SIZE * 4);
        assert_eq!(drawer.len(), BLUR_SIZE * DRAWER_COLS * 4);
        assert_eq!(drawer[3], 255);
        // 浅色模式保持明亮，深色模式压低亮度。
        assert!(light[0] > 140 && light[3] == 255);
        assert!(dark[0] < 130 && dark[3] == 255);
    }

    #[test]
    fn skips_fully_transparent_images() {
        let transparent = make_argb(16, 16, |_, _| (0, 255, 0, 0));
        assert!(BlurredCover::from_argb(16, 16, &transparent).is_none());
    }
}
