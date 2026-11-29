use anyhow::{bail, Result};
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub fn client() -> Client {
    Client::builder()
        .user_agent("VibeLauncher/2.0")
        .connect_timeout(Duration::from_secs(20))
        .build()
        .expect("client HTTP")
}

/// Envoie la requête et parse le JSON ; si la réponse n'est pas du JSON, renvoie le texte
/// brut sous forme de `Value::String` (même tolérance que `fetchJson` dans main.js).
pub async fn request_json(rb: reqwest::RequestBuilder) -> Result<Value> {
    let text = rb.timeout(Duration::from_secs(30)).send().await?.text().await?;
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

pub async fn get_json(c: &Client, url: &str) -> Result<Value> {
    request_json(c.get(url)).await
}

pub fn file_sha1(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(hex::encode(h.finalize()))
}

/// Vrai si le fichier existe et (si fourni) a le bon SHA-1.
pub fn is_valid(path: &Path, sha1: Option<&str>) -> bool {
    if !path.is_file() {
        return false;
    }
    match sha1 {
        Some(expected) => file_sha1(path).map(|h| h.eq_ignore_ascii_case(expected)).unwrap_or(false),
        None => true,
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".part");
    dest.with_file_name(name)
}

async fn try_download(
    c: &Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    on_progress: Option<&(dyn Fn(u32) + Send + Sync)>,
) -> Result<()> {
    let resp = c.get(url).send().await?;
    if !resp.status().is_success() {
        bail!("HTTP {} pour {}", resp.status().as_u16(), url);
    }
    let total = resp.content_length().unwrap_or(0);
    let part = part_path(dest);
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha1::new();
    let mut done: u64 = 0;
    let mut last_pct = u32::MAX;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if let (Some(cb), true) = (on_progress, total > 0) {
            let pct = (done * 100 / total) as u32;
            if pct != last_pct {
                last_pct = pct;
                cb(pct);
            }
        }
    }
    file.flush().await?;
    drop(file);
    if let Some(expected) = sha1 {
        let got = hex::encode(hasher.finalize());
        if !got.eq_ignore_ascii_case(expected) {
            let _ = tokio::fs::remove_file(&part).await;
            bail!("SHA-1 incorrect pour {url} (attendu {expected}, reçu {got})");
        }
    }
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

/// Télécharge `url` vers `dest` (3 essais, fichier temporaire `.part`, SHA-1 vérifié si fourni).
pub async fn download(
    c: &Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    on_progress: Option<&(dyn Fn(u32) + Send + Sync)>,
) -> Result<()> {
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut last = None;
    for attempt in 0..3u64 {
        match try_download(c, url, dest, sha1, on_progress).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(400 * (attempt + 1))).await;
            }
        }
    }
    Err(last.unwrap())
}
