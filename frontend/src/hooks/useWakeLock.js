import { useCallback, useEffect, useRef, useState } from 'react';

export default function useWakeLock() {
  const supported = typeof navigator !== 'undefined' && 'wakeLock' in navigator;
  const [active, setActive] = useState(false);
  const [error, setError] = useState('');
  const sentinelRef = useRef(null);
  const wantedRef = useRef(false);
  const mountedRef = useRef(true);

  const release = useCallback(async () => {
    wantedRef.current = false;
    if (sentinelRef.current) {
      const sentinel = sentinelRef.current;
      sentinelRef.current = null;
      try {
        await sentinel.release();
      } catch {
        // Ignorar error al liberar bloqueo
      }
    }
    if (mountedRef.current) {
      setActive(false);
    }
  }, []);

  const acquire = useCallback(async () => {
    if (!supported) {
      setError('Este navegador no soporta Wake Lock.');
      return false;
    }
    wantedRef.current = true;
    setError('');
    try {
      const sentinel = await navigator.wakeLock.request('screen');
      if (!mountedRef.current || !wantedRef.current) {
        sentinel.release().catch(() => {});
        return false;
      }
      sentinelRef.current = sentinel;
      setActive(true);
      sentinel.addEventListener('release', () => {
        if (sentinelRef.current === sentinel) {
          sentinelRef.current = null;
          if (mountedRef.current) {
            setActive(false);
          }
        }
      });
      return true;
    } catch (err) {
      if (mountedRef.current) {
        setError(err?.message || 'No se pudo mantener la pantalla encendida.');
        setActive(false);
      }
      return false;
    }
  }, [supported]);

  const toggle = useCallback(() => {
    if (active) {
      return release();
    }
    return acquire();
  }, [acquire, active, release]);

  useEffect(() => {
    mountedRef.current = true;
    const onVisibility = () => {
      if (document.visibilityState === 'visible' && wantedRef.current && !sentinelRef.current) {
        acquire();
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      mountedRef.current = false;
      document.removeEventListener('visibilitychange', onVisibility);
      release();
    };
  }, [acquire, release]);

  return { supported, active, error, toggle, acquire, release };
}
