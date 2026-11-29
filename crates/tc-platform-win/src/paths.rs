use tc_platform::Paths;

/// Resolve YAL's data, cache, and settings paths for either portable or installed mode.
pub fn resolve_paths(
    portable_root: Option<&std::path::Path>,
    appdata: &std::path::Path,
    localappdata: &std::path::Path,
    home: std::path::PathBuf,
) -> Paths {
    match portable_root {
        Some(root) => Paths {
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            home_dir: home,
            settings_file: root.join("settings.json"),
        },
        None => Paths {
            data_dir: appdata.join("yal"),
            cache_dir: localappdata.join("yal"),
            settings_file: home.join(".config").join("tinycast").join("settings.json"),
            home_dir: home,
        },
    }
}

/// The folders the app uses on Windows.
///
/// The data folder mirrors upstream so a backup moves between systems, and
/// the settings file keeps the same relative path so one dotfiles repository
/// serves both.
pub fn windows_paths() -> Paths {
    let home = std::env::var_os("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let app_data = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Roaming"));
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Local"));

    let portable_exe = if is_portable() {
        std::env::current_exe().ok()
    } else {
        None
    };
    let portable_root = portable_exe.as_deref().and_then(std::path::Path::parent);
    resolve_paths(portable_root, &app_data, &local_app_data, home)
}

/// Whether the app is running from a portable folder, which keeps its data
/// beside the executable.
pub fn is_portable() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    exe.parent()
        .map(|folder| folder.join("portable").exists())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn resolve_paths_uses_installed_layout_when_not_portable() {
        let appdata = PathBuf::from(r"C:\Users\alice\AppData\Roaming");
        let localappdata = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let home = PathBuf::from(r"C:\Users\alice");

        let paths = resolve_paths(None, &appdata, &localappdata, home);
        assert_eq!(
            paths.data_dir,
            PathBuf::from(r"C:\Users\alice\AppData\Roaming\yal")
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from(r"C:\Users\alice\AppData\Local\yal")
        );
        assert_eq!(
            paths.settings_file,
            PathBuf::from(r"C:\Users\alice\.config\tinycast\settings.json")
        );
        assert_eq!(paths.home_dir, PathBuf::from(r"C:\Users\alice"));
    }

    #[test]
    fn resolve_paths_uses_portable_layout_when_portable_root_is_set() {
        let root = Path::new(r"D:\Portable\YAL");
        let appdata = PathBuf::from(r"C:\Users\alice\AppData\Roaming");
        let localappdata = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let home = PathBuf::from(r"C:\Users\alice");

        let paths = resolve_paths(Some(root), &appdata, &localappdata, home);
        assert_eq!(paths.data_dir, PathBuf::from(r"D:\Portable\YAL\data"));
        assert_eq!(paths.cache_dir, PathBuf::from(r"D:\Portable\YAL\cache"));
        assert_eq!(
            paths.settings_file,
            PathBuf::from(r"D:\Portable\YAL\settings.json")
        );
        assert_eq!(paths.home_dir, PathBuf::from(r"C:\Users\alice"));
    }
}
