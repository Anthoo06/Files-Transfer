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
pub mod net;
pub mod store;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
pub use store::{Settings, Theme};
use store::{Account, Friend, Invite, RequestIn, RequestOut, SavedIn, SavedOut, SavedSession, State};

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

#[derive(Clone, Debug)]
pub struct FriendView {
    /// Identifiant stable (clé de l'appareil) : c'est lui qu'il faut donner aux commandes,
    /// le nom affiché pouvant changer
    pub id: String,
    pub name: String,
    pub online: bool,
    pub status: KeyStatus,
    pub safety: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug)]
pub struct RequestView {
    pub id: String,
    pub name: String,
    pub fingerprint: String,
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
            Status::Transferring | Status::Interrupted => 3,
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
    /// Demandes envoyées : (nom, arrivée chez l'ami)
    pub requests_out: Vec<(String, bool)>,
    pub transfers: Vec<TransferView>,
    /// Lien d'ami et date d'expiration (secondes depuis 1970)
    pub invite: Option<(String, u64)>,
    pub notices: Vec<Notice>,
    pub settings: Settings,
    /// Une demande est arrivée : l'interface attire l'attention
    pub attention: bool,
    /// Fichiers tout juste reçus (pour « ouvrir le dossier »)
    pub just_received: Vec<PathBuf>,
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
    CreateInvite,
    RevokeInvites,
    Send { to: String, paths: Vec<PathBuf> },
    /// `dest` : chemin choisi par l'utilisateur, sinon dossier par défaut
    Accept { id: TransferId, dest: Option<PathBuf> },
    Decline(TransferId),
    Cancel(TransferId),
    ClearFinished,
    SaveSettings(Settings),
    Shutdown,
}

#[derive(Clone)]
pub struct Core {
    tx: mpsc::UnboundedSender<Cmd>,
    pub model: Arc<Mutex<Model>>,
    /// Signalé quand le cœur s'est arrêté proprement (état enregistré)
    stopped: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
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
            just_received: vec![],
        }));
        let (tx, rx) = mpsc::unbounded_channel();
        let m = model.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("transfert-reseau".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("runtime");
                rt.block_on(Actor::new(config_dir, settings, account, m, repaint).run(rx));
                rt.shutdown_timeout(Duration::from_secs(2));
                let _ = done_tx.send(());
            })
            .expect("thread réseau");
        Core { tx, model, stopped: Arc::new(Mutex::new(done_rx)) }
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

struct OutT {
    to: EndpointId,
    path: PathBuf,
    name: String,
    size: u64,
    mtime: u64,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    status: Status,
    running: bool,
}

struct InT {
    from: EndpointId,
    name: String,
    size: u64,
    status: Status,
    /// L'utilisateur a accepté : les reprises sont automatiques
    accepted: bool,
    dest: Option<PathBuf>,
    /// Chemin choisi par l'utilisateur (il a déjà confirmé le remplacement)
    overwrite: bool,
    /// Position annoncée dans notre `Accept` : seul un flux qui commence là est lu
    expect: u64,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    writing: bool,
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
        f(&mut self.model.lock().unwrap())
    }

    fn notice(&self, text: impl Into<String>, error: bool) {
        let text = text.into();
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
            .map(|(id, t)| SavedOut { id: *id, to: id_hex(&t.to), path: t.path.clone(), name: t.name.clone(), size: t.size, mtime: t.mtime })
            .collect();
        self.state.ins = self
            .ins
            .iter()
            .filter(|(_, t)| t.accepted && !t.status.is_final())
            .filter_map(|(id, t)| Some(SavedIn { id: *id, from: id_hex(&t.from), name: t.name.clone(), size: t.size, dest: t.dest.clone()?, overwrite: t.overwrite }))
            .collect();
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
    fn refresh_people(&mut self) {
        let Some(me) = self.me.as_ref() else { return };
        let mine = *me.id.as_bytes();
        let mut labels = HashMap::new();
        let mut friends = Vec::new();
        for f in &self.state.friends {
            let Ok(id) = parse_id(&f.id) else { continue };
            let fp = crypto::fingerprint(id.as_bytes());
            let label = unique_label(&labels, &f.name, &fp);
            labels.insert(label.clone(), id);
            friends.push(FriendView {
                id: f.id.clone(),
                name: label,
                online: self.sessions.contains_key(&id),
                status: if f.verified { KeyStatus::Verified } else { KeyStatus::Trusted },
                safety: crypto::safety_number(&mine, id.as_bytes()),
                fingerprint: crypto::group(&fp, 4, '-'),
            });
        }
        friends.sort_by(|a, b| b.online.cmp(&a.online).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        let mut rlabels: HashMap<String, EndpointId> = HashMap::new();
        let mut requests = Vec::new();
        for r in &self.state.requests_in {
            let Ok(id) = parse_id(&r.id) else { continue };
            let fp = crypto::fingerprint(id.as_bytes());
            let mut taken = labels.clone();
            taken.extend(rlabels.iter().map(|(k, v)| (k.clone(), *v)));
            let label = unique_label(&taken, &r.name, &fp);
            rlabels.insert(label.clone(), id);
            requests.push(RequestView { id: r.id.clone(), name: label, fingerprint: crypto::group(&fp, 4, '-') });
        }
        let outs: Vec<(String, bool)> = self.state.requests_out.iter().map(|r| (r.name.clone(), r.delivered)).collect();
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
        self.set_view(id, |v| {
            if status.is_final() && status != Status::Done {
                v.stop_stage = v.status.stage();
            }
            if status == Status::Transferring && v.started.is_none() {
                v.started = Some(Instant::now());
                v.start_bytes = v.progress.load(Ordering::Relaxed);
            }
            if status.is_final() {
                if let Some(s) = v.started {
                    v.elapsed = Some(s.elapsed());
                }
            }
            v.status = status;
            v.text = text;
        });
    }

    fn send_to(&self, peer: &EndpointId, m: Msg) -> bool {
        match self.sessions.get(peer) {
            Some(s) => s.tx.send(m).is_ok(),
            None => false,
        }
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
            (AuthKind::Login { remember }, Derived::Opened(name, secret)) => self.open_session(name, secret, Some(remember)),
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
        self.model(|m| {
            m.me = Some(Me { name: name.clone(), fingerprint: crypto::group(&fp, 4, '-'), public: *id.as_bytes() });
            m.conn = ConnState::Connecting;
            m.auth_error = None;
            m.busy = false;
            m.transfers.clear();
        });
        self.refresh_people();
        self.load_transfers();
        let local = self.settings.local_only;
        let port = self.state.port;
        let ev = self.net_ev();
        tokio::spawn(async move { ev(NetEv::Bound(net::bind(secret, local, port).await)) });
    }

    fn load_transfers(&mut self) {
        for o in std::mem::take(&mut self.state.outs) {
            let Ok(to) = parse_id(&o.to) else { continue };
            if !self.is_friend(&to) {
                continue;
            }
            let peer = self.friend_label(&to);
            let progress = Arc::new(AtomicU64::new(0));
            self.model(|m| m.transfers.push(new_view(o.id, Dir::Out, &peer, &o.name, o.size, progress.clone(), Status::Waiting, format!("En attente que {peer} soit en ligne"))));
            self.outs.insert(o.id, OutT { to, path: o.path, name: o.name, size: o.size, mtime: o.mtime, progress, cancel: Default::default(), status: Status::Waiting, running: false });
        }
        for i in std::mem::take(&mut self.state.ins) {
            let Ok(from) = parse_id(&i.from) else { continue };
            if !self.is_friend(&from) {
                continue;
            }
            let peer = self.friend_label(&from);
            let done = std::fs::metadata(files::part_path(&i.dest)).map(|m| m.len()).unwrap_or(0);
            let progress = Arc::new(AtomicU64::new(done));
            let mut v = new_view(i.id, Dir::In, &peer, &i.name, i.size, progress.clone(), Status::Interrupted, format!("Reprendra quand {peer} sera en ligne"));
            v.path = Some(i.dest.clone());
            self.model(|m| m.transfers.push(v));
            self.ins.insert(
                i.id,
                InT {
                    from,
                    name: i.name,
                    size: i.size,
                    status: Status::Interrupted,
                    accepted: true,
                    dest: Some(i.dest),
                    overwrite: i.overwrite,
                    expect: done,
                    progress,
                    cancel: Default::default(),
                    writing: false,
                },
            );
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
        for t in self.outs.values() {
            t.cancel.store(true, Ordering::SeqCst);
        }
        for t in self.ins.values() {
            t.cancel.store(true, Ordering::SeqCst);
        }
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
        self.dialing.clear();
        self.retry.clear();
        self.warned.clear();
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
                let user = user.trim().to_string();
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
            Cmd::Cancel(id) => self.cancel(id, true),
            Cmd::ClearFinished => {
                self.outs.retain(|_, t| !t.status.is_final());
                self.ins.retain(|_, t| !t.status.is_final());
                self.model(|m| m.transfers.retain(|t| !t.status.is_final()));
            }
            Cmd::SaveSettings(s) => {
                self.settings = s;
                if let Err(e) = self.settings.save(&self.dir) {
                    self.notice(format!("Paramètres non enregistrés : {e}"), true);
                }
                let st = self.settings.clone();
                self.model(|m| m.settings = st);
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
        self.notice(format!("Demande envoyée à {name} : il doit l'accepter"), false);
        self.tick();
        Ok(())
    }

    fn respond_request(&mut self, who: &str, accept: bool) {
        let Some(id) = self.resolve_request(who) else { return };
        let h = id_hex(&id);
        let Some(pos) = self.state.requests_in.iter().position(|r| r.id == h) else { return };
        let r = self.state.requests_in.remove(pos);
        if accept {
            self.state.friends.push(Friend { id: h, name: r.name.clone(), verified: false, addr: r.addr });
            self.retry.remove(&id);
            self.notice(format!("{} est maintenant votre ami", r.name), false);
        } else if !self.state.blocked.contains(&h) {
            self.state.blocked.push(h);
        }
        self.save_state();
        self.refresh_people();
        self.tick();
    }

    fn remove_friend(&mut self, who: &str) {
        let Some(id) = self.resolve_friend(who) else { return };
        let h = id_hex(&id);
        self.send_to(&id, Msg::Removed);
        self.state.friends.retain(|f| f.id != h);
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
        self.state.invites.push(Invite { token: hex::encode(token), expires });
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

    fn send_files(&mut self, to: &str, paths: Vec<PathBuf>) -> Result<()> {
        let peer = self.resolve_friend(to).ok_or_else(|| anyhow!("Cet ami n'est plus dans votre liste"))?;
        let to = &self.friend_label(&peer);
        for path in paths {
            let meta = std::fs::metadata(&path).map_err(|e| anyhow!("{} : {e}", path.display()))?;
            if !meta.is_file() {
                bail!("« {} » est un dossier : envoyez les fichiers qu'il contient (ou une archive .zip)", path.display());
            }
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "fichier".into());
            let name: String = name.chars().take(200).collect();
            let size = meta.len();
            let id: TransferId = rand::random();
            let progress = Arc::new(AtomicU64::new(0));
            let online = self.sessions.contains_key(&peer);
            let text = if online { format!("En attente que {to} accepte") } else { format!("En attente que {to} soit en ligne") };
            self.model(|m| m.transfers.push(new_view(id, Dir::Out, to, &name, size, progress.clone(), Status::Waiting, text)));
            self.outs.insert(
                id,
                OutT { to: peer, path: path.clone(), name: name.clone(), size, mtime: files::mtime(&path), progress, cancel: Default::default(), status: Status::Waiting, running: false },
            );
            self.send_to(&peer, Msg::Offer { id, name, size, resume: false });
        }
        self.save_state();
        Ok(())
    }

    fn accept(&mut self, id: TransferId, dest: Option<PathBuf>) -> Result<()> {
        let dir = self.settings.download_dir.clone();
        let t = self.ins.get_mut(&id).ok_or_else(|| anyhow!("transfert introuvable"))?;
        if t.status != Status::Incoming {
            return Ok(());
        }
        let overwrite = dest.is_some();
        let dest = match dest {
            Some(p) => p,
            None => {
                std::fs::create_dir_all(&dir).map_err(|e| anyhow!("dossier de réception inaccessible : {e}"))?;
                files::unique_path(&dir, &t.name)
            }
        };
        if let Some(free) = dest.parent().and_then(files::free_space) {
            if free < t.size.saturating_add(64 * 1024 * 1024) {
                bail!("Pas assez de place sur le disque pour « {} » ({} nécessaires, {} libres)", t.name, fmt_size(t.size), fmt_size(free));
            }
        }
        // Nouveau fichier : on part de zéro, et le nom est réservé tout de suite
        files::reserve(&dest).map_err(|e| anyhow!("impossible d'écrire dans le dossier de réception : {e}"))?;
        t.overwrite = overwrite;
        t.dest = Some(dest.clone());
        t.accepted = true;
        t.expect = 0;
        t.status = Status::Accepted;
        let from = t.from;
        let name = self.friend_label(&from);
        self.set_view(id, |v| v.path = Some(dest));
        if self.send_to(&from, Msg::Accept { id, offset: 0 }) {
            self.set_status(id, Status::Accepted, format!("Accepté : {name} commence l'envoi"));
        } else {
            self.set_status(id, Status::Accepted, format!("Accepté : reprendra quand {name} sera en ligne"));
        }
        self.save_state();
        Ok(())
    }

    /// Annule un transfert ; `tell` : prévenir l'ami.
    fn cancel(&mut self, id: TransferId, tell: bool) {
        if let Some(t) = self.outs.get_mut(&id) {
            if t.status.is_final() {
                return;
            }
            t.cancel.store(true, Ordering::SeqCst);
            t.status = Status::Cancelled;
            let to = t.to;
            if tell {
                self.send_to(&to, Msg::Cancel { id });
            }
            self.set_status(id, Status::Cancelled, "Annulé");
        } else if let Some(t) = self.ins.get_mut(&id) {
            if t.status.is_final() {
                return;
            }
            t.cancel.store(true, Ordering::SeqCst);
            t.status = Status::Cancelled;
            let (from, writing, dest) = (t.from, t.writing, t.dest.clone());
            if !writing {
                if let Some(d) = dest {
                    let _ = std::fs::remove_file(files::part_path(&d));
                }
            }
            if tell {
                self.send_to(&from, Msg::Cancel { id });
            }
            self.set_status(id, Status::Cancelled, "Annulé");
        }
        self.save_state();
    }

    // -------------------------------------------------------------- Connexions

    /// Contacte les amis hors ligne et les demandes d'ami en attente.
    fn tick(&mut self) {
        let Some(ep) = self.endpoint.clone() else { return };
        let now = Instant::now();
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
            self.state.friends.push(Friend { id: h, name, verified: true, addr: addr.unwrap_or(r.addr) });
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
                } else if self.state.blocked.contains(&h) {
                    Self::reply_and_close(conn, send, Msg::Declined);
                } else if let Some(r) = self.state.requests_in.iter_mut().find(|r| r.id == h) {
                    r.addr = addr;
                    self.save_state();
                    Self::reply_and_close(conn, send, Msg::Pending);
                } else if self.valid_token(&token) && self.state.requests_in.len() < MAX_REQUESTS_IN {
                    let name = net::clean_name(&name);
                    self.state.requests_in.push(RequestIn { id: h, name: name.clone(), addr });
                    self.save_state();
                    self.refresh_people();
                    self.model(|m| m.attention = true);
                    self.notice(format!("{name} veut devenir votre ami"), false);
                    Self::reply_and_close(conn, send, Msg::Pending);
                } else {
                    Self::reply_and_close(conn, send, Msg::Invalid);
                }
            }
            _ => conn.close(1u32.into(), b"protocole"),
        }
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
                        self.notice(format!("{n} n'est pas joignable pour l'instant : la demande partira dès qu'il sera en ligne"), false);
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
        self.retry.remove(&peer);
        self.warned.remove(&peer);
        self.refresh_people();
        // Propose (à nouveau) les envois en attente
        let offers: Vec<Msg> = self
            .outs
            .iter()
            .filter(|(_, t)| t.to == peer && !t.running && matches!(t.status, Status::Waiting | Status::Interrupted))
            .map(|(id, t)| Msg::Offer { id: *id, name: t.name.clone(), size: t.size, resume: t.status == Status::Interrupted })
            .collect();
        let label = self.friend_label(&peer);
        for o in offers {
            if let Msg::Offer { id, resume, .. } = &o {
                let text = if *resume { format!("Reprise : en attente de {label}") } else { format!("En attente que {label} accepte") };
                self.set_status(*id, if *resume { Status::Interrupted } else { Status::Waiting }, text);
            }
            self.send_to(&peer, o);
        }
        // Réceptions acceptées pas finies : on redemande la suite (et l'ami nous dit
        // si l'envoi a été annulé pendant notre absence)
        let resumes: Vec<TransferId> = self
            .ins
            .iter()
            .filter(|(_, t)| t.from == peer && t.accepted && !t.writing && matches!(t.status, Status::Accepted | Status::Interrupted))
            .map(|(id, _)| *id)
            .collect();
        for id in resumes {
            let Some(t) = self.ins.get_mut(&id) else { continue };
            let offset = t.dest.as_ref().and_then(|d| std::fs::metadata(files::part_path(d)).ok()).map(|m| m.len()).unwrap_or(0).min(t.size);
            t.expect = offset;
            t.status = Status::Accepted;
            t.progress.store(offset, Ordering::Relaxed);
            self.send_to(&peer, Msg::Accept { id, offset });
            self.set_status(id, Status::Accepted, format!("Reprise : {label} reprend l'envoi"));
        }
    }

    fn on_peer_gone(&mut self, peer: EndpointId, sid: u64) {
        if self.sessions.get(&peer).is_none_or(|s| s.sid != sid) {
            return;
        }
        self.sessions.remove(&peer);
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
    }

    fn on_peer_msg(&mut self, peer: EndpointId, sid: u64, msg: Msg) {
        if self.sessions.get(&peer).is_none_or(|s| s.sid != sid) {
            return;
        }
        let label = self.friend_label(&peer);
        match msg {
            Msg::Offer { id, name, size, .. } => {
                if self.outs.contains_key(&id) {
                    return;
                }
                if let Some(t) = self.ins.get_mut(&id) {
                    if t.from != peer {
                        return;
                    }
                    if t.status == Status::Done {
                        self.send_to(&peer, Msg::Done { id });
                    } else if t.status == Status::Declined {
                        // Notre refus s'était perdu (coupure) : on le redit
                        self.send_to(&peer, Msg::Decline { id });
                    } else if t.status.is_final() {
                        self.send_to(&peer, Msg::Cancel { id });
                    } else if t.accepted && !t.writing && !t.status.is_final() {
                        // Reprise automatique là où on s'était arrêté
                        let offset = t.dest.as_ref().and_then(|d| std::fs::metadata(files::part_path(d)).ok()).map(|m| m.len()).unwrap_or(0).min(t.size);
                        t.expect = offset;
                        t.status = Status::Accepted;
                        t.progress.store(offset, Ordering::Relaxed);
                        self.send_to(&peer, Msg::Accept { id, offset });
                        self.set_status(id, Status::Accepted, format!("Reprise : {label} reprend l'envoi"));
                    }
                    return;
                }
                // Un ami ne peut pas noyer l'écran sous les propositions
                if self.ins.values().filter(|t| t.from == peer && t.status == Status::Incoming).count() >= MAX_INCOMING_PER_PEER {
                    self.send_to(&peer, Msg::Decline { id });
                    return;
                }
                let name = files::sanitize_name(&name);
                let progress = Arc::new(AtomicU64::new(0));
                self.model(|m| {
                    m.transfers.push(new_view(id, Dir::In, &label, &name, size, progress.clone(), Status::Incoming, format!("{label} veut vous envoyer ce fichier")));
                    m.attention = true;
                });
                self.notice(format!("{label} veut vous envoyer « {name} » ({})", fmt_size(size)), false);
                self.ins.insert(
                    id,
                    InT {
                        from: peer,
                        name,
                        size,
                        status: Status::Incoming,
                        accepted: false,
                        dest: None,
                        overwrite: false,
                        expect: 0,
                        progress,
                        cancel: Default::default(),
                        writing: false,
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
                if t.running || !matches!(t.status, Status::Waiting | Status::Interrupted) {
                    return;
                }
                if offset > t.size {
                    t.status = Status::Failed;
                    self.send_to(&peer, Msg::Cancel { id });
                    self.set_status(id, Status::Failed, "Position de reprise invalide");
                    self.save_state();
                    return;
                }
                t.running = true;
                t.status = Status::Transferring;
                t.cancel.store(false, Ordering::SeqCst);
                let (path, size, mtime, progress, cancel) = (t.path.clone(), t.size, t.mtime, t.progress.clone(), t.cancel.clone());
                let ev = self.net_ev();
                tokio::spawn(async move {
                    let result = files::send_file(conn, id, path, offset, size, mtime, progress, cancel).await;
                    ev(NetEv::OutEnded { id, result });
                });
                self.set_status(id, Status::Transferring, format!("Envoi à {label}"));
            }
            Msg::Decline { id } => {
                if let Some(t) = self.outs.get_mut(&id) {
                    if t.to == peer && !t.status.is_final() {
                        t.status = Status::Declined;
                        self.set_status(id, Status::Declined, format!("{label} a refusé"));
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
                        self.set_status(id, Status::Done, format!("Reçu par {label}"));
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
        let Some(t) = self.ins.get_mut(&id).filter(|t| {
            ok_session && t.from == peer && t.accepted && !t.writing && t.status == Status::Accepted && t.expect == offset && t.dest.is_some()
        }) else {
            // Données non sollicitées : refusées sans rien écrire
            let _ = stream.stop(1u32.into());
            return;
        };
        t.writing = true;
        t.status = Status::Transferring;
        t.cancel.store(false, Ordering::SeqCst);
        let dest = t.dest.clone().unwrap();
        let (size, overwrite, progress, cancel) = (t.size, t.overwrite, t.progress.clone(), t.cancel.clone());
        let part = files::part_path(&dest);
        let ev = self.net_ev();
        tokio::spawn(async move {
            let result = files::recv_file(stream, part, dest, overwrite, offset, size, progress, cancel).await;
            ev(NetEv::InEnded { id, result });
        });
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
                if let Some(t) = self.outs.get_mut(&id) {
                    t.status = Status::Interrupted;
                }
                if self.sessions.contains_key(&peer) {
                    let (name, size) = self.outs.get(&id).map(|t| (t.name.clone(), t.size)).unwrap();
                    self.send_to(&peer, Msg::Offer { id, name, size, resume: true });
                    self.set_status(id, Status::Interrupted, format!("Reprise : en attente de {label}"));
                } else {
                    self.set_status(id, Status::Interrupted, format!("Interrompu : reprendra quand {label} sera en ligne"));
                }
            }
            Err(e) => {
                if let Some(t) = self.outs.get_mut(&id) {
                    t.status = Status::Failed;
                }
                self.send_to(&peer, Msg::Cancel { id });
                self.set_status(id, Status::Failed, format!("Échec : {e}"));
            }
        }
        self.save_state();
    }

    fn on_in_ended(&mut self, id: TransferId, result: Result<RecvEnd>) {
        let Some(t) = self.ins.get_mut(&id) else { return };
        t.writing = false;
        let peer = t.from;
        let dest = t.dest.clone();
        let label = self.friend_label(&peer);
        match result {
            Ok(RecvEnd::Done(path)) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.status = Status::Done;
                    t.dest = Some(path.clone());
                }
                self.send_to(&peer, Msg::Done { id });
                self.set_view(id, |v| v.path = Some(path.clone()));
                self.set_status(id, Status::Done, format!("Reçu de {label}"));
                let _ = dest;
                {
                    let d = path;
                    let name = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    self.notice(format!("« {name} » reçu de {label}"), false);
                    self.model(|m| m.just_received.push(d));
                }
            }
            Ok(RecvEnd::Interrupted) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    if !t.status.is_final() {
                        t.status = Status::Interrupted;
                        self.set_status(id, Status::Interrupted, format!("Interrompu : reprendra automatiquement avec {label}"));
                    }
                }
            }
            Ok(RecvEnd::Cancelled) => {
                if let Some(d) = dest {
                    let _ = std::fs::remove_file(files::part_path(&d));
                }
            }
            Err(e) => {
                if let Some(t) = self.ins.get_mut(&id) {
                    t.status = Status::Failed;
                }
                if let Some(d) = dest {
                    let _ = std::fs::remove_file(files::part_path(&d));
                }
                self.send_to(&peer, Msg::Cancel { id });
                self.set_status(id, Status::Failed, format!("Échec : {e}"));
            }
        }
        self.save_state();
    }

    // -------------------------------------------------------------- Événements

    fn on_event(&mut self, e: Ev) {
        match e {
            Ev::Derived { kind, result } => self.on_derived(kind, result),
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
                        let link = FriendLink { id: *me.id.as_bytes(), name: me.name.clone(), token, addr };
                        match link.encode() {
                            Ok(l) => self.model(|m| m.invite = Some((l, expires))),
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
    }
}

pub fn fmt_size(n: u64) -> String {
    let units = ["o", "Ko", "Mo", "Go", "To"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} o")
    } else if v < 10.0 {
        format!("{v:.1} {}", units[i])
    } else {
        format!("{v:.0} {}", units[i])
    }
}

pub fn fmt_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return String::new();
    }
    let s = secs.round() as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}
