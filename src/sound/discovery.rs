//! Locate the user's sounds directory, enumerate installed sounds,
//! and validate that a requested sound is actually present.

use std::path::PathBuf;

use crate::session::get_app_dir;

/// Get the directory where sound files are stored
pub fn get_sounds_dir() -> Option<PathBuf> {
    get_app_dir().ok().map(|d| d.join("sounds"))
}

/// List available sound files (names with extensions)
pub fn list_available_sounds() -> Vec<String> {
    let Some(dir) = get_sounds_dir() else {
        return Vec::new();
    };
    if !dir.exists() {
        return Vec::new();
    }

    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };

    let mut sounds = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("wav") || ext.eq_ignore_ascii_case("ogg") {
                if let Some(filename) = path.file_name().and_then(|s| s.to_str()) {
                    sounds.push(filename.to_string());
                }
            }
        }
    }
    sounds.sort();
    sounds
}

/// Find the full path for a sound by filename inside `dir`.
/// Rejects path traversal (`../`), nested paths, absolute paths, and non-files.
pub(super) fn find_sound_file_in(dir: &std::path::Path, filename: &str) -> Option<PathBuf> {
    let mut components = std::path::Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => {}
        _ => return None,
    }
    let path = dir.join(filename);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// Find the full path for a sound by filename (expects full filename with extension)
pub(super) fn find_sound_file(filename: &str) -> Option<PathBuf> {
    let dir = get_sounds_dir()?;
    find_sound_file_in(&dir, filename)
}

/// Validate that a sound file exists (for settings validation)
pub fn validate_sound_exists(filename: &str) -> Result<(), String> {
    if filename.is_empty() {
        return Ok(());
    }

    let available = list_available_sounds();
    if available.is_empty() {
        return Err(
            "No sounds installed. Run 'aoe sounds install' or add your own .wav/.ogg files."
                .to_string(),
        );
    }

    if !available.contains(&filename.to_string()) {
        return Err(format!(
            "Sound '{}' not found. Available sounds: {}",
            filename,
            available.join(", ")
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_sound_exists_empty() {
        // Empty name should be valid
        assert!(validate_sound_exists("").is_ok());
    }

    #[test]
    fn test_validate_sound_exists_nonexistent() {
        // Non-existent sound should return error
        let result = validate_sound_exists("nonexistent_sound_xyz");
        assert!(result.is_err());
        if let Err(msg) = result {
            // Error should mention either no sounds installed or sound not found
            assert!(
                msg.contains("not found") || msg.contains("No sounds installed"),
                "Error message: {}",
                msg
            );
        }
    }

    #[test]
    fn test_find_sound_file_in_rejects_traversal_and_absolute_paths() {
        let root = tempfile::tempdir().unwrap();
        let sounds_dir = root.path().join("sounds");
        std::fs::create_dir_all(&sounds_dir).unwrap();
        std::fs::write(root.path().join("outside.wav"), b"RIFF").unwrap();
        std::fs::write(sounds_dir.join("ok.wav"), b"RIFF").unwrap();
        std::fs::create_dir_all(sounds_dir.join("nested")).unwrap();
        std::fs::write(sounds_dir.join("nested/deep.wav"), b"RIFF").unwrap();

        assert_eq!(
            find_sound_file_in(&sounds_dir, "ok.wav"),
            Some(sounds_dir.join("ok.wav"))
        );
        assert_eq!(find_sound_file_in(&sounds_dir, "../outside.wav"), None);
        assert_eq!(find_sound_file_in(&sounds_dir, "/etc/hosts"), None);
        assert_eq!(find_sound_file_in(&sounds_dir, "nested/deep.wav"), None);
        assert_eq!(find_sound_file_in(&sounds_dir, "nested"), None);
        assert_eq!(find_sound_file_in(&sounds_dir, ""), None);
        assert_eq!(find_sound_file_in(&sounds_dir, "."), None);
        assert_eq!(find_sound_file_in(&sounds_dir, ".."), None);
    }
}
