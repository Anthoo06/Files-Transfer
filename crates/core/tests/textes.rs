//! Message envoyé à un ami, comme un mail : titre, description et pièces jointes.

mod common;

use common::*;
use tf_core::{net, Cmd, Status};

fn send(to: &str, title: &str, body: &str, paths: Vec<std::path::PathBuf>) -> Cmd {
    Cmd::SendMessage { to: to.into(), title: title.into(), body: body.into(), paths }
}

#[test]
fn message_avec_pieces_jointes() {
    let root = temp_dir("textes");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");

    // Texte seul, sur plusieurs lignes et plus long qu'un morceau
    let long = format!("Bonjour Bob,\nvoici le lien : https://exemple.fr/doc?id=42\n{}", "é".repeat(900));
    a.send(send("bob", "  Le   document  ", &format!("  {long}  "), vec![]));
    wait(&b, "message reçu", 15, |m| m.texts.iter().any(|t| t.incoming && t.peer == "alice" && t.title == "Le document" && t.text == long && t.items.is_empty()));
    wait(&a, "message envoyé", 5, |m| m.texts.iter().any(|t| !t.incoming && t.peer == "bob"));
    assert!(b.model.lock().unwrap().transfers.is_empty(), "un message sans pièce jointe n'est pas un transfert");

    // Avec deux pièces jointes : elles sont rattachées au message
    let (f1, f2) = (root.join("photo1.jpg"), root.join("photo2.jpg"));
    std::fs::write(&f1, vec![1u8; 5000]).unwrap();
    std::fs::write(&f2, vec![2u8; 7000]).unwrap();
    a.send(send("bob", "Photos de Lisbonne", "", vec![f1, f2]));
    wait(&b, "pièces jointes proposées", 15, |m| {
        let Some(t) = m.texts.iter().find(|t| t.title == "Photos de Lisbonne") else { return false };
        t.items.len() == 2 && t.items.iter().all(|i| m.transfers.iter().any(|x| x.id == *i && x.status == Status::Incoming))
    });
    let ids = b.model.lock().unwrap().texts.iter().find(|t| t.title == "Photos de Lisbonne").unwrap().items.clone();
    for id in &ids {
        b.send(Cmd::Accept { id: *id, dest: None });
    }
    wait(&b, "pièces jointes reçues", 30, |m| ids.iter().all(|i| m.transfers.iter().any(|x| x.id == *i && x.status == Status::Done)));
    assert!(recus(&root, "bob").join("photo2.jpg").is_file());

    // Retiré, puis tout effacé
    let id = b.model.lock().unwrap().texts[0].id;
    b.send(Cmd::DismissText(id));
    wait(&b, "message retiré", 5, |m| m.texts.len() == 1);
    a.send(Cmd::ClearFinished);
    wait(&a, "messages effacés", 5, |m| m.texts.is_empty());

    // Ami hors ligne : le message part à son retour
    shutdown(&[&b]);
    wait(&a, "bob parti", 15, |m| m.friends.iter().any(|f| f.name == "bob" && !f.online));
    a.send(send("bob", "", "coucou", vec![]));
    wait(&a, "avertissement", 5, |m| has_notice(m, false, "partira dès son retour"));
    let b = client(&root, "bob");
    login(&b, "bob");
    wait(&b, "message reçu au retour", 30, |m| m.texts.iter().any(|t| t.incoming && t.text == "coucou"));

    shutdown(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn morceaux_de_message() {
    let l = net::Letter { title: "Titre\u{202E}\ncaché".into(), body: "a\r\nb\u{200B}c".into(), items: vec![3, 3, u64::MAX, 7] };
    let msgs = net::letter_msgs(&l);
    let mut slot = None;
    let mut out = None;
    for m in &msgs {
        if let net::Msg::Failed { reason, .. } = m {
            assert!(reason.len() <= 200 && reason.is_ascii(), "morceau lisible par une ancienne version");
        }
        out = net::letter_part(&mut slot, m).expect("morceau reconnu");
    }
    let got = out.expect("message complet");
    assert_eq!(got, net::Letter { title: "Titre caché".into(), body: "a\nbc".into(), items: vec![3, 7] });

    // Un morceau manquant : rien n'est reçu
    let msgs = net::letter_msgs(&net::Letter { body: "x".repeat(500), ..Default::default() });
    assert!(msgs.len() > 2);
    let mut slot = None;
    let mut last = None;
    for (i, m) in msgs.iter().enumerate() {
        if i != 1 {
            last = net::letter_part(&mut slot, m).unwrap();
        }
    }
    assert!(last.is_none());
    // Un échec ordinaire n'est pas un morceau
    assert!(net::letter_part(&mut None, &net::Msg::Failed { id: 5, reason: "disque plein".into() }).is_none());
}

#[test]
fn message_hors_ligne_avec_pieces_jointes() {
    let root = temp_dir("textes-hors-ligne");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");
    shutdown(&[&b]);
    wait(&a, "bob parti", 15, |m| m.friends.iter().any(|f| f.name == "bob" && !f.online));

    let f = root.join("plan.pdf");
    std::fs::write(&f, vec![5u8; 4000]).unwrap();
    a.send(send("bob", "Pour samedi", "Le plan", vec![f]));
    wait(&a, "message en attente", 5, |m| m.texts.iter().any(|t| t.title == "Pour samedi" && t.items.len() == 1));

    // Un message dont une pièce jointe n'est pas terminée reste après « Effacer les terminés »
    a.send(Cmd::ClearFinished);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(a.model.lock().unwrap().texts.len(), 1);

    // Bob revient : le message arrive, puis sa pièce jointe, rattachée au message
    let b = client(&root, "bob");
    login(&b, "bob");
    wait(&b, "message et pièce jointe", 30, |m| {
        m.texts.iter().any(|t| t.title == "Pour samedi" && t.text == "Le plan" && t.items.len() == 1 && m.transfers.iter().any(|x| x.id == t.items[0] && x.status == Status::Incoming))
    });
    // Une seule notification : celle du message (pas une par pièce jointe)
    let alerts = b.model.lock().unwrap().alerts.clone();
    assert_eq!(alerts.iter().filter(|(t, _, _)| t.contains("message")).count(), 1, "{alerts:?}");
    assert!(alerts.iter().all(|(_, _, offer)| offer.is_none()), "{alerts:?}");

    shutdown(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn simples_fichiers_sans_message() {
    let root = temp_dir("textes-fichiers");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");
    let f = root.join("a.txt");
    std::fs::write(&f, b"abc").unwrap();
    // Ni titre ni description : un envoi ordinaire, pas de carte de message
    a.send(send("bob", "  ", "\n", vec![f]));
    wait(&b, "fichier proposé", 15, |m| m.transfers.iter().any(|x| x.status == Status::Incoming));
    assert!(b.model.lock().unwrap().texts.is_empty());
    assert!(a.model.lock().unwrap().texts.is_empty());
    assert!(b.model.lock().unwrap().alerts.iter().any(|(_, _, offer)| offer.is_some()), "notification avec boutons");
    // Rien du tout : rien ne se passe
    a.send(send("bob", "", "", vec![]));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(a.model.lock().unwrap().texts.is_empty());
    shutdown(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Message écrit à un ami hors ligne, puis l'appli est fermée : il part quand même à son retour.
#[test]
fn message_hors_ligne_garde_apres_redemarrage() {
    let root = temp_dir("textes-redemarrage");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");
    shutdown(&[&b]);
    wait(&a, "bob parti", 15, |m| m.friends.iter().any(|f| f.name == "bob" && !f.online));

    let f = root.join("billets.pdf");
    std::fs::write(&f, vec![9u8; 3000]).unwrap();
    a.send(send("bob", "Billets", "Les voici", vec![f]));
    a.send(send("bob", "", "Et à samedi !", vec![]));
    wait(&a, "messages en attente", 5, |m| m.texts.len() == 2);
    // Enregistrés sur le disque avant même la fermeture
    let etat = std::fs::read_to_string(config_dir(&root, "alice").join("etat.json")).unwrap();
    assert!(etat.contains("Billets") && etat.contains("samedi"), "{etat}");
    shutdown(&[&a]);

    // Alice relance l'appli, puis Bob revient : les deux messages arrivent, dans l'ordre
    let a = client(&root, "alice");
    login(&a, "alice");
    let b = client(&root, "bob");
    login(&b, "bob");
    wait(&b, "messages après redémarrage", 40, |m| {
        m.texts.iter().any(|t| t.title == "Billets" && t.text == "Les voici" && t.items.len() == 1 && m.transfers.iter().any(|x| x.id == t.items[0]))
            && m.texts.iter().any(|t| t.text == "Et à samedi !")
    });
    // Partis : plus rien en attente sur le disque
    wait(&a, "file vidée", 10, |_| {
        let etat = std::fs::read_to_string(config_dir(&root, "alice").join("etat.json")).unwrap_or_default();
        !etat.contains("Les voici")
    });
    shutdown(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Ami retiré pendant qu'un message l'attend : le message est oublié.
#[test]
fn message_en_attente_oublie_si_ami_retire() {
    let root = temp_dir("textes-retire");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");
    shutdown(&[&b]);
    wait(&a, "bob parti", 15, |m| m.friends.iter().any(|f| f.name == "bob" && !f.online));
    a.send(send("bob", "Secret", "Rien que pour toi", vec![]));
    wait(&a, "message en attente", 5, |m| m.texts.len() == 1);
    a.send(Cmd::RemoveFriend("bob".into()));
    wait(&a, "bob retiré", 5, |m| m.friends.is_empty());
    let etat = std::fs::read_to_string(config_dir(&root, "alice").join("etat.json")).unwrap();
    assert!(!etat.contains("Rien que pour toi"), "{etat}");
    shutdown(&[&a]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Déconnexion : les messages en attente restent ceux du compte, pas du suivant.
#[test]
fn message_en_attente_et_deconnexion() {
    let root = temp_dir("textes-deconnexion");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");
    shutdown(&[&b]);
    wait(&a, "bob parti", 15, |m| m.friends.iter().any(|f| f.name == "bob" && !f.online));
    a.send(send("bob", "Plus tard", "", vec![]));
    wait(&a, "message en attente", 5, |m| m.texts.len() == 1);
    a.send(Cmd::Logout);
    wait(&a, "déconnectée", 5, |m| m.me.is_none());
    // Toujours enregistré pour alice, qui le retrouvera à sa prochaine connexion
    let etat = std::fs::read_to_string(config_dir(&root, "alice").join("etat.json")).unwrap();
    assert!(etat.contains("Plus tard"), "{etat}");
    login(&a, "alice");
    let b = client(&root, "bob");
    login(&b, "bob");
    wait(&b, "message reçu après reconnexion", 40, |m| m.texts.iter().any(|t| t.title == "Plus tard"));
    shutdown(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&root);
}
