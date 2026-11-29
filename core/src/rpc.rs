//! Discord Rich Presence (équivalent de `discordRpc.js`).
//!
//! Un thread dédié parle à Discord : l'appelant n'est jamais bloqué, et si Discord n'est pas
//! lancé, on réessaie plus tard (l'ancienne version abandonnait définitivement au démarrage).
use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::events::LaunchInfo;

pub const DEFAULT_CLIENT_ID: &str = "1483846619282800863";
/// Serveur Discord affiché dans les boutons du statut.
pub const DISCORD_INVITE: &str = "https://discord.gg/qhUXNTRTwG";
pub const SERVER_URL: &str = "https://play.vibe-craft.fr";

#[derive(Debug, Clone, PartialEq)]
pub struct Presence {
    pub state: String,
    pub details: String,
    /// Secondes Unix.
    pub start: Option<i64>,
    pub buttons: bool,
}

fn loader_suffix(l: &Option<String>) -> String {
    match l.as_deref() {
        Some(x) if !x.is_empty() => format!(" ({x})"),
        _ => String::new(),
    }
}

pub fn menu_presence() -> Presence {
    Presence { state: "VibeLauncher".into(), details: "Dans le menu".into(), start: None, buttons: false }
}

pub fn launching_presence(i: &LaunchInfo, progress: Option<u32>, phase: Option<&str>, start: i64) -> Presence {
    let loader = loader_suffix(&i.loader_type);
    let mut details =
        if i.version.is_empty() { format!("Lancement{loader}") } else { format!("Lancement {}{loader}", i.version) };
    if let Some(p) = phase {
        details += &format!(" • {p}");
    }
    if let Some(p) = progress {
        details += &format!(" • {p}%");
    }
    Presence { state: "Minecraft".into(), details, start: Some(start), buttons: true }
}

pub fn playing_presence(i: &LaunchInfo, start: i64) -> Presence {
    let loader = loader_suffix(&i.loader_type);
    let player = if i.player.is_empty() { String::new() } else { format!(" • {}", i.player) };
    let details =
        if i.version.is_empty() { format!("Minecraft{loader}{player}") } else { format!("Minecraft {}{loader}{player}", i.version) };
    Presence { state: "En jeu".into(), details, start: Some(start), buttons: true }
}

enum Cmd {
    Set(Presence),
    Shutdown,
}

#[derive(Default)]
struct Session {
    start: Option<i64>,
    info: Option<LaunchInfo>,
    last_progress: Option<Instant>,
}

pub struct Rpc {
    tx: Sender<Cmd>,
    session: Mutex<Session>,
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn worker(client_id: String, rx: std::sync::mpsc::Receiver<Cmd>) {
    let mut client: Option<DiscordIpcClient> = None;
    let mut last_try: Option<Instant> = None;
    let mut pending: Option<Presence> = None;
    loop {
        // On se réveille aussi sans commande, pour retenter la connexion si Discord a démarré depuis.
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(Cmd::Set(p)) => pending = Some(p),
            Ok(Cmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(mut c) = client.take() {
                    let _ = c.clear_activity();
                    let _ = c.close();
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        // Ne garder que la dernière présence demandée.
        while let Ok(c) = rx.try_recv() {
            match c {
                Cmd::Set(p) => pending = Some(p),
                Cmd::Shutdown => return,
            }
        }
        let Some(p) = pending.clone() else { continue };

        if client.is_none() && last_try.map(|t| t.elapsed() > Duration::from_secs(10)).unwrap_or(true) {
            last_try = Some(Instant::now());
            if let Ok(mut c) = DiscordIpcClient::new(&client_id) {
                if c.connect().is_ok() {
                    client = Some(c);
                }
            }
        }
        if let Some(c) = client.as_mut() {
            let mut a = activity::Activity::new().state(&p.state).details(&p.details);
            if let Some(s) = p.start {
                a = a.timestamps(activity::Timestamps::new().start(s));
            }
            if p.buttons {
                a = a.buttons(vec![
                    activity::Button::new("Discord", DISCORD_INVITE),
                    activity::Button::new("VibeCraft", SERVER_URL),
                ]);
            }
            if c.set_activity(a).is_ok() {
                pending = None; // envoyé
            } else {
                client = None; // pipe cassé : on se reconnectera
            }
        }
    }
}

impl Rpc {
    /// `DISCORD_RPC_CLIENT_ID` (variable d'environnement) prend le pas sur l'ID par défaut.
    pub fn start() -> Self {
        let id = std::env::var("DISCORD_RPC_CLIENT_ID").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_CLIENT_ID.into());
        let (tx, rx) = channel();
        std::thread::Builder::new().name("discord-rpc".into()).spawn(move || worker(id, rx)).ok();
        let rpc = Rpc { tx, session: Mutex::new(Session::default()) };
        rpc.menu();
        rpc
    }

    fn send(&self, p: Presence) {
        let _ = self.tx.send(Cmd::Set(p));
    }

    pub fn menu(&self) {
        *self.session.lock().unwrap() = Session::default();
        self.send(menu_presence());
    }

    pub fn launching(&self, info: &LaunchInfo) {
        let mut s = self.session.lock().unwrap();
        let start = *s.start.get_or_insert_with(now_secs);
        s.info = Some(info.clone());
        self.send(launching_presence(info, None, None, start));
    }

    /// `phase` : « assets » ou « classes » (la progression n'est envoyée qu'toutes les 3 s).
    pub fn progress(&self, pct: u32, phase: &str) {
        let mut s = self.session.lock().unwrap();
        let (Some(info), Some(start)) = (s.info.clone(), s.start) else { return };
        if s.last_progress.map(|t| t.elapsed() < Duration::from_secs(3)).unwrap_or(false) {
            return;
        }
        s.last_progress = Some(Instant::now());
        self.send(launching_presence(&info, Some(pct.min(100)), Some(phase), start));
    }

    pub fn playing(&self, info: &LaunchInfo) {
        let mut s = self.session.lock().unwrap();
        let start = *s.start.get_or_insert_with(now_secs);
        s.info = Some(info.clone());
        self.send(playing_presence(info, start));
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(Cmd::Shutdown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> LaunchInfo {
        LaunchInfo { version: "1.8.9".into(), loader_type: Some("forge".into()), player: "Steve".into() }
    }

    #[test]
    fn textes_identiques_a_l_ancienne_version() {
        assert_eq!(menu_presence().details, "Dans le menu");
        assert_eq!(launching_presence(&info(), None, None, 1).details, "Lancement 1.8.9 (forge)");
        assert_eq!(
            launching_presence(&info(), Some(42), Some("assets"), 1).details,
            "Lancement 1.8.9 (forge) • assets • 42%"
        );
        let p = playing_presence(&info(), 1);
        assert_eq!((p.state.as_str(), p.details.as_str()), ("En jeu", "Minecraft 1.8.9 (forge) • Steve"));
        assert!(p.buttons);
        let vide = LaunchInfo::default();
        assert_eq!(launching_presence(&vide, None, None, 1).details, "Lancement");
        assert_eq!(playing_presence(&vide, 1).details, "Minecraft");
    }

    #[test]
    fn invitation_a_jour() {
        assert_eq!(DISCORD_INVITE, "https://discord.gg/qhUXNTRTwG");
    }
}
