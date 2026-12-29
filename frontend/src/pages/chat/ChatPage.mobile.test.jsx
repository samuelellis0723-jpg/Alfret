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
});
