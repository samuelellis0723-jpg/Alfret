import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import PrivateRoutes from './PrivateRoutes.jsx';
import ConfirmCard from '../components/ui/ConfirmCard.jsx';
import SkillsPage from '../pages/skills/SkillsPage.jsx';
import SettingsPage from '../pages/settings/SettingsPage.jsx';
import BrainPage from '../pages/brain/BrainPage.jsx';
import { AlfredProvider } from '../context/AlfredContext.jsx';
import { TOKEN_STORAGE_KEY } from '../services/api-client.js';

function setHostname(hostname) {
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: {
      ...window.location,
      hostname,
      origin: `http://${hostname}`,
    },
  });
}

describe('PrivateRoutes', () => {
  const originalLocation = window.location;

  beforeEach(() => {
    window.localStorage.clear();
    vi.restoreAllMocks();
  });

  afterEach(() => {
    Object.defineProperty(window, 'location', {
      configurable: true,
      value: originalLocation,
    });
  });

  it('en origen remoto sin X-Alfred-Token muestra pantalla de emparejamiento y oculta hijos', () => {
    setHostname('alfred.tailnet.ts.net');
    globalThis.fetch = vi.fn();

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    expect(screen.getByRole('heading', { name: /emparejar/i })).toBeInTheDocument();
    expect(screen.getByLabelText(/token/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /conectar/i })).toBeInTheDocument();
    expect(screen.queryByText('Contenido de ChatPage')).not.toBeInTheDocument();
  });

  it('en origen remoto con token válido guardado verifica /v1/alfred/auth/check y renderiza hijos', async () => {
    setHostname('100.64.0.10');
    window.localStorage.setItem(TOKEN_STORAGE_KEY, 'tok-valido-123');
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({ ok: true }),
    });

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    await waitFor(() => {
      expect(screen.getByText('Contenido de ChatPage')).toBeInTheDocument();
    });

    expect(globalThis.fetch).toHaveBeenCalledWith(
      '/v1/alfred/auth/check',
      expect.objectContaining({
        headers: expect.objectContaining({
          'X-Alfred-Token': 'tok-valido-123',
        }),
      })
    );
  });

  it('en origen remoto falla CERRADO ante error de red / no-403 y permite reintentar o cambiar token', async () => {
    setHostname('alfred.tailnet.ts.net');
    window.localStorage.setItem(TOKEN_STORAGE_KEY, 'tok-red');
    globalThis.fetch = vi
      .fn()
      .mockRejectedValueOnce(new Error('Fallo de red'))
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: async () => ({ ok: true }),
      });

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /reintentar/i })).toBeInTheDocument();
    });
    expect(screen.getByRole('button', { name: /cambiar token/i })).toBeInTheDocument();
    expect(screen.queryByText('Contenido de ChatPage')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /reintentar/i }));

    await waitFor(() => {
      expect(screen.getByText('Contenido de ChatPage')).toBeInTheDocument();
    });
  });

  it('en origen remoto al pulsar Cambiar token borra token y muestra pantalla de emparejamiento', async () => {
    setHostname('alfred.tailnet.ts.net');
    window.localStorage.setItem(TOKEN_STORAGE_KEY, 'tok-viejo');
    globalThis.fetch = vi.fn().mockRejectedValueOnce(new Error('Timeout'));

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /cambiar token/i })).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: /cambiar token/i }));

    expect(window.localStorage.getItem(TOKEN_STORAGE_KEY)).toBeNull();
    expect(screen.getByRole('heading', { name: /emparejar/i })).toBeInTheDocument();
    expect(screen.queryByText('Contenido de ChatPage')).not.toBeInTheDocument();
  });

  it('reacciona al evento alfred-token-changed cuando se elimina el token en remoto', async () => {
    setHostname('alfred.tailnet.ts.net');
    window.localStorage.setItem(TOKEN_STORAGE_KEY, 'tok-activo');
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({ ok: true }),
    });

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    await waitFor(() => {
      expect(screen.getByText('Contenido de ChatPage')).toBeInTheDocument();
    });

    act(() => {
      window.localStorage.removeItem(TOKEN_STORAGE_KEY);
      window.dispatchEvent(new Event('alfred-token-changed'));
    });

    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /emparejar/i })).toBeInTheDocument();
    });
    expect(screen.queryByText('Contenido de ChatPage')).not.toBeInTheDocument();
  });

  it('en origen remoto al enviar token en el formulario verifica y guarda antes de mostrar hijos', async () => {
    setHostname('alfred.tailnet.ts.net');
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({ ok: true }),
    });

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    fireEvent.change(screen.getByLabelText(/token/i), {
      target: { value: 'nuevo-token-456' },
    });
    fireEvent.click(screen.getByRole('button', { name: /conectar/i }));

    await waitFor(() => {
      expect(screen.getByText('Contenido de ChatPage')).toBeInTheDocument();
    });
    expect(window.localStorage.getItem(TOKEN_STORAGE_KEY)).toBe('nuevo-token-456');
  });

  it('en 127.0.0.1 renderiza hijos directamente sin pedir token', () => {
    setHostname('127.0.0.1');
    globalThis.fetch = vi.fn();

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    expect(screen.getByText('Contenido de ChatPage')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /emparejar/i })).not.toBeInTheDocument();
  });

  it('en localhost renderiza hijos directamente sin pedir token', () => {
    setHostname('localhost');
    globalThis.fetch = vi.fn();

    render(
      <PrivateRoutes>
        <div>Contenido de ChatPage</div>
      </PrivateRoutes>
    );

    expect(screen.getByText('Contenido de ChatPage')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /emparejar/i })).not.toBeInTheDocument();
  });
});

describe('ConfirmCard', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('renderiza botones accesibles Sí y Cancelar y ejecuta callbacks con el action_id', () => {
    const onConfirm = vi.fn();
    const onCancel = vi.fn();
    const action = {
      id: 'act-99',
      kind: 'write_vault_note',
      description: 'Escribir nota protegida `10-Usuario/Perfil.md`',
      path: '10-Usuario/Perfil.md',
      reason: 'Ruta protegida en 10-Usuario/',
    };

    render(
      <ConfirmCard
        action={action}
        onConfirm={onConfirm}
        onCancel={onCancel}
        ttlSeconds={120}
      />
    );

    expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    expect(screen.getByText(/Escribir nota protegida/i)).toBeInTheDocument();
    expect(screen.getByText('10-Usuario/Perfil.md')).toBeInTheDocument();
    expect(screen.getByText('120s')).toBeInTheDocument();

    const yesBtn = screen.getByRole('button', { name: 'Sí' });
    const cancelBtn = screen.getByRole('button', { name: 'Cancelar' });

    fireEvent.click(yesBtn);
    expect(onConfirm).toHaveBeenCalledTimes(1);
    expect(onConfirm).toHaveBeenCalledWith(action);

    fireEvent.click(cancelBtn);
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onCancel).toHaveBeenCalledWith(action);
  });

  it('calcula el tiempo restante usando fecha límite (deadline) y deshabilita Sí al expirar', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-29T00:00:00Z'));

    render(
      <ConfirmCard
        action={{ id: 'act-ttl', description: 'Acción temporal' }}
        onConfirm={vi.fn()}
        onCancel={vi.fn()}
        ttlSeconds={120}
      />
    );

    act(() => {
      vi.setSystemTime(new Date('2026-12-29T00:02:01Z'));
      vi.advanceTimersByTime(1000);
    });

    expect(screen.getByText('Expirada')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Sí' })).toBeDisabled();
  });
});

describe('Confirmaciones destructivas en dos pasos', () => {
  it('SkillsPage exige confirmar antes de eliminar una skill', async () => {
    const deleteCalls = [];
    globalThis.fetch = vi.fn((url, opts = {}) => {
      if (opts.method === 'DELETE') {
        deleteCalls.push(url);
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ deleted: true }),
        });
      }
      if (String(url).includes('/skills')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => [
            {
              name: 'Resumen diario',
              slug: 'resumen-diario',
              origin: 'Usuario',
              purpose: 'Resume notas',
              when_to_use: 'Cada mañana',
              status: 'disponible',
            },
          ],
        });
      }
      return Promise.resolve({
        ok: true,
        status: 200,
        json: async () => [],
      });
    });

    render(<SkillsPage />);

    await waitFor(() => {
      expect(screen.getByText('Resumen diario')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Eliminar' }));
    expect(deleteCalls).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Confirmar eliminación' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Cancelar' }));
    expect(deleteCalls).toHaveLength(0);

    fireEvent.click(screen.getByRole('button', { name: 'Eliminar' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirmar eliminación' }));

    await waitFor(() => {
      expect(deleteCalls).toHaveLength(1);
    });
  });

  it('SettingsPage exige confirmar antes de quitar una llave guardada', async () => {
    const saveCalls = [];
    globalThis.fetch = vi.fn((url, opts = {}) => {
      if (opts.method === 'POST' && String(url).includes('/keys')) {
        saveCalls.push(JSON.parse(opts.body));
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            keys: [{ key: 'OPENROUTER_API_KEY', masked: '', configured: false }],
            gmail_configured: false,
            calendar_configured: false,
            providers: [],
          }),
        });
      }
      if (String(url).includes('/keys')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            keys: [{ key: 'OPENROUTER_API_KEY', masked: 'sk-***1234', configured: true }],
            gmail_configured: false,
            calendar_configured: false,
            providers: ['openrouter'],
          }),
        });
      }
      if (String(url).includes('/health')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ status: 'ok', vault_exists: true, vault_note_count: 1 }),
        });
      }
      return Promise.resolve({
        ok: true,
        status: 200,
        json: async () => ({ stt: { parakeet_installed: false, vad_installed: false }, tts: { enabled: true } }),
      });
    });

    render(
      <AlfredProvider>
        <SettingsPage />
      </AlfredProvider>
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Quitar' })).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Quitar' }));
    expect(saveCalls).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Confirmar' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Cancelar' }));
    expect(saveCalls).toHaveLength(0);

    fireEvent.click(screen.getByRole('button', { name: 'Quitar' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirmar' }));

    await waitFor(() => {
      expect(saveCalls).toEqual([{ keys: { OPENROUTER_API_KEY: '' } }]);
    });
  });

  it('BrainPage usa conversation_id brain aislado al guardar y confirmar nota protegida', async () => {
    const calls = [];
    globalThis.fetch = vi.fn((url, opts = {}) => {
      const path = String(url);
      if (path === '/v1/alfred/brain' && (!opts.method || opts.method === 'GET')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ status: { exists: true, note_count: 1, path: 'vault' }, folders: [] }),
        });
      }
      if (path === '/v1/alfred/brain/note' && opts.method === 'POST') {
        calls.push({ path, body: JSON.parse(opts.body) });
        return Promise.resolve({
          ok: true,
          status: 202,
          json: async () => ({
            status: 'requires_approval',
            action_id: 'act-brain-1',
            conversation_id: 'brain',
            path: '10-Usuario/Perfil.md',
            reason: 'Ruta protegida',
          }),
        });
      }
      if (path === '/v1/alfred/confirm/brain' && opts.method === 'POST') {
        calls.push({ path, body: JSON.parse(opts.body) });
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ status: 'approved', message: 'Nota actualizada.' }),
        });
      }
      return Promise.resolve({
        ok: true,
        status: 200,
        json: async () => ({ path: '10-Usuario/Perfil.md', content: '# Perfil' }),
      });
    });

    render(<BrainPage />);

    fireEvent.change(screen.getByLabelText(/ruta relativa/i), {
      target: { value: '10-Usuario/Perfil.md' },
    });
    fireEvent.change(screen.getByLabelText(/contenido en markdown/i), {
      target: { value: '# Nuevo perfil' },
    });
    fireEvent.click(screen.getByRole('button', { name: /guardar nota/i }));

    await waitFor(() => {
      expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Sí' }));

    await waitFor(() => {
      expect(calls).toHaveLength(2);
    });

    expect(calls[0].body.conversation_id).toBe('brain');
    expect(calls[1]).toEqual({
      path: '/v1/alfred/confirm/brain',
      body: { approved: true, action_id: 'act-brain-1' },
    });
  });
});

describe('ChatPage rediseñado (tarjeta compacta + compositor pill)', () => {
  it('renderiza tarjeta Alfred, estado Listo en respuesta, placeholder Preguntarle a Alfred y popovers + / voz', async () => {
    const ChatPage = (await import('../pages/chat/ChatPage.jsx')).default;
    globalThis.fetch = vi.fn((url) => {
      const path = String(url);
      if (path.includes('/chat/history')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            conversation_id: 'default',
            messages: [
              { id: 1, role: 'assistant', content: 'Buenas tardes, señor. Alfred a su servicio.' },
              { id: 2, role: 'user', content: 'hola' },
            ],
          }),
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
        json: async () => ({ stt: { parakeet_installed: true, vad_installed: true }, tts: { enabled: true } }),
      });
    });

    render(
      <AlfredProvider>
        <ChatPage />
      </AlfredProvider>
    );

    await waitFor(() => {
      expect(screen.getByText('Buenas tardes, señor. Alfred a su servicio.')).toBeInTheDocument();
    });

    expect(screen.getByText('Listo')).toBeInTheDocument();
    expect(screen.getByPlaceholderText('Preguntarle a Alfred')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Dictar por voz' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Más opciones' }));
    expect(screen.getByRole('menuitem', { name: 'Limpiar vista actual' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Opciones de voz' }));
    expect(screen.getByRole('menuitemcheckbox', { name: /Manos libres/i })).toBeInTheDocument();
    expect(screen.getByRole('menuitemcheckbox', { name: /Leer respuestas en voz/i })).toBeInTheDocument();
  });
});
