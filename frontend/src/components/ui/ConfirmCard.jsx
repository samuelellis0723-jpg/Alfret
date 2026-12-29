import { useEffect, useId, useState } from 'react';

function computeRemaining(deadlineMs) {
  return Math.max(0, Math.ceil((deadlineMs - Date.now()) / 1000));
}

export default function ConfirmCard({
  action,
  onConfirm,
  onCancel,
  ttlSeconds = 120,
  busy = false,
}) {
  const titleId = useId();
  const descId = useId();
  const [deadlineMs, setDeadlineMs] = useState(() => Date.now() + ttlSeconds * 1000);
  const [remaining, setRemaining] = useState(() => Math.max(0, ttlSeconds));

  useEffect(() => {
    const nextDeadline = Date.now() + ttlSeconds * 1000;
    setDeadlineMs(nextDeadline);
    setRemaining(computeRemaining(nextDeadline));

    if (ttlSeconds <= 0) return undefined;
    const timer = window.setInterval(() => {
      const left = computeRemaining(nextDeadline);
      setRemaining(left);
      if (left <= 0) {
        window.clearInterval(timer);
      }
    }, 1000);
    return () => window.clearInterval(timer);
  }, [action?.id, ttlSeconds]);

  if (!action) return null;

  const expired = remaining <= 0 || Date.now() >= deadlineMs;

  return (
    <section
      className="confirm-card"
      role="alertdialog"
      aria-labelledby={titleId}
      aria-describedby={descId}
      data-action-id={action.id || ''}
    >
      <div className="confirm-header">
        <h3 id={titleId} className="confirm-title">
          Confirmación requerida
        </h3>
        <span className="confirm-timer" aria-label="Tiempo restante para confirmar">
          {expired ? 'Expirada' : `${remaining}s`}
        </span>
      </div>

      <p id={descId} className="confirm-body">
        {action.description || 'Esta acción requiere tu aprobación explícita.'}
      </p>

      {(action.path || action.reason) && (
        <p className="confirm-meta">
          {action.path && (
            <>
              Ruta: <span className="confirm-path">{action.path}</span>{' '}
            </>
          )}
          {action.reason && <span>{action.reason}</span>}
        </p>
      )}

      <div className="confirm-actions">
        <button
          type="button"
          className="btn btn-primary"
          disabled={busy || expired}
          onClick={() => onConfirm?.(action)}
        >
          Sí
        </button>
        <button
          type="button"
          className="btn"
          disabled={busy}
          onClick={() => onCancel?.(action)}
        >
          Cancelar
        </button>
      </div>
    </section>
  );
}
