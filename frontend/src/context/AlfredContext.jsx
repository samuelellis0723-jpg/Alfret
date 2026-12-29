import { createContext, useCallback, useContext, useEffect, useState } from 'react';
import { getHealth, getVoiceStatus } from '../services/alfred-service.js';

const AlfredContext = createContext(null);

export function AlfredProvider({ children }) {
  const [health, setHealth] = useState(null);
  const [healthError, setHealthError] = useState('');
  const [voiceStatus, setVoiceStatus] = useState(null);
  const [onboardingPending, setOnboardingPending] = useState(false);

  const refreshStatus = useCallback(async () => {
    try {
      const h = await getHealth();
      setHealth(h);
      setHealthError('');
      setOnboardingPending(Boolean(h?.onboarding_pending));
    } catch (err) {
      setHealthError(err?.message || 'Sin conexión con el servidor');
    }

    try {
      const v = await getVoiceStatus();
      setVoiceStatus(v);
    } catch {
      // No bloquear la interfaz si voice/status requiere emparejamiento previo
    }
  }, []);

  useEffect(() => {
    refreshStatus();
    const id = window.setInterval(refreshStatus, 30000);
    return () => window.clearInterval(id);
  }, [refreshStatus]);

  const value = {
    health,
    healthError,
    voiceStatus,
    onboardingPending,
    setOnboardingPending,
    refreshStatus,
  };

  return <AlfredContext.Provider value={value}>{children}</AlfredContext.Provider>;
}

export function useAlfred() {
  const ctx = useContext(AlfredContext);
  if (!ctx) {
    throw new Error('useAlfred debe usarse dentro de AlfredProvider.');
  }
  return ctx;
}
