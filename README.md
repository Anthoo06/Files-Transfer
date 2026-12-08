# Transfert Fichier (version Rust)

Application de bureau pour envoyer des fichiers de n'importe quelle taille à vos amis, **directement de PC à PC**, chiffrés de bout en bout. Aucun serveur à installer, aucune inscription en ligne.
(L'ancienne version web Node.js est dans `web/`.)

| Dossier | Rôle |
|---|---|
| `crates/proto` | Mot de passe (Argon2id), clé d'identité chiffrée, empreintes, lien d'ami chiffré |
| `crates/core` | Cœur sans interface : compte local, amis, connexions directes, transferts, reprise |
| `crates/app` | Application `transfert-fichier` (interface egui) |
| `vendor/iroh` | Bibliothèque réseau iroh 1.6, copiée telle quelle sauf la bibliothèque dynamique (trop de symboles pour l'éditeur de liens MinGW) |

## Comment ça marche

1. Chacun lance l'application et crée son compte : il reste **sur son PC** (clé d'identité chiffrée par le mot de passe). « Rester connecté » garde la session 30 jours, même après fermeture (protégée par Windows).
2. Pour ajouter un ami : **Créer mon lien d'ami**, l'envoyer (Discord, SMS…). L'ami le colle dans **Ajouter un ami**, vous acceptez sa demande. C'est fait pour toujours.
3. On voit quand ses amis sont en ligne. On choisit un ami et des fichiers : **rien ne part avant que l'ami accepte**. Il choisit où enregistrer, voit la progression et la vitesse.
4. Si l'ami est hors ligne, l'envoi attend (même après redémarrage) et part dès que vous êtes tous les deux en ligne. Une coupure en cours de route reprend là où elle s'était arrêtée.

### Réseau

Les connexions utilisent [iroh](https://github.com/n0-computer/iroh) (QUIC + TLS 1.3) :

- **Directe** quand c'est possible : perçage de NAT, ouverture automatique de port (UPnP/PCP) si la box le permet.
- **Sinon par un relais public** gratuit (n0.computer) qui ne voit que des données chiffrées.
- **Annuaire** : chaque appareil publie son adresse (signée) ; les amis le retrouvent même si son adresse change.

Les deux PC doivent être allumés, application ouverte, pendant le transfert : personne ne garde les fichiers entre-temps.

### Sécurité

- Chaque connexion est authentifiée par la clé de l'appareil : impossible de se faire passer pour un ami.
- Un inconnu ne peut qu'envoyer une demande d'ami, et seulement avec un jeton valide (128 bits) issu d'un de vos liens. Les liens expirent (72 h par défaut) et peuvent être désactivés.
- Le lien est brouillé (illisible) et un lien abîmé est refusé ; sa vraie protection est la clé de l'appareil et le jeton secret qu'il contient.
- Les noms reçus (personnes et fichiers) sont débarrassés des caractères invisibles qui pourraient les déguiser ; un fichier reçu est marqué « venant d'Internet » (Windows avertit avant de lancer un programme) et l'application demande confirmation avant d'ouvrir un programme ou un script.
- Aucune donnée n'est écrite avant l'acceptation ; un flux qui ne correspond pas exactement à ce qui a été accepté est rejeté ; les noms de fichiers reçus sont nettoyés.
- Numéro de sécurité à comparer de vive voix pour exclure toute interception.

## Compiler sous Windows

Le toolchain Rust `x86_64-pc-windows-gnu` a besoin de MinGW complet (pour `dlltool` et `as`) :

```powershell
winget install BrechtSanders.WinLibs.POSIX.UCRT
```

Puis, dans un nouveau terminal :

```powershell
cargo build --release
```

L'exécutable est `target\release\transfert-fichier.exe`.

## Tester

```powershell
cargo test --workspace
```

| Test | Ce qu'il vérifie |
|---|---|
| `crates/core/tests/amis_et_transferts.rs` | Ajout par lien avec acceptation obligatoire, transfert vérifié par empreinte, refus, envoi à un ami hors ligne (avec redémarrage de l'application), coupure à 20 % puis reprise au bon endroit, liens abîmés, inventés, refusés ou désactivés |
| `crates/core/tests/securite.rs` | Programme pirate qui parle le protocole : un inconnu ne peut rien proposer ; même un ami ne peut rien écrire avant acceptation, ni à une mauvaise position, ni plus que prévu ; noms de fichiers piégés nettoyés |
| `crates/core/tests/memoire.rs` (manuel) | 3 × 1 Go : la mémoire reste stable |
| `crates/core/tests/internet.rs` (manuel) | Vrai réseau : relais, annuaire (ami retrouvé par sa seule clé), transfert |

Tests manuels :

```powershell
cargo test --release -p tf-core --test memoire -- --ignored --nocapture
```

```powershell
cargo test -p tf-core --test internet -- --ignored --nocapture
```

Pour faire tourner plusieurs applications sur un même PC, donnez à chacune son dossier de configuration : `$env:TF_CONFIG="C:\chemin\bob"`.


## Mises à jour

L'application vérifie au lancement, puis toutes les 6 heures, s'il existe une version plus récente parmi les *releases* du dépôt GitHub [Anthoo06/Files-Transfer](https://github.com/Anthoo06/Files-Transfer). Si oui, un bandeau la propose en haut de la fenêtre : un clic la télécharge, vérifie sa taille et son empreinte SHA-256, remplace l'exécutable et relance l'application. On peut aussi vérifier à la main dans **Paramètres › Application**.

Le dépôt doit être **public** pour que l'application puisse télécharger les versions sans compte.

### Publier une nouvelle version

1. Augmenter `version` dans `Cargo.toml` (ex. `1.1.0` → `1.2.0`).
2. Valider puis pousser une étiquette du même numéro :

   ```powershell
   git commit -am "Version 1.2.0"
   git tag v1.2.0
   git push origin main --tags
   ```

3. GitHub (onglet *Actions*) compile, teste et publie `transfert-fichier.exe`. Quelques minutes plus tard, toutes les applications ouvertes proposent la mise à jour.