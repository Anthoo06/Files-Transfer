//! Attaques par un programme qui parle directement le protocole (sans l'application) :
//! un inconnu ne peut rien envoyer, et même un ami ne peut écrire aucune donnée
//! sur le disque avant que le destinataire ait accepté.

mod common;

use std::time::Duration;

use common::*;
use iroh::endpoint::presets;
use iroh::endpoint::Connection;
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use proto::link::{FriendLink, PeerAddr};
use tf_core::net::{self, Msg};
use tf_core::{Cmd, Status};

/// Proposition d'un fichier seul, avec sa liste sérialisée.
fn offer(id: u64, name: &str, size: u64, resume: bool) -> (Msg, Vec<u8>) {
    use tf_core::files::{Entry, Manifest, Source, ROOT};
    let m = Manifest { folder: false, mtime_ns: 0, entries: vec![Entry { parent: ROOT, name: name.into(), dir: false, size, mtime_ns: 0, attrs: 0 }] };
    let src = Source::new(m, std::path::PathBuf::new()).unwrap();
    (Msg::Offer { id, name: name.into(), size, resume, folder: None, manifest: src.hash, manifest_len: src.bytes.len() as u32 }, src.bytes)
}

async fn attacker() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .secret_key(SecretKey::generate())
        .alpns(vec![net::ALPN.to_vec()])
        .bind()
        .await
        .unwrap()
}

/// Se connecte à la cible et envoie un premier message ; renvoie la réponse.
async fn hello(ep: &Endpoint, link: &FriendLink, first: Msg) -> (Connection, iroh::endpoint::SendStream, iroh::endpoint::RecvStream, Option<Msg>) {
    let id = EndpointId::from_bytes(&link.id).unwrap();
    let conn = ep.connect(net::endpoint_addr(id, &link.addr), net::ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    net::write_msg(&mut s, &first).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(10), net::read_msg(&mut r)).await.ok().and_then(|m| m.ok());
    (conn, s, r, reply)
}

#[test]
fn attaques_bloquees() {
    let root = temp_dir("securite");
    let alice = client(&root, "alice");
    register(&alice, "alice");
    let link = FriendLink::decode(&new_link(&alice)).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ep = rt.block_on(attacker());
    let addr = PeerAddr::default();

    rt.block_on(async {
        // 1. Inconnu qui se présente comme un ami : refusé
        let (_c, _s, _r, reply) = hello(&ep, &link, Msg::Hello { name: "mallory".into(), addr: addr.clone() }).await;
        assert_eq!(reply, Some(Msg::Declined));

        // 2. Inconnu qui propose directement un fichier : connexion coupée, rien n'apparaît
        let (_c, _s, _r, reply) = hello(&ep, &link, offer(1, "virus.exe", 10, false).0).await;
        assert_eq!(reply, None);

        // 3. Demande d'ami avec un jeton inventé : refusée
        let (_c, _s, _r, reply) = hello(&ep, &link, Msg::FriendRequest { token: [7; 16], name: "mallory".into(), addr: addr.clone() }).await;
        assert_eq!(reply, Some(Msg::Invalid));
    });
    std::thread::sleep(Duration::from_millis(300));
    {
        let m = alice.model.lock().unwrap();
        assert!(m.transfers.is_empty() && m.requests_in.is_empty(), "un inconnu ne doit rien pouvoir créer");
    }

    // 4. Mallory devient ami avec le vrai lien (alice accepte), puis triche
    rt.block_on(async {
        let (_c, _s, _r, reply) = hello(&ep, &link, Msg::FriendRequest { token: link.token, name: "mallory".into(), addr: net::to_peer_addr(&ep.addr()) }).await;
        assert_eq!(reply, Some(Msg::Pending));
    });
    wait(&alice, "demande de mallory", 10, |m| m.requests_in.iter().any(|r| r.name == "mallory"));
    alice.send(Cmd::RespondRequest { user: "mallory".into(), accept: true });
    wait(&alice, "mallory ami", 10, |m| m.friends.iter().any(|f| f.name == "mallory"));

    let (conn, keep) = rt.block_on(async {
        let (conn, s, r, reply) = hello(&ep, &link, Msg::Hello { name: "mallory".into(), addr: net::to_peer_addr(&ep.addr()) }).await;
        assert!(matches!(reply, Some(Msg::Welcome { .. })), "{reply:?}");
        (conn, (s, r))
    });
    let (mut ctrl, _recv) = keep;
    rt.block_on(async {
        // a) Flux de données pour un transfert qui n'existe pas
        let mut u = conn.open_uni().await.unwrap();
        u.write_all(&net::data_header(999, 0)).await.unwrap();
        let _ = u.write_all(&[0xAA; 64 * 1024]).await;
        // b) Proposition, puis données envoyées sans attendre l'acceptation
        net::write_msg(&mut ctrl, &offer(42, "document.pdf", 1_000_000, false).0).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut u2 = conn.open_uni().await.unwrap();
        u2.write_all(&net::data_header(42, 0)).await.unwrap();
        let _ = u2.write_all(&[0xBB; 256 * 1024]).await;
        let _ = u2.finish();
        // c) Proposition qui se fait passer pour une reprise (« déjà accepté »)
        net::write_msg(&mut ctrl, &offer(43, "reprise.bin", 1000, true).0).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut u3 = conn.open_uni().await.unwrap();
        u3.write_all(&net::data_header(43, 0)).await.unwrap();
        let _ = u3.write_all(&[0xCC; 1000]).await;
        let _ = u3.finish();
        // d) Nom de fichier piégé
        net::write_msg(&mut ctrl, &offer(44, "..\\..\\Windows\\evil.dll", 10, false).0).await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
    });

    {
        let m = alice.model.lock().unwrap();
        let incoming: Vec<_> = m.transfers.iter().filter(|t| t.status == Status::Incoming).collect();
        assert_eq!(incoming.len(), 3, "les propositions attendent la décision d'alice : {:?}", m.transfers.iter().map(|t| (&t.name, t.status)).collect::<Vec<_>>());
        assert!(incoming.iter().all(|t| t.progress.load(std::sync::atomic::Ordering::Relaxed) == 0));
        assert!(m.transfers.iter().any(|t| t.name == "evil.dll"), "le chemin doit être retiré du nom");
    }
    assert!(list_files(&recus(&root, "alice")).is_empty(), "aucune donnée écrite avant acceptation");

    // 5. Une fois accepté, seul un flux qui commence au bon endroit est lu
    let id = alice.model.lock().unwrap().transfers.iter().find(|t| t.name == "reprise.bin").unwrap().id;
    alice.send(Cmd::Accept { id, dest: None });
    rt.block_on(async {
        let mut r = _recv;
        // (Le statut d'alice, annoncé à la connexion, passe avant)
        let m = loop {
            let m = tokio::time::timeout(Duration::from_secs(5), net::read_msg(&mut r)).await.unwrap().unwrap();
            if net::presence_of(&m).is_none() {
                break m;
            }
        };
        assert_eq!(m, Msg::Accept { id: 43, offset: 0 });
        // Mauvaise position : ignoré
        let mut bad = conn.open_uni().await.unwrap();
        bad.write_all(&net::data_header(43, 500)).await.unwrap();
        let _ = bad.write_all(&[0xDD; 500]).await;
        let _ = bad.finish();
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Bonne position et bonne liste, mais contenu qui ne correspond pas à l'empreinte annoncée
        let bytes = offer(43, "reprise.bin", 1000, true).1;
        let mut bad = conn.open_uni().await.unwrap();
        bad.write_all(&net::data_header(43, 0)).await.unwrap();
        bad.write_all(&(bytes.len() as u32).to_be_bytes()).await.unwrap();
        bad.write_all(&bytes).await.unwrap();
        let _ = bad.write_all(&[0xEE; 1000]).await;
        let _ = bad.write_all(&[0x11; 32]).await;
        let _ = bad.finish();
        tokio::time::sleep(Duration::from_millis(800)).await;
    });
    wait(&alice, "contenu falsifié refusé", 10, |m| m.transfers.iter().any(|t| t.id == id && t.status == Status::Failed && t.text.contains("vérification")));
    assert!(list_files(&recus(&root, "alice")).is_empty(), "un fichier refusé ne laisse rien sur le disque");

    shutdown(&[&alice]);
    rt.block_on(ep.close());
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}
