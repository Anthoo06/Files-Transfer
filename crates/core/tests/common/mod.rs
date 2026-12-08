//! Outils communs aux tests : plusieurs applications sur ce PC, reliées en direct.
#![allow(dead_code)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use blake2::{Blake2s256, Digest};
use tf_core::{Cmd, ConnState, Core, Model, Settings};

pub fn temp_dir(tag: &str) -> PathBuf {
    let r: u64 = rand::random();
    let d = std::env::temp_dir().join(format!("tf-test-{tag}-{r:x}"));
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn config_dir(root: &Path, name: &str) -> PathBuf {
    root.join(name).join("config")
}

pub fn recus(root: &Path, name: &str) -> PathBuf {
    root.join(name).join("recus")
}

/// Application de test : réseau local seulement (ni relais ni annuaire).
pub fn client(root: &Path, name: &str) -> Core {
    let cfg = config_dir(root, name);
    if !cfg.join("parametres.json").exists() {
        let s = Settings { local_only: true, download_dir: recus(root, name), ..Settings::default() };
        s.save(&cfg).unwrap();
    }
    Core::start(cfg, Arc::new(|| {}))
}

pub fn wait(core: &Core, what: &str, secs: u64, f: impl Fn(&Model) -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        {
            let m = core.model.lock().unwrap();
            if f(&m) {
                return;
            }
            if Instant::now() > end {
                panic!(
                    "délai dépassé : {what}\nconn={:?} erreur={:?} notices={:?} transferts={:?}",
                    m.conn,
                    m.auth_error,
                    m.notices.iter().map(|n| &n.text).collect::<Vec<_>>(),
                    m.transfers.iter().map(|t| (t.status, &t.text)).collect::<Vec<_>>()
                );
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn pass(name: &str) -> String {
    format!("motdepasse-{name}")
}

pub fn register(c: &Core, name: &str) {
    c.send(Cmd::Register { user: name.into(), pass: pass(name), remember: false });
    wait(c, "inscription", 30, |m| m.me.is_some() && m.conn == ConnState::Connected);
}

pub fn login(c: &Core, name: &str) {
    c.send(Cmd::Login { user: name.into(), pass: pass(name), remember: false });
    wait(c, "connexion", 30, |m| m.me.is_some() && m.conn == ConnState::Connected);
}

pub fn has_notice(m: &Model, error: bool, text: &str) -> bool {
    m.notices.iter().any(|n| n.error == error && n.text.contains(text))
}

/// Lien d'ami tout neuf de `c`.
pub fn new_link(c: &Core) -> String {
    c.model.lock().unwrap().invite = None;
    c.send(Cmd::CreateInvite);
    wait(c, "lien créé", 10, |m| m.invite.is_some());
    c.model.lock().unwrap().invite.clone().unwrap().0
}

/// `b` colle le lien de `a`, `a` accepte : amis et connectés.
pub fn befriend(a: &Core, a_name: &str, b: &Core, b_name: &str) {
    let link = new_link(a);
    b.send(Cmd::AddFriend(link));
    wait(a, "demande reçue", 20, |m| m.requests_in.iter().any(|r| r.name == b_name));
    a.send(Cmd::RespondRequest { user: b_name.into(), accept: true });
    wait(b, "ami en ligne", 30, |m| m.friends.iter().any(|f| f.name == a_name && f.online));
    wait(a, "ami en ligne", 30, |m| m.friends.iter().any(|f| f.name == b_name && f.online));
}

pub fn make_file(path: &Path, size: u64) {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let block: Vec<u8> = (0..1024 * 1024u32).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect();
    let mut left = size;
    let mut n = 0u8;
    while left > 0 {
        let k = left.min(block.len() as u64) as usize;
        let mut b = block[..k].to_vec();
        b[0] = n;
        n = n.wrapping_add(1);
        f.write_all(&b).unwrap();
        left -= k as u64;
    }
}

pub fn hash_file(p: &Path) -> Vec<u8> {
    let mut f = std::fs::File::open(p).unwrap();
    let mut h = Blake2s256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    h.finalize().to_vec()
}

/// Fichiers présents dans un dossier (récursif), noms uniquement.
pub fn list_files(dir: &Path) -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                v.extend(list_files(&e.path()));
            } else {
                v.push(e.file_name().to_string_lossy().to_string());
            }
        }
    }
    v
}

pub fn shutdown(cores: &[&Core]) {
    for c in cores {
        c.shutdown();
    }
}
