use anyhow::{bail, Result};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

use crate::paths;

fn file_for(name: &str) -> Result<PathBuf> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("Nom de store invalide : {name:?}");
    }
    Ok(paths::user_data_dir().join(format!("{name}.json")))
}

/// Lit `<userData>/<name>.json` ; `None` si absent ou illisible.
pub fn read(name: &str) -> Result<Option<Value>> {
    let p = file_for(name)?;
    match fs::read_to_string(&p) {
        Ok(s) => Ok(serde_json::from_str(&s).ok()),
        Err(_) => Ok(None),
    }
}

pub fn write(name: &str, value: &Value) -> Result<()> {
    let p = file_for(name)?;
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(value)?)?;
    fs::rename(&tmp, &p)?; // écriture atomique : pas de JSON tronqué si crash
    Ok(())
}
