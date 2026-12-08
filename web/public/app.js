'use strict';
// Transfert Fichier : client web
// Déroulé d'un transfert :
//   0. Demande      l'expéditeur propose un fichier (nom, taille)
//   1. Acceptation  le destinataire accepte et choisit où l'enregistrer
//   2. Connexion    WebRTC pair-à-pair, sinon relais par le serveur
//   3. Transfert    envoi en flux par morceaux, écrit directement sur le disque
//   4. Terminé      le destinataire confirme que tout est écrit

const $ = (id) => document.getElementById(id);

const P2P_CHUNK = 64 * 1024;           // taille d'un message WebRTC
const RELAY_CHUNK = 512 * 1024;        // taille d'un message relayé (< 1 Mo, limite serveur)
const READ_BLOCK = 4 * 1024 * 1024;    // lecture disque par blocs de 4 Mo
const WINDOW = 16 * 1024 * 1024;       // octets envoyés non confirmés au maximum
const ACK_EVERY = 2 * 1024 * 1024;     // le destinataire confirme tous les 2 Mo écrits
const P2P_TIMEOUT = 12000;             // délai avant de basculer sur le relais
const MEMORY_WARN = 1024 * 1024 * 1024;

const ICE = {
  iceServers: [
    { urls: 'stun:stun.l.google.com:19302' },
    { urls: 'stun:stun.cloudflare.com:3478' },
  ],
};

const state = {
  ws: null,
  me: null,
  token: localStorage.getItem('tf-token'),
  connected: false,
  friends: [],
  requestsIn: [],
  requestsOut: [],
  selected: null,
  transfers: new Map(),
  reconnectDelay: 1000,
};

// ---------------------------------------------------------------- Utilitaires

function fmtSize(n) {
  const u = ['o', 'Ko', 'Mo', 'Go', 'To'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i && n < 10 ? 1 : 0)} ${u[i]}`;
}

function fmtTime(s) {
  if (!isFinite(s) || s < 0) return '';
  s = Math.round(s);
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min ${s % 60} s`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}

function newId() {
  const b = crypto.getRandomValues(new Uint8Array(8));
  return Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
}

function toast(msg, err = false) {
  if (!msg) return;
  const el = document.createElement('div');
  el.className = 'toast' + (err ? ' err' : '');
  el.textContent = msg;
  $('toasts').append(el);
  setTimeout(() => el.remove(), 4500);
}

function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  Object.assign(e, props);
  e.append(...children);
  return e;
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---------------------------------------------------------------- Connexion au serveur

function connect() {
  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  const ws = new WebSocket(`${proto}://${location.host}/ws`);
  ws.binaryType = 'arraybuffer';
  state.ws = ws;

  ws.onopen = () => {
    state.reconnectDelay = 1000;
    if (state.token) send({ t: 'resume', token: state.token });
    else showAuth();
  };

  ws.onmessage = (ev) => {
    if (typeof ev.data !== 'string') return onRelayChunk(ev.data);
    let msg;
    try { msg = JSON.parse(ev.data); } catch { return; }
    onServer(msg);
  };

  ws.onclose = () => {
    if (state.ws !== ws) return;
    state.connected = false;
    renderConn();
    // Les transferts relayés dépendent du serveur : ils échouent
    for (const T of state.transfers.values()) {
      if (T.mode === 'relay' && isActive(T)) fail(T, 'Connexion au serveur perdue');
    }
    if (state.replaced) return;
    setTimeout(connect, state.reconnectDelay);
    state.reconnectDelay = Math.min(state.reconnectDelay * 2, 15000);
  };
}

function send(msg) {
  if (state.ws && state.ws.readyState === WebSocket.OPEN) {
    state.ws.send(JSON.stringify(msg));
    return true;
  }
  return false;
}

function signal(to, data) {
  if (!send({ t: 'signal', to, data })) {
    const T = state.transfers.get(data.id);
    if (T && isActive(T) && T.mode !== 'p2p') fail(T, 'Serveur injoignable');
  }
}

function onServer(msg) {
  switch (msg.t) {
    case 'auth-ok':
      state.me = msg.user;
      state.token = msg.token;
      state.connected = true;
      localStorage.setItem('tf-token', msg.token);
      showApp();
      break;
    case 'auth-error':
      if (msg.expired) {
        state.token = null;
        localStorage.removeItem('tf-token');
      }
      showAuth(msg.msg);
      break;
    case 'state':
      state.friends = msg.friends;
      state.requestsIn = msg.requestsIn;
      state.requestsOut = msg.requestsOut;
      renderFriends();
      break;
    case 'presence': {
      const f = state.friends.find((x) => x.name === msg.user);
      if (f) f.online = msg.online;
      renderFriends();
      break;
    }
    case 'signal':
      onSignal(msg.from, msg.data);
      break;
    case 'signal-fail': {
      const T = state.transfers.get(msg.id);
      if (T && isActive(T)) fail(T, msg.msg);
      break;
    }
    case 'relay-ready': {
      const T = state.transfers.get(msg.id);
      if (T && isActive(T)) {
        T.mode = 'relay';
        setStatus(T, 'transferring');
        pump(T);
      }
      break;
    }
    case 'replaced':
      state.replaced = true;
      toast("Session ouverte dans un autre onglet ou appareil", true);
      showAuth('Session ouverte ailleurs. Rechargez la page pour revenir ici.');
      break;
    case 'info':
      toast(msg.msg);
      break;
    case 'error':
      toast(msg.msg, true);
      break;
  }
}

// ---------------------------------------------------------------- Transferts : commun

// statuts : waiting, incoming, accepted, connecting, transferring, done, declined, cancelled, error
const STEP = { waiting: 1, incoming: 1, accepted: 2, connecting: 2, transferring: 3, done: 4 };

function isActive(T) {
  return !['done', 'declined', 'cancelled', 'error'].includes(T.status);
}

function setStatus(T, status, text) {
  if (['declined', 'cancelled', 'error'].includes(status) && T.failStep === undefined) {
    T.failStep = STEP[T.status] ?? 1; // étape où le déroulé s'est arrêté
  }
  T.status = status;
  if (text !== undefined) T.statusText = text;
  if (status === 'transferring' && !T.startTime) {
    T.startTime = performance.now();
    T.speedRef = { t: T.startTime, b: 0 };
  }
  render(T);
  updateUnloadGuard();
}

function cleanup(T) {
  clearTimeout(T.p2pTimer);
  if (T.dc) try { T.dc.close(); } catch {}
  if (T.pc) try { T.pc.close(); } catch {}
  T.dc = T.pc = null;
  if (T.mode === 'relay') send({ t: 'relay-close', id: T.id });
  wake(T);
}

function fail(T, reason) {
  if (!isActive(T)) return;
  cleanup(T);
  if (T.writable) T.writable.abort().catch(() => {});
  T.chunks = null;
  setStatus(T, 'error', reason || 'Échec du transfert');
}

function cancel(T, reason = 'Annulé') {
  if (!isActive(T)) return;
  signal(T.peer, { kind: 'cancel', id: T.id, reason: `Annulé par ${state.me}` });
  cleanup(T);
  if (T.writable) T.writable.abort().catch(() => {});
  T.chunks = null;
  setStatus(T, 'cancelled', reason);
}

// Message de contrôle pendant le transfert : par le canal P2P si ouvert, sinon par le serveur
function control(T, obj) {
  obj.id = T.id;
  if (T.mode === 'p2p' && T.dc && T.dc.readyState === 'open') T.dc.send(JSON.stringify(obj));
  else signal(T.peer, obj);
}

function wake(T) {
  const w = T.wake;
  T.wake = null;
  if (w) w();
}

// Attend un réveil (accusé, tampon vidé) ou 50 ms
function nap(T) {
  return new Promise((r) => {
    T.wake = r;
    setTimeout(r, 50);
  });
}

function newPeer(T) {
  const pc = new RTCPeerConnection(ICE);
  pc.onicecandidate = (e) => {
    if (e.candidate) signal(T.peer, { kind: 'ice', id: T.id, candidate: e.candidate });
  };
  pc.onconnectionstatechange = () => {
    if (pc.connectionState === 'failed' && T.pc === pc) {
      if (T.status === 'transferring' && T.mode === 'p2p') fail(T, 'Connexion directe perdue');
      else if (T.dir === 'out' && T.status === 'connecting') fallbackRelay(T);
    }
  };
  T.pc = pc;
  return pc;
}

// ---------------------------------------------------------------- Envoi

function sendFiles(friend, files) {
  for (const file of files) {
    const T = {
      id: newId(),
      dir: 'out',
      peer: friend,
      name: file.name,
      size: file.size,
      file,
      sent: 0,
      acked: 0,
      status: 'waiting',
      statusText: `En attente de l'acceptation de ${friend}…`,
    };
    state.transfers.set(T.id, T);
    render(T);
    signal(friend, { kind: 'offer', id: T.id, name: file.name, size: file.size, mime: file.type });
  }
  updateUnloadGuard();
}

async function startP2P(T) {
  setStatus(T, 'connecting', 'Connexion directe en cours…');
  const pc = newPeer(T);
  const dc = pc.createDataChannel('file', { ordered: true });
  dc.binaryType = 'arraybuffer';
  dc.bufferedAmountLowThreshold = 1024 * 1024;
  dc.onbufferedamountlow = () => wake(T);
  dc.onmessage = (e) => {
    try { onControl(T, JSON.parse(e.data)); } catch {}
  };
  dc.onopen = () => {
    if (T.status !== 'connecting') return;
    clearTimeout(T.p2pTimer);
    T.mode = 'p2p';
    T.dc = dc;
    setStatus(T, 'transferring');
    pump(T);
  };
  T.p2pTimer = setTimeout(() => {
    if (T.status === 'connecting') fallbackRelay(T);
  }, P2P_TIMEOUT);

  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  signal(T.peer, { kind: 'sdp', id: T.id, sdp: pc.localDescription });
}

function fallbackRelay(T) {
  if (T.status !== 'connecting' || T.relayRequested) return;
  T.relayRequested = true;
  clearTimeout(T.p2pTimer);
  if (T.pc) try { T.pc.close(); } catch {}
  T.pc = null;
  T.statusText = 'Connexion directe impossible, passage par le relais…';
  render(T);
  send({ t: 'relay-open', id: T.id, to: T.peer });
}

async function pump(T) {
  const idBytes = new TextEncoder().encode(T.id);
  const chunkSize = T.mode === 'p2p' ? P2P_CHUNK : RELAY_CHUNK;
  try {
    while (T.sent < T.size) {
      const end = Math.min(T.sent + READ_BLOCK, T.size);
      const block = new Uint8Array(await T.file.slice(T.sent, end).arrayBuffer());
      for (let off = 0; off < block.length; off += chunkSize) {
        // Contrôle de flux : fenêtre d'accusés + tampons d'envoi
        while (
          T.status === 'transferring' &&
          (T.sent - T.acked >= WINDOW ||
            (T.mode === 'p2p' && T.dc && T.dc.bufferedAmount > 4 * 1024 * 1024) ||
            (T.mode === 'relay' && state.ws.bufferedAmount > 4 * 1024 * 1024))
        ) {
          await nap(T);
        }
        if (T.status !== 'transferring') return;

        const piece = block.subarray(off, Math.min(off + chunkSize, block.length));
        if (T.mode === 'p2p') {
          T.dc.send(piece);
        } else {
          if (state.ws.readyState !== WebSocket.OPEN) return fail(T, 'Connexion au serveur perdue');
          const frame = new Uint8Array(idBytes.length + piece.length);
          frame.set(idBytes, 0);
          frame.set(piece, idBytes.length);
          state.ws.send(frame);
        }
        T.sent += piece.length;
        renderProgress(T);
      }
    }
    if (T.status !== 'transferring') return;
    control(T, { kind: 'eof' });
    T.statusText = 'Finalisation chez le destinataire…';
    renderProgress(T);
  } catch (e) {
    console.error(e);
    fail(T, "Erreur pendant l'envoi : " + (e.message || e));
  }
}

// ---------------------------------------------------------------- Réception

async function acceptIncoming(T) {
  // Le sélecteur de fichier doit être ouvert directement depuis le clic
  try {
    if (window.showSaveFilePicker) {
      const handle = await window.showSaveFilePicker({ suggestedName: T.name });
      T.writable = await handle.createWritable();
    } else {
      if (T.size > MEMORY_WARN &&
          !confirm(`Ce navigateur ne peut pas écrire directement sur le disque : le fichier (${fmtSize(T.size)}) sera gardé en mémoire avant d'être téléchargé. Pour les très gros fichiers, utilisez Chrome ou Edge. Continuer ?`)) {
        return;
      }
      T.chunks = [];
    }
  } catch (e) {
    if (e.name === 'AbortError') return; // l'utilisateur a fermé le sélecteur
    return toast("Impossible d'ouvrir le fichier de destination : " + e.message, true);
  }
  if (!isActive(T)) {
    if (T.writable) T.writable.abort().catch(() => {});
    return;
  }
  T.received = 0;
  T.written = 0;
  T.lastAck = 0;
  T.writeChain = Promise.resolve();
  setStatus(T, 'accepted', 'Connexion en cours…');
  signal(T.peer, { kind: 'accept', id: T.id });
}

function declineIncoming(T) {
  signal(T.peer, { kind: 'decline', id: T.id });
  setStatus(T, 'declined', 'Refusé');
}

async function onRemoteSdp(T, sdp) {
  if (sdp.type === 'offer') {
    // Côté destinataire
    const pc = newPeer(T);
    pc.ondatachannel = (e) => {
      const dc = e.channel;
      dc.binaryType = 'arraybuffer';
      T.dc = dc;
      dc.onopen = () => {
        if (T.mode === 'relay') return;
        T.mode = 'p2p';
        setStatus(T, 'transferring');
      };
      dc.onmessage = (ev) => {
        if (typeof ev.data === 'string') {
          try { onControl(T, JSON.parse(ev.data)); } catch {}
        } else {
          onData(T, ev.data);
        }
      };
    };
    await pc.setRemoteDescription(sdp);
    await flushIce(T);
    const answer = await pc.createAnswer();
    await pc.setLocalDescription(answer);
    signal(T.peer, { kind: 'sdp', id: T.id, sdp: pc.localDescription });
  } else if (T.pc) {
    await T.pc.setRemoteDescription(sdp);
    await flushIce(T);
  }
}

async function flushIce(T) {
  const list = T.pendingIce || [];
  T.pendingIce = [];
  for (const c of list) {
    try { await T.pc.addIceCandidate(c); } catch {}
  }
}

function onRelayChunk(buf) {
  if (buf.byteLength < 16) return;
  const id = new TextDecoder().decode(new Uint8Array(buf, 0, 16));
  const T = state.transfers.get(id);
  if (!T || T.dir !== 'in' || T.mode !== 'relay') return;
  onData(T, new Uint8Array(buf, 16));
}

function onData(T, data) {
  if (T.status !== 'transferring') return;
  const len = data.byteLength;
  T.received += len;
  if (T.received > T.size) return fail(T, 'Données reçues invalides');
  T.writeChain = T.writeChain
    .then(async () => {
      if (!isActive(T)) return;
      if (T.writable) await T.writable.write(data);
      else T.chunks.push(new Blob([data]));
      T.written += len;
      if (T.written - T.lastAck >= ACK_EVERY) {
        T.lastAck = T.written;
        control(T, { kind: 'ack', bytes: T.written });
      }
      renderProgress(T);
    })
    .catch((e) => fail(T, "Erreur d'écriture : " + (e.message || e)));
}

async function finishIncoming(T) {
  T.statusText = 'Enregistrement…';
  renderProgress(T);
  await T.writeChain;
  if (!isActive(T)) return;
  if (T.written !== T.size) return fail(T, `Fichier incomplet (${fmtSize(T.written)} / ${fmtSize(T.size)})`);
  try {
    if (T.writable) {
      await T.writable.close();
      T.writable = null;
    } else {
      const blob = new Blob(T.chunks, { type: T.mime || 'application/octet-stream' });
      T.chunks = null;
      T.url = URL.createObjectURL(blob);
      const a = el('a', { href: T.url, download: T.name });
      document.body.append(a);
      a.click();
      a.remove();
    }
  } catch (e) {
    return fail(T, "Erreur à l'enregistrement : " + e.message);
  }
  control(T, { kind: 'done' });
  cleanupSoon(T);
  setStatus(T, 'done', T.url ? `Reçu de ${T.peer} (téléchargé)` : `Reçu de ${T.peer} et enregistré`);
}

// Laisse le temps au message « done » de partir avant de fermer le canal
function cleanupSoon(T) {
  setTimeout(() => cleanup(T), 1500);
}

// ---------------------------------------------------------------- Signaux entrants

function onSignal(from, data) {
  let T = state.transfers.get(data.id);

  if (data.kind === 'offer') {
    if (T) return;
    T = {
      id: data.id,
      dir: 'in',
      peer: from,
      name: String(data.name || 'fichier').replace(/[\\/:*?"<>|]/g, '_'),
      size: Number(data.size) || 0,
      mime: data.mime,
      status: 'incoming',
      statusText: `${from} veut vous envoyer ce fichier`,
    };
    state.transfers.set(T.id, T);
    render(T);
    toast(`${from} veut vous envoyer « ${T.name} » (${fmtSize(T.size)})`);
    notify(`${from} vous envoie un fichier`, `${T.name} (${fmtSize(T.size)})`);
    return;
  }

  if (!T || T.peer !== from) return;

  switch (data.kind) {
    case 'accept':
      if (T.dir === 'out' && T.status === 'waiting') startP2P(T).catch((e) => fail(T, e.message));
      break;
    case 'decline':
      if (isActive(T)) setStatus(T, 'declined', `${from} a refusé`);
      break;
    case 'cancel':
      if (isActive(T)) {
        cleanup(T);
        if (T.writable) T.writable.abort().catch(() => {});
        setStatus(T, 'cancelled', data.reason || 'Annulé');
      }
      break;
    case 'sdp':
      onRemoteSdp(T, data.sdp).catch((e) => console.warn('SDP', e));
      break;
    case 'ice':
      if (T.pc && T.pc.remoteDescription) T.pc.addIceCandidate(data.candidate).catch(() => {});
      else (T.pendingIce ||= []).push(data.candidate);
      break;
    case 'relay':
      // L'expéditeur bascule sur le relais du serveur
      if (T.dir === 'in' && (T.status === 'accepted' || (T.status === 'transferring' && !T.received))) {
        if (T.pc) try { T.pc.close(); } catch {}
        T.pc = T.dc = null;
        T.mode = 'relay';
        setStatus(T, 'transferring');
      }
      break;
    default:
      onControl(T, data);
  }
}

// Messages de contrôle (par WebRTC ou relais)
function onControl(T, msg) {
  switch (msg.kind) {
    case 'ack':
      if (T.dir === 'out') {
        T.acked = Math.max(T.acked, Number(msg.bytes) || 0);
        renderProgress(T);
        wake(T);
      }
      break;
    case 'eof':
      if (T.dir === 'in' && T.status === 'transferring') finishIncoming(T);
      break;
    case 'done':
      if (T.dir === 'out' && isActive(T)) {
        T.acked = T.size;
        cleanupSoon(T);
        setStatus(T, 'done', `Envoyé à ${T.peer}`);
      }
      break;
  }
}

function notify(title, body) {
  if (document.hasFocus() || !('Notification' in window)) return;
  if (Notification.permission === 'granted') new Notification(title, { body, icon: 'icon.svg' });
}

// ---------------------------------------------------------------- Rendu

function showAuth(error = '') {
  $('app').classList.add('hidden');
  $('auth').classList.remove('hidden');
  $('auth-error').textContent = error || '';
  $('auth-submit').disabled = false;
}

function showApp() {
  $('auth').classList.add('hidden');
  $('app').classList.remove('hidden');
  $('me-name').textContent = state.me;
  renderConn();
  if ('Notification' in window && Notification.permission === 'default') Notification.requestPermission();
}

function renderConn() {
  $('conn-dot').classList.toggle('on', state.connected);
  $('conn-dot').title = state.connected ? 'Connecté' : 'Reconnexion…';
}

function renderFriends() {
  // Demandes reçues
  const inList = $('requests-in');
  inList.replaceChildren(
    ...state.requestsIn.map((name) =>
      el('li', {},
        el('span', { className: 'name', textContent: name }),
        el('button', { className: 'btn ok small', textContent: 'Accepter', onclick: () => send({ t: 'friend-accept', user: name }) }),
        el('button', { className: 'btn ghost small', textContent: '✕', title: 'Refuser', onclick: () => send({ t: 'friend-decline', user: name }) }),
      ),
    ),
  );
  $('requests-in-box').classList.toggle('hidden', !state.requestsIn.length);

  // Invitations envoyées
  $('requests-out').replaceChildren(
    ...state.requestsOut.map((name) =>
      el('li', {},
        el('span', { className: 'name muted', textContent: name }),
        el('button', { className: 'btn ghost small', textContent: 'Annuler', onclick: () => send({ t: 'friend-remove', user: name }) }),
      ),
    ),
  );
  $('requests-out-box').classList.toggle('hidden', !state.requestsOut.length);

  // Amis (en ligne d'abord)
  const friends = [...state.friends].sort((a, b) => b.online - a.online || a.name.localeCompare(b.name));
  $('friends').replaceChildren(
    ...friends.map((f) => {
      const li = el('li', { className: state.selected === f.name ? 'selected' : '' },
        el('span', { className: 'dot' + (f.online ? ' on' : '') }),
        el('span', { className: 'name', textContent: f.name }),
        el('button', {
          className: 'btn ghost small remove', textContent: '✕', title: 'Retirer cet ami',
          onclick: (e) => {
            e.stopPropagation();
            if (confirm(`Retirer ${f.name} de vos amis ?`)) send({ t: 'friend-remove', user: f.name });
          },
        }),
      );
      li.onclick = () => { state.selected = f.name; renderFriends(); };
      return li;
    }),
  );
  $('no-friends').classList.toggle('hidden', state.friends.length > 0);

  // Panneau d'envoi
  const sel = state.friends.find((f) => f.name === state.selected);
  if (!sel) state.selected = null;
  $('send-empty').classList.toggle('hidden', !!sel);
  $('send-ready').classList.toggle('hidden', !sel);
  if (sel) {
    $('target-name').textContent = sel.name;
    $('target-offline').classList.toggle('hidden', sel.online);
    $('drop').style.opacity = sel.online ? '' : '.5';
  }
}

function render(T) {
  let li = T.el;
  if (!li) {
    li = $('transfer-tpl').content.firstElementChild.cloneNode(true);
    T.el = li;
    li.querySelector('.tr-dir').textContent = T.dir === 'out' ? '↑' : '↓';
    li.querySelector('.tr-dir').title = T.dir === 'out' ? 'Envoi' : 'Réception';
    li.querySelector('.tr-name').textContent = T.name;
    $('transfers').prepend(li);
  }
  $('no-transfers').classList.toggle('hidden', state.transfers.size > 0);

  const failed = ['declined', 'cancelled', 'error'].includes(T.status);
  li.classList.toggle('failed', failed);
  li.classList.toggle('complete', T.status === 'done');
  li.classList.toggle('incoming', T.status === 'incoming');

  // Étapes du déroulé
  const step = failed ? T.failStep : STEP[T.status];
  li.querySelectorAll('.steps li').forEach((s, i) => {
    s.classList.toggle('done', i < step || T.status === 'done');
    s.classList.toggle('current', i === step && T.status !== 'done');
  });

  // Boutons
  const actions = li.querySelector('.tr-actions');
  actions.replaceChildren();
  if (T.status === 'incoming') {
    actions.append(
      el('button', { className: 'btn ok small', textContent: 'Accepter', onclick: () => acceptIncoming(T) }),
      el('button', { className: 'btn ghost small', textContent: 'Refuser', onclick: () => declineIncoming(T) }),
    );
  } else if (isActive(T)) {
    actions.append(el('button', { className: 'btn danger small', textContent: 'Annuler', onclick: () => cancel(T) }));
  } else if (T.url) {
    actions.append(el('a', { className: 'btn small', textContent: 'Télécharger', href: T.url, download: T.name }));
  }
  renderProgress(T);
}

function renderProgress(T) {
  const li = T.el;
  if (!li) return;
  const done = T.dir === 'out' ? T.acked : T.written || 0;
  const pct = T.status === 'done' ? 100 : T.size ? (done / T.size) * 100 : 0;
  li.querySelector('.bar-fill').style.width = pct.toFixed(1) + '%';

  const who = T.dir === 'out' ? `à ${T.peer}` : `de ${T.peer}`;
  const mode = T.mode === 'p2p' ? ' · direct' : T.mode === 'relay' ? ' · via relais' : '';
  li.querySelector('.tr-meta').textContent = `${fmtSize(T.size)} ${who}${mode}`;

  let text = T.statusText || '';
  if (T.status === 'transferring') {
    const now = performance.now();
    const moved = T.dir === 'out' ? T.sent : T.written;
    if (now - T.speedRef.t > 1000) {
      const inst = (moved - T.speedRef.b) / ((now - T.speedRef.t) / 1000);
      T.speed = T.speed ? T.speed * 0.6 + inst * 0.4 : inst;
      T.speedRef = { t: now, b: moved };
    }
    if (!(T.dir === 'out' && T.sent >= T.size) && !(T.dir === 'in' && T.statusText === 'Enregistrement…')) {
      text = `${fmtSize(done)} / ${fmtSize(T.size)} · ${pct.toFixed(1)} %`;
      if (T.speed) text += ` · ${fmtSize(T.speed)}/s · reste ${fmtTime((T.size - done) / T.speed)}`;
    }
  } else if (T.status === 'done' && T.startTime) {
    const secs = (performance.now() - T.startTime) / 1000;
    text = `${T.statusText} · ${fmtTime(secs) || '< 1 s'}`;
  }
  li.querySelector('.tr-status').textContent = text;
}

// Rafraîchit vitesse/temps restant même sans nouvel événement
setInterval(() => {
  for (const T of state.transfers.values()) if (T.status === 'transferring') renderProgress(T);
}, 1000);

function updateUnloadGuard() {
  const busy = [...state.transfers.values()].some((T) => isActive(T) && T.status !== 'incoming');
  window.onbeforeunload = busy ? (e) => { e.preventDefault(); return ''; } : null;
}

// ---------------------------------------------------------------- Événements de l'interface

let authMode = 'login';
document.querySelectorAll('.tab').forEach((tab) => {
  tab.onclick = () => {
    authMode = tab.dataset.mode;
    document.querySelectorAll('.tab').forEach((t) => t.classList.toggle('active', t === tab));
    $('auth-submit').textContent = authMode === 'login' ? 'Se connecter' : 'Créer mon compte';
    $('auth-pass').autocomplete = authMode === 'login' ? 'current-password' : 'new-password';
    $('auth-error').textContent = '';
  };
});

$('auth-form').onsubmit = (e) => {
  e.preventDefault();
  if (state.replaced) return location.reload();
  $('auth-error').textContent = '';
  const ok = send({ t: authMode, user: $('auth-user').value.trim(), pass: $('auth-pass').value });
  if (!ok) $('auth-error').textContent = 'Serveur injoignable, nouvelle tentative…';
};

$('logout').onclick = () => {
  if (window.onbeforeunload && !confirm('Des transferts sont en cours. Se déconnecter quand même ?')) return;
  for (const T of state.transfers.values()) if (isActive(T)) cancel(T);
  send({ t: 'logout', token: state.token });
  localStorage.removeItem('tf-token');
  state.token = null;
  state.me = null;
  state.friends = [];
  state.selected = null;
  $('auth-pass').value = '';
  showAuth();
};

$('add-friend').onsubmit = (e) => {
  e.preventDefault();
  const name = $('add-friend-name').value.trim();
  if (!name) return;
  send({ t: 'friend-add', user: name });
  $('add-friend-name').value = '';
};

function trySend(files) {
  const f = state.friends.find((x) => x.name === state.selected);
  if (!f) return;
  if (!f.online) return toast(`${f.name} est hors ligne`, true);
  const list = [...files].filter((x) => x.size > 0 || x.type);
  if (list.length) sendFiles(f.name, list);
}

$('file-input').onchange = (e) => {
  trySend(e.target.files);
  e.target.value = '';
};

const drop = $('drop');
drop.ondragover = (e) => { e.preventDefault(); drop.classList.add('over'); };
drop.ondragleave = () => drop.classList.remove('over');
drop.ondrop = (e) => {
  e.preventDefault();
  drop.classList.remove('over');
  trySend(e.dataTransfer.files);
};

$('clear-done').onclick = () => {
  for (const [id, T] of state.transfers) {
    if (!isActive(T)) {
      T.el.remove();
      if (T.url) URL.revokeObjectURL(T.url);
      state.transfers.delete(id);
    }
  }
  $('no-transfers').classList.toggle('hidden', state.transfers.size > 0);
};

// Serveurs STUN/TURN éventuellement configurés côté serveur (variable ICE_SERVERS)
fetch('config.json')
  .then((r) => r.json())
  .then((cfg) => { if (Array.isArray(cfg.iceServers) && cfg.iceServers.length) ICE.iceServers = cfg.iceServers; })
  .catch(() => {})
  .finally(connect);
