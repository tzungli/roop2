//! Reduced copies of cover images.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// Folder for reduced copies of images that are not in one of rooPlayer's own folders.
static THUMBS_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

pub fn register_thumbs_dir(dir: PathBuf) {
    if let Ok(mut w) = THUMBS_DIR.write() {
        *w = Some(dir);
    }
}

pub(crate) fn thumbs_dir() -> Option<PathBuf> {
    THUMBS_DIR.read().ok().and_then(|d| d.clone())
}

/// Where the reduced copy of an image is kept. Never next to the image, unless that is one of
/// rooPlayer's own folders: music folders belong to the user.
fn thumbnail_path(image: &Path, size: u32, app_dirs: &[PathBuf], thumbs_dir: Option<&Path>) -> Option<PathBuf> {
    let parent = image.parent()?;
    if app_dirs.iter().any(|d| d == parent) {
        let stem = image.file_stem().and_then(|s| s.to_str()).unwrap_or("thumb");
        return Some(parent.join(format!("{stem}_thumb{size}.jpg")));
    }
    // Another name once the image changes, so an old copy is not shown for a new cover
    let meta = std::fs::metadata(image).ok()?;
    let mut hasher = std::hash::DefaultHasher::new();
    (image, meta.len(), meta.modified().ok()).hash(&mut hasher);
    Some(thumbs_dir?.join(format!("{:016x}_thumb{size}.jpg", hasher.finish())))
}

/// The image reduced to `size` pixels, or as it is when `size` is 0 or it is small already.
pub(crate) fn cover_image(image: &Path, size: u32, app_dirs: &[PathBuf], thumbs_dir: Option<&Path>) -> Option<Vec<u8>> {
    if size == 0 {
        return std::fs::read(image).ok();
    }
    let thumb_path = thumbnail_path(image, size, app_dirs, thumbs_dir);
    if let Some(data) = thumb_path.as_ref().and_then(|p| std::fs::read(p).ok()) {
        return Some(data);
    }
    let original = std::fs::read(image).ok()?;
    if original.len() < 40 * 1024 {
        return Some(original);
    }
    let Ok(img) = image::load_from_memory(&original) else { return Some(original) };
    if img.width() <= size && img.height() <= size {
        return Some(original);
    }
    let mut out = Vec::new();
    if img
        .thumbnail(size, size)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg)
        .is_err()
    {
        return Some(original);
    }
    if let Some(path) = thumb_path {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, &out);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_cover(path: &Path, shade: u8) {
        let mut img = image::RgbImage::new(700, 700);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgb([(x * 7 + y * 3) as u8, (x * y) as u8, shade]);
        }
        img.save_with_format(path, image::ImageFormat::Png).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn nothing_is_written_into_the_music_folder() {
        let base = std::env::temp_dir().join(format!("roo_thumbs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (music, covers, thumbs) = (base.join("music"), base.join("covers"), base.join("thumbs"));
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&covers).unwrap();
        let app_dirs = [covers.clone()];
        let get = |image: &Path| cover_image(image, 64, &app_dirs, Some(&thumbs)).unwrap();

        let cover = music.join("cover.png");
        write_cover(&cover, 0);
        // Left there by an earlier version
        std::fs::write(music.join("cover_thumb64.jpg"), "old").unwrap();
        let first = get(&cover);
        assert_eq!(image::load_from_memory(&first).unwrap().width(), 64);
        assert_eq!(names(&music), ["cover.png", "cover_thumb64.jpg"]);
        assert_eq!(std::fs::read(music.join("cover_thumb64.jpg")).unwrap(), b"old");
        assert_eq!(names(&thumbs).len(), 1);

        // The copy is used, until the cover is another one
        std::fs::write(thumbs.join(&names(&thumbs)[0]), "copy").unwrap();
        assert_eq!(get(&cover), b"copy");
        write_cover(&cover, 200);
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(&cover).unwrap().set_modified(later).unwrap();
        let second = get(&cover);
        assert!(second != b"copy" && second != first);

        // rooPlayer's own covers keep their copy next to them
        write_cover(&covers.join("abc.png"), 0);
        get(&covers.join("abc.png"));
        assert_eq!(names(&covers), ["abc.png", "abc_thumb64.jpg"]);
        assert_eq!(names(&thumbs).len(), 2);

        // Without a folder of its own nothing is kept at all
        assert!(cover_image(&cover, 32, &app_dirs, None).is_some());
        assert_eq!((names(&music).len(), names(&thumbs).len()), (2, 2));
        let _ = std::fs::remove_dir_all(&base);
    }
}
