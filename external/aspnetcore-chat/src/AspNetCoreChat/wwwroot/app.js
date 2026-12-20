'use strict';

const $ = (id) => document.getElementById(id);

let currentUser = null;
let hubConnection = null;
let nextSubscriptionId = 1;
let signalrSubscriptions = [];
let signalrPushStreams = new Map();
let sseSubscriptions = [];
let websocketEntries = [];

function appendLog(element, text) {
  element.textContent += `${text}\n`;
}

function describe(prefix, result) {
  let text = `${prefix}: HTTP ${result.status}`;
  if (result.challenge) {
    text += ` challenge=${result.challenge}`;
  }
  if (result.body !== null && result.body !== undefined) {
    text += `\n${typeof result.body === 'string'
      ? result.body
      : JSON.stringify(result.body, null, 2)}`;
  }
  return text;
}

async function api(path, options = {}) {
  const response = await fetch(path, {
    credentials: 'same-origin',
    ...options,
  });
  const challenge = response.headers.get('X-Chat-Auth-Challenge');
  const contentType = response.headers.get('content-type') || '';
  let body = null;
  if (contentType.includes('application/json')) {
    try {
      body = await response.json();
    } catch {
      body = null;
    }
  } else {
    const text = await response.text();
    body = text.length > 0 ? text : null;
  }
  return {
    status: response.status,
    ok: response.ok,
    body,
    challenge,
    headers: response.headers,
  };
}

function showResult(element, prefix, result) {
  element.textContent = `${describe(prefix, result)}\n`;
}

function renderRows(container, items, renderRow) {
  container.replaceChildren();
  if (items.length === 0) {
    const empty = document.createElement('span');
    empty.className = 'hint';
    empty.textContent = '(空)';
    container.append(empty);
    return;
  }
  for (const item of items) {
    const row = document.createElement('div');
    row.className = 'row';
    renderRow(row, item);
    container.append(row);
  }
}

function currentRoomId() {
  const value = Number($('currentRoomId').value);
  return Number.isFinite(value) && value > 0 ? value : 0;
}

// ---------- 认证与 Call ----------

async function refreshProfile() {
  const result = await api('/rpc/user-service', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ method: 'get_profile' }),
  });
  if (result.ok) {
    currentUser = result.body.result;
    $('sessionStatus').textContent = `已登录：${currentUser.username} (${currentUser.role})`;
  } else {
    currentUser = null;
    $('sessionStatus').textContent = '匿名';
  }
  showResult($('profileOutput'), 'call get_profile', result);
}

$('registerForm').addEventListener('submit', async (event) => {
  event.preventDefault();
  const result = await api('/auth/register', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      username: $('registerUsername').value,
      password: $('registerPassword').value,
      displayName: $('registerDisplayName').value || null,
    }),
  });
  showResult($('profileOutput'), 'register', result);
  if (result.ok) {
    $('loginUsername').value = result.body.username;
    $('registerPassword').value = '';
  }
});

$('loginForm').addEventListener('submit', async (event) => {
  event.preventDefault();
  const result = await api('/auth/login', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      username: $('loginUsername').value,
      password: $('loginPassword').value,
    }),
  });
  $('loginPassword').value = '';
  if (result.ok) {
    currentUser = result.body.user;
    $('sessionStatus').textContent = `已登录：${currentUser.username} (${currentUser.role})`;
    appendLog(
      $('profileOutput'),
      `login: HTTP 200 session=${result.body.sessionId}`,
    );
  } else {
    showResult($('profileOutput'), 'login', result);
  }
});

$('logoutButton').addEventListener('click', async () => {
  const result = await api('/auth/session', { method: 'DELETE' });
  showResult($('profileOutput'), 'logout', result);
  await refreshProfile();
});

$('profileButton').addEventListener('click', refreshProfile);

// ---------- 房间与历史 ----------

async function refreshRooms() {
  const result = await api('/rooms');
  if (!result.ok) {
    showResult($('historyOutput'), 'list rooms', result);
    return;
  }
  renderRows($('roomsOutput'), result.body, (row, room) => {
    const label = document.createElement('span');
    label.textContent = `#${room.roomId} ${room.name}（参与者 ${room.participantCount}，创建者 ${room.createdBy}）`;
    const select = document.createElement('button');
    select.type = 'button';
    select.textContent = '选择';
    select.addEventListener('click', () => {
      $('currentRoomId').value = room.roomId;
      $('selectedRoomLabel').textContent = `当前房间：#${room.roomId} ${room.name}`;
    });
    row.append(label, select);
  });
}

$('refreshRoomsButton').addEventListener('click', refreshRooms);

$('createRoomForm').addEventListener('submit', async (event) => {
  event.preventDefault();
  const result = await api('/rooms', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      name: $('roomName').value,
      description: $('roomDescription').value || null,
    }),
  });
  showResult($('historyOutput'), 'create room', result);
  if (result.ok) {
    $('currentRoomId').value = result.body.roomId;
    $('selectedRoomLabel').textContent = `当前房间：#${result.body.roomId} ${result.body.name}`;
    await refreshRooms();
  }
});

$('historyForm').addEventListener('submit', async (event) => {
  event.preventDefault();
  const roomId = currentRoomId();
  if (!roomId) {
    $('historyOutput').textContent = '请先填写房间 ID\n';
    return;
  }
  const headers = {};
  if ($('historyLimit').value) {
    headers['Mptp-History-Limit'] = $('historyLimit').value;
  }
  if ($('historyOrder').value) {
    headers['Mptp-History-Order'] = $('historyOrder').value;
  }
  if ($('historyAfter').value) {
    headers['Mptp-History-After-Seq'] = $('historyAfter').value;
  }
  const result = await api(`/rooms/${roomId}/events`, { headers });
  showResult($('historyOutput'), 'view history (headers)', result);
});

// ---------- 表情包 ----------

async function refreshEmoticons() {
  const result = await api('/emoticons');
  if (!result.ok) {
    showResult($('uploadOutput'), 'list emoticons', result);
    return;
  }
  renderRows($('emoticonsOutput'), result.body, (row, emoticon) => {
    const label = document.createElement('span');
    label.textContent = `#${emoticon.emoticonId} ${emoticon.name}（${emoticon.contentType}, ${emoticon.size} B, owner=${emoticon.ownerId}）`;
    const download = document.createElement('a');
    download.href = `/emoticons/${emoticon.emoticonId}/content`;
    download.target = '_blank';
    download.rel = 'noopener';
    download.textContent = '下载';
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.textContent = '删除';
    remove.addEventListener('click', async () => {
      const deleteResult = await api(`/emoticons/${emoticon.emoticonId}`, {
        method: 'DELETE',
      });
      showResult($('uploadOutput'), 'delete emoticon', deleteResult);
      await refreshEmoticons();
    });
    row.append(label, download, remove);
  });
}

$('refreshEmoticonsButton').addEventListener('click', refreshEmoticons);

$('uploadForm').addEventListener('submit', async (event) => {
  event.preventDefault();
  const file = $('uploadFile').files[0];
  if (!file) {
    $('uploadOutput').textContent = '请选择文件\n';
    return;
  }
  const formData = new FormData();
  formData.append('Name', $('uploadName').value);
  formData.append('File', file);
  const result = await api('/emoticons', { method: 'POST', body: formData });
  showResult($('uploadOutput'), 'upload emoticon', result);
  if (result.ok) {
    $('uploadForm').reset();
    await refreshEmoticons();
  }
});

// ---------- 默认 Head 自省 ----------

$('headForm').addEventListener('submit', async (event) => {
  event.preventDefault();
  let path = $('headPath').value.trim();
  if (!path.startsWith('/')) {
    path = `/${path}`;
  }
  const response = await fetch(path, {
    method: 'HEAD',
    credentials: 'same-origin',
  });
  const challenge = response.headers.get('X-Chat-Auth-Challenge');
  $('headOutput').textContent =
    `HTTP ${response.status}\n` +
    `X-Chat-Available-Methods: ${response.headers.get('X-Chat-Available-Methods') ?? '(none)'}\n` +
    (challenge ? `challenge: ${challenge}\n` : '');
});

// ---------- SignalR 路线 ----------

function renderSignalrSubscriptions() {
  renderRows($('signalrSubscriptions'), signalrSubscriptions, (row, entry) => {
    const label = document.createElement('span');
    label.textContent = `订阅 #${entry.id}（room ${entry.roomId}）`;
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.textContent = '取消订阅';
    cancel.addEventListener('click', () => {
      try {
        entry.subscription.dispose();
      } catch (error) {
        appendLog($('signalrLog'), `[signalr] dispose error: ${error}`);
      }
      signalrSubscriptions = signalrSubscriptions.filter((item) => item.id !== entry.id);
      renderSignalrSubscriptions();
    });
    row.append(label, cancel);
  });
}

function renderSignalrPushStreams() {
  renderRows($('signalrPushStatus'), [...signalrPushStreams.entries()], (row, [roomId, entry]) => {
    const label = document.createElement('span');
    label.textContent = `Push 流（room ${roomId}）`;
    const end = document.createElement('button');
    end.type = 'button';
    end.textContent = '结束发送流';
    end.addEventListener('click', () => {
      try {
        entry.subject.complete();
      } catch (error) {
        appendLog($('signalrLog'), `[signalr] complete error: ${error}`);
      }
      signalrPushStreams.delete(roomId);
      renderSignalrPushStreams();
      appendLog($('signalrLog'), `[signalr][room ${roomId}] push stream completed by client`);
    });
    row.append(label, end);
  });
}

$('signalrConnect').addEventListener('click', async () => {
  if (hubConnection) {
    $('signalrStatus').textContent = '已连接或连接中';
    return;
  }
  if (!window.signalR) {
    $('signalrStatus').textContent = '未加载 vendor/signalr.min.js';
    return;
  }
  const connection = new signalR.HubConnectionBuilder()
    .withUrl(new URL('/hubs/chat', window.location.origin).toString())
    .withAutomaticReconnect([0, 2000, 5000])
    .configureLogging(signalR.LogLevel.Information)
    .build();
  connection.onreconnecting((error) => {
    $('signalrStatus').textContent = `重连中：${error?.message ?? ''}`;
  });
  connection.onreconnected((connectionId) => {
    $('signalrStatus').textContent = `已重连：${connectionId}`;
  });
  connection.onclose((error) => {
    $('signalrStatus').textContent = `已关闭${error ? `：${error.message}` : ''}`;
    if (hubConnection === connection) {
      hubConnection = null;
      signalrSubscriptions = [];
      signalrPushStreams.clear();
      renderSignalrSubscriptions();
      renderSignalrPushStreams();
    }
  });
  try {
    await connection.start();
    hubConnection = connection;
    $('signalrStatus').textContent = `已连接：${connection.connectionId}`;
    appendLog($('signalrLog'), '[signalr] connected');
  } catch (error) {
    $('signalrStatus').textContent = `连接失败：${error.message}`;
    hubConnection = null;
    appendLog($('signalrLog'), `[signalr] start failed: ${error}`);
  }
});

$('signalrDisconnect').addEventListener('click', async () => {
  if (!hubConnection) {
    $('signalrStatus').textContent = '未连接';
    return;
  }
  for (const entry of signalrSubscriptions) {
    try {
      entry.subscription.dispose();
    } catch {
    }
  }
  signalrSubscriptions = [];
  renderSignalrSubscriptions();
  for (const entry of signalrPushStreams.values()) {
    try {
      entry.subject.complete();
    } catch {
    }
  }
  signalrPushStreams.clear();
  renderSignalrPushStreams();
  try {
    await hubConnection.stop();
  } catch (error) {
    appendLog($('signalrLog'), `[signalr] stop error: ${error}`);
  }
  hubConnection = null;
  $('signalrStatus').textContent = '已断开';
});

$('signalrSubscribe').addEventListener('click', () => {
  const roomId = currentRoomId();
  if (!hubConnection) {
    appendLog($('signalrLog'), '[signalr] 请先连接 Hub');
    return;
  }
  if (!roomId) {
    appendLog($('signalrLog'), '[signalr] 请先填写房间 ID');
    return;
  }
  const subscription = hubConnection.stream('PullRoom', roomId).subscribe({
    next: (message) => {
      appendLog($('signalrLog'), `[signalr][room ${roomId}] message ${JSON.stringify(message)}`);
    },
    complete: () => {
      appendLog($('signalrLog'), `[signalr][room ${roomId}] complete`);
    },
    error: (error) => {
      appendLog($('signalrLog'), `[signalr][room ${roomId}] error: ${error}`);
    },
  });
  signalrSubscriptions.push({
    id: nextSubscriptionId++,
    roomId,
    subscription,
  });
  renderSignalrSubscriptions();
});

$('signalrRefreshSubs').addEventListener('click', renderSignalrSubscriptions);

$('signalrSendForm').addEventListener('submit', async (event) => {
  event.preventDefault();
  const roomId = currentRoomId();
  const text = $('signalrSendText').value;
  if (!hubConnection) {
    appendLog($('signalrLog'), '[signalr] 请先连接 Hub');
    return;
  }
  if (!roomId || !text.trim()) {
    appendLog($('signalrLog'), '[signalr] 房间或消息为空');
    return;
  }
  let entry = signalrPushStreams.get(roomId);
  if (!entry) {
    const subject = new signalR.Subject();
    hubConnection
      .send('PushRoom', roomId, subject)
      .then(() => appendLog($('signalrLog'), `[signalr][room ${roomId}] server push stream completed`))
      .catch((error) => appendLog($('signalrLog'), `[signalr][room ${roomId}] push error: ${error}`));
    entry = { subject };
    signalrPushStreams.set(roomId, entry);
    renderSignalrPushStreams();
  }
  entry.subject.next({ text });
  $('signalrSendText').value = '';
  appendLog($('signalrLog'), `[signalr][room ${roomId}] sent ${text}`);
});

$('signalrEndPush').addEventListener('click', () => {
  const roomId = currentRoomId();
  const entry = signalrPushStreams.get(roomId);
  if (!entry) {
    appendLog($('signalrLog'), `[signalr][room ${roomId}] 没有发送流`);
    return;
  }
  entry.subject.complete();
  signalrPushStreams.delete(roomId);
  renderSignalrPushStreams();
  appendLog($('signalrLog'), `[signalr][room ${roomId}] push stream completed by client`);
});

// ---------- SSE + 最小 WebSocket Push ----------

function renderSseSubscriptions() {
  renderRows($('sseSubscriptions'), sseSubscriptions, (row, entry) => {
    const label = document.createElement('span');
    label.textContent = `SSE 订阅 #${entry.id}（room ${entry.roomId}）`;
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.textContent = '取消订阅';
    cancel.addEventListener('click', () => {
      entry.controller.abort();
      appendLog($('sseLog'), `[sse][room ${entry.roomId}] abort requested`);
      sseSubscriptions = sseSubscriptions.filter((item) => item.id !== entry.id);
      renderSseSubscriptions();
    });
    row.append(label, cancel);
  });
}

function parseSseBlock(block) {
  let eventName = 'message';
  const data = [];
  for (const line of block.split('\n')) {
    if (line.startsWith('event:')) {
      eventName = line.slice('event:'.length).trim();
    } else if (line.startsWith('data:')) {
      data.push(line.slice('data:'.length).trimStart());
    }
  }
  return { event: eventName, data: data.join('\n') };
}

$('sseSubscribe').addEventListener('click', async () => {
  const roomId = currentRoomId();
  if (!roomId) {
    appendLog($('sseLog'), '[sse] 请先填写房间 ID');
    return;
  }
  const controller = new AbortController();
  let response;
  try {
    response = await fetch(`/rooms/${roomId}/events`, {
      headers: { Accept: 'text/event-stream' },
      credentials: 'same-origin',
      signal: controller.signal,
    });
  } catch (error) {
    appendLog($('sseLog'), `[sse][room ${roomId}] connect error: ${error}`);
    return;
  }
  if (!response.ok) {
    const challenge = response.headers.get('X-Chat-Auth-Challenge');
    appendLog(
      $('sseLog'),
      `[sse][room ${roomId}] HTTP ${response.status}${challenge ? ` challenge=${challenge}` : ''}`,
    );
    return;
  }
  const entry = { id: nextSubscriptionId++, roomId, controller };
  sseSubscriptions.push(entry);
  renderSseSubscriptions();
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  (async () => {
    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) {
          break;
        }
        buffer += decoder.decode(value, { stream: true });
        let index;
        while ((index = buffer.indexOf('\n\n')) >= 0) {
          const block = buffer.slice(0, index);
          buffer = buffer.slice(index + 2);
          const parsed = parseSseBlock(block);
          appendLog($('sseLog'), `[sse][room ${roomId}] event=${parsed.event} data=${parsed.data}`);
        }
      }
      appendLog($('sseLog'), `[sse][room ${roomId}] eof`);
    } catch (error) {
      if (error?.name === 'AbortError') {
        appendLog($('sseLog'), `[sse][room ${roomId}] aborted`);
      } else {
        appendLog($('sseLog'), `[sse][room ${roomId}] error: ${error}`);
      }
    } finally {
      sseSubscriptions = sseSubscriptions.filter((item) => item.id !== entry.id);
      renderSseSubscriptions();
    }
  })();
});

$('sseRefresh').addEventListener('click', renderSseSubscriptions);

function renderWebSockets() {
  renderRows($('wsEntries'), websocketEntries, (row, entry) => {
    const label = document.createElement('span');
    label.textContent = `WebSocket #${entry.id}（room ${entry.roomId}, ${entry.socket.readyState}）`;
    const close = document.createElement('button');
    close.type = 'button';
    close.textContent = '关闭连接';
    close.addEventListener('click', () => {
      entry.socket.close(1000, 'done');
    });
    row.append(label, close);
  });
}

$('wsConnect').addEventListener('click', () => {
  const roomId = currentRoomId();
  if (!roomId) {
    appendLog($('wsLog'), '[ws] 请先填写房间 ID');
    return;
  }
  const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const socket = new WebSocket(`${protocol}//${window.location.host}/ws/rooms/${roomId}/messages`);
  const entry = { id: nextSubscriptionId++, roomId, socket };
  websocketEntries.push(entry);
  renderWebSockets();
  $('wsStatus').textContent = `连接中（room ${roomId}）`;
  socket.addEventListener('open', () => {
    $('wsStatus').textContent = `已连接（room ${roomId}）`;
    appendLog($('wsLog'), `[ws][room ${roomId}] open`);
  });
  socket.addEventListener('close', (event) => {
    appendLog($('wsLog'), `[ws][room ${roomId}] close code=${event.code} reason=${event.reason}`);
    websocketEntries = websocketEntries.filter((item) => item.id !== entry.id);
    renderWebSockets();
    $('wsStatus').textContent = `已关闭 code=${event.code} ${event.reason}`;
  });
  socket.addEventListener('error', () => {
    appendLog($('wsLog'), `[ws][room ${roomId}] error`);
  });
});

$('wsClose').addEventListener('click', () => {
  const roomId = currentRoomId();
  const entry = websocketEntries.find((item) => item.roomId === roomId);
  if (!entry) {
    appendLog($('wsLog'), `[ws][room ${roomId}] 没有连接`);
    return;
  }
  entry.socket.close(1000, 'done');
});

$('wsSendForm').addEventListener('submit', (event) => {
  event.preventDefault();
  const roomId = currentRoomId();
  const text = $('wsSendText').value;
  if (!text.trim()) {
    return;
  }
  const entry = websocketEntries.find(
    (item) => item.roomId === roomId && item.socket.readyState === WebSocket.OPEN,
  );
  if (!entry) {
    appendLog($('wsLog'), `[ws][room ${roomId}] 没有可用连接`);
    return;
  }
  const payload = JSON.stringify({ text });
  entry.socket.send(payload);
  $('wsSendText').value = '';
  appendLog($('wsLog'), `[ws][room ${roomId}] sent ${payload}`);
});

// ---------- 启动 ----------

refreshProfile();
refreshRooms();
refreshEmoticons();
