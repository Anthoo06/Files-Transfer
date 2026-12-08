// Serveur de Transfert Fichier
// - Sert l'interface web (dossier public/)
// - Gère comptes, amis et présence en ligne
// - Signalisation WebRTC entre amis (connexion pair-à-pair directe)
// - Relais de secours en flux continu (aucun fichier n'est stocké sur le serveur)

const http = require('http');
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { WebSocketServer } = require('ws');

const PORT = Number(process.env.PORT) || 3000;
const HOST = process.env.HOST || '0.0.0.0';
const DATA_DIR = path.join(__dirname, 'data');
const DB_FILE = path.join(DATA_DIR, 'db.json');
const PUBLIC_DIR = path.join(__dirname, 'public');

const USERNAME_RE = /^[a-zA-Z0-9_.-]{3,20}$/;
const ID_RE = /^[a-f0-9]{16}$/;
const ID_LEN = 16;

// ---------------------------------------------------------------- Base de données (JSON)

let db = { users: {}, tokens: {} };
try {
  db = JSON.parse(fs.readFileSync(DB_FILE, 'utf8'));
} catch {
  fs.mkdirSync(DATA_DIR, { recursive: true });
}

let saveTimer = null;
function saveDb() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    const tmp = DB_FILE + '.tmp';
    fs.writeFileSync(tmp, JSON.stringify(db, null, 2));
    fs.renameSync(tmp, DB_FILE);
  }, 200);
}

function hashPassword(pass, salt) {
  return crypto.scryptSync(pass, salt, 64).toString('hex');
}

function newToken(key) {
  const token = crypto.randomBytes(32).toString('hex');
  db.tokens[token] = key;
  saveDb();
  return token;
}

// ---------------------------------------------------------------- Connexions

const online = new Map(); // clé utilisateur -> ws
const relays = new Map(); // id transfert -> { from, to }

function send(ws, msg) {
  if (ws && ws.readyState === ws.OPEN) ws.send(JSON.stringify(msg));
}

function areFriends(a, b) {
  return !!db.users[a] && db.users[a].friends.includes(b);
}

function displayName(key) {
  return db.users[key] ? db.users[key].name : key;
}

function sendState(key) {
  const u = db.users[key];
  const ws = online.get(key);
  if (!u || !ws) return;
  send(ws, {
    t: 'state',
    friends: u.friends.map((f) => ({ name: displayName(f), online: online.has(f) })),
    requestsIn: u.requestsIn.map(displayName),
    requestsOut: u.requestsOut.map(displayName),
  });
}

function broadcastPresence(key, isOnline) {
  const u = db.users[key];
  if (!u) return;
  for (const f of u.friends) {
    send(online.get(f), { t: 'presence', user: u.name, online: isOnline });
  }
}

function attach(ws, key) {
  const prev = online.get(key);
  if (prev && prev !== ws) {
    send(prev, { t: 'replaced' });
    prev.userKey = null; // l'ancienne connexion ne doit plus rien nettoyer
    cleanupRelays(key, 'Connexion ouverte ailleurs');
    prev.close();
  }
  ws.userKey = key;
  online.set(key, ws);
  sendState(key);
  broadcastPresence(key, true);
}

function cleanupRelays(key, reason) {
  for (const [id, r] of relays) {
    if (r.from === key || r.to === key) {
      relays.delete(id);
      const other = r.from === key ? r.to : r.from;
      send(online.get(other), {
        t: 'signal',
        from: displayName(key),
        data: { kind: 'cancel', id, reason },
      });
    }
  }
}

// ---------------------------------------------------------------- Messages

function handle(ws, msg) {
  const me = ws.userKey;

  switch (msg.t) {
    case 'register': {
      const name = String(msg.user || '').trim();
      const pass = String(msg.pass || '');
      if (!USERNAME_RE.test(name))
        return send(ws, { t: 'auth-error', msg: "Nom invalide (3-20 caractères : lettres, chiffres, _ . -)" });
      if (pass.length < 6) return send(ws, { t: 'auth-error', msg: 'Mot de passe trop court (6 minimum)' });
      const key = name.toLowerCase();
      if (db.users[key]) return send(ws, { t: 'auth-error', msg: 'Ce nom est déjà pris' });
      const salt = crypto.randomBytes(16).toString('hex');
      db.users[key] = { name, salt, hash: hashPassword(pass, salt), friends: [], requestsIn: [], requestsOut: [] };
      const token = newToken(key);
      send(ws, { t: 'auth-ok', token, user: name });
      return attach(ws, key);
    }

    case 'login': {
      const key = String(msg.user || '').trim().toLowerCase();
      const u = db.users[key];
      const pass = String(msg.pass || '');
      const ok =
        u &&
        crypto.timingSafeEqual(Buffer.from(hashPassword(pass, u.salt), 'hex'), Buffer.from(u.hash, 'hex'));
      if (!ok) return send(ws, { t: 'auth-error', msg: 'Identifiants incorrects' });
      const token = newToken(key);
      send(ws, { t: 'auth-ok', token, user: u.name });
      return attach(ws, key);
    }

    case 'resume': {
      const key = db.tokens[String(msg.token || '')];
      if (!key || !db.users[key]) return send(ws, { t: 'auth-error', msg: '', expired: true });
      send(ws, { t: 'auth-ok', token: msg.token, user: db.users[key].name });
      return attach(ws, key);
    }

    case 'logout': {
      if (db.tokens[msg.token] === me) {
        delete db.tokens[msg.token];
        saveDb();
      }
      return ws.close();
    }
  }

  if (!me) return send(ws, { t: 'error', msg: 'Non connecté' });
  const meU = db.users[me];

  switch (msg.t) {
    case 'friend-add': {
      const key = String(msg.user || '').trim().toLowerCase();
      const other = db.users[key];
      if (!other) return send(ws, { t: 'error', msg: 'Utilisateur introuvable' });
      if (key === me) return send(ws, { t: 'error', msg: 'Vous ne pouvez pas vous ajouter vous-même' });
      if (meU.friends.includes(key)) return send(ws, { t: 'error', msg: 'Déjà dans vos amis' });
      if (meU.requestsIn.includes(key)) {
        // L'autre m'a déjà invité : on accepte directement
        return handle(ws, { t: 'friend-accept', user: other.name });
      }
      if (!meU.requestsOut.includes(key)) {
        meU.requestsOut.push(key);
        other.requestsIn.push(me);
        saveDb();
      }
      send(ws, { t: 'info', msg: `Demande envoyée à ${other.name}` });
      sendState(me);
      return sendState(key);
    }

    case 'friend-accept': {
      const key = String(msg.user || '').toLowerCase();
      const other = db.users[key];
      if (!other || !meU.requestsIn.includes(key)) return;
      meU.requestsIn = meU.requestsIn.filter((k) => k !== key);
      other.requestsOut = other.requestsOut.filter((k) => k !== me);
      meU.friends.push(key);
      other.friends.push(me);
      saveDb();
      sendState(me);
      return sendState(key);
    }

    case 'friend-decline':
    case 'friend-remove': {
      const key = String(msg.user || '').toLowerCase();
      const other = db.users[key];
      if (!other) return;
      for (const [a, b] of [[meU, key], [other, me]]) {
        a.friends = a.friends.filter((k) => k !== b);
        a.requestsIn = a.requestsIn.filter((k) => k !== b);
        a.requestsOut = a.requestsOut.filter((k) => k !== b);
      }
      saveDb();
      sendState(me);
      return sendState(key);
    }

    case 'signal': {
      // Relaie un message de contrôle (offre, SDP, ICE, accusés...) vers un ami
      const key = String(msg.to || '').toLowerCase();
      const data = msg.data;
      if (!data || typeof data !== 'object' || !ID_RE.test(String(data.id))) return;
      const target = online.get(key);
      if (!areFriends(me, key) || !target) {
        return send(ws, { t: 'signal-fail', id: data.id, msg: `${displayName(key)} n'est pas en ligne` });
      }
      if (data.kind === 'cancel' || data.kind === 'eof' || data.kind === 'decline') {
        if (data.kind !== 'eof') relays.delete(data.id);
      }
      return send(target, { t: 'signal', from: meU.name, data });
    }

    case 'relay-open': {
      // Le pair-à-pair a échoué : le serveur relaie le flux sans rien stocker
      const key = String(msg.to || '').toLowerCase();
      const id = String(msg.id || '');
      if (!ID_RE.test(id) || !areFriends(me, key) || !online.has(key)) {
        return send(ws, { t: 'signal-fail', id, msg: 'Relais impossible' });
      }
      relays.set(id, { from: me, to: key });
      send(online.get(key), { t: 'signal', from: meU.name, data: { kind: 'relay', id } });
      return send(ws, { t: 'relay-ready', id });
    }

    case 'relay-close': {
      const r = relays.get(String(msg.id));
      if (r && (r.from === me || r.to === me)) relays.delete(String(msg.id));
      return;
    }
  }
}

function handleBinary(ws, buf) {
  // Trame binaire = [16 octets id transfert ASCII][morceau de fichier]
  if (!ws.userKey || buf.length < ID_LEN) return;
  const id = buf.toString('latin1', 0, ID_LEN);
  const r = relays.get(id);
  if (!r || r.from !== ws.userKey) return;
  const target = online.get(r.to);
  if (target && target.readyState === target.OPEN) target.send(buf, { binary: true });
}

// ---------------------------------------------------------------- HTTP (fichiers statiques)

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
};

// ICE_SERVERS='[{"urls":"turn:mon-serveur:3478","username":"u","credential":"p"}]' pour ajouter un TURN
let iceServers = [];
try {
  if (process.env.ICE_SERVERS) iceServers = JSON.parse(process.env.ICE_SERVERS);
} catch {
  console.warn('ICE_SERVERS invalide, ignoré');
}

function onRequest(req, res) {
  let urlPath;
  try {
    urlPath = decodeURIComponent(new URL(req.url, 'http://x').pathname);
  } catch {
    res.writeHead(400);
    return res.end();
  }
  if (urlPath === '/config.json') {
    res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-cache' });
    return res.end(JSON.stringify({ iceServers }));
  }
  if (urlPath === '/') urlPath = '/index.html';
  const file = path.normalize(path.join(PUBLIC_DIR, urlPath));
  if (!file.startsWith(PUBLIC_DIR + path.sep)) {
    res.writeHead(403);
    return res.end();
  }
  fs.readFile(file, (err, content) => {
    if (err) {
      res.writeHead(404);
      return res.end('Introuvable');
    }
    res.writeHead(200, {
      'Content-Type': MIME[path.extname(file)] || 'application/octet-stream',
      'Cache-Control': 'no-cache',
    });
    res.end(content);
  });
}

// HTTPS facultatif : TLS_CERT et TLS_KEY = chemins vers le certificat et la clé
const server =
  process.env.TLS_CERT && process.env.TLS_KEY
    ? require('https').createServer(
        { cert: fs.readFileSync(process.env.TLS_CERT), key: fs.readFileSync(process.env.TLS_KEY) },
        onRequest,
      )
    : http.createServer(onRequest);
const scheme = process.env.TLS_CERT && process.env.TLS_KEY ? 'https' : 'http';

const wss = new WebSocketServer({ server, path: '/ws', maxPayload: 1024 * 1024 });

wss.on('connection', (ws) => {
  ws.isAlive = true;
  ws.on('pong', () => (ws.isAlive = true));

  ws.on('message', (raw, isBinary) => {
    if (isBinary) return handleBinary(ws, raw);
    let msg;
    try {
      msg = JSON.parse(raw.toString());
    } catch {
      return;
    }
    try {
      handle(ws, msg);
    } catch (e) {
      console.error('Erreur message', e);
    }
  });

  ws.on('close', () => {
    const key = ws.userKey;
    if (key && online.get(key) === ws) {
      online.delete(key);
      cleanupRelays(key, `${displayName(key)} s'est déconnecté`);
      broadcastPresence(key, false);
    }
  });
});

// Détection des connexions mortes
setInterval(() => {
  for (const ws of wss.clients) {
    if (!ws.isAlive) {
      ws.terminate();
      continue;
    }
    ws.isAlive = false;
    ws.ping();
  }
}, 30000);

server.listen(PORT, HOST, () => {
  console.log(`Transfert Fichier prêt : ${scheme}://localhost:${PORT}`);
  const nets = require('os').networkInterfaces();
  for (const list of Object.values(nets)) {
    for (const n of list || []) {
      if (n.family === 'IPv4' && !n.internal) console.log(`  Réseau local : ${scheme}://${n.address}:${PORT}`);
    }
  }
});
