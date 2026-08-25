use crate::{MediaObject, short_fingerprint};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn sanitize_component(input: &str) -> String {
    let original = if input.is_empty() { "unnamed" } else { input };
    let mut changed = input.is_empty();
    let mut sanitized = String::with_capacity(original.len());
    for character in original.chars() {
        if matches!(
            character,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
        ) || character <= '\u{1f}'
        {
            sanitized.push('_');
            changed = true;
        } else {
            sanitized.push(character);
        }
    }

    let trimmed = sanitized.trim_end_matches([' ', '.']).to_owned();
    changed |= trimmed.len() != sanitized.len();
    sanitized = if trimmed.is_empty() {
        "unnamed".into()
    } else {
        trimmed
    };

    let stem = sanitized.split('.').next().unwrap_or_default();
    if RESERVED_NAMES
        .iter()
        .any(|name| stem.eq_ignore_ascii_case(name))
    {
        sanitized.insert(0, '_');
        changed = true;
    }

    let utf16_count = sanitized.encode_utf16().count();
    if utf16_count > 180 {
        sanitized = truncate_utf16(&sanitized, 160);
        changed = true;
    }

    if changed {
        append_hash(&sanitized, &short_fingerprint(&[original]))
    } else {
        sanitized
    }
}

pub fn destination_path(root: &Path, media: &MediaObject) -> PathBuf {
    let mut output = root
        .join(sanitize_component(&media.device_name))
        .join(sanitize_component(&media.storage_name));
    for component in media.relative_path.replace('\\', "/").split('/') {
        if !component.is_empty() && component != "." && component != ".." {
            output.push(sanitize_component(component));
        }
    }
    output
}

pub fn collision_path(base: &Path, source_fingerprint: &str) -> PathBuf {
    if !base.exists() {
        return base.to_owned();
    }
    let parent = base.parent().unwrap_or_else(|| Path::new(""));
    let stem = base.file_stem().and_then(OsStr::to_str).unwrap_or("file");
    let extension = base.extension().and_then(OsStr::to_str);
    for index in 0_u32.. {
        let suffix = if index == 0 {
            format!("__dup-{source_fingerprint}")
        } else {
            format!("__dup-{source_fingerprint}-{index}")
        };
        let name = match extension {
            Some(extension) => format!("{stem}{suffix}.{extension}"),
            None => format!("{stem}{suffix}"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("u32 collision suffix space exhausted")
}

pub fn partial_path(final_path: &Path, job_id: &str) -> PathBuf {
    let file_name = final_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("media");
    let short_job = job_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>();
    final_path.with_file_name(format!(".{file_name}.mtpic-{short_job}.partial"))
}

fn append_hash(value: &str, hash: &str) -> String {
    let path = Path::new(value);
    let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or(value);
    match path.extension().and_then(OsStr::to_str) {
        Some(extension) => format!("{stem}__{hash}.{extension}"),
        None => format!("{value}__{hash}"),
    }
}

fn truncate_utf16(value: &str, max_units: usize) -> String {
    let mut units = 0;
    value
        .chars()
        .take_while(|character| {
            let next = units + character.len_utf16();
            if next <= max_units {
                units = next;
                true
            } else {
                false
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sanitizes_reserved_and_invalid_names_deterministically() {
        let first = sanitize_component("CON?.jpg");
        let second = sanitize_component("CON?.jpg");
        assert_eq!(first, second);
        assert!(!first.contains('?'));
        assert!(first.ends_with(".jpg"));
    }

    #[test]
    fn collision_never_returns_existing_file() {
        let dir = tempdir().unwrap();
        let original = dir.path().join("image.jpg");
        std::fs::write(&original, b"original").unwrap();
        let collision = collision_path(&original, "12345678");
        assert_ne!(collision, original);
        assert!(!collision.exists());
    }
}
