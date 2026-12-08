//! Test sur le vrai réseau : relais et annuaire publics (gratuits, sans compte).
//! Lancer : cargo test -p tf-core --test internet -- --ignored --nocapture

mod common;

use std::sync::Arc;
use std::time::Instant;

use common::*;
use proto::link::FriendLink;
use tf_core::{Cmd, Core, Dir, Settings, Status};

fn internet_client(root: &std::path::Path, name: &str) -> Core {
    let cfg = config_dir(root, name);
    let s = Settings { local_only: false, download_dir: recus(root, name), ..Settings::default() };
    s.save(&cfg).unwrap();
    Core::start(cfg, Arc::new(|| {}))
}

#[test]
#[ignore]
fn amis_et_transfert_par_internet() {
    let root = temp_dir("internet");
    let alice = internet_client(&root, "alice");
    let bob = internet_client(&root, "bob");
    register(&alice, "alice");
    register(&bob, "bob");

    let t = Instant::now();
    let link = new_link(&alice);
    let l = FriendLink::decode(&link).unwrap();
    println!("MESURE lien créé en {:.1} s, relais : {:?}, {} adresse(s) directe(s)", t.elapsed().as_secs_f64(), l.addr.relay, l.addr.ips.len());
    assert!(l.addr.relay.is_some(), "le relais public doit être joignable");

    // Bob n'utilise que l'identité contenue dans le lien : l'adresse est retrouvée par l'annuaire
    let mut seul_id = l.clone();
    seul_id.addr = Default::default();
    let t = Instant::now();
    bob.send(Cmd::AddFriend(seul_id.encode().unwrap()));
    wait(&alice, "demande via l'annuaire", 60, |m| m.requests_in.iter().any(|r| r.name == "bob"));
    println!("MESURE demande reçue en {:.1} s (adresse trouvée par l'annuaire)", t.elapsed().as_secs_f64());
    alice.send(Cmd::RespondRequest { user: "bob".into(), accept: true });
    wait(&bob, "amis", 60, |m| m.friends.iter().any(|f| f.name == "alice" && f.online));

    let src = root.join("test.bin");
    make_file(&src, 20 * 1024 * 1024);
    alice.send(Cmd::Send { to: "bob".into(), paths: vec![src.clone()] });
    wait(&bob, "offre", 30, |m| m.transfers.iter().any(|t| t.dir == Dir::In && t.status == Status::Incoming));
    let id = bob.model.lock().unwrap().transfers[0].id;
    let t = Instant::now();
    bob.send(Cmd::Accept { id, dest: None });
    wait(&bob, "reçu", 120, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Done));
    println!("MESURE 20 Mo reçus en {:.1} s", t.elapsed().as_secs_f64());
    let dest = bob.model.lock().unwrap().transfers[0].path.clone().unwrap();
    assert_eq!(hash_file(&dest), hash_file(&src));

    shutdown(&[&alice, &bob]);
    let _ = std::fs::remove_dir_all(&root);
}
