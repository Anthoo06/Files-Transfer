//! Ajout d'ami par lien, transferts directs, envoi à un ami hors ligne,
//! reprise après coupure.

mod common;

use std::time::Duration;

use common::*;
use proto::link::FriendLink;
use tf_core::{Cmd, Dir, Status};

#[test]
fn ajout_par_lien_et_transfert() {
    let root = temp_dir("lien");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");

    // Le lien seul ne suffit pas : alice doit accepter
    let link = new_link(&alice);
    assert!(link.starts_with("tf://ami/"), "{link}");
    bob.send(Cmd::AddFriend(link));
    wait(&alice, "demande de bob", 20, |m| m.requests_in.iter().any(|r| r.name == "bob"));
    wait(&bob, "demande reçue par alice", 20, |m| m.requests_out.iter().any(|(n, delivered, _)| n == "alice" && *delivered));
    std::thread::sleep(Duration::from_millis(300));
    assert!(bob.model.lock().unwrap().friends.is_empty(), "le lien ne doit pas suffire sans acceptation");
    alice.send(Cmd::RespondRequest { user: "bob".into(), accept: true });
    wait(&bob, "alice amie et en ligne", 30, |m| m.friends.iter().any(|f| f.name == "alice" && f.online));
    wait(&alice, "bob ami et en ligne", 30, |m| m.friends.iter().any(|f| f.name == "bob" && f.online));
    // Numéro de sécurité identique des deux côtés
    let sa = alice.model.lock().unwrap().friends[0].safety.clone();
    let sb = bob.model.lock().unwrap().friends[0].safety.clone();
    assert_eq!(sa, sb);

    // Transfert de 5 Mo : rien n'arrive avant l'acceptation
    let src = root.join("photos.zip");
    make_file(&src, 5 * 1024 * 1024 + 123);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    wait(&bob, "offre", 20, |m| m.transfers.iter().any(|t| t.dir == Dir::In && t.status == Status::Incoming));
    std::thread::sleep(Duration::from_millis(400));
    assert!(list_files(&recus(&root, "bob")).is_empty(), "aucune donnée avant acceptation");
    let id = bob.model.lock().unwrap().transfers[0].id;
    bob.send(Cmd::Accept { id, dest: None });
    wait(&bob, "reçu", 60, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    wait(&alice, "confirmé", 20, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    let dest = bob.model.lock().unwrap().transfers[0].path.clone().unwrap();
    assert_eq!(dest.file_name().unwrap(), "photos.zip");
    assert_eq!(hash_file(&dest), hash_file(&src));

    // Refus : rien n'est transféré
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    wait(&bob, "2e offre", 20, |m| m.transfers.iter().any(|t| t.status == Status::Incoming));
    let id2 = bob.model.lock().unwrap().transfers.iter().find(|t| t.status == Status::Incoming).unwrap().id;
    bob.send(Cmd::Decline(id2));
    wait(&alice, "refus vu", 20, |m| m.transfers.iter().any(|t| t.id == id2 && t.status == Status::Declined));
    assert_eq!(list_files(&recus(&root, "bob")), vec!["photos.zip".to_string()]);

    // Dans l'autre sens aussi
    let doc = root.join("devis.pdf");
    make_file(&doc, 300_000);
    bob.send(Cmd::Send { to: "alice".into(), paths: vec![doc.clone()] });
    wait(&alice, "offre de bob", 20, |m| m.transfers.iter().any(|t| t.dir == Dir::In && t.status == Status::Incoming));
    let id3 = alice.model.lock().unwrap().transfers.iter().find(|t| t.status == Status::Incoming).unwrap().id;
    alice.send(Cmd::Accept { id: id3, dest: None });
    wait(&alice, "reçu par alice", 30, |m| m.transfers.iter().any(|t| t.id == id3 && t.status == Status::Done));

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn liens_refuses() {
    let root = temp_dir("refus");
    let alice = client(&root, "alice");
    let carol = client(&root, "carol");
    let dave = client(&root, "dave");
    let eve = client(&root, "eve");
    for (c, n) in [(&alice, "alice"), (&carol, "carol"), (&dave, "dave"), (&eve, "eve")] {
        register(c, n);
    }

    // Son propre lien
    let link = new_link(&alice);
    alice.send(Cmd::AddFriend(link.clone()));
    wait(&alice, "propre lien", 10, |m| has_notice(m, true, "votre propre lien"));

    // Lien abîmé (un caractère changé)
    let mut abime: Vec<char> = link.chars().collect();
    let i = abime.len() - 3;
    abime[i] = if abime[i] == 'A' { 'B' } else { 'A' };
    carol.send(Cmd::AddFriend(abime.into_iter().collect()));
    wait(&carol, "lien abîmé", 10, |m| has_notice(m, true, "abîmé"));

    // Lien inventé : bonne identité, mauvais jeton
    let mut faux = FriendLink::decode(&link).unwrap();
    faux.token = [0x42; 16];
    carol.send(Cmd::AddFriend(faux.encode().unwrap()));
    wait(&carol, "jeton refusé", 20, |m| has_notice(m, true, "Lien refusé par alice"));
    assert!(alice.model.lock().unwrap().requests_in.is_empty(), "un jeton inventé ne doit créer aucune demande");

    // Demande refusée par alice
    eve.send(Cmd::AddFriend(link.clone()));
    wait(&alice, "demande d'eve", 20, |m| m.requests_in.iter().any(|r| r.name == "eve"));
    alice.send(Cmd::RespondRequest { user: "eve".into(), accept: false });
    wait(&eve, "refus", 60, |m| has_notice(m, true, "a refusé"));
    assert!(eve.model.lock().unwrap().friends.is_empty());

    // Liens désactivés : inutilisables
    alice.send(Cmd::RevokeInvites);
    wait(&alice, "désactivation", 10, |m| has_notice(m, false, "désactivés"));
    dave.send(Cmd::AddFriend(link));
    wait(&dave, "lien désactivé", 20, |m| has_notice(m, true, "Lien refusé par alice"));
    assert!(alice.model.lock().unwrap().requests_in.is_empty());

    shutdown(&[&alice, &carol, &dave, &eve]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Bob est déconnecté depuis longtemps ; alice lui envoie un fichier, ferme
/// même l'application, la rouvre : bob se reconnecte, accepte et reçoit.
#[test]
fn envoi_a_un_ami_hors_ligne() {
    let root = temp_dir("horsligne");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    bob.send(Cmd::Logout);
    wait(&alice, "bob hors ligne", 30, |m| m.friends.iter().any(|f| f.name == "bob" && !f.online));

    let src = root.join("film.mkv");
    make_file(&src, 3 * 1024 * 1024);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    wait(&alice, "en attente", 10, |m| m.transfers.iter().any(|t| t.status == Status::Waiting && t.text.contains("en ligne")));

    // Alice ferme puis rouvre l'application : l'envoi est toujours là
    shutdown(&[&alice]);
    let alice = client(&root, "alice");
    login(&alice, "alice");
    wait(&alice, "envoi rechargé", 10, |m| m.transfers.iter().any(|t| t.dir == Dir::Out && t.status == Status::Waiting));
    assert!(alice.model.lock().unwrap().friends.iter().any(|f| f.name == "bob"), "les amis restent après redémarrage");

    // Bob revient : la demande arrive, il accepte
    login(&bob, "bob");
    wait(&bob, "offre à son retour", 60, |m| m.transfers.iter().any(|t| t.status == Status::Incoming));
    let id = bob.model.lock().unwrap().transfers.iter().find(|t| t.status == Status::Incoming).unwrap().id;
    bob.send(Cmd::Accept { id, dest: None });
    wait(&bob, "reçu", 60, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    wait(&alice, "confirmé", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    let dest = bob.model.lock().unwrap().transfers.iter().find(|t| t.id == id).unwrap().path.clone().unwrap();
    assert_eq!(hash_file(&dest), hash_file(&src));

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Coupure pendant la réception (bob ferme sa session) : à son retour, le
/// transfert reprend tout seul là où il s'était arrêté.
#[test]
fn reprise_apres_coupure() {
    let root = temp_dir("reprise");
    let alice = client(&root, "alice");
    let bob = client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");
    befriend(&alice, "alice", &bob, "bob");

    let size = 400 * 1024 * 1024u64;
    let src = root.join("gros.bin");
    make_file(&src, size);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    wait(&bob, "offre", 20, |m| m.transfers.iter().any(|t| t.status == Status::Incoming));
    let id = bob.model.lock().unwrap().transfers[0].id;
    bob.send(Cmd::Accept { id, dest: None });
    wait(&bob, "20 % reçus", 120, |m| m.transfers.iter().any(|t| t.id == id && t.progress.load(std::sync::atomic::Ordering::Relaxed) > size / 5));

    // Coupure
    bob.send(Cmd::Logout);
    wait(&alice, "interrompu", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Interrupted));
    let part = list_files(&recus(&root, "bob"));
    assert_eq!(part, vec!["gros.bin.tfpart".to_string()], "le début du fichier est conservé");

    // Retour de bob : reprise automatique, sans nouvelle acceptation
    login(&bob, "bob");
    wait(&bob, "reçu après reprise", 180, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    wait(&alice, "confirmé", 30, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    let (dest, start) = {
        let m = bob.model.lock().unwrap();
        let t = m.transfers.iter().find(|t| t.id == id).unwrap();
        (t.path.clone().unwrap(), t.start_bytes)
    };
    assert!(start > size / 5, "la reprise doit repartir du milieu, pas de zéro ({start})");
    assert_eq!(hash_file(&dest), hash_file(&src));
    assert_eq!(list_files(&recus(&root, "bob")), vec!["gros.bin".to_string()]);

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}
