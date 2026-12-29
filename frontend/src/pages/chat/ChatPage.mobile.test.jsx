import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { AlfredProvider } from '../../context/AlfredContext.jsx';
import ChatPage from './ChatPage.jsx';

function createSseStream(chunks) {
  const encoder = new TextEncoder();
  return new ReadableStream({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(encoder.encode(chunk));
      }
      controller.close();
    },
  });
}

function mockMatchMedia({ mobile = true, reducedMotion = false } = {}) {
  const original = window.matchMedia;
  window.matchMedia = vi.fn().mockImplementation((query) => {
    const isMobileQuery = query.includes('max-width: 768px');
    const isReducedQuery = query.includes('prefers-reduced-motion');
    return {
      matches: isMobileQuery ? mobile : isReducedQuery ? reducedMotion : false,
      media: query,
      onchange: null,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    };
  });
  return () => {
    window.matchMedia = original;
  };
}

function createBaseFetch(streamChunks = null) {
  return vi.fn((url) => {
    const path = String(url);
    if (path.includes('/chat/history')) {
      return Promise.resolve({
        ok: true,
        status: 200,
        json: async () => ({
          conversation_id: 'default',
          messages: [
            { id: 1, role: 'assistant', content: 'Buenas tardes, señor. Estoy listo.' },
          ],
        }),
      });
    }
    if (path.includes('/chat/stream')) {
      const chunks =
        streamChunks ??
        [
          'event: delta\ndata: {"text":"Entendido, señor."}\n\n',
          'event: done\ndata: {}\n\n',
        ];
      return Promise.resolve({
        ok: true,
        status: 200,
        body: createSseStream(chunks),
      });
    }
    if (path.includes('/health')) {
      return Promise.resolve({
        ok: true,
        status: 200,
        json: async () => ({ status: 'ok', vault_exists: true, vault_note_count: 5 }),
      });
    }
    return Promise.resolve({
      ok: true,
      status: 200,
      json: async () => ({
        stt: { parakeet_installed: true, vad_installed: true },
        tts: { enabled: true },
      }),
    });
  });
}

describe('ChatPage Bottom Sheet móvil (<= 768px)', () => {
  let restoreMatchMedia;

  beforeEach(() => {
    vi.restoreAllMocks();
    restoreMatchMedia = mockMatchMedia({ mobile: true });
    globalThis.fetch = createBaseFetch();
  });

  afterEach(() => {
    restoreMatchMedia?.();
  });

  async function renderChat() {
    const view = render(
      <AlfredProvider>
        <ChatPage />
      </AlfredProvider>
    );
    await waitFor(() => {
      expect(screen.getByText('Buenas tardes, señor. Estoy listo.')).toBeInTheDocument();
    });
    return view;
  }

  it('inicia con data-sheet-mode="default" en .chat-card y controles accesibles', async () => {
    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    expect(card).toHaveAttribute('data-sheet-mode', 'default');

    const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });
    const expandBtn = screen.getByRole('button', { name: /Expandir chat/i });
    expect(minimizeBtn).toHaveAttribute('aria-pressed', 'false');
    expect(expandBtn).toHaveAttribute('aria-pressed', 'false');
  });

  it('alterna default -> minimized -> default manteniendo compositor y micrófono accesibles', async () => {
    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    const scrollArea = container.querySelector('.chat-scroll');
    const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });

    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');
    expect(minimizeBtn).toHaveAttribute('aria-pressed', 'true');
    expect(scrollArea).toHaveAttribute('data-collapsed', 'true');
    expect(scrollArea).toHaveAttribute('hidden');
    expect(screen.getByPlaceholderText('Preguntarle a Alfred')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Dictar por voz' })).toBeInTheDocument();

    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'default');
    expect(minimizeBtn).toHaveAttribute('aria-pressed', 'false');
    expect(scrollArea).toHaveAttribute('data-collapsed', 'false');
    expect(scrollArea).not.toHaveAttribute('hidden');
  });

  it('alterna default -> expanded -> default y permite cambiar directo minimized <-> expanded', async () => {
    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });
    const expandBtn = screen.getByRole('button', { name: /Expandir chat/i });

    fireEvent.click(expandBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'expanded');
    expect(expandBtn).toHaveAttribute('aria-pressed', 'true');
    expect(minimizeBtn).toHaveAttribute('aria-pressed', 'false');

    fireEvent.click(expandBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'default');
    expect(expandBtn).toHaveAttribute('aria-pressed', 'false');

    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');
    fireEvent.click(expandBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'expanded');
    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');
  });

  it('restaura automáticamente a default si llega un evento confirm SSE mientras estaba minimizado', async () => {
    globalThis.fetch = createBaseFetch([
      'event: confirm\ndata: {"id":"act-42","kind":"write_vault_note","description":"Actualizar nota protegida","path":"10-Usuario/Perfil.md","reason":"Ruta protegida"}\n\n',
      'event: done\ndata: {}\n\n',
    ]);

    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    const scrollArea = container.querySelector('.chat-scroll');
    const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });

    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');

    const input = screen.getByPlaceholderText('Preguntarle a Alfred');
    fireEvent.change(input, { target: { value: 'Actualiza mi perfil' } });
    fireEvent.submit(input.closest('form'));

    await waitFor(() => {
      expect(card).toHaveAttribute('data-sheet-mode', 'default');
      expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    });
    expect(scrollArea).not.toHaveAttribute('hidden');
    expect(screen.getByText('Actualizar nota protegida')).toBeInTheDocument();
  });

  it('restaura automáticamente a default al enviar un mensaje estando minimizado', async () => {
    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });

    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');

    const input = screen.getByPlaceholderText('Preguntarle a Alfred');
    fireEvent.change(input, { target: { value: 'Hola Alfred' } });
    fireEvent.submit(input.closest('form'));

    await waitFor(() => {
      expect(card).toHaveAttribute('data-sheet-mode', 'default');
      expect(screen.getByText('Entendido, señor.')).toBeInTheDocument();
    });
  });

  it('restaura automáticamente a default ante un confirm SSE incluso si llega de forma asíncrona tras volver a minimizar', async () => {
    let streamController;
    const encoder = new TextEncoder();
    const baseFetch = createBaseFetch();
    globalThis.fetch = vi.fn((url, opts) => {
      if (String(url).includes('/chat/stream')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          body: new ReadableStream({
            start(controller) {
              streamController = controller;
            },
          }),
        });
      }
      return baseFetch(url, opts);
    });

    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });

    const input = screen.getByPlaceholderText('Preguntarle a Alfred');
    fireEvent.change(input, { target: { value: 'Ejecuta cambio protegido' } });
    fireEvent.submit(input.closest('form'));

    await waitFor(() => {
      expect(streamController).toBeTruthy();
    });

    // El usuario minimiza mientras espera la respuesta
    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');

    // Llega evento confirm mientras está minimizado
    streamController.enqueue(
      encoder.encode(
        'event: confirm\ndata: {"id":"act-async","kind":"write_vault_note","description":"Confirmación crítica","path":"10-Usuario/Metas.md","reason":"Protegida"}\n\n'
      )
    );
    streamController.close();

    await waitFor(() => {
      expect(card).toHaveAttribute('data-sheet-mode', 'default');
      expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    });
    expect(screen.getByText('Confirmación crítica')).toBeInTheDocument();
  });

  it('mantiene visibles errores, tts.error y toolStatus fuera de .chat-scroll en modo minimizado', async () => {
    let streamController;
    const encoder = new TextEncoder();
    const baseFetch = createBaseFetch();
    globalThis.fetch = vi.fn((url, opts) => {
      const path = String(url);
      if (path.includes('/chat/stream')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          body: new ReadableStream({
            start(controller) {
              streamController = controller;
            },
          }),
        });
      }
      if (path.includes('/voice/speak')) {
        return Promise.resolve({
          ok: false,
          status: 500,
          text: async () => 'Error TTS local',
        });
      }
      return baseFetch(url, opts);
    });

    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    const scrollArea = container.querySelector('.chat-scroll');
    const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });

    // Genera un error de TTS real antes de minimizar
    fireEvent.click(screen.getByRole('button', { name: 'Leer en voz alta' }));
    await waitFor(() => {
      expect(screen.getByText('Usando síntesis local del navegador.')).toBeInTheDocument();
    });

    const input = screen.getByPlaceholderText('Preguntarle a Alfred');
    fireEvent.change(input, { target: { value: 'Busca en mi bóveda' } });
    fireEvent.submit(input.closest('form'));

    await waitFor(() => {
      expect(streamController).toBeTruthy();
    });

    fireEvent.click(minimizeBtn);
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');
    expect(scrollArea).toHaveAttribute('hidden');

    const ttsBanner = screen.getByText('Usando síntesis local del navegador.');
    expect(ttsBanner.closest('.chat-scroll')).toBeNull();

    streamController.enqueue(
      encoder.encode('event: tool\ndata: {"name":"boveda","status":"running"}\n\n')
    );

    await waitFor(() => {
      expect(screen.getByText('Consultando boveda…')).toBeInTheDocument();
    });
    expect(screen.getByText('Consultando boveda…').closest('.chat-scroll')).toBeNull();

    streamController.enqueue(
      encoder.encode('event: error\ndata: {"message":"Fallo al consultar el modelo"}\n\n')
    );
    streamController.close();

    await waitFor(() => {
      expect(screen.getByRole('alert')).toHaveTextContent('Fallo al consultar el modelo');
    });
    expect(screen.getByRole('alert').closest('.chat-scroll')).toBeNull();
  });

  it('llama a scrollIntoView después de restaurar desde minimized cuando llega confirm asíncrono', async () => {
    const originalScrollIntoView = Element.prototype.scrollIntoView;
    const snapshots = [];
    const scrollSpy = vi.fn(() => {
      const cardEl = document.querySelector('.chat-card');
      const scrollEl = document.querySelector('.chat-scroll');
      snapshots.push({
        sheetMode: cardEl?.getAttribute('data-sheet-mode'),
        hidden: scrollEl?.hasAttribute('hidden'),
      });
    });
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      configurable: true,
      writable: true,
      value: scrollSpy,
    });

    try {
      let streamController;
      const encoder = new TextEncoder();
      const baseFetch = createBaseFetch();
      globalThis.fetch = vi.fn((url, opts) => {
        if (String(url).includes('/chat/stream')) {
          return Promise.resolve({
            ok: true,
            status: 200,
            body: new ReadableStream({
              start(controller) {
                streamController = controller;
              },
            }),
          });
        }
        return baseFetch(url, opts);
      });

      const { container } = await renderChat();
      const card = container.querySelector('.chat-card');
      const minimizeBtn = screen.getByRole('button', { name: /Minimizar chat/i });

      const input = screen.getByPlaceholderText('Preguntarle a Alfred');
      fireEvent.change(input, { target: { value: 'Acción sensible' } });
      fireEvent.submit(input.closest('form'));

      await waitFor(() => {
        expect(streamController).toBeTruthy();
      });

      fireEvent.click(minimizeBtn);
      expect(card).toHaveAttribute('data-sheet-mode', 'minimized');
      scrollSpy.mockClear();
      snapshots.length = 0;

      streamController.enqueue(
        encoder.encode(
          'event: confirm\ndata: {"id":"act-scroll","kind":"write_vault_note","description":"Confirmar scroll","path":"10-Usuario/Metas.md","reason":"Protegida"}\n\n'
        )
      );
      streamController.close();

      await waitFor(() => {
        expect(card).toHaveAttribute('data-sheet-mode', 'default');
        expect(screen.getByRole('alertdialog')).toBeInTheDocument();
        expect(scrollSpy).toHaveBeenCalled();
      });

      expect(snapshots.length).toBeGreaterThan(0);
      expect(snapshots.every((s) => s.sheetMode === 'default' && s.hidden === false)).toBe(true);
    } finally {
      Object.defineProperty(Element.prototype, 'scrollIntoView', {
        configurable: true,
        writable: true,
        value: originalScrollIntoView,
      });
    }
  });

  it('actualiza el aria-label de la manija superior según el modo (default / expanded / minimized)', async () => {
    const { container } = await renderChat();
    const card = container.querySelector('.chat-card');
    const handle = screen.getByRole('button', { name: 'Expandir panel de chat' });

    fireEvent.click(handle);
    expect(card).toHaveAttribute('data-sheet-mode', 'expanded');
    expect(handle).toHaveAttribute('aria-label', 'Restaurar panel de chat');

    fireEvent.click(handle);
    expect(card).toHaveAttribute('data-sheet-mode', 'default');
    expect(handle).toHaveAttribute('aria-label', 'Expandir panel de chat');

    fireEvent.click(screen.getByRole('button', { name: /Minimizar chat/i }));
    expect(card).toHaveAttribute('data-sheet-mode', 'minimized');
    expect(handle).toHaveAttribute('aria-label', 'Restaurar panel de chat');
  });

  it('mantiene habilitado "Detener Pantalla" mientras un step() de Modo Pantalla está en curso', async () => {
    let resolveStep;
    const baseFetch = createBaseFetch();
    globalThis.fetch = vi.fn((url, opts) => {
      const path = String(url);
      if (path.includes('/skydive/status')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            active: false,
            last_blocked_reason: null,
            steps_count: 0,
            last_summary: null,
          }),
        });
      }
      if (path.includes('/skydive/start')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ active: true, steps_count: 0, last_summary: null }),
        });
      }
      if (path.includes('/skydive/stop')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ active: false, steps_count: 0, last_summary: null }),
        });
      }
      if (path.includes('/skydive/step')) {
        return new Promise((resolve) => {
          resolveStep = resolve;
        });
      }
      return baseFetch(url, opts);
    });

    await renderChat();

    fireEvent.click(screen.getByRole('button', { name: 'Modo Pantalla' }));
    const stopBtn = await screen.findByRole('button', { name: 'Detener Pantalla' });
    const analyzeBtn = await screen.findByRole('button', { name: 'Analizar pantalla' });

    fireEvent.click(analyzeBtn);

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Analizando…' })).toBeDisabled();
    });
    expect(stopBtn).not.toBeDisabled();

    fireEvent.click(stopBtn);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Modo Pantalla' })).toBeInTheDocument();
    });

    // Un step() tardío tras detener no debe restaurar estado ni resumen obsoleto
    resolveStep({
      ok: true,
      status: 200,
      json: async () => ({ summary: 'Resumen tardío descartado', blocked: false }),
    });
    await Promise.resolve();
    expect(screen.queryByText('Resumen tardío descartado')).not.toBeInTheDocument();
  });
});
