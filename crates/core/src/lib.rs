//! Cœur de l'application (sans interface) : compte local, amis et transferts
//! directs entre PC, sans serveur central.
//!
//! L'interface envoie des [`Cmd`] et lit le [`Model`] partagé.
//!
//! Sécurité :
//! - chaque appareil a une clé d'identité, chiffrée sur le disque par le mot de passe ;
//! - les connexions sont chiffrées et authentifiées par ces clés (QUIC + TLS 1.3) ;
//! - seuls les amis peuvent proposer des fichiers ; un inconnu ne peut qu'envoyer
//!   une demande d'ami, et seulement avec un jeton d'invitation valide ;
//! - aucune donnée de fichier n'est acceptée avant l'acceptation du destinataire.

pub mod files;
pub mod i18n;
pub mod journal;
pub mod net;
pub mod store;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Result};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey};
use proto::crypto;
use proto::link::{FriendLink, PeerAddr};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use files::{RecvEnd, SendEnd};
use net::{id_hex, parse_id, Msg};
pub use i18n::Lang;
pub use store::{Halo, HaloTheme, HistoryEntry, Look, LookMode, Presence, Settings, Theme};
use store::{Account, Friend, Invite, RequestIn, RequestOut, SavedIn, SavedLetter, SavedOut, SavedSession, State};

/// Durée de « Rester connecté ».
pub const SESSION_DAYS: u64 = 30;

pub type TransferId = u64;

// ------------------------------------------------------------------ Modèle (lu par l'interface)

#[derive(Clone, Debug, PartialEq)]
pub enum ConnState {
    /// Pas encore connecté (écran de connexion)
    Offline(String),
    Connecting,
    Connected,
}

#[derive(Clone, Debug)]
pub struct Me {
    pub name: String,
    pub fingerprint: String,
    pub public: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyStatus {
    /// Ajouté avec son lien, ou numéro de sécurité comparé
    Verified,
    /// Ami qui nous a ajoutés avec notre lien
    Trusted,
}

/// Message échangé avec un ami, comme un mail : titre, description et pièces jointes
/// (gardé tant que l'application est ouverte).
#[derive(Clone, Debug)]
pub struct TextView {
    pub id: u64,
    /// Ami qui l'a envoyé ou qui le reçoit
    pub peer: String,
    pub title: String,
    /// Description
    pub text: String,
    /// Pièces jointes : envois de fichiers ou dossiers (voir `Model::transfers`)
    pub items: Vec<TransferId>,
    pub incoming: bool,
    pub at: std::time::SystemTime,
}

#[derive(Clone, Debug)]
pub struct FriendView {
    /// Identifiant stable (clé de l'appareil) : c'est lui qu'il faut donner aux commandes,
    /// le nom affiché pouvant changer
    pub id: String,
    pub name: String,
    /// En ligne et pas invisible
    pub online: bool,
    /// Statut choisi par l'ami (en ligne, absent, ne pas déranger)
    pub presence: Presence,
    pub status: KeyStatus,
    pub safety: String,
    pub fingerprint: String,
    /// Nom qu'il s'est donné (le nom affiché peut être celui choisi par nous)
    pub own_name: String,
    /// Nom choisi par nous
    pub alias: Option<String>,
    /// Nom trop proche de celui d'un autre ami (ou du nôtre) : les deux sont marqués
    pub similar: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RequestView {
    pub id: String,
    pub name: String,
    pub fingerprint: String,
    /// Ressemble au nom d'un ami (ou au nôtre) : attention à l'usurpation
    pub similar: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Out,
    In,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Envoi : en attente de l'acceptation (ou que l'ami soit en ligne)
    Waiting,
    /// Réception : demande à accepter ou refuser
    Incoming,
    /// Accepté, en attente de l'expéditeur
    Accepted,
    Transferring,
    /// Coupure : reprendra automatiquement
    Interrupted,
    /// En pause (par nous ou par l'ami) : reprend quand plus personne ne la demande
    Paused,
    Done,
    Declined,
    Cancelled,
    Failed,
}

impl Status {
    pub fn is_final(self) -> bool {
        matches!(self, Status::Done | Status::Declined | Status::Cancelled | Status::Failed)
    }
    /// Étape du déroulé : 0 Demande, 1 Acceptation, 2 Connexion, 3 Transfert, 4 Terminé
    pub fn stage(self) -> usize {
        match self {
            Status::Waiting | Status::Incoming => 1,
            Status::Accepted => 2,
            Status::Transferring | Status::Interrupted | Status::Paused => 3,
            Status::Done => 4,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TransferView {
    pub id: TransferId,
    pub dir: Dir,
    pub peer: String,
    pub name: String,
    pub size: u64,
    /// Octets envoyés (envoi) ou écrits sur le disque (réception)
    pub progress: Arc<AtomicU64>,
    pub status: Status,
    pub text: String,
    /// Étape à laquelle le transfert s'est arrêté (refus, annulation, erreur)
    pub stop_stage: usize,
    pub path: Option<PathBuf>,
    pub started: Option<Instant>,
    pub elapsed: Option<Duration>,
    pub start_bytes: u64,
    /// Dossier : nombre de fichiers et de sous-dossiers
    pub folder: Option<(u64, u64)>,
    /// Mis en pause par nous (« Reprendre » possible)
    pub paused_me: bool,
    /// Peut être mis en pause (accepté et pas terminé)
    pub can_pause: bool,
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

#[derive(Debug)]
pub struct Model {
    pub conn: ConnState,
    /// Nom du compte de ce PC (s'il existe)
    pub account: Option<String>,
    pub me: Option<Me>,
    pub busy: bool,
    pub auth_error: Option<String>,
    pub friends: Vec<FriendView>,
    pub requests_in: Vec<RequestView>,
    /// Demandes envoyées : nom, arrivée chez la personne, identifiant de son appareil
    pub requests_out: Vec<(String, bool, String)>,
    pub transfers: Vec<TransferView>,
    /// Lien d'ami et date d'expiration (secondes depuis 1970)
    pub invite: Option<(String, u64)>,
    pub notices: Vec<Notice>,
    pub settings: Settings,
    /// Une demande est arrivée : l'interface attire l'attention
    pub attention: bool,
    /// Notifications à montrer (titre, texte) : proposition d'envoi, demande d'ami
    /// (titre, texte, proposition d'envoi à accepter ou refuser depuis la notification)
    pub alerts: Vec<(String, String, Option<TransferId>)>,
    /// PC inutilisé : « En ligne » est montré « Absent » (voir [`Presence::shown`])
    pub idle: bool,
    /// Transferts terminés, du plus récent au plus ancien (gardés d'une fois sur l'autre)
    pub history: Vec<HistoryEntry>,
    /// Fichiers tout juste reçus (pour « ouvrir le dossier »)
    pub just_received: Vec<PathBuf>,
    /// Textes et liens envoyés ou reçus (du plus ancien au plus récent)
    pub texts: Vec<TextView>,
    /// Le cœur s'est arrêté sur une erreur grave : l'application doit redémarrer
    pub fatal: Option<String>,
}

/// Texte d'une panique (message seulement).
pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "erreur interne".into())
}

pub enum Cmd {
    /// Ouvre le compte de ce PC
    Login { user: String, pass: String, remember: bool },
    /// Crée le compte de ce PC
    Register { user: String, pass: String, remember: bool },
    Logout,
    ChangePassword { old: String, new: String },
    /// Colle un lien d'ami
    AddFriend(String),
    RespondRequest { user: String, accept: bool },
    RemoveFriend(String),
    MarkVerified(String),
    /// Nom affiché choisi pour un ami (vide : reprendre le sien)
    RenameFriend { who: String, alias: String },
    /// Retire une demande d'ami envoyée (identifiant de l'appareil)
    CancelRequest(String),
    CreateInvite,
    RevokeInvites,
    /// Fichiers et dossiers à envoyer
    Send { to: String, paths: Vec<PathBuf> },
    /// `dest` : chemin choisi par l'utilisateur (dossier où le mettre, pour un
    /// dossier reçu), sinon dossier de réception par défaut
    Accept { id: TransferId, dest: Option<PathBuf> },
    Decline(TransferId),
    Cancel(TransferId),
    Pause(TransferId),
    Resume(TransferId),
    ClearFinished,
    ClearHistory,
    SaveSettings(Settings),
    /// Statut montré aux amis (enregistré et annoncé tout de suite)
    SetPresence(Presence),
    /// Message pour un ami : titre et description (facultatifs), pièces jointes
    /// (fichiers ou dossiers, envoyés comme d'habitude). Un ami hors ligne le reçoit
    /// à son retour (tant que l'application reste ouverte).
    SendMessage { to: String, title: String, body: String, paths: Vec<PathBuf> },
    /// Retire un message de la liste
    DismissText(u64),
    /// PC inutilisé depuis un moment (ou de nouveau utilisé) : « En ligne » devient
    /// « Absent » pour les amis, sans rien enregistrer
    SetIdle(bool),
    Shutdown,
}

#[derive(Clone)]
pub struct Core {
    tx: mpsc::UnboundedSender<Cmd>,
    pub model: Arc<Mutex<Model>>,
    /// Signalé quand le cœur s'est arrêté proprement (état enregistré)
    stopped: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    dir: PathBuf,
}

impl Core {
    /// Démarre le cœur avec son propre runtime (thread en arrière-plan).
    pub fn start(config_dir: PathBuf, repaint: Arc<dyn Fn() + Send + Sync>) -> Core {
        let settings = Settings::load(&config_dir);
        let account = Account::load(&config_dir);
        let model = Arc::new(Mutex::new(Model {
            conn: ConnState::Offline("Non connecté".into()),
            account: account.as_ref().map(|a| a.name.clone()),
            me: None,
            busy: false,
            auth_error: None,
            friends: vec![],
            requests_in: vec![],
            requests_out: vec![],
            transfers: vec![],
            invite: None,
            notices: vec![],
            settings: settings.clone(),
            attention: false,
            alerts: vec![],
            idle: false,
            history: vec![],
            just_received: vec![],
            texts: vec![],
            fatal: None,
        }));
        let (tx, rx) = mpsc::unbounded_channel();
        let dir = config_dir.clone();
        let m = model.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("transfert-reseau".into()).spawn(move || {
            let m2 = m.clone();
            let rp = repaint.clone();
            let cfg = config_dir.clone();
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
                rt.block_on(Actor::new(config_dir, settings, account, m, repaint).run(rx));
                rt.shutdown_timeout(Duration::from_secs(2));
                anyhow::Ok(())
            }));
            // Le cœur s'est arrêté anormalement : l'interface le dit au lieu de rester figée
            let fatal = match run {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("démarrage du réseau impossible : {e}")),
                Err(p) => Some(panic_text(&p)),
            };
            if let Some(why) = fatal {
                journal::log(&cfg, &format!("ARRÊT DU CŒUR : {why}"));
                m2.lock().unwrap_or_else(|e| e.into_inner()).fatal = Some(why);
                rp();
            }
            let _ = done_tx.send(());
        });
        if let Err(e) = spawned {
            model.lock().unwrap_or_else(|e| e.into_inner()).fatal = Some(format!("impossible de démarrer : {e}"));
        }
        Core { tx, model, stopped: Arc::new(Mutex::new(done_rx)), dir }
    }

    /// Dossier de configuration (paramètres, compte, rapports).
    pub fn config_dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Accès au modèle partagé (même après un plantage d'un autre fil d'exécution).
    pub fn lock(&self) -> std::sync::MutexGuard<'_, Model> {
        self.model.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    /// Arrête le cœur et attend (5 s au plus) que tout soit enregistré et les connexions fermées.
    pub fn shutdown(&self) {
        self.send(Cmd::Shutdown);
        if let Ok(rx) = self.stopped.lock() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

// ------------------------------------------------------------------ Acteur

enum Ev {
    /// Mot de passe dérivé (clé de chiffrement de l'identité)
    Derived { kind: AuthKind, result: Result<Derived> },
    /// Événement réseau d'une session de connexion (`gen`)
    Net { gen: u64, ev: NetEv },
    /// Liste des fichiers d'un envoi préparée
    Scanned { gen: u64, id: TransferId, to: EndpointId, path: PathBuf, result: Result<(files::Source, u64)> },
}

enum AuthKind {
    Login { remember: bool },
    Register { remember: bool },
    Password,
}

enum Derived {
    /// Compte ouvert : nom et clé secrète
    Opened(String, [u8; 32]),
    /// Compte créé ou mot de passe changé
    Saved(Account, String, [u8; 32]),
}

enum NetEv {
    Bound(Result<Endpoint>),
    Inbound { conn: Connection, send: SendStream, recv: RecvStream, first: Msg },
    Dialed { peer: EndpointId, result: Result<(Connection, SendStream, RecvStream, Msg)> },
    PeerMsg { peer: EndpointId, sid: u64, msg: Msg },
    PeerGone { peer: EndpointId, sid: u64 },
    Data { peer: EndpointId, sid: u64, id: TransferId, offset: u64, stream: RecvStream },
    OutEnded { id: TransferId, result: Result<SendEnd> },
    InEnded { id: TransferId, result: Result<RecvEnd> },
    InviteAddr { token: [u8; 16], expires: u64, addr: PeerAddr },
}

struct Session {
    sid: u64,
    conn: Connection,
    tx: mpsc::UnboundedSender<Msg>,
    /// C'est nous qui avons ouvert la connexion
    mine: bool,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

struct Retry {
    next: Instant,
    delay: Duration,
}

/// Qui demande la pause : le transfert ne reprend que quand personne ne la demande.
#[derive(Clone, Copy, Default, Debug)]
struct Pause {
    me: bool,
    peer: bool,
}

impl Pause {
    fn on(self) -> bool {
        self.me || self.peer
    }
}

struct OutT {
    to: EndpointId,
    src: Arc<files::Source>,
    name: String,
    size: u64,
    progress: Arc<AtomicU64>,
    stop: files::Stop,
    status: Status,
    running: bool,
    pause: Pause,
}

impl OutT {
    fn offer(&self, id: TransferId, resume: bool) -> Msg {
        Msg::Offer {
            id,
            name: self.name.clone(),
            size: self.size,
            resume,
            folder: self.src.folder(),
            manifest: self.src.hash,
            manifest_len: self.src.bytes.len() as u32,
        }
    }
}

struct InT {
    from: EndpointId,
    name: String,
    size: u64,
    folder: Option<(u64, u64)>,
    manifest_hash: [u8; 32],
    manifest_len: u32,
    status: Status,
    /// L'utilisateur a accepté : les reprises sont automatiques
    accepted: bool,
    dest: Option<PathBuf>,
    /// Chemin choisi par l'utilisateur (il a déjà confirmé le remplacement)
    overwrite: bool,
    /// Position annoncée dans notre `Accept` : seul un flux qui commence là est lu
    expect: u64,
    progress: Arc<AtomicU64>,
    stop: files::Stop,
    writing: bool,
    pause: Pause,
}

struct Identity {
    name: String,
    secret: SecretKey,
    id: EndpointId,
}

struct Actor {
    dir: PathBuf,
    settings: Settings,
    account: Option<Account>,
    model: Arc<Mutex<Model>>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    ev_tx: mpsc::UnboundedSender<Ev>,
    ev_rx: Option<mpsc::UnboundedReceiver<Ev>>,
    gen: u64,
    me: Option<Identity>,
    endpoint: Option<Endpoint>,
    accept_task: Option<JoinHandle<()>>,
    state: State,
    sessions: HashMap<EndpointId, Session>,
    dialing: HashSet<EndpointId>,
    retry: HashMap<EndpointId, Retry>,
    next_sid: u64,
    outs: HashMap<TransferId, OutT>,
    ins: HashMap<TransferId, InT>,
    friend_labels: HashMap<String, EndpointId>,
    request_labels: HashMap<String, EndpointId>,
    /// Demandes d'ami déjà signalées comme injoignables
    warned: HashSet<EndpointId>,
    /// Envois dont la liste des fichiers est en préparation
    preparing: HashSet<TransferId>,
    /// Dernière relance des réceptions arrêtées alors que l'ami est en ligne
    nudged: Instant,
    /// Envois annulés pendant que l'ami était hors ligne : il l'apprend à son retour
    /// (sinon la proposition resterait affichée chez lui comme si de rien n'était)
    undelivered: HashMap<EndpointId, Vec<TransferId>>,
    /// Statut annoncé par chaque ami connecté
    presence: HashMap<EndpointId, Presence>,
    /// PC inutilisé (absent automatique)
    idle: bool,
    /// Lien d'ami affiché (jeton en hexadécimal)
    shown_invite: Option<String>,
    /// Message en cours de réception, par ami
    letter_in: HashMap<EndpointId, Option<net::Partial>>,
    /// Messages pour des amis hors ligne : envoyés à leur retour
    outbox: HashMap<EndpointId, Vec<net::Letter>>,
    /// Pièces jointes des messages reçus : leur proposition ne fait pas de notification à part
    letter_items: HashSet<TransferId>,
}

/// Lance une tâche et appelle `done` avec son résultat, même si elle plante
/// (un transfert ne reste jamais bloqué « en cours »).
fn spawn_guarded<T: Send + 'static>(
    fut: impl std::future::Future<Output = Result<T>> + Send + 'static,
    done: impl FnOnce(Result<T>) + Send + 'static,
) {
    let h = tokio::spawn(fut);
    tokio::spawn(async move {
        let r = match h.await {
            Ok(r) => r,
            Err(e) if e.is_panic() => Err(anyhow!("erreur interne ({})", panic_text(&*e.into_panic()))),
            Err(_) => Err(anyhow!("tâche interrompue")),
        };
        done(r);
    });
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn valid_name(name: &str) -> bool {
    let n = name.chars().count();
    (2..=32).contains(&n) && net::clean_name(name) == name
}

/// Rend chaque nom unique en ajoutant le début de l'empreinte (de plus en plus long si besoin).
fn unique_label(taken: &HashMap<String, EndpointId>, name: &str, fp: &str) -> String {
    if !taken.contains_key(name) {
        return name.to_string();
    }
    for n in [4, 8, 12, 16] {
        let l = format!("{name} ({})", &fp[..n.min(fp.len())]);
        if !taken.contains_key(&l) {
            return l;
        }
    }
    format!("{name} ({fp}·{})", taken.len())
}

const MAX_REQUESTS_IN: usize = 50;
/// Propositions d'envoi en attente de réponse, par ami
const MAX_INCOMING_PER_PEER: usize = 100;
const MAX_INVITES: usize = 20;

impl Actor {
    fn new(dir: PathBuf, settings: Settings, account: Option<Account>, model: Arc<Mutex<Model>>, repaint: Arc<dyn Fn() + Send + Sync>) -> Actor {
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        Actor {
            dir,
            settings,
            account,
            model,
            repaint,
            ev_tx,
            ev_rx: Some(ev_rx),
            gen: 0,
            me: None,
            endpoint: None,
            accept_task: None,
            state: State::default(),
            sessions: HashMap::new(),
            dialing: HashSet::new(),
            retry: HashMap::new(),
            next_sid: 0,
            outs: HashMap::new(),
            ins: HashMap::new(),
            friend_labels: HashMap::new(),
            request_labels: HashMap::new(),
            warned: HashSet::new(),
            preparing: HashSet::new(),
            nudged: Instant::now(),
            undelivered: HashMap::new(),
            presence: HashMap::new(),
            idle: false,
            shown_invite: None,
            letter_in: HashMap::new(),
            outbox: HashMap::new(),
            letter_items: HashSet::new(),
        }
    }

    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
        let mut evs = self.ev_rx.take().unwrap();
        self.resume_saved_session();
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                c = cmds.recv() => match c {
                    None | Some(Cmd::Shutdown) => break,
                    Some(c) => self.on_cmd(c),
                },
                Some(e) = evs.recv() => self.on_event(e),
                _ = tick.tick() => self.tick(),
            }
            (self.repaint)();
        }
        self.stop_network().await;
    }

    // -------------------------------------------------------------- Outils

    fn model<R>(&self, f: impl FnOnce(&mut Model) -> R) -> R {
        f(&mut self.model.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn notice(&self, text: impl Into<String>, error: bool) {
        let text = text.into();
        if error {
            journal::log(&self.dir, &text);
        }
        self.model(|m| {
            m.notices.push(Notice { text, error, at: Instant::now() });
            if m.notices.len() > 8 {
                m.notices.remove(0);
            }
        });
    }

    fn net_ev(&self) -> impl Fn(NetEv) + Send + Sync + Clone + 'static {
        let tx = self.ev_tx.clone();
        let gen = self.gen;
        move |ev| {
            let _ = tx.send(Ev::Net { gen, ev });
        }
    }

    fn save_state(&mut self) {
        // Transferts à reprendre au prochain démarrage
        self.state.outs = self
            .outs
            .iter()
            .filter(|(_, t)| !t.status.is_final())
            .map(|(id, t)| SavedOut { id: *id, to: id_hex(&t.to), path: t.src.root.clone(), name: t.name.clone(), size: t.size, paused: t.pause.me })
            .collect();
        self.state.ins = self
            .ins
            .iter()
            .filter(|(_, t)| t.accepted && !t.status.is_final())
            .filter_map(|(id, t)| {
                Some(SavedIn {
                    id: *id,
                    from: id_hex(&t.from),
                    name: t.name.clone(),
                    size: t.size,
                    dest: t.dest.clone()?,
                    overwrite: t.overwrite,
                    folder: t.folder,
                    manifest: hex::encode(t.manifest_hash),
                    manifest_len: t.manifest_len,
                    paused: t.pause.me,
                })
            })
            .collect();
        let mut outbox: Vec<SavedLetter> =
            self.outbox.iter().flat_map(|(p, ls)| ls.iter().map(move |l| SavedLetter { to: id_hex(p), letter: l.clone() })).collect();
        outbox.sort_by(|a, b| a.to.cmp(&b.to));
        self.state.outbox = outbox;
        if self.me.is_some() {
            if let Err(e) = self.state.save(&self.dir) {
                self.notice(format!("Impossible d'enregistrer : {e}"), true);
            }
        }
    }

    fn friend(&self, id: &EndpointId) -> Option<&Friend> {
        let h = id_hex(id);
        self.state.friends.iter().find(|f| f.id == h)
    }

    fn is_friend(&self, id: &EndpointId) -> bool {
        self.friend(id).is_some()
    }

    fn peer_name(&self, id: &EndpointId) -> String {
        let h = id_hex(id);
        self.state
            .friends
            .iter()
            .find(|f| f.id == h)
            .map(|f| f.name.clone())
            .or_else(|| self.state.requests_in.iter().find(|r| r.id == h).map(|r| r.name.clone()))
            .or_else(|| self.state.requests_out.iter().find(|r| r.id == h).map(|r| r.name.clone()))
            .unwrap_or_else(|| "un inconnu".into())
    }

    /// Nom affiché unique pour chaque ami (deux amis peuvent avoir le même nom).
    fn friend_label(&self, id: &EndpointId) -> String {
        self.friend_labels.iter().find(|(_, v)| *v == id).map(|(k, _)| k.clone()).unwrap_or_else(|| self.peer_name(id))
    }

    /// Ami désigné par son identifiant (ou, à défaut, par son nom affiché).
    fn resolve_friend(&self, who: &str) -> Option<EndpointId> {
        match parse_id(who) {
            Ok(id) if self.is_friend(&id) => Some(id),
            _ => self.friend_labels.get(who).copied(),
        }
    }

    /// Demande d'ami reçue désignée par son identifiant (ou son nom affiché).
    fn resolve_request(&self, who: &str) -> Option<EndpointId> {
        match parse_id(who) {
            Ok(id) if self.state.requests_in.iter().any(|r| r.id == id_hex(&id)) => Some(id),
            _ => self.request_labels.get(who).copied(),
        }
    }

    fn my_addr(&self) -> PeerAddr {
        self.endpoint.as_ref().map(|e| net::to_peer_addr(&e.addr())).unwrap_or_default()
    }

    fn my_name(&self) -> String {
        self.me.as_ref().map(|m| m.name.clone()).unwrap_or_default()
    }

    /// Met à jour la liste d'amis et de demandes affichée.
    fn add_text(&mut self, peer: &str, l: net::Letter, incoming: bool) {
        let t = TextView { id: rand::random(), peer: peer.to_string(), title: l.title, text: l.body, items: l.items, incoming, at: std::time::SystemTime::now() };
        self.model(|m| {
            m.texts.push(t);
            if m.texts.len() > 50 {
                m.texts.remove(0);
            }
        });
    }

    /// Statut vu par les amis.
    fn shown_presence(&self) -> Presence {
        self.settings.presence.shown(self.idle)
    }

    /// Annonce le statut à tous les amis connectés, s'il a changé depuis `before`.
    fn announce_presence(&mut self, before: Presence) {
        let now = self.shown_presence();
        if now == before {
            return;
        }
        let peers: Vec<EndpointId> = self.sessions.keys().copied().collect();
        for peer in peers {
            self.send_to(&peer, net::presence_msg(now));
        }
    }

    fn refresh_people(&mut self) {
        let Some(me) = self.me.as_ref() else { return };
        let mine = *me.id.as_bytes();
        let my_skel = net::skeleton(&me.name);
        // Noms qui se ressemblent (entre amis, ou avec le nôtre) : marqués des deux côtés
        // par le début de l'empreinte, pour qu'aucun ne passe pour l'autre
        let display = |f: &Friend| f.alias.clone().unwrap_or_else(|| f.name.clone());
        let mut by_skel: HashMap<String, Vec<String>> = HashMap::new();
        for f in &self.state.friends {
            by_skel.entry(net::skeleton(&display(f))).or_default().push(display(f));
        }
        let others = |skel: &str, me_too: bool, except: &str| -> Option<String> {
            let mut v: Vec<String> = by_skel.get(skel).map(|l| l.iter().filter(|n| n.as_str() != except).cloned().collect()).unwrap_or_default();
            if me_too && skel == my_skel {
                v.insert(0, "vous".into());
            }
            (!v.is_empty()).then(|| v.join(", "))
        };
        let mut labels = HashMap::new();
        let mut friends = Vec::new();
        for f in &self.state.friends {
            let Ok(id) = parse_id(&f.id) else { continue };
            let fp = crypto::fingerprint(id.as_bytes());
            let shown = display(f);
            let skel = net::skeleton(&shown);
            let mut similar = others(&skel, true, &shown);
            // Même nom exact chez deux amis : « others » l'a retiré, on le compte quand même
            if similar.is_none() && by_skel.get(&skel).is_some_and(|l| l.len() > 1) {
                similar = Some(format!("un autre ami nommé {shown}"));
            }
            let base = if similar.is_some() { format!("{shown} ({})", &fp[..4.min(fp.len())]) } else { shown.clone() };
            let label = unique_label(&labels, &base, &fp);
            labels.insert(label.clone(), id);
            let presence = self.presence.get(&id).copied().unwrap_or_default();
            friends.push(FriendView {
                id: f.id.clone(),
                name: label,
                online: self.sessions.contains_key(&id) && presence != Presence::Invisible,
                presence,
                status: if f.verified { KeyStatus::Verified } else { KeyStatus::Trusted },
                safety: crypto::safety_number(&mine, id.as_bytes()),
                fingerprint: crypto::group(&fp, 4, '-'),
                own_name: f.name.clone(),
                alias: f.alias.clone(),
                similar,
            });
        }
        friends.sort_by(|a, b| b.online.cmp(&a.online).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        let mut rlabels: HashMap<String, EndpointId> = HashMap::new();
        let mut requests = Vec::new();
        for r in &self.state.requests_in {
            let Ok(id) = parse_id(&r.id) else { continue };
            let fp = crypto::fingerprint(id.as_bytes());
            let similar = others(&net::skeleton(&r.name), true, "");
            let base = if similar.is_some() { format!("{} ({})", r.name, &fp[..4.min(fp.len())]) } else { r.name.clone() };
            let mut taken = labels.clone();
            taken.extend(rlabels.iter().map(|(k, v)| (k.clone(), *v)));
            let label = unique_label(&taken, &base, &fp);
            rlabels.insert(label.clone(), id);
            requests.push(RequestView { id: r.id.clone(), name: label, fingerprint: crypto::group(&fp, 4, '-'), similar });
        }
        let outs: Vec<(String, bool, String)> = self.state.requests_out.iter().map(|r| (r.name.clone(), r.delivered, r.id.clone())).collect();
        self.friend_labels = labels;
        self.request_labels = rlabels;
        self.model(|m| {
            m.friends = friends;
            m.requests_in = requests;
            m.requests_out = outs;
        });
    }

    fn set_view(&self, id: TransferId, f: impl FnOnce(&mut TransferView)) {
        self.model(|m| {
            if let Some(v) = m.transfers.iter_mut().find(|v| v.id == id) {
                f(v);
            }
        });
    }

    fn set_status(&self, id: TransferId, status: Status, text: impl Into<String>) {
        let text = text.into();
        let save = self.model(|m| {
            let v = m.transfers.iter_mut().find(|v| v.id == id)?;
            let was_final = v.status.is_final();
            // Étape d'arrêt : celle d'avant le premier état final (pas celle d'un état final suivant)
            if status.is_final() && status != Status::Done && !was_final {
                v.stop_stage = v.status.stage();
            }
            // Vitesse mesurée depuis le dernier (re)démarrage : une pause ne la fausse pas
            if status == Status::Transferring && v.status != Status::Transferring {
                v.started = Some(Instant::now());
                v.start_bytes = v.progress.load(Ordering::Relaxed);
            }
            if status.is_final() && !was_final {
                if let Some(s) = v.started {
                    v.elapsed = Some(s.elapsed());
                }
            }
            v.status = status;
            v.text = text;
            if !status.is_final() {
                return None;
            }
            // Historique : une entrée par transfert terminé (mise à jour si l'état final se précise)
            let entry = store::HistoryEntry {
                id,
                at: now_secs(),
                incoming: v.dir == Dir::In,
                peer: v.peer.clone(),
                name: v.name.clone(),
                size: v.size,
                folder: v.folder,
                ok: status == Status::Done,
                text: v.text.clone(),
                path: if v.dir == Dir::In && status == Status::Done { v.path.clone() } else { None },
            };
            match m.history.iter_mut().find(|h| h.id == id) {
                Some(h) if was_final => *h = store::HistoryEntry { at: h.at, ..entry },
                Some(_) => return None,
                None => {
                    m.history.insert(0, entry);
                    m.history.truncate(store::HISTORY_MAX);
                }
            }
            Some(m.history.clone())
        });
        // Écrit hors du verrou : l'interface n'attend pas le disque
        if let Some(h) = save {
            if let Err(e) = store::save_history(&self.dir, &h) {
                journal::log(&self.dir, &format!("historique non enregistré : {e}"));
            }
        }
    }

    fn send_to(&self, peer: &EndpointId, m: Msg) -> bool {
        match self.sessions.get(peer) {
            Some(s) => s.tx.send(m).is_ok(),
            None => false,
        }
    }

    /// Copie de la liste des fichiers d'un transfert (pour reprendre après un redémarrage).
    fn sidecar(&self, id: TransferId, out: bool) -> PathBuf {
        self.dir.join("transferts").join(format!("{id:016x}.{}", if out { "envoi" } else { "reception" }))
    }

    /// Supprime ce qui reste d'une réception abandonnée (temporaire et liste).
    fn discard_in(&self, id: TransferId) {
        if let Some(d) = self.ins.get(&id).and_then(|t| t.dest.as_ref()) {
            files::remove_part(&files::part_path(d));
        }
        let _ = std::fs::remove_file(self.sidecar(id, false));
    }

    /// Position de reprise d'une réception : ce qui est déjà sur le disque.
    fn in_offset(&self, id: TransferId) -> u64 {
        let Some(t) = self.ins.get(&id) else { return 0 };
        let Some(dest) = t.dest.as_ref() else { return 0 };
        match files::load_sidecar(&self.sidecar(id, false), &t.manifest_hash) {
            Some(m) => files::resume_offset(&m, &m.local_paths(&files::part_path(dest))).min(t.size),
            None => 0,
        }
    }

    /// Texte d'un transfert en pause.
    fn pause_text(&self, p: Pause, peer: &EndpointId) -> String {
        if p.me {
            "En pause".into()
        } else {
            format!("Mis en pause par {}", self.friend_label(peer))
        }
    }

    /// Met à jour les boutons Pause / Reprendre de l'interface.
    fn sync_pause_view(&self, id: TransferId) {
        let (me, can) = match (self.outs.get(&id), self.ins.get(&id)) {
            (Some(t), _) => (t.pause.me, !t.status.is_final() && matches!(t.status, Status::Transferring | Status::Interrupted | Status::Paused)),
            (_, Some(t)) => (t.pause.me, t.accepted && !t.status.is_final()),
            _ => (false, false),
        };
        self.set_view(id, |v| {
            v.paused_me = me;
            v.can_pause = can;
        });
    }

    /// Réception : demande la suite à l'expéditeur (s'il est là et que personne n'a mis en pause).
    fn request_data(&mut self, id: TransferId, text: String) {
        let offset = self.in_offset(id);
        let Some(t) = self.ins.get_mut(&id) else { return };
        if !t.accepted || t.writing || t.status.is_final() || t.pause.on() {
            return;
        }
        t.expect = offset;
        t.status = Status::Accepted;
        t.progress.store(offset, Ordering::Relaxed);
        let from = t.from;
        if self.send_to(&from, Msg::Accept { id, offset }) {
            self.set_status(id, Status::Accepted, text);
        } else {
            if let Some(t) = self.ins.get_mut(&id) {
                t.status = Status::Interrupted;
            }
            let label = self.friend_label(&from);
            self.set_status(id, Status::Interrupted, format!("Reprendra quand {label} sera en ligne"));
        }
        self.sync_pause_view(id);
    }

    /// Pause (`on`) ou reprise demandée ici.
    fn set_pause(&mut self, id: TransferId, on: bool) {
        if let Some(t) = self.outs.get_mut(&id) {
            if t.status.is_final() || t.pause.me == on || !matches!(t.status, Status::Transferring | Status::Interrupted | Status::Paused) {
                return;
            }
            t.pause.me = on;
            if on {
                t.stop.halt.store(true, Ordering::SeqCst);
            }
            t.status = if t.pause.on() { Status::Paused } else { Status::Interrupted };
            let (to, p) = (t.to, t.pause);
            self.send_to(&to, Msg::Pause { id, paused: on });
            if p.on() {
                let text = self.pause_text(p, &to);
                self.set_status(id, Status::Paused, text);
            } else {
                // Reproposé : l'ami le reprend là où il en est
                let label = self.friend_label(&to);
                let offer = self.outs.get(&id).map(|t| t.offer(id, true));
                let online = offer.is_some_and(|o| self.send_to(&to, o));
                let text = if online { format!("Reprise : en attente de {label}") } else { format!("Reprendra quand {label} sera en ligne") };
                self.set_status(id, Status::Interrupted, text);
            }
        } else if let Some(t) = self.ins.get_mut(&id) {
            if !t.accepted || t.status.is_final() || t.pause.me == on {
                return;
            }
            t.pause.me = on;
            if on {
                t.stop.halt.store(true, Ordering::SeqCst);
                t.status = Status::Paused;
            }
            let (from, p, writing) = (t.from, t.pause, t.writing);
            self.send_to(&from, Msg::Pause { id, paused: on });
            if p.on() {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.status = Status::Paused;
                }
                let text = self.pause_text(p, &from);
                self.set_status(id, Status::Paused, text);
            } else if !writing {
                let label = self.friend_label(&from);
                self.request_data(id, format!("Reprise : {label} reprend l'envoi"));
            }
        } else {
            return;
        }
        self.sync_pause_view(id);
        self.save_state();
    }

    // -------------------------------------------------------------- Compte

    fn resume_saved_session(&mut self) {
        let Some(acc) = self.account.clone() else { return };
        let Some(s) = store::load_session(&self.dir) else { return };
        if s.expires < now_secs() || !s.name.eq_ignore_ascii_case(&acc.name) {
            store::clear_session(&self.dir);
            return;
        }
        match hex::decode(&s.secret).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()) {
            Some(secret) => self.open_session(acc.name, secret, None),
            None => store::clear_session(&self.dir),
        }
    }

    fn start_auth(&mut self, kind: AuthKind, user: String, pass: String, new_pass: Option<String>) {
        self.model(|m| {
            m.busy = true;
            m.auth_error = None;
        });
        let account = self.account.clone();
        let ev = self.ev_tx.clone();
        let current = self.me.as_ref().map(|m| m.secret.to_bytes());
        let register = matches!(kind, AuthKind::Register { .. });
        tokio::task::spawn_blocking(move || {
            let result = (|| -> Result<Derived> {
                if register {
                    let salt = crypto::random_bytes::<16>();
                    let (_, enc) = crypto::derive_password(&pass, &salt)?;
                    let secret = SecretKey::generate().to_bytes();
                    let identity = crypto::seal_identity(&enc, &user, &secret)?;
                    let acc = Account { name: user.clone(), salt: hex::encode(salt), identity: hex::encode(identity) };
                    return Ok(Derived::Saved(acc, user, secret));
                }
                let acc = account.ok_or_else(|| anyhow!("Aucun compte sur ce PC : créez-en un."))?;
                if !acc.name.eq_ignore_ascii_case(user.trim()) {
                    bail!("Nom ou mot de passe incorrect");
                }
                let salt: [u8; 16] = hex::decode(&acc.salt)?.try_into().map_err(|_| anyhow!("compte abîmé"))?;
                let (_, enc) = crypto::derive_password(&pass, &salt)?;
                let blob = hex::decode(&acc.identity)?;
                let secret = crypto::open_identity(&enc, &acc.name, &blob).map_err(|_| anyhow!("Nom ou mot de passe incorrect"))?;
                match new_pass {
                    None => Ok(Derived::Opened(acc.name, secret)),
                    Some(np) => {
                        if current != Some(secret) {
                            bail!("Ancien mot de passe incorrect");
                        }
                        let salt = crypto::random_bytes::<16>();
                        let (_, enc) = crypto::derive_password(&np, &salt)?;
                        let identity = crypto::seal_identity(&enc, &acc.name, &secret)?;
                        let acc = Account { name: acc.name.clone(), salt: hex::encode(salt), identity: hex::encode(identity) };
                        Ok(Derived::Saved(acc.clone(), acc.name, secret))
                    }
                }
            })();
            let _ = ev.send(Ev::Derived { kind, result });
        });
    }

    fn on_derived(&mut self, kind: AuthKind, result: Result<Derived>) {
        self.model(|m| m.busy = false);
        let d = match result {
            Ok(d) => d,
            Err(e) => {
                match kind {
                    AuthKind::Password => self.notice(e.to_string(), true),
                    _ => self.model(|m| m.auth_error = Some(e.to_string())),
                }
                return;
            }
        };
        match (kind, d) {
            // (Deux connexions lancées coup sur coup : la seconde est ignorée)
            (AuthKind::Login { remember }, Derived::Opened(name, secret)) if self.me.is_none() => self.open_session(name, secret, Some(remember)),
            (AuthKind::Register { remember }, Derived::Saved(acc, name, secret)) => {
                if self.account.is_some() {
                    self.model(|m| m.auth_error = Some("Un compte existe déjà sur ce PC".into()));
                    return;
                }
                if let Err(e) = acc.save(&self.dir) {
                    self.model(|m| m.auth_error = Some(format!("Impossible d'enregistrer le compte : {e}")));
                    return;
                }
                self.account = Some(acc);
                self.model(|m| m.account = Some(name.clone()));
                self.open_session(name, secret, Some(remember));
            }
            (AuthKind::Password, Derived::Saved(acc, _, _)) => match acc.save(&self.dir) {
                Ok(()) => {
                    self.account = Some(acc);
                    self.notice("Mot de passe changé", false);
                }
                Err(e) => self.notice(format!("Mot de passe non changé : {e}"), true),
            },
            _ => {}
        }
    }

    /// Ouvre le compte : charge amis et transferts, puis démarre le réseau.
    /// `remember` : None = session déjà mémorisée.
    fn open_session(&mut self, name: String, secret: [u8; 32], remember: Option<bool>) {
        match remember {
            Some(true) => {
                let s = SavedSession { name: name.clone(), secret: hex::encode(secret), expires: now_secs() + SESSION_DAYS * 86400 };
                if let Err(e) = store::save_session(&self.dir, &s) {
                    self.notice(format!("« Rester connecté » indisponible : {e}"), true);
                }
            }
            Some(false) => store::clear_session(&self.dir),
            None => {}
        }
        let secret = SecretKey::from_bytes(&secret);
        let id = secret.public();
        self.gen += 1;
        self.state = State::load(&self.dir);
        let now = now_secs();
        self.state.invites.retain(|i| i.expires > now);
        self.me = Some(Identity { name: name.clone(), secret: secret.clone(), id });
        let fp = crypto::fingerprint(id.as_bytes());
        let history = store::load_history(&self.dir);
        self.model(|m| {
            m.me = Some(Me { name: name.clone(), fingerprint: crypto::group(&fp, 4, '-'), public: *id.as_bytes() });
            m.conn = ConnState::Connecting;
            m.auth_error = None;
            m.busy = false;
            m.transfers.clear();
            m.history = history;
        });
        self.refresh_people();
        self.load_transfers();
        let local = self.settings.local_only;
        let port = self.state.port;
        let ev = self.net_ev();
        tokio::spawn(async move { ev(NetEv::Bound(net::bind(secret, local, port).await)) });
    }

    fn load_transfers(&mut self) {
        for s in std::mem::take(&mut self.state.outbox) {
            let Ok(to) = parse_id(&s.to) else { continue };
            let letter = s.letter.cleaned();
            if self.is_friend(&to) && !letter.is_empty() {
                self.outbox.entry(to).or_default().push(letter);
            }
        }
        let mut keep = HashSet::new();
        for o in std::mem::take(&mut self.state.outs) {
            let Ok(to) = parse_id(&o.to) else { continue };
            if !self.is_friend(&to) {
                continue;
            }
            let peer = self.friend_label(&to);
            // Liste enregistrée à l'envoi (sinon : relue, pour les envois d'une ancienne version)
            let side = self.sidecar(o.id, true);
            let src = match std::fs::read(&side).ok().and_then(|b| files::Source::from_bytes(b, o.path.clone()).ok()) {
                Some(s) => Ok(s),
                None => files::scan(&o.path).and_then(|(m, _)| files::Source::new(m, o.path.clone())).inspect(|s| {
                    let _ = store::write_atomic(&side, &s.bytes);
                }),
            };
            let progress = Arc::new(AtomicU64::new(0));
            let src = match src {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    let mut v = new_view(o.id, Dir::Out, &peer, &o.name, o.size, progress, Status::Failed, format!("Échec : {e}"));
                    v.stop_stage = 1;
                    self.model(|m| m.transfers.push(v));
                    continue;
                }
            };
            keep.insert(side);
            let pause = Pause { me: o.paused, peer: false };
            let (status, text) = if pause.me { (Status::Paused, "En pause".to_string()) } else { (Status::Waiting, format!("En attente que {peer} soit en ligne")) };
            let mut v = new_view(o.id, Dir::Out, &peer, &o.name, o.size, progress.clone(), status, text);
            v.folder = src.folder();
            self.model(|m| m.transfers.push(v));
            self.outs.insert(o.id, OutT { to, src, name: o.name, size: o.size, progress, stop: Default::default(), status, running: false, pause });
            self.sync_pause_view(o.id);
        }
        for i in std::mem::take(&mut self.state.ins) {
            let from = parse_id(&i.from).ok().filter(|f| self.is_friend(f));
            let Some(from) = from else {
                // Plus ami : la réception ne reprendra jamais, son fichier temporaire part
                files::remove_part(&files::part_path(&i.dest));
                continue;
            };
            let peer = self.friend_label(&from);
            let pause = Pause { me: i.paused, peer: false };
            let (status, text) = if pause.me { (Status::Paused, "En pause".to_string()) } else { (Status::Interrupted, format!("Reprendra quand {peer} sera en ligne")) };
            let progress = Arc::new(AtomicU64::new(0));
            let mut v = new_view(i.id, Dir::In, &peer, &i.name, i.size, progress.clone(), status, text);
            v.path = Some(i.dest.clone());
            v.folder = i.folder;
            self.model(|m| m.transfers.push(v));
            keep.insert(self.sidecar(i.id, false));
            self.ins.insert(
                i.id,
                InT {
                    from,
                    name: i.name,
                    size: i.size,
                    folder: i.folder,
                    manifest_hash: hex::decode(&i.manifest).ok().and_then(|b| b.try_into().ok()).unwrap_or([0; 32]),
                    manifest_len: i.manifest_len,
                    status,
                    accepted: true,
                    dest: Some(i.dest),
                    overwrite: i.overwrite,
                    expect: 0,
                    progress: progress.clone(),
                    stop: Default::default(),
                    writing: false,
                    pause,
                },
            );
            let done = self.in_offset(i.id);
            progress.store(done, Ordering::Relaxed);
            self.sync_pause_view(i.id);
        }
        // Listes de transferts finis ou abandonnés : supprimées
        if let Ok(rd) = std::fs::read_dir(self.dir.join("transferts")) {
            for e in rd.flatten() {
                if !keep.contains(&e.path()) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        self.save_state();
    }

    async fn stop_network(&mut self) {
        self.save_state();
        self.sessions.clear();
        if let Some(t) = self.accept_task.take() {
            t.abort();
        }
        if let Some(ep) = self.endpoint.take() {
            let _ = timeout(Duration::from_secs(2), ep.close()).await;
        }
    }

    fn logout(&mut self) {
        store::clear_session(&self.dir);
        self.save_state();
        self.gen += 1;
        // Arrêtés comme une coupure : ils reprendront à la prochaine connexion
        for t in self.outs.values() {
            t.stop.halt.store(true, Ordering::SeqCst);
        }
        for t in self.ins.values() {
            t.stop.halt.store(true, Ordering::SeqCst);
        }
        self.preparing.clear();
        self.sessions.clear();
        if let Some(t) = self.accept_task.take() {
            t.abort();
        }
        if let Some(ep) = self.endpoint.take() {
            tokio::spawn(async move {
                let _ = timeout(Duration::from_secs(2), ep.close()).await;
            });
        }
        self.me = None;
        self.state = State::default();
        self.outs.clear();
        self.ins.clear();
        self.outbox.clear();
        self.letter_in.clear();
        self.letter_items.clear();
        self.dialing.clear();
        self.retry.clear();
        self.warned.clear();
        self.undelivered.clear();
        self.friend_labels.clear();
        self.request_labels.clear();
        self.model(|m| {
            m.me = None;
            m.conn = ConnState::Offline("Non connecté".into());
            m.friends.clear();
            m.requests_in.clear();
            m.requests_out.clear();
            m.transfers.clear();
            m.invite = None;
            m.busy = false;
            m.alerts.clear();
            m.history.clear();
        });
    }

    // -------------------------------------------------------------- Commandes

    fn on_cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Login { user, pass, remember } => {
                if self.me.is_none() {
                    self.start_auth(AuthKind::Login { remember }, user, pass, None);
                }
            }
            Cmd::Register { user, pass, remember } => {
                // Espaces ordinaires en trop (« Jean  Pierre ») corrigés plutôt que refusés sans
                // explication ; un caractère invisible, lui, reste refusé (nom piégé)
                let user = user.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
                if self.account.is_some() {
                    self.model(|m| m.auth_error = Some("Un compte existe déjà sur ce PC : connectez-vous.".into()));
                } else if !valid_name(&user) {
                    self.model(|m| m.auth_error = Some("Nom invalide : 2 à 32 caractères".into()));
                } else if pass.chars().count() < 8 {
                    self.model(|m| m.auth_error = Some("Mot de passe trop court : 8 caractères minimum".into()));
                } else {
                    self.start_auth(AuthKind::Register { remember }, user, pass, None);
                }
            }
            Cmd::Logout => self.logout(),
            Cmd::ChangePassword { old, new } => {
                if new.chars().count() < 8 {
                    self.notice("Mot de passe trop court : 8 caractères minimum", true);
                } else if self.me.is_some() {
                    let user = self.my_name();
                    self.start_auth(AuthKind::Password, user, old, Some(new));
                }
            }
            Cmd::AddFriend(link) => {
                if let Err(e) = self.add_friend(&link) {
                    self.notice(e.to_string(), true);
                }
            }
            Cmd::RespondRequest { user, accept } => self.respond_request(&user, accept),
            Cmd::RemoveFriend(label) => self.remove_friend(&label),
            Cmd::MarkVerified(who) => {
                if let Some(id) = self.resolve_friend(&who) {
                    let h = id_hex(&id);
                    if let Some(f) = self.state.friends.iter_mut().find(|f| f.id == h) {
                        f.verified = true;
                    }
                    self.save_state();
                    self.refresh_people();
                }
            }
            Cmd::RenameFriend { who, alias } => self.rename_friend(&who, &alias),
            Cmd::CancelRequest(id) => {
                if let Some(pos) = self.state.requests_out.iter().position(|r| r.id == id) {
                    let r = self.state.requests_out.remove(pos);
                    if let Ok(peer) = parse_id(&id) {
                        self.retry.remove(&peer);
                        self.warned.remove(&peer);
                    }
                    self.save_state();
                    self.refresh_people();
                    self.notice(format!("Demande à {} retirée", r.name), false);
                }
            }
            Cmd::CreateInvite => self.create_invite(),
            Cmd::RevokeInvites => {
                self.state.invites.clear();
                self.save_state();
                self.model(|m| m.invite = None);
                self.notice("Tous vos liens d'ami sont désactivés", false);
            }
            Cmd::Send { to, paths } => {
                if let Err(e) = self.send_files(&to, paths) {
                    self.notice(e.to_string(), true);
                }
            }
            Cmd::Accept { id, dest } => {
                if let Err(e) = self.accept(id, dest) {
                    self.notice(e.to_string(), true);
                }
            }
            Cmd::Decline(id) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    if t.status == Status::Incoming {
                        // Gardé (refusé) : si l'expéditeur le repropose, il est refusé à nouveau
                        t.status = Status::Declined;
                        let from = t.from;
                        self.send_to(&from, Msg::Decline { id });
                        self.set_status(id, Status::Declined, "Refusé");
                    }
                }
            }
            Cmd::Cancel(id) => {
                if self.preparing.remove(&id) {
                    self.set_status(id, Status::Cancelled, "Annulé");
                }
                self.cancel(id, true)
            }
            Cmd::ClearHistory => {
                self.model(|m| m.history.clear());
                if let Err(e) = store::save_history(&self.dir, &[]) {
                    self.notice(format!("Historique non effacé : {e}"), true);
                }
            }
            Cmd::Pause(id) => self.set_pause(id, true),
            Cmd::Resume(id) => self.set_pause(id, false),
            Cmd::ClearFinished => {
                let gone: Vec<(TransferId, bool)> = self
                    .outs
                    .iter()
                    .filter(|(_, t)| t.status.is_final())
                    .map(|(k, _)| (*k, true))
                    .chain(self.ins.iter().filter(|(_, t)| t.status.is_final()).map(|(k, _)| (*k, false)))
                    .collect();
                for (id, out) in gone {
                    let _ = std::fs::remove_file(self.sidecar(id, out));
                }
                self.outs.retain(|_, t| !t.status.is_final());
                // Une réception annulée encore en cours d'écriture reste suivie : la fin de sa
                // tâche supprime le fichier temporaire
                self.ins.retain(|_, t| !t.status.is_final() || t.writing);
                self.model(|m| {
                    m.transfers.retain(|t| !t.status.is_final());
                    // Un message dont une pièce jointe n'est pas terminée reste affiché
                    let live: HashSet<TransferId> = m.transfers.iter().map(|t| t.id).collect();
                    m.texts.retain(|t| t.items.iter().any(|i| live.contains(i)));
                });
            }
            Cmd::SaveSettings(mut s) => {
                // Le statut se règle à part (la fenêtre des paramètres a pu être ouverte avant)
                s.presence = self.settings.presence;
                self.settings = s;
                if let Err(e) = self.settings.save(&self.dir) {
                    self.notice(format!("Paramètres non enregistrés : {e}"), true);
                }
                let st = self.settings.clone();
                self.model(|m| m.settings = st);
            }
            Cmd::SetPresence(p) => {
                let before = self.shown_presence();
                self.settings.presence = p;
                if let Err(e) = self.settings.save(&self.dir) {
                    self.notice(format!("Paramètres non enregistrés : {e}"), true);
                }
                let st = self.settings.clone();
                self.model(|m| m.settings = st);
                self.announce_presence(before);
            }
            Cmd::SendMessage { to, title, body, paths } => {
                let letter = net::Letter { title, body, items: Vec::new() }.cleaned();
                if letter.is_empty() && paths.is_empty() {
                    return;
                }
                let Some(peer) = self.resolve_friend(&to) else {
                    self.notice("Cet ami n'est plus dans votre liste", true);
                    return;
                };
                let label = self.friend_label(&peer);
                // Pièces jointes : envoyées comme d'habitude (le message part avant leur
                // proposition, qui attend la préparation de la liste des fichiers)
                let items = match self.send_files(&to, paths) {
                    Ok(ids) => ids,
                    Err(e) => return self.notice(e.to_string(), true),
                };
                if letter.title.is_empty() && letter.body.is_empty() {
                    return; // De simples fichiers
                }
                let letter = net::Letter { items, ..letter };
                if !self.send_letter(&peer, &letter) {
                    self.outbox.entry(peer).or_default().push(letter.clone());
                    self.save_state();
                    self.notice(format!("{label} est hors ligne : le message partira dès son retour"), false);
                }
                self.add_text(&label, letter, false);
            }
            Cmd::DismissText(id) => self.model(|m| m.texts.retain(|t| t.id != id)),
            Cmd::SetIdle(idle) => {
                let before = self.shown_presence();
                self.idle = idle;
                self.model(|m| m.idle = idle);
                self.announce_presence(before);
            }
            Cmd::Shutdown => {}
        }
    }

    fn add_friend(&mut self, input: &str) -> Result<()> {
        let me = self.me.as_ref().ok_or_else(|| anyhow!("Connectez-vous d'abord"))?;
        let link = FriendLink::decode(input)?;
        let id = EndpointId::from_bytes(&link.id).map_err(|_| anyhow!("lien d'ami invalide"))?;
        if id == me.id {
            bail!("C'est votre propre lien : envoyez-le à votre ami");
        }
        let h = id_hex(&id);
        if self.is_friend(&id) {
            self.notice(format!("{} est déjà votre ami", self.friend_label(&id)), false);
            return Ok(());
        }
        self.state.blocked.retain(|b| *b != h);
        if self.state.requests_in.iter().any(|r| r.id == h) {
            // Il nous avait déjà envoyé son lien : on accepte directement
            self.respond_request(&h, true);
            return Ok(());
        }
        let name = net::clean_name(&link.name);
        if name.is_empty() {
            bail!("lien d'ami invalide");
        }
        self.state.requests_out.retain(|r| r.id != h);
        self.state.requests_out.push(RequestOut { id: h, name: name.clone(), token: hex::encode(link.token), addr: link.addr, delivered: false });
        self.retry.remove(&id);
        self.warned.remove(&id);
        self.save_state();
        self.refresh_people();
        self.notice(format!("Demande envoyée à {name} : en attente de son accord"), false);
        self.tick();
        Ok(())
    }

    fn respond_request(&mut self, who: &str, accept: bool) {
        let Some(id) = self.resolve_request(who) else { return };
        let h = id_hex(&id);
        let Some(pos) = self.state.requests_in.iter().position(|r| r.id == h) else { return };
        let r = self.state.requests_in.remove(pos);
        if accept {
            self.state.friends.push(Friend { id: h, name: r.name.clone(), verified: false, addr: r.addr, alias: None });
            self.retry.remove(&id);
            self.notice(format!("{} est maintenant votre ami", r.name), false);
            // Lien à usage unique : il a servi, plus personne d'autre ne peut l'utiliser
            if let Some(t) = r.token.as_ref().filter(|_| self.settings.single_use_links) {
                let before = self.state.invites.len();
                self.state.invites.retain(|i| &i.token != t);
                if self.state.invites.len() < before {
                    if self.shown_invite.as_ref() == Some(t) {
                        self.shown_invite = None;
                        self.model(|m| m.invite = None);
                    }
                    self.notice("Votre lien d'ami a servi : il n'est plus valable", false);
                }
            }
        } else if !self.state.blocked.contains(&h) {
            self.state.blocked_at.insert(h.clone(), now_secs());
            self.state.blocked.push(h);
        }
        self.save_state();
        self.refresh_people();
        self.tick();
    }

    /// Nom affiché choisi pour un ami : il ne doit ressembler ni à un autre ami, ni à nous.
    fn rename_friend(&mut self, who: &str, alias: &str) {
        let Some(id) = self.resolve_friend(who) else { return };
        let h = id_hex(&id);
        let alias = net::clean_name(alias);
        if !alias.is_empty() {
            let skel = net::skeleton(&alias);
            let clash = self
                .state
                .friends
                .iter()
                .filter(|f| f.id != h)
                .map(|f| f.alias.clone().unwrap_or_else(|| f.name.clone()))
                .find(|n| net::skeleton(n) == skel)
                .or_else(|| (net::skeleton(&self.my_name()) == skel).then(|| "votre propre nom".to_string()));
            if let Some(other) = clash {
                self.notice(format!("« {alias} » ressemble trop à {other} : choisissez un nom bien différent"), true);
                return;
            }
        }
        let Some(f) = self.state.friends.iter_mut().find(|f| f.id == h) else { return };
        f.alias = (!alias.is_empty() && alias != f.name).then_some(alias);
        self.save_state();
        self.refresh_people();
        // Les transferts affichent le nouveau nom
        let label = self.friend_label(&id);
        let ids: Vec<TransferId> = self.outs.iter().filter(|(_, t)| t.to == id).map(|(k, _)| *k).chain(self.ins.iter().filter(|(_, t)| t.from == id).map(|(k, _)| *k)).collect();
        self.model(|m| {
            for v in m.transfers.iter_mut().filter(|v| ids.contains(&v.id)) {
                v.peer = label.clone();
            }
        });
    }

    fn remove_friend(&mut self, who: &str) {
        let Some(id) = self.resolve_friend(who) else { return };
        let h = id_hex(&id);
        self.send_to(&id, Msg::Removed);
        self.state.friends.retain(|f| f.id != h);
        self.outbox.remove(&id);
        let ids: Vec<TransferId> =
            self.outs.iter().filter(|(_, t)| t.to == id).map(|(k, _)| *k).chain(self.ins.iter().filter(|(_, t)| t.from == id).map(|(k, _)| *k)).collect();
        for t in ids {
            self.cancel(t, false);
        }
        // Laisse partir le message de retrait avant de couper
        if let Some(s) = self.sessions.remove(&id) {
            let conn = s.conn.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                conn.close(0u32.into(), b"retire");
            });
        }
        self.save_state();
        self.refresh_people();
    }

    fn create_invite(&mut self) {
        let Some(ep) = self.endpoint.clone() else {
            self.notice("Connexion au réseau en cours, réessayez dans un instant", true);
            return;
        };
        let now = now_secs();
        let token = crypto::random_bytes::<16>();
        let expires = now + self.settings.invite_hours.clamp(1, 24 * 30) as u64 * 3600;
        self.state.invites.retain(|i| i.expires > now);
        if self.state.invites.len() >= MAX_INVITES {
            self.state.invites.remove(0);
        }
        self.state.invites.push(Invite { token: hex::encode(token), expires, created: now });
        self.save_state();
        let ev = self.net_ev();
        let local = self.settings.local_only;
        tokio::spawn(async move {
            // Attend l'adresse du relais pour la mettre dans le lien (facultatif)
            if !local {
                let _ = timeout(Duration::from_secs(5), ep.online()).await;
            }
            ev(NetEv::InviteAddr { token, expires, addr: net::to_peer_addr(&ep.addr()) });
        });
    }

    /// Envoie un message (en morceaux) à un ami connecté.
    fn send_letter(&mut self, peer: &EndpointId, l: &net::Letter) -> bool {
        self.sessions.contains_key(peer) && net::letter_msgs(l).into_iter().all(|m| self.send_to(peer, m))
    }

    fn send_files(&mut self, to: &str, paths: Vec<PathBuf>) -> Result<Vec<TransferId>> {
        let peer = self.resolve_friend(to).ok_or_else(|| anyhow!("Cet ami n'est plus dans votre liste"))?;
        let to = &self.friend_label(&peer);
        let mut ids = Vec::new();
        for path in paths {
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "dossier".into());
            let name = files::truncate_bytes(&name, 240);
            // (Les tout derniers identifiants servent au statut et aux messages : voir net::RESERVED_BASE)
            let id: TransferId = rand::random::<u64>() % net::RESERVED_BASE;
            ids.push(id);
            // La liste des fichiers (parfois longue pour un gros dossier) est préparée à part
            self.model(|m| m.transfers.push(new_view(id, Dir::Out, to, &name, 0, Arc::default(), Status::Waiting, "Préparation…".into())));
            self.preparing.insert(id);
            let tx = self.ev_tx.clone();
            let gen = self.gen;
            tokio::task::spawn_blocking(move || {
                let result = std::panic::catch_unwind(|| files::scan(&path).and_then(|(m, skipped)| Ok((files::Source::new(m, path.clone())?, skipped))))
                    .unwrap_or_else(|p| Err(anyhow!("erreur interne ({})", panic_text(&*p))));
                let _ = tx.send(Ev::Scanned { gen, id, to: peer, path, result });
            });
        }
        Ok(ids)
    }

    /// Liste des fichiers prête : l'envoi est proposé à l'ami.
    fn on_scanned(&mut self, id: TransferId, peer: EndpointId, path: PathBuf, result: Result<(files::Source, u64)>) {
        if !self.preparing.remove(&id) {
            return; // annulé entre-temps
        }
        let to = self.friend_label(&peer);
        let (src, skipped) = match result {
            Ok(r) if self.is_friend(&peer) => r,
            Ok(_) => {
                self.set_status(id, Status::Failed, "Cet ami n'est plus dans votre liste");
                return;
            }
            Err(e) => {
                self.notice(format!("Envoi impossible : {e}"), true);
                self.set_status(id, Status::Failed, format!("Échec : {e}"));
                return;
            }
        };
        if skipped > 0 {
            let n = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.notice(format!("« {n} » : {skipped} élément(s) ignoré(s) (raccourcis vers d'autres emplacements, ou dossiers et fichiers inaccessibles)"), false);
        }
        if let Err(e) = store::write_atomic(&self.sidecar(id, true), &src.bytes) {
            self.set_status(id, Status::Failed, format!("Échec : {e}"));
            return;
        }
        let name = self.model(|m| m.transfers.iter().find(|v| v.id == id).map(|v| v.name.clone())).unwrap_or_default();
        let size = src.manifest.total();
        let folder = src.folder();
        let t = OutT { to: peer, src: Arc::new(src), name, size, progress: Arc::default(), stop: Default::default(), status: Status::Waiting, running: false, pause: Pause::default() };
        let offer = t.offer(id, false);
        let progress = t.progress.clone();
        self.outs.insert(id, t);
        self.set_view(id, |v| {
            v.size = size;
            v.folder = folder;
            v.progress = progress;
        });
        let text = if self.send_to(&peer, offer) { format!("En attente que {to} accepte") } else { format!("En attente que {to} soit en ligne") };
        self.set_status(id, Status::Waiting, text);
        self.save_state();
    }

    fn accept(&mut self, id: TransferId, dest: Option<PathBuf>) -> Result<()> {
        let dir = self.settings.download_dir.clone();
        let t = self.ins.get_mut(&id).ok_or_else(|| anyhow!("transfert introuvable"))?;
        if t.status != Status::Incoming {
            return Ok(());
        }
        let folder = t.folder.is_some();
        // Dossier reçu : jamais d'écrasement, il est placé dans le dossier choisi
        let overwrite = dest.is_some() && !folder;
        let dest = match dest {
            Some(p) if !folder => p,
            other => {
                let dir = other.unwrap_or(dir);
                std::fs::create_dir_all(&dir).map_err(|e| anyhow!("dossier de réception inaccessible : {e}"))?;
                files::unique_path_of(&dir, &t.name, folder)
            }
        };
        // Deux réceptions vers le même fichier s'écriraient l'une sur l'autre
        let part = files::part_path(&dest);
        if self.ins.iter().any(|(k, o)| *k != id && !o.status.is_final() && o.dest.as_ref().is_some_and(|d| files::part_path(d) == part)) {
            bail!("Un autre fichier est déjà en cours de réception à cet endroit : choisissez un autre nom");
        }
        let t = self.ins.get_mut(&id).ok_or_else(|| anyhow!("transfert introuvable"))?;
        if let Some(free) = dest.parent().and_then(files::free_space) {
            if free < t.size.saturating_add(64 * 1024 * 1024) {
                bail!("Pas assez de place sur le disque pour « {} » ({} nécessaires, {} libres)", t.name, fmt_size(t.size), fmt_size(free));
            }
        }
        // Nouvel envoi : on part de zéro, et le nom est réservé tout de suite
        files::reserve(&dest, folder).map_err(|e| anyhow!("impossible d'écrire dans le dossier de réception : {e}"))?;
        t.overwrite = overwrite;
        t.dest = Some(dest.clone());
        t.accepted = true;
        let from = t.from;
        let _ = std::fs::remove_file(self.sidecar(id, false));
        let name = self.friend_label(&from);
        self.set_view(id, |v| v.path = Some(dest));
        self.request_data(id, format!("Accepté : {name} commence l'envoi"));
        self.save_state();
        Ok(())
    }

    /// Annule un transfert ; `tell` : prévenir l'ami.
    fn cancel(&mut self, id: TransferId, tell: bool) {
        if let Some(t) = self.outs.get_mut(&id) {
            if t.status.is_final() {
                return;
            }
            t.stop.cancel.store(true, Ordering::SeqCst);
            t.status = Status::Cancelled;
            let to = t.to;
            if tell && !self.send_to(&to, Msg::Cancel { id }) {
                self.undelivered.entry(to).or_default().push(id);
            }
            let _ = std::fs::remove_file(self.sidecar(id, true));
            self.set_status(id, Status::Cancelled, "Annulé");
        } else if let Some(t) = self.ins.get_mut(&id) {
            if t.status.is_final() {
                return;
            }
            t.stop.cancel.store(true, Ordering::SeqCst);
            t.status = Status::Cancelled;
            let (from, writing) = (t.from, t.writing);
            // Pendant l'écriture, c'est la fin de la tâche qui fait le ménage
            if !writing {
                self.discard_in(id);
            }
            if tell {
                self.send_to(&from, Msg::Cancel { id });
            }
            self.set_status(id, Status::Cancelled, "Annulé");
        } else {
            return;
        }
        self.sync_pause_view(id);
        self.save_state();
    }

    // -------------------------------------------------------------- Connexions

    /// Contacte les amis hors ligne et les demandes d'ami en attente.
    fn tick(&mut self) {
        let Some(ep) = self.endpoint.clone() else { return };
        let now = Instant::now();
        // Réception arrêtée alors que l'ami est toujours là (flux coupé, messages
        // croisés) : on redemande la suite de temps en temps plutôt que de rester bloqué
        if now.duration_since(self.nudged) >= Duration::from_secs(15) {
            self.nudged = now;
            let stalled: Vec<(TransferId, EndpointId)> = self
                .ins
                .iter()
                .filter(|(_, t)| t.accepted && !t.writing && !t.pause.on() && matches!(t.status, Status::Interrupted | Status::Accepted) && self.sessions.contains_key(&t.from))
                .map(|(k, t)| (*k, t.from))
                .collect();
            for (id, from) in stalled {
                let label = self.friend_label(&from);
                self.request_data(id, format!("Reprise : {label} reprend l'envoi"));
            }
        }
        let mut targets: Vec<(EndpointId, PeerAddr, Msg)> = Vec::new();
        let name = self.my_name();
        let addr = self.my_addr();
        for f in &self.state.friends {
            if let Ok(id) = parse_id(&f.id) {
                targets.push((id, f.addr.clone(), Msg::Hello { name: name.clone(), addr: addr.clone() }));
            }
        }
        for r in &self.state.requests_out {
            let (Ok(id), Ok(tok)) = (parse_id(&r.id), hex::decode(&r.token)) else { continue };
            let Ok(token) = <[u8; 16]>::try_from(tok) else { continue };
            targets.push((id, r.addr.clone(), Msg::FriendRequest { token, name: name.clone(), addr: addr.clone() }));
        }
        for (id, hint, first) in targets {
            if self.sessions.contains_key(&id) || self.dialing.contains(&id) {
                continue;
            }
            if self.retry.get(&id).is_some_and(|r| r.next > now) {
                continue;
            }
            self.dialing.insert(id);
            let ep = ep.clone();
            let ev = self.net_ev();
            tokio::spawn(async move {
                let result = async {
                    let conn = timeout(Duration::from_secs(30), ep.connect(net::endpoint_addr(id, &hint), net::ALPN))
                        .await
                        .map_err(|_| anyhow!("injoignable"))??;
                    let (mut s, mut r) = conn.open_bi().await?;
                    net::write_msg(&mut s, &first).await?;
                    let reply = timeout(net::HANDSHAKE_TIMEOUT, net::read_msg(&mut r)).await.map_err(|_| anyhow!("pas de réponse"))??;
                    Ok((conn, s, r, reply))
                }
                .await;
                ev(NetEv::Dialed { peer: id, result });
            });
        }
    }

    fn schedule_retry(&mut self, id: EndpointId, fixed: Option<Duration>) {
        let delay = match (fixed, self.retry.get(&id)) {
            (Some(d), _) => d,
            (None, Some(r)) => (r.delay * 2).min(Duration::from_secs(60)),
            (None, None) => Duration::from_secs(5),
        };
        self.retry.insert(id, Retry { next: Instant::now() + delay, delay });
    }

    fn on_bound(&mut self, r: Result<Endpoint>) {
        let ep = match r {
            Ok(ep) => ep,
            Err(e) => {
                self.model(|m| m.conn = ConnState::Offline(e.to_string()));
                self.notice(e.to_string(), true);
                return;
            }
        };
        self.endpoint = Some(ep.clone());
        let port = net::bound_port(&ep);
        if port != 0 && port != self.state.port {
            self.state.port = port;
            self.save_state();
        }
        self.model(|m| m.conn = ConnState::Connected);
        let ev = self.net_ev();
        // Poignées de main en cours limitées : un inconnu ne peut pas saturer l'application
        let slots = Arc::new(tokio::sync::Semaphore::new(32));
        self.accept_task = Some(tokio::spawn(async move {
            while let Some(inc) = ep.accept().await {
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    inc.refuse();
                    continue;
                };
                let ev = ev.clone();
                tokio::spawn(async move {
                    let _slot = slot;
                    let r = async {
                        let conn = timeout(net::HANDSHAKE_TIMEOUT, inc.accept()?).await??;
                        let (s, mut r) = timeout(net::HANDSHAKE_TIMEOUT, conn.accept_bi()).await??;
                        let first = timeout(net::HANDSHAKE_TIMEOUT, net::read_msg(&mut r)).await??;
                        anyhow::Ok((conn, s, r, first))
                    }
                    .await;
                    if let Ok((conn, send, recv, first)) = r {
                        ev(NetEv::Inbound { conn, send, recv, first });
                    }
                });
            }
        }));
        self.tick();
    }

    /// Répond puis ferme (connexion d'un non-ami).
    fn reply_and_close(conn: Connection, mut send: SendStream, m: Msg) {
        tokio::spawn(async move {
            let _ = net::write_msg(&mut send, &m).await;
            let _ = send.finish();
            let _ = timeout(Duration::from_secs(5), conn.closed()).await;
        });
    }

    fn make_friend_from_request(&mut self, id: &EndpointId, name: Option<&str>, addr: Option<PeerAddr>) {
        let h = id_hex(id);
        if let Some(pos) = self.state.requests_out.iter().position(|r| r.id == h) {
            let r = self.state.requests_out.remove(pos);
            let name = name.map(str::to_string).unwrap_or(r.name);
            self.notice(format!("{name} a accepté : vous êtes amis"), false);
            self.state.friends.push(Friend { id: h, name, verified: true, addr: addr.unwrap_or(r.addr), alias: None });
            self.save_state();
            self.refresh_people();
        }
    }

    fn update_friend(&mut self, id: &EndpointId, name: &str, addr: PeerAddr) {
        let h = id_hex(id);
        if let Some(f) = self.state.friends.iter_mut().find(|f| f.id == h) {
            let name = net::clean_name(name);
            if f.name != name || f.addr != addr {
                f.name = name;
                f.addr = addr;
                self.save_state();
                self.refresh_people();
            }
        }
    }

    fn on_inbound(&mut self, conn: Connection, send: SendStream, recv: RecvStream, first: Msg) {
        let peer = conn.remote_id();
        let h = id_hex(&peer);
        let me_name = self.my_name();
        let welcome = Msg::Welcome { name: me_name, addr: self.my_addr() };
        match first {
            Msg::Hello { name, addr } => {
                if !self.is_friend(&peer) && self.state.requests_out.iter().any(|r| r.id == h) {
                    // Il a accepté notre demande et nous contacte
                    self.make_friend_from_request(&peer, Some(&name), Some(addr.clone()));
                }
                if self.is_friend(&peer) {
                    self.update_friend(&peer, &name, addr);
                    self.establish(peer, conn, send, recv, false, Some(welcome));
                } else if self.state.requests_in.iter().any(|r| r.id == h) {
                    Self::reply_and_close(conn, send, Msg::Pending);
                } else {
                    Self::reply_and_close(conn, send, Msg::Declined);
                }
            }
            Msg::FriendRequest { token, name, addr } => {
                if !self.is_friend(&peer) && self.state.requests_out.iter().any(|r| r.id == h) {
                    // Chacun avait le lien de l'autre : amis tout de suite
                    self.make_friend_from_request(&peer, Some(&name), Some(addr.clone()));
                }
                if self.is_friend(&peer) {
                    self.update_friend(&peer, &name, addr);
                    self.establish(peer, conn, send, recv, false, Some(welcome));
                } else if self.state.blocked.contains(&h) && !self.fresh_token_for(&token, &h) {
                    // (Seul un lien créé après le refus le débloque : on lui en a redonné un exprès)
                    Self::reply_and_close(conn, send, Msg::Declined);
                } else if let Some(r) = self.state.requests_in.iter_mut().find(|r| r.id == h) {
                    r.addr = addr;
                    self.save_state();
                    Self::reply_and_close(conn, send, Msg::Pending);
                } else if self.valid_token(&token) && self.state.requests_in.len() < MAX_REQUESTS_IN {
                    self.state.blocked.retain(|b| *b != h);
                    self.state.blocked_at.remove(&h);
                    let name = net::clean_name(&name);
                    self.state.requests_in.push(RequestIn { id: h, name: name.clone(), addr, token: Some(hex::encode(token)) });
                    self.save_state();
                    self.refresh_people();
                    self.model(|m| {
                        m.attention = true;
                        m.alerts.push((format!("{name} veut devenir votre ami"), "Ouvrez DirectSend pour accepter ou refuser.".into(), None));
                    });
                    self.notice(format!("{name} veut devenir votre ami"), false);
                    Self::reply_and_close(conn, send, Msg::Pending);
                } else {
                    Self::reply_and_close(conn, send, Msg::Invalid);
                }
            }
            _ => conn.close(1u32.into(), b"protocole"),
        }
    }

    /// Lien encore valable et créé après le refus de cet appareil.
    fn fresh_token_for(&self, token: &[u8; 16], h: &str) -> bool {
        let now = now_secs();
        let since = self.state.blocked_at.get(h).copied().unwrap_or(u64::MAX);
        self.state.invites.iter().any(|i| i.expires > now && i.created > since && hex::decode(&i.token).is_ok_and(|t| crypto::ct_eq(&t, token)))
    }

    fn valid_token(&self, token: &[u8; 16]) -> bool {
        let now = now_secs();
        self.state
            .invites
            .iter()
            .any(|i| i.expires > now && hex::decode(&i.token).is_ok_and(|t| crypto::ct_eq(&t, token)))
    }

    fn on_dialed(&mut self, peer: EndpointId, result: Result<(Connection, SendStream, RecvStream, Msg)>) {
        self.dialing.remove(&peer);
        let h = id_hex(&peer);
        let (conn, send, recv, reply) = match result {
            Ok(r) => r,
            Err(_) => {
                self.schedule_retry(peer, None);
                if let Some(r) = self.state.requests_out.iter().find(|r| r.id == h && !r.delivered) {
                    if self.warned.insert(peer) {
                        let n = r.name.clone();
                        self.notice(format!("{n} n'est pas joignable pour l'instant : la demande partira dès que son appareil sera en ligne"), false);
                    }
                }
                return;
            }
        };
        match reply {
            Msg::Welcome { name, addr } => {
                if !self.is_friend(&peer) {
                    self.make_friend_from_request(&peer, Some(&name), Some(addr.clone()));
                }
                if self.is_friend(&peer) {
                    self.retry.remove(&peer);
                    self.update_friend(&peer, &name, addr);
                    self.establish(peer, conn, send, recv, true, None);
                } else {
                    conn.close(0u32.into(), b"inconnu");
                }
            }
            Msg::Pending => {
                conn.close(0u32.into(), b"attente");
                if let Some(r) = self.state.requests_out.iter_mut().find(|r| r.id == h) {
                    if !r.delivered {
                        r.delivered = true;
                        let n = r.name.clone();
                        self.save_state();
                        self.refresh_people();
                        self.notice(format!("Demande reçue par {n} : en attente de sa réponse"), false);
                    }
                }
                self.schedule_retry(peer, Some(Duration::from_secs(30)));
            }
            Msg::Declined => {
                conn.close(0u32.into(), b"refus");
                if let Some(pos) = self.state.requests_out.iter().position(|r| r.id == h) {
                    let r = self.state.requests_out.remove(pos);
                    self.notice(format!("{} a refusé votre demande d'ami", r.name), true);
                } else if self.is_friend(&peer) {
                    let n = self.peer_name(&peer);
                    self.state.friends.retain(|f| f.id != h);
                    // Ses transferts ne pourront jamais finir : arrêtés (et fichiers temporaires supprimés)
                    let ids: Vec<TransferId> =
                        self.outs.iter().filter(|(_, t)| t.to == peer).map(|(k, _)| *k).chain(self.ins.iter().filter(|(_, t)| t.from == peer).map(|(k, _)| *k)).collect();
                    for t in ids {
                        self.cancel(t, false);
                    }
                    self.notice(format!("{n} vous a retiré de ses amis"), true);
                }
                self.save_state();
                self.refresh_people();
            }
            Msg::Invalid => {
                conn.close(0u32.into(), b"invalide");
                if let Some(pos) = self.state.requests_out.iter().position(|r| r.id == h) {
                    let r = self.state.requests_out.remove(pos);
                    self.notice(format!("Lien refusé par {} : invalide, expiré ou désactivé. Demandez-lui un nouveau lien.", r.name), true);
                    self.save_state();
                    self.refresh_people();
                }
            }
            _ => {
                conn.close(1u32.into(), b"protocole");
                self.schedule_retry(peer, None);
            }
        }
    }

    /// Met en place la session avec un ami (connexion qui reste ouverte).
    fn establish(&mut self, peer: EndpointId, conn: Connection, mut send: SendStream, mut recv: RecvStream, mine: bool, reply: Option<Msg>) {
        let Some(me) = self.me.as_ref() else { return };
        let my_id = me.id;
        if let Some(old) = self.sessions.get(&peer) {
            // Deux connexions (chacun a appelé l'autre) : les deux côtés gardent
            // celle ouverte par la plus petite clé.
            let opener = |m: bool| if m { my_id } else { peer };
            let (old_o, new_o) = (opener(old.mine), opener(mine));
            if old_o != new_o && old_o.as_bytes() < new_o.as_bytes() {
                conn.close(0u32.into(), b"doublon");
                return;
            }
            if let Some(old) = self.sessions.remove(&peer) {
                old.conn.close(0u32.into(), b"doublon");
            }
        }
        self.next_sid += 1;
        let sid = self.next_sid;
        let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
        let ev = self.net_ev();
        let mut tasks = Vec::new();
        // Écriture des messages de contrôle
        tasks.push(tokio::spawn(async move {
            if let Some(m) = reply {
                if net::write_msg(&mut send, &m).await.is_err() {
                    return;
                }
            }
            while let Some(m) = rx.recv().await {
                if net::write_msg(&mut send, &m).await.is_err() {
                    return;
                }
            }
        }));
        // Lecture des messages de contrôle
        let ev2 = ev.clone();
        tasks.push(tokio::spawn(async move {
            while let Ok(msg) = net::read_msg(&mut recv).await {
                ev2(NetEv::PeerMsg { peer, sid, msg });
            }
            ev2(NetEv::PeerGone { peer, sid });
        }));
        // Flux de données (un par fichier)
        let c2 = conn.clone();
        let ev3 = ev.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                let mut stream = match c2.accept_uni().await {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let ev = ev3.clone();
                tokio::spawn(async move {
                    let mut h = [0u8; net::DATA_HEADER];
                    if let Ok(Ok(())) = timeout(net::HANDSHAKE_TIMEOUT, stream.read_exact(&mut h)).await {
                        let (id, offset) = net::parse_header(&h);
                        ev(NetEv::Data { peer, sid, id, offset, stream });
                    }
                });
            }
            ev3(NetEv::PeerGone { peer, sid });
        }));
        self.sessions.insert(peer, Session { sid, conn, tx, mine, tasks });
        self.presence.remove(&peer);
        // Notre statut, d'abord (avant toute proposition d'envoi)
        self.send_to(&peer, net::presence_msg(self.shown_presence()));
        self.letter_in.remove(&peer);
        // Messages écrits pendant son absence : avant la proposition de leurs pièces jointes
        if let Some(letters) = self.outbox.remove(&peer) {
            for l in &letters {
                self.send_letter(&peer, l);
            }
            self.save_state();
        }
        self.retry.remove(&peer);
        self.warned.remove(&peer);
        self.refresh_people();
        // Nos pauses : redites à l'ami (il a oublié les siennes à la coupure)
        let paused: Vec<TransferId> = self
            .outs
            .iter()
            .filter(|(_, t)| t.to == peer && t.pause.me && !t.status.is_final())
            .map(|(k, _)| *k)
            .chain(self.ins.iter().filter(|(_, t)| t.from == peer && t.pause.me && !t.status.is_final()).map(|(k, _)| *k))
            .collect();
        for id in paused {
            self.send_to(&peer, Msg::Pause { id, paused: true });
        }
        for id in self.undelivered.remove(&peer).unwrap_or_default() {
            self.send_to(&peer, Msg::Cancel { id });
        }
        // Propose (à nouveau) les envois en attente
        let offers: Vec<(TransferId, Msg, bool)> = self
            .outs
            .iter()
            .filter(|(_, t)| t.to == peer && !t.running && !t.pause.me && matches!(t.status, Status::Waiting | Status::Interrupted | Status::Paused))
            .map(|(id, t)| {
                let resume = t.status != Status::Waiting;
                (*id, t.offer(*id, resume), resume)
            })
            .collect();
        let label = self.friend_label(&peer);
        for (id, o, resume) in offers {
            let status = if resume { Status::Interrupted } else { Status::Waiting };
            if let Some(t) = self.outs.get_mut(&id) {
                t.status = status;
            }
            let text = if resume { format!("Reprise : en attente de {label}") } else { format!("En attente que {label} accepte") };
            self.set_status(id, status, text);
            self.send_to(&peer, o);
        }
        // Réceptions acceptées pas finies : on redemande la suite (et l'ami nous dit
        // si l'envoi a été annulé pendant notre absence)
        let resumes: Vec<TransferId> = self
            .ins
            .iter()
            .filter(|(_, t)| t.from == peer && t.accepted && !t.writing && matches!(t.status, Status::Accepted | Status::Interrupted | Status::Paused))
            .map(|(id, _)| *id)
            .collect();
        for id in resumes {
            self.request_data(id, format!("Reprise : {label} reprend l'envoi"));
        }
    }

    fn on_peer_gone(&mut self, peer: EndpointId, sid: u64) {
        if self.sessions.get(&peer).is_none_or(|s| s.sid != sid) {
            return;
        }
        self.sessions.remove(&peer);
        self.presence.remove(&peer);
        self.schedule_retry(peer, Some(Duration::from_secs(2)));
        self.refresh_people();
        let label = self.friend_label(&peer);
        let waiting: Vec<TransferId> = self.outs.iter().filter(|(_, t)| t.to == peer && t.status == Status::Waiting).map(|(k, _)| *k).collect();
        for id in waiting {
            self.set_status(id, Status::Waiting, format!("En attente que {label} soit en ligne"));
        }
        // Tout envoyé mais confirmation jamais reçue : reproposé au retour de l'ami,
        // qui répondra « terminé » s'il l'a bien enregistré
        let unconfirmed: Vec<TransferId> =
            self.outs.iter().filter(|(_, t)| t.to == peer && t.status == Status::Transferring && !t.running).map(|(k, _)| *k).collect();
        for id in unconfirmed {
            if let Some(t) = self.outs.get_mut(&id) {
                t.status = Status::Interrupted;
            }
            self.set_status(id, Status::Interrupted, format!("Interrompu : reprendra quand {label} sera en ligne"));
        }
        // Les pauses de l'ami sont oubliées : il les redira en revenant
        let mut unpaused = Vec::new();
        for (id, t) in self.outs.iter_mut().filter(|(_, t)| t.to == peer) {
            t.pause.peer = false;
            if t.status == Status::Paused && !t.pause.me {
                t.status = Status::Interrupted;
                unpaused.push(*id);
            }
        }
        for (id, t) in self.ins.iter_mut().filter(|(_, t)| t.from == peer) {
            t.pause.peer = false;
            // Acceptée mais pas commencée : elle attendra son retour (pas « commence l'envoi »)
            if (t.status == Status::Accepted || (t.status == Status::Paused && !t.pause.me)) && !t.writing {
                t.status = Status::Interrupted;
                unpaused.push(*id);
            }
        }
        for id in unpaused {
            self.set_status(id, Status::Interrupted, format!("Interrompu : reprendra quand {label} sera en ligne"));
        }
    }

    fn on_peer_msg(&mut self, peer: EndpointId, sid: u64, msg: Msg) {
        if self.sessions.get(&peer).is_none_or(|s| s.sid != sid) {
            return;
        }
        if let Some(p) = net::presence_of(&msg) {
            if self.presence.insert(peer, p) != Some(p) {
                self.refresh_people();
            }
            return;
        }
        let slot = self.letter_in.entry(peer).or_default();
        if let Some(done) = net::letter_part(slot, &msg) {
            if let Some(l) = done.filter(|l| !l.is_empty()) {
                let from = self.friend_label(&peer);
                self.letter_items.extend(l.items.iter().copied());
                let body = if !l.title.is_empty() { l.title.clone() } else { "Ouvrez DirectSend pour le lire.".into() };
                self.add_text(&from, l, true);
                self.notice(format!("{from} vous a envoyé un message"), false);
                self.model(|m| {
                    m.attention = true;
                    m.alerts.push((format!("{from} vous a envoyé un message"), body, None));
                    if m.alerts.len() > 10 {
                        m.alerts.remove(0);
                    }
                });
            }
            return;
        }
        let label = self.friend_label(&peer);
        match msg {
            Msg::Offer { id, name, size, folder, manifest, manifest_len, .. } => {
                if self.outs.contains_key(&id) || self.preparing.contains(&id) {
                    return;
                }
                if let Some(t) = self.ins.get(&id) {
                    if t.from != peer {
                        return;
                    }
                    let (status, accepted, writing) = (t.status, t.accepted, t.writing);
                    let changed = t.size != size || t.folder.is_some() != folder.is_some() || (t.manifest_hash != [0; 32] && (t.manifest_hash != manifest || t.manifest_len != manifest_len));
                    if status == Status::Done {
                        self.send_to(&peer, Msg::Done { id });
                    } else if status == Status::Declined {
                        // Notre refus s'était perdu (coupure) : on le redit
                        self.send_to(&peer, Msg::Decline { id });
                    } else if status.is_final() {
                        self.send_to(&peer, Msg::Cancel { id });
                    } else if changed {
                        // Pas ce qui a été accepté : abandonné
                        self.discard_in(id);
                        if let Some(t) = self.ins.get_mut(&id) {
                            t.status = Status::Failed;
                        }
                        self.send_to(&peer, Msg::Failed { id, reason: "proposition différente de celle acceptée".into() });
                        self.set_status(id, Status::Failed, "Échec : l'envoi a changé depuis l'acceptation");
                        self.sync_pause_view(id);
                        self.save_state();
                    } else if accepted && !writing {
                        if let Some(t) = self.ins.get_mut(&id).filter(|t| t.manifest_hash == [0; 32]) {
                            // Accepté avec une ancienne version (liste inconnue) : reprise de zéro
                            t.manifest_hash = manifest;
                            t.manifest_len = manifest_len;
                        }
                        // Reprise automatique là où on s'était arrêté (sauf pause)
                        self.request_data(id, format!("Reprise : {label} reprend l'envoi"));
                    }
                    return;
                }
                // Déjà reçu (ou abandonné) avant un redémarrage, mais l'ami ne l'a pas su :
                // l'historique répond pour nous au lieu de le reproposer
                let past = self.model(|m| m.history.iter().find(|h| h.id == id && h.incoming).map(|h| (h.ok, h.text.starts_with("Refusé"))));
                if let Some((ok, declined)) = past {
                    let answer = if ok {
                        Msg::Done { id }
                    } else if declined {
                        Msg::Decline { id }
                    } else {
                        Msg::Cancel { id }
                    };
                    self.send_to(&peer, answer);
                    return;
                }
                // Un ami ne peut pas noyer l'écran sous les propositions
                if self.ins.values().filter(|t| t.from == peer && t.status == Status::Incoming).count() >= MAX_INCOMING_PER_PEER {
                    // (Pas un refus : l'expéditeur afficherait « X a refusé » alors que personne n'a rien vu)
                    self.send_to(&peer, Msg::Failed { id, reason: format!("trop d'envois attendent déjà une réponse ({MAX_INCOMING_PER_PEER} au plus)") });
                    return;
                }
                let name = files::sanitize_name(&name);
                let progress = Arc::new(AtomicU64::new(0));
                let what = match folder {
                    Some((f, _)) => format!("ce dossier ({f} fichier{})", if f > 1 { "s" } else { "" }),
                    None => "ce fichier".into(),
                };
                let mut v = new_view(id, Dir::In, &label, &name, size, progress.clone(), Status::Incoming, format!("{label} veut vous envoyer {what}"));
                v.folder = folder;
                let alert = (format!("{label} veut vous envoyer {}", if folder.is_some() { "un dossier" } else { "un fichier" }), format!("« {name} » ({})", fmt_size(size)), Some(id));
                let in_letter = self.letter_items.contains(&id);
                self.model(|m| {
                    m.transfers.push(v);
                    m.attention = true;
                    // Pièce jointe d'un message : le message a déjà fait sa notification
                    if !in_letter {
                        m.alerts.push(alert);
                    }
                    if m.alerts.len() > 10 {
                        m.alerts.remove(0);
                    }
                });
                if !in_letter {
                    self.notice(format!("{label} veut vous envoyer « {name} » ({})", fmt_size(size)), false);
                }
                self.ins.insert(
                    id,
                    InT {
                        from: peer,
                        name,
                        size,
                        folder,
                        manifest_hash: manifest,
                        manifest_len,
                        status: Status::Incoming,
                        accepted: false,
                        dest: None,
                        overwrite: false,
                        expect: 0,
                        progress,
                        stop: Default::default(),
                        writing: false,
                        pause: Pause::default(),
                    },
                );
            }
            Msg::Accept { id, offset } => {
                let Some(conn) = self.sessions.get(&peer).map(|s| s.conn.clone()) else { return };
                let Some(t) = self.outs.get_mut(&id) else {
                    // Envoi annulé ou effacé de notre côté : l'ami doit l'abandonner
                    if !self.ins.contains_key(&id) {
                        self.send_to(&peer, Msg::Cancel { id });
                    }
                    return;
                };
                if t.to != peer {
                    return;
                }
                if matches!(t.status, Status::Cancelled | Status::Failed | Status::Declined) {
                    self.send_to(&peer, Msg::Cancel { id });
                    return;
                }
                // En pause de notre côté : l'ami l'apprend par notre message de pause
                // (Transferring sans tâche : tout envoyé, mais l'ami redemande, il n'a donc pas fini)
                if t.running || t.pause.me || !matches!(t.status, Status::Waiting | Status::Interrupted | Status::Paused | Status::Transferring) {
                    return;
                }
                if offset > t.size {
                    t.status = Status::Failed;
                    self.send_to(&peer, Msg::Cancel { id });
                    self.set_status(id, Status::Failed, "Position de reprise invalide");
                    self.save_state();
                    return;
                }
                // Une demande d'envoi vaut fin de la pause de l'ami
                t.pause.peer = false;
                t.running = true;
                t.status = Status::Transferring;
                t.stop.reset();
                let (src, progress, stop) = (t.src.clone(), t.progress.clone(), t.stop.clone());
                let ev = self.net_ev();
                spawn_guarded(files::send(conn, id, src, offset, progress, stop), move |result| ev(NetEv::OutEnded { id, result }));
                self.set_status(id, Status::Transferring, format!("Envoi à {label}"));
                self.sync_pause_view(id);
            }
            Msg::Pause { id, paused } => {
                if let Some(t) = self.outs.get_mut(&id).filter(|t| t.to == peer && !t.status.is_final()) {
                    t.pause.peer = paused;
                    if paused {
                        t.stop.halt.store(true, Ordering::SeqCst);
                        t.status = Status::Paused;
                    } else if !t.pause.on() && t.status == Status::Paused {
                        // L'ami demandera la suite lui-même
                        t.status = Status::Interrupted;
                    }
                    let (p, status) = (t.pause, t.status);
                    let text = if p.on() { self.pause_text(p, &peer) } else { format!("Reprise : en attente de {label}") };
                    if status != Status::Transferring {
                        self.set_status(id, status, text);
                    }
                    self.sync_pause_view(id);
                } else if let Some(t) = self.ins.get_mut(&id).filter(|t| t.from == peer && t.accepted && !t.status.is_final()) {
                    t.pause.peer = paused;
                    if paused {
                        t.stop.halt.store(true, Ordering::SeqCst);
                        t.status = Status::Paused;
                    }
                    let (p, writing) = (t.pause, t.writing);
                    if p.on() {
                        let text = self.pause_text(p, &peer);
                        self.set_status(id, Status::Paused, text);
                    } else if !writing {
                        self.request_data(id, format!("Reprise : {label} reprend l'envoi"));
                    }
                    self.sync_pause_view(id);
                }
            }
            Msg::Failed { id, reason } => {
                if let Some(t) = self.outs.get_mut(&id).filter(|t| t.to == peer && !t.status.is_final()) {
                    t.stop.cancel.store(true, Ordering::SeqCst);
                    t.status = Status::Failed;
                    let _ = std::fs::remove_file(self.sidecar(id, true));
                    self.notice(format!("Envoi à {label} échoué : {reason}"), true);
                    self.set_status(id, Status::Failed, format!("Échec chez {label} : {reason}"));
                    self.sync_pause_view(id);
                    self.save_state();
                } else if self.ins.get(&id).is_some_and(|t| t.from == peer && !t.status.is_final()) {
                    self.cancel(id, false);
                    self.set_status(id, Status::Failed, format!("Échec chez {label} : {reason}"));
                }
            }
            Msg::Decline { id } => {
                if let Some(t) = self.outs.get_mut(&id) {
                    if t.to == peer && !t.status.is_final() {
                        t.status = Status::Declined;
                        let _ = std::fs::remove_file(self.sidecar(id, true));
                        // (Le nom en tête serait mis en minuscule dans l'historique : « lucas a refusé »)
                        self.set_status(id, Status::Declined, format!("Refusé par {label}"));
                        self.sync_pause_view(id);
                        self.save_state();
                    }
                }
            }
            Msg::Cancel { id } => {
                // Seulement un transfert de cet ami, et pas déjà terminé ou arrêté
                let open = self.outs.get(&id).is_some_and(|t| t.to == peer && !t.status.is_final())
                    || self.ins.get(&id).is_some_and(|t| t.from == peer && !t.status.is_final());
                if open {
                    self.cancel(id, false);
                    self.set_status(id, Status::Cancelled, format!("Annulé par {label}"));
                }
            }
            Msg::Done { id } => {
                if let Some(t) = self.outs.get_mut(&id) {
                    if t.to == peer && !t.status.is_final() {
                        t.status = Status::Done;
                        t.progress.store(t.size, Ordering::Relaxed);
                        let _ = std::fs::remove_file(self.sidecar(id, true));
                        self.set_status(id, Status::Done, format!("Reçu et vérifié par {label}"));
                        self.sync_pause_view(id);
                        self.save_state();
                    }
                }
            }
            Msg::Removed => {
                let h = id_hex(&peer);
                self.state.friends.retain(|f| f.id != h);
                let ids: Vec<TransferId> =
                    self.outs.iter().filter(|(_, t)| t.to == peer).map(|(k, _)| *k).chain(self.ins.iter().filter(|(_, t)| t.from == peer).map(|(k, _)| *k)).collect();
                for t in ids {
                    self.cancel(t, false);
                }
                if let Some(s) = self.sessions.remove(&peer) {
                    s.conn.close(0u32.into(), b"retire");
                }
                self.notice(format!("{label} vous a retiré de ses amis"), true);
                self.save_state();
                self.refresh_people();
            }
            _ => {}
        }
    }

    /// Flux de données entrant : n'est lu que s'il correspond à un transfert accepté.
    fn on_data(&mut self, peer: EndpointId, sid: u64, id: TransferId, offset: u64, mut stream: RecvStream) {
        let ok_session = self.sessions.get(&peer).is_some_and(|s| s.sid == sid);
        let sidecar = self.sidecar(id, false);
        let Some(t) = self.ins.get_mut(&id).filter(|t| {
            ok_session && t.from == peer && t.accepted && !t.writing && !t.pause.on() && t.status == Status::Accepted && t.expect == offset && t.dest.is_some()
        }) else {
            // Données non sollicitées : refusées sans rien écrire
            let _ = stream.stop(1u32.into());
            return;
        };
        t.writing = true;
        t.status = Status::Transferring;
        t.stop.reset();
        let dest = t.dest.clone().unwrap();
        let target = files::Target {
            part: files::part_path(&dest),
            dest,
            sidecar,
            overwrite: t.overwrite,
            folder: t.folder.is_some(),
            counts: t.folder,
            size: t.size,
            manifest_hash: t.manifest_hash,
            manifest_len: t.manifest_len,
        };
        let (progress, stop) = (t.progress.clone(), t.stop.clone());
        let ev = self.net_ev();
        spawn_guarded(files::receive(stream, target, offset, progress, stop), move |result| ev(NetEv::InEnded { id, result }));
        let label = self.friend_label(&peer);
        self.set_status(id, Status::Transferring, format!("Réception depuis {label}"));
    }

    fn on_out_ended(&mut self, id: TransferId, result: Result<SendEnd>) {
        let Some(t) = self.outs.get_mut(&id) else { return };
        t.running = false;
        if t.status.is_final() {
            return;
        }
        let peer = t.to;
        let label = self.friend_label(&peer);
        match result {
            Ok(SendEnd::Sent) if !self.sessions.contains_key(&peer) => {
                if let Some(t) = self.outs.get_mut(&id) {
                    t.status = Status::Interrupted;
                }
                self.set_status(id, Status::Interrupted, format!("Envoyé : confirmation attendue quand {label} sera en ligne"));
            }
            Ok(SendEnd::Sent) => self.set_status(id, Status::Transferring, format!("Envoyé : {label} termine l'enregistrement")),
            Ok(SendEnd::Stopped) => {
                let Some(t) = self.outs.get_mut(&id) else { return };
                let p = t.pause;
                if p.on() {
                    t.status = Status::Paused;
                    let text = self.pause_text(p, &peer);
                    self.set_status(id, Status::Paused, text);
                } else {
                    t.status = Status::Interrupted;
                    let offer = t.offer(id, true);
                    if self.send_to(&peer, offer) {
                        self.set_status(id, Status::Interrupted, format!("Reprise : en attente de {label}"));
                    } else {
                        self.set_status(id, Status::Interrupted, format!("Interrompu : reprendra quand {label} sera en ligne"));
                    }
                }
            }
            Err(e) => {
                if let Some(t) = self.outs.get_mut(&id) {
                    t.status = Status::Failed;
                }
                let _ = std::fs::remove_file(self.sidecar(id, true));
                self.send_to(&peer, Msg::Failed { id, reason: files::truncate_bytes(&e.to_string(), 280) });
                self.notice(format!("Envoi à {label} échoué : {e}"), true);
                self.set_status(id, Status::Failed, format!("Échec : {e}"));
            }
        }
        self.sync_pause_view(id);
        self.save_state();
    }

    fn on_in_ended(&mut self, id: TransferId, result: Result<RecvEnd>) {
        let Some(t) = self.ins.get_mut(&id) else { return };
        t.writing = false;
        let (peer, status, pause) = (t.from, t.status, t.pause);
        let label = self.friend_label(&peer);
        match result {
            // Annulé pendant l'écriture : le ménage se fait maintenant
            _ if status.is_final() => {
                if status != Status::Done {
                    self.discard_in(id);
                }
            }
            Ok(RecvEnd::Done(path)) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.status = Status::Done;
                    t.dest = Some(path.clone());
                }
                self.send_to(&peer, Msg::Done { id });
                self.set_view(id, |v| v.path = Some(path.clone()));
                self.set_status(id, Status::Done, format!("Reçu de {label} et vérifié"));
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.notice(format!("« {name} » reçu de {label}"), false);
                self.model(|m| m.just_received.push(path));
            }
            Ok(RecvEnd::Interrupted) if pause.on() => {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.status = Status::Paused;
                }
                let text = self.pause_text(pause, &peer);
                self.set_status(id, Status::Paused, text);
            }
            Ok(RecvEnd::Interrupted) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.status = Status::Interrupted;
                }
                if self.sessions.contains_key(&peer) && status == Status::Paused {
                    // La pause a été levée pendant l'arrêt : on redemande la suite tout de suite
                    self.request_data(id, format!("Reprise : {label} reprend l'envoi"));
                } else {
                    self.set_status(id, Status::Interrupted, format!("Interrompu : reprendra automatiquement avec {label}"));
                }
            }
            Ok(RecvEnd::Cancelled) => self.discard_in(id),
            // Disque plein : on garde ce qui est reçu et on met en pause ; il suffira de
            // libérer de la place puis de cliquer « Reprendre »
            Err(e) if files::is_disk_full(&e) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.pause.me = true;
                    t.status = Status::Paused;
                }
                self.send_to(&peer, Msg::Pause { id, paused: true });
                self.notice(format!("Disque plein : réception depuis {label} mise en pause. Libérez de la place puis cliquez sur Reprendre."), true);
                self.set_status(id, Status::Paused, "Disque plein : libérez de la place puis cliquez sur Reprendre");
            }
            Err(e) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.status = Status::Failed;
                }
                self.discard_in(id);
                let reason = files::truncate_bytes(&e.to_string(), 280);
                self.send_to(&peer, Msg::Failed { id, reason });
                self.notice(format!("Réception depuis {label} échouée : {e}"), true);
                self.set_status(id, Status::Failed, format!("Échec : {e}"));
            }
        }
        self.sync_pause_view(id);
        self.save_state();
    }

    // -------------------------------------------------------------- Événements

    fn on_event(&mut self, e: Ev) {
        match e {
            Ev::Derived { kind, result } => self.on_derived(kind, result),
            Ev::Scanned { gen, id, to, path, result } => {
                if gen == self.gen && self.me.is_some() {
                    self.on_scanned(id, to, path, result);
                }
            }
            Ev::Net { gen, ev } => {
                if gen != self.gen || self.me.is_none() {
                    // Événement d'une session fermée : on libère ce qu'il contient
                    if let NetEv::Bound(Ok(ep)) = ev {
                        tokio::spawn(async move { ep.close().await });
                    }
                    return;
                }
                match ev {
                    NetEv::Bound(r) => self.on_bound(r),
                    NetEv::Inbound { conn, send, recv, first } => self.on_inbound(conn, send, recv, first),
                    NetEv::Dialed { peer, result } => self.on_dialed(peer, result),
                    NetEv::PeerMsg { peer, sid, msg } => self.on_peer_msg(peer, sid, msg),
                    NetEv::PeerGone { peer, sid } => self.on_peer_gone(peer, sid),
                    NetEv::Data { peer, sid, id, offset, stream } => self.on_data(peer, sid, id, offset, stream),
                    NetEv::OutEnded { id, result } => self.on_out_ended(id, result),
                    NetEv::InEnded { id, result } => self.on_in_ended(id, result),
                    NetEv::InviteAddr { token, expires, addr } => {
                        let Some(me) = self.me.as_ref() else { return };
                        // Liens désactivés pendant la préparation : celui-ci ne doit pas s'afficher
                        if !self.state.invites.iter().any(|i| i.token == hex::encode(token)) {
                            return;
                        }
                        let link = FriendLink { id: *me.id.as_bytes(), name: me.name.clone(), token, addr };
                        match link.encode() {
                            Ok(l) => {
                                self.shown_invite = Some(hex::encode(token));
                                self.model(|m| m.invite = Some((l, expires)))
                            }
                            Err(e) => self.notice(format!("Lien impossible à créer : {e}"), true),
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn new_view(id: TransferId, dir: Dir, peer: &str, name: &str, size: u64, progress: Arc<AtomicU64>, status: Status, text: String) -> TransferView {
    TransferView {
        id,
        dir,
        peer: peer.to_string(),
        name: name.to_string(),
        size,
        progress,
        status,
        text,
        stop_stage: 0,
        path: None,
        started: None,
        elapsed: None,
        start_bytes: 0,
        folder: None,
        paused_me: false,
        can_pause: false,
    }
}

pub fn fmt_size(n: u64) -> String {
    let lang = i18n::current();
    let units = if lang == Lang::Fr { ["o", "Ko", "Mo", "Go", "To"] } else { ["B", "KB", "MB", "GB", "TB"] };
    // Virgule décimale en français et en espagnol
    let comma = matches!(lang, Lang::Fr | Lang::Es);
    let mut v = n as f64;
    let mut i = 0;
    // (Arrondi compris : 1 048 575 octets font « 1,0 Mo », pas « 1024 Ko »)
    while (v >= 1024.0 || (i > 0 && v >= 1023.5)) && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} {}", units[0])
    } else if v < 9.95 {
        let t = format!("{v:.1} {}", units[i]);
        if comma {
            t.replace('.', ",")
        } else {
            t
        }
    } else {
        format!("{v:.0} {}", units[i])
    }
}

pub fn fmt_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return String::new();
    }
    let s = secs.round() as u64;
    let (sec, min, hour, day) = match i18n::current() {
        Lang::Fr => ("s", "min", "h", "j"),
        Lang::En | Lang::Es => ("s", "min", "h", "d"),
        Lang::Zh => ("秒", "分", "小时", "天"),
    };
    if s < 60 {
        format!("{s} {sec}")
    } else if s < 3600 {
        format!("{} {min} {} {sec}", s / 60, s % 60)
    } else if s < 48 * 3600 {
        format!("{} {hour} {} {min}", s / 3600, (s % 3600) / 60)
    } else {
        // « 71 h 59 min » se lit mal : en jours
        format!("{} {day} {} {hour}", s / 86_400, (s % 86_400) / 3600)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailles_et_durees() {
        assert_eq!(fmt_size(512), "512 o");
        assert_eq!(fmt_size(1536), "1,5 Ko");
        assert_eq!(fmt_size(1_048_575), "1,0 Mo");
        assert_eq!(fmt_size(10_000), "9,8 Ko");
        assert_eq!(fmt_size(10_200), "10 Ko");
        assert_eq!(fmt_size(5 * 1024 * 1024 * 1024), "5,0 Go");
        assert_eq!(fmt_duration(65.0), "1 min 5 s");
        assert_eq!(fmt_duration(3.0 * 3600.0), "3 h 0 min");
        assert_eq!(fmt_duration(72.0 * 3600.0 - 60.0), "2 j 23 h");
    }

    #[test]
    fn tailles_limites() {
        assert_eq!(fmt_size(0), "0 o");
        assert_eq!(fmt_size(1023), "1023 o");
        assert_eq!(fmt_size(1024), "1,0 Ko");
        assert_eq!(fmt_size(1024 * 1024 * 1024 * 1024), "1,0 To");
        assert_eq!(fmt_size(u64::MAX), "16777216 To", "pas d'unité au-delà du To");
        assert!(!fmt_size(999_999_999).contains('.'), "virgule en français");
    }

    #[test]
    fn durees_limites() {
        assert_eq!(fmt_duration(0.0), "0 s");
        assert_eq!(fmt_duration(59.4), "59 s");
        assert_eq!(fmt_duration(59.6), "1 min 0 s");
        assert_eq!(fmt_duration(3599.0), "59 min 59 s");
        assert_eq!(fmt_duration(48.0 * 3600.0 - 1.0), "47 h 59 min");
        assert_eq!(fmt_duration(48.0 * 3600.0), "2 j 0 h");
        assert_eq!(fmt_duration(-1.0), "");
        assert_eq!(fmt_duration(f64::NAN), "");
        assert_eq!(fmt_duration(f64::INFINITY), "");
    }

    #[test]
    fn etats_des_transferts() {
        let all = [
            Status::Waiting,
            Status::Incoming,
            Status::Accepted,
            Status::Transferring,
            Status::Interrupted,
            Status::Paused,
            Status::Done,
            Status::Declined,
            Status::Cancelled,
            Status::Failed,
        ];
        let finals: Vec<Status> = all.iter().copied().filter(|s| s.is_final()).collect();
        assert_eq!(finals, [Status::Done, Status::Declined, Status::Cancelled, Status::Failed]);
        assert_eq!(all.map(|s| s.stage()), [1, 1, 2, 3, 3, 3, 4, 0, 0, 0]);
    }

    #[test]
    fn noms_de_compte() {
        assert!(valid_name("Lucas"));
        assert!(valid_name("Jean Pierre"));
        assert!(valid_name("中文"));
        assert!(valid_name(&"a".repeat(32)));
        assert!(!valid_name("a"), "trop court");
        assert!(!valid_name(&"a".repeat(33)), "trop long");
        assert!(!valid_name(" Lucas"), "espace autour");
        assert!(!valid_name("Jean  Pierre"), "espaces en trop");
        assert!(!valid_name("bo\u{202E}b"), "caractère invisible");
        assert!(!valid_name(""));
    }

    #[test]
    fn noms_rendus_uniques() {
        let id = iroh::SecretKey::generate().public();
        let fp = "ABCDEFGHJKLMNPQR";
        let mut taken = HashMap::new();
        assert_eq!(unique_label(&taken, "Bob", fp), "Bob");
        taken.insert("Bob".to_string(), id);
        assert_eq!(unique_label(&taken, "Bob", fp), "Bob (ABCD)");
        taken.insert("Bob (ABCD)".to_string(), id);
        assert_eq!(unique_label(&taken, "Bob", fp), "Bob (ABCDEFGH)");
        for n in ["Bob (ABCDEFGH)", "Bob (ABCDEFGHJKLM)", "Bob (ABCDEFGHJKLMNPQR)"] {
            taken.insert(n.to_string(), id);
        }
        let last = unique_label(&taken, "Bob", fp);
        assert!(!taken.contains_key(&last), "{last}");
        // Empreinte courte : pas de panique
        assert_eq!(unique_label(&HashMap::from([("A".to_string(), id)]), "A", "XY"), "A (XY)");
    }

    #[test]
    fn texte_d_une_panique() {
        let p = std::panic::catch_unwind(|| panic!("boum")).unwrap_err();
        assert_eq!(panic_text(&*p), "boum");
        let p = std::panic::catch_unwind(|| panic!("{} {}", "boum", 2)).unwrap_err();
        assert_eq!(panic_text(&*p), "boum 2");
        let p = std::panic::catch_unwind(|| std::panic::panic_any(42u8)).unwrap_err();
        assert_eq!(panic_text(&*p), "erreur interne");
    }

    #[test]
    fn vue_d_un_nouveau_transfert() {
        let v = new_view(7, Dir::In, "bob", "a.txt", 10, Arc::default(), Status::Incoming, "texte".into());
        assert_eq!((v.id, v.dir, v.peer.as_str(), v.name.as_str(), v.size, v.status), (7, Dir::In, "bob", "a.txt", 10, Status::Incoming));
        assert!(v.path.is_none() && v.started.is_none() && v.folder.is_none() && !v.paused_me && !v.can_pause);
        assert_eq!(v.progress.load(Ordering::Relaxed), 0);
    }
}
