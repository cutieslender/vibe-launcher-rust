//! Musique : télécharge un morceau côté Rust (pas de restriction CORS) et le garde en cache.
use anyhow::{bail, Result};
use reqwest::Client;
use sha1::{Digest, Sha1};
use std::path::PathBuf;

use crate::{http, paths};

const MAX_BYTES: u64 = 80 * 1024 * 1024;

pub fn cache_dir() -> PathBuf {
    paths::user_data_dir().join("music-cache")
}

/// Nom de fichier de cache : SHA-1 de l'URL.
pub fn cache_name(url: &str) -> String {
    format!("{}.bin", hex::encode(Sha1::digest(url.as_bytes())))
}

pub async fn fetch_cached(c: &Client, url: &str) -> Result<Vec<u8>> {
    if !url.starts_with("https://") {
        bail!("URL audio refusée (https uniquement)");
    }
    let p = cache_dir().join(cache_name(url));
    if !p.is_file() {
        http::download(c, url, &p, None, None).await?;
    }
    if std::fs::metadata(&p)?.len() > MAX_BYTES {
        let _ = std::fs::remove_file(&p);
        bail!("Fichier audio trop gros");
    }
    Ok(tokio::fs::read(&p).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nom_de_cache_stable() {
        let a = cache_name("https://exemple.fr/a.mp3");
        assert_eq!(a, cache_name("https://exemple.fr/a.mp3"));
        assert_ne!(a, cache_name("https://exemple.fr/b.mp3"));
        assert!(a.ends_with(".bin") && a.len() == 44);
    }

    #[tokio::test]
    async fn refuse_http_et_autres_schemas() {
        let c = http::client();
        assert!(fetch_cached(&c, "http://exemple.fr/a.mp3").await.is_err());
        assert!(fetch_cached(&c, "file:///etc/passwd").await.is_err());
    }
}
