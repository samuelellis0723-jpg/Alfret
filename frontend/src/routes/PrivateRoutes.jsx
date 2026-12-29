import { useCallback, useEffect, useRef, useState } from 'react';
import {
  checkAuth,
  clearStoredToken,
  getStoredToken,
  isLocalOrigin,
  setStoredToken,
} from '../services/alfred-service.js';

export default function PrivateRoutes({ children }) {
  const local = isLocalOrigin();
  const [status, setStatus] = useState(() => {
    if (local) return 'authorized';
    return getStoredToken() ? 'checking' : 'needs_token';
  });
  const [inputToken, setInputToken] = useState('');
  const [error, setError] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const checkGenRef = useRef(0);

  const verifyStoredToken = useCallback(() => {
    if (isLocalOrigin()) {
      setError('');
      setStatus('authorized');
      return;
    }

    const saved = getStoredToken();
    if (!saved) {
      checkGenRef.current += 1;
      setStatus('needs_token');
      return;
    }

    const gen = ++checkGenRef.current;
    setStatus('checking');
    setError('');

    checkAuth(saved)
      .then(() => {
        if (checkGenRef.current === gen) {
          setError('');
          setStatus('authorized');
        }
      })
      .catch((err) => {
        if (checkGenRef.current !== gen) return;
        if (err?.status === 403 || err?.requiresToken) {
          clearStoredToken();
          setError('El token guardado fue rechazado. Ingresa uno vigente.');
          setStatus('needs_token');
        } else {
          // Fail closed: nunca montar rutas protegidas sin verificar acceso remoto
          setError(
            err?.message ||
              'No se pudo verificar el acceso remoto con el servidor de Alfred.'
          );
          setStatus('error');
        }
      });
  }, []);

  useEffect(() => {
    if (local) {
      setStatus('authorized');
      return undefined;
    }

    verifyStoredToken();

    const onTokenChanged = () => {
      verifyStoredToken();
    };
    window.addEventListener('alfred-token-changed', onTokenChanged);
    window.addEventListener('storage', onTokenChanged);
    return () => {
      checkGenRef.current += 1;
      window.removeEventListener('alfred-token-changed', onTokenChanged);
      window.removeEventListener('storage', onTokenChanged);
    };
  }, [local, verifyStoredToken]);

  const handleSubmit = async (event) => {
    event.preventDefault();
    const candidate = inputToken.trim();
    if (!candidate) {
      setError('Escribe el valor de ALFRED_ACCESS_TOKEN.');
      return;
    }

    setSubmitting(true);
    setError('');
    try {
      await checkAuth(candidate);
      setStoredToken(candidate);
      setInputToken('');
      setStatus('authorized');
    } catch (err) {
      setError(
        err?.status === 403
          ? 'Token inválido. Revisa ALFRED_ACCESS_TOKEN en ~/.config/alfred/keys.env.'
          : err?.message || 'No se pudo verificar el token con el servidor.'
      );
    } finally {
      setSubmitting(false);
    }
  };

  const handleSwitchToken = () => {
    checkGenRef.current += 1;
    clearStoredToken();
    setError('');
    setInputToken('');
    setStatus('needs_token');
  };

  if (status === 'authorized') {
    return children;
  }

  if (status === 'checking') {
    return (
      <div className="pairing-shell">
        <div className="pairing-panel" aria-live="polite">
          <h1 className="pairing-title">Verificando acceso</h1>
          <p className="section-desc">
            Comprobando tu token de acceso remoto con el servidor de Alfred.
          </p>
        </div>
      </div>
    );
  }

  if (status === 'error') {
    return (
      <div className="pairing-shell">
        <div className="pairing-panel" role="alert">
          <h1 className="pairing-title">Sin verificación remota</h1>
          <p className="section-desc">
            No se mostró la aplicación porque no fue posible comprobar tu sesión
            remota con el servidor.
          </p>
          {error && (
            <div className="banner banner-err">
              <span>{error}</span>
            </div>
          )}
          <div className="pairing-actions">
            <button
              type="button"
              className="btn btn-primary"
              onClick={verifyStoredToken}
            >
              Reintentar
            </button>
            <button
              type="button"
              className="btn"
              onClick={handleSwitchToken}
            >
              Cambiar token
            </button>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="pairing-shell">
      <form className="pairing-panel" onSubmit={handleSubmit}>
        <h1 className="pairing-title">Emparejar dispositivo</h1>
        <p className="section-desc">
          Estás accediendo desde un origen remoto. Ingresa el token{' '}
          <code className="mono">X-Alfred-Token</code> guardado en{' '}
          <code className="mono">~/.config/alfred/keys.env</code>.
        </p>

        {error && (
          <div className="banner banner-err" role="alert">
            <span>{error}</span>
          </div>
        )}

        <div className="field">
          <label htmlFor="alfred-pairing-token" className="field-label">
            Token de acceso
          </label>
          <input
            id="alfred-pairing-token"
            type="password"
            className="input mono"
            autoComplete="off"
            value={inputToken}
            onChange={(e) => setInputToken(e.target.value)}
            placeholder="Pega ALFRED_ACCESS_TOKEN"
            required
          />
        </div>

        <button type="submit" className="btn btn-primary" disabled={submitting}>
          {submitting ? 'Verificando...' : 'Conectar'}
        </button>
      </form>
    </div>
  );
}
