# Publier Transfert Fichier sur le Microsoft Store

Le Store signe l'application lui-même : plus d'écran « Windows a protégé votre
PC », et Smart App Control la laisse passer. Les mises à jour passent par le
Store (le bandeau de mise à jour intégré est désactivé dans cette version).

## 1. Créer le compte développeur (une fois, gratuit)

1. Aller sur <https://storedeveloper.microsoft.com> et cliquer sur
   **Get started for free**.
2. Choisir **Individual developer** (gratuit) et se connecter avec un compte
   Microsoft **personnel** (pas professionnel).
3. Vérifier son identité (pièce d'identité et selfie, demandés par Microsoft).
   Le nom vérifié devient le nom d'éditeur affiché sur le Store.

## 2. Réserver le nom de l'application (une fois)

Dans Partner Center : **Applications et jeux › Nouveau produit › Application MSIX
ou PWA**, puis réserver le nom **Transfert Fichier** (ou un autre s'il est pris).

## 3. Recopier l'identité dans `store.json` (une fois)

Partner Center › l'application › **Gestion des produits › Identité du produit**.
Recopier les trois valeurs dans [`store.json`](store.json) :

| Partner Center | store.json |
|---|---|
| `Package/Identity/Name` | `nom` |
| `Package/Identity/Publisher` (commence par `CN=`) | `editeur` |
| `Package/Properties/PublisherDisplayName` | `editeur_affiche` |

Ce ne sont pas des secrets : le fichier peut être envoyé sur GitHub.

## 4. Obtenir le paquet (à chaque version)

Monter la version dans `Cargo.toml`, puis pousser sur `main`. GitHub crée alors le
paquet **transfert-fichier-store.msix** : page de la compilation dans l'onglet
**Actions**, section **Artifacts › microsoft-store**. (Plus aucune version n'est
publiée sur GitHub : le Store met l'application à jour.)

(Sur un PC avec le SDK Windows :
`.\packaging\msix\creer-msix.ps1 -Exe target\release\transfert-fichier.exe -Sortie transfert-fichier.msix`.)

## 5. Soumettre (à chaque version)

Partner Center › l'application › **Démarrer la soumission** :

- **Tarification et disponibilité** : gratuit, marchés au choix.
- **Propriétés** : catégorie *Productivité* ; politique de confidentialité :
  `https://github.com/Anthoo06/Files-Transfer/blob/main/PRIVACY.md` (anglais ;
  version française : `CONFIDENTIALITE.md`).
- **Classification par âge** : questionnaire (l'application permet d'échanger
  des fichiers entre utilisateurs : répondre oui à la question sur le partage
  de contenus).
- **Packages** : déposer le `.msix`.
- **Listes du Store (français)** : description, au moins une capture d'écran
  (1366×768 ou plus), logo 300×300 (`Square150x150Logo.scale-200.png`
  convient).
- **Capacité `runFullTrust`** : à la question, expliquer « Application de bureau
  classique : elle doit lire les fichiers choisis par l'utilisateur, les
  enregistrer dans son dossier de réception et ouvrir des connexions réseau
  directes avec les appareils de ses amis ».

La vérification par Microsoft prend de quelques heures à quelques jours.

## Bon à savoir

- **Une seule version à la fois** : ne gardez pas l'exe de GitHub et la
  version du Store ouverts ensemble sur le même PC (Windows range les données
  d'une application du Store à part : passer de l'une à l'autre peut demander
  de se reconnecter ou de recréer son compte).
- **Lancer au démarrage** : dans la version Store, ce réglage se fait dans
  *Paramètres Windows › Applications › Démarrage* (bouton dans les paramètres
  de l'application).
- **Numéro de version** : le Store exige qu'il augmente à chaque soumission ;
  il vient de `Cargo.toml` (1.2.3 devient 1.2.3.0).
