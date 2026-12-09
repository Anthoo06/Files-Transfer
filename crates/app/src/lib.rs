//! Application de bureau SendDirect (interface egui).
//!
//! Toute la logique (réseau, chiffrement, fichiers) est dans `tf-core` :
//! l'interface lit le `Model` partagé et envoie des `Cmd`.

pub mod notify;
pub mod theme;
pub mod update;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Pos2, RichText, Sense, Stroke, StrokeKind, UiBuilder};
use tf_core::i18n::{self, tr, trf};
use tf_core::{fmt_duration, fmt_size, Cmd, ConnState, Core, Dir, FriendView, TextView, Halo, HaloTheme, KeyStatus, Lang, LookMode, Me, Presence, RequestView, Settings, Status, Theme, TransferView};
use theme::{title_font, with_alpha, Dot, Palette, Scene};

/// Éditeur de halos : l'application s'affiche en image, chaque clic pose un halo.
struct HaloEditor {
    halos: Vec<Halo>,
    /// Halo choisi (sa couleur et sa taille se règlent)
    selected: Option<usize>,
    /// Halo déplacé à la souris
    dragging: Option<usize>,
    name: String,
    /// Thème personnel modifié (sinon un nouveau thème est créé)
    editing: Option<usize>,
}

const NOTICE_SECS: f32 = 6.0;

/// Lance l'application (dossier de configuration : `TF_CONFIG`, sinon celui de l'utilisateur).
pub fn run() -> eframe::Result {
    let config_dir = std::env::var_os("TF_CONFIG").map(PathBuf::from).unwrap_or_else(tf_core::store::default_config_dir);
    // Langue choisie (sinon celle de Windows) dès le début : le message « déjà ouvert » l'utilise
    let early = Settings::load(&config_dir);
    i18n::set(early.language.unwrap_or_else(system_lang));
    // Une seule fenêtre à la fois : deux copies écriraient l'une sur l'autre
    install_crash_hook(config_dir.clone());
    // Clic droit « Envoyer avec SendDirect » : le fichier est déposé pour la fenêtre
    // ouverte (Windows lance une copie par fichier choisi)
    let to_send = send_args();
    if !to_send.is_empty() {
        let text = to_send.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
        drop_file(&config_dir, "txt", &text);
    }
    // Bouton d'une notification (« Accepter », « Refuser ») : transmis à la fenêtre ouverte
    let action = std::env::args().skip_while(|a| a != notify::ACTION_ARG).nth(1);
    if let Some(a) = &action {
        drop_file(&config_dir, "act", a);
    }
    // Juste après une mise à jour, l'ancienne version finit de se fermer : on l'attend
    let after_update = std::env::args().any(|a| a == update::AFTER_UPDATE);
    let mut lock = single_instance(&config_dir);
    for _ in 0..if after_update { 80 } else { 0 } {
        if lock.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
        lock = single_instance(&config_dir);
    }
    let Some(_lock) = lock else {
        // Déjà ouverte (même réduite ou cachée derrière) : on la montre
        // (« Refuser » se fait sans montrer la fenêtre)
        if action.as_deref().is_some_and(|a| a.contains("/refuser/")) || notify::focus_other_instance() || !to_send.is_empty() || action.is_some() {
            return Ok(());
        }
        rfd::MessageDialog::new()
            .set_title("SendDirect")
            .set_description(tr("SendDirect est déjà ouvert. Retrouvez-le dans la barre des tâches."))
            .set_level(rfd::MessageLevel::Info)
            .show();
        return Ok(());
    };
    // Lancement au démarrage : chemin remis à jour (l'application a pu être déplacée)
    // (Version du Store : c'est Windows qui gère le démarrage, via le paquet)
    if !update::store_install() && early.start_with_windows {
        let _ = notify::set_autostart(true);
    }
    // (TF_SANS_MAJ : essais, rien n'est inscrit dans Windows)
    if !update::store_install() && std::env::var_os("TF_SANS_MAJ").is_none() {
        let _ = notify::register_actions();
        let _ = notify::set_start_menu(true);
    }
    if !update::store_install() && early.context_menu && std::env::var_os("TF_SANS_MAJ").is_none() {
        let _ = notify::set_context_menu(true, tr("Envoyer avec SendDirect"));
    }
    eframe::run_native(
        "Transfert Fichier",
        native_options(),
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let core = Core::start(config_dir, Arc::new(move || ctx.request_repaint()));
            Ok(Box::new(App::new(&cc.egui_ctx, core)))
        }),
    )
}

/// Fichiers et dossiers passés par le clic droit (`--envoyer chemin`).
fn send_args() -> Vec<PathBuf> {
    let args: Vec<String> = std::env::args().collect();
    args.windows(2).filter(|w| w[0] == notify::SEND_ARG).map(|w| PathBuf::from(&w[1])).filter(|p| p.exists()).collect()
}

/// Dossier où les copies lancées par le clic droit déposent leurs chemins.
fn inbox(config_dir: &Path) -> PathBuf {
    config_dir.join("a-envoyer")
}

/// Dépose `text` pour la fenêtre ouverte (`ext` : « txt » chemins, « act » bouton).
fn drop_file(config_dir: &Path, ext: &str, text: &str) {
    let dir = inbox(config_dir);
    let _ = std::fs::create_dir_all(&dir);
    let name = format!("{}-{}.{ext}", SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0), std::process::id());
    // Écrit à côté puis renommé : jamais lu à moitié
    let tmp = dir.join(format!("{name}.part"));
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(name));
    }
}

/// Chemins déposés par le clic droit et boutons de notification (lus puis effacés).
fn take_dropped(config_dir: &Path) -> (Vec<PathBuf>, Vec<String>) {
    let Ok(rd) = std::fs::read_dir(inbox(config_dir)) else { return Default::default() };
    let (mut paths, mut actions) = (Vec::new(), Vec::new());
    for e in rd.flatten() {
        let p = e.path();
        let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("").to_string();
        if ext == "txt" || ext == "act" {
            if let Ok(t) = std::fs::read_to_string(&p) {
                if ext == "txt" {
                    paths.extend(t.lines().filter(|l| !l.is_empty()).map(PathBuf::from).filter(|p| p.exists()));
                } else {
                    actions.push(t);
                }
            }
            let _ = std::fs::remove_file(&p);
        }
    }
    (paths, actions)
}

/// `senddirect:verbe/<id>/<clé>` → (verbe, id), seulement avec la bonne clé.
fn parse_action<'a>(url: &'a str, key: &str) -> Option<(&'a str, u64)> {
    let rest = url.trim().trim_matches('"').trim_end_matches('/');
    let rest = rest.strip_prefix(notify::SCHEME)?.strip_prefix(':')?;
    let parts: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    let [verb, id, k] = parts[..] else { return None };
    (k == key && matches!(verb, "accepter" | "refuser" | "ouvrir")).then_some(())?;
    Some((verb, id.parse().ok()?))
}

#[cfg(test)]
mod tests_actions {
    use super::*;

    #[test]
    fn boutons_de_notification() {
        assert_eq!(parse_action("senddirect:accepter/42/abc", "abc"), Some(("accepter", 42)));
        assert_eq!(parse_action("senddirect:refuser/7/abc/", "abc"), Some(("refuser", 7)));
        assert_eq!(parse_action("\"senddirect://ouvrir/7/abc\"", "abc"), Some(("ouvrir", 7)));
        // Mauvaise clé (adresse venue d'un site web, ou d'une session précédente)
        assert_eq!(parse_action("senddirect:accepter/42/xyz", "abc"), None);
        assert_eq!(parse_action("senddirect:effacer/42/abc", "abc"), None);
        assert_eq!(parse_action("autre:accepter/42/abc", "abc"), None);
        assert_eq!(parse_action("senddirect:accepter/x/abc", "abc"), None);
        assert_ne!(random_key(), random_key());
    }

    #[test]
    fn liens_web() {
        assert_eq!(web_link(" https://exemple.fr/a?b=1 "), Some("https://exemple.fr/a?b=1"));
        assert_eq!(web_link("voici https://exemple.fr/album."), Some("https://exemple.fr/album"));
        assert_eq!(web_link("pas de lien"), None);
        assert_eq!(web_link("file:///C:/Windows"), None);
        assert_eq!(web_link("https://a.fr\" & calc"), None);
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-app-{tag}-{:x}", rand_u64()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn rand_u64() -> u64 {
        u64::from_str_radix(&random_key()[..16], 16).unwrap()
    }

    #[test]
    fn depot_par_le_clic_droit() {
        let cfg = temp("depot");
        assert_eq!(take_dropped(&cfg), (vec![], vec![]), "rien encore");
        let f1 = cfg.join("photo.jpg");
        std::fs::write(&f1, b"x").unwrap();
        drop_file(&cfg, "txt", &format!("{}\n\n{}\n", f1.display(), cfg.join("disparu.txt").display()));
        drop_file(&cfg, "act", "senddirect:accepter/1/k");
        // Fichier en cours d'écriture (.part) ou inconnu : ignoré
        std::fs::write(inbox(&cfg).join("x.part"), b"").unwrap();
        std::fs::write(inbox(&cfg).join("autre.bin"), b"").unwrap();
        let (paths, actions) = take_dropped(&cfg);
        assert_eq!(paths, vec![f1], "les chemins disparus sont ignorés");
        assert_eq!(actions, vec!["senddirect:accepter/1/k".to_string()]);
        assert_eq!(take_dropped(&cfg), (vec![], vec![]), "lus une seule fois");
        let _ = std::fs::remove_dir_all(&cfg);
    }

    #[test]
    fn boutons_refuses() {
        for url in [
            "senddirect:accepter/42",
            "senddirect:accepter/42/abc/plus",
            "senddirect:accepter/99999999999999999999/abc",
            "senddirect:Accepter/42/abc",
            "senddirect:accepter//abc",
            "senddirect:",
            "",
            "senddirectx:accepter/42/abc",
        ] {
            assert_eq!(parse_action(url, "abc"), None, "{url}");
        }
        assert_eq!(parse_action("senddirect:accepter/42/", ""), None, "clé vide");
        assert_eq!(parse_action(" senddirect:ouvrir/0/abc ", "abc"), Some(("ouvrir", 0)));
        assert_eq!(parse_action(&format!("senddirect:refuser/{}/abc", u64::MAX), "abc"), Some(("refuser", u64::MAX)));
    }

    #[test]
    fn cle_des_boutons() {
        let k = random_key();
        assert_eq!(k.len(), 32);
        assert!(k.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn liens_web_dans_un_texte() {
        assert_eq!(web_link("(voir https://exemple.fr/a)"), Some("https://exemple.fr/a"));
        assert_eq!(web_link("voir https://exemple.fr/a)."), Some("https://exemple.fr/a"));
        assert_eq!(web_link("« https://exemple.fr/b »"), Some("https://exemple.fr/b"));
        assert_eq!(web_link("http://site.fr/x, et https://autre.fr/y"), Some("http://site.fr/x"), "le premier lien");
        assert_eq!(web_link("https://"), None);
        assert_eq!(web_link("https://a"), None, "trop court");
        assert_eq!(web_link("https://a.fr/<script>"), None);
        assert_eq!(web_link("HTTPS://EXEMPLE.FR"), None);
        assert_eq!(web_link(""), None);
    }

    #[test]
    fn petits_textes() {
        assert_eq!(lower_first("Échec : disque"), "échec : disque");
        assert_eq!(lower_first(""), "");
        assert_eq!(lower_first("a"), "a");
        assert_eq!(short_path(Path::new(r"C:\a\b.txt")), r"C:\a\b.txt");
        let long = Path::new(r#"C:\Users\quelqu'un\Documents\Projets\2026\rapport final.pdf"#);
        let s = short_path(long);
        assert!(s.starts_with('…') && s.ends_with("rapport final.pdf") && s.chars().count() == 33, "{s}");
        assert_eq!(rgb([1, 2, 3]), Color32::from_rgb(1, 2, 3));
    }

    #[test]
    fn halos_sous_la_souris() {
        let screen = egui::Rect::from_min_size(pos2(100.0, 50.0), vec2(1000.0, 500.0));
        let h = |x: f32, y: f32| Halo { x, y, ..Halo::default() };
        let halos = [h(0.5, 0.5), h(0.51, 0.5), h(0.1, 0.1)];
        assert_eq!(halo_pos(&halos[0], screen), pos2(600.0, 300.0));
        assert_eq!(halo_at(&halos, screen, pos2(611.0, 300.0)), Some(1), "le plus proche");
        assert_eq!(halo_at(&halos, screen, pos2(200.0, 100.0)), Some(2));
        assert_eq!(halo_at(&halos, screen, pos2(900.0, 500.0)), None);
        assert_eq!(halo_at(&[], screen, pos2(600.0, 300.0)), None);
    }

    #[test]
    fn etat_affiche_de_chaque_transfert() {
        let p = theme::Palette::of(tf_core::Theme::Horizon);
        let mk = |status: Status, dir: Dir, text: &str, paused_me: bool| {
            let t = TransferView {
                id: 1,
                dir,
                peer: "bob".into(),
                name: "a.txt".into(),
                size: 1,
                progress: Default::default(),
                status,
                text: text.into(),
                stop_stage: 0,
                path: None,
                started: None,
                elapsed: None,
                start_bytes: 0,
                folder: None,
                paused_me,
                can_pause: false,
            };
            status_text(&p, &t)
        };
        assert_eq!(mk(Status::Waiting, Dir::Out, "", false).0, "en attente de son accord");
        assert_eq!(mk(Status::Incoming, Dir::In, "", false).0, "veut vous l'envoyer");
        assert_eq!(mk(Status::Transferring, Dir::Out, "", false).0, "");
        assert_eq!(mk(Status::Paused, Dir::Out, "", true).0, "en pause");
        assert_eq!(mk(Status::Paused, Dir::Out, "", false).0, "mis en pause par bob");
        let full = mk(Status::Paused, Dir::In, "Disque plein : libérez de la place", true);
        assert_eq!(full, ("disque plein : libérez de la place".to_string(), p.danger));
        assert_eq!(mk(Status::Done, Dir::In, "", false), ("terminé, vérifié".to_string(), p.accent));
        assert_eq!(mk(Status::Done, Dir::Out, "", false).0, "reçu et vérifié");
        assert_eq!(mk(Status::Failed, Dir::In, "Échec : disque", false).0, "échec : disque", "pas de « échec : Échec »");
        assert_eq!(mk(Status::Failed, Dir::In, "réseau coupé", false).0, "échec : réseau coupé");
        assert_eq!(mk(Status::Failed, Dir::In, "", false).0, "échec");
        assert_eq!(mk(Status::Declined, Dir::Out, "", false).1, p.warn);
        assert_eq!(mk(Status::Cancelled, Dir::Out, "", false).1, p.muted);
        assert_eq!(mk(Status::Interrupted, Dir::Out, "", false).1, p.warn);
    }

    #[test]
    fn dates_dans_l_annee() {
        let jan1 = 19_723 * 86_400 + 15 * 3600; // 1er janvier 2024, 15 h
        assert_eq!(fmt_when(jan1 + 31 * 86_400, jan1 + 100 * 86_400, 0, 0), "1 févr. 15:00");
        assert_eq!(fmt_when(jan1 - 3600 * 15, jan1, 0, 0), "aujourd'hui 00:00");
        assert_eq!(fmt_when(jan1 - 3600 * 15 - 1, jan1, 0, 0), "hier 23:59");
        assert_eq!(fmt_when(jan1, jan1, -16 * 3600, -16 * 3600), "aujourd'hui 23:00", "fuseau négatif");
    }

    #[test]
    fn nouveau_nom_d_un_ami() {
        // Rien ne change : même nom, espaces autour, ou vide sans surnom
        assert_eq!(new_alias("gab", None, "gab"), None);
        assert_eq!(new_alias("  gab  ", None, "gab"), None);
        assert_eq!(new_alias("", None, "gab"), None);
        assert_eq!(new_alias("   ", None, "gab"), None);
        assert_eq!(new_alias("Gaby", Some("Gaby"), "gab"), None);
        // Nouveau surnom (nettoyé des espaces)
        assert_eq!(new_alias("Gaby", None, "gab"), Some("Gaby".into()));
        assert_eq!(new_alias("  Gabriel ", Some("Gaby"), "gab"), Some("Gabriel".into()));
        // Vide avec un surnom : on reprend son propre nom
        assert_eq!(new_alias("", Some("Gaby"), "gab"), Some(String::new()));
        // Taper son vrai nom enlève aussi le surnom
        assert_eq!(new_alias("gab", Some("Gaby"), "gab"), Some("gab".into()));
        // La casse compte
        assert_eq!(new_alias("Gab", None, "gab"), Some("Gab".into()));
    }

    #[test]
    fn choix_du_menu_des_amis() {
        let all = [FriendChoice::Rename, FriendChoice::Security, FriendChoice::Remove];
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                assert_eq!(a == b, i == j);
            }
        }
        assert_eq!(format!("{:?}", FriendChoice::Remove), "Remove");
    }
}

/// Clé tirée au hasard à chaque lancement : seules les notifications de cette
/// session peuvent accepter ou refuser (pas une adresse `senddirect:` venue d'ailleurs).
fn random_key() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

/// Tout plantage écrit un rapport (message, endroit, pile d'appels) dans le dossier de configuration.
fn install_crash_hook(config_dir: PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("sans nom").to_string();
        let message = tf_core::panic_text(info.payload());
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let trace = std::backtrace::Backtrace::force_capture();
        let what = format!("Fil d'exécution : {thread}\nErreur : {message}\nEndroit : {place}\n\nPile d'appels :\n{trace}");
        tf_core::journal::crash_report(&config_dir, update::VERSION, &what);
        tf_core::journal::log(&config_dir, &format!("PLANTAGE ({thread}) : {message} à {place}"));
        default(info);
    }));
}

/// Fichier verrou tenu ouvert (sans partage) pendant toute la vie de l'application.
fn single_instance(dir: &Path) -> Option<std::fs::File> {
    let _ = std::fs::create_dir_all(dir);
    let mut o = std::fs::OpenOptions::new();
    o.create(true).truncate(false).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    match o.open(dir.join("instance.lock")) {
        Ok(f) => Some(f),
        // Dossier inaccessible pour une autre raison : on ne bloque pas le lancement
        Err(e) if e.raw_os_error() == Some(32) => None,
        Err(_) => Some(std::fs::File::open(std::env::current_exe().ok()?).ok()?),
    }
}

pub fn native_options() -> eframe::NativeOptions {
    let icon = egui::IconData { rgba: notify::icon_rgba(64), width: 64, height: 64 };
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SendDirect")
            .with_icon(Arc::new(icon))
            .with_inner_size([1060.0, 720.0])
            .with_min_inner_size([820.0, 560.0])
            .with_drag_and_drop(true),
        ..Default::default()
    }
}

// ------------------------------------------------------------------ Instantané du modèle

/// Copie de ce dont l'interface a besoin, pour ne pas garder le verrou pendant le dessin.
struct View {
    conn: ConnState,
    account: Option<String>,
    me: Option<Me>,
    busy: bool,
    auth_error: Option<String>,
    friends: Vec<FriendView>,
    requests_in: Vec<RequestView>,
    requests_out: Vec<(String, bool, String)>,
    transfers: Vec<TransferView>,
    invite: Option<(String, u64)>,
    notices: Vec<(String, bool, f32)>,
    texts: Vec<TextView>,
    settings: Settings,
    /// Statut vu par les amis (« Absent » automatique compris)
    shown: Presence,
    fatal: Option<String>,
    /// Copié seulement quand la fenêtre d'historique est ouverte
    history: Vec<tf_core::HistoryEntry>,
}

// ------------------------------------------------------------------ Application

pub struct App {
    core: Core,
    p: Palette,
    /// Fond peint derrière l'interface (couleur et halos)
    scene: Scene,
    /// Style egui déjà réglé pour `p`
    styled: bool,
    // Connexion
    user: String,
    pass: String,
    pass2: String,
    remember: bool,
    // Écran principal
    /// Destinataires choisis (identifiants des amis)
    selected: Vec<String>,
    /// Message en cours d'écriture (comme un mail) : titre, description, pièces jointes
    text_title: String,
    text_draft: String,
    attach: Vec<PathBuf>,
    add_input: String,
    friends_open: bool,
    adding: bool,
    /// Clé des boutons de notification de cette session (voir `random_key`)
    action_key: String,
    /// Dernière lecture des fichiers déposés par le clic droit, et lecture rapprochée jusqu'à
    inbox_at: Instant,
    inbox_until: Instant,
    details: Option<String>,
    confirm_remove: Option<String>,
    /// Nom affiché en cours de saisie (ami concerné, texte)
    rename: Option<(String, String)>,
    /// Fenêtre « Renommer » ouverte depuis le menu « ••• » : (ami, nom tapé)
    rename_box: Option<(String, String)>,
    /// Démo : menu « ••• » à ouvrir pour cet ami
    open_menu: Option<String>,
    // Paramètres
    settings_open: bool,
    draft: Option<Settings>,
    pwd_old: String,
    pwd_new: String,
    pwd_new2: String,
    /// Onglet affiché : 0 Général, 1 Apparence, 2 Compte
    settings_tab: usize,
    /// Éditeur de halos ouvert (depuis Paramètres › Apparence)
    editor: Option<HaloEditor>,
    updates: Option<update::Updater>,
    // Historique
    history_open: bool,
    history_filter: String,
    confirm_clear_history: bool,
    /// Notifications Windows (absentes en démonstration)
    notifier: Option<notify::Notifier>,
    /// Veille du PC retenue (transfert en cours)
    awake: bool,
    /// Fermeture demandée pendant un transfert : on demande confirmation
    confirm_close: bool,
    /// Fermeture confirmée : on ne redemande plus
    close_ok: bool,
    /// Dossiers montrés récemment (« Afficher le dossier quand un fichier est reçu ») :
    /// vingt fichiers reçus d'un coup n'ouvrent pas vingt fenêtres
    revealed: Vec<(PathBuf, Instant)>,
    /// Choix du statut ouvert depuis l'avatar (et place de l'avatar)
    status_menu: bool,
    status_at: egui::Rect,
}

impl App {
    pub fn new(ctx: &egui::Context, core: Core) -> App {
        theme::install_fonts(ctx);
        // TF_SANS_MAJ : pas de vérification (démo, tests) ; version du Store : il s'en charge
        let updates = (std::env::var_os("TF_SANS_MAJ").is_none() && !update::store_install()).then(|| {
            let c = ctx.clone();
            update::Updater::start(Arc::new(move || c.request_repaint()))
        });
        // Lancée par Windows à l'ouverture de session : discrète, dans la barre des tâches
        if std::env::args().any(|a| a == notify::STARTUP_ARG) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let notifier = std::env::var_os("TF_SANS_MAJ").is_none().then(|| {
            let c = ctx.clone();
            notify::Notifier::start(Arc::new(move || c.request_repaint()))
        });
        // Absent automatique : PC inutilisé depuis 10 minutes
        if std::env::var_os("TF_SANS_MAJ").is_none() {
            let c = core.clone();
            let _ = std::thread::Builder::new().name("absence".into()).spawn(move || watch_idle(c));
        }
        let app = App {
            notifier,
            updates,
            core,
            p: Palette::of(Theme::Horizon),
            scene: theme::preset(Theme::Horizon).1,
            styled: false,
            user: String::new(),
            pass: String::new(),
            pass2: String::new(),
            remember: true,
            selected: Vec::new(),
            text_title: String::new(),
            text_draft: String::new(),
            attach: Vec::new(),
            add_input: String::new(),
            friends_open: false,
            adding: false,
            action_key: random_key(),
            inbox_at: Instant::now() - Duration::from_secs(1),
            inbox_until: Instant::now() + Duration::from_secs(3),
            details: None,
            confirm_remove: None,
            rename: None,
            rename_box: None,
            open_menu: None,
            settings_open: false,
            draft: None,
            pwd_old: String::new(),
            pwd_new: String::new(),
            pwd_new2: String::new(),
            settings_tab: 0,
            editor: None,
            revealed: Vec::new(),
            history_open: false,
            history_filter: String::new(),
            confirm_clear_history: false,
            awake: false,
            confirm_close: false,
            close_ok: false,
            status_menu: false,
            status_at: egui::Rect::NOTHING,
        };
        // Le lancement précédent s'est mal terminé : on le signale une fois
        let reports = tf_core::journal::new_reports(app.core.config_dir());
        if !reports.is_empty() {
            // (Pas forcément une fermeture : une erreur rattrapée écrit aussi un rapport)
            app.local_notice("Un problème est survenu lors de la dernière utilisation. Un rapport a été enregistré (Paramètres › Compte).", true);
        }
        app
    }

    fn snapshot(&mut self) -> View {
        let core = self.core.clone();
        let mut m = core.lock();
        let received = std::mem::take(&mut m.just_received);
        let now = Instant::now();
        if m.settings.open_when_done {
            // Une fenêtre par dossier, au plus toutes les 30 s (sur le dernier fichier reçu)
            self.revealed.retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(30));
            for p in received.iter().rev() {
                let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
                if !self.revealed.iter().any(|(d, _)| *d == dir) {
                    reveal(p);
                    self.revealed.push((dir, now));
                }
            }
        }
        View {
            conn: m.conn.clone(),
            account: m.account.clone(),
            me: m.me.clone(),
            busy: m.busy,
            auth_error: m.auth_error.clone(),
            friends: m.friends.clone(),
            requests_in: m.requests_in.clone(),
            requests_out: m.requests_out.clone(),
            transfers: m.transfers.clone(),
            invite: m.invite.clone(),
            notices: m
                .notices
                .iter()
                .map(|n| (n.text.clone(), n.error, now.duration_since(n.at).as_secs_f32()))
                .filter(|n| n.2 < NOTICE_SECS)
                .collect(),
            texts: m.texts.clone(),
            settings: m.settings.clone(),
            shown: m.settings.presence.shown(m.idle),
            fatal: m.fatal.clone(),
            history: if self.history_open { m.history.clone() } else { Vec::new() },
        }
    }

    /// Applique la palette du thème si elle a changé.
    fn apply_theme(&mut self, ctx: &egui::Context, (p, scene): (Palette, Scene)) {
        if !self.styled || p != self.p {
            theme::apply_style(ctx, &p);
            self.styled = true;
        }
        self.p = p;
        self.scene = scene;
    }

    /// Démo : ouvre Paramètres › Apparence avec ces réglages.
    #[doc(hidden)]
    pub fn demo_appearance(&mut self, settings: Settings) {
        self.settings_open = true;
        self.settings_tab = 1;
        self.draft = Some(settings);
        self.editor = None;
    }

    /// Démo : ouvre un panneau (« general », « apparence », « compte », « historique »,
    /// « ami:<nom> ») ou ferme tout (« rien »).
    #[doc(hidden)]
    pub fn demo_panel(&mut self, panel: &str) {
        self.settings_open = false;
        self.history_open = false;
        self.details = None;
        self.editor = None;
        self.rename_box = None;
        self.confirm_remove = None;
        let id_of = |app: &Self, name: &str| app.core.lock().friends.iter().find(|f| f.name == name).map(|f| f.id.clone());
        match panel {
            p if p.starts_with("menu:") => {
                self.friends_open = true;
                self.open_menu = id_of(self, &p[5..]);
            }
            p if p.starts_with("renommer:") => {
                self.rename_box = id_of(self, &p[9..]).map(|id| (id, "Gaby".to_string()));
            }
            p if p.starts_with("supprimer:") => self.confirm_remove = id_of(self, &p[10..]),
            "general" | "apparence" | "compte" => {
                self.settings_open = true;
                self.settings_tab = ["general", "apparence", "compte"].iter().position(|t| *t == panel).unwrap_or(0);
            }
            "historique" => self.history_open = true,
            p if p.starts_with("ami:") => {
                let name = &p[4..];
                self.details = self.core.lock().friends.iter().find(|f| f.name == name).map(|f| f.id.clone());
            }
            _ => {}
        }
    }

    /// Démo : ouvre l'éditeur de halos avec ces halos (le premier choisi).
    #[doc(hidden)]
    pub fn demo_editor(&mut self, halos: Vec<Halo>) {
        self.settings_open = true;
        self.settings_tab = 1;
        self.editor = Some(HaloEditor { selected: (!halos.is_empty()).then_some(0), halos, dragging: None, name: tr("Mon thème").into(), editing: None });
    }

    /// Sélectionne un ami (utilisé par la démo).
    pub fn select(&mut self, name: &str) {
        self.selected = self.core.lock().friends.iter().filter(|f| name.split('+').any(|n| n == f.name)).map(|f| f.id.clone()).collect();
    }

    /// Ouvre ou ferme le panneau d'amis (utilisé par la démo).
    pub fn open_friends(&mut self, open: bool, adding: bool) {
        self.friends_open = open;
        self.adding = adding;
    }

    /// Démo : affiche le bandeau de mise à jour (fausse version, sans réseau).
    #[doc(hidden)]
    pub fn demo_update(&mut self, ctx: &egui::Context) {
        let c = ctx.clone();
        self.updates = Some(update::Updater::demo(Arc::new(move || c.request_repaint())));
    }

    /// Démo : message en cours d'écriture (titre, description, pièces jointes) ; `None` : fermé.
    #[doc(hidden)]
    pub fn demo_text(&mut self, draft: Option<(String, String, Vec<PathBuf>)>) {
        let (title, body, attach) = draft.unwrap_or_default();
        (self.text_title, self.text_draft, self.attach) = (title, body, attach);
    }

    /// Démo : ouvre ou ferme le choix du statut.
    #[doc(hidden)]
    pub fn demo_status_menu(&mut self, open: bool) {
        self.status_menu = open;
    }

    pub fn open_settings(&mut self, open: bool) {
        self.settings_open = open;
        if !open {
            self.editor = None;
        }
    }

    pub fn core(&self) -> &Core {
        &self.core
    }

    fn local_notice(&self, text: &str, error: bool) {
        let mut m = self.core.lock();
        m.notices.push(tf_core::Notice { text: text.into(), error, at: Instant::now() });
        if m.notices.len() > 8 {
            m.notices.remove(0);
        }
    }
}

impl eframe::App for App {
    /// Appelé même fenêtre réduite (contrairement à `ui`) : les demandes sont signalées tout de suite.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Clic droit « Envoyer avec SendDirect » : le fichier devient une pièce jointe
        if self.inbox_at.elapsed() > Duration::from_millis(400) {
            self.inbox_at = Instant::now();
            let (dropped, actions) = take_dropped(self.core.config_dir());
            for a in actions {
                self.notification_action(ctx, &a);
            }
            if !dropped.is_empty() {
                self.add_attachments(dropped);
                self.inbox_until = Instant::now() + Duration::from_secs(3);
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        // (Explorateur : une copie par fichier, elles arrivent les unes après les autres)
        if Instant::now() < self.inbox_until {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
        let (attention, alerts, notify_on, moving, busy) = {
            let mut m = self.core.lock();
            let moving = m.transfers.iter().any(|t| t.status == Status::Transferring);
            let busy = m.transfers.iter().any(|t| matches!(t.status, Status::Transferring | Status::Accepted));
            // Ne pas déranger : ni notification ni clignotement
            let quiet = m.settings.presence == Presence::Busy;
            (std::mem::take(&mut m.attention) && !quiet, std::mem::take(&mut m.alerts), m.settings.notifications && !quiet, moving, busy)
        };
        // Pas de mise en veille pendant qu'un transfert avance (elle le couperait)
        if moving != self.awake {
            notify::keep_awake(moving);
            self.awake = moving;
        }
        // Fermer la fenêtre couperait les transferts : on demande d'abord
        // (sauf redémarrage pour une mise à jour, ou fermeture déjà confirmée)
        let updating = self.updates.as_ref().is_some_and(|u| matches!(u.get(), update::State::Installed));
        if ctx.input(|i| i.viewport().close_requested()) && busy && !self.close_ok && !updating {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.confirm_close = true;
            ctx.request_repaint();
        }
        if self.confirm_close && !busy {
            self.confirm_close = false;
        }
        if attention {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
        // Notification Windows seulement si l'on ne regarde pas déjà l'application
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if notify_on && !focused {
            if let Some(n) = &self.notifier {
                for (title, body, offer) in &alerts {
                    let (title, body) = (i18n::text(title), i18n::text(body));
                    match offer {
                        Some(id) => {
                            let url = |verb: &str| format!("{}:{verb}/{id}/{}", notify::SCHEME, self.action_key);
                            let buttons = notify::OfferButtons { accept: url("accepter"), decline: url("refuser"), open: url("ouvrir"), accept_label: tr("Accepter").into(), decline_label: tr("Refuser").into() };
                            n.show_offer(&title, &body, buttons);
                        }
                        None => n.show(&title, &body),
                    }
                }
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let v = self.snapshot();
        // Langue : celle en cours de réglage s'affiche tout de suite (aperçu)
        let lang = self.draft.as_ref().filter(|_| self.settings_open).map_or(v.settings.language, |d| d.language);
        i18n::set(lang.unwrap_or_else(system_lang));
        // Pendant le réglage, le thème choisi s'affiche tout de suite (aperçu)
        // (et dans l'éditeur, les halos en cours de placement)
        let look = match &self.editor {
            Some(ed) => theme::custom_scene(&ed.halos),
            None => {
                let s = self.draft.as_ref().filter(|_| self.settings_open).unwrap_or(&v.settings);
                theme::resolve(s.theme, &s.look)
            }
        };
        self.apply_theme(&ctx, look);
        theme::paint_background(ui, &self.scene, v.me.is_none());

        if v.me.is_none() {
            egui::CentralPanel::default().show(ui, |ui| self.login(ui, &v));
        } else {
            self.main_screen(ui, &v);
        }

        if self.editor.is_some() && v.me.is_some() {
            // Rien d'autre par-dessus l'image de l'application
            self.halo_editor(&ctx, &v);
        } else {
            self.editor = None;
            self.settings_window(&ctx, &v);
            self.history_window(&ctx, &v);
            self.status_popup(&ctx, &v);
            // Écran principal : le bandeau de mise à jour est placé sous la barre du haut
            if v.me.is_none() {
                self.update_banner(&ctx);
            }
            self.notices(&ctx, &v);
            for (open, id) in [(self.details.is_some(), "fenetre-ami"), (self.history_open, "fenetre-historique"), (self.settings_open, "fenetre-parametres")] {
                if open {
                    ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, egui::Id::unique(id)));
                }
            }
        }
        self.close_window(&ctx, &v);
        if let Some(why) = &v.fatal {
            self.fatal_window(&ctx, why);
        }

        // Rafraîchissement régulier pendant les transferts (vitesse, temps restant) et pour faire disparaître les messages
        let active = v.transfers.iter().any(|t| t.status == Status::Transferring);
        if active {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if !v.notices.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn on_exit(&mut self) {
        self.core.shutdown();
    }
}

// ------------------------------------------------------------------ Écrans

impl App {
    fn login(&mut self, ui: &mut egui::Ui, v: &View) {
        let p = self.p;
        let register = v.account.is_none();
        if let Some(name) = &v.account {
            if self.user.is_empty() {
                self.user = name.clone();
            }
        }
        // Épuré : le texte d'aide est dans les champs, rien d'autre autour
        centered(ui, 320.0, if register { 400.0 } else { 330.0 }, |ui| {
            ui.vertical_centered(|ui| {
                theme::logo(ui, &p, 48.0);
                ui.add_space(12.0);
                ui.label(RichText::new("SendDirect").font(title_font(24.0)));
                ui.add_space(-4.0);
                // Compte existant : son nom ; sinon une invitation à le créer
                let sub = if register { tr("Créez votre compte") } else { self.user.as_str() };
                ui.label(RichText::new(sub).color(p.muted));
            });
            ui.add_space(18.0);
            let w = ui.available_width();
            if register {
                ui.add(theme::field(&mut self.user, tr("Votre nom"), &p).desired_width(w)).on_hover_text(tr("Le nom que verront vos amis"));
            }
            let hint = if register { tr("Mot de passe (8 caractères min.)") } else { tr("Mot de passe") };
            let pass = ui.add(theme::field(&mut self.pass, hint, &p).password(true).desired_width(w));
            let mut enter = pass.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if register {
                let p2 = ui.add(theme::field(&mut self.pass2, tr("Confirmer le mot de passe"), &p).password(true).desired_width(w));
                enter = p2.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            }
            ui.checkbox(&mut self.remember, RichText::new(tr("Rester connecté")).color(p.muted)).on_hover_text(tr("30 jours sur ce PC, même après avoir fermé l'application"));
            ui.add_space(4.0);

            let mismatch = register && !self.pass2.is_empty() && self.pass != self.pass2;
            // Vérifié ici : un nom refusé par le cœur effaçait les deux mots de passe saisis
            let n = tf_core::net::clean_name(&self.user).chars().count();
            let bad_name = register && !self.user.trim().is_empty() && !(2..=32).contains(&n);
            let short = register && !self.pass.is_empty() && self.pass.chars().count() < 8;
            let ok = !v.busy && !self.user.trim().is_empty() && !self.pass.is_empty() && (!register || (self.pass == self.pass2 && !bad_name && !short));
            let text = if v.busy {
                tr("Vérification…")
            } else if register {
                tr("Créer mon compte")
            } else {
                tr("Se connecter")
            };
            if theme::primary_button(ui, &p, text, ok, Some(w)).clicked() || (ok && enter) {
                let (user, pass, remember) = (self.user.trim().to_string(), self.pass.clone(), self.remember);
                self.core.send(if register { Cmd::Register { user, pass, remember } } else { Cmd::Login { user, pass, remember } });
                self.pass.clear();
                self.pass2.clear();
            }
            if bad_name {
                ui.colored_label(p.danger, tr("Nom : 2 à 32 caractères"));
            }
            if short {
                ui.colored_label(p.danger, tr("Mot de passe trop court : 8 caractères minimum"));
            }
            if mismatch {
                ui.colored_label(p.danger, tr("Les mots de passe ne correspondent pas"));
            }
            if let Some(e) = &v.auth_error {
                ui.colored_label(p.danger, i18n::text(e).into_owned());
            }
            // Le seul avertissement qui compte : le mot de passe perdu l'est pour de bon
            if register && !mismatch && !short {
                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(tr("Notez-le : il ne peut pas être récupéré.")).small().color(p.muted));
                });
            }
        });
    }

    fn main_screen(&mut self, ui: &mut egui::Ui, v: &View) {
        let me = v.me.clone().unwrap();
        let p = self.p;

        // Barre du haut : la marque à gauche ; amis, paramètres et moi à droite
        let bar = egui::Panel::top("barre")
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 24, right: 20, top: 14, bottom: 10 }))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::logo(ui, &p, 30.0);
                    ui.add_space(2.0);
                    theme::brand(ui, &p, 15.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let online = !matches!(v.conn, ConnState::Offline(_));
                        // Avatar : un clic ouvre le choix du statut (en ligne, absent…), comme sur une messagerie
                        let dot = Dot::of(v.conn == ConnState::Connected, v.shown);
                        let r = theme::avatar(ui, &p, &me.name, 32.0, Some(dot));
                        let r = ui.interact(r.rect, egui::Id::unique("mon-statut"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if self.status_menu || r.hovered() {
                            ui.painter().circle_stroke(r.rect.center(), 18.5, Stroke::new(1.5, with_alpha(p.accent, if self.status_menu { 180 } else { 90 })));
                        }
                        let r = r.on_hover_text(format!("{} · {}", me.name, tr(v.shown.label())));
                        self.status_at = r.rect;
                        if r.clicked() {
                            self.status_menu = !self.status_menu;
                        }
                        ui.add_space(4.0);
                        // Un seul panneau à la fois : sinon ils s'empilent et se cachent l'un l'autre
                        if icon_button(ui, &p, self.settings_open, 0, gear_icon).on_hover_text(tr("Paramètres")).clicked() {
                            self.settings_open = !self.settings_open;
                            self.history_open = false;
                            self.close_friends();
                        }
                        if icon_button(ui, &p, self.history_open, 0, clock_icon).on_hover_text(tr("Historique")).clicked() {
                            self.history_open = !self.history_open;
                            self.confirm_clear_history = false;
                            self.settings_open = false;
                            self.close_friends();
                        }
                        let open = self.friends_open;
                        if friends_button(ui, &p, open, v.requests_in.len()).clicked() {
                            self.friends_open = !open;
                            self.settings_open = false;
                            self.history_open = false;
                        }
                        // L'état du réseau ne s'affiche que s'il y a un souci
                        if !online || v.conn == ConnState::Connecting {
                            ui.add_space(6.0);
                            conn_tag(ui, &p, &v.conn);
                        }
                    });
                });
            });
        let top = bar.response.rect.bottom();
        // Nouvelle version : bandeau sous la barre, le contenu descend (rien n'est caché)
        if self.banner_shown() {
            egui::Panel::top("bandeau-maj").frame(egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 10, bottom: 0 })).show(ui, |ui| {
                ui.vertical_centered(|ui| self.banner_body(ui));
            });
        }

        // Fichiers déposés sur la fenêtre : pièces jointes du message en cours
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
        if !dropped.is_empty() && self.editor.is_none() {
            self.add_attachments(dropped);
        }

        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 18, bottom: 16 })).show(ui, |ui| {
            // Contenu centré, largeur limitée : plus lisible sur grand écran
            let avail = ui.available_rect_before_wrap();
            let w = avail.width().min(720.0);
            let rect = egui::Rect::from_min_size(pos2(avail.center().x - w / 2.0, avail.top()), vec2(w, avail.height()));
            let mut ui = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
            if v.friends.is_empty() && v.transfers.is_empty() {
                self.welcome(&mut ui, &me);
            } else {
                self.send_box(&mut ui, v, hovering);
                ui.add_space(22.0);
                self.transfers(&mut ui, v);
            }
        });

        self.friends_drawer(ui.ctx(), v, top);
        self.friend_details(ui.ctx(), v);
        self.friend_dialogs(ui.ctx(), v);
    }

    /// Destinataires choisis encore dans la liste d'amis.
    fn recipients(&self, v: &View) -> Vec<FriendView> {
        self.selected.iter().filter_map(|s| v.friends.iter().find(|f| &f.id == s)).cloned().collect()
    }

    fn add_attachments(&mut self, paths: Vec<PathBuf>) {
        for p in paths {
            if !self.attach.contains(&p) {
                self.attach.push(p);
            }
        }
    }

    /// Envoie le message (titre, description, pièces jointes) aux amis choisis.
    fn send_text(&mut self, v: &View) {
        let (title, body) = (self.text_title.trim().to_string(), self.text_draft.trim().to_string());
        if title.is_empty() && body.is_empty() && self.attach.is_empty() {
            return;
        }
        let to = self.recipients(v);
        if to.is_empty() {
            self.local_notice("Choisissez d'abord à qui envoyer le message.", true);
            self.friends_open = true;
            return;
        }
        for f in to {
            self.core.send(Cmd::SendMessage { to: f.id, title: title.clone(), body: body.clone(), paths: self.attach.clone() });
        }
        self.text_title.clear();
        self.text_draft.clear();
        self.attach.clear();
    }

    /// Premier lancement : aucun ami, une seule chose à faire.
    fn welcome(&mut self, ui: &mut egui::Ui, me: &Me) {
        let p = self.p;
        ui.add_space((ui.available_height() * 0.22).max(20.0));
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(trf("Bienvenue, {}", &[&me.name])).font(title_font(28.0)));
            ui.add_space(2.0);
            ui.label(RichText::new(tr("Ajoutez un ami pour commencer.")).color(p.muted));
            ui.add_space(18.0);
            if theme::primary_button(ui, &p, tr("Ajouter un ami"), true, Some(220.0)).clicked() {
                self.friends_open = true;
                self.adding = true;
            }
        });
    }

    fn send_box(&mut self, ui: &mut egui::Ui, v: &View, hovering: bool) {
        let p = self.p;
        let friends = self.recipients(v);
        let names = friends.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ");

        // « Envoyer à [ami ▾] » : un clic ouvre la liste d'amis
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 44.0), Layout::left_to_right(Align::Center), |ui| {
            ui.label(RichText::new(tr("Envoyer à")).font(title_font(22.0)).color(p.muted));
            ui.add_space(4.0);
            let r = recipient_chip(ui, &p, friends.first(), friends.len().saturating_sub(1));
            let r = if friends.len() > 1 { r.on_hover_text(&names) } else { r };
            if r.clicked() {
                self.friends_open = true;
            }
        });
        let offline: Vec<&str> = friends.iter().filter(|f| !f.online).map(|f| f.name.as_str()).collect();
        if !offline.is_empty() {
            ui.add_space(2.0);
            let text = if friends.len() == 1 {
                tr("Hors ligne : l'envoi partira dès son retour.").to_string()
            } else {
                trf("Hors ligne : {}. L'envoi partira dès leur retour.", &[&offline.join(", ")])
            };
            ui.label(RichText::new(text).small().color(p.muted));
        }
        ui.add_space(14.0);

        // Comme un mail : titre, description, puis les pièces jointes (glissées dans la
        // zone ou ajoutées avec les boutons)
        let (mut send, mut remove, mut add_files, mut add_folder) = (false, None, false, false);
        theme::card(ui, &p, false, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.text_title)
                    .id(egui::Id::unique("titre-message"))
                    .hint_text(tr("Titre (facultatif)"))
                    .font(title_font(18.0))
                    .desired_width(f32::INFINITY)
                    .char_limit(tf_core::net::MAX_TITLE / 2),
            );
            ui.add_space(8.0);
            let r = ui.add(
                egui::TextEdit::multiline(&mut self.text_draft)
                    .id(egui::Id::unique("texte-a-envoyer"))
                    .hint_text(tr("Description, lien… (facultatif)"))
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .char_limit(tf_core::net::MAX_TEXT / 4),
            );
            if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command) {
                send = true;
            }

            ui.add_space(14.0);
            ui.label(RichText::new(trf("Pièces jointes ({})", &[&self.attach.len().to_string()])).small().color(p.muted));
            ui.add_space(6.0);
            let zone = egui::Frame::new().inner_margin(14).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.attach.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(10.0);
                        let text = if hovering { tr("Relâchez pour joindre") } else { tr("Glissez vos fichiers ou dossiers ici") };
                        ui.label(RichText::new(text).font(title_font(15.0)).color(if hovering { p.accent } else { p.text }));
                        ui.label(RichText::new(tr("ou cliquez pour les choisir")).small().color(p.muted));
                        ui.add_space(10.0);
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        for (i, path) in self.attach.iter().enumerate() {
                            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string());
                            egui::Frame::new().fill(Color32::from_white_alpha(8)).stroke(Stroke::new(1.0, p.line_strong)).corner_radius(8).inner_margin(egui::Margin { left: 10, right: 4, top: 4, bottom: 4 }).show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.label(RichText::new(&name).color(p.text)).on_hover_text(path.display().to_string());
                                if path.is_dir() {
                                    ui.label(RichText::new(tr("dossier")).small().color(p.muted));
                                }
                                let r = ui.add(egui::Button::new(RichText::new("×").color(p.muted)).frame(false)).on_hover_text(tr("Retirer de la liste"));
                                if r.clicked() {
                                    remove = Some(i);
                                }
                            });
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new(tr("Glissez-en d'autres ici")).small().color(p.muted));
                }
            });
            let rect = zone.response.rect;
            let empty_click = self.attach.is_empty() && ui.interact(rect, egui::Id::unique("zone-pj"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            let lit = hovering;
            ui.painter().rect_filled(rect, 12.0, if lit { with_alpha(p.accent, 14) } else { Color32::from_white_alpha(3) });
            let color = if lit { p.accent } else { p.line_strong };
            let r = rect.shrink(0.5);
            for w in [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()].windows(2) {
                ui.painter().extend(egui::Shape::dashed_line(&[w[0], w[1]], Stroke::new(1.0, color), 6.0, 5.0));
            }
            add_files = empty_click;
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                add_files |= theme::ghost_button(ui, &p, tr("Ajouter des fichiers…"), p.text).clicked();
                add_folder = theme::ghost_button(ui, &p, tr("Ajouter un dossier…"), p.text).clicked();
            });

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                let ready = !self.text_title.trim().is_empty() || !self.text_draft.trim().is_empty() || !self.attach.is_empty();
                if theme::primary_button(ui, &p, tr("Envoyer"), ready, Some(140.0)).clicked() {
                    send = true;
                }
                ui.label(RichText::new(tr("Ctrl+Entrée pour envoyer")).small().color(p.muted));
            });
        });
        if let Some(i) = remove {
            self.attach.remove(i);
        }
        let pick_title = if friends.is_empty() { tr("Pièces jointes").to_string() } else { trf("Pièces jointes pour {}", &[&names]) };
        if add_files {
            if let Some(paths) = rfd::FileDialog::new().set_title(&pick_title).pick_files() {
                self.add_attachments(paths);
            }
        }
        if add_folder {
            if let Some(paths) = rfd::FileDialog::new().set_title(&pick_title).pick_folders() {
                self.add_attachments(paths);
            }
        }
        if send {
            self.send_text(v);
        }
    }

    /// Message reçu ou envoyé, comme un mail : titre, description (copiable, ouvrable si
    /// c'est un lien web), puis ses pièces jointes.
    fn text_card(&mut self, ui: &mut egui::Ui, v: &View, t: &TextView) {
        let p = self.p;
        ui.horizontal(|ui| {
            // Enveloppe
            let (rect, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 16.0, Color32::from_white_alpha(8));
            ui.painter().circle_stroke(rect.center(), 15.5, Stroke::new(1.0, p.line_strong));
            let env = egui::Rect::from_center_size(rect.center(), vec2(15.0, 11.0));
            let stroke = Stroke::new(1.3, p.accent);
            ui.painter().rect_stroke(env, 1.5, stroke, egui::StrokeKind::Middle);
            ui.painter().line_segment([env.left_top(), pos2(env.center().x, env.center().y + 1.0)], stroke);
            ui.painter().line_segment([env.right_top(), pos2(env.center().x, env.center().y + 1.0)], stroke);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.set_max_width((ui.available_width() - 200.0).max(140.0));
                let who = if t.incoming { trf("Message de {}", &[&t.peer]) } else { trf("Message pour {}", &[&t.peer]) };
                ui.label(RichText::new(who).small().color(p.muted));
                if !t.title.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&t.title).font(title_font(16.0)).color(p.text)).wrap());
                }
                if !t.text.is_empty() {
                    let shown: String = if t.text.chars().count() > 600 { t.text.chars().take(600).collect::<String>() + "…" } else { t.text.clone() };
                    ui.add(egui::Label::new(RichText::new(shown).color(p.text)).wrap());
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let r = ui.add(egui::Button::new(RichText::new("×").size(16.0).color(p.muted)).frame(false)).on_hover_text(tr("Retirer de la liste"));
                if r.clicked() {
                    self.core.send(Cmd::DismissText(t.id));
                }
                if !t.text.is_empty() && theme::ghost_button(ui, &p, tr("Copier"), p.text).on_hover_text(tr("Copier la description")).clicked() {
                    ui.ctx().copy_text(t.text.clone());
                    self.local_notice("Copié", false);
                }
                if let Some(url) = web_link(&t.text) {
                    if theme::ghost_button(ui, &p, tr("Ouvrir le lien"), p.text).on_hover_text(url).clicked() {
                        let _ = std::process::Command::new("explorer").arg(url).spawn();
                    }
                }
            });
        });

        // Pièces jointes : les envois qui accompagnent le message
        let items: Vec<&TransferView> = t.items.iter().filter_map(|id| v.transfers.iter().find(|x| x.id == *id && x.peer == t.peer)).collect();
        if items.is_empty() {
            return;
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(trf("Pièces jointes ({})", &[&items.len().to_string()])).small().color(p.muted));
            let waiting: Vec<&TransferView> = items.iter().copied().filter(|x| x.status == Status::Incoming).collect();
            if waiting.len() > 1 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::primary_button(ui, &p, &trf("Tout accepter ({})", &[&waiting.len().to_string()]), true, None).clicked() {
                        for x in waiting {
                            self.accept(x, &v.settings);
                        }
                    }
                });
            }
        });
        ui.add_space(4.0);
        for x in items {
            egui::Frame::new().fill(Color32::from_white_alpha(4)).stroke(Stroke::new(1.0, p.line)).corner_radius(10).inner_margin(10).show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.transfer_card(ui, v, x);
            });
            ui.add_space(6.0);
        }
    }

    fn transfers(&mut self, ui: &mut egui::Ui, v: &View) {
        let p = self.p;
        if v.transfers.is_empty() && v.texts.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            theme::section(ui, &p, tr("Activité"));
            if v.transfers.iter().any(|t| t.status.is_final()) || !v.texts.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let r = ui.add(egui::Button::new(RichText::new(tr("Effacer les terminés")).small().color(p.muted)).frame(false));
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.core.send(Cmd::ClearFinished);
                    }
                });
            }
        });
        ui.add_space(4.0);
        // D'abord ce qui attend une réponse, puis ce qui avance, puis l'historique
        // Dans chaque groupe, le plus récent en haut (un nouvel envoi ne doit pas se
        // retrouver tout en bas d'une longue liste)
        // Les pièces jointes s'affichent dans leur message
        let attached: std::collections::HashSet<(u64, &str)> = v.texts.iter().flat_map(|t| t.items.iter().map(move |i| (*i, t.peer.as_str()))).collect();
        let mut list: Vec<(usize, &TransferView)> = v.transfers.iter().enumerate().filter(|(_, t)| !attached.contains(&(t.id, t.peer.as_str()))).collect();
        list.sort_by_key(|(i, t)| {
            let group = match t.status {
                Status::Incoming => 0,
                s if !s.is_final() => 1,
                _ => 2,
            };
            (group, std::cmp::Reverse(*i))
        });
        let list: Vec<&TransferView> = list.into_iter().map(|(_, t)| t).collect();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for t in v.texts.iter().rev() {
                theme::card(ui, &p, t.incoming, |ui| self.text_card(ui, v, t));
                ui.add_space(8.0);
            }
            for t in list {
                theme::card(ui, &p, t.status == Status::Incoming, |ui| self.transfer_card(ui, v, t));
                ui.add_space(8.0);
            }
        });
    }

    fn transfer_card(&mut self, ui: &mut egui::Ui, v: &View, t: &TransferView) {
        let p = self.p;
        let done = t.progress.load(Ordering::Relaxed).min(t.size);
        ui.horizontal(|ui| {
            // Pastille de direction
            let (rect, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 16.0, Color32::from_white_alpha(8));
            ui.painter().circle_stroke(rect.center(), 15.5, Stroke::new(1.0, p.line_strong));
            let arrow = if t.dir == Dir::Out { "↑" } else { "↓" };
            let size_text = match t.folder {
                Some((f, _)) => trf(if f > 1 { "dossier · {} fichiers · {}" } else { "dossier · {} fichier · {}" }, &[&f, &fmt_size(t.size)]),
                None => fmt_size(t.size),
            };
            let arrow_color = if t.status.is_final() && t.status != Status::Done { p.muted } else { p.accent };
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, arrow, title_font(15.0), arrow_color);

            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                // Place gardée pour les boutons : un nom très long ne doit pas les pousser
                // hors de la carte (« Accepter » devenait invisible)
                ui.set_max_width((ui.available_width() - 230.0).max(140.0));
                ui.add(egui::Label::new(RichText::new(&t.name).font(title_font(14.5))).truncate()).on_hover_text(&t.name);
                let who = match t.dir {
                    Dir::Out => trf("à {}", &[&t.peer]),
                    Dir::In => trf("de {}", &[&t.peer]),
                };
                let (state, color) = status_text(&p, t);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add(egui::Label::new(RichText::new(format!("{who} · {size_text}")).small().color(p.muted)).truncate());
                    if !state.is_empty() {
                        ui.label(RichText::new(" · ").small().color(p.muted));
                        ui.add(egui::Label::new(RichText::new(&state).small().color(color)).truncate()).on_hover_text(&state);
                    }
                });
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match t.status {
                Status::Incoming => {
                    if theme::primary_button(ui, &p, tr("Accepter"), true, None).clicked() {
                        self.accept(t, &v.settings);
                    }
                    if theme::ghost_button(ui, &p, tr("Refuser"), p.text).clicked() {
                        self.core.send(Cmd::Decline(t.id));
                    }
                }
                s if !s.is_final() => {
                    if theme::ghost_button(ui, &p, tr("Annuler"), p.muted).clicked() {
                        self.core.send(Cmd::Cancel(t.id));
                    }
                    // Pause : libère la connexion, reprend plus tard là où on s'était arrêté
                    if t.paused_me {
                        if theme::ghost_button(ui, &p, tr("Reprendre"), p.accent).clicked() {
                            self.core.send(Cmd::Resume(t.id));
                        }
                    } else if t.can_pause && theme::ghost_button(ui, &p, tr("Pause"), p.text).clicked() {
                        self.core.send(Cmd::Pause(t.id));
                    }
                }
                Status::Done if t.dir == Dir::In => {
                    if let Some(path) = &t.path {
                        let missing = |s: &Self| {
                            s.local_notice(&format!("« {} » n'est plus à cet endroit (déplacé ou supprimé)", t.name), true);
                        };
                        if theme::ghost_button(ui, &p, tr("Dans le dossier"), p.text).clicked() {
                            if path.exists() {
                                reveal(path);
                            } else {
                                missing(self);
                            }
                        }
                        if theme::ghost_button(ui, &p, tr("Ouvrir"), p.text).clicked() {
                            if !path.exists() {
                                missing(self);
                            } else if confirm_open(path, &t.peer) {
                                open_path(path);
                            }
                        }
                    }
                }
                _ => {}
            });
        });

        if matches!(t.status, Status::Transferring | Status::Interrupted | Status::Paused) {
            ui.add_space(4.0);
            let frac = if t.size == 0 { 1.0 } else { done as f32 / t.size as f32 };
            theme::progress(ui, &p, frac, t.status == Status::Transferring);
            ui.horizontal(|ui| {
                // Arrondi vers le bas : « 100 % » seulement quand tout est là (pas à 99,6 %)
                ui.label(RichText::new(format!("{} %", (frac * 100.0).floor() as u32)).small().color(p.text));
                if let (Status::Transferring, Some(start)) = (t.status, t.started) {
                    let secs = start.elapsed().as_secs_f64();
                    let moved = done.saturating_sub(t.start_bytes) as f64;
                    if secs > 1.0 && moved > 0.0 {
                        let speed = moved / secs;
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let rest = fmt_duration((t.size - done) as f64 / speed);
                            ui.label(RichText::new(trf("{}/s · reste {}", &[&fmt_size(speed as u64), &rest])).small().color(p.muted));
                        });
                    }
                }
            });
        }
    }

    /// Panneau d'amis qui glisse depuis la droite, par-dessus l'écran (comme dans les lanceurs de jeux).
    fn friends_drawer(&mut self, ctx: &egui::Context, v: &View, top: f32) {
        let p = self.p;
        let t = ctx.animate_bool_with_time(egui::Id::unique("tiroir-amis"), self.friends_open, 0.16);
        if t <= 0.0 {
            return;
        }
        let dialog = self.rename_box.is_some() || self.confirm_remove.is_some();
        if !dialog && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.close_friends();
        }
        let screen = ctx.content_rect();
        let width = 340.0_f32.min(screen.width() - 40.0);
        let area = egui::Rect::from_min_max(pos2(screen.left(), top), screen.max);
        egui::Area::new(egui::Id::unique("amis-calque")).fixed_pos(area.min).order(egui::Order::Foreground).show(ctx, |ui| {
            // Voile : un clic à côté du panneau le referme
            let (veil, resp) = ui.allocate_exact_size(area.size(), Sense::click());
            ui.painter().rect_filled(veil, 0.0, Color32::from_black_alpha((110.0 * t) as u8));
            let x = veil.right() - width * t;
            let drawer = egui::Rect::from_min_size(pos2(x, veil.top()), vec2(width, veil.height()));
            ui.painter().add(egui::Shadow { offset: [-8, 0], blur: 40, spread: 0, color: Color32::from_black_alpha(160) }.as_shape(drawer, 0.0));
            ui.painter().rect_filled(drawer, egui::CornerRadius { nw: 14, sw: 0, ne: 0, se: 0 }, p.surface);
            ui.painter().line_segment([drawer.left_top() + vec2(0.0, 14.0), drawer.left_bottom()], Stroke::new(1.0, p.line));
            // Clics dans le panneau : ne pas refermer
            let inside = ui.interact(drawer, egui::Id::unique("amis-panneau"), Sense::click());
            if resp.clicked() && !inside.hovered() {
                self.close_friends();
            }
            let mut child = ui.new_child(UiBuilder::new().max_rect(drawer.shrink2(vec2(18.0, 16.0))).layout(Layout::top_down(Align::Min)));
            child.set_clip_rect(drawer);
            self.friends_content(&mut child, v);
        });
    }

    fn close_friends(&mut self) {
        self.friends_open = false;
        self.adding = false;
    }

    fn friends_content(&mut self, ui: &mut egui::Ui, v: &View) {
        let p = self.p;
        let w = ui.available_width();
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr("Amis")).font(title_font(20.0)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let x = ui.add(egui::Button::new(RichText::new("✕").size(15.0).color(p.muted)).frame(false)).on_hover_text(tr("Fermer (Échap)"));
                if x.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.close_friends();
                }
            });
        });
        ui.add_space(8.0);

        let label = if self.adding { format!("{}  ▴", tr("Ajouter un ami")) } else { format!("+  {}", tr("Ajouter un ami")) };
        if theme::ghost_button_sized(ui, &p, &label, p.text, Some(w)).clicked() {
            self.adding = !self.adding;
        }
        if self.adding {
            ui.add_space(6.0);
            self.add_friend_box(ui, v, w);
        }

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(w);
            if !v.requests_in.is_empty() {
                ui.add_space(14.0);
                theme::section(ui, &p, &trf("Demandes · {}", &[&v.requests_in.len()]));
                for r in &v.requests_in {
                    ui.horizontal(|ui| {
                        theme::avatar(ui, &p, &r.name, 32.0, None);
                        ui.label(RichText::new(&r.name).font(title_font(14.5))).on_hover_text(trf("Empreinte : {}", &[&r.fingerprint]));
                        if r.similar.is_some() {
                            ui.label(RichText::new("⚠").color(p.warn));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::ghost_button(ui, &p, "✕", p.muted).on_hover_text(tr("Refuser")).clicked() {
                                self.core.send(Cmd::RespondRequest { user: r.id.clone(), accept: false });
                            }
                            if theme::primary_button(ui, &p, tr("Accepter"), true, None).clicked() {
                                self.core.send(Cmd::RespondRequest { user: r.id.clone(), accept: true });
                            }
                        });
                    });
                    // Quelqu'un qui prend le nom d'un ami : à vérifier avant d'accepter
                    if let Some(s) = &r.similar {
                        ui.label(RichText::new(trf("Nom proche de : {}. Vérifiez que c'est bien une nouvelle personne (demandez-lui de vive voix) avant d'accepter.", &[s])).small().color(p.warn));
                    }
                    ui.add_space(4.0);
                }
            }

            let mut friends = v.friends.clone();
            friends.sort_by_key(|f| f.name.to_lowercase());
            let (online, offline): (Vec<_>, Vec<_>) = friends.into_iter().partition(|f| f.online);
            for (title, list) in [("En ligne", online), ("Hors ligne", offline)] {
                if list.is_empty() {
                    continue;
                }
                ui.add_space(14.0);
                theme::section(ui, &p, &format!("{} · {}", tr(title), list.len()));
                ui.spacing_mut().item_spacing.y = 2.0;
                for f in &list {
                    self.friend_row(ui, v, f);
                }
            }
            if v.friends.is_empty() && v.requests_in.is_empty() {
                ui.add_space(18.0);
                ui.label(RichText::new(tr("Pas encore d'amis. Ajoutez-en un avec son lien, ou envoyez-lui le vôtre.")).small().color(p.muted));
            }
            if !v.requests_out.is_empty() {
                ui.add_space(14.0);
                theme::section(ui, &p, tr("Demandes envoyées"));
                // Chacune peut être retirée (mauvais lien, personne qui ne répond pas)
                for (name, delivered, id) in &v.requests_out {
                    ui.horizontal(|ui| {
                        let state = if *delivered { tr("attend sa réponse") } else { tr("pas encore arrivée") };
                        ui.label(RichText::new(format!("{name} · {state}")).small().color(p.muted));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let r = ui.add(egui::Button::new(RichText::new(tr("Retirer")).small().color(p.muted)).frame(false));
                            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                self.core.send(Cmd::CancelRequest(id.clone()));
                            }
                        });
                    });
                }
            }
        });
    }

    /// Coller le lien d'un ami, ou partager le sien.
    fn add_friend_box(&mut self, ui: &mut egui::Ui, v: &View, w: f32) {
        let p = self.p;
        theme::card(ui, &p, false, |ui| {
            // Son lien : un champ et « Ajouter » sur la même ligne
            let inner = ui.available_width();
            let mut go = false;
            ui.horizontal(|ui| {
                let can = !self.add_input.trim().is_empty();
                let r = ui.add(theme::field(&mut self.add_input, tr("Lien de votre ami"), &p).desired_width(inner - 86.0));
                go = can && r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if theme::primary_button(ui, &p, tr("Ajouter"), can, Some(78.0)).clicked() && can {
                    go = true;
                }
            });
            if go {
                self.core.send(Cmd::AddFriend(std::mem::take(&mut self.add_input)));
            }
            ui.add_space(4.0);
            // Le mien : à copier ; un lien expiré ne doit plus pouvoir l'être, on en propose un nouveau
            match v.invite.as_ref().filter(|(_, exp)| *exp > unix_now() + 60) {
                None => {
                    if theme::ghost_button_sized(ui, &p, tr("Créer mon lien d'ami"), p.text, Some(inner)).clicked() {
                        self.core.send(Cmd::CreateInvite);
                    }
                }
                Some((link, expires)) => {
                    let left = fmt_duration(expires.saturating_sub(unix_now()) as f64);
                    let copy = theme::ghost_button_sized(ui, &p, tr("Copier mon lien d'ami"), p.text, Some(inner)).on_hover_text(trf("Valable encore {}", &[&left]));
                    if copy.clicked() {
                        ui.ctx().copy_text(link.clone());
                        self.local_notice("Lien d'ami copié", false);
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(trf("Valable {}", &[&left])).small().color(p.muted));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let r = ui.add(egui::Button::new(RichText::new(tr("Désactiver")).small().color(p.muted)).frame(false));
                            if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Votre lien ne fonctionnera plus")).clicked() {
                                self.core.send(Cmd::RevokeInvites);
                            }
                        });
                    });
                }
            }
        });
        let _ = w;
    }

    fn friend_row(&mut self, ui: &mut egui::Ui, v: &View, f: &FriendView) {
        let p = self.p;
        let sel = self.selected.contains(&f.id);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
        let hovered = resp.hovered();
        {
            let painter = ui.painter();
            if sel {
                painter.rect_filled(rect, 10.0, Color32::from_white_alpha(14));
            } else if hovered {
                painter.rect_filled(rect, 10.0, Color32::from_white_alpha(8));
            }
        }
        let mut child = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
        theme::avatar(&mut child, &p, &f.name, 32.0, Some(Dot::of(f.online, f.presence)));
        child.add_space(4.0);
        child.label(RichText::new(&f.name).font(title_font(14.5)).color(if f.online { p.text } else { p.muted }));
        if f.online && matches!(f.presence, Presence::Away | Presence::Busy) {
            child.label(RichText::new(tr(f.presence.label())).small().color(p.muted));
        }
        if let Some(s) = &f.similar {
            child.label(RichText::new("⚠").small().color(p.warn)).on_hover_text(trf("Nom proche de : {}. Le début de l'empreinte les distingue ; vous pouvez le renommer (•••).", &[s]));
        }
        let (mut choice, mut toggle) = (None, false);
        let only = sel && self.selected.len() == 1;
        let menu_id = egui::Id::unique(("menu-ami", &f.id));
        if self.open_menu.as_deref() == Some(f.id.as_str()) {
            self.open_menu = None;
            egui::Popup::open_id(ui.ctx(), menu_id);
        }
        let menu_open = egui::Popup::is_id_open(ui.ctx(), menu_id);
        child.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if hovered || menu_open || self.details.as_deref() == Some(f.id.as_str()) {
                let r = ui.add(egui::Button::new(RichText::new("•••").size(13.0).color(p.muted)).frame(false)).on_hover_text(tr("Options"));
                egui::Popup::menu(&r).id(menu_id).align(egui::RectAlign::BOTTOM_END).show(|ui| {
                    ui.set_min_width(200.0);
                    for (item, label, color) in [
                        (FriendChoice::Rename, tr("Renommer…"), p.text),
                        (FriendChoice::Security, tr("Numéro de sécurité…"), p.text),
                        (FriendChoice::Remove, tr("Supprimer des amis"), p.danger),
                    ] {
                        if item == FriendChoice::Remove {
                            ui.separator();
                        }
                        if ui.button(RichText::new(label).size(14.0).color(color)).clicked() {
                            choice = Some(item);
                        }
                    }
                });
                // Plusieurs destinataires : « + » ajoute cet ami, « − » le retire
                if !only {
                    let (sym, tip) = if sel { ("−", tr("Retirer des destinataires")) } else { ("+", tr("Ajouter aux destinataires")) };
                    let r = ui.add(egui::Button::new(RichText::new(sym).size(17.0).color(p.accent)).frame(false)).on_hover_text(tip);
                    toggle = r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                }
            } else if sel {
                ui.label(RichText::new("✔").color(p.accent));
            }
        });
        if let Some(c) = choice {
            match c {
                FriendChoice::Rename => self.rename_box = Some((f.id.clone(), f.alias.clone().unwrap_or_else(|| f.own_name.clone()))),
                FriendChoice::Security => {
                    self.details = Some(f.id.clone());
                    self.close_friends();
                }
                FriendChoice::Remove => self.confirm_remove = Some(f.id.clone()),
            }
        } else if toggle {
            if sel {
                self.selected.retain(|s| s != &f.id);
            } else {
                self.selected.push(f.id.clone());
            }
        } else if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.selected = vec![f.id.clone()];
            self.close_friends();
        }
        let _ = v;
    }

    fn friend_details(&mut self, ctx: &egui::Context, v: &View) {
        let p = self.p;
        let Some(name) = self.details.clone() else { return };
        let Some(f) = v.friends.iter().find(|f| f.id == name).cloned() else {
            self.details = None;
            return;
        };
        let mut open = true;
        egui::Window::new(RichText::new(&f.name).font(title_font(18.0)))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .id(egui::Id::unique("fenetre-ami"))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    theme::avatar(ui, &p, &f.name, 44.0, Some(Dot::of(f.online, f.presence)));
                    ui.add_space(4.0);
                    if f.online {
                        theme::tag(ui, &p, tr(f.presence.label()), theme::presence_color(&p, f.presence));
                    } else {
                        theme::tag(ui, &p, tr("Hors ligne"), p.muted);
                    }
                    match f.status {
                        KeyStatus::Verified => theme::tag(ui, &p, tr("Clé vérifiée"), p.accent),
                        KeyStatus::Trusted => theme::tag(ui, &p, tr("Clé non vérifiée"), p.warn),
                    };
                });
                ui.add_space(6.0);
                theme::section(ui, &p, tr("Nom affiché"));
                if self.rename.as_ref().is_none_or(|(id, _)| id != &f.id) {
                    self.rename = Some((f.id.clone(), f.alias.clone().unwrap_or_else(|| f.own_name.clone())));
                }
                if let Some((_, text)) = &mut self.rename {
                    let mut go = false;
                    ui.horizontal(|ui| {
                        let r = ui.add(theme::field(text, &f.own_name, &p).desired_width(220.0));
                        go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let changed = text.trim() != f.alias.as_deref().unwrap_or(&f.own_name);
                        if theme::ghost_button(ui, &p, tr("Renommer"), p.text).clicked() && changed {
                            go = true;
                        }
                    });
                    if go {
                        self.core.send(Cmd::RenameFriend { who: f.id.clone(), alias: text.trim().to_string() });
                    }
                }
                // (Visible seulement chez vous)
                if f.alias.is_some() {
                    ui.label(RichText::new(trf("Son nom : {}", &[&f.own_name])).small().color(p.muted));
                }
                if let Some(s) = &f.similar {
                    ui.label(RichText::new(trf("⚠ Nom proche de : {}", &[s])).small().color(p.warn));
                }
                ui.add_space(6.0);
                theme::section(ui, &p, tr("Numéro de sécurité"));
                ui.label(RichText::new(&f.safety).font(title_font(17.0)).extra_letter_spacing(0.5)).on_hover_text(trf("Empreinte de sa clé : {}", &[&f.fingerprint]));
                ui.label(RichText::new(tr("Le même chez vous deux : comparez-le de vive voix.")).small().color(p.muted));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if f.status == KeyStatus::Trusted && theme::primary_button(ui, &p, tr("Les numéros correspondent"), true, None).clicked() {
                        self.core.send(Cmd::MarkVerified(f.id.clone()));
                    }
                    if theme::ghost_button(ui, &p, tr("Supprimer des amis"), p.danger).clicked() {
                        self.confirm_remove = Some(f.id.clone());
                    }
                });
            });
        if !open {
            self.details = None;
            self.rename = None;
        }
    }

    /// Fenêtres « Renommer » et « Supprimer des amis » ouvertes depuis le menu « ••• ».
    fn friend_dialogs(&mut self, ctx: &egui::Context, v: &View) {
        let p = self.p;
        let frame = egui::Frame::new()
            .fill(p.surface)
            .corner_radius(14)
            .inner_margin(egui::Margin::same(22))
            .stroke(Stroke::new(1.0, p.line))
            .shadow(egui::Shadow { offset: [0, 10], blur: 40, spread: 0, color: Color32::from_black_alpha(140) });

        if let Some((id, mut text)) = self.rename_box.take() {
            if let Some(f) = v.friends.iter().find(|f| f.id == id) {
                let next = new_alias(&text, f.alias.as_deref(), &f.own_name);
                let (mut go, mut cancel) = (false, false);
                let m = egui::Modal::new(egui::Id::unique("renommer-ami")).frame(frame).show(ctx, |ui| {
                    ui.set_width(360.0);
                    ui.label(RichText::new(trf("Renommer {}", &[&f.name])).font(title_font(18.0)));
                    ui.add_space(10.0);
                    let r = ui.add(theme::field(&mut text, &f.own_name, &p).desired_width(f32::INFINITY));
                    if ui.memory(|m| m.focused().is_none()) {
                        r.request_focus();
                    }
                    go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(4.0);
                    ui.label(RichText::new(trf("Visible seulement chez vous. Laissez vide pour reprendre son nom : {}", &[&f.own_name])).small().color(p.muted));
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        go |= theme::primary_button(ui, &p, tr("Renommer"), next.is_some(), None).clicked();
                        ui.add_space(6.0);
                        cancel = theme::ghost_button(ui, &p, tr("Annuler"), p.text).clicked();
                    });
                });
                if let (true, Some(alias)) = (go, new_alias(&text, f.alias.as_deref(), &f.own_name)) {
                    self.core.send(Cmd::RenameFriend { who: f.id.clone(), alias });
                    self.rename = None;
                } else if !(cancel || m.should_close()) {
                    self.rename_box = Some((id, text));
                }
            }
        }

        if let Some(id) = self.confirm_remove.clone() {
            let Some(f) = v.friends.iter().find(|f| f.id == id) else {
                self.confirm_remove = None;
                return;
            };
            let (mut yes, mut no) = (false, false);
            let m = egui::Modal::new(egui::Id::unique("supprimer-ami")).frame(frame).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.horizontal(|ui| {
                    theme::avatar(ui, &p, &f.name, 36.0, None);
                    ui.add_space(4.0);
                    ui.label(RichText::new(trf("Supprimer {} de vos amis ?", &[&f.name])).font(title_font(18.0)));
                });
                ui.add_space(10.0);
                ui.label(RichText::new(tr("Vous ne pourrez plus vous envoyer de fichiers ni de messages, et les transferts en cours avec cette personne seront annulés. Pour vous retrouver, il faudra vous réinviter.")).color(p.muted));
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    yes = theme::danger_button(ui, &p, tr("Supprimer"), None).clicked();
                    ui.add_space(6.0);
                    no = theme::ghost_button(ui, &p, tr("Annuler"), p.text).clicked();
                });
            });
            if yes {
                self.core.send(Cmd::RemoveFriend(f.id.clone()));
                self.confirm_remove = None;
                self.selected.retain(|s| s != &f.id);
                if self.details.as_deref() == Some(f.id.as_str()) {
                    self.details = None;
                }
            } else if no || m.should_close() {
                self.confirm_remove = None;
            }
        }
    }


    /// Bouton d'une notification : `senddirect:accepter/<id>/<clé>` (ou refuser, ouvrir).
    fn notification_action(&mut self, ctx: &egui::Context, url: &str) {
        let Some((verb, id)) = parse_action(url, &self.action_key) else { return };
        let (t, s) = {
            let m = self.core.lock();
            (m.transfers.iter().find(|t| t.id == id && t.status == Status::Incoming).cloned(), m.settings.clone())
        };
        match (verb, t) {
            ("accepter", Some(t)) => self.accept(&t, &s),
            ("refuser", Some(t)) => self.core.send(Cmd::Decline(t.id)),
            _ => {}
        }
        if verb != "refuser" {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    fn accept(&mut self, t: &TransferView, s: &Settings) {
        if !s.ask_each_time {
            self.core.send(Cmd::Accept { id: t.id, dest: None });
            return;
        }
        let mut dialog = rfd::FileDialog::new();
        if s.download_dir.is_dir() {
            dialog = dialog.set_directory(&s.download_dir);
        }
        // Dossier reçu : on choisit où le placer (il garde son nom et sa structure)
        let dest = if t.folder.is_some() {
            dialog.set_title(trf("Où placer le dossier « {} » ?", &[&t.name])).pick_folder()
        } else {
            dialog.set_title(trf("Enregistrer « {} »", &[&t.name])).set_file_name(&t.name).save_file()
        };
        if let Some(dest) = dest {
            self.core.send(Cmd::Accept { id: t.id, dest: Some(dest) });
        }
    }

    /// Historique des transferts terminés (gardé d'une session à l'autre).
    fn history_window(&mut self, ctx: &egui::Context, v: &View) {
        if !self.history_open || v.me.is_none() {
            return;
        }
        let p = self.p;
        let mut open = true;
        egui::Window::new(RichText::new(tr("Historique")).font(title_font(18.0)))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .fixed_size([620.0, 480.0])
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .id(egui::Id::unique("fenetre-historique"))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(theme::field(&mut self.history_filter, tr("Rechercher un nom ou un ami"), &p).desired_width(300.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !v.history.is_empty() {
                            // « tout » : même pendant une recherche, c'est tout l'historique qui part
                            let (text, color) = if self.confirm_clear_history {
                                (trf("Confirmer : effacer les {}", &[&v.history.len()]), p.danger)
                            } else {
                                (tr("Tout effacer").to_string(), p.muted)
                            };
                            let text = text.as_str();
                            if theme::ghost_button(ui, &p, text, color).clicked() {
                                if self.confirm_clear_history {
                                    self.core.send(Cmd::ClearHistory);
                                }
                                self.confirm_clear_history = !self.confirm_clear_history;
                            }
                        }
                    });
                });
                ui.add_space(8.0);
                let q = self.history_filter.trim().to_lowercase();
                let list: Vec<&tf_core::HistoryEntry> =
                    v.history.iter().filter(|h| q.is_empty() || h.name.to_lowercase().contains(&q) || h.peer.to_lowercase().contains(&q)).collect();
                if list.is_empty() {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        let t = if v.history.is_empty() { tr("Aucun transfert pour l'instant.") } else { tr("Aucun résultat.") };
                        ui.label(RichText::new(t).color(p.muted));
                    });
                    return;
                }
                let now = unix_now();
                let now_offset = local_offset_at(now);
                // Seules les lignes visibles sont dessinées (l'historique peut être long)
                egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, 50.0, list.len(), |ui, range| {
                    for h in &list[range] {
                        ui.allocate_ui_with_layout(vec2(ui.available_width(), 50.0), Layout::left_to_right(Align::Center), |ui| {
                            let (rect, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                            ui.painter().circle_filled(rect.center(), 14.0, Color32::from_white_alpha(8));
                            let arrow_color = if h.ok { p.accent } else { p.muted };
                            ui.painter().text(rect.center(), Align2::CENTER_CENTER, if h.incoming { "↓" } else { "↑" }, title_font(13.0), arrow_color);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                // (De la place reste pour « Dans le dossier »)
                                ui.set_max_width((ui.available_width() - 150.0).max(140.0));
                                ui.add(egui::Label::new(RichText::new(&h.name).font(title_font(14.0))).truncate()).on_hover_text(&h.name);
                                let who = if h.incoming { trf("de {}", &[&h.peer]) } else { trf("à {}", &[&h.peer]) };
                                let size = match h.folder {
                                    Some((f, _)) => trf(if f > 1 { "dossier · {} fichiers · {}" } else { "dossier · {} fichier · {}" }, &[&f, &fmt_size(h.size)]),
                                    None => fmt_size(h.size),
                                };
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.label(RichText::new(format!("{who} · {size} · {} · ", fmt_when(h.at, now, local_offset_at(h.at), now_offset))).small().color(p.muted));
                                    let color = if h.ok { p.accent } else if h.text.starts_with("Échec") { p.danger } else { p.warn };
                                    // (seulement la première lettre : les noms et chemins gardent leur casse)
                                    let state = if h.ok { tr("terminé").to_string() } else { lower_first(&i18n::text(&h.text)) };
                                    ui.add(egui::Label::new(RichText::new(state).small().color(color)).truncate()).on_hover_text(i18n::text(&h.text).into_owned());
                                });
                            });
                            if let Some(path) = &h.path {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if path.exists() {
                                        if theme::ghost_button(ui, &p, tr("Dans le dossier"), p.text).clicked() {
                                            reveal(path);
                                        }
                                    } else {
                                        ui.label(RichText::new(tr("déplacé ou supprimé")).small().color(p.muted));
                                    }
                                });
                            }
                        });
                    }
                });
            });
        if !open {
            self.history_open = false;
            self.confirm_clear_history = false;
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context, v: &View) {
        let p = self.p;
        if !self.settings_open {
            self.draft = None;
            self.pwd_old.clear();
            self.pwd_new.clear();
            self.pwd_new2.clear();
            return;
        }
        let draft = self.draft.get_or_insert_with(|| v.settings.clone());
        let mut open = true;
        let mut save = false;
        let mut pwd = false;
        let mut logout = false;
        egui::Window::new(RichText::new(tr("Paramètres")).font(title_font(18.0)))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            // (Assez large pour six miniatures de thème par rangée)
            .default_width(600.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .id(egui::Id::unique("fenetre-parametres"))
            .show(ctx, |ui| {
                // Onglets : chaque page reste courte
                let tab = &mut self.settings_tab;
                ui.horizontal(|ui| {
                    for (i, name) in ["Général", "Apparence", "Compte"].into_iter().enumerate() {
                        if tab_button(ui, &p, tr(name), *tab == i).clicked() {
                            *tab = i;
                        }
                    }
                });
                ui.add_space(10.0);
                let tab = *tab;
                // Plus haut que la fenêtre (petit écran) : on fait défiler plutôt que de couper
                let max_h = (ctx.content_rect().height() - 190.0).max(200.0);
                egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                if tab == 1 {
                    appearance(ui, &p, draft, &mut self.editor);
                    return;
                }
                if tab == 2 {
                    self_account(ui, &p, v, &mut self.pwd_old, &mut self.pwd_new, &mut self.pwd_new2, &mut pwd, &mut logout, self.updates.as_ref(), self.core.config_dir());
                    return;
                }
                // Rubriques titrées, chaque réglage dit concrètement ce qu'il fait
                ui.spacing_mut().item_spacing.y = 6.0;
                theme::section(ui, &p, tr("Fichiers reçus"));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr("Dossier de réception")).color(p.muted));
                    ui.label(short_path(&draft.download_dir)).on_hover_text(draft.download_dir.display().to_string());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::ghost_button(ui, &p, tr("Changer…"), p.text).clicked() {
                            if let Some(d) = rfd::FileDialog::new().set_directory(&draft.download_dir).pick_folder() {
                                draft.download_dir = d;
                            }
                        }
                    });
                });
                ui.checkbox(&mut draft.ask_each_time, tr("Choisir l'emplacement à chaque réception"))
                    .on_hover_text(tr("Sinon, les fichiers acceptés sont enregistrés directement dans le dossier de réception."));
                ui.checkbox(&mut draft.open_when_done, tr("Afficher le fichier dans l'Explorateur une fois reçu"));

                ui.add_space(10.0);
                theme::section(ui, &p, tr("Notifications et démarrage"));
                ui.checkbox(&mut draft.notifications, tr("M'avertir des fichiers et demandes d'ami reçus"))
                    .on_hover_text(tr("Notification Windows, même quand l'application est réduite"));
                if update::store_install() {
                    // Paquet du Store : le lancement au démarrage se règle dans Windows
                    ui.horizontal(|ui| {
                        ui.label(tr("Lancer au démarrage de Windows"));
                        if theme::ghost_button(ui, &p, tr("Réglages Windows…"), p.text).on_hover_text(tr("Paramètres › Applications › Démarrage")).clicked() {
                            let _ = std::process::Command::new("explorer").arg("ms-settings:startupapps").spawn();
                        }
                    });
                } else {
                    ui.checkbox(&mut draft.start_with_windows, tr("Lancer au démarrage de Windows"));
                    ui.checkbox(&mut draft.context_menu, tr("Envoyer un fichier par clic droit dans l'Explorateur"))
                        .on_hover_text(tr("Ajoute « Envoyer avec SendDirect » quand vous faites un clic droit sur un fichier ou un dossier (Windows 11 : dans « Afficher d'autres options »)."));
                }

                ui.add_space(10.0);
                theme::section(ui, &p, tr("Liens d'ami"));
                ui.horizontal(|ui| {
                    ui.label(tr("Durée de validité de mon lien d'ami"));
                    ui.add(egui::DragValue::new(&mut draft.invite_hours).range(1..=720).suffix(tr(" heures")));
                });
                ui.checkbox(&mut draft.single_use_links, tr("Un lien ne sert qu'à une seule personne"))
                    .on_hover_text(tr("Dès que vous acceptez la demande d'ami, le lien ne fonctionne plus : personne d'autre ne peut s'en servir."));

                ui.add_space(10.0);
                theme::section(ui, &p, tr("Langue"));
                ui.horizontal(|ui| {
                    ui.label(tr("Langue de l'application"));
                    let auto = tr("Automatique (Windows)");
                    let shown = draft.language.map_or(auto, Lang::native_name);
                    egui::ComboBox::from_id_salt("langue").selected_text(shown).width(200.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut draft.language, None, auto);
                        for l in Lang::ALL {
                            ui.selectable_value(&mut draft.language, Some(l), l.native_name());
                        }
                    });
                });
                });
                // « Enregistrer » sous chaque onglet (sauf Compte : ses actions sont immédiates)
                if tab != 2 {
                    ui.add_space(8.0);
                    let changed = *draft != v.settings;
                    if theme::primary_button(ui, &p, tr("Enregistrer"), changed, None).clicked() {
                        save = true;
                    }
                }
            });
        if save {
            if let Some(mut d) = self.draft.clone() {
                if d.context_menu != v.settings.context_menu {
                    if let Err(e) = notify::set_context_menu(d.context_menu, tr("Envoyer avec SendDirect")) {
                        self.local_notice(&e.to_string(), true);
                        d.context_menu = v.settings.context_menu;
                    }
                }
                if d.start_with_windows != v.settings.start_with_windows {
                    if let Err(e) = notify::set_autostart(d.start_with_windows) {
                        self.local_notice(&e.to_string(), true);
                        d.start_with_windows = v.settings.start_with_windows;
                    }
                }
                self.core.send(Cmd::SaveSettings(d));
            }
            self.draft = None;
            self.settings_open = false;
        }
        if pwd {
            self.core.send(Cmd::ChangePassword { old: std::mem::take(&mut self.pwd_old), new: std::mem::take(&mut self.pwd_new) });
            self.pwd_new2.clear();
        }
        if logout {
            self.core.send(Cmd::Logout);
            // Rien du compte précédent ne doit rester à l'écran
            self.selected.clear();
            self.text_draft.clear();
            self.text_title.clear();
            self.attach.clear();
            self.settings_open = false;
            self.friends_open = false;
            self.adding = false;
            self.details = None;
            self.rename_box = None;
            self.confirm_remove = None;
            self.add_input.clear();
            // Sinon l'historique (et un renommage en cours) réapparaîtraient à la connexion suivante
            self.history_open = false;
            self.history_filter.clear();
            self.confirm_clear_history = false;
            self.rename = None;
            self.revealed.clear();
        }
        if !open || !self.settings_open {
            self.settings_open = false;
            self.draft = None;
            // Les mots de passe saisis ne restent pas en mémoire
            self.pwd_old.clear();
            self.pwd_new.clear();
            self.pwd_new2.clear();
        }
    }

    fn notices(&self, ctx: &egui::Context, v: &View) {
        let p = self.p;
        if v.notices.is_empty() {
            return;
        }
        // Sous les fenêtres ouvertes (paramètres, historique…) : elles restent lisibles
        // Panneau d'amis ouvert : à sa gauche, pas à moitié caché dessous
        let dx = if self.friends_open { -(340.0_f32.min(ctx.content_rect().width() - 40.0) + 18.0) } else { -18.0 };
        egui::Area::new(egui::Id::unique("notices")).anchor(Align2::RIGHT_BOTTOM, [dx, -18.0]).order(egui::Order::Middle).interactable(false).show(ctx, |ui| {
            ui.set_max_width(400.0);
            let skip = v.notices.len().saturating_sub(2);
            for (text, error, age) in v.notices.iter().skip(skip) {
                let c = if *error { p.danger } else { p.accent };
                // Apparition puis disparition en fondu
                let alpha = (age * 4.0).min(1.0).min((NOTICE_SECS - age).clamp(0.0, 1.0));
                ui.scope(|ui| {
                    ui.set_opacity(alpha);
                    egui::Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0, if *error { with_alpha(c, 140) } else { p.line_strong }))
                        .corner_radius(12)
                        .inner_margin(egui::Margin::symmetric(14, 10))
                        .shadow(egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(180) })
                        .show(ui, |ui| {
                            // Texte long (nom de fichier) : sur plusieurs lignes, pas sur toute la largeur de la fenêtre
                            ui.set_max_width(372.0);
                            ui.horizontal_top(|ui| {
                                ui.label(RichText::new(if *error { "⚠" } else { "✔" }).font(title_font(15.0)).color(c));
                                ui.add(egui::Label::new(RichText::new(i18n::text(text).into_owned()).color(p.text)).wrap());
                            });
                        });
                });
                ui.add_space(6.0);
            }
        });
    }
}

impl App {
    /// Choix du statut sous l'avatar : en ligne, absent, ne pas déranger, invisible.
    fn status_popup(&mut self, ctx: &egui::Context, v: &View) {
        if !self.status_menu {
            return;
        }
        let Some(me) = v.me.clone() else {
            self.status_menu = false;
            return;
        };
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.status_menu = false;
            return;
        }
        let p = self.p;
        let current = v.settings.presence;
        let anchor = self.status_at;
        const W: f32 = 250.0;
        let x = (anchor.right() - W - 20.0).max(8.0);
        let mut chosen = None;
        let area = egui::Area::new(egui::Id::unique("menu-statut")).order(egui::Order::Foreground).fixed_pos(pos2(x, anchor.bottom() + 8.0)).show(ctx, |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.line_strong))
                .corner_radius(14)
                .inner_margin(egui::Margin::same(10))
                .shadow(egui::Shadow { offset: [0, 10], blur: 32, spread: 0, color: Color32::from_black_alpha(180) })
                .show(ui, |ui| {
                    ui.set_width(W);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        let dot = Dot::of(v.conn == ConnState::Connected, v.shown);
                        theme::avatar(ui, &p, &me.name, 38.0, Some(dot));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.add(egui::Label::new(RichText::new(&me.name).font(title_font(15.0))).truncate());
                            // Absent automatique : dit pourquoi
                            let label = if v.shown != current { tr("Absent (PC inutilisé)") } else { tr(current.label()) };
                            ui.label(RichText::new(label).small().color(theme::presence_color(&p, v.shown)));
                        });
                    });
                    ui.add_space(6.0);
                    let (line, _) = ui.allocate_exact_size(vec2(W, 1.0), Sense::hover());
                    ui.painter().rect_filled(line, 0.0, p.line);
                    ui.add_space(4.0);
                    theme::section(ui, &p, tr("Statut"));
                    for pr in Presence::ALL {
                        if presence_row(ui, &p, pr, pr == current).clicked() {
                            chosen = Some(pr);
                        }
                    }
                });
        });
        ctx.move_to_top(area.response.layer_id);
        if let Some(pr) = chosen {
            if pr != current {
                self.core.send(Cmd::SetPresence(pr));
            }
            self.status_menu = false;
            return;
        }
        // Un clic ailleurs referme le menu (un clic sur l'avatar le referme aussi, par lui-même)
        let menu = area.response.rect;
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.press_origin().is_some_and(|pos| !menu.contains(pos) && !anchor.contains(pos)));
        if outside {
            self.status_menu = false;
        }
    }

    /// Fermeture demandée pendant un transfert : fermer quand même, réduire ou rester.
    fn close_window(&mut self, ctx: &egui::Context, v: &View) {
        if !self.confirm_close {
            return;
        }
        let p = self.p;
        let n = v.transfers.iter().filter(|t| matches!(t.status, Status::Transferring | Status::Accepted)).count();
        egui::Area::new(egui::Id::unique("voile-fermeture")).fixed_pos(pos2(0.0, 0.0)).order(egui::Order::Foreground).show(ctx, |ui| {
            let screen = ctx.content_rect();
            ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(170));
        });
        let dialog = egui::Window::new(RichText::new(tr(if n > 1 { "Des transferts sont en cours" } else { "Un transfert est en cours" })).font(title_font(18.0)))
            .id(egui::Id::unique("fenetre-fermeture"))
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .default_width(420.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let text = if n > 1 {
                    trf("Fermer l'application coupe les {} transferts en cours : ils reprendront là où ils en étaient, mais seulement quand elle sera rouverte des deux côtés.", &[&n])
                } else {
                    tr("Fermer l'application coupe le transfert : il reprendra là où il en était, mais seulement quand elle sera rouverte des deux côtés.").to_string()
                };
                ui.label(RichText::new(text).color(p.text));
                ui.add_space(4.0);
                ui.label(RichText::new(tr("Réduire la fenêtre laisse continuer les transferts.")).small().color(p.muted));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, &p, tr("Réduire"), true, None).clicked() {
                        self.confirm_close = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    }
                    if theme::ghost_button(ui, &p, tr("Rester"), p.text).clicked() {
                        self.confirm_close = false;
                    }
                    if theme::ghost_button(ui, &p, tr("Fermer quand même"), p.danger).clicked() {
                        self.confirm_close = false;
                        self.close_ok = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        // Un clic sur le voile le ferait passer devant la question : elle reste au-dessus
        if let Some(d) = dialog {
            ctx.move_to_top(d.response.layer_id);
        }
    }

    /// Le cœur réseau s'est arrêté sur une erreur grave : on le dit clairement et on propose de redémarrer.
    fn fatal_window(&mut self, ctx: &egui::Context, why: &str) {
        let p = self.p;
        egui::Area::new(egui::Id::unique("voile-erreur")).fixed_pos(pos2(0.0, 0.0)).order(egui::Order::Foreground).show(ctx, |ui| {
            let screen = ctx.content_rect();
            ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(190));
        });
        let dialog = egui::Window::new(RichText::new(tr("Un problème est survenu")).font(title_font(18.0)))
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .default_width(420.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(tr("La partie réseau de l'application s'est arrêtée. Redémarrez-la : vos amis et vos transferts en cours sont conservés et reprendront.")).color(p.text));
                ui.add_space(4.0);
                ui.label(RichText::new(trf("Détail : {}", &[&i18n::text(why)])).small().color(p.muted));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, &p, tr("Redémarrer"), true, None).clicked() {
                        // L'état est déjà enregistré ; la nouvelle copie attend que celle-ci se ferme
                        update::relaunch();
                        self.close_ok = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if theme::ghost_button(ui, &p, tr("Voir le rapport"), p.text).clicked() {
                        open_path(&tf_core::journal::dir(self.core.config_dir()));
                    }
                });
            });
        if let Some(d) = dialog {
            ctx.move_to_top(d.response.layer_id);
        }
    }

    /// Éditeur de halos : l'application reste affichée mais ne réagit plus ; un clic pose
    /// un halo, un clic sur un halo le choisit (couleur, taille), un glisser le déplace.
    fn halo_editor(&mut self, ctx: &egui::Context, v: &View) {
        let p = self.p;
        let screen = ctx.content_rect();
        let Some(ed) = self.editor.as_mut() else { return };
        let (mut save, mut cancel) = (false, false);

        // Calque qui capte tous les clics : plus rien de l'application n'est cliquable
        let catcher = egui::Area::new(egui::Id::unique("editeur-halos")).fixed_pos(screen.min).order(egui::Order::Foreground).show(ctx, |ui| {
            let resp = ui.allocate_rect(screen, Sense::click_and_drag());
            let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
            if resp.drag_started() {
                ed.dragging = pointer.and_then(|pos| halo_at(&ed.halos, screen, pos));
                if ed.dragging.is_some() {
                    ed.selected = ed.dragging;
                }
            }
            if let (Some(i), Some(pos)) = (ed.dragging, pointer) {
                if resp.dragged() {
                    if let Some(h) = ed.halos.get_mut(i) {
                        h.x = ((pos.x - screen.left()) / screen.width()).clamp(0.0, 1.0);
                        h.y = ((pos.y - screen.top()) / screen.height()).clamp(0.0, 1.0);
                    }
                }
            }
            if resp.drag_stopped() {
                ed.dragging = None;
            }
            if resp.clicked() {
                if let Some(pos) = pointer {
                    match halo_at(&ed.halos, screen, pos) {
                        Some(i) => ed.selected = Some(i),
                        None => {
                            // Nouveau halo : la couleur et la taille du halo choisi
                            let base = ed.selected.and_then(|i| ed.halos.get(i)).copied().unwrap_or_default();
                            let x = ((pos.x - screen.left()) / screen.width()).clamp(0.0, 1.0);
                            let y = ((pos.y - screen.top()) / screen.height()).clamp(0.0, 1.0);
                            ed.halos.push(Halo { x, y, ..base });
                            ed.selected = Some(ed.halos.len() - 1);
                        }
                    }
                }
            }
            if resp.hovered() {
                let over = resp.hover_pos().and_then(|pos| halo_at(&ed.halos, screen, pos)).is_some();
                ui.ctx().set_cursor_icon(if ed.dragging.is_some() {
                    egui::CursorIcon::Grabbing
                } else if over {
                    egui::CursorIcon::Grab
                } else {
                    egui::CursorIcon::Crosshair
                });
            }
            // Cadre : on est en train de personnaliser
            let painter = ui.painter();
            painter.rect_stroke(screen.shrink(1.0), 0.0, Stroke::new(2.0, with_alpha(p.accent, 160)), StrokeKind::Inside);
            let scale = screen.height() / 620.0;
            for (i, h) in ed.halos.iter().enumerate() {
                let c = halo_pos(h, screen);
                let sel = ed.selected == Some(i);
                if sel {
                    // Étendue du halo
                    painter.circle_stroke(c, h.size * 0.58 * scale, Stroke::new(1.0, Color32::from_white_alpha(60)));
                }
                let r = if sel { 9.0 } else { 7.0 };
                painter.circle_filled(c, r + 2.0, Color32::from_black_alpha(140));
                painter.circle_filled(c, r, rgb(h.color));
                painter.circle_stroke(c, r, Stroke::new(2.0, Color32::WHITE));
                if sel {
                    painter.circle_stroke(c, r + 5.0, Stroke::new(1.5, Color32::WHITE));
                }
            }
        });
        ctx.move_to_top(catcher.response.layer_id);

        // Outils : au-dessus du calque, déplaçables par leur titre
        let editing = ed.editing.is_some();
        let tools = egui::Window::new(RichText::new(tr("Personnaliser les halos")).font(title_font(16.0)))
            .id(egui::Id::unique("outils-halos"))
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .default_pos(pos2(screen.right() - 290.0, screen.top() + 70.0))
            .default_width(250.0)
            .show(ctx, |ui| {
                ui.set_width(250.0);
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.add(egui::Label::new(RichText::new(tr("Cliquez sur l'application pour poser un halo. Cliquez sur un halo pour le choisir, faites-le glisser pour le déplacer.")).small().color(p.muted)).wrap());
                ui.add_space(4.0);
                match ed.selected.filter(|&i| i < ed.halos.len()) {
                    Some(i) => {
                        theme::section(ui, &p, tr("Halo choisi"));
                        ui.spacing_mut().slider_width = 150.0;
                        let h = &mut ed.halos[i];
                        let mut c = rgb(h.color);
                        if egui::widgets::color_picker::color_picker_color32(ui, &mut c, egui::widgets::color_picker::Alpha::Opaque) {
                            h.color = [c.r(), c.g(), c.b()];
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().slider_width = 170.0;
                            ui.label(RichText::new(tr("Taille")).color(p.muted));
                            ui.add(egui::Slider::new(&mut h.size, theme::HALO_MIN..=theme::HALO_MAX).show_value(false));
                        });
                        if theme::ghost_button(ui, &p, tr("Supprimer ce halo"), p.danger).clicked() {
                            ed.halos.remove(i);
                            ed.selected = None;
                        }
                    }
                    None => {
                        let n = ed.halos.len();
                        let text = match n {
                            0 => tr("Aucun halo pour l'instant.").to_string(),
                            1 => tr("1 halo. Cliquez dessus pour changer sa couleur.").to_string(),
                            _ => trf("{} halos. Cliquez sur l'un d'eux pour changer sa couleur.", &[&n]),
                        };
                        ui.label(RichText::new(text).color(p.text));
                    }
                }
                ui.add_space(6.0);
                theme::section(ui, &p, tr("Thème"));
                ui.add(theme::field(&mut ed.name, tr("Nom du thème"), &p).desired_width(f32::INFINITY));
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    let ok = !ed.halos.is_empty() && !ed.name.trim().is_empty();
                    if theme::primary_button(ui, &p, if editing { tr("Enregistrer") } else { tr("Enregistrer le thème") }, ok, None).clicked() && ok {
                        save = true;
                    }
                    if theme::ghost_button(ui, &p, tr("Annuler"), p.text).clicked() {
                        cancel = true;
                    }
                });
            });
        if let Some(t) = &tools {
            ctx.move_to_top(t.response.layer_id);
        }

        if save {
            let Some(ed) = self.editor.take() else { return };
            let theme = HaloTheme { name: ed.name.trim().chars().take(40).collect(), halos: ed.halos };
            // Liste de départ : celle en cours de réglage (un thème a pu être supprimé)
            let mut saved = self.draft.as_ref().map_or_else(|| v.settings.look.saved.clone(), |d| d.look.saved.clone());
            let idx = match ed.editing {
                Some(i) if i < saved.len() => {
                    saved[i] = theme;
                    i
                }
                _ => {
                    saved.push(theme);
                    saved.len() - 1
                }
            };
            // Enregistré tout de suite (le reste des paramètres en cours de réglage ne l'est pas)
            let mut s = v.settings.clone();
            s.look.saved = saved.clone();
            s.look.mode = LookMode::Halos;
            s.look.custom = Some(idx);
            self.core.send(Cmd::SaveSettings(s));
            if let Some(d) = &mut self.draft {
                d.look.saved = saved;
                d.look.mode = LookMode::Halos;
                d.look.custom = Some(idx);
            }
        } else if cancel {
            self.editor = None;
        }
    }

    /// Un bandeau de mise à jour est-il à afficher ?
    fn banner_shown(&self) -> bool {
        self.updates.as_ref().is_some_and(|u| {
            matches!(u.get(), update::State::Available(_) | update::State::Downloading { .. } | update::State::Installed | update::State::Failed { release: Some(_), .. })
        })
    }

    /// Bandeau flottant (écran de connexion, où il ne cache rien).
    fn update_banner(&mut self, ctx: &egui::Context) {
        if !self.banner_shown() {
            return;
        }
        egui::Area::new(egui::Id::unique("mise-a-jour")).anchor(Align2::CENTER_TOP, [0.0, 12.0]).order(egui::Order::Foreground).show(ctx, |ui| self.banner_body(ui));
    }

    /// Bandeau quand une nouvelle version est disponible. Sur l'écran principal, il prend
    /// sa place sous la barre du haut (le contenu descend au lieu d'être caché).
    fn banner_body(&mut self, ui: &mut egui::Ui) {
        let p = self.p;
        let ctx = ui.ctx().clone();
        let Some(u) = self.updates.clone() else { return };
        let state = u.get();
        let (title, sub, release) = match &state {
            update::State::Available(r) => {
                // Prévenir : le redémarrage coupe les transferts (ils reprennent tout seuls ensuite)
                let busy = self.core.lock().transfers.iter().any(|t| matches!(t.status, Status::Transferring | Status::Accepted));
                let sub = if busy {
                    tr("Les transferts en cours reprendront tout seuls après le redémarrage").to_string()
                } else {
                    trf("Vous avez la version {}", &[&update::VERSION])
                };
                (trf("Nouvelle version {} disponible", &[&r.version]), sub, Some(r.clone()))
            }
            update::State::Downloading { release, .. } => (trf("Téléchargement de la version {}…", &[&release.version]), String::new(), None),
            update::State::Installed => (tr("Mise à jour installée : redémarrage…").to_string(), String::new(), None),
            update::State::Failed { release: Some(r), error } => (tr("La mise à jour n'a pas pu s'installer").to_string(), i18n::text(error).into_owned(), Some(r.clone())),
            _ => return,
        };
        {
            let frame = egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, with_alpha(p.accent, 130)))
                .corner_radius(14)
                .inner_margin(egui::Margin::symmetric(16, 12))
                .shadow(egui::Shadow { offset: [0, 10], blur: 34, spread: 0, color: with_alpha(p.accent, 40) });
            frame.show(ui, |ui| {
                ui.set_width(540.0_f32.min(ui.available_width()));
                ui.horizontal(|ui| {
                    // Flèche vers le bas dans un rond lumineux
                    let (r, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                    ui.painter().add(theme::glow(r.center(), vec2(22.0, 22.0), with_alpha(p.accent, 60)));
                    ui.painter().circle_stroke(r.center(), 15.5, Stroke::new(1.0, with_alpha(p.accent, 160)));
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, "↓", title_font(16.0), p.accent);
                    // Place laissée aux boutons de droite : le texte va à la ligne avant eux
                    let room = (ui.available_width() - 270.0).max(120.0);
                    ui.vertical(|ui| {
                        ui.set_max_width(room);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add(egui::Label::new(RichText::new(&title).font(title_font(15.0))).wrap());
                        if !sub.is_empty() {
                            ui.add(egui::Label::new(RichText::new(&sub).small().color(if matches!(state, update::State::Failed { .. }) { p.danger } else { p.muted })).wrap());
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| match &state {
                        update::State::Available(_) => {
                            if theme::primary_button(ui, &p, tr("Mettre à jour"), true, None).clicked() {
                                if let Some(r) = release.clone() {
                                    let c = ctx.clone();
                                    u.install(r, move || {
                                        update::relaunch();
                                        c.send_viewport_cmd(egui::ViewportCommand::Close);
                                    });
                                }
                            }
                            if theme::ghost_button(ui, &p, tr("Plus tard"), p.muted).clicked() {
                                u.dismiss();
                            }
                        }
                        update::State::Failed { .. } => {
                            if theme::ghost_button(ui, &p, tr("Fermer"), p.muted).clicked() {
                                u.dismiss();
                            }
                            if theme::ghost_button(ui, &p, tr("Page de téléchargement"), p.text).clicked() {
                                if let Some(r) = &release {
                                    ctx.open_url(egui::OpenUrl::new_tab(&r.page));
                                }
                            }
                        }
                        _ => {}
                    });
                });
                if let update::State::Downloading { release, done } = &state {
                    ui.add_space(6.0);
                    let total = release_size(release);
                    let d = done.load(Ordering::Relaxed);
                    let frac = if total == 0 { 0.0 } else { d as f32 / total as f32 };
                    theme::progress(ui, &p, frac, true);
                    ui.label(RichText::new(format!("{} / {}", fmt_size(d), fmt_size(total))).small().color(p.muted));
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
                if let update::State::Available(r) = &state {
                    if !r.notes.trim().is_empty() {
                        ui.add_space(4.0);
                        egui::CollapsingHeader::new(RichText::new(tr("Nouveautés")).small().color(p.muted)).show(ui, |ui| {
                            ui.label(RichText::new(r.notes.trim()).small().color(p.muted));
                        });
                    }
                }
            });
        }
    }
}

fn release_size(r: &update::Release) -> u64 {
    r.size()
}

// ------------------------------------------------------------------ Petits composants

/// Place un bloc de largeur fixe au centre de l'écran.
fn centered(ui: &mut egui::Ui, width: f32, height: f32, add: impl FnOnce(&mut egui::Ui)) {
    let avail = ui.available_rect_before_wrap();
    let top = avail.top() + ((avail.height() - height) / 2.0).max(20.0);
    let rect = egui::Rect::from_min_size(pos2(avail.center().x - width / 2.0, top), vec2(width, height.max(avail.height() - top)));
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
    add(&mut child);
}

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Onglet « Apparence » : des halos (thèmes prêts ou personnels) ou une couleur pour toute l'application.
fn appearance(ui: &mut egui::Ui, p: &Palette, s: &mut Settings, editor: &mut Option<HaloEditor>) {
    ui.add_space(2.0);
    let gap = 12.0;
    let w = ((ui.available_width() - gap) / 2.0).floor();
    let (hp, hs) = match s.look.custom_theme() {
        Some(t) => theme::custom_scene(&t.halos),
        None => theme::preset(s.theme),
    };
    let (cp, cs) = theme::resolve(s.theme, &tf_core::Look { mode: LookMode::Couleur, ..s.look.clone() });
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        if mode_card(ui, p, w, &hs, hp.accent, tr("Halos"), s.look.mode == LookMode::Halos).clicked() {
            s.look.mode = LookMode::Halos;
        }
        if mode_card(ui, p, w, &cs, cp.accent, tr("Couleur"), s.look.mode == LookMode::Couleur).clicked() {
            s.look.mode = LookMode::Couleur;
        }
    });
    ui.add_space(14.0);

    if s.look.mode == LookMode::Couleur {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().slider_width = 170.0;
            let mut c = rgb(s.look.color);
            if egui::widgets::color_picker::color_picker_color32(ui, &mut c, egui::widgets::color_picker::Alpha::Opaque) {
                s.look.color = [c.r(), c.g(), c.b()];
            }
        });
        return;
    }

    // Thèmes prêts, puis ceux de l'utilisateur, puis « Personnaliser »
    const PER_ROW: usize = 6;
    let gap = 8.0;
    let w = ((ui.available_width() - gap * (PER_ROW as f32 - 1.0)) / PER_ROW as f32).floor();
    #[derive(Clone, Copy)]
    enum Tile {
        Preset(Theme),
        Mine(usize),
        New,
    }
    let tiles: Vec<Tile> = theme::THEMES.iter().map(|&t| Tile::Preset(t)).chain((0..s.look.saved.len()).map(Tile::Mine)).chain([Tile::New]).collect();
    let mut open_editor = false;
    for row in tiles.chunks(PER_ROW) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for &tile in row {
                let clicked = match tile {
                    Tile::Preset(t) => {
                        let (tp, ts) = theme::preset(t);
                        scene_tile(ui, p, w, &ts, tp.accent, theme::theme_name(t), s.look.custom.is_none() && s.theme == t).clicked()
                    }
                    Tile::Mine(i) => {
                        let (tp, ts) = theme::custom_scene(&s.look.saved[i].halos);
                        scene_tile(ui, p, w, &ts, tp.accent, &s.look.saved[i].name, s.look.custom == Some(i)).clicked()
                    }
                    Tile::New => new_tile(ui, p, w).clicked(),
                };
                if clicked {
                    match tile {
                        Tile::Preset(t) => {
                            s.theme = t;
                            s.look.custom = None;
                        }
                        Tile::Mine(i) => s.look.custom = Some(i),
                        Tile::New => open_editor = true,
                    }
                }
            }
        });
    }
    ui.add_space(4.0);
    if let Some(i) = s.look.custom.filter(|&i| i < s.look.saved.len()) {
        ui.horizontal(|ui| {
            if theme::ghost_button(ui, p, tr("Modifier ce thème"), p.text).clicked() {
                let t = &s.look.saved[i];
                *editor = Some(HaloEditor { halos: t.halos.clone(), selected: None, dragging: None, name: t.name.clone(), editing: Some(i) });
            }
            if theme::ghost_button(ui, p, tr("Supprimer ce thème"), p.danger).clicked() {
                s.look.saved.remove(i);
                s.look.custom = None;
            }
        });
    }
    if open_editor {
        // Point de départ : les halos du thème choisi
        let halos = match s.look.custom_theme() {
            Some(t) => t.halos.clone(),
            None => theme::preset_halos(s.theme),
        };
        let name = trf("Mon thème {}", &[&(s.look.saved.len() + 1)]);
        *editor = Some(HaloEditor { halos, selected: None, dragging: None, name, editing: None });
    }
}

/// Grand choix « Halos » / « Couleur » : un aperçu et son nom.
fn mode_card(ui: &mut egui::Ui, p: &Palette, w: f32, scene: &Scene, accent: Color32, title: &str, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 116.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let preview = egui::Rect::from_min_size(rect.min, vec2(w, 84.0));
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 12.0, Color32::from_white_alpha(if resp.hovered() { 10 } else { 5 }));
    theme::paint_scene(&ui.painter_at(preview.shrink(1.0)), preview.shrink(1.0), scene, false);
    // Un bouton factice : la couleur des boutons
    let b = egui::Rect::from_center_size(preview.center(), vec2(64.0, 20.0));
    painter.rect_filled(b, 6.0, accent);
    let stroke = if selected { Stroke::new(2.0, accent) } else { Stroke::new(1.0, if resp.hovered() { p.line_strong } else { p.line }) };
    painter.rect_stroke(rect, 12.0, stroke, StrokeKind::Inside);
    let mid = (preview.bottom() + rect.bottom()) / 2.0;
    painter.text(pos2(rect.left() + 14.0, mid), Align2::LEFT_CENTER, title, title_font(14.5), p.text);
    if selected {
        painter.circle_filled(pos2(rect.right() - 16.0, mid), 7.0, accent);
        painter.text(pos2(rect.right() - 16.0, mid), Align2::CENTER_CENTER, "✔", egui::FontId::proportional(9.0), p.bg);
    }
    resp
}

/// Miniature d'un thème de halos et son nom ; la sélection est entourée de sa couleur.
fn scene_tile(ui: &mut egui::Ui, p: &Palette, w: f32, scene: &Scene, accent: Color32, name: &str, selected: bool) -> egui::Response {
    let tile = vec2(w, (w * 0.62).round());
    let (rect, resp) = ui.allocate_exact_size(vec2(w, tile.y + 18.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(name);
    let r = egui::Rect::from_min_size(rect.min, tile);
    theme::paint_scene(&ui.painter_at(r.shrink(1.0)), r.shrink(1.0), scene, false);
    let stroke = if selected {
        Stroke::new(2.0, accent)
    } else if resp.hovered() {
        Stroke::new(1.0, p.line_strong)
    } else {
        Stroke::new(1.0, p.line)
    };
    ui.painter().rect_stroke(r, 8.0, stroke, StrokeKind::Inside);
    // Nom (coupé à la largeur de la miniature)
    let color = if selected { p.text } else { p.muted };
    ui.painter_at(rect).text(pos2(r.center().x, r.bottom() + 9.0), Align2::CENTER_CENTER, name, egui::FontId::proportional(11.5), color);
    resp
}

/// Dernière case : créer un thème de halos.
fn new_tile(ui: &mut egui::Ui, p: &Palette, w: f32) -> egui::Response {
    let tile = vec2(w, (w * 0.62).round());
    let (rect, resp) = ui.allocate_exact_size(vec2(w, tile.y + 18.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let r = egui::Rect::from_min_size(rect.min, tile).shrink(1.0);
    let color = if resp.hovered() { p.accent } else { p.line_strong };
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    for c in corners.windows(2) {
        ui.painter().extend(egui::Shape::dashed_line(&[c[0], c[1]], Stroke::new(1.0, color), 4.0, 4.0));
    }
    ui.painter().text(r.center(), Align2::CENTER_CENTER, "+", title_font(22.0), if resp.hovered() { p.accent } else { p.muted });
    ui.painter().text(pos2(r.center().x, r.bottom() + 10.0), Align2::CENTER_CENTER, tr("Personnaliser"), egui::FontId::proportional(11.5), p.text);
    resp
}

/// Halo sous le pointeur (sa poignée), le plus proche s'il y en a plusieurs.
fn halo_at(halos: &[Halo], screen: egui::Rect, pos: Pos2) -> Option<usize> {
    halos
        .iter()
        .enumerate()
        .map(|(i, h)| (i, halo_pos(h, screen).distance(pos)))
        .filter(|(_, d)| *d < 18.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

fn halo_pos(h: &Halo, screen: egui::Rect) -> Pos2 {
    pos2(screen.left() + screen.width() * h.x, screen.top() + screen.height() * h.y)
}

/// Onglet de la fenêtre des paramètres.
fn tab_button(ui: &mut egui::Ui, p: &Palette, text: &str, selected: bool) -> egui::Response {
    let color = if selected { p.text } else { p.muted };
    let galley = ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(14.5), color);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(28.0, 14.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 8.0, with_alpha(p.accent, 30));
        painter.line_segment([rect.left_bottom() + vec2(12.0, -1.5), rect.right_bottom() + vec2(-12.0, -1.5)], Stroke::new(2.0, p.accent));
    } else if resp.hovered() {
        painter.rect_filled(rect, 8.0, Color32::from_white_alpha(8));
    }
    painter.galley(rect.center() - galley.size() / 2.0, galley, color);
    resp
}

/// Onglet « Compte » : compte, mot de passe et application.
#[allow(clippy::too_many_arguments)]
fn self_account(
    ui: &mut egui::Ui,
    p: &Palette,
    v: &View,
    pwd_old: &mut String,
    pwd_new: &mut String,
    pwd_new2: &mut String,
    pwd: &mut bool,
    logout: &mut bool,
    updates: Option<&update::Updater>,
    config_dir: &Path,
) {
    if let Some(me) = &v.me {
        theme::section(ui, p, tr("Mon compte"));
        // Le nom et « Se déconnecter » sur une seule ligne
        ui.horizontal(|ui| {
            theme::avatar(ui, p, &me.name, 32.0, None);
            ui.label(RichText::new(&me.name).font(title_font(15.0))).on_hover_text(trf("Empreinte de votre clé : {}", &[&me.fingerprint]));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::ghost_button(ui, p, tr("Se déconnecter"), p.danger).clicked() {
                    *logout = true;
                }
            });
        });
        egui::CollapsingHeader::new(RichText::new(tr("Changer le mot de passe")).color(p.muted)).show(ui, |ui| {
            ui.add(theme::field(pwd_old, tr("Mot de passe actuel"), p).password(true));
            ui.add(theme::field(pwd_new, tr("Nouveau mot de passe (8 caractères min.)"), p).password(true));
            // Saisi deux fois : une faute de frappe rendrait le compte inaccessible
            // (le mot de passe ne peut pas être récupéré)
            ui.add(theme::field(pwd_new2, tr("Confirmer le nouveau mot de passe"), p).password(true));
            let same = pwd_new == pwd_new2;
            let ok = !pwd_old.is_empty() && pwd_new.chars().count() >= 8 && same;
            if theme::primary_button(ui, p, tr("Changer le mot de passe"), ok, None).clicked() && ok {
                *pwd = true;
            }
            if !same && !pwd_new2.is_empty() {
                ui.colored_label(p.danger, tr("Les mots de passe ne correspondent pas"));
            }
        });

    }

    ui.add_space(10.0);
    theme::section(ui, p, tr("Application"));
    ui.horizontal(|ui| {
        ui.label(RichText::new(trf("Version {}", &[&update::VERSION])).color(p.text));
        if update::store_install() {
            ui.label(RichText::new(tr("· mises à jour par le Microsoft Store")).small().color(p.muted));
        }
        if let Some(u) = updates {
            let status = match u.get() {
                update::State::Checking => tr("recherche…").to_string(),
                update::State::UpToDate => tr("à jour").to_string(),
                update::State::Available(r) => trf("version {} disponible", &[&r.version]),
                update::State::Failed { release: None, error } => trf("vérification impossible : {}", &[&i18n::text(&error)]),
                _ => String::new(),
            };
            if !status.is_empty() {
                ui.label(RichText::new(format!("· {status}")).small().color(p.muted));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::ghost_button(ui, p, tr("Rechercher une mise à jour"), p.text).clicked() {
                    u.check_in_background();
                }
            });
        }
    });
    // Rapports de plantage et journal d'erreurs (restent sur ce PC)
    let reports = tf_core::journal::dir(config_dir);
    if reports.exists() {
        let r = ui.add(egui::Button::new(RichText::new(tr("Ouvrir le dossier des rapports d'erreur")).small().color(p.muted)).frame(false));
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            open_path(&reports);
        }
    }
}

/// Pastille « destinataire » : avatar + nom + ▾, ou « choisir un ami ».
/// Destinataire choisi (et nombre d'autres : « bob +2 »).
fn recipient_chip(ui: &mut egui::Ui, p: &Palette, f: Option<&FriendView>, more: usize) -> egui::Response {
    let text = f.map_or(tr("choisir un ami").to_string(), |f| if more > 0 { format!("{} +{more}", f.name) } else { f.name.clone() });
    let color = if f.is_some() { p.text } else { p.accent };
    let galley = ui.painter().layout_no_wrap(text, title_font(20.0), color);
    let lead = if f.is_some() { 34.0 } else { 14.0 };
    let size = vec2(lead + galley.size().x + 34.0, 42.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let painter = ui.painter();
    let hovered = resp.hovered();
    painter.rect_filled(rect, 21.0, Color32::from_white_alpha(if hovered { 14 } else { 7 }));
    painter.rect_stroke(rect, 21.0, Stroke::new(1.0, if f.is_none() { with_alpha(p.accent, 120) } else { p.line_strong }), StrokeKind::Inside);
    if let Some(f) = f {
        let c = pos2(rect.left() + 21.0, rect.center().y);
        painter.circle_filled(c, 14.0, Color32::from_white_alpha(12));
        let initial = f.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
        painter.text(c, Align2::CENTER_CENTER, initial, title_font(13.0), p.text);
        let dot = c + vec2(10.0, 10.0);
        painter.circle_filled(dot, 5.0, p.bg);
        theme::status_dot(painter, p, dot, Dot::of(f.online, f.presence));
    }
    painter.galley(pos2(rect.left() + lead + 6.0, rect.center().y - galley.size().y / 2.0), galley, color);
    // Chevron ▾ dessiné
    let ch = pos2(rect.right() - 18.0, rect.center().y);
    let s = Stroke::new(1.6, p.muted);
    painter.line_segment([ch + vec2(-4.5, -2.0), ch + vec2(0.0, 2.5)], s);
    painter.line_segment([ch + vec2(0.0, 2.5), ch + vec2(4.5, -2.0)], s);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Choix du menu « ••• » d'un ami.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FriendChoice {
    Rename,
    Security,
    Remove,
}

/// Nom à donner à un ami, ou `None` si rien ne change. Vide : il reprend son propre nom.
fn new_alias(input: &str, alias: Option<&str>, own: &str) -> Option<String> {
    let t = input.trim();
    if t == alias.unwrap_or(own) || (t.is_empty() && alias.is_none()) {
        None
    } else {
        Some(t.to_string())
    }
}

/// Premier lien web (http ou https) du texte, sans la ponctuation qui le suit.
fn web_link(text: &str) -> Option<&str> {
    let t = text.split_whitespace().find(|w| w.starts_with("https://") || w.starts_with("http://"))?;
    let t = t.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '»']);
    let ok = t.len() > 10 && !t.chars().any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '`'));
    ok.then_some(t)
}

/// Bouton carré à icône dessinée, avec une pastille de nombre éventuelle.
fn icon_button(ui: &mut egui::Ui, p: &Palette, active: bool, badge: usize, draw: impl FnOnce(&egui::Painter, Pos2, Color32)) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::click());
    let painter = ui.painter();
    let hovered = resp.hovered();
    if active || hovered {
        painter.rect_filled(rect, 10.0, Color32::from_white_alpha(if active { 16 } else { 10 }));
    }
    draw(painter, rect.center(), if active || hovered { p.text } else { p.muted });
    if badge > 0 {
        badge_dot(painter, p, rect.right_top() + vec2(-6.0, 6.0), badge);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Bouton « Amis » de la barre du haut (icône + texte + pastille des demandes).
fn friends_button(ui: &mut egui::Ui, p: &Palette, active: bool, badge: usize) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(tr("Amis").into(), title_font(14.0), Color32::PLACEHOLDER);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 50.0, 38.0), Sense::click());
    let painter = ui.painter();
    let hovered = resp.hovered();
    let fill = if active { Color32::from_white_alpha(18) } else if hovered { Color32::from_white_alpha(12) } else { Color32::from_white_alpha(6) };
    painter.rect_filled(rect, 10.0, fill);
    painter.rect_stroke(rect, 10.0, Stroke::new(1.0, if active { with_alpha(p.accent, 120) } else { p.line }), StrokeKind::Inside);
    let color = if active || hovered { p.text } else { mix_text(p) };
    people_icon(painter, pos2(rect.left() + 20.0, rect.center().y), color);
    painter.galley(pos2(rect.left() + 34.0, rect.center().y - galley.size().y / 2.0), galley, color);
    if badge > 0 {
        badge_dot(painter, p, rect.right_top() + vec2(-3.0, 3.0), badge);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr(if badge > 0 { "Amis · nouvelles demandes" } else { "Amis" }))
}

fn mix_text(p: &Palette) -> Color32 {
    theme::mix(p.muted, p.text, 0.5)
}

fn badge_dot(painter: &egui::Painter, p: &Palette, c: Pos2, n: usize) {
    painter.circle_filled(c, 9.0, p.bg);
    painter.circle_filled(c, 7.5, p.accent);
    // Au-delà de 9 : « 9+ » (et pas « 9 », qui laisserait croire qu'il n'y en a que 9)
    let (text, r) = if n > 9 { ("9+".to_string(), 9.5) } else { (n.to_string(), 7.5) };
    if n > 9 {
        painter.rect_filled(egui::Rect::from_center_size(c, vec2(r * 2.4 + 3.0, 18.0)), 9.0, p.bg);
        painter.rect_filled(egui::Rect::from_center_size(c, vec2(r * 2.4, 15.0)), 7.5, p.accent);
    }
    painter.text(c, Align2::CENTER_CENTER, text, title_font(10.5), p.on_accent);
}

/// Icône « deux personnes ».
fn people_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let person = |o: Pos2, r: f32, col: Color32| {
        let s = Stroke::new(1.6, col);
        painter.circle_stroke(o - vec2(0.0, r * 1.15), r, s);
        let body: Vec<Pos2> = (0..=16)
            .map(|i| {
                let a = std::f32::consts::PI * (1.0 + i as f32 / 16.0);
                o + vec2(a.cos() * r * 1.9, 6.5 + a.sin() * r * 1.5)
            })
            .collect();
        painter.add(egui::Shape::line(body, s));
    };
    person(c + vec2(4.5, -0.5), 2.6, with_alpha(color, 130));
    person(c + vec2(-1.5, 0.5), 3.2, color);
}

/// Icône « roue crantée ».
fn gear_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    painter.circle_stroke(c, 5.6, Stroke::new(1.6, color));
    painter.circle_stroke(c, 2.2, Stroke::new(1.5, color));
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::TAU / 8.0;
        let d = vec2(a.cos(), a.sin());
        painter.line_segment([c + d * 6.2, c + d * 8.6], Stroke::new(2.4, color));
    }
}

/// Icône « horloge » (historique).
fn clock_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.6, color);
    painter.circle_stroke(c, 7.4, s);
    painter.line_segment([c, c + vec2(0.0, -4.4)], s);
    painter.line_segment([c, c + vec2(3.2, 1.8)], s);
}

/// Décalage de l'heure locale par rapport à l'heure universelle (secondes) à la date
/// `at` : un transfert de janvier s'affiche à l'heure d'hiver même consulté en été.
fn local_offset_at(at: u64) -> i64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
        let at = at as i64;
        let (y, m, d) = civil(at.div_euclid(86_400));
        let s = at.rem_euclid(86_400);
        let utc = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDayOfWeek: 0, wDay: d as u16, wHour: (s / 3600) as u16, wMinute: (s % 3600 / 60) as u16, wSecond: (s % 60) as u16, wMilliseconds: 0 };
        // SAFETY : structures valides pendant l'appel (fuseau horaire actuel de Windows).
        let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
        if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
            return 0;
        }
        let local_secs = days_from_civil(local.wYear as i64, local.wMonth as u32, local.wDay as u32) * 86_400
            + local.wHour as i64 * 3600
            + local.wMinute as i64 * 60
            + local.wSecond as i64;
        local_secs - at
    }
    #[cfg(not(windows))]
    {
        let _ = at;
        0
    }
}

/// Nombre de jours depuis 1970 d'une date du calendrier (inverse de [`civil`]).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Date du calendrier (année, mois, jour) d'un nombre de jours depuis 1970.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// « aujourd'hui 14:05 », « hier 09:12 », « 3 déc. 18:00 », « 3 déc. 2025 18:00 ».
/// `offset` : décalage horaire à la date `at` ; `now_offset` : celui d'aujourd'hui.
fn fmt_when(at: u64, now: u64, offset: i64, now_offset: i64) -> String {
    const MONTHS: [&str; 12] = ["janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc."];
    let local = at as i64 + offset;
    let (day, secs) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let today = (now as i64 + now_offset).div_euclid(86_400);
    let hm = format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60);
    match today - day {
        0 => trf("aujourd'hui {}", &[&hm]),
        1 => trf("hier {}", &[&hm]),
        _ => {
            let (y, m, d) = civil(day);
            let (ty, _, _) = civil(today);
            let same_year = y == ty;
            match i18n::current() {
                Lang::Zh if same_year => format!("{m}月{d}日 {hm}"),
                Lang::Zh => format!("{y}年{m}月{d}日 {hm}"),
                Lang::En => {
                    const EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
                    let month = EN[(m - 1) as usize];
                    if same_year {
                        format!("{month} {d}, {hm}")
                    } else {
                        format!("{month} {d}, {y}, {hm}")
                    }
                }
                lang => {
                    const ES: [&str; 12] = ["ene.", "feb.", "mar.", "abr.", "may.", "jun.", "jul.", "ago.", "sept.", "oct.", "nov.", "dic."];
                    let month = if lang == Lang::Es { ES[(m - 1) as usize] } else { MONTHS[(m - 1) as usize] };
                    if same_year {
                        format!("{d} {month} {hm}")
                    } else {
                        format!("{d} {month} {y} {hm}")
                    }
                }
            }
        }
    }
}

/// État d'un transfert en quelques mots.
fn status_text(p: &Palette, t: &TransferView) -> (String, Color32) {
    let s = |x: &str| tr(x).to_string();
    // (Le texte du cœur est en français : relu tel quel, traduit à l'affichage)
    let shown = || lower_first(&i18n::text(&t.text));
    match t.status {
        Status::Waiting => (s("en attente de son accord"), p.muted),
        Status::Incoming => (s("veut vous l'envoyer"), p.text),
        Status::Accepted => (s("connexion…"), p.muted),
        Status::Transferring => (String::new(), p.muted),
        Status::Interrupted => (s("coupé, reprise automatique"), p.warn),
        // Pause automatique (disque plein) : la raison et quoi faire
        Status::Paused if t.paused_me && t.text.starts_with("Disque plein") => (shown(), p.danger),
        Status::Paused if t.paused_me => (s("en pause"), p.warn),
        Status::Paused => (trf("mis en pause par {}", &[&t.peer]), p.warn),
        Status::Done => (s(if t.dir == Dir::In { "terminé, vérifié" } else { "reçu et vérifié" }), p.accent),
        Status::Declined => (s("refusé"), p.warn),
        Status::Cancelled => (s("annulé"), p.muted),
        // Le texte commence souvent déjà par « Échec » : pas de « échec : Échec : … »
        Status::Failed if t.text.starts_with("Échec") => (shown(), p.danger),
        Status::Failed => (if t.text.is_empty() { s("échec") } else { trf("échec : {}", &[&i18n::text(&t.text)]) }, p.danger),
    }
}

/// Langue de Windows (choix « Automatique »). `TF_LANGUE` (fr, en, es, zh) la remplace (essais, captures).
fn system_lang() -> Lang {
    static L: std::sync::OnceLock<Lang> = std::sync::OnceLock::new();
    *L.get_or_init(|| {
        match std::env::var("TF_LANGUE").unwrap_or_default().to_ascii_lowercase().as_str() {
            "fr" => return Lang::Fr,
            "en" => return Lang::En,
            "es" => return Lang::Es,
            "zh" => return Lang::Zh,
            _ => {}
        }
        #[cfg(windows)]
        {
            // SAFETY : simple lecture d'un réglage de Windows, sans argument.
            let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
            Lang::from_primary_langid(id)
        }
        #[cfg(not(windows))]
        {
            Lang::Fr
        }
    })
}

/// Ligne du choix de statut : pastille, nom, explication, coche si c'est le statut actuel.
/// Après 10 minutes sans clavier ni souris, « En ligne » devient « Absent » pour les
/// amis ; dès le retour, « En ligne » revient.
fn watch_idle(core: Core) {
    const AWAY_AFTER: u64 = 10 * 60;
    let mut idle = false;
    loop {
        std::thread::sleep(Duration::from_secs(15));
        let Some(secs) = notify::idle_secs() else { continue };
        let now = secs >= AWAY_AFTER;
        if now != idle {
            idle = now;
            core.send(Cmd::SetIdle(idle));
        }
    }
}

fn presence_row(ui: &mut egui::Ui, p: &Palette, presence: Presence, current: bool) -> egui::Response {
    let desc = match presence {
        Presence::Online => "",
        Presence::Away => "Pas devant l'écran",
        Presence::Busy => "Aucune notification",
        Presence::Invisible => "Vos amis vous voient hors ligne",
    };
    let h = if desc.is_empty() { 36.0 } else { 46.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let painter = ui.painter();
    if current {
        painter.rect_filled(rect, 8.0, with_alpha(p.accent, 26));
    } else if resp.hovered() {
        painter.rect_filled(rect, 8.0, Color32::from_white_alpha(10));
    }
    let c = pos2(rect.left() + 18.0, rect.center().y);
    let dot = match presence {
        Presence::Online => Dot::Online,
        Presence::Away => Dot::Away,
        Presence::Busy => Dot::Busy,
        Presence::Invisible => Dot::Offline,
    };
    // Pastille un peu plus grande que sur les avatars
    painter.circle_filled(c, 7.5, Color32::from_white_alpha(6));
    theme::status_dot(painter, p, c, dot);
    let x = rect.left() + 36.0;
    if desc.is_empty() {
        painter.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, tr(presence.label()), title_font(14.0), p.text);
    } else {
        painter.text(pos2(x, rect.center().y - 8.0), Align2::LEFT_CENTER, tr(presence.label()), title_font(14.0), p.text);
        painter.text(pos2(x, rect.center().y + 10.0), Align2::LEFT_CENTER, tr(desc), egui::FontId::proportional(12.0), p.muted);
    }
    if current {
        painter.text(pos2(rect.right() - 14.0, rect.center().y), Align2::CENTER_CENTER, "✔", egui::FontId::proportional(13.0), p.accent);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Première lettre en minuscule (texte placé après « · »).
fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

fn conn_tag(ui: &mut egui::Ui, p: &Palette, c: &ConnState) {
    let (color, text) = match c {
        ConnState::Connected => (p.accent, tr("Réseau prêt")),
        ConnState::Connecting => (p.warn, tr("Connexion…")),
        ConnState::Offline(_) => (p.danger, tr("Hors ligne")),
    };
    let r = theme::tag(ui, p, text, color);
    if let ConnState::Offline(reason) = c {
        r.on_hover_text(i18n::text(reason).into_owned());
    }
}

fn short_path(p: &Path) -> String {
    let s = p.display().to_string();
    if s.chars().count() > 34 {
        let tail: String = s.chars().rev().take(32).collect::<Vec<_>>().into_iter().rev().collect();
        format!("…{tail}")
    } else {
        s
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Un programme ou un script reçu ne s'ouvre qu'après confirmation.
fn confirm_open(path: &Path, from: &str) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    // Un dossier reçu nommé « setup.exe » s'ouvre dans l'Explorateur : rien à craindre
    if path.is_dir() || !tf_core::files::is_risky(&name) {
        return true;
    }
    let answer = rfd::MessageDialog::new()
        .set_title(tr("Ouvrir un programme ?"))
        .set_description(trf(
            "« {} » est un programme ou un script envoyé par {}.\n\nNe l'ouvrez que si vous l'attendiez et que vous avez confiance : un programme peut prendre le contrôle de votre PC.",
            &[&name, &from],
        ))
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    answer == rfd::MessageDialogResult::Yes
}

/// Ouvre l'explorateur sur le fichier.
fn reveal(p: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Chemin entre guillemets : les virgules ou espaces du nom ne gênent pas
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", p.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(d) = p.parent() {
            open_path(d);
        }
    }
}

fn open_path(p: &Path) {
    // Directement par Windows (comme un double-clic) : « explorer chemin » coupe les
    // noms qui contiennent une virgule (« Facture 1,5.pdf »)
    #[cfg(windows)]
    let r: std::io::Result<()> = {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let file: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
        let verb: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
        // SAFETY : chaînes terminées par zéro, valides pendant l'appel.
        let h = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
        if h as isize > 32 {
            Ok(())
        } else {
            Err(std::io::Error::other("ouverture impossible"))
        }
    };
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(p).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(p).spawn();
    let _ = r;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(11_017), (2000, 3, 1));
        assert_eq!(civil(19_723), (2024, 1, 1));
        let now = 19_723 * 86_400 + 15 * 3600;
        assert_eq!(fmt_when(now - 60, now, 0, 0), "aujourd'hui 14:59");
        assert_eq!(fmt_when(now - 86_400, now, 3600, 3600), "hier 16:00");
        assert_eq!(fmt_when(now - 2 * 86_400, now, 0, 0), "30 déc. 2023 15:00");
        assert_eq!(fmt_when(now + 40 * 86_400, now + 45 * 86_400, 0, 0), "10 févr. 15:00");
        // Heure d'hiver pour une date d'hiver, même consultée en été
        assert_eq!(fmt_when(now, now + 180 * 86_400, 3600, 7200), "1 janv. 16:00");
        // Fuseau de ce PC : décalage plausible, en quarts d'heure
        let (winter, summer) = (local_offset_at(1_705_320_000), local_offset_at(1_720_000_000));
        println!("décalage janvier {winter} s, juillet {summer} s");
        assert!(winter.abs() <= 14 * 3600 && winter % 900 == 0 && summer.abs() <= 14 * 3600 && summer % 900 == 0);
        for days in [-1, 0, 59, 11_017, 19_723, 20_000] {
            let (y, m, d) = civil(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }
}
