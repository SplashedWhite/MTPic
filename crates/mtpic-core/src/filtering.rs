use crate::MediaKind;
use std::path::Path;

const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "heic", "heif", "webp", "gif", "bmp", "tif", "tiff", "dng",
];
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "3gp", "m4v", "mkv", "avi", "webm"];
const EXCLUDED_NAMES: &[&str] = &[
    ".thumbnails",
    "thumbnails",
    ".trash",
    ".trashed",
    "cache",
    ".cache",
    ".sharetemp",
];

pub fn classify_media(file_name: &str) -> Option<MediaKind> {
    let extension = Path::new(file_name)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        Some(MediaKind::Image)
    } else if VIDEO_EXTENSIONS.contains(&extension.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

pub fn is_excluded_directory(name: &str) -> bool {
    let normalized = name.trim().to_ascii_lowercase();
    normalized.starts_with('.') || EXCLUDED_NAMES.contains(&normalized.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_extensions_are_case_insensitive() {
        assert_eq!(classify_media("IMG_1.JPEG"), Some(MediaKind::Image));
        assert_eq!(classify_media("clip.MP4"), Some(MediaKind::Video));
        assert_eq!(classify_media("notes.txt"), None);
    }

    #[test]
    fn cache_directories_are_excluded() {
        assert!(is_excluded_directory(".thumbnails"));
        assert!(is_excluded_directory("CACHE"));
        assert!(!is_excluded_directory("Camera"));
    }
}
