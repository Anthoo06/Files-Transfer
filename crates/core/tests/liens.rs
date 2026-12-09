//! Lien d'ami à usage unique (réglable).

mod common;

use std::time::Duration;

use common::*;
use tf_core::Cmd;

/// `who` colle le lien ; vrai si la demande arrive chez `owner`.
fn try_link(owner: &tf_core::Core, who: &tf_core::Core, name: &str, link: &str) -> bool {
    who.send(Cmd::AddFriend(link.to_string()));
    let end = std::time::Instant::now() + Duration::from_secs(8);
    while std::time::Instant::now() < end {
        if owner.model.lock().unwrap().requests_in.iter().any(|r| r.name == name) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn lien_a_usage_unique() {
    let root = temp_dir("liens");
    let (a, b, c) = (client(&root, "alice"), client(&root, "bob"), client(&root, "chloe"));
    register(&a, "alice");
    register(&b, "bob");
    register(&c, "chloe");

    // Par défaut : une fois la demande de bob acceptée, le lien ne sert plus
    let link = new_link(&a);
    assert!(try_link(&a, &b, "bob", &link));
    a.send(Cmd::RespondRequest { user: "bob".into(), accept: true });
    wait(&a, "lien retiré", 10, |m| m.invite.is_none() && has_notice(m, false, "n'est plus valable"));
    assert!(!try_link(&a, &c, "chloe", &link), "le lien déjà utilisé ne doit plus marcher");

    // Réglage décoché : le même lien sert à plusieurs personnes
    let mut s = a.model.lock().unwrap().settings.clone();
    s.single_use_links = false;
    a.send(Cmd::SaveSettings(s));
    let link = new_link(&a);
    let d = client(&root, "dina");
    register(&d, "dina");
    assert!(try_link(&a, &c, "chloe", &link));
    a.send(Cmd::RespondRequest { user: "chloe".into(), accept: true });
    std::thread::sleep(Duration::from_millis(500));
    assert!(a.model.lock().unwrap().invite.is_some());
    assert!(try_link(&a, &d, "dina", &link), "lien réutilisable");

    shutdown(&[&a, &b, &c, &d]);
    let _ = std::fs::remove_dir_all(&root);
}
