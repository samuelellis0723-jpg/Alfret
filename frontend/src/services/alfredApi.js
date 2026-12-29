export const TOKEN_STORAGE_KEY = 'alfred_access_token';
export const TOKEN_HEADER = 'X-Alfred-Token';

const LOCAL_HOSTNAMES = new Set(['localhost', '127.0.0.1', '::1', '[::1]']);

export function isLocalOrigin(hostname = window.location.hostname) {
  return LOCAL_HOSTNAMES.has(String(hostname || '').toLowerCase());
}

export function getStoredToken() {
  try {
    return window.localStorage.getItem(TOKEN_STORAGE_KEY) || '';
  } catch {
    return '';
  }
}

export function setStoredToken(token) {
  try {
    const clean = String(token || '').trim();
    if (clean) {
      window.localStorage.setItem(TOKEN_STORAGE_KEY, clean);
    } else {
      window.localStorage.removeItem(TOKEN_STORAGE_KEY);
    }
  } catch {
    // Ignorar errores de almacenamiento (modo privado restringido)
  }
}

export function clearStoredToken() {
  try {
    window.localStorage.removeItem(TOKEN_STORAGE_KEY);
  } catch {
    // Ignorar errores de almacenamiento
  }
}

function buildHeaders(extra = {}, tokenOverride) {
  const headers = { ...extra };
  const token = tokenOverride !== undefined ? tokenOverride : getStoredToken();
  if (token) {
    headers[TOKEN_HEADER] = token;
  }
  return headers;
}

async function parseError(response) {
  let message = `Error HTTP ${response.status}`;
  let requiresToken = response.status === 403;
  try {
    const data = await response.json();
    if (data?.error) message = data.error;
    if (data?.requires_token) requiresToken = true;
  } catch {
    // Conservar mensaje HTTP
  }
  const err = new Error(message);
  err.status = response.status;
  err.requiresToken = requiresToken;
  return err;
}

async function requestJson(path, options = {}, tokenOverride) {
  const hasJsonBody = options.body && !(options.body instanceof FormData) && typeof options.body !== 'string';
  const headers = buildHeaders(
    {
      ...(hasJsonBody ? { 'Content-Type': 'application/json' } : {}),
      ...(options.headers || {}),
    },
    tokenOverride
  );

  const response = await fetch(path, {
    ...options,
    headers,
    body: hasJsonBody ? JSON.stringify(options.body) : options.body,
  });

  if (!response.ok) {
    throw await parseError(response);
  }

  return response.json();
}

export function getHealth() {
  return requestJson('/health', {}, '');
}

export function checkAuth(tokenOverride) {
  return requestJson('/v1/alfred/auth/check', { method: 'GET' }, tokenOverride);
}

export function getChatHistory(conversationId = 'default') {
  return requestJson(`/v1/alfred/chat/history?conversation_id=${encodeURIComponent(conversationId)}`);
}

export async function streamChat({ conversationId = 'default', message, onEvent, signal }) {
  const response = await fetch('/v1/alfred/chat/stream', {
    method: 'POST',
    headers: buildHeaders({ 'Content-Type': 'application/json' }),
    body: JSON.stringify({ conversation_id: conversationId, message }),
    signal,
  });

  if (!response.ok) {
    throw await parseError(response);
  }

  if (!response.body) {
    throw new Error('El navegador no expuso el flujo SSE de respuesta.');
  }

  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';

  const dispatchBlock = (rawBlock) => {
    const lines = rawBlock.split(/\r?\n/);
    let eventName = '';
    const dataLines = [];

    for (const line of lines) {
      if (line.startsWith('event:')) {
        eventName = line.slice(6).trim();
      } else if (line.startsWith('data:')) {
        dataLines.push(line.slice(5).trimStart());
      }
    }

    if (dataLines.length === 0) return;
    const rawData = dataLines.join('\n');
    try {
      const parsed = JSON.parse(rawData);
      const type = parsed?.type || eventName;
      const data = parsed?.data !== undefined ? parsed.data : parsed;
      onEvent?.(type, data);
    } catch {
      onEvent?.(eventName || 'error', { message: 'Evento SSE inválido recibido del servidor.' });
    }
  };

  while (true) {
    const { value, done } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });

    let sepIndex;
    while ((sepIndex = buffer.search(/\r?\n\r?\n/)) !== -1) {
      const sepMatch = buffer.slice(sepIndex).match(/^\r?\n\r?\n/);
      const sepLen = sepMatch ? sepMatch[0].length : 2;
      const block = buffer.slice(0, sepIndex);
      buffer = buffer.slice(sepIndex + sepLen);
      if (block.trim()) {
        dispatchBlock(block);
      }
    }
  }

  buffer += decoder.decode();
  if (buffer.trim()) {
    dispatchBlock(buffer);
  }
}

export function confirmAction(conversationId = 'default', { approved, actionId }) {
  return requestJson(`/v1/alfred/confirm/${encodeURIComponent(conversationId)}`, {
    method: 'POST',
    body: {
      approved: Boolean(approved),
      ...(actionId ? { action_id: actionId } : {}),
    },
  });
}

export function getBrain() {
  return requestJson('/v1/alfred/brain');
}

export function readBrainNote(path) {
  return requestJson(`/v1/alfred/brain/note?path=${encodeURIComponent(path)}`);
}

export async function writeBrainNote({ path, content, conversationId = 'default' }) {
  const response = await fetch('/v1/alfred/brain/note', {
    method: 'POST',
    headers: buildHeaders({ 'Content-Type': 'application/json' }),
    body: JSON.stringify({ path, content, conversation_id: conversationId }),
  });

  if (!response.ok) {
    throw await parseError(response);
  }

  const data = await response.json();
  return { status: response.status, data };
}

export function listSkills() {
  return requestJson('/v1/alfred/skills');
}

export function createSkill(payload) {
  return requestJson('/v1/alfred/skills', { method: 'POST', body: payload });
}

export function updateSkill(name, patch) {
  return requestJson(`/v1/alfred/skills/${encodeURIComponent(name)}`, {
    method: 'PATCH',
    body: patch,
  });
}

export function deleteSkill(name) {
  return requestJson(`/v1/alfred/skills/${encodeURIComponent(name)}`, {
    method: 'DELETE',
  });
}

export function listPlugins() {
  return requestJson('/v1/alfred/plugins');
}

export function createPlugin(payload) {
  return requestJson('/v1/alfred/plugins', { method: 'POST', body: payload });
}

export function updatePlugin(id, patch) {
  return requestJson(`/v1/alfred/plugins/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: patch,
  });
}

export function deletePlugin(id) {
  return requestJson(`/v1/alfred/plugins/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });
}

export function listSources() {
  return requestJson('/v1/alfred/sources');
}

export function createSource(payload) {
  return requestJson('/v1/alfred/sources', { method: 'POST', body: payload });
}

export function updateSource(id, patch) {
  return requestJson(`/v1/alfred/sources/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: patch,
  });
}

export function deleteSource(id) {
  return requestJson(`/v1/alfred/sources/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });
}

export function querySource(id, { query = '', allowDisabled = true } = {}) {
  return requestJson(`/v1/alfred/sources/${encodeURIComponent(id)}/query`, {
    method: 'POST',
    body: { query, allow_disabled: allowDisabled },
  });
}

export function getKeys() {
  return requestJson('/v1/alfred/keys');
}

export function saveKeys(keysMap) {
  return requestJson('/v1/alfred/keys', {
    method: 'POST',
    body: { keys: keysMap },
  });
}

export function getVoiceStatus() {
  return requestJson('/v1/alfred/voice/status');
}

export function transcribeAudio(wavBlob, filename = 'utterance.wav') {
  const form = new FormData();
  form.append('audio', wavBlob, filename);
  return requestJson('/v1/alfred/voice/transcribe', {
    method: 'POST',
    body: form,
  });
}

export async function speakText({ text, voice, signal }) {
  const response = await fetch('/v1/alfred/voice/speak', {
    method: 'POST',
    headers: buildHeaders({ 'Content-Type': 'application/json' }),
    body: JSON.stringify({
      text,
      ...(voice ? { voice } : {}),
    }),
    signal,
  });

  if (!response.ok) {
    throw await parseError(response);
  }

  return response.blob();
}
