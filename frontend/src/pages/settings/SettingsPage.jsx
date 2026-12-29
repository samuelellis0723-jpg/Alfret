import { useCallback, useEffect, useState } from 'react';
import { useAlfred } from '../../context/AlfredContext.jsx';
import {
  checkAuth,
  clearStoredToken,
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
      setNotice('Llaves guardadas en ~/.config/alfred/keys.env (modo 0600).');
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
            Las credenciales se guardan únicamente en <code className="mono">~/.config/alfred/keys.env</code> con permisos <code className="mono">0600</code>.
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
            <span className="field-label">Edge TTS</span>
            <span className={`state-tag ${tts?.enabled ? 'ok' : ''}`}>
              {tts?.enabled ? 'Habilitado' : 'Deshabilitado'}
              {tts?.cache_dir ? ` (${tts.cache_dir})` : ''}
            </span>
          </div>
        </div>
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
