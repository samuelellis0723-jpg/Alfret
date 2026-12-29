import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import PrivateRoutes from './PrivateRoutes.jsx';
import ConfirmCard from '../components/ui/ConfirmCard.jsx';
import { TOKEN_STORAGE_KEY } from '../services/alfredApi.js';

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
});
