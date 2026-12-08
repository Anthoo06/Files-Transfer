# Politique de confidentialité — Transfert Fichier

*Dernière mise à jour : 8 décembre 2026*

Transfert Fichier envoie des fichiers directement d'un ordinateur à un autre.
Le développeur ne collecte, ne stocke et ne vend aucune donnée personnelle.

## Ce qui reste sur votre ordinateur

- **Votre compte** (nom, clé de chiffrement protégée par votre mot de passe) :
  créé et gardé sur votre PC. Il n'existe aucune inscription en ligne.
- **Vos amis, vos paramètres et l'historique des transferts** : enregistrés
  uniquement sur votre PC.
- **Les rapports d'erreur** : écrits dans un dossier de votre PC, jamais envoyés.

## Ce qui passe par Internet

- **Vos fichiers** vont directement chez l'ami à qui vous les envoyez, chiffrés
  de bout en bout : personne d'autre ne peut les lire.
- **Pour que deux ordinateurs se trouvent**, l'application utilise les relais
  et l'annuaire publics de la bibliothèque réseau [iroh](https://www.iroh.computer)
  (société n0). Ils voient l'identifiant public de votre appareil et son
  adresse IP, comme tout service Internet ; quand une connexion directe est
  impossible, un relais transmet les données, qui restent chiffrées et
  illisibles pour lui.
- **Version téléchargée depuis GitHub** : l'application demande à GitHub si une
  nouvelle version existe (GitHub voit alors votre adresse IP). La version du
  Microsoft Store ne le fait pas : c'est le Store qui la met à jour.

## Aucune publicité, aucun suivi

Pas de publicité, pas de statistiques d'utilisation, pas de traceurs.

## Supprimer vos données

Désinstallez l'application, puis supprimez le dossier
`%APPDATA%\TransfertFichier` (version téléchargée). La version du Microsoft
Store efface ses données quand on la désinstalle.

## Contact

Pour toute question : ouvrez une demande sur
<https://github.com/Anthoo06/Files-Transfer/issues>.
