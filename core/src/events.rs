/// Ce que le Rich Presence affiche pendant un lancement.
#[derive(Debug, Clone, Default)]
pub struct LaunchInfo {
    pub version: String,
    pub loader_type: Option<String>,
    pub player: String,
}

/// Canal de retour vers l'interface (équivalent des `webContents.send(...)` d'Electron).
pub trait Events: Send + Sync {
    /// `launch-log`
    fn log(&self, msg: &str);
    /// `launch-progress` : { task, total, type }
    fn progress(&self, task: u32, total: u32, label: &str);
    /// `launch-started`
    fn started(&self) {}
    /// `launch-close`
    fn closed(&self, _code: i32) {}
    /// `launch-error`
    fn error(&self, _msg: &str) {}
    /// Le compte est choisi, le téléchargement / lancement commence (Rich Presence « Lancement »).
    fn launching(&self, _info: &LaunchInfo) {}
    /// Le processus Java est démarré (Rich Presence « En jeu »).
    fn playing(&self, _info: &LaunchInfo) {}
}

/// Implémentation simple pour tests / usage en ligne de commande.
pub struct StdoutEvents;

impl Events for StdoutEvents {
    fn log(&self, msg: &str) {
        println!("{msg}");
    }
    fn progress(&self, task: u32, total: u32, label: &str) {
        println!("[{task}/{total}] {label}");
    }
    fn error(&self, msg: &str) {
        eprintln!("ERREUR : {msg}");
    }
}
