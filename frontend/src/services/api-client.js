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

export function buildHeaders(extra = {}, tokenOverride) {
  const headers = { ...extra };
  const token = tokenOverride !== undefined ? tokenOverride : getStoredToken();
  if (token) {
    headers[TOKEN_HEADER] = token;
  }
  return headers;
}

export async function parseError(response) {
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

export async function requestJson(path, options = {}, tokenOverride) {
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

export async function requestRaw(path, options = {}, tokenOverride) {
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

  return response;
}
