use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

/// Même dossier que `app.getPath('userData')` d'Electron pour l'app « vibelauncher »,
/// afin de retrouver les réglages / comptes existants :
/// Windows `%APPDATA%\vibelauncher`, macOS `~/Library/Application Support/vibelauncher`,
/// Linux `~/.config/vibelauncher`.
pub fn user_data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("VIBELAUNCHER_DATA_DIR") {
        return PathBuf::from(d); // mode portable / tests
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("vibelauncher")
}

pub fn default_minecraft_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join(".minecraft")
    } else if cfg!(target_os = "macos") {
        dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("minecraft")
    } else {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".minecraft")
    }
}

/// Refuse tout nom qui n'est pas un simple nom de fichier (anti « path traversal »).
pub fn safe_name(name: &str) -> Result<&str> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0', ':'])
    {
        bail!("Nom de fichier invalide : {name:?}");
    }
    Ok(name)
}

pub fn safe_child(base: &Path, name: &str) -> Result<PathBuf> {
    Ok(base.join(safe_name(name)?))
}
