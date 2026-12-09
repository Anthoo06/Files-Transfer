//! Statut montré aux amis : absent, ne pas déranger, invisible.

mod common;

use common::*;
use tf_core::{Cmd, Dir, Presence, Status};

#[test]
fn statut_vu_par_les_amis() {
    let root = temp_dir("statut");
    let (a, b) = (client(&root, "alice"), client(&root, "bob"));
    register(&a, "alice");
    register(&b, "bob");
    befriend(&a, "alice", &b, "bob");
    let bob_voit = |presence: Presence, online: bool| {
        wait(&b, &format!("alice {presence:?}"), 15, |m| m.friends.iter().any(|f| f.name == "alice" && f.presence == presence && f.online == online));
    };

    a.send(Cmd::SetPresence(Presence::Away));
    bob_voit(Presence::Away, true);
    a.send(Cmd::SetPresence(Presence::Busy));
    bob_voit(Presence::Busy, true);
    // PC inutilisé : « Ne pas déranger » reste tel quel…
    a.send(Cmd::SetIdle(true));
    std::thread::sleep(std::time::Duration::from_millis(500));
    bob_voit(Presence::Busy, true);
    // …mais « En ligne » devient « Absent », sans être enregistré
    a.send(Cmd::SetPresence(Presence::Online));
    bob_voit(Presence::Away, true);
    assert_eq!(a.model.lock().unwrap().settings.presence, Presence::Online);
    a.send(Cmd::SetIdle(false));
    bob_voit(Presence::Online, true);

    // Invisible : hors ligne pour bob, mais un envoi passe quand même
    a.send(Cmd::SetPresence(Presence::Invisible));
    bob_voit(Presence::Invisible, false);
    let src = root.join("note.txt");
    make_file(&src, 50_000);
    b.send(Cmd::Send { to: "alice".into(), paths: vec![src] });
    wait(&a, "proposition reçue", 15, |m| m.transfers.iter().any(|t| t.dir == Dir::In && t.status == Status::Incoming));

    // Enregistré : toujours invisible après un redémarrage d'alice
    shutdown(&[&a]);
    wait(&b, "alice partie", 15, |m| m.friends.iter().any(|f| f.name == "alice" && !f.online));
    let a = client(&root, "alice");
    login(&a, "alice");
    assert_eq!(a.model.lock().unwrap().settings.presence, Presence::Invisible);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(b.model.lock().unwrap().friends.iter().any(|f| f.name == "alice" && !f.online), "toujours invisible");

    // De retour en ligne
    a.send(Cmd::SetPresence(Presence::Online));
    bob_voit(Presence::Online, true);
    // Les paramètres enregistrés ailleurs ne changent pas le statut
    let mut s = a.model.lock().unwrap().settings.clone();
    s.presence = Presence::Away;
    a.send(Cmd::SaveSettings(s));
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(a.model.lock().unwrap().settings.presence, Presence::Online);

    shutdown(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&root);
}
