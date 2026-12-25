//! Compares the cover of a local album with the covers of the releases found online.
//! Nothing is sent anywhere: the online covers are downloaded small and compared on this computer.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use image::imageops::FilterType;
use serde::Deserialize;

use crate::commands::http::shared_http_client;
use crate::commands::library::read_cover_bytes;

const SIDE: usize = 24;
const MAX_BYTES: usize = 12 * 1024 * 1024;
const AT_ONCE: usize = 6;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalCover {
    pub file_path: String,
    pub data_url: String,
    pub url: String,
}

/// A cover reduced to a few numbers, with three sizes of margin cut off because scans differ.
#[derive(Debug, Clone)]
struct Look {
    crops: Vec<[f32; SIDE * SIDE * 3]>,
    /// Too plain to recognise, like a grey placeholder.
    plain: bool,
}

fn look_at(bytes: &[u8]) -> Option<Look> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    let (w, h) = (picture.width(), picture.height());
    if w < 32 || h < 32 || w > h * 2 || h > w * 2 {
        return None;
    }
    let small = picture.resize_exact(240, 240, FilterType::Triangle).to_rgb8();
    let crops: Vec<[f32; SIDE * SIDE * 3]> = [0u32, 6, 12]
        .iter()
        .map(|&margin| {
            let view = image::imageops::crop_imm(&small, margin, margin, 240 - 2 * margin, 240 - 2 * margin).to_image();
            let tiny = image::imageops::resize(&view, SIDE as u32, SIDE as u32, FilterType::Triangle);
            let mut out = [0f32; SIDE * SIDE * 3];
            out.iter_mut().zip(tiny.as_raw()).for_each(|(o, v)| *o = *v as f32);
            out
        })
        .collect();
    let light = brightness(&crops[0]);
    let mean = light.iter().sum::<f32>() / light.len() as f32;
    let spread = (light.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / light.len() as f32).sqrt();
    Some(Look { crops, plain: spread < 10.0 })
}

fn brightness(rgb: &[f32; SIDE * SIDE * 3]) -> Vec<f32> {
    rgb.chunks(3).map(|p| 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]).collect()
}

fn correlation(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len() as f32;
    let (ma, mb) = (a.iter().sum::<f32>() / n, b.iter().sum::<f32>() / n);
    let (mut ab, mut aa, mut bb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        ab += (x - ma) * (y - mb);
        aa += (x - ma).powi(2);
        bb += (y - mb).powi(2);
    }
    if aa <= 0.0 || bb <= 0.0 { 0.0 } else { ab / (aa * bb).sqrt() }
}

/// From 0 to 1; the same picture in another size or compression is close to 1.
fn likeness(a: &Look, b: &Look) -> f32 {
    let mut best = 0f32;
    for (i, x) in a.crops.iter().enumerate() {
        for (j, y) in b.crops.iter().enumerate() {
            if i == 0 || j == 0 {
                best = best.max(correlation(&brightness(x), &brightness(y)));
            }
        }
    }
    best
}

fn same_picture(a: &Look, b: &Look) -> bool {
    !a.plain && !b.plain && likeness(a, b) >= SAME
}

/// Real pairs of the same cover score 0.93 and more, different covers less than 0.70.
const SAME: f32 = 0.88;

/// Covers looked at since the program started.
static SEEN: LazyLock<Mutex<HashMap<String, Option<Arc<Look>>>>> = LazyLock::new(Default::default);

async fn online_look(url: String) -> Option<Arc<Look>> {
    if !url.starts_with("https://") {
        return None;
    }
    if let Some(known) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).get(&url).cloned() {
        return known;
    }
    let _online = crate::commands::net_activity::begin_for(&url);
    let reply = shared_http_client()
        .get(&url)
        .timeout(Duration::from_secs(15))
        .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
        .send()
        .await
        .ok()?;
    let missing = reply.status().as_u16() == 404;
    if !missing && !reply.status().is_success() {
        return None;
    }
    let look = if missing || reply.content_length().is_some_and(|n| n as usize > MAX_BYTES) {
        None
    } else {
        let bytes = reply.bytes().await.ok()?;
        tokio::task::spawn_blocking(move || look_at(&bytes)).await.ok().flatten().map(Arc::new)
    };
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() > 2000 {
        seen.clear();
    }
    seen.insert(url, look.clone());
    look
}

/// Tells for each address whether it shows the same picture as the local cover.
#[tauri::command]
pub async fn cover_match_compare(cover: LocalCover, urls: Vec<String>) -> Result<Vec<bool>, String> {
    let nothing = vec![false; urls.len()];
    let given = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_string());
    let Some(bytes) = read_cover_bytes(given(&cover.file_path).as_deref(), given(&cover.data_url).as_deref(), given(&cover.url).as_deref()).await? else {
        return Ok(nothing);
    };
    let Some(own) = tokio::task::spawn_blocking(move || look_at(&bytes)).await.ok().flatten().filter(|l| !l.plain) else {
        return Ok(nothing);
    };
    let slots = Arc::new(tokio::sync::Semaphore::new(AT_ONCE));
    let waiting: Vec<_> = urls
        .into_iter()
        .map(|url| {
            let slots = slots.clone();
            tokio::spawn(async move {
                let _slot = slots.acquire_owned().await.ok()?;
                online_look(url).await
            })
        })
        .collect();
    let mut same = Vec::with_capacity(waiting.len());
    for job in waiting {
        same.push(job.await.ok().flatten().is_some_and(|other| same_picture(&own, &other)));
    }
    Ok(same)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

    fn bytes(picture: &RgbImage, format: ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(picture.clone()).write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    /// A few coloured blocks, different for every seed.
    fn artwork(seed: u32, side: u32) -> RgbImage {
        let cell = side / 8;
        RgbImage::from_fn(side, side, |x, y| {
            let n = (x / cell * 31 + y / cell * 17 + 1).wrapping_mul(2654435761u32.wrapping_mul(seed)) >> 8;
            Rgb([n as u8, (n >> 8) as u8, (n >> 16) as u8])
        })
    }

    #[test]
    fn test_same_picture_in_another_size_and_format() {
        let big = look_at(&bytes(&artwork(7, 800), ImageFormat::Jpeg)).unwrap();
        let small = look_at(&bytes(&artwork(7, 200), ImageFormat::Png)).unwrap();
        let other = look_at(&bytes(&artwork(9, 200), ImageFormat::Png)).unwrap();
        assert!(same_picture(&big, &small));
        assert!(!same_picture(&big, &other));

        let cut = image::imageops::crop_imm(&artwork(7, 800), 20, 20, 760, 760).to_image();
        assert!(same_picture(&big, &look_at(&bytes(&cut, ImageFormat::Jpeg)).unwrap()), "a scan with less margin");
    }

    #[test]
    fn test_plain_pictures_prove_nothing() {
        let grey = look_at(&bytes(&RgbImage::from_pixel(300, 300, Rgb([128, 128, 128])), ImageFormat::Png)).unwrap();
        assert!(grey.plain && !same_picture(&grey, &grey));
        assert!(look_at(b"not a picture").is_none());
        assert!(look_at(&bytes(&RgbImage::new(16, 16), ImageFormat::Png)).is_none());
    }

    /// Covers of albums whose release is known, against the Cover Art Archive.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs the internet and a list of covers"]
    async fn test_cover_live() {
        let list: Vec<(String, String, String)> = serde_json::from_str(&std::fs::read_to_string(std::env::var("COVER_FILES").unwrap()).unwrap()).unwrap();
        let slots = Arc::new(tokio::sync::Semaphore::new(AT_ONCE));
        let jobs: Vec<_> = list.into_iter().map(|(title, path, url)| {
            let slots = slots.clone();
            tokio::spawn(async move {
                let _slot = slots.acquire_owned().await;
                let own = std::fs::read(&path).ok().and_then(|b| look_at(&b));
                (title, own, online_look(url).await, path)
            })
        }).collect();
        let mut all = Vec::new();
        for job in jobs {
            if let (title, Some(own), Some(online), path) = job.await.unwrap() {
                all.push((title, own, online, path));
            }
        }
        let mut pairs: Vec<_> = all.iter().map(|(t, a, b, p)| (likeness(a, b), a.plain || b.plain, t, p)).collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        for p in &pairs {
            println!("{:.3} {} {} {}", p.0, if p.1 { "plain" } else { "" }, p.2, p.3);
        }
        let mut cross = Vec::new();
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate().filter(|(j, _)| *j != i) {
                cross.push((likeness(&a.1, &b.2), &a.0, &all[j].0));
            }
        }
        cross.sort_by(|a, b| b.0.total_cmp(&a.0));
        println!("-- {} different pairs, most alike first", cross.len());
        for c in cross.iter().take(25) {
            println!("{:.3} {} <> {}", c.0, c.1, c.2);
        }
    }
}
