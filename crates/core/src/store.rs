//! Fichiers locaux : paramètres, compte (clé d'identité chiffrée), session
//! mémorisée (protégée par Windows), amis et transferts en attente.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use proto::link::PeerAddr;
use serde::{Deserialize, Serialize};

/// Ambiance de l'interface : fond noir et lueurs colorées.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Theme {
    /// Ligne de lumière cyan en bas (par défaut). Les anciens thèmes y sont ramenés.
    #[default]
    #[serde(alias = "System", alias = "Dark", alias = "Light", alias = "Nuit", alias = "Encre", alias = "Prune")]
    Horizon,
    /// Deux lueurs turquoise et bleue en haut
    Aurore,
    /// Diagonale orange vers violet
    Crepuscule,
    /// Large lueur bleue venue du haut
    Abysse,
    /// Fond chaud, voile doré très léger en haut
    Sable,
    /// Vert profond venu du coin bas gauche
    Foret,
    /// Petite braise rouge et orange en bas
    Braise,
    /// Une dizaine de petites lueurs dispersées
    Constellation,
    /// Deux bandes fines, magenta en haut, cyan en bas
    Neon,
    /// Trois lueurs turquoise et vertes en bas
    Lagon,
    /// Grand nuage violet au centre, bleu et rose autour
    Galaxie,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Demander où enregistrer à chaque fichier reçu
    pub ask_each_time: bool,
    /// Dossier de réception par défaut
    pub download_dir: PathBuf,
    /// Durée de validité des liens d'ami (heures)
    pub invite_hours: u32,
    /// Lien d'ami à usage unique : il ne sert plus une fois la demande acceptée
    pub single_use_links: bool,
    /// Ouvrir le dossier quand un fichier est reçu
    pub open_when_done: bool,
    pub theme: Theme,
    /// Réseau local uniquement (tests) : ni relais ni annuaire
    pub local_only: bool,
    /// Notification Windows quand quelqu'un veut envoyer quelque chose (ou devenir ami)
    pub notifications: bool,
    /// Lancer l'application à l'ouverture de la session Windows
    pub start_with_windows: bool,
    /// « Envoyer avec DirectSend » dans le clic droit de l'Explorateur
    pub context_menu: bool,
    /// Apparence : halos (prêts ou personnels) ou une couleur pour toute l'application
    pub look: Look,
    /// Langue de l'interface (aucune : celle de Windows)
    pub language: Option<crate::i18n::Lang>,
    /// Statut montré aux amis (comme sur une messagerie)
    pub presence: Presence,
}

/// Statut choisi par l'utilisateur, vu par ses amis.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub enum Presence {
    #[default]
    Online,
    /// Pas devant l'écran
    Away,
    /// Ne pas déranger : pas de notification ni de clignotement
    Busy,
    /// Vu hors ligne par les amis (tout fonctionne quand même)
    Invisible,
}

impl Presence {
    pub const ALL: [Presence; 4] = [Presence::Online, Presence::Away, Presence::Busy, Presence::Invisible];

    /// Statut montré : « En ligne » devient « Absent » quand le PC n'est plus utilisé
    /// (les autres statuts, choisis exprès, restent tels quels).
    pub fn shown(self, idle: bool) -> Presence {
        if idle && self == Presence::Online {
            Presence::Away
        } else {
            self
        }
    }

    /// Nom (en français : traduit à l'affichage).
    pub fn label(self) -> &'static str {
        match self {
            Presence::Online => "En ligne",
            Presence::Away => "Absent",
            Presence::Busy => "Ne pas déranger",
            Presence::Invisible => "Invisible",
        }
    }

    pub fn code(self) -> u64 {
        self as u64
    }

    pub fn from_code(c: u64) -> Option<Presence> {
        Presence::ALL.get(c as usize).copied()
    }
}

/// Les deux façons d'habiller l'application.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LookMode {
    /// Fond noir et halos lumineux (thème prêt ou personnel)
    #[default]
    Halos,
    /// Une seule couleur, qui teinte le fond et les boutons
    Couleur,
    /// Fond clair, texte foncé ; la couleur choisie pour les boutons
    Clair,
}

/// Un halo posé par l'utilisateur : position en fraction de la fenêtre,
/// taille en pixels (pour une fenêtre de 620 px de haut), couleur RVB.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct Halo {
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub color: [u8; 3],
}

impl Default for Halo {
    fn default() -> Self {
        Halo { x: 0.5, y: 0.5, size: 420.0, color: [34, 211, 238] }
    }
}

/// Thème de halos créé par l'utilisateur.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct HaloTheme {
    pub name: String,
    pub halos: Vec<Halo>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Look {
    pub mode: LookMode,
    /// Thème personnel choisi (index dans `saved`) ; sinon le thème prêt `Settings::theme`
    pub custom: Option<usize>,
    /// Thèmes de halos enregistrés par l'utilisateur
    pub saved: Vec<HaloTheme>,
    /// Couleur de l'application (mode Couleur)
    pub color: [u8; 3],
}

impl Default for Look {
    fn default() -> Self {
        Look { mode: LookMode::Halos, custom: None, saved: Vec::new(), color: [96, 165, 250] }
    }
}

impl Look {
    /// Le thème personnel choisi, s'il existe encore.
    pub fn custom_theme(&self) -> Option<&HaloTheme> {
        self.custom.and_then(|i| self.saved.get(i))
    }
}

impl Default for Settings {
    fn default() -> Self {
        // Sans dossier Téléchargements connu : le dossier personnel, jamais un chemin relatif
        // (lancée au démarrage de Windows, l'application tourne depuis C:\Windows\System32)
        let dl = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.to_path_buf()).or_else(|| Some(d.home_dir().to_path_buf())))
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
            .unwrap_or_else(|| std::env::temp_dir())
            .join("Transfert Fichier");
        Settings {
            ask_each_time: false,
            download_dir: dl,
            invite_hours: 72,
            single_use_links: true,
            open_when_done: false,
            theme: Theme::Horizon,
            local_only: false,
            notifications: true,
            start_with_windows: false,
            context_menu: true,
            look: Look::default(),
            language: None,
            presence: Presence::Online,
        }
    }
}

pub fn default_config_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "TransfertFichier")
        .map(|d| d.config_dir().to_path_buf())
        .or_else(|| std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("TransfertFichier")))
        .unwrap_or_else(|| std::env::temp_dir().join("TransfertFichier"))
}

pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    // Écrit à côté, force l'écriture sur le disque, puis remplace : une coupure de
    // courant laisse l'ancienne ou la nouvelle version, jamais un fichier à moitié écrit.
    let tmp = path.with_extension("tmp");
    retry_locked(|| {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()
    })?;
    retry_locked(|| std::fs::rename(&tmp, path))?;
    Ok(())
}

/// Réessaie pendant 2 s quand le fichier est tenu un instant par un autre programme
/// (antivirus, sauvegarde, synchronisation OneDrive) au lieu d'échouer tout de suite.
fn retry_locked<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut tries = 0;
    loop {
        match f() {
            Err(e) if tries < 20 && (e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33))) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

fn load_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    // Un fichier momentanément illisible n'est pas un fichier absent : le prendre pour
    // vide ferait repartir d'une liste d'amis vide, enregistrée ensuite par-dessus
    let bytes = retry_locked(|| std::fs::read(path)).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(_) => {
            // Fichier abîmé : mis de côté (jamais écrasé) pour pouvoir le récupérer
            let mut backup = path.as_os_str().to_owned();
            backup.push(format!(".abime-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)));
            let _ = std::fs::rename(path, PathBuf::from(backup));
            None
        }
    }
}

impl Settings {
    pub fn load(dir: &Path) -> Settings {
        load_json(&dir.join("parametres.json")).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        write_atomic(&dir.join("parametres.json"), &serde_json::to_vec_pretty(self)?)
    }
}

// ------------------------------------------------------------------ Compte

/// Le compte de ce PC : la clé d'identité n'est lisible qu'avec le mot de passe.
#[derive(Serialize, Deserialize, Clone)]
pub struct Account {
    pub name: String,
    /// Sel Argon2 (hex)
    pub salt: String,
    /// Clé secrète de l'appareil chiffrée avec le mot de passe (hex)
    pub identity: String,
}

impl Account {
    pub fn load(dir: &Path) -> Option<Account> {
        load_json(&dir.join("compte.json"))
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        write_atomic(&dir.join("compte.json"), &serde_json::to_vec_pretty(self)?)
    }
}

// ------------------------------------------------------------------ Session mémorisée

#[derive(Serialize, Deserialize)]
pub struct SavedSession {
    pub name: String,
    /// Clé secrète de l'appareil (hex), protégée par Windows sur le disque
    pub secret: String,
    /// Fin de validité (secondes depuis 1970)
    pub expires: u64,
}

pub fn save_session(dir: &Path, s: &SavedSession) -> Result<()> {
    let plain = serde_json::to_vec(s)?;
    write_atomic(&dir.join("session.dat"), &protect(&plain)?)
}

pub fn load_session(dir: &Path) -> Option<SavedSession> {
    let b = std::fs::read(dir.join("session.dat")).ok()?;
    serde_json::from_slice(&unprotect(&b).ok()?).ok()
}

pub fn clear_session(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("session.dat"));
}

/// Chiffre avec DPAPI : seul ce compte Windows sur ce PC peut relire le fichier.
#[cfg(windows)]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, true)
}
#[cfg(windows)]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, false)
}

#[cfg(windows)]
fn dpapi(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY : pointeurs valides pendant l'appel ; la sortie allouée par Windows est copiée puis libérée.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(anyhow!("protection Windows indisponible"));
        }
        let v = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as HLOCAL);
        Ok(v)
    }
}

#[cfg(not(windows))]
fn protect(_: &[u8]) -> Result<Vec<u8>> {
    Err(anyhow!("« Rester connecté » n'est disponible que sous Windows"))
}
#[cfg(not(windows))]
fn unprotect(_: &[u8]) -> Result<Vec<u8>> {
    Err(anyhow!("non disponible"))
}

// ------------------------------------------------------------------ Amis et transferts en attente

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Friend {
    /// Clé publique de son appareil (hex)
    pub id: String,
    pub name: String,
    /// Numéro de sécurité comparé de vive voix
    pub verified: bool,
    /// Dernières adresses connues
    #[serde(default)]
    pub addr: PeerAddr,
    /// Nom choisi par nous pour cet ami (remplace le sien à l'affichage)
    #[serde(default)]
    pub alias: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RequestIn {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub addr: PeerAddr,
    /// Lien d'ami utilisé (hexadécimal) : retiré à l'acceptation s'il est à usage unique
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RequestOut {
    pub id: String,
    pub name: String,
    pub token: String,
    pub addr: PeerAddr,
    /// La demande est arrivée chez l'ami (en attente de sa réponse)
    #[serde(default)]
    pub delivered: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Invite {
    pub token: String,
    pub expires: u64,
    /// Création (secondes depuis 1970 ; 0 = ancienne version)
    #[serde(default)]
    pub created: u64,
}

/// Envoi pas encore terminé : repris au prochain démarrage.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SavedOut {
    pub id: u64,
    pub to: String,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// Mis en pause par nous
    #[serde(default)]
    pub paused: bool,
}

/// Message pour un ami hors ligne : il part à son retour, même après un redémarrage.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SavedLetter {
    pub to: String,
    pub letter: crate::net::Letter,
}

/// Liste dont les éléments illisibles sont ignorés un par un.
fn lenient_list<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Array(items) => items.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect(),
        _ => Vec::new(),
    })
}

/// Réception acceptée pas encore terminée : reprise au bon endroit.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SavedIn {
    pub id: u64,
    pub from: String,
    pub name: String,
    pub size: u64,
    pub dest: PathBuf,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub folder: Option<(u64, u64)>,
    /// Empreinte de la liste des fichiers proposée (hex)
    #[serde(default)]
    pub manifest: String,
    #[serde(default)]
    pub manifest_len: u32,
    #[serde(default)]
    pub paused: bool,
}

/// Transfert terminé (réussi ou non), gardé dans l'historique.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub id: u64,
    /// Fin du transfert (secondes depuis 1970)
    pub at: u64,
    /// Reçu (sinon envoyé)
    pub incoming: bool,
    pub peer: String,
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub folder: Option<(u64, u64)>,
    /// Terminé avec succès
    pub ok: bool,
    /// État en quelques mots (« Reçu de … », « Annulé », « Échec : … »)
    pub text: String,
    /// Fichier ou dossier reçu
    #[serde(default)]
    pub path: Option<PathBuf>,
}

/// Nombre d'entrées gardées dans l'historique.
pub const HISTORY_MAX: usize = 1000;

pub fn load_history(dir: &Path) -> Vec<HistoryEntry> {
    load_json(&dir.join("historique.json")).unwrap_or_default()
}

pub fn save_history(dir: &Path, h: &[HistoryEntry]) -> Result<()> {
    write_atomic(&dir.join("historique.json"), &serde_json::to_vec(h)?)
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    pub friends: Vec<Friend>,
    pub requests_in: Vec<RequestIn>,
    pub requests_out: Vec<RequestOut>,
    pub invites: Vec<Invite>,
    /// Appareils dont on a refusé ou retiré l'amitié
    pub blocked: Vec<String>,
    /// Date du refus de chaque appareil bloqué (secondes depuis 1970)
    pub blocked_at: std::collections::HashMap<String, u64>,
    pub outs: Vec<SavedOut>,
    pub ins: Vec<SavedIn>,
    /// Messages en attente d'un ami hors ligne
    /// (Un message illisible est ignoré seul, sans faire perdre le reste de l'état)
    #[serde(deserialize_with = "lenient_list")]
    pub outbox: Vec<SavedLetter>,
    /// Dernier port réseau utilisé (réutilisé au démarrage suivant)
    pub port: u16,
}

impl State {
    pub fn load(dir: &Path) -> State {
        load_json(&dir.join("etat.json")).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        write_atomic(&dir.join("etat.json"), &serde_json::to_vec_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-store-{tag}-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn statut() {
        assert_eq!(Presence::default(), Presence::Online);
        assert_eq!(Presence::Online.shown(true), Presence::Away);
        for p in Presence::ALL {
            assert_eq!(p.shown(false), p, "pas d'absence : statut inchangé");
            assert_eq!(Presence::from_code(p.code()), Some(p));
            assert!(!p.label().is_empty());
        }
        for p in [Presence::Away, Presence::Busy, Presence::Invisible] {
            assert_eq!(p.shown(true), p, "statut choisi exprès : gardé");
        }
        assert_eq!(Presence::from_code(4), None);
        assert_eq!(Presence::from_code(u64::MAX), None);
        let codes: std::collections::HashSet<u64> = Presence::ALL.iter().map(|p| p.code()).collect();
        assert_eq!(codes.len(), Presence::ALL.len());
    }

    #[test]
    fn reglages_par_defaut() {
        let s = Settings::default();
        assert!(s.download_dir.is_absolute(), "jamais un chemin relatif : {}", s.download_dir.display());
        assert!(s.download_dir.ends_with("Transfert Fichier"));
        assert_eq!(s.invite_hours, 72);
        assert!(s.single_use_links && s.context_menu && s.notifications);
        assert!(!s.ask_each_time && !s.local_only && !s.start_with_windows && !s.open_when_done);
        assert_eq!(s.presence, Presence::Online);
        assert_eq!(s.language, None);
        assert_eq!(s.look, Look::default());
        assert!(default_config_dir().is_absolute());
    }

    #[test]
    fn reglages_enregistres_puis_relus() {
        let d = temp("reglages");
        assert_eq!(Settings::load(&d), Settings::default(), "aucun fichier : réglages par défaut");
        let mut s = Settings::default();
        s.invite_hours = 5;
        s.single_use_links = false;
        s.presence = Presence::Busy;
        s.theme = Theme::Galaxie;
        s.language = Some(crate::i18n::Lang::Es);
        s.look.saved.push(HaloTheme { name: "Mon thème".into(), halos: vec![Halo::default()] });
        s.look.custom = Some(0);
        s.save(&d).unwrap();
        assert_eq!(Settings::load(&d), s);
        assert!(!d.join("parametres.tmp").exists(), "pas de fichier temporaire oublié");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reglages_partiels_ou_anciens() {
        let d = temp("anciens");
        std::fs::write(d.join("parametres.json"), r#"{"invite_hours": 5, "theme": "Dark", "inconnu": 1}"#).unwrap();
        let s = Settings::load(&d);
        assert_eq!(s.invite_hours, 5);
        assert_eq!(s.theme, Theme::Horizon, "ancien thème ramené au thème par défaut");
        assert!(s.single_use_links && s.context_menu, "réglage absent : valeur par défaut");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fichier_abime_mis_de_cote() {
        let d = temp("abime");
        std::fs::write(d.join("parametres.json"), b"{ pas du json").unwrap();
        assert_eq!(Settings::load(&d), Settings::default());
        assert!(!d.join("parametres.json").exists());
        let kept: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert!(kept.iter().any(|n| n.starts_with("parametres.json.abime-")), "{kept:?}");
        // L'état (amis) aussi : jamais écrasé sans copie
        std::fs::write(d.join("etat.json"), b"\x00\x01").unwrap();
        assert!(State::load(&d).friends.is_empty());
        assert!(std::fs::read_dir(&d).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("etat.json.abime-")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ecriture_atomique() {
        let d = temp("atomique");
        let p = d.join("sous").join("dossier").join("f.json");
        write_atomic(&p, b"un").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"un");
        write_atomic(&p, b"deux").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"deux");
        assert!(!p.with_extension("tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn theme_personnel() {
        let mut l = Look::default();
        assert!(l.custom_theme().is_none());
        l.saved.push(HaloTheme { name: "A".into(), halos: vec![] });
        l.custom = Some(0);
        assert_eq!(l.custom_theme().unwrap().name, "A");
        l.custom = Some(3);
        assert!(l.custom_theme().is_none(), "thème supprimé depuis : ignoré");
    }

    #[test]
    fn compte_etat_et_historique() {
        let d = temp("etat");
        assert!(Account::load(&d).is_none());
        Account { name: "alice".into(), salt: "00".into(), identity: "ab".into() }.save(&d).unwrap();
        let a = Account::load(&d).unwrap();
        assert_eq!((a.name.as_str(), a.salt.as_str(), a.identity.as_str()), ("alice", "00", "ab"));

        let mut st = State::default();
        st.friends.push(Friend { id: "f1".into(), name: "Bob".into(), verified: true, addr: PeerAddr::default(), alias: Some("Bobby".into()) });
        st.invites.push(Invite { token: "t".into(), expires: 9, created: 1 });
        st.blocked_at.insert("x".into(), 42);
        st.port = 4242;
        st.save(&d).unwrap();
        let back = State::load(&d);
        assert_eq!(back.friends[0].alias.as_deref(), Some("Bobby"));
        assert_eq!(back.invites[0].expires, 9);
        assert_eq!(back.blocked_at.get("x"), Some(&42));
        assert_eq!(back.port, 4242);

        assert!(load_history(&d).is_empty());
        let h = HistoryEntry { id: 1, at: 2, incoming: true, peer: "bob".into(), name: "a.txt".into(), size: 3, folder: None, ok: true, text: "Reçu".into(), path: None };
        save_history(&d, &[h.clone(), h.clone()]).unwrap();
        assert_eq!(load_history(&d), vec![h.clone(), h]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn etat_d_une_ancienne_version() {
        let d = temp("ancien-etat");
        // Champs ajoutés depuis (jeton de la demande, alias, port…) absents
        let old = r#"{"friends":[{"id":"f","name":"Bob","verified":false}],
            "requests_in":[{"id":"r","name":"Zoé"}],
            "invites":[{"token":"t","expires":5}]}"#;
        std::fs::write(d.join("etat.json"), old).unwrap();
        let s = State::load(&d);
        assert_eq!(s.friends[0].alias, None);
        assert_eq!(s.requests_in[0].token, None);
        assert_eq!(s.invites[0].created, 0);
        assert_eq!(s.port, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn session_protegee_par_windows() {
        let d = temp("session");
        assert!(load_session(&d).is_none());
        save_session(&d, &SavedSession { name: "alice".into(), secret: "abcd".into(), expires: 99 }).unwrap();
        let raw = std::fs::read(d.join("session.dat")).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("abcd"), "la clé n'est pas lisible sur le disque");
        let s = load_session(&d).unwrap();
        assert_eq!((s.name.as_str(), s.secret.as_str(), s.expires), ("alice", "abcd", 99));
        // Fichier remplacé par n'importe quoi : ignoré
        std::fs::write(d.join("session.dat"), b"bidon").unwrap();
        assert!(load_session(&d).is_none());
        clear_session(&d);
        assert!(!d.join("session.dat").exists());
        clear_session(&d);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn messages_en_attente_enregistres() {
        let d = temp("outbox");
        let letter = crate::net::Letter { title: "Billets".into(), body: "Ligne 1\nLigne 2 — é".into(), items: vec![7, 9] };
        let st = State { outbox: vec![SavedLetter { to: "ab".repeat(32), letter: letter.clone() }, SavedLetter { to: "cd".repeat(32), letter: Default::default() }], ..Default::default() };
        st.save(&d).unwrap();
        let back = State::load(&d);
        assert_eq!(back.outbox, st.outbox);
        assert_eq!(back.outbox[0].letter, letter);
        // Ancien fichier sans file d'attente : vide, le reste est lu
        std::fs::write(d.join("etat.json"), r#"{"port": 4242}"#).unwrap();
        let old = State::load(&d);
        assert!(old.outbox.is_empty());
        assert_eq!(old.port, 4242);
        // Message abîmé : lui seul est ignoré, les amis et le reste sont gardés
        let good = serde_json::to_value(&st.outbox[0]).unwrap();
        let raw = serde_json::json!({"port": 1, "friends": [], "outbox": [{"to": 3}, good, "x", {"to": "ab", "letter": {"t": 5}}]});
        std::fs::write(d.join("etat.json"), raw.to_string()).unwrap();
        let st2 = State::load(&d);
        assert_eq!(st2.port, 1);
        assert_eq!(st2.outbox, vec![st.outbox[0].clone()]);
        assert!(!d.join("etat.json").with_extension("json.abime").exists());
        // Pas une liste du tout : vide
        std::fs::write(d.join("etat.json"), r#"{"port": 2, "outbox": {"a": 1}}"#).unwrap();
        let st3 = State::load(&d);
        assert_eq!((st3.port, st3.outbox.len()), (2, 0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mode_clair_enregistre() {
        let d = temp("clair");
        let mut s = Settings::default();
        s.look.mode = LookMode::Clair;
        s.look.color = [1, 2, 3];
        s.save(&d).unwrap();
        let back = Settings::load(&d);
        assert_eq!(back.look.mode, LookMode::Clair);
        assert_eq!(back.look.color, [1, 2, 3]);
        assert_ne!(LookMode::Clair, LookMode::Couleur);
        assert_eq!(LookMode::default(), LookMode::Halos);
        let _ = std::fs::remove_dir_all(&d);
    }
}
