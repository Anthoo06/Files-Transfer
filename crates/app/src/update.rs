//! Mises à jour automatiques depuis les « releases » GitHub du projet.
//!
//! - Au lancement puis toutes les 6 h, l'application demande à GitHub la dernière
//!   version publiée (aucune donnée personnelle envoyée).
//! - Si elle est plus récente, un bandeau le propose ; un clic télécharge le
//!   nouvel exécutable, vérifie sa taille et son empreinte SHA-256 (fournie par
//!   GitHub), remplace l'exécutable actuel et relance l'application.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};

/// Dépôt GitHub des versions publiées.
pub const REPO: &str = "Anthoo06/Files-Transfer";
/// Version de cette application.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Argument passé à la nouvelle version qu'on relance.
pub const AFTER_UPDATE: &str = "--apres-mise-a-jour";
const EVERY: Duration = Duration::from_secs(6 * 3600);
const AGENT: &str = concat!("transfert-fichier/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub page: String,
    url: String,
    size: u64,
    sha256: Option<String>,
}

impl Release {
    /// Taille de l'exécutable (0 si inconnue).
    pub fn size(&self) -> u64 {
        self.size
    }
}

#[derive(Clone, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading { release: Release, done: Arc<AtomicU64> },
    /// Installée : l'application va redémarrer
    Installed,
    Failed { release: Option<Release>, error: String },
}

#[derive(Clone)]
pub struct Updater {
    pub state: Arc<Mutex<State>>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

impl Updater {
    /// Démarre les vérifications en arrière-plan.
    pub fn start(repaint: Arc<dyn Fn() + Send + Sync>) -> Updater {
        let u = Updater { state: Arc::default(), repaint };
        cleanup_old();
        let bg = u.clone();
        std::thread::Builder::new()
            .name("mises-a-jour".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                loop {
                    bg.check(false);
                    std::thread::sleep(EVERY);
                }
            })
            .ok();
        u
    }

    /// Pour la démo : une fausse version disponible, sans aucun accès réseau.
    #[doc(hidden)]
    pub fn demo(repaint: Arc<dyn Fn() + Send + Sync>) -> Updater {
        let r = Release {
            version: "1.2.0".into(),
            notes: "Reprise plus rapide des gros fichiers.\nCorrections diverses.".into(),
            page: format!("https://github.com/{REPO}/releases"),
            url: String::new(),
            size: 9_400_000,
            sha256: None,
        };
        Updater { state: Arc::new(Mutex::new(State::Available(r))), repaint }
    }

    fn set(&self, s: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = s;
        (self.repaint)();
    }

    pub fn get(&self) -> State {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Demande la dernière version. `manual` : l'utilisateur a cliqué (on affiche le résultat).
    pub fn check(&self, manual: bool) {
        // Ne pas interrompre un téléchargement ni masquer une proposition en cours
        if matches!(self.get(), State::Downloading { .. } | State::Installed) {
            return;
        }
        if manual {
            self.set(State::Checking);
        }
        match latest() {
            // (Un clic sur « Mettre à jour » pendant la vérification ne doit pas être effacé)
            Ok(Some(r)) if !matches!(self.get(), State::Downloading { .. } | State::Installed) => self.set(State::Available(r)),
            Ok(Some(_)) => {}
            Ok(None) => {
                if manual || matches!(self.get(), State::Checking) {
                    self.set(State::UpToDate);
                }
            }
            Err(e) => {
                // En automatique, une absence de réseau ne doit pas déranger
                if manual {
                    self.set(State::Failed { release: None, error: e.to_string() });
                }
            }
        }
    }

    pub fn check_in_background(&self) {
        let u = self.clone();
        std::thread::spawn(move || u.check(true));
    }

    /// Télécharge et installe, puis relance l'application.
    pub fn install(&self, release: Release, relaunch: impl FnOnce() + Send + 'static) {
        let done = Arc::new(AtomicU64::new(0));
        self.set(State::Downloading { release: release.clone(), done: done.clone() });
        let u = self.clone();
        std::thread::spawn(move || match download_and_replace(&release, &done) {
            Ok(()) => {
                u.set(State::Installed);
                relaunch();
            }
            Err(e) => u.set(State::Failed { release: Some(release), error: e.to_string() }),
        });
    }

    pub fn dismiss(&self) {
        self.set(State::Idle);
    }
}

fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder().user_agent(AGENT).connect_timeout(Duration::from_secs(15)).https_only(true).build()?)
}

/// Dernière version publiée, si elle est plus récente que celle-ci.
fn latest() -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = client()?.get(url).header("Accept", "application/vnd.github+json").timeout(Duration::from_secs(20)).send()?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None); // aucune version publiée pour l'instant
    }
    if !resp.status().is_success() {
        bail!("GitHub a répondu {}", resp.status());
    }
    let v: serde_json::Value = resp.json()?;
    parse_release(&v)
}

fn parse_release(v: &serde_json::Value) -> Result<Option<Release>> {
    let tag = v["tag_name"].as_str().ok_or_else(|| anyhow!("réponse de GitHub inattendue"))?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return Ok(None);
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if !newer(&version, VERSION) {
        return Ok(None);
    }
    let assets = v["assets"].as_array().ok_or_else(|| anyhow!("version sans fichier"))?;
    let exe = assets
        .iter()
        .filter(|a| a["name"].as_str().is_some_and(|n| n.to_ascii_lowercase().ends_with(".exe")))
        .max_by_key(|a| a["name"].as_str().is_some_and(|n| n.to_ascii_lowercase().contains("transfert")))
        .ok_or_else(|| anyhow!("la version {version} ne contient pas d'exécutable"))?;
    let url = exe["browser_download_url"].as_str().ok_or_else(|| anyhow!("lien de téléchargement manquant"))?.to_string();
    if !url.starts_with("https://github.com/") {
        bail!("lien de téléchargement inattendu");
    }
    Ok(Some(Release {
        version,
        notes: v["body"].as_str().unwrap_or("").chars().take(600).collect(),
        page: v["html_url"].as_str().filter(|u| u.starts_with("https://github.com/")).unwrap_or("https://github.com/").to_string(),
        url,
        size: exe["size"].as_u64().unwrap_or(0),
        sha256: exe["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|d| d.to_ascii_lowercase()),
    }))
}

/// `a` est-elle plus récente que `b` ? (versions « 1.2.3 »)
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Option<Vec<u64>> { s.split('.').map(|p| p.trim().parse().ok()).collect() };
    match (parse(a), parse(b)) {
        (Some(mut x), Some(mut y)) => {
            let n = x.len().max(y.len());
            x.resize(n, 0);
            y.resize(n, 0);
            x > y
        }
        _ => false,
    }
}

fn old_path(exe: &Path) -> PathBuf {
    exe.with_extension("ancienne.exe")
}

/// Supprime l'ancienne version laissée par une mise à jour (elle peut encore tourner quelques instants).
fn cleanup_old() {
    let Ok(exe) = std::env::current_exe() else { return };
    // Téléchargement interrompu (application fermée pendant la mise à jour) : ce
    // fichier partiel de plusieurs dizaines de Mo resterait sinon pour toujours
    let _ = std::fs::remove_file(exe.with_extension("nouvelle.exe"));
    let old = old_path(&exe);
    if !old.exists() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..60 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

fn download_and_replace(r: &Release, done: &AtomicU64) -> Result<()> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or_else(|| anyhow!("dossier de l'application introuvable"))?;
    let new = exe.with_extension("nouvelle.exe");
    let result = (|| -> Result<()> {
        let mut resp = client()?.get(&r.url).timeout(Duration::from_secs(30 * 60)).send()?.error_for_status()?;
        let mut f = std::fs::File::create(&new).map_err(|e| anyhow!("impossible d'écrire dans {} : {e}", dir.display()))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > 512 * 1024 * 1024 {
                bail!("fichier anormalement gros");
            }
            hasher.update(&buf[..n]);
            f.write_all(&buf[..n])?;
            done.store(total, Ordering::Relaxed);
        }
        f.sync_all()?;
        drop(f);
        if r.size != 0 && total != r.size {
            bail!("téléchargement incomplet ({total} octets sur {})", r.size);
        }
        let got = hex::encode(hasher.finalize());
        if let Some(want) = &r.sha256 {
            if &got != want {
                bail!("empreinte du fichier incorrecte : téléchargement abîmé ou modifié");
            }
        }
        let mut head = [0u8; 2];
        std::fs::File::open(&new)?.read_exact(&mut head)?;
        if &head != b"MZ" {
            bail!("le fichier téléchargé n'est pas un programme Windows");
        }
        // Windows permet de renommer un programme en cours d'exécution
        let old = old_path(&exe);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old).map_err(|e| anyhow!("impossible de remplacer l'application : {e}"))?;
        // L'antivirus analyse le nouveau programme juste après son écriture et peut le
        // tenir quelques secondes : on réessaie au lieu d'échouer
        let mut moved = std::fs::rename(&new, &exe);
        for _ in 0..40 {
            if moved.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            moved = std::fs::rename(&new, &exe);
        }
        if let Err(e) = moved {
            let _ = std::fs::rename(&old, &exe); // retour en arrière
            bail!("impossible d'installer la nouvelle version : {e}");
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

/// Installée depuis le Microsoft Store (paquet MSIX) : le Store fait les mises à jour,
/// et le dossier d'installation est en lecture seule.
pub fn store_install() -> bool {
    static STORE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *STORE.get_or_init(|| {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
            const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;
            let mut len: u32 = 0;
            // Dans un paquet : « tampon trop petit » (122) ; hors paquet : 15700
            let r = unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) };
            r as i32 != APPMODEL_ERROR_NO_PACKAGE
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
}

/// Lance la nouvelle version (elle attend que celle-ci se ferme).
pub fn relaunch() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg(AFTER_UPDATE).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("1.0.1", "1.0.0"));
        assert!(newer("1.10.0", "1.9.9"));
        assert!(newer("2", "1.9"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("1.0", "1.0.0"));
        assert!(!newer("0.9.9", "1.0.0"));
        assert!(!newer("1.0.0-beta", "0.1.0"));
    }

    #[test]
    fn lecture_de_la_reponse_github() {
        let v = serde_json::json!({
            "tag_name": "v99.0.0",
            "html_url": "https://github.com/Anthoo06/Files-Transfer/releases/tag/v99.0.0",
            "body": "Nouveautés",
            "draft": false, "prerelease": false,
            "assets": [
                {"name": "notes.txt", "browser_download_url": "https://github.com/x/notes.txt", "size": 3},
                {"name": "transfert-fichier.exe", "browser_download_url": "https://github.com/x/transfert-fichier.exe", "size": 1234, "digest": "sha256:ABCD"}
            ]
        });
        let r = parse_release(&v).unwrap().unwrap();
        assert_eq!(r.version, "99.0.0");
        assert_eq!(r.size, 1234);
        assert_eq!(r.sha256.as_deref(), Some("abcd"));
        assert!(r.url.ends_with("transfert-fichier.exe"));

        let mut old = v.clone();
        old["tag_name"] = "v0.0.1".into();
        assert!(parse_release(&old).unwrap().is_none(), "une version plus ancienne n'est pas proposée");
        let mut bad = v.clone();
        bad["assets"][1]["browser_download_url"] = "http://evil.example/x.exe".into();
        assert!(parse_release(&bad).is_err(), "seuls les liens GitHub en https sont acceptés");
    }

    #[test]
    fn versions_mal_ecrites() {
        assert!(!newer("", "1.0"));
        assert!(!newer("1.0", ""));
        assert!(!newer("a.b", "1.0"));
        assert!(newer(" 1 . 2 ", "1.1"), "espaces tolérés");
        assert!(newer("1.0.0.1", "1.0.0"));
        assert!(!newer("1.0.0", "1.0.0.1"));
    }

    fn release(tag: &str) -> serde_json::Value {
        serde_json::json!({
            "tag_name": tag,
            "html_url": "https://github.com/Anthoo06/Files-Transfer/releases/tag/x",
            "body": "x".repeat(2000),
            "assets": [
                {"name": "autre.exe", "browser_download_url": "https://github.com/x/autre.exe", "size": 1},
                {"name": "Transfert-Fichier.EXE", "browser_download_url": "https://github.com/x/t.exe", "size": 9}
            ]
        })
    }

    #[test]
    fn reponses_github_variees() {
        let r = parse_release(&release("V99.1")).unwrap().unwrap();
        assert_eq!(r.version, "99.1");
        assert_eq!(r.size(), 9, "l'exécutable de l'application, pas un autre");
        assert_eq!(r.notes.chars().count(), 600, "notes coupées");
        assert_eq!(r.sha256, None);

        let mut v = release("v99.0.0");
        v["draft"] = true.into();
        assert!(parse_release(&v).unwrap().is_none(), "brouillon ignoré");
        let mut v = release("v99.0.0");
        v["prerelease"] = true.into();
        assert!(parse_release(&v).unwrap().is_none(), "préversion ignorée");
        let mut v = release("v99.0.0");
        v["html_url"] = "https://evil.example/".into();
        assert_eq!(parse_release(&v).unwrap().unwrap().page, "https://github.com/", "page hors GitHub remplacée");

        assert!(parse_release(&serde_json::json!({})).is_err(), "sans numéro de version");
        let mut v = release("v99.0.0");
        v["assets"] = serde_json::json!([]);
        assert!(parse_release(&v).is_err(), "sans exécutable");
        v["assets"] = serde_json::json!([{"name": "notes.txt", "browser_download_url": "https://github.com/x/n.txt"}]);
        assert!(parse_release(&v).is_err());
        v["assets"] = serde_json::json!([{"name": "a.exe"}]);
        assert!(parse_release(&v).is_err(), "sans lien");
        let mut v = release("v99.0.0");
        v.as_object_mut().unwrap().remove("assets");
        assert!(parse_release(&v).is_err());
    }

    #[test]
    fn ancienne_version_a_cote() {
        assert_eq!(old_path(Path::new(r"C:\Apps\transfert-fichier.exe")), PathBuf::from(r"C:\Apps\transfert-fichier.ancienne.exe"));
    }
}
