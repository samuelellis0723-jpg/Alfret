import { useCallback, useEffect, useState } from 'react';
import { useAlfred } from '../../context/AlfredContext.jsx';
import {
  checkAuth,
  clearStoredToken,
  getKeys,
  getStoredToken,
  saveKeys,
  setStoredToken,
} from '../../services/alfredApi.js';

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
  const [drafts, setDrafts] = useState({});
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  const [pairingInput, setPairingInput] = useState(() => getStoredToken());
  const [pairingStatus, setPairingStatus] = useState('');

  const loadKeys = useCallback(async () => {
    setError('');
    try {
      const data = await getKeys();
      setSummary(data);
    } catch (err) {
      setError(err?.message || 'No se pudo leer el estado de las llaves.');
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

  const handleClearKey = async (keyName) => {
    setSaving(true);
    setError('');
    setNotice('');
    try {
      const updated = await saveKeys({ [keyName]: '' });
      setSummary(updated);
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
    const candidate = pairingInput.trim();
    setPairingStatus('');
    if (!candidate) {
      clearStoredToken();
      setPairingStatus('Token local eliminado de este dispositivo.');
      return;
    }
    try {
      await checkAuth(candidate);
      setStoredToken(candidate);
      setPairingStatus('Token verificado y guardado en este navegador.');
    } catch (err) {
      setPairingStatus(
        err?.status === 403
          ? 'El servidor rechazó ese token.'
          : err?.message || 'No se pudo comprobar el token.'
      );
    }
  };

  const renderFieldRow = ({ key, label, secret, placeholder }) => {
    const info = metaFor(key);
    return (
      <div className="kv-row" key={key}>
        <div>
          <label htmlFor={`key-${key}`} className="field-label">
            {label}
          </label>
          <span className={`state-tag ${info.configured ? 'ok' : ''}`}>
            {info.configured ? info.masked || 'configurado' : 'no configurado'}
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
            placeholder={placeholder || (info.configured ? 'Dejar vacío para conservar' : 'Sin configurar')}
          />
          {info.configured && (
            <button
              type="button"
              className="btn btn-compact"
              disabled={saving}
              onClick={() => handleClearKey(key)}
            >
              Quitar
            </button>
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
            Activos ahora:{' '}
            {summary?.providers?.length ? summary.providers.join(', ') : 'ninguno configurado'}.
          </p>
          <div className="kv-list">{LLM_FIELDS.map(renderFieldRow)}</div>
        </section>

        <section className="section-block">
          <h2 className="section-title">Integraciones opcionales (Gmail y calendario)</h2>
          <p className="section-desc">
            Gmail: {summary?.gmail_configured ? 'configurado' : 'no configurado'} | Calendario ICS:{' '}
            {summary?.calendar_configured ? 'configurado' : 'no configurado'}.
          </p>
          <div className="kv-list">{OPTIONAL_FIELDS.map(renderFieldRow)}</div>
        </section>

        <div>
          <button type="submit" className="btn btn-primary" disabled={saving}>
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
          <button type="submit" className="btn">
            Verificar y guardar
          </button>
        </form>
        {pairingStatus && <p className="field-hint" role="status">{pairingStatus}</p>}
      </section>
    </div>
  );
}
