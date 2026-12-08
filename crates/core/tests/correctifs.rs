//! Cas limites corrigés lors de la revue : chacun reproduit un bug réel.

mod common;

use common::*;
use tf_core::{Cmd, Dir, Status};

/// Deux fichiers différents du même nom, acceptés avant que l'un ou l'autre
/// n'arrive : chacun doit garder son contenu (avant, ils s'écrivaient l'un sur l'autre).
#[test]
fn deux_fichiers_du_meme_nom_acceptes_ensemble() {
    let root = temp_dir("memenom");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let (d1, d2) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&d1).unwrap();
    std::fs::create_dir_all(&d2).unwrap();
    let (f1, f2) = (d1.join("photo.jpg"), d2.join("photo.jpg"));
    make_file(&f1, 3 * 1024 * 1024);
    make_file(&f2, 5 * 1024 * 1024 + 17);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![f1.clone(), f2.clone()] });
    wait(&bob, "deux offres", 20, |m| m.transfers.iter().filter(|t| t.status == Status::Incoming).count() == 2);
    let ids: Vec<u64> = bob.model.lock().unwrap().transfers.iter().map(|t| t.id).collect();
    for id in &ids {
        bob.send(Cmd::Accept { id: *id, dest: None });
    }
    wait(&bob, "deux reçus", 60, |m| m.transfers.iter().filter(|t| t.status == Status::Done).count() == 2);

    let m = bob.model.lock().unwrap();
    let paths: Vec<_> = m.transfers.iter().map(|t| t.path.clone().unwrap()).collect();
    assert_ne!(paths[0], paths[1], "chaque fichier a son propre nom");
    let mut got: Vec<Vec<u8>> = paths.iter().map(|p| hash_file(p)).collect();
    let mut want = vec![hash_file(&f1), hash_file(&f2)];
    got.sort();
    want.sort();
    assert_eq!(got, want, "les deux contenus sont intacts");
    drop(m);
    let mut names = list_files(&recus(&root, "bob"));
    names.sort();
    assert_eq!(names, vec!["photo (2).jpg".to_string(), "photo.jpg".to_string()]);

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Alice annule pendant que bob est absent : à son retour, bob l'apprend
/// (avant, sa réception restait « interrompue » pour toujours).
#[test]
fn annulation_pendant_l_absence_du_destinataire() {
    let root = temp_dir("annulabsent");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let size = 300 * 1024 * 1024u64;
    let src = root.join("gros.bin");
    make_file(&src, size);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src] });
    wait(&bob, "offre", 20, |m| m.transfers.iter().any(|t| t.status == Status::Incoming));
    let id = bob.model.lock().unwrap().transfers[0].id;
    bob.send(Cmd::Accept { id, dest: None });
    wait(&bob, "début reçu", 120, |m| m.transfers.iter().any(|t| t.id == id && t.progress.load(std::sync::atomic::Ordering::Relaxed) > size / 10));

    bob.send(Cmd::Logout);
    wait(&alice, "bob absent", 30, |m| m.friends.iter().any(|f| f.name == "bob" && !f.online));
    alice.send(Cmd::Cancel(id));
    wait(&alice, "annulé", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Cancelled));

    login(&bob, "bob");
    wait(&bob, "annulation apprise", 60, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Cancelled));
    wait(&bob, "fichier partiel supprimé", 10, |_| list_files(&recus(&root, "bob")).is_empty());

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Un refus perdu (l'expéditeur était parti) n'est pas redemandé à son retour.
#[test]
fn refus_pas_redemande() {
    let root = temp_dir("refus");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let src = root.join("doc.pdf");
    make_file(&src, 1024 * 1024);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src] });
    wait(&bob, "offre", 20, |m| m.transfers.iter().any(|t| t.status == Status::Incoming));
    let id = bob.model.lock().unwrap().transfers[0].id;

    // Alice s'en va ; bob refuse pendant son absence (le refus ne peut pas partir)
    alice.send(Cmd::Logout);
    wait(&bob, "alice absente", 30, |m| m.friends.iter().any(|f| f.name == "alice" && !f.online));
    bob.send(Cmd::Decline(id));
    wait(&bob, "refusé", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Declined));

    // Alice revient et repropose : bob ne revoit pas la demande, alice apprend le refus
    login(&alice, "alice");
    wait(&alice, "refus appris", 60, |m| m.transfers.iter().any(|t| t.id == id && t.dir == Dir::Out && t.status == Status::Declined));
    assert!(!bob.model.lock().unwrap().transfers.iter().any(|t| t.status == Status::Incoming), "aucune nouvelle demande pour bob");

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Les noms piégés (caractères invisibles, inversion du sens d'écriture) sont refusés.
#[test]
fn nom_de_compte_piege_refuse() {
    let root = temp_dir("nompiege");
    let c = client(&root, "x");
    c.send(Cmd::Register { user: "bo\u{202E}b".into(), pass: pass("x"), remember: false });
    wait(&c, "refus", 10, |m| m.auth_error.is_some());
    assert!(c.model.lock().unwrap().me.is_none());
    shutdown(&[&c]);
    let _ = std::fs::remove_dir_all(&root);
}
