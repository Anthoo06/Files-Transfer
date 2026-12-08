//! Dossiers complets (structure identique), vérification de bout en bout,
//! pause et reprise.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use common::*;
use tf_core::{Cmd, Dir, Status};

/// Contenu d'une arborescence : chemin relatif → (dossier ?, empreinte, date de modification).
fn tree(root: &Path) -> BTreeMap<String, (bool, Vec<u8>, SystemTime)> {
    let mut out = BTreeMap::new();
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, (bool, Vec<u8>, SystemTime)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().to_string();
            let md = std::fs::metadata(&p).unwrap();
            if md.is_dir() {
                out.insert(rel, (true, vec![], md.modified().unwrap()));
                walk(base, &p, out);
            } else {
                out.insert(rel, (false, hash_file(&p), md.modified().unwrap()));
            }
        }
    }
    walk(root, root, &mut out);
    out
}

fn set_mtime(p: &Path, secs_ago: u64) {
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(secs_ago)).unwrap();
}

/// Un dossier varié : sous-dossiers, dossier vide, fichier vide, noms accentués, gros fichier.
fn make_folder(root: &Path) -> PathBuf {
    let d = root.join("Vacances été");
    std::fs::create_dir_all(d.join("Photos").join("Jour 1")).unwrap();
    std::fs::create_dir_all(d.join("Photos").join("Jour 2")).unwrap();
    std::fs::create_dir_all(d.join("Vide").join("Encore plus vide")).unwrap();
    std::fs::create_dir_all(d.join("Docs")).unwrap();
    make_file(&d.join("Photos").join("Jour 1").join("plage.jpg"), 2 * 1024 * 1024 + 7);
    make_file(&d.join("Photos").join("Jour 1").join("coucher de soleil.jpg"), 900_000);
    make_file(&d.join("Photos").join("Jour 2").join("randonnée.png"), 3_000_001);
    make_file(&d.join("Docs").join("billets.pdf"), 123_456);
    std::fs::write(d.join("Docs").join("vide.txt"), b"").unwrap();
    std::fs::write(d.join("lisez-moi.txt"), "Bonnes vacances !".as_bytes()).unwrap();
    make_file(&d.join("vidéo.mp4"), 12 * 1024 * 1024 + 3);
    for (i, f) in ["lisez-moi.txt", "vidéo.mp4"].iter().enumerate() {
        set_mtime(&d.join(f), 86_400 * (i as u64 + 3));
    }
    set_mtime(&d.join("Photos").join("Jour 1").join("plage.jpg"), 86_400 * 400);
    // Fichier en lecture seule et fichier caché
    let ro = d.join("Docs").join("contrat signé.pdf");
    make_file(&ro, 50_000);
    let mut perm = std::fs::metadata(&ro).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(&ro, perm).unwrap();
    std::fs::write(d.join(".cache"), b"cache").unwrap();
    std::process::Command::new("attrib").arg("+h").arg(d.join(".cache")).status().unwrap();
    d
}

#[cfg(windows)]
fn attrs(p: &Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    std::fs::metadata(p).unwrap().file_attributes() & 0x3
}

fn accept_incoming(c: &tf_core::Core) -> u64 {
    wait(c, "proposition", 30, |m| m.transfers.iter().any(|t| t.dir == Dir::In && t.status == Status::Incoming));
    let id = c.model.lock().unwrap().transfers.iter().find(|t| t.status == Status::Incoming).unwrap().id;
    c.send(Cmd::Accept { id, dest: None });
    id
}

fn status(c: &tf_core::Core, id: u64) -> Status {
    c.model.lock().unwrap().transfers.iter().find(|t| t.id == id).map(|t| t.status).unwrap()
}

fn progress(c: &tf_core::Core, id: u64) -> u64 {
    c.model.lock().unwrap().transfers.iter().find(|t| t.id == id).map(|t| t.progress.load(Ordering::Relaxed)).unwrap()
}

#[test]
fn dossier_identique() {
    let root = temp_dir("dossier");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let src = make_folder(&root);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    let id = accept_incoming(&bob);
    {
        let m = bob.model.lock().unwrap();
        let t = m.transfers.iter().find(|t| t.id == id).unwrap();
        assert_eq!(t.folder, Some((9, 6)), "9 fichiers et 6 dossiers annoncés");
        assert_eq!(t.name, "Vacances été");
    }
    wait(&bob, "dossier reçu", 60, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    wait(&alice, "confirmé", 20, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    let dest = bob.model.lock().unwrap().transfers.iter().find(|t| t.id == id).unwrap().path.clone().unwrap();
    assert_eq!(dest.file_name().unwrap(), "Vacances été");

    // Même arborescence, même contenu, mêmes dates de modification des fichiers
    let (a, b) = (tree(&src), tree(&dest));
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>(), "structure identique");
    for (k, (dir, h, t)) in &a {
        let (dir2, h2, t2) = &b[k];
        assert_eq!(dir, dir2, "{k}");
        assert_eq!(h, h2, "contenu de {k}");
        if !dir {
            assert_eq!(t, t2, "date de {k}");
        }
    }
    // Historique des deux côtés, gardé sur le disque
    {
        let a = alice.model.lock().unwrap();
        let b = bob.model.lock().unwrap();
        let (ha, hb) = (&a.history[0], &b.history[0]);
        assert!(ha.ok && !ha.incoming && ha.name == "Vacances été" && ha.peer == "bob" && ha.folder == Some((9, 6)), "{ha:?}");
        assert!(hb.ok && hb.incoming && hb.path.as_deref() == Some(dest.as_path()), "{hb:?}");
    }
    assert_eq!(tf_core::store::load_history(&config_dir(&root, "bob")).len(), 1);
    // Lecture seule et caché conservés
    #[cfg(windows)]
    {
        assert_eq!(attrs(&dest.join("Docs").join("contrat signé.pdf")), 0x1);
        assert_eq!(attrs(&dest.join(".cache")), 0x2);
        assert_eq!(attrs(&dest.join("lisez-moi.txt")), 0);
    }
    // Rien de temporaire ne traîne
    assert!(!list_files(&recus(&root, "bob")).iter().any(|f| f.ends_with(".tfpart")));

    // Deuxième envoi du même dossier : à côté, sans écraser le premier
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    let id2 = accept_incoming(&bob);
    wait(&bob, "2e dossier reçu", 60, |m| m.transfers.iter().any(|t| t.id == id2 && t.status == Status::Done));
    let dest2 = bob.model.lock().unwrap().transfers.iter().find(|t| t.id == id2).unwrap().path.clone().unwrap();
    assert_eq!(dest2.file_name().unwrap(), "Vacances été (2)");
    assert_eq!(tree(&dest2).len(), a.len());

    shutdown(&[&alice, &bob]);
    // Les fichiers en lecture seule empêcheraient le nettoyage
    let _ = std::process::Command::new("attrib").arg("-r").arg("/s").arg(root.join("*")).status();
    let _ = std::fs::remove_dir_all(&root);
}

/// Pause par le destinataire puis par l'expéditeur : seul celui qui a mis en
/// pause peut reprendre, et le transfert repart là où il s'était arrêté.
#[test]
fn pause_et_reprise() {
    let root = temp_dir("pause");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let size = 300 * 1024 * 1024u64;
    let src = root.join("gros.iso");
    make_file(&src, size);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    let id = accept_incoming(&bob);
    wait(&bob, "10 %", 120, |m| m.transfers.iter().any(|t| t.id == id && t.progress.load(Ordering::Relaxed) > size / 10));

    // Bob met en pause
    bob.send(Cmd::Pause(id));
    wait(&bob, "en pause chez bob", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Paused && t.paused_me));
    wait(&alice, "en pause chez alice", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Paused && !t.paused_me));
    std::thread::sleep(Duration::from_millis(500));
    let p1 = progress(&bob, id);
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(progress(&bob, id), p1, "plus rien n'arrive pendant la pause");
    assert!(p1 < size);
    // Alice ne peut pas lever la pause de bob
    alice.send(Cmd::Resume(id));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(status(&bob, id), Status::Paused);

    // Bob reprend : ça repart du même endroit
    bob.send(Cmd::Resume(id));
    wait(&bob, "reprise", 20, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Transferring));
    let start = bob.model.lock().unwrap().transfers.iter().find(|t| t.id == id).unwrap().start_bytes;
    assert!(start >= p1.min(size / 10), "la reprise ne repart pas de zéro ({start})");
    wait(&bob, "20 % de plus", 120, |m| m.transfers.iter().any(|t| t.id == id && t.progress.load(Ordering::Relaxed) > p1 + size / 10));

    // Alice met en pause, puis reprend
    alice.send(Cmd::Pause(id));
    wait(&bob, "pause d'alice vue", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Paused && !t.paused_me));
    wait(&alice, "pause chez alice", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Paused && t.paused_me));
    alice.send(Cmd::Resume(id));
    wait(&bob, "reçu", 180, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    wait(&alice, "confirmé", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    let dest = bob.model.lock().unwrap().transfers.iter().find(|t| t.id == id).unwrap().path.clone().unwrap();
    assert_eq!(hash_file(&dest), hash_file(&src));

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Pause gardée après un redémarrage, puis coupure au milieu d'un dossier :
/// la reprise relit le début et le dossier final est identique.
#[test]
fn dossier_repris_apres_coupure_et_redemarrage() {
    let root = temp_dir("dossier-reprise");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let src = root.join("Projet");
    std::fs::create_dir_all(src.join("a").join("b")).unwrap();
    for i in 0..6u64 {
        let dir = if i % 2 == 0 { src.join("a") } else { src.join("a").join("b") };
        make_file(&dir.join(format!("partie-{i}.bin")), 40 * 1024 * 1024 + i * 1001);
    }
    std::fs::create_dir_all(src.join("vide")).unwrap();
    let total: u64 = (0..6u64).map(|i| 40 * 1024 * 1024 + i * 1001).sum();

    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    let id = accept_incoming(&bob);
    wait(&bob, "un tiers", 120, |m| m.transfers.iter().any(|t| t.id == id && t.progress.load(Ordering::Relaxed) > total / 3));

    // Pause, puis bob ferme l'application : la pause est gardée
    bob.send(Cmd::Pause(id));
    wait(&bob, "pause", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Paused));
    shutdown(&[&bob]);
    let bob = client(&root, "bob");
    login(&bob, "bob");
    wait(&bob, "rechargé en pause", 20, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Paused && t.paused_me));
    wait(&alice, "pause redite à alice", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Paused && !t.paused_me));
    let p = progress(&bob, id);
    assert!(p > total / 4, "progression retrouvée sur le disque ({p})");

    // Reprise, puis coupure plus loin
    bob.send(Cmd::Resume(id));
    wait(&bob, "deux tiers", 120, |m| m.transfers.iter().any(|t| t.id == id && t.progress.load(Ordering::Relaxed) > 2 * total / 3));
    bob.send(Cmd::Logout);
    wait(&alice, "interrompu", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Interrupted));
    login(&bob, "bob");
    wait(&bob, "reçu", 180, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    wait(&alice, "vérifié", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));

    let dest = bob.model.lock().unwrap().transfers.iter().find(|t| t.id == id).unwrap().path.clone().unwrap();
    let (a, b) = (tree(&src), tree(&dest));
    assert_eq!(a.len(), b.len());
    for (k, (dir, h, _)) in &a {
        assert_eq!((dir, h), (&b[k].0, &b[k].1), "{k}");
    }
    // Les listes de fichiers de reprise sont supprimées une fois fini
    assert!(list_files(&config_dir(&root, "bob").join("transferts")).is_empty());

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Un fichier du dossier modifié après la proposition : l'envoi échoue des deux
/// côtés (rien d'incohérent n'est enregistré).
#[test]
fn fichier_modifie_refuse() {
    let root = temp_dir("modifie");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let src = root.join("Dossier");
    std::fs::create_dir_all(&src).unwrap();
    make_file(&src.join("a.bin"), 100_000);
    make_file(&src.join("b.bin"), 100_000);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    wait(&bob, "proposition", 30, |m| m.transfers.iter().any(|t| t.status == Status::Incoming));
    std::fs::write(src.join("b.bin"), b"modifie").unwrap();
    let id = accept_incoming(&bob);
    wait(&alice, "échec chez alice", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Failed && t.text.contains("modifié")));
    wait(&bob, "échec chez bob", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Failed));
    // Le ménage se fait quand la tâche d'écriture s'arrête (juste après)
    let fin = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !list_files(&recus(&root, "bob")).is_empty() && std::time::Instant::now() < fin {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(list_files(&recus(&root, "bob")).is_empty(), "rien ne reste chez bob : {:?}", list_files(&recus(&root, "bob")));
    // L'échec est dans l'historique, avec sa raison
    let h = alice.model.lock().unwrap().history.clone();
    assert!(h.len() == 1 && !h[0].ok && h[0].text.contains("modifié"), "{h:?}");

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Beaucoup de petits fichiers (cas courant : projet, photos) : le temps reste raisonnable.
#[test]
#[ignore]
fn beaucoup_de_petits_fichiers() {
    let root = temp_dir("petits");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");
    let src = root.join("Projet");
    for d in 0..20 {
        let dir = src.join(format!("dossier{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..250 {
            std::fs::write(dir.join(format!("f{f}.txt")), format!("contenu {d} {f}").repeat(20)).unwrap();
        }
    }
    // Première lecture de fichiers tout neufs : l'antivirus les analyse (lent), ce qui
    // n'arrive pas à de vrais fichiers ; faite avant pour ne mesurer que l'application
    for d in 0..20 {
        for f in 0..250 {
            let _ = std::fs::read(src.join(format!("dossier{d}")).join(format!("f{f}.txt"))).unwrap();
        }
    }
    let t0 = std::time::Instant::now();
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    let id = accept_incoming(&bob);
    println!("MESURE proposition reçue : {:.1} s", t0.elapsed().as_secs_f64());
    wait(&bob, "écriture", 600, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Transferring));
    println!("MESURE début : {:.1} s", t0.elapsed().as_secs_f64());
    wait(&bob, "tout reçu", 600, |m| m.transfers.iter().any(|t| t.id == id && (t.status == Status::Done || t.progress.load(Ordering::Relaxed) >= t.size)));
    println!("MESURE données reçues : {:.1} s", t0.elapsed().as_secs_f64());
    wait(&bob, "reçu", 600, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    println!("MESURE 5000 petits fichiers : {:.1} s", t0.elapsed().as_secs_f64());
    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}