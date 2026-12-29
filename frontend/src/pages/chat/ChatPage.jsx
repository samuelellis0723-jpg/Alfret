import { useCallback, useEffect, useRef, useState } from 'react';
import ConfirmCard from '../../components/ui/ConfirmCard.jsx';
import { MicIcon, VolumeIcon } from '../../components/ui/Icons.jsx';
import { useAlfred } from '../../context/AlfredContext.jsx';
import useHandsFreeVad from '../../hooks/useHandsFreeVad.js';
import useTtsPlayer from '../../hooks/useTtsPlayer.js';
import useWakeLock from '../../hooks/useWakeLock.js';
import {
  confirmAction,
  getChatHistory,
  streamChat,
} from '../../services/alfred-service.js';

const CONVERSATION_ID = 'default';

function prefersReducedMotion() {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

export default function ChatPage() {
  const { onboardingPending, setOnboardingPending, refreshStatus } = useAlfred();
  const [messages, setMessages] = useState([]);
  const [loadingHistory, setLoadingHistory] = useState(true);
  const [input, setInput] = useState('');
  const [streaming, setStreaming] = useState(false);
  const [error, setError] = useState('');
  const [toolStatus, setToolStatus] = useState('');
  const [pendingConfirm, setPendingConfirm] = useState(null);
  const [confirmBusy, setConfirmBusy] = useState(false);
  const [autoSpeak, setAutoSpeak] = useState(false);

  const abortRef = useRef(null);
  const scrollRef = useRef(null);
  const bottomRef = useRef(null);
  const nearBottomRef = useRef(true);
  const autoSpeakRef = useRef(false);
  const sendMessageRef = useRef(null);

  const tts = useTtsPlayer();
  const wakeLock = useWakeLock();

  useEffect(() => {
    autoSpeakRef.current = autoSpeak;
  }, [autoSpeak]);

  useEffect(() => {
    let cancelled = false;
    setLoadingHistory(true);
    getChatHistory(CONVERSATION_ID)
      .then((res) => {
        if (cancelled) return;
        const loaded = Array.isArray(res?.messages) ? res.messages : [];
        setMessages(
          loaded.map((m) => ({
            id: `db-${m.id}`,
            role: m.role,
            content: m.content,
          }))
        );
      })
      .catch((err) => {
        if (!cancelled && err?.status !== 403) {
          setError(err?.message || 'No se pudo cargar el historial.');
        }
      })
      .finally(() => {
        if (!cancelled) {
          setLoadingHistory(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const handleScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
    nearBottomRef.current = distance <= 140;
  }, []);

  useEffect(() => {
    if (!nearBottomRef.current) return;
    bottomRef.current?.scrollIntoView({
      behavior: prefersReducedMotion() ? 'auto' : 'smooth',
      block: 'end',
    });
  }, [messages, pendingConfirm, toolStatus]);

  const sendMessage = useCallback(
    async (rawText) => {
      const text = String(rawText ?? input).trim();
      if (!text || streaming) return;

      tts.stop();
      setError('');
      setToolStatus('');
      setInput('');
      nearBottomRef.current = true;

      const userId = `u-${Date.now()}`;
      const assistantId = `a-${Date.now()}`;
      let fullReply = '';

      setMessages((prev) => [
        ...prev,
        { id: userId, role: 'user', content: text },
        { id: assistantId, role: 'assistant', content: '' },
      ]);

      const controller = new AbortController();
      abortRef.current = controller;
      setStreaming(true);

      try {
        await streamChat({
          conversationId: CONVERSATION_ID,
          message: text,
          signal: controller.signal,
          onEvent: (type, data) => {
            if (type === 'meta') {
              if (typeof data?.onboarding_pending === 'boolean') {
                setOnboardingPending(data.onboarding_pending);
              }
            } else if (type === 'delta') {
              const chunk = String(data?.text || '');
              if (chunk) {
                fullReply += chunk;
                setMessages((prev) =>
                  prev.map((m) =>
                    m.id === assistantId ? { ...m, content: fullReply } : m
                  )
                );
              }
            } else if (type === 'tool') {
              if (data?.status === 'running') {
                setToolStatus(`Consultando ${data.name}...`);
              } else {
                setToolStatus('');
              }
            } else if (type === 'confirm') {
              setPendingConfirm(data);
            } else if (type === 'error') {
              setError(data?.message || 'Ocurrió un error en la respuesta.');
            }
          },
        });

        if (autoSpeakRef.current && fullReply.trim()) {
          tts.speak(fullReply);
        }
      } catch (err) {
        if (err?.name !== 'AbortError') {
          setError(err?.message || 'Error al comunicarse con Alfred.');
        }
      } finally {
        setStreaming(false);
        setToolStatus('');
        if (abortRef.current === controller) {
          abortRef.current = null;
        }
        setMessages((prev) =>
          prev.filter((m) => !(m.id === assistantId && !m.content.trim()))
        );
      }
    },
    [input, setOnboardingPending, streaming, tts]
  );

  useEffect(() => {
    sendMessageRef.current = sendMessage;
  }, [sendMessage]);

  const vad = useHandsFreeVad({
    onTranscript: (text, originMode) => {
      if (originMode === 'handsfree') {
        sendMessageRef.current?.(text);
      } else {
        setInput((prev) => (prev ? `${prev} ${text}` : text));
      }
    },
    onBargeIn: () => {
      tts.stop();
    },
  });

  const handleStopStream = () => {
    abortRef.current?.abort();
    tts.stop();
  };

  const handleResolveConfirm = async (action, approved) => {
    setConfirmBusy(true);
    setError('');
    try {
      const res = await confirmAction(CONVERSATION_ID, {
        approved,
        actionId: action?.id,
      });
      setPendingConfirm(null);
      const replyText =
        res?.message ||
        (res?.status === 'cancelled'
          ? 'Acción cancelada. No se realizaron cambios.'
          : res?.status === 'expired'
            ? 'La confirmación expiró y no se ejecutó.'
            : 'Listo.');
      setMessages((prev) => [
        ...prev,
        { id: `c-${Date.now()}`, role: 'assistant', content: replyText },
      ]);
      refreshStatus();
    } catch (err) {
      setError(err?.message || 'No se pudo procesar la confirmación.');
    } finally {
      setConfirmBusy(false);
    }
  };

  const handleFormSubmit = (event) => {
    event.preventDefault();
    sendMessage();
  };

  const handleKeyDown = (event) => {
    if (event.nativeEvent?.isComposing) return;
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      sendMessage();
    }
  };

  const togglePtt = () => {
    if (vad.isRecordingPtt) {
      vad.stopPushToTalk();
    } else {
      vad.startPushToTalk();
    }
  };

  const toggleHandsFree = () => {
    if (vad.isHandsFree) {
      vad.stopHandsFree();
    } else {
      vad.startHandsFree();
    }
  };

  const voiceBadgeText =
    vad.status === 'listening'
      ? 'Escuchando en manos libres'
      : vad.status === 'speaking'
        ? 'Capturando tu voz'
        : vad.status === 'transcribing'
          ? 'Transcribiendo con Parakeet'
          : tts.isSpeaking
            ? 'Alfred hablando'
            : '';

  return (
    <section className="chat-page" aria-label="Conversación con Alfred">
      <header className="chat-header">
        <div className="chat-header-meta">
          <h1 className="chat-title">Chat</h1>
          {voiceBadgeText && (
            <span className="voice-pulse" aria-live="polite">
              <span className="voice-ring" aria-hidden="true" />
              {voiceBadgeText}
            </span>
          )}
        </div>
        <div className="chat-tools-bar">
          {tts.isSpeaking && (
            <button type="button" className="btn btn-compact" onClick={tts.stop}>
              Detener voz
            </button>
          )}
          <button
            type="button"
            className={`btn btn-compact${wakeLock.active ? ' btn-active' : ''}`}
            aria-pressed={wakeLock.active}
            disabled={!wakeLock.supported}
            onClick={wakeLock.toggle}
            title="Evita que la pantalla se apague en modo escritorio"
          >
            {wakeLock.active ? 'Pantalla activa' : 'Mantener pantalla'}
          </button>
        </div>
      </header>

      <div className="chat-scroll" ref={scrollRef} onScroll={handleScroll}>
        <div className="chat-inner">
          {onboardingPending && (
            <div className="banner banner-brass" role="status">
              <span>
                Entrevista inicial pendiente. Cuéntale a Alfred un poco sobre ti o tus
                prioridades para completar <code className="mono">10-Usuario/</code>.
              </span>
            </div>
          )}

          {(error || vad.error) && (
            <div className="banner banner-err" role="alert">
              <span>{error || vad.error}</span>
            </div>
          )}

          {tts.error && (
            <div className="banner banner-brass" role="status">
              <span>{tts.error}</span>
              <button
                type="button"
                className="btn btn-compact btn-ghost banner-dismiss"
                onClick={tts.clearError}
              >
                Cerrar
              </button>
            </div>
          )}

          {loadingHistory ? (
            <p className="section-desc" aria-live="polite">
              Cargando conversación...
            </p>
          ) : (
            messages.length === 0 &&
            !streaming && (
              <div className="chat-empty">
                <h2>¿En qué te apoyo ahora?</h2>
                <p>
                  Puedes escribir o activar el micrófono para consultar tu bóveda,
                  capturar pendientes o revisar el estado de tus herramientas.
                </p>
              </div>
            )
          )}

          {messages.map((msg) => (
            <article
              key={msg.id}
              className={`msg-row ${msg.role === 'user' ? 'user' : 'assistant'}`}
            >
              <span className="msg-author">
                {msg.role === 'user' ? 'Tú' : 'Alfred'}
              </span>
              <div className="msg-bubble">{msg.content}</div>
              {msg.role === 'assistant' && msg.content.trim() && (
                <button
                  type="button"
                  className="msg-speak-btn"
                  onClick={() => tts.speak(msg.content)}
                >
                  Leer en voz alta
                </button>
              )}
            </article>
          ))}

          {toolStatus && (
            <p className="tool-trace" aria-live="polite">
              {toolStatus}
            </p>
          )}

          {pendingConfirm && (
            <ConfirmCard
              action={pendingConfirm}
              busy={confirmBusy}
              ttlSeconds={120}
              onConfirm={(action) => handleResolveConfirm(action, true)}
              onCancel={(action) => handleResolveConfirm(action, false)}
            />
          )}

          <div ref={bottomRef} />
        </div>
      </div>

      <div className="chat-composer-wrap">
        <form className="chat-composer" onSubmit={handleFormSubmit}>
          <div className="composer-input-row">
            <label htmlFor="chat-input" className="sr-only">
              Mensaje para Alfred
            </label>
            <textarea
              id="chat-input"
              className="composer-textarea"
              rows={2}
              value={input}
              onChange={(e) => setInput(e.target.value)}
              onKeyDown={handleKeyDown}
              placeholder="Escribe un mensaje..."
              disabled={streaming}
            />
            {streaming ? (
              <button type="button" className="btn" onClick={handleStopStream}>
                Detener
              </button>
            ) : (
              <button
                type="submit"
                className="btn btn-primary"
                disabled={!input.trim()}
              >
                Enviar
              </button>
            )}
          </div>

          <div className="composer-controls">
            <div className="composer-voice-group">
              <button
                type="button"
                className={`btn btn-compact${vad.isRecordingPtt ? ' btn-active' : ''}`}
                aria-pressed={vad.isRecordingPtt}
                onClick={togglePtt}
              >
                <MicIcon size={15} />
                <span>{vad.isRecordingPtt ? 'Detener dictado' : 'Dictar'}</span>
              </button>
              <button
                type="button"
                className={`btn btn-compact${vad.isHandsFree ? ' btn-active' : ''}`}
                aria-pressed={vad.isHandsFree}
                onClick={toggleHandsFree}
              >
                <span>{vad.isHandsFree ? 'Pausar manos libres' : 'Manos libres'}</span>
              </button>
              <button
                type="button"
                className={`btn btn-compact${autoSpeak ? ' btn-active' : ''}`}
                aria-pressed={autoSpeak}
                onClick={() => setAutoSpeak((prev) => !prev)}
              >
                <VolumeIcon size={15} />
                <span>{autoSpeak ? 'Respuesta hablada' : 'Solo texto'}</span>
              </button>
            </div>
          </div>
        </form>
      </div>
    </section>
  );
}
