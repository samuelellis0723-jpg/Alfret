import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import SettingsPage from './SettingsPage.jsx';
import { AlfredProvider } from '../../context/AlfredContext.jsx';

describe('SettingsPage — Kokoro-82M y emparejamiento Moto G31 (QR)', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('muestra Kokoro-82M (local offline) con estado ready/voces y carga QR bajo demanda', async () => {
    let pairingCalls = 0;
    const svgDataUri =
      'data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIxMCIgaGVpZ2h0PSIxMCI+PC9zdmc+';

    globalThis.fetch = vi.fn((url) => {
      const path = String(url);
      if (path.includes('/health')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ status: 'ok', vault_exists: true, vault_note_count: 3 }),
        });
      }
      if (path.includes('/voice/status')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            stt: { parakeet_installed: true, vad_installed: true, parakeet_dir: '/models/parakeet' },
            tts: {
              engine: 'kokoro-82m-int8',
              ready: true,
              model_installed: true,
              voices_installed: ['bm_george', 'em_alex'],
            },
          }),
        });
      }
      if (path.includes('/keys')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            keys: [],
            gmail_configured: false,
            calendar_configured: false,
            providers: ['openrouter'],
          }),
        });
      }
      if (path.includes('/edge/status')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            connected: true,
            device: 'moto-g31',
            last_heartbeat_ms: 1735500000000,
            telemetry: { battery_pct: 78, network: 'tailscale' },
          }),
        });
      }
      if (path.includes('/edge/pairing')) {
        pairingCalls += 1;
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            ws_url: 'wss://alfred.tailnet.ts.net/v1/alfred/edge/ws',
            token: 'tok-qr-demo',
            device: 'moto-g31',
            env_snippet:
              'ALFRED_WS_URL=wss://alfred.tailnet.ts.net/v1/alfred/edge/ws\nALFRED_ACCESS_TOKEN=tok-qr-demo\n',
            qr_data_uri: svgDataUri,
          }),
        });
      }
      return Promise.resolve({
        ok: true,
        status: 200,
        json: async () => ({}),
      });
    });

    render(
      <AlfredProvider>
        <SettingsPage />
      </AlfredProvider>
    );

    await waitFor(() => {
      expect(screen.getByText('Kokoro-82M (local offline)')).toBeInTheDocument();
    });
    expect(screen.queryByText('Edge TTS')).not.toBeInTheDocument();
    expect(screen.getByText(/bm_george, em_alex/)).toBeInTheDocument();

    expect(
      screen.getByRole('heading', { name: /Motorola Moto G31 \(alfred-edge\) y emparejamiento QR/i })
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByText(/Conectado \(moto-g31\)/i)).toBeInTheDocument();
    });
    expect(screen.getByText(/78/)).toBeInTheDocument();
    expect(pairingCalls).toBe(0);

    fireEvent.click(screen.getByRole('button', { name: /Mostrar QR de emparejamiento/i }));

    await waitFor(() => {
      expect(pairingCalls).toBe(1);
    });
    const qrImg = await screen.findByRole('img', { name: /Código QR de emparejamiento/i });
    expect(qrImg).toHaveAttribute('src', svgDataUri);
    expect(
      screen.getByText('wss://alfred.tailnet.ts.net/v1/alfred/edge/ws')
    ).toBeInTheDocument();
    expect(screen.getByText(/\/data\/adb\/alfred\/keys\.env/)).toBeInTheDocument();
  });

  it('muestra aviso manual si navigator.clipboard no está disponible', async () => {
    const originalClipboard = navigator.clipboard;
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: undefined,
    });

    globalThis.fetch = vi.fn((url) => {
      const path = String(url);
      if (path.includes('/edge/pairing')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({
            ws_url: 'wss://alfred.tailnet.ts.net/v1/alfred/edge/ws',
            token: 'tok-qr-demo',
            device: 'moto-g31',
            env_snippet: 'ALFRED_WS_URL=wss://alfred.tailnet.ts.net/v1/alfred/edge/ws\n',
            qr_data_uri:
              'data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjwvc3ZnPg==',
          }),
        });
      }
      if (path.includes('/keys')) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: async () => ({ keys: [], providers: [] }),
        });
      }
      return Promise.resolve({ ok: true, status: 200, json: async () => ({}) });
    });

    try {
      render(
        <AlfredProvider>
          <SettingsPage />
        </AlfredProvider>
      );

      fireEvent.click(screen.getByRole('button', { name: /Mostrar QR de emparejamiento/i }));
      const copyBtn = await screen.findByRole('button', { name: /Copiar ws_url/i });
      fireEvent.click(copyBtn);

      expect(
        await screen.findByText(/No se pudo acceder al portapapeles automáticamente/i)
      ).toBeInTheDocument();
      expect(screen.queryByText(/copiado al portapapeles/i)).not.toBeInTheDocument();
    } finally {
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: originalClipboard,
      });
    }
  });
});
