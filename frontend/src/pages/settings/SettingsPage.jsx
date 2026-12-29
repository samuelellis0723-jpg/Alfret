import { useCallback, useEffect, useState } from 'react';
import { useAlfred } from '../../context/AlfredContext.jsx';
import {
  checkAuth,
  clearStoredToken,
  getEdgePairing,
  getEdgeStatus,
  getKeys,
  getStoredToken,
  saveKeys,
  setStoredToken,
} from '../../services/alfred-service.js';

const LLM_FIELDS = [
  { key: 'OPENROUTER_API_KEY', label: 'OpenRouter API key', secret: true },
  { key: 'OPENROUTER_MODEL', label: 'OpenRouter model', secret: false },
  { key: 'GROQ_API_KEY', label: 'Groq API key', secret: true },
  { key: 'GROQ_MODEL', label: 'Groq model', secret: false },
  { key: 'GEMINI_API_KEY', label: 'Gemini API key', secret: true },
  { key: 'GEMINI_MODEL', label: 'Gemini model', secret: false },
  { key: 'OPENAI_API_KEY', label: 'OpenAI API key', secret: true },
  { key: 'OPENAI_MODEL', label: 'OpenAI model', secret: false },
  { key: 'OLLAMA_BASE_URL', label: 'Ollama base URL', secret: false },
  { key: 'OLLAMA_MODEL', label: 'Ollama model', secret: false },
  { key: 'OLLAMA_API_KEY', label: 'Ollama API key', secret: true },
];

const OPTIONAL_FIELDS = [
  { key: 'GMAIL_ADDRESS', label: 'GMAIL_ADDRESS', secret: false, placeholder: 'correo@gmail.com' },
  { key: 'GMAIL_APP_PASSWORD', label: 'GMAIL_APP_PASSWORD', secret: true, placeholder: 'Contraseña de aplicación' },
  { key: 'CALENDAR_ICS_URL', label: 'CALENDAR_ICS_URL', secret: false, placeholder: 'https://.../calendar.ics' },
];

function formatEdgeTelemetry(telemetry) {
  if (!telemetry || typeof telemetry !== 'object') {
    return 'Sin telemetría reciente.';
  }
  const entries = Object.entries(telemetry);
  if (entries.length === 0) {
    return 'Sin telemetría reciente.';
  }
  return entries
    .slice(0, 6)
    .map(([k, v]) => `${k}: ${typeof v === 'object' ? JSON.stringify(v) : String(v)}`)
    .join(' · ');
}

export default function SettingsPage() {
  const { voiceStatus, refreshStatus } = useAlfred();
  const [summary, setSummary] = useState(null);
  const [loadingKeys, setLoadingKeys] = useState(true);
  const [drafts, setDrafts] = useState({});
  const [pendingClearKey, setPendingClearKey] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  const [pairingInput, setPairingInput] = useState(() => getStoredToken());
  const [pairingBusy, setPairingBusy] = useState(false);
  const [pairingError, setPairingError] = useState('');
  const [pairingNotice, setPairingNotice] = useState('');

  const [edgeStatus, setEdgeStatus] = useState(null);
  const [edgePairing, setEdgePairing] = useState(null);
  const [edgePairingLoading, setEdgePairingLoading] = useState(false);
  const [edgePairingError, setEdgePairingError] = useState('');
  const [edgeCopyNotice, setEdgeCopyNotice] = useState('');

  const loadKeys = useCallback(async () => {
    setLoadingKeys(true);
    setError('');
    try {
      const data = await getKeys();
      setSummary(data);
    } catch (err) {
      setError(err?.message || 'No se pudo leer el estado de las llaves.');
    } finally {
      setLoadingKeys(false);
    }
  }, []);

  useEffect(() => {
    loadKeys();
  }, [loadKeys]);

  const loadEdgeStatus = useCallback(async () => {
    try {
      const data = await getEdgeStatus();
      setEdgeStatus(data);
    } catch {
      // No bloquear Ajustes si edge/status aún no está disponible
    }
  }, []);

  useEffect(() => {
    let active = true;
    getEdgeStatus()
      .then((data) => {
        if (active) setEdgeStatus(data);
      })
      .catch(() => {
        // Silencioso si no hay conexión o sesión autorizada
      });
    return () => {
      active = false;
    };
  }, []);

  const handleLoadEdgePairing = async () => {
    if (edgePairingLoading) return;
    setEdgePairingLoading(true);
    setEdgePairingError('');
    setEdgeCopyNotice('');
    try {
      const data = await getEdgePairing();
      setEdgePairing(data);
      loadEdgeStatus();
    } catch (err) {
      setEdgePairingError(
        err?.message || 'No se pudo generar el código QR de emparejamiento.'
      );
    } finally {
      setEdgePairingLoading(false);
    }
  };

  const handleCopyEdgeText = async (text, label) => {
    if (!text) return;
    if (!navigator.clipboard?.writeText) {
      setEdgeCopyNotice(
        `No se pudo acceder al portapapeles automáticamente; copia ${label} manualmente.`
      );
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
      setEdgeCopyNotice(`${label} copiado al portapapeles.`);
    } catch {
      setEdgeCopyNotice(`No se pudo copiar automáticamente; copia ${label} de forma manual.`);
    }
  };

  const metaFor = (keyName) =>
    summary?.keys?.find((k) => k.key === keyName) || {
      key: keyName,
      masked: '',
      configured: false,
    };

  const handleSave = async (event) => {
    event.preventDefault();
    if (saving) return;

    const payload = {};
    for (const [k, v] of Object.entries(drafts)) {
      const trimmed = String(v).trim();
      if (trimmed) {
        payload[k] = trimmed;
      }
    }

    if (Object.keys(payload).length === 0) {
      setNotice('Escribe al menos un valor nuevo antes de guardar.');
      return;
    }

    setSaving(true);
    setError('');
    setNotice('');
    try {
      const updated = await saveKeys(payload);
      setSummary(updated);
      setDrafts({});
      setNotice('Llaves guardadas en backend/.env (modo 0600).');
      refreshStatus();
    } catch (err) {
      setError(err?.message || 'No se pudieron guardar las llaves.');
    } finally {
      setSaving(false);
    }
  };

  const handleConfirmClearKey = async (keyName) => {
    setSaving(true);
    setError('');
    setNotice('');
    try {
      const updated = await saveKeys({ [keyName]: '' });
      setSummary(updated);
      setPendingClearKey('');
      setDrafts((prev) => {
        const next = { ...prev };
        delete next[keyName];
        return next;
      });
      setNotice(`Se eliminó ${keyName}.`);
      refreshStatus();
    } catch (err) {
      setError(err?.message || `No se pudo eliminar ${keyName}.`);
    } finally {
      setSaving(false);
    }
  };

  const handleSavePairing = async (event) => {
    event.preventDefault();
    if (pairingBusy) return;

    const candidate = pairingInput.trim();
    setPairingError('');
    setPairingNotice('');

    if (!candidate) {
      clearStoredToken();
      window.dispatchEvent(new Event('alfred-token-changed'));
      setPairingNotice('Token local eliminado de este dispositivo.');
      return;
    }

    setPairingBusy(true);
    try {
      await checkAuth(candidate);
      setStoredToken(candidate);
      window.dispatchEvent(new Event('alfred-token-changed'));
      setPairingNotice('Token verificado y guardado en este navegador.');
      refreshStatus();
    } catch (err) {
      setPairingError(
        err?.status === 403
          ? 'El servidor rechazó ese token.'
          : err?.message || 'No se pudo comprobar el token.'
      );
    } finally {
      setPairingBusy(false);
    }
  };

  const renderFieldRow = ({ key, label, secret, placeholder }) => {
    const info = metaFor(key);
    const awaitingConfirm = pendingClearKey === key;

    return (
      <div className="kv-row" key={key}>
        <div>
          <label htmlFor={`key-${key}`} className="field-label">
            {label}
          </label>
          <span className={`state-tag ${!loadingKeys && info.configured ? 'ok' : ''}`}>
            {loadingKeys
              ? 'Cargando...'
              : info.configured
                ? info.masked || 'configurado'
                : 'no configurado'}
          </span>
        </div>
        <div className="key-input-group">
          <input
            id={`key-${key}`}
            type={secret ? 'password' : 'text'}
            className="input mono"
            autoComplete="off"
            value={drafts[key] || ''}
            onChange={(e) => setDrafts((prev) => ({ ...prev, [key]: e.target.value }))}
            placeholder={
              placeholder ||
              (!loadingKeys && info.configured
                ? 'Dejar vacío para conservar'
                : 'Sin configurar')
            }
          />
          {!loadingKeys && info.configured && !awaitingConfirm && (
            <button
              type="button"
              className="btn btn-compact"
              disabled={saving}
              onClick={() => setPendingClearKey(key)}
            >
              Quitar
            </button>
          )}
          {awaitingConfirm && (
            <div className="inline-confirm" role="group" aria-label={`Confirmar borrado de ${label}`}>
              <button
                type="button"
                className="btn btn-compact btn-danger"
                disabled={saving}
                onClick={() => handleConfirmClearKey(key)}
              >
                Confirmar
              </button>
              <button
                type="button"
                className="btn btn-compact"
                disabled={saving}
                onClick={() => setPendingClearKey('')}
              >
                Cancelar
              </button>
            </div>
          )}
        </div>
      </div>
    );
  };

  const stt = voiceStatus?.stt;
  const tts = voiceStatus?.tts;

  return (
    <div className="page-frame">
      <header className="page-header">
        <div>
          <h1 className="page-title">Ajustes</h1>
          <p className="page-subtitle">
            Las credenciales se guardan únicamente en <code className="mono">backend/.env</code> con permisos <code className="mono">0600</code>.
          </p>
        </div>
      </header>

      {error && (
        <div className="banner banner-err" role="alert">
          <span>{error}</span>
        </div>
      )}
      {notice && (
        <div className="banner banner-ok" role="status">
          <span>{notice}</span>
        </div>
      )}

      <form onSubmit={handleSave} style={{ display: 'flex', flexDirection: 'column', gap: 'var(--space-5)' }}>
        <section className="section-block">
          <h2 className="section-title">Proveedores LLM</h2>
          <p className="section-desc">
            {loadingKeys
              ? 'Consultando proveedores configurados...'
              : `Activos ahora: ${
                  summary?.providers?.length
                    ? summary.providers.join(', ')
                    : 'ninguno configurado'
                }.`}
          </p>
          <div className="kv-list">{LLM_FIELDS.map(renderFieldRow)}</div>
        </section>

        <section className="section-block">
          <h2 className="section-title">Integraciones opcionales (Gmail y calendario)</h2>
          <p className="section-desc">
            {loadingKeys
              ? 'Consultando estado...'
              : `Gmail: ${
                  summary?.gmail_configured ? 'configurado' : 'no configurado'
                } | Calendario ICS: ${
                  summary?.calendar_configured ? 'configurado' : 'no configurado'
                }.`}
          </p>
          <div className="kv-list">{OPTIONAL_FIELDS.map(renderFieldRow)}</div>
        </section>

        <div>
          <button type="submit" className="btn btn-primary" disabled={saving || loadingKeys}>
            {saving ? 'Guardando...' : 'Guardar llaves'}
          </button>
        </div>
      </form>

      <section className="section-block">
        <h2 className="section-title">Estado de voz local</h2>
        <div className="kv-list">
          <div className="kv-row">
            <span className="field-label">Handy STT (Parakeet V3)</span>
            <span className={`state-tag ${stt?.parakeet_installed ? 'ok' : 'warn'}`}>
              {stt?.parakeet_installed ? 'Instalado' : 'No instalado'}
              {stt?.parakeet_dir ? ` (${stt.parakeet_dir})` : ''}
            </span>
          </div>
          <div className="kv-row">
            <span className="field-label">Silero VAD v4</span>
            <span className={`state-tag ${stt?.vad_installed ? 'ok' : 'warn'}`}>
              {stt?.vad_installed ? 'Instalado' : 'No instalado'}
            </span>
          </div>
          <div className="kv-row">
            <span className="field-label">
              {tts?.engine === 'piper-vits'
                ? 'Piper VITS (local rápido)'
                : 'Kokoro-82M (local offline)'}
            </span>
            <span className={`state-tag ${tts?.ready ? 'ok' : 'warn'}`}>
              {tts?.ready ? 'Listo' : 'No listo'}
              {Array.isArray(tts?.voices_installed)
                ? ` (${tts.voices_installed.length} ${
                    tts.voices_installed.length === 1 ? 'voz' : 'voces'
                  }${tts.voices_installed.length > 0 ? `: ${tts.voices_installed.join(', ')}` : ''})`
                : ''}
            </span>
          </div>
        </div>
      </section>

      <section className="section-block">
        <h2 className="section-title">Motorola Moto G31 (alfred-edge) y emparejamiento QR</h2>
        <p className="section-desc">
          Túnel WebSocket <code className="mono">/v1/alfred/edge/ws</code> protegido por Tailscale para telemetría, capturas offline y órdenes confirmadas.
        </p>
        <div className="kv-list">
          <div className="kv-row">
            <span className="field-label">Estado del enlace</span>
            <span className={`state-tag ${edgeStatus?.connected ? 'ok' : 'warn'}`}>
              {edgeStatus?.connected
                ? `Conectado (${edgeStatus.device || 'moto-g31'})`
                : 'Desconectado'}
            </span>
          </div>
          <div className="kv-row">
            <span className="field-label">Telemetría</span>
            <span className="state-tag mono">
              {formatEdgeTelemetry(edgeStatus?.telemetry)}
            </span>
          </div>
        </div>
        <div className="pairing-actions">
          <button
            type="button"
            className="btn btn-primary"
            disabled={edgePairingLoading}
            onClick={handleLoadEdgePairing}
          >
            {edgePairingLoading
              ? 'Generando QR...'
              : edgePairing
                ? 'Actualizar QR'
                : 'Mostrar QR de emparejamiento'}
          </button>
          {edgePairing && (
            <button
              type="button"
              className="btn"
              onClick={() => {
                setEdgePairing(null);
                setEdgeCopyNotice('');
              }}
            >
              Ocultar QR
            </button>
          )}
        </div>
        {edgePairingError && (
          <div className="banner banner-err" role="alert">
            <span>{edgePairingError}</span>
          </div>
        )}
        {edgeCopyNotice && (
          <div className="banner banner-ok" role="status">
            <span>{edgeCopyNotice}</span>
          </div>
        )}
        {edgePairing && (
          <div className="edge-qr-panel">
            {typeof edgePairing.qr_data_uri === 'string' &&
              edgePairing.qr_data_uri.startsWith('data:image/svg+xml;') && (
                <img
                  src={edgePairing.qr_data_uri}
                  alt="Código QR de emparejamiento para Motorola Moto G31"
                  className="edge-qr-image"
                />
              )}
            <div className="edge-qr-meta">
              <div className="field">
                <span className="field-label">Endpoint WebSocket</span>
                <code className="confirm-path">{edgePairing.ws_url}</code>
                <div>
                  <button
                    type="button"
                    className="btn btn-compact"
                    onClick={() => handleCopyEdgeText(edgePairing.ws_url, 'ws_url')}
                  >
                    Copiar ws_url
                  </button>
                </div>
              </div>
              <div className="field">
                <span className="field-label">
                  Configuración en <code className="mono">/data/adb/alfred/keys.env</code>
                </span>
                <pre className="query-output mono">{edgePairing.env_snippet}</pre>
                <div>
                  <button
                    type="button"
                    className="btn btn-compact"
                    onClick={() => handleCopyEdgeText(edgePairing.env_snippet, 'keys.env')}
                  >
                    Copiar keys.env
                  </button>
                </div>
              </div>
            </div>
          </div>
        )}
      </section>

      <section className="section-block">
        <h2 className="section-title">Emparejamiento Tailscale</h2>
        <p className="section-desc">
          Token <code className="mono">X-Alfred-Token</code> guardado en este navegador para conexiones remotas.
        </p>
        <form onSubmit={handleSavePairing} className="key-input-group">
          <label htmlFor="pairing-token-settings" className="sr-only">
            X-Alfred-Token
          </label>
          <input
            id="pairing-token-settings"
            type="password"
            className="input mono"
            value={pairingInput}
            onChange={(e) => setPairingInput(e.target.value)}
            placeholder="ALFRED_ACCESS_TOKEN"
          />
          <button type="submit" className="btn" disabled={pairingBusy}>
            {pairingBusy ? 'Verificando...' : 'Verificar y guardar'}
          </button>
        </form>
        {pairingError && (
          <div className="banner banner-err" role="alert">
            <span>{pairingError}</span>
          </div>
        )}
        {pairingNotice && (
          <div className="banner banner-ok" role="status">
            <span>{pairingNotice}</span>
          </div>
        )}
      </section>
    </div>
  );
}
