import {
  buildHeaders,
  clearStoredToken,
  getStoredToken,
  isLocalOrigin,
  parseError,
  requestJson,
  requestRaw,
  setStoredToken,
  TOKEN_HEADER,
  TOKEN_STORAGE_KEY,
} from './api-client.js';

export {
  clearStoredToken,
  getStoredToken,
  isLocalOrigin,
  setStoredToken,
  TOKEN_HEADER,
  TOKEN_STORAGE_KEY,
};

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

export async function writeBrainNote({ path, content, conversationId = 'brain' }) {
  const response = await requestRaw('/v1/alfred/brain/note', {
    method: 'POST',
    body: { path, content, conversation_id: conversationId },
  });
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

export function getEdgeStatus() {
  return requestJson('/v1/alfred/edge/status');
}

export function getEdgePairing() {
  return requestJson('/v1/alfred/edge/pairing');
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
  const response = await requestRaw('/v1/alfred/voice/speak', {
    method: 'POST',
    body: {
      text,
      ...(voice ? { voice } : {}),
    },
    signal,
  });
  return response.blob();
}

export function getSkydiveStatus() {
  return requestJson('/v1/alfred/skydive/status');
}

export function startSkydive() {
  return requestJson('/v1/alfred/skydive/start', { method: 'POST' });
}

export function stopSkydive() {
  return requestJson('/v1/alfred/skydive/stop', { method: 'POST' });
}

export async function stepSkydive({ prompt } = {}) {
  const response = await fetch('/v1/alfred/skydive/step', {
    method: 'POST',
    headers: buildHeaders({ 'Content-Type': 'application/json' }),
    body: JSON.stringify(prompt ? { prompt } : {}),
  });

  if (!response.ok) {
    let message = `Error HTTP ${response.status}`;
    let requiresToken = response.status === 403;
    let blocked = false;
    let blockedReason = null;
    try {
      const data = await response.json();
      if (data?.error) message = data.error;
      if (data?.requires_token) requiresToken = true;
      if (data?.blocked !== undefined) blocked = Boolean(data.blocked);
      if (typeof data?.blocked_reason === 'string' && data.blocked_reason) {
        blockedReason = data.blocked_reason;
      }
    } catch {
      // Conservar mensaje HTTP
    }
    const err = new Error(message);
    err.status = response.status;
    err.requiresToken = requiresToken;
    err.blocked = blocked;
    err.blockedReason = blockedReason;
    throw err;
  }

  return response.json();
}
