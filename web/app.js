// NEXUS P2P Communication Client
// Enhanced with error handling, reconnection logic, and performance optimizations

const $ = id => document.getElementById(id);

// Toast notifications
const toast = (s, duration = 3000) => {
  const t = $('toast');
  t.textContent = s;
  t.classList.add('show');
  clearTimeout(window.toastTimer);
  window.toastTimer = setTimeout(() => t.classList.remove('show'), duration);
};

// Statistics tracking for diagnostics
const statsPrevious = new Map();

// Application state
const state = {
  ws: null,
  id: null,
  room: null,
  name: null,
  peers: new Map(),
  pcs: new Map(),
  mic: null,
  screen: null,
  micOn: false,
  sharing: false,
  joined: false,
  reconnecting: false,
  reconnectAttempts: 0,
  maxReconnectAttempts: 5,
  wsMessageQueue: [],
};

// ICE configuration (fallback until /api/ice is loaded).
let ice = {
  iceServers: [
    { urls: ["stun:stun.l.google.com:19302", "stun:stun.cloudflare.com:3478"] },
  ],
};

// Authentication
let authToken = localStorage.getItem('nexus_token') || null;
let authUser = null;

// Utilities
function apiBase() {
  const raw = $('serverUrl').value.trim();
  return raw
    .replace(/^wss:/, 'https:')
    .replace(/^ws:/, 'http:')
    .replace(/\/ws\/?$/, '')
    .replace(/\/$/, '');
}

// Debounce helper
function debounce(func, wait) {
  let timeout;
  return function executedFunction(...args) {
    const later = () => {
      clearTimeout(timeout);
      func(...args);
    };
    clearTimeout(timeout);
    timeout = setTimeout(later, wait);
  };
}

// Authentication
async function authRequest(path) {
  const username = $('authUser').value.trim();
  const password = $('authPass').value;

  if (!username || !password) {
    throw new Error('Введи никнейм и пароль');
  }

  if (username.length < 3 || username.length > 24) {
    throw new Error('Никнейм должен быть от 3 до 24 символов');
  }

  if (password.length < 10) {
    throw new Error('Пароль должен быть минимум 10 символов');
  }

  const res = await fetch(apiBase() + path, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ username, password })
  });

  const data = await res.json().catch(() => ({}));

  if (!res.ok) {
    throw new Error(data.error || `Ошибка авторизации (${res.status})`);
  }

  authToken = data.token;
  authUser = data.user;
  localStorage.setItem('nexus_token', authToken);
  applyUser(authUser);

  toast((path.endsWith('register') ? 'Аккаунт создан: ' : 'Вход выполнен: ') + authUser.username);
}

function applyUser(user) {
  authUser = user;
  $('userName').value = user.username;
  $('myName').textContent = user.username;
  $('accountLabel').textContent = user.username;
  $('authState').textContent = 'Авторизован';
  $('authState').style.color = '#55d99a';
  $('loginBtn').disabled = $('registerBtn').disabled = true;
  $('logoutBtn').hidden = false;
  $('authPass').value = '';
}

async function restoreSession() {
  if (!authToken) return;

  try {
    const res = await fetch(apiBase() + '/api/me', {
      headers: { authorization: 'Bearer ' + authToken }
    });

    if (!res.ok) throw new Error('Сессия истекла');

    const data = await res.json();
    applyUser(data.user);

  } catch (err) {
    console.warn('Session restoration failed:', err);
    authToken = null;
    authUser = null;
    localStorage.removeItem('nexus_token');
    $('authState').textContent = 'Войди в аккаунт';
  }
}

function authButton(path) {
  return async () => {
    const buttons = [$('loginBtn'), $('registerBtn')];
    buttons.forEach(b => b.disabled = true);

    try {
      await authRequest(path);
    } catch (e) {
      console.error('Auth error:', e);
      toast(e.message, 5000);
      $('authState').textContent = e.message;
    } finally {
      if (!authUser) {
        buttons.forEach(b => b.disabled = false);
      }
    }
  };
}

async function loadIce() {
  try {
    const res = await fetch(apiBase() + '/api/ice', {
      headers: { authorization: 'Bearer ' + authToken }
    });

    if (!res.ok) throw new Error('Не удалось получить ICE-конфигурацию');

    ice = await res.json();
    console.log('ICE configuration loaded:', ice);

  } catch (err) {
    console.error('ICE config error:', err);
    toast('Ошибка загрузки TURN конфигурации', 3000);
  }
}

// Connection status
function setStatus(s, good = false) {
  $('connectionState').textContent = s;
  $('connectionState').style.color = good ? '#55d99a' : '#858594';
}

// WebSocket messaging
function send(obj) {
  if (state.ws?.readyState === WebSocket.OPEN) {
    state.ws.send(JSON.stringify(obj));
  } else {
    // Queue messages if not connected
    state.wsMessageQueue.push(obj);
  }
}

function flushMessageQueue() {
  while (state.wsMessageQueue.length > 0 && state.ws?.readyState === WebSocket.OPEN) {
    const msg = state.wsMessageQueue.shift();
    state.ws.send(JSON.stringify(msg));
  }
}

// HTML escaping
function escapeText(s) {
  return String(s).replace(/[&<>"']/g, c => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;'
  }[c]));
}

// Chat messages
function addSystem(text) {
  const d = document.createElement('div');
  d.className = 'system-note';
  d.textContent = text;
  $('messages').append(d);
  scrollToBottom();
}

function addChat(name, text, mine = false) {
  const d = document.createElement('div');
  d.className = 'chat-message';

  const av = document.createElement('div');
  av.className = 'avatar';
  av.textContent = (name || '?').slice(0, 1).toUpperCase();

  const body = document.createElement('div');
  const who = document.createElement('div');
  who.className = 'who';
  who.textContent = (mine ? 'Вы · ' : '') + name;

  const p = document.createElement('p');
  p.textContent = text;

  body.append(who, p);
  d.append(av, body);
  $('messages').append(d);
  scrollToBottom();
}

const scrollToBottom = debounce(() => {
  const messages = $('messages');
  messages.scrollTop = messages.scrollHeight;
}, 100);

// Members list
function renderMembers() {
  const list = $('memberList');
  list.innerHTML = '';

  const all = state.joined
    ? [{ id: state.id, name: state.name, mine: true, mic: state.micOn, sharing: state.sharing }, ...state.peers.values()]
    : [];

  $('memberCount').textContent = `${all.length} / 8`;

  if (!all.length) {
    list.innerHTML = '<div class="empty">Участники появятся здесь</div>';
    return;
  }

  for (const p of all) {
    const el = document.createElement('div');
    el.className = 'member';

    const av = document.createElement('div');
    av.className = 'avatar';
    av.textContent = (p.name || '?').slice(0, 1).toUpperCase();

    const info = document.createElement('div');
    const b = document.createElement('b');
    b.textContent = p.name + (p.mine ? ' (вы)' : '');

    const sm = document.createElement('small');
    sm.textContent = (p.mic ? 'Микрофон включён' : 'Без микрофона') +
      (p.sharing ? ' · Демонстрирует экран' : '');

    info.append(b, sm);
    el.append(av, info);
    list.append(el);
  }
}

// Video tiles
function tile(id, name, local = false) {
  let el = document.getElementById('tile-' + id);
  if (el) return el;

  el = document.createElement('div');
  el.className = 'video-tile';
  el.id = 'tile-' + id;

  const video = document.createElement('video');
  video.autoplay = true;
  video.playsInline = true;
  video.muted = local;
  video.id = 'video-' + id;

  const label = document.createElement('div');
  label.className = 'video-label';
  label.textContent = name;

  el.append(video, label);
  $('streamGrid').querySelector('.empty-stage')?.remove();
  $('streamGrid').append(el);

  return el;
}

function removeTile(id) {
  document.getElementById('tile-' + id)?.remove();

  if (!$('streamGrid').children.length) {
    const d = document.createElement('div');
    d.className = 'empty-stage';
    d.innerHTML = '<div class="n-mark">N</div><b>Ожидание трансляции</b>' +
      '<span>Запусти демонстрацию экрана, чтобы поделиться изображением</span>';
    $('streamGrid').append(d);
  }
}

// WebRTC Peer Connections
function addLocalTracks(pc) {
  const audio = pc.addTransceiver('audio', { direction: 'sendrecv' });
  const video = pc.addTransceiver('video', { direction: 'sendrecv' });
  return { audio, video };
}

// Attach handlers to a WebRTC data channel.
// Chat text and "mic on / screen on" flags travel directly between participants
// and never touch the server. The server only does accounts and the handshake.
function setupDataChannel(rec, channel) {
  rec.dc = channel;

  channel.onopen = () => {
    try {
      channel.send(JSON.stringify({ type: 'state', mic: state.micOn, sharing: state.sharing }));
    } catch (e) {
      console.warn('Presence send failed:', e);
    }
  };

  channel.onmessage = ev => {
    let msg;
    try {
      msg = JSON.parse(ev.data);
    } catch {
      return;
    }
    if (!msg) return;

    if (msg.type === 'chat' && typeof msg.text === 'string') {
      addChat(rec.name, msg.text.slice(0, 2000), false);
      return;
    }

    if (msg.type === 'state') {
      const peer = state.peers.get(rec.id);
      if (peer) {
        peer.mic = !!msg.mic;
        peer.sharing = !!msg.sharing;
        renderMembers();
      }
    }
  };

  channel.onclose = () => {
    if (rec.dc === channel) rec.dc = null;
  };
}

function sendOnDataChannels(payload) {
  let delivered = 0;
  for (const rec of state.pcs.values()) {
    if (rec.dc && rec.dc.readyState === 'open') {
      try {
        rec.dc.send(payload);
        delivered++;
      } catch (e) {
        console.warn('Data channel send failed:', e);
      }
    }
  }
  return delivered;
}

// Send a chat message directly to every connected peer over their data channel.
function broadcastChat(text) {
  return sendOnDataChannels(JSON.stringify({ type: 'chat', text }));
}

// Tell peers whether our mic and screen are on, without asking the server.
function broadcastPresence() {
  return sendOnDataChannels(JSON.stringify({ type: 'state', mic: state.micOn, sharing: state.sharing }));
}

async function makePeer(id, name, initiator) {
  if (state.pcs.has(id)) return state.pcs.get(id);

  const pc = new RTCPeerConnection(ice);
  const senders = addLocalTracks(pc);
  const rec = {
    pc,
    senders,
    id,
    name,
    dc: null,
    pendingCandidates: [],
    remoteDescriptionReady: false,
    disconnectTimer: null
  };

  state.pcs.set(id, rec);

  // The peer that creates the offer also opens the chat data channel;
  // the other side receives it via ondatachannel. This keeps one channel per pair.
  if (initiator) {
    setupDataChannel(rec, pc.createDataChannel('nexus-chat', { ordered: true }));
  } else {
    pc.ondatachannel = e => setupDataChannel(rec, e.channel);
  }

  pc.onicecandidate = e => {
    if (e.candidate) {
      send({ type: 'signal', to: id, data: { candidate: e.candidate } });
    }
  };

  pc.ontrack = e => {
    console.log('Received track:', e.track.kind, 'from', name);
    const el = tile(id, name);
    const v = el.querySelector('video');

    if (e.streams[0]) {
      v.srcObject = e.streams[0];
    } else {
      let s = v.srcObject;
      if (!s) {
        s = new MediaStream();
        v.srcObject = s;
      }
      s.addTrack(e.track);
    }
  };

  pc.onconnectionstatechange = () => {
    console.log('P2P connection state:', pc.connectionState, 'peer:', name);

    if (pc.connectionState === 'failed' || pc.connectionState === 'closed') {
      dropPeer(id);
    } else if (pc.connectionState === 'connected') {
      clearTimeout(rec.disconnectTimer);
      $('networkLabel').textContent = 'P2P соединение установлено';
      $('networkDetail').textContent = 'Голос, экран и чат идут напрямую между участниками';
    } else if (pc.connectionState === 'disconnected') {
      clearTimeout(rec.disconnectTimer);
      rec.disconnectTimer = setTimeout(() => {
        if (pc.connectionState === 'disconnected') {
          console.warn('P2P connection timed out for:', name);
          dropPeer(id);
        }
      }, 10000);
    }
  };

  pc.onicecandidateerror = e => {
    console.warn('ICE candidate error:', e);
  };

  // Add local tracks if available
  if (state.mic) {
    await sendTrack(rec, 'audio', state.mic.getAudioTracks()[0] || null);
  }

  if (state.screen) {
    await sendTrack(rec, 'video', state.screen.getVideoTracks()[0] || null);
  }

  // Create offer if initiator
  if (initiator) {
    try {
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      send({ type: 'signal', to: id, data: { description: pc.localDescription } });
    } catch (e) {
      console.error('Failed to create offer:', e);
      toast('Не удалось создать P2P-предложение: ' + e.message);
    }
  }

  return rec;
}

async function sendTrack(rec, kind, track) {
  const trans = rec.senders[kind];
  try {
    await trans.sender.replaceTrack(track || null);
  } catch (e) {
    console.warn('replaceTrack error:', e);
  }
}

async function updateTracks() {
  for (const rec of state.pcs.values()) {
    await sendTrack(rec, 'audio', state.mic?.getAudioTracks()[0] || null);
    await sendTrack(rec, 'video', state.screen?.getVideoTracks()[0] || null);
  }
}

async function handleSignal(from, data) {
  let p = state.peers.get(from);
  if (!p) return;

  const rec = await makePeer(from, p.name, false);
  const pc = rec.pc;

  try {
    if (data.description) {
      await pc.setRemoteDescription(data.description);
      rec.remoteDescriptionReady = true;

      // Process queued candidates
      for (const candidate of rec.pendingCandidates.splice(0)) {
        await pc.addIceCandidate(candidate);
      }

      // Send answer if this is an offer
      if (data.description.type === 'offer') {
        const answer = await pc.createAnswer();
        await pc.setLocalDescription(answer);
        send({ type: 'signal', to: from, data: { description: pc.localDescription } });
      }

    } else if (data.candidate) {
      if (rec.remoteDescriptionReady) {
        await pc.addIceCandidate(data.candidate);
      } else {
        rec.pendingCandidates.push(data.candidate);
      }
    }

  } catch (e) {
    console.error('Signal handling error:', e);
    toast('Ошибка WebRTC-сигнала: ' + e.message);
  }
}

function dropPeer(id) {
  const rec = state.pcs.get(id);
  if (rec) {
    clearTimeout(rec.disconnectTimer);
    rec.pc.close();
    state.pcs.delete(id);
  }

  state.peers.delete(id);
  removeTile(id);
  renderMembers();
}

// Diagnostics
async function updateDiagnostics() {
  const heap = performance.memory?.usedJSHeapSize;
  $('diagMemory').textContent = heap ? `${(heap / 1048576).toFixed(1)} MB JS` : 'недоступно';

  if (!state.pcs.size) {
    $('diagState').textContent = 'нет P2P';
    $('diagRtt').textContent = '—';
    $('diagBitrate').textContent = '—';
    return;
  }

  let bestRtt = null;
  let totalBps = 0;
  let hasStats = false;

  for (const [id, rec] of state.pcs) {
    try {
      const reports = await rec.pc.getStats();

      for (const r of reports.values()) {
        // RTT from candidate pair
        if (r.type === 'candidate-pair' && r.state === 'succeeded' && r.nominated &&
            typeof r.currentRoundTripTime === 'number') {
          bestRtt = bestRtt === null ? r.currentRoundTripTime : Math.min(bestRtt, r.currentRoundTripTime);
        }

        // Bitrate calculation
        if ((r.type === 'outbound-rtp' || r.type === 'inbound-rtp') &&
            r.kind === 'video' && !r.isRemote && typeof r.bytesSent === 'number') {
          const old = statsPrevious.get(id + ':' + r.id);
          if (old) {
            const dt = (r.timestamp - old.t) / 1000;
            if (dt > 0) {
              totalBps += Math.max(0, (r.bytesSent - old.bytes) * 8 / dt);
            }
          }
          statsPrevious.set(id + ':' + r.id, { t: r.timestamp, bytes: r.bytesSent });
          hasStats = true;
        }
      }

    } catch (e) {
      console.warn('Stats error:', e);
    }
  }

  $('diagState').textContent = 'соединение активно';
  $('diagRtt').textContent = bestRtt === null ? 'сбор…' : `${Math.round(bestRtt * 1000)} ms`;
  $('diagBitrate').textContent = hasStats ? `${(totalBps / 1000000).toFixed(2)} Mbps` : 'сбор…';
}

setInterval(updateDiagnostics, 2500);

// Connection and room management
async function join() {
  if (state.joined) return;

  const url = $('serverUrl').value.trim();
  const room = $('roomName').value.trim();
  const name = $('userName').value.trim() || 'Guest';

  if (!url || !room) {
    return toast('Укажи сервер и комнату', 3000);
  }

  if (room.length < 2 || room.length > 48) {
    return toast('Название комнаты: 2-48 символов', 3000);
  }

  // Remember the server address so the desktop app connects automatically next time.
  localStorage.setItem('nexus_server', url);

  try {
    setStatus('Подключение…');

    if (!authToken) {
      throw new Error('Сначала войди или создай аккаунт');
    }

    await loadIce();

    const wsUrl = url.replace(/\/$/, '') + '/ws?token=' + encodeURIComponent(authToken);
    const ws = new WebSocket(wsUrl);
    state.ws = ws;

    ws.onopen = () => {
      console.log('WebSocket connected');
      state.reconnectAttempts = 0;
      ws.send(JSON.stringify({ type: 'join', room, name }));
      flushMessageQueue();
    };

    ws.onmessage = async e => {
      let m;
      try {
        m = JSON.parse(e.data);
      } catch {
        return;
      }

      await handleWebSocketMessage(m, name, room);
    };

    ws.onerror = err => {
      console.error('WebSocket error:', err);
      setStatus('Ошибка WebSocket');
      toast('Не удалось подключиться к signaling-серверу');
    };

    ws.onclose = () => {
      console.log('WebSocket closed');
      if (state.joined && !state.reconnecting) {
        attemptReconnect(url, room, name);
      } else {
        setStatus('Соединение закрыто');
      }
    };

  } catch (e) {
    console.error('Join error:', e);
    setStatus('Ошибка');
    toast(e.message, 5000);
  }
}

async function handleWebSocketMessage(m, name, room) {
  if (m.type === 'joined') {
    state.id = m.id;
    state.room = m.room;
    state.name = name;
    state.joined = true;

    // Load message history
    for (const h of (m.history || [])) {
      addChat(h.name, h.text, false);
    }

    // Store peers
    for (const p of m.peers) {
      state.peers.set(p.id, { ...p });
    }

    // Update UI
    $('connectBtn').textContent = 'Подключено';
    $('connectBtn').disabled = true;
    $('serverUrl').disabled = $('roomName').disabled = $('userName').disabled = true;
    $('micBtn').disabled = $('shareBtn').disabled = $('leaveBtn').disabled = false;
    $('roomTitle').textContent = 'Комната: ' + room;
    $('roomSubtitle').textContent = 'P2P · ' + name;
    $('myName').textContent = name;
    setStatus('Подключено', true);
    $('networkLabel').textContent = 'Signaling online';
    renderMembers();
    addSystem('Вы подключились к комнате ' + room);

    // Create peer connections
    for (const p of m.peers) {
      await makePeer(p.id, p.name, state.id < p.id);
    }

  } else if (m.type === 'peer-joined') {
    state.peers.set(m.id, { id: m.id, name: m.name });
    renderMembers();
    addSystem(m.name + ' подключился');
    await makePeer(m.id, m.name, state.id < m.id);

  } else if (m.type === 'peer-left') {
    dropPeer(m.id);
    addSystem('Участник отключился');

  } else if (m.type === 'signal') {
    await handleSignal(m.from, m.data);

  } else if (m.type === 'chat') {
    addChat(m.name, m.text, m.id === state.id);

  } else if (m.type === 'system') {
    addSystem(m.text);

  } else if (m.type === 'state') {
    const p = state.peers.get(m.id);
    if (p) {
      p.mic = m.mic;
      p.sharing = m.sharing;
      renderMembers();
    }

  } else if (m.type === 'error') {
    toast(m.message, 5000);
    setStatus(m.message);
  }
}

function attemptReconnect(url, room, name) {
  if (state.reconnectAttempts >= state.maxReconnectAttempts) {
    toast('Соединение потеряно. Нажми "Подключиться" снова', 10000);
    reset(false);
    return;
  }

  state.reconnecting = true;
  state.reconnectAttempts++;

  const delay = Math.min(1000 * Math.pow(2, state.reconnectAttempts - 1), 30000);

  setStatus(`Переподключение через ${Math.round(delay / 1000)}с... (${state.reconnectAttempts}/${state.maxReconnectAttempts})`);

  setTimeout(() => {
    if (!authToken) return;
    console.log(`Reconnecting... attempt ${state.reconnectAttempts}`);
    
    // Preserve room state
    const wasJoined = state.joined;
    state.reconnecting = false;
    state.joined = false;
    
    if (wasJoined) {
      join();
    }
  }, delay);
}

// Media controls
async function toggleMic() {
  if (!state.joined) return;

  try {
    if (!state.mic) {
      state.mic = await navigator.mediaDevices.getUserMedia({
        audio: {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true
        },
        video: false
      });
      state.micOn = true;

    } else {
      state.mic.getTracks().forEach(t => t.stop());
      state.mic = null;
      state.micOn = false;
    }

    await updateTracks();

    $('micBtn').classList.toggle('active', state.micOn);
    $('micBtn').textContent = state.micOn ? '🎙' : '🎙';

    broadcastPresence();
    renderMembers();
    toast(state.micOn ? 'Микрофон включён' : 'Микрофон выключен');

  } catch (e) {
    console.error('Microphone error:', e);
    toast('Нет доступа к микрофону: ' + e.message, 5000);
  }
}

async function stopShare() {
  if (state.screen) {
    const stream = state.screen;
    state.screen = null;
    state.sharing = false;
    stream.getTracks().forEach(t => t.stop());
    removeTile('local');
    $('shareBtn').classList.remove('active');
    $('streamState').textContent = 'Трансляция выключена';
    await updateTracks();
    broadcastPresence();
    renderMembers();
  }
}

async function toggleShare() {
  if (!state.joined) return;

  try {
    if (state.screen) {
      await stopShare();
      return;
    }

    const h = Number($('quality').value);
    const fps = 60;

    state.screen = await navigator.mediaDevices.getDisplayMedia({
      video: {
        frameRate: { ideal: fps, max: fps },
        width: { ideal: h === 2160 ? 3840 : h === 1440 ? 2560 : 1920 },
        height: { ideal: h === 2160 ? 2160 : h === 1440 ? 1440 : 1080 }
      },
      audio: false
    });

    state.sharing = true;

    const track = state.screen.getVideoTracks()[0];
    track.addEventListener('ended', async () => {
      if (state.screen) await stopShare();
    }, { once: true });

    const local = tile('local', state.name, true);
    local.querySelector('video').srcObject = state.screen;

    await updateTracks();

    $('shareBtn').classList.add('active');
    $('streamState').textContent = 'Трансляция активна · локальный предпросмотр';

    broadcastPresence();
    renderMembers();

  } catch (e) {
    console.error('Screen share error:', e);
    toast(e.name === 'NotAllowedError' ? 'Захват экрана отменён' : 'Не удалось начать трансляцию: ' + e.message, 5000);
  }
}

function leave() {
  if (state.ws?.readyState === WebSocket.OPEN) {
    send({ type: 'leave' });
  }
  state.ws?.close();
  reset(false);
  setStatus('Не подключено');
}

function reset(closeSocket = true) {
  if (closeSocket) state.ws?.close();

  // Close all peer connections
  for (const rec of state.pcs.values()) {
    clearTimeout(rec.disconnectTimer);
    rec.pc.close();
  }
  state.pcs.clear();
  state.peers.clear();

  // Stop media streams
  state.mic?.getTracks().forEach(t => t.stop());
  state.screen?.getTracks().forEach(t => t.stop());

  // Reset state
  Object.assign(state, {
    ws: null,
    id: null,
    room: null,
    name: null,
    mic: null,
    screen: null,
    micOn: false,
    sharing: false,
    joined: false,
    reconnecting: false,
    reconnectAttempts: 0,
    wsMessageQueue: [],
  });

  // Reset UI
  $('connectBtn').disabled = false;
  $('connectBtn').textContent = 'Подключиться';
  $('serverUrl').disabled = $('roomName').disabled = $('userName').disabled = false;
  $('micBtn').disabled = $('shareBtn').disabled = $('leaveBtn').disabled = true;
  $('micBtn').classList.remove('active');
  $('shareBtn').classList.remove('active');
  $('streamState').textContent = 'Трансляция выключена';
  $('streamGrid').innerHTML = '<div class="empty-stage"><div class="n-mark">N</div><b>Твоя комната готова</b><span>Подключись к комнате, чтобы увидеть участников и начать демонстрацию</span></div>';
  renderMembers();
}

// Event listeners
$('logoutBtn').addEventListener('click', () => {
  if (state.joined) leave();
  authToken = null;
  authUser = null;
  localStorage.removeItem('nexus_token');
  $('userName').value = '';
  $('myName').textContent = 'Гость';
  $('accountLabel').textContent = 'Гость';
  $('authState').textContent = 'Не авторизован';
  $('authState').style.color = '';
  $('loginBtn').disabled = $('registerBtn').disabled = false;
  $('logoutBtn').hidden = true;
  toast('Вы вышли из аккаунта');
});

$('loginBtn').addEventListener('click', authButton('/api/login'));
$('registerBtn').addEventListener('click', authButton('/api/register'));
$('authPass').addEventListener('keydown', e => {
  if (e.key === 'Enter') authButton('/api/login')();
});

$('connectBtn').addEventListener('click', join);
$('micBtn').addEventListener('click', toggleMic);
$('shareBtn').addEventListener('click', toggleShare);
$('leaveBtn').addEventListener('click', leave);

$('chatForm').addEventListener('submit', e => {
  e.preventDefault();
  const text = $('chatInput').value.trim();
  if (!text) return;
  if (!state.joined) return toast('Сначала подключись к комнате');

  // Show our own message immediately, then send it straight to peers (P2P).
  addChat(state.name, text, true);
  const delivered = broadcastChat(text);
  if (!delivered && state.peers.size) {
    toast('Прямое соединение ещё устанавливается — сообщение не отправлено', 3000);
  }
  $('chatInput').value = '';
});

$('clearChat').addEventListener('click', () => {
  $('messages').innerHTML = '';
  addSystem('Локальная история сообщений очищена');
});

$('quality').addEventListener('change', () => {
  $('qualityLabel').textContent = $('quality').selectedOptions[0].text;
  $('qualityBtn').textContent = $('quality').value + 'p';
});

$('qualityBtn').addEventListener('click', () => {
  $('quality').focus();
});

$('copyInvite').addEventListener('click', async () => {
  const text = `Сервер: ${$('serverUrl').value}\nКомната: ${$('roomName').value}`;
  try {
    await navigator.clipboard.writeText(text);
    toast('Параметры комнаты скопированы');
  } catch {
    toast(text);
  }
});

$('newRoomBtn').addEventListener('click', () => {
  $('roomName').value = 'room-' + Math.random().toString(36).slice(2, 7);
  toast('Создано новое имя комнаты — подключись');
});

// In-app updates (desktop build only, via the Tauri updater).
async function checkForUpdates(manual) {
  const tauri = window.__TAURI__;
  if (!tauri?.core?.invoke) {
    if (manual) toast('Автообновление доступно только в десктоп-версии NEXUS');
    return;
  }

  try {
    if (manual) toast('Проверяю обновления…');
    const info = await tauri.core.invoke('check_for_updates');

    if (!info) {
      if (manual) toast('У тебя установлена последняя версия');
      return;
    }

    const notes = info.notes ? `\n\nЧто нового:\n${info.notes}` : '';
    const accept = window.confirm(
      `Доступна новая версия NEXUS ${info.version} (у тебя ${info.current_version}).` +
      notes +
      `\n\nОбновить и перезапустить приложение сейчас?`
    );
    if (!accept) return;

    toast('Загрузка и установка обновления… приложение перезапустится', 15000);
    await tauri.core.invoke('install_update');
  } catch (e) {
    console.error('Update error:', e);
    if (manual) toast('Не удалось проверить обновления: ' + e, 6000);
  }
}

$('settingsBtn').addEventListener('click', () => {
  if (window.__TAURI__?.core?.invoke) {
    checkForUpdates(true);
  } else {
    toast('Настройки аудио и сети будут расширены в следующих версиях');
  }
});

// Silent update check on launch (desktop only).
if (window.__TAURI__?.core?.invoke) {
  setTimeout(() => checkForUpdates(false), 2500);
}

window.addEventListener('beforeunload', () => {
  try {
    send({ type: 'leave' });
  } catch {}
});

// Resolve the signaling server address without the user typing it.
// Priority: a value the user used before > a baked-in default (desktop build) >
// the origin we were served from (browser) > the HTML placeholder (localhost).
(function resolveServerUrl() {
  const saved = localStorage.getItem('nexus_server');
  const isTauri = !!window.__TAURI__;

  if (saved) {
    $('serverUrl').value = saved;
    return;
  }
  if (window.NEXUS_DEFAULT_SERVER) {
    $('serverUrl').value = window.NEXUS_DEFAULT_SERVER;
    return;
  }
  // In the desktop app the page is served from a tauri:// origin, which is not a
  // real server, so only auto-fill from the origin inside a normal browser.
  if (!isTauri && (location.protocol === 'http:' || location.protocol === 'https:')) {
    $('serverUrl').value = location.origin.replace(/^http/, 'ws');
  }
})();

// Initialize
renderMembers();
restoreSession();

console.log('NEXUS client initialized');
