import { useCallback, useEffect, useRef, useState } from 'react';
import {
  startSkydive,
  stepSkydive,
  stopSkydive,
} from '../services/alfred-service.js';

const BLOCKED_LABELS = {
  password_field_active: 'Captura bloqueada: campo de contraseña o gestor de claves activo.',
  escape_pressed: 'Modo Pantalla detenido por la tecla Escape.',
  mouse_moved: 'Modo Pantalla detenido por movimiento del ratón superior a 40 px.',
};

export default function useSkydive() {
  const [active, setActive] = useState(false);
  const [busy, setBusy] = useState(false);
  const [lastSummary, setLastSummary] = useState('');
  const [blockedReason, setBlockedReason] = useState(null);
  const [error, setError] = useState('');

  const mountedRef = useRef(true);
  const stopInFlightRef = useRef(false);
  const stopRef = useRef(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const start = useCallback(async () => {
    setBusy(true);
    setError('');
    setBlockedReason(null);
    try {
      const res = await startSkydive();
      if (!mountedRef.current) return null;
      const isActive = Boolean(res?.active ?? true);
      setActive(isActive);
      if (typeof res?.last_summary === 'string') {
        setLastSummary(res.last_summary);
      }
      if (typeof res?.last_blocked_reason === 'string' && res.last_blocked_reason) {
        setBlockedReason(res.last_blocked_reason);
      }
      return res;
    } catch (err) {
      if (mountedRef.current) {
        setActive(false);
        setError(err?.message || 'No se pudo iniciar Modo Pantalla.');
      }
      return null;
    } finally {
      if (mountedRef.current) {
        setBusy(false);
      }
    }
  }, []);

  const stop = useCallback(async () => {
    if (stopInFlightRef.current) return null;
    stopInFlightRef.current = true;
    setActive(false);
    setBusy(true);
    try {
      const res = await stopSkydive();
      if (!mountedRef.current) return null;
      setActive(false);
      return res;
    } catch (err) {
      if (mountedRef.current) {
        setActive(false);
        setError(err?.message || 'No se pudo detener Modo Pantalla en el servidor.');
      }
      return null;
    } finally {
      stopInFlightRef.current = false;
      if (mountedRef.current) {
        setBusy(false);
      }
    }
  }, []);

  useEffect(() => {
    stopRef.current = stop;
  }, [stop]);

  useEffect(() => {
    if (!active) return undefined;
    const onKeyDown = (event) => {
      if (event.key === 'Escape') {
        stopRef.current?.();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [active]);

  const step = useCallback(async (prompt) => {
    setBusy(true);
    setError('');
    try {
      const payload = typeof prompt === 'string' && prompt.trim() ? { prompt: prompt.trim() } : {};
      const res = await stepSkydive(payload);
      if (!mountedRef.current) return null;
      if (res?.blocked) {
        const reason = res.blocked_reason || 'blocked';
        setActive(false);
        setBlockedReason(reason);
        setError(res.error || BLOCKED_LABELS[reason] || 'Captura bloqueada por seguridad.');
        return null;
      }
      setBlockedReason(null);
      setLastSummary(typeof res?.summary === 'string' ? res.summary : '');
      return res;
    } catch (err) {
      if (!mountedRef.current) return null;
      const isBlocked =
        err?.status === 423 ||
        Boolean(err?.blocked) ||
        Boolean(err?.blockedReason);
      if (isBlocked) {
        const reason = err?.blockedReason || 'blocked';
        setActive(false);
        setBlockedReason(reason);
        setError(err?.message || BLOCKED_LABELS[reason] || 'Captura bloqueada por seguridad.');
      } else if (err?.status === 409) {
        setActive(false);
        setError(err?.message || 'La sesión de Modo Pantalla no está activa.');
      } else {
        setError(err?.message || 'No se pudo analizar la pantalla.');
      }
      return null;
    } finally {
      if (mountedRef.current) {
        setBusy(false);
      }
    }
  }, []);

  const clearError = useCallback(() => {
    setError('');
    setBlockedReason(null);
  }, []);

  return {
    active,
    busy,
    lastSummary,
    blockedReason,
    error,
    start,
    stop,
    step,
    clearError,
  };
}
