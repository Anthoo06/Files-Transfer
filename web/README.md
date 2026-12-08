# Transfert Fichier

Application pour envoyer des fichiers **de n'importe quelle taille** à vos amis qui ont aussi l'application.

- Comptes avec mot de passe, liste d'amis, invitations et présence en ligne
- Transfert **pair-à-pair direct** (WebRTC) : le fichier ne passe pas par le serveur
- **Relais de secours** automatique si la connexion directe échoue (pare-feu, réseau d'entreprise…) : le serveur fait passer le flux sans rien stocker
- Le fichier est lu et écrit **par morceaux, directement sur le disque**, donc pas de limite de taille
- Contrôle de flux, barre de progression, vitesse, temps restant, annulation

## Déroulé d'un transfert

```
Demande ──► Acceptation ──► Connexion ──► Transfert ──► Terminé
  │             │               │              │            │
  expéditeur    destinataire    WebRTC direct  morceaux     le destinataire
  propose le    accepte et      (12 s max)     + accusés    confirme que tout
  fichier       choisit où      sinon relais   de réception est écrit sur
                enregistrer     du serveur                  le disque
```

Chaque transfert affiche ces 5 étapes dans l'interface. Le destinataire peut **refuser**, et chacun peut **annuler** à tout moment.

## Lancer

Il faut [Node.js](https://nodejs.org) 18 ou plus récent.

```powershell
npm install
```

```powershell
npm start
```

Puis ouvrez http://localhost:3000, créez un compte, et ajoutez vos amis par leur nom d'utilisateur.

## Utiliser avec des amis

Tout le monde doit se connecter au **même serveur**.

| Situation | Que faire |
|---|---|
| Même réseau (maison, Wi-Fi) | Vos amis ouvrent l'adresse « Réseau local » affichée au démarrage (ex. `http://192.168.1.20:3000`) |
| Par Internet | Mettez le serveur en ligne (VPS, Render, Railway…) ou exposez-le avec un tunnel HTTPS, par exemple `cloudflared tunnel --url http://localhost:3000` |

### Important : HTTPS et gros fichiers

L'écriture directe sur le disque (qui permet les fichiers de plusieurs Go) utilise l'API *File System Access* : elle n'existe que dans **Chrome, Edge et Opera**, et seulement en **HTTPS ou sur `localhost`**.

Sinon (Firefox, Safari, ou adresse `http://192.168…`), le fichier reçu est gardé en mémoire puis téléchargé à la fin : ça marche, mais la taille est limitée par la RAM du destinataire. L'application prévient avant au-delà de 1 Go.

Pour du HTTPS sans tunnel, donnez un certificat au serveur :

```powershell
$env:TLS_CERT="cert.pem"; $env:TLS_KEY="key.pem"; npm start
```

## Options (variables d'environnement)

| Variable | Rôle | Défaut |
|---|---|---|
| `PORT` | Port d'écoute | `3000` |
| `HOST` | Interface d'écoute | `0.0.0.0` |
| `TLS_CERT`, `TLS_KEY` | Certificat et clé pour servir en HTTPS | — |
| `ICE_SERVERS` | Serveurs STUN/TURN en JSON, ex. `[{"urls":"turn:mon-turn:3478","username":"u","credential":"p"}]` | STUN publics Google et Cloudflare |

## Structure

```
server.js          serveur : comptes, amis, signalisation WebRTC, relais
public/index.html  interface
public/app.js      logique client et déroulé des transferts
public/app.css     style (clair et sombre)
data/db.json       comptes et amis (créé au premier lancement)
```

## Limites actuelles

- Un transfert interrompu (fermeture de l'onglet, coupure réseau) doit être recommencé depuis le début.
- Le destinataire doit avoir l'application ouverte : il n'y a pas de dépôt hors ligne.
- Une seule session par compte à la fois : se connecter ailleurs déconnecte la session précédente.
