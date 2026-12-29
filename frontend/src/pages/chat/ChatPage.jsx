import { Component, lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import studyBgUrl from '../../assets/images/alfred-study-bg.webp';
import { resolveStageState } from '../../components/ui/alfred-stage-state.js';
import ConfirmCard from '../../components/ui/ConfirmCard.jsx';
import {
  ChevronDownIcon,
  ChevronUpIcon,
  MaximizeIcon,
  MicIcon,
  MinimizeIcon,
  PlusIcon,
  SendIcon,
  StopIcon,
  WaveformIcon,
} from '../../components/ui/Icons.jsx';
import { useAlfred } from '../../context/AlfredContext.jsx';
import useHandsFreeVad from '../../hooks/useHandsFreeVad.js';
import useSkydive from '../../hooks/useSkydive.js';
import useTtsPlayer, { splitIntoSentences } from '../../hooks/useTtsPlayer.js';
import useWakeLock from '../../hooks/useWakeLock.js';
import {
  confirmAction,
  getChatHistory,
  streamChat,
} from '../../services/alfred-service.js';

const CONVERSATION_ID = 'default';
const AlfredStage3D = lazy(() => import('../../components/ui/AlfredStage3D.jsx'));

export class Stage3DErrorBoundary extends Component {
  constructor(props) {
    super(props);
    this.state = { hasError: false };
  }

  static getDerivedStateFromError() {
    return { hasError: true };
  }

  render() {
    if (this.state.hasError) {
      return null;
    }
    return this.props.children;
  }
}

function useIsMobileLayout() {
  const [isMobile, setIsMobile] = useState(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
      return false;
    }
    return window.matchMedia('(max-width: 768px)').matches;
  });

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
      return undefined;
    }
    const mq = window.matchMedia('(max-width: 768px)');
    const onChange = (event) => setIsMobile(event.matches);
    setIsMobile(mq.matches);
    if (typeof mq.addEventListener === 'function') {
      mq.addEventListener('change', onChange);
      return () => mq.removeEventListener('change', onChange);
    }
    mq.addListener(onChange);
    return () => mq.removeListener(onChange);
  }, []);

  return isMobile;
}

function prefersReducedMotion() {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

export default function ChatPage() {
  const { health, healthError, onboardingPending, setOnboardingPending, refreshStatus } = useAlfred();
  const [messages, setMessages] = useState([]);
  const [loadingHistory, setLoadingHistory] = useState(true);
  const [input, setInput] = useState('');
  const [streaming, setStreaming] = useState(false);
  const [error, setError] = useState('');
  const [toolStatus, setToolStatus] = useState('');
  const [pendingConfirm, setPendingConfirm] = useState(null);
  const [confirmBusy, setConfirmBusy] = useState(false);
  const [autoSpeak, setAutoSpeak] = useState(false);
  const [openMenu, setOpenMenu] = useState(null); // 'plus' | 'voice' | null
  const [sheetMode, setSheetMode] = useState('default'); // 'default' | 'minimized' | 'expanded'
  const [dismissedSkydiveSummary, setDismissedSkydiveSummary] = useState('');

  const abortRef = useRef(null);
  const scrollRef = useRef(null);
  const bottomRef = useRef(null);
  const textareaRef = useRef(null);
  const composerWrapRef = useRef(null);
  const nearBottomRef = useRef(true);
  const autoSpeakRef = useRef(false);
  const sendMessageRef = useRef(null);

  const tts = useTtsPlayer();
  const wakeLock = useWakeLock();
  const skydive = useSkydive();
  const isMobileLayout = useIsMobileLayout();
  const isSheetMinimized = isMobileLayout && sheetMode === 'minimized';
  const showSkydiveSummary =
    Boolean(skydive.lastSummary) &&
    skydive.lastSummary !== dismissedSkydiveSummary &&
    !skydive.blockedReason &&
    !skydive.error;

  useEffect(() => {
    autoSpeakRef.current = autoSpeak;
  }, [autoSpeak]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 120)}px`;
  }, [input]);

  useEffect(() => {
    if (!openMenu) return undefined;
    const onPointerDown = (ev) => {
      if (composerWrapRef.current && !composerWrapRef.current.contains(ev.target)) {
        setOpenMenu(null);
      }
    };
    const onKeyDown = (ev) => {
      if (ev.key === 'Escape') {
        setOpenMenu(null);
      }
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [openMenu]);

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
    if (pendingConfirm) {
      nearBottomRef.current = true;
      setSheetMode((mode) => (mode === 'minimized' ? 'default' : mode));
    }
  }, [pendingConfirm]);

  useEffect(() => {
    if (isSheetMinimized || !nearBottomRef.current) return;
    bottomRef.current?.scrollIntoView?.({
      behavior: prefersReducedMotion() ? 'auto' : 'smooth',
      block: 'end',
    });
  }, [messages, pendingConfirm, toolStatus, isSheetMinimized]);

  const sendMessage = useCallback(
    async (rawText) => {
      const text = String(rawText ?? input).trim();
      if (!text || streaming) return;

      tts.stop();
      setOpenMenu(null);
      setError('');
      setToolStatus('');
      setInput('');
      setSheetMode((mode) => (mode === 'minimized' ? 'default' : mode));
      nearBottomRef.current = true;

      const userId = `u-${Date.now()}`;
      const assistantId = `a-${Date.now()}`;
      let fullReply = '';
      let spokenCursor = 0;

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
                if (autoSpeakRef.current && typeof tts.enqueue === 'function') {
                  const pending = fullReply.slice(spokenCursor);
                  const { sentences, remainder } = splitIntoSentences(pending);
                  if (sentences.length > 0) {
                    for (const sentence of sentences) {
                      tts.enqueue(sentence);
                    }
                    spokenCursor = fullReply.length - remainder.length;
                  }
                }
              }
            } else if (type === 'tool') {
              if (data?.status === 'running') {
                setToolStatus(`Consultando ${data.name}…`);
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
          if (typeof tts.enqueue === 'function') {
            const tail = fullReply.slice(spokenCursor).trim();
            if (tail) {
              tts.enqueue(tail);
            }
          } else {
            tts.speak(fullReply);
          }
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

  const handleClearView = () => {
    setMessages([]);
    setPendingConfirm(null);
    setError('');
    setOpenMenu(null);
  };

  const serverOnline = Boolean(health?.status === 'ok' && !healthError);

  const voiceBadgeText =
    vad.status === 'listening'
      ? 'Escuchando…'
      : vad.status === 'speaking'
        ? 'Capturando voz…'
        : vad.status === 'transcribing'
          ? 'Transcribiendo…'
          : tts.isSpeaking
            ? 'Hablando…'
            : '';

  const voiceOptionsActive = vad.isHandsFree || autoSpeak;

  const stageState = resolveStageState({
    pendingConfirm,
    isSpeaking: tts.isSpeaking,
    streaming,
    toolStatus,
    vadStatus: vad.status,
  });

  const handleToggleMinimize = () => {
    setSheetMode((mode) => (mode === 'minimized' ? 'default' : 'minimized'));
  };

  const handleToggleExpand = () => {
    setSheetMode((mode) => (mode === 'expanded' ? 'default' : 'expanded'));
  };

  const handleCycleSheet = () => {
    setSheetMode((mode) => (mode === 'default' ? 'expanded' : 'default'));
  };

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
            className={`btn btn-compact${skydive.active ? ' btn-active' : ''}`}
            aria-pressed={skydive.active}
            disabled={!skydive.active && skydive.busy}
            onClick={skydive.active ? skydive.stop : skydive.start}
            title={
              skydive.active
                ? 'Detener Modo Pantalla en vivo (Esc)'
                : 'Activar Modo Pantalla en vivo con protección de contraseñas'
            }
          >
            {skydive.active ? 'Detener Pantalla' : 'Modo Pantalla'}
          </button>
          {skydive.active && (
            <button
              type="button"
              className="btn btn-compact"
              disabled={skydive.busy}
              onClick={() => skydive.step()}
            >
              {skydive.busy ? 'Analizando…' : 'Analizar pantalla'}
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

      <div
        className="chat-stage"
        style={{ '--study-bg-image': `url("${studyBgUrl}")` }}
      >
        <Stage3DErrorBoundary>
          <Suspense fallback={null}>
            <AlfredStage3D
              state={stageState}
              getSpeechLevel={tts.getSpeechLevel}
              layout={isMobileLayout ? 'mobile' : 'desktop'}
              sheetMode={sheetMode}
            />
          </Suspense>
        </Stage3DErrorBoundary>
        <div className="chat-card" data-sheet-mode={sheetMode}>
          <button
            type="button"
            className="chat-sheet-handle"
            aria-label={sheetMode === 'default' ? 'Expandir panel de chat' : 'Restaurar panel de chat'}
            onClick={handleCycleSheet}
          >
            <span className="chat-sheet-grabber" aria-hidden="true" />
          </button>
          <div className="chat-card-header">
            <div className="chat-card-brand">
              <span
                className={`status-dot ${serverOnline ? 'ok' : 'err'}`}
                aria-hidden="true"
              />
              <span className="chat-card-name">Alfred</span>
            </div>
            {voiceBadgeText && (
              <span className="chat-card-voice-state" aria-live="polite">
                {voiceBadgeText}
              </span>
            )}
            <div className="chat-sheet-controls">
              <button
                type="button"
                className={`chat-sheet-btn${sheetMode === 'minimized' ? ' active' : ''}`}
                aria-label="Minimizar chat (manos libres)"
                aria-pressed={sheetMode === 'minimized'}
                title={sheetMode === 'minimized' ? 'Restaurar chat' : 'Minimizar chat (manos libres)'}
                onClick={handleToggleMinimize}
              >
                {sheetMode === 'minimized' ? (
                  <ChevronUpIcon size={16} />
                ) : (
                  <ChevronDownIcon size={16} />
                )}
              </button>
              <button
                type="button"
                className={`chat-sheet-btn${sheetMode === 'expanded' ? ' active' : ''}`}
                aria-label="Expandir chat (lectura larga)"
                aria-pressed={sheetMode === 'expanded'}
                title={sheetMode === 'expanded' ? 'Restaurar altura' : 'Expandir chat (lectura larga)'}
                onClick={handleToggleExpand}
              >
                {sheetMode === 'expanded' ? (
                  <MinimizeIcon size={15} />
                ) : (
                  <MaximizeIcon size={15} />
                )}
              </button>
            </div>
          </div>

          <div
            className="chat-scroll"
            ref={scrollRef}
            onScroll={handleScroll}
            hidden={isSheetMinimized}
            data-collapsed={isSheetMinimized ? 'true' : 'false'}
          >
            <div className="chat-inner">
              {onboardingPending && (
                <div className="banner banner-brass" role="status">
                  <span>
                    Entrevista inicial pendiente. Cuéntale a Alfred un poco sobre ti o tus
                    prioridades para completar <code className="mono">10-Usuario/</code>.
                  </span>
                </div>
              )}

              {loadingHistory ? (
                <p className="section-desc" aria-live="polite">
                  Cargando conversación…
                </p>
              ) : (
                messages.length === 0 &&
                !streaming && (
                  <div className="chat-empty">
                    <h2>Buenas tardes, señor. Alfred a su servicio.</h2>
                    <p>
                      Escriba o use el micrófono para consultar su bóveda, revisar
                      pendientes o ejecutar sus herramientas.
                    </p>
                  </div>
                )
              )}

              {messages.map((msg, idx) => {
                const isLastAssistant =
                  msg.role === 'assistant' && idx === messages.length - 1 && streaming;

                if (msg.role === 'assistant') {
                  return (
                    <article key={msg.id} className="msg-row assistant">
                      <div className="msg-assistant-card">
                        <div className="msg-assistant-head">
                          <span className="msg-assistant-name">Alfred</span>
                          <span aria-hidden="true">·</span>
                          <span className="msg-status-ok">
                            {isLastAssistant ? 'Respondiendo…' : 'Listo'}
                          </span>
                        </div>
                        <div className="msg-bubble">
                          {msg.content || (isLastAssistant ? '…' : '')}
                        </div>
                        {msg.content.trim() && (
                          <button
                            type="button"
                            className="msg-speak-btn"
                            onClick={() => tts.speak(msg.content)}
                          >
                            Leer en voz alta
                          </button>
                        )}
                      </div>
                    </article>
                  );
                }

                return (
                  <article key={msg.id} className="msg-row user">
                    <span className="msg-author">TÚ</span>
                    <div className="msg-bubble">{msg.content}</div>
                  </article>
                );
              })}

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

          {(error ||
            vad.error ||
            tts.error ||
            skydive.error ||
            skydive.blockedReason ||
            showSkydiveSummary ||
            toolStatus) && (
            <div className="chat-live-banners">
              {(error || vad.error) && (
                <div className="banner banner-err" role="alert">
                  <span>{error || vad.error}</span>
                </div>
              )}

              {(skydive.error || skydive.blockedReason) && (
                <div className="banner banner-err" role="alert">
                  <span>
                    {skydive.error ||
                      'Captura de pantalla bloqueada por seguridad.'}
                  </span>
                  <button
                    type="button"
                    className="btn btn-compact btn-ghost banner-dismiss"
                    onClick={skydive.clearError}
                  >
                    Cerrar
                  </button>
                </div>
              )}

              {showSkydiveSummary && (
                <div className="banner banner-brass" role="status">
                  <span>{skydive.lastSummary}</span>
                  <button
                    type="button"
                    className="btn btn-compact btn-ghost banner-dismiss"
                    onClick={() => setDismissedSkydiveSummary(skydive.lastSummary)}
                  >
                    Cerrar
                  </button>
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

              {toolStatus && (
                <p className="tool-trace" aria-live="polite">
                  {toolStatus}
                </p>
              )}
            </div>
          )}

          <div className="chat-composer-wrap" ref={composerWrapRef}>
            {openMenu === 'plus' && (
              <div className="composer-popover composer-popover-left" role="menu" aria-label="Acciones rápidas">
                <button
                  type="button"
                  role="menuitem"
                  className="popover-item"
                  onClick={handleClearView}
                >
                  Limpiar vista actual
                </button>
                <button
                  type="button"
                  role="menuitem"
                  className="popover-item"
                  onClick={() => sendMessage('Revisemos mis proyectos pendientes y qué falta.')}
                >
                  Revisar proyectos pendientes
                </button>
                {onboardingPending && (
                  <button
                    type="button"
                    role="menuitem"
                    className="popover-item"
                    onClick={() => sendMessage('Iniciemos mi entrevista inicial de onboarding.')}
                  >
                    Iniciar entrevista inicial
                  </button>
                )}
              </div>
            )}

            {openMenu === 'voice' && (
              <div className="composer-popover composer-popover-right" role="menu" aria-label="Opciones de voz">
                <button
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={vad.isHandsFree}
                  className={`popover-item${vad.isHandsFree ? ' active' : ''}`}
                  onClick={toggleHandsFree}
                >
                  <span>Manos libres (VAD)</span>
                  <span className="popover-badge">{vad.isHandsFree ? 'Activo' : 'Off'}</span>
                </button>
                <button
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={autoSpeak}
                  className={`popover-item${autoSpeak ? ' active' : ''}`}
                  onClick={() => setAutoSpeak((v) => !v)}
                >
                  <span>Leer respuestas en voz</span>
                  <span className="popover-badge">{autoSpeak ? 'Activo' : 'Solo texto'}</span>
                </button>
              </div>
            )}

            <form className="chat-composer" onSubmit={handleFormSubmit}>
              <div className="composer-pill">
                <button
                  type="button"
                  className={`composer-icon-btn${openMenu === 'plus' ? ' active' : ''}`}
                  aria-label="Más opciones"
                  aria-expanded={openMenu === 'plus'}
                  onClick={() => setOpenMenu((m) => (m === 'plus' ? null : 'plus'))}
                  title="Acciones rápidas"
                >
                  <PlusIcon size={16} />
                </button>

                <label htmlFor="chat-input" className="sr-only">
                  Mensaje para Alfred
                </label>
                <textarea
                  ref={textareaRef}
                  id="chat-input"
                  className="composer-input"
                  rows={1}
                  value={input}
                  onChange={(e) => setInput(e.target.value)}
                  onKeyDown={handleKeyDown}
                  placeholder="Preguntarle a Alfred"
                  disabled={streaming}
                />

                <div className="composer-actions">
                  <button
                    type="button"
                    className={`composer-icon-btn composer-voice-menu-btn${voiceOptionsActive ? ' active' : ''}`}
                    aria-label="Opciones de voz"
                    aria-expanded={openMenu === 'voice'}
                    onClick={() => setOpenMenu((m) => (m === 'voice' ? null : 'voice'))}
                    title="Opciones de voz y manos libres"
                  >
                    <WaveformIcon size={16} />
                    <ChevronDownIcon size={11} />
                  </button>

                  <button
                    type="button"
                    className={`composer-icon-btn${vad.isRecordingPtt ? ' active' : ''}`}
                    aria-label={vad.isRecordingPtt ? 'Detener dictado' : 'Dictar por voz'}
                    aria-pressed={vad.isRecordingPtt}
                    disabled={streaming || vad.isHandsFree}
                    onClick={togglePtt}
                    title={vad.isRecordingPtt ? 'Detener dictado' : 'Dictar por voz'}
                  >
                    <MicIcon size={16} />
                  </button>

                  {streaming ? (
                    <button
                      type="button"
                      className="composer-icon-btn composer-send-btn"
                      aria-label="Detener respuesta"
                      onClick={handleStopStream}
                      title="Detener respuesta"
                    >
                      <StopIcon size={13} />
                    </button>
                  ) : (
                    input.trim() && (
                      <button
                        type="submit"
                        className="composer-icon-btn composer-send-btn"
                        aria-label="Enviar"
                        title="Enviar"
                      >
                        <SendIcon size={15} />
                      </button>
                    )
                  )}
                </div>
              </div>
            </form>
          </div>
        </div>
      </div>
    </section>
  );
}
