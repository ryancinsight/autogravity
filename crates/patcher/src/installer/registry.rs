//! Windows Registry-based Antigravity installation discovery.
//!
//! Compiled only on Windows (`cfg(windows)`).

#[cfg(windows)]
pub fn find_from_registry() -> Option<std::path::PathBuf> {
    use winreg::enums::*;
    use winreg::RegKey;

    const KEY_SUFFIX: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Antigravity_is1";
    const INSTALL_VALUE: &str = "InstallLocation";

    // Try each (hive, key path) combination in priority order
    let keys_to_try: [(&str, isize); 3] = [
        (KEY_SUFFIX, HKEY_CURRENT_USER),
        (KEY_SUFFIX, HKEY_LOCAL_MACHINE),
        (
            "Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Antigravity_is1",
            HKEY_LOCAL_MACHINE,
        ),
    ];

    for (key_path, hive) in keys_to_try {
        let root = RegKey::predef(hive);
        if let Ok(key) = root.open_subkey(key_path) {
            if let Ok(loc) = key.get_value::<String, _>(INSTALL_VALUE) {
                let p: std::path::PathBuf = loc.trim_end_matches('\\').into();
                if super::is_antigravity_dir(&p) {
                    return Some(p);
                }
            }
        }
    }

    None
}

#[cfg(not(windows))]
pub fn find_from_registry() -> Option<std::path::PathBuf> {
    None
}
