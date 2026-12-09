# Politique de confidentialité — SendDirect

*Dernière mise à jour : 9 décembre 2026* · [English version](PRIVACY.md)

SendDirect envoie des fichiers et des messages directement d'un ordinateur à
un autre. Le développeur ne collecte, ne stocke et ne vend aucune donnée
personnelle.

## Ce qui reste sur votre ordinateur

- **Votre compte** (nom, clé de chiffrement protégée par votre mot de passe) :
  créé et gardé sur votre PC. Il n'existe aucune inscription en ligne.
- **Vos amis, vos paramètres et l'historique des transferts** : enregistrés
  uniquement sur votre PC.
- **Les messages écrits à un ami hors ligne** : gardés sur votre PC jusqu'à son
  retour, puis effacés une fois envoyés.
- **Les rapports d'erreur** : écrits dans un dossier de votre PC, jamais envoyés.

## Ce qui passe par Internet

- **Vos fichiers et vos messages** (titre, description) vont directement chez
  l'ami à qui vous les envoyez, chiffrés de bout en bout : personne d'autre ne
  peut les lire.
- **Pour que deux ordinateurs se trouvent**, l'application utilise les relais
  et l'annuaire publics de la bibliothèque réseau [iroh](https://www.iroh.computer)
  (société n0). Ils voient l'identifiant public de votre appareil et son
  adresse IP, comme tout service Internet ; quand une connexion directe est
  impossible, un relais transmet les données, qui restent chiffrées et
  illisibles pour lui.
- **Mises à jour** : la version du Microsoft Store est mise à jour par le Store.
  Les anciennes versions téléchargées depuis GitHub demandaient à GitHub si une
  nouvelle version existait (GitHub voyait alors votre adresse IP).

## Aucune publicité, aucun suivi

Pas de publicité, pas de statistiques d'utilisation, pas de traceurs.

## Supprimer vos données

Désinstallez l'application : la version du Microsoft Store efface alors ses
données. Pour une ancienne version téléchargée depuis GitHub, supprimez aussi
le dossier `%APPDATA%\TransfertFichier`.

## Contact

Pour toute question : ouvrez une demande sur
<https://github.com/Anthoo06/Files-Transfer/issues>.
