import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';

vi.mock('../services/alfred-service.js', () => ({
  getSkydiveStatus: vi.fn(),
  startSkydive: vi.fn(),
  stopSkydive: vi.fn(),
  stepSkydive: vi.fn(),
}));

import {
  getSkydiveStatus,
  startSkydive,
  stopSkydive,
  stepSkydive,
} from '../services/alfred-service.js';
import useSkydive from './useSkydive.js';

describe('useSkydive', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getSkydiveStatus.mockResolvedValue({
      active: false,
      last_blocked_reason: null,
      steps_count: 0,
      last_summary: null,
    });
  });

  it('start() activa la sesión y step() actualiza lastSummary', async () => {
    startSkydive.mockResolvedValue({
      active: true,
      last_blocked_reason: null,
      steps_count: 0,
      last_summary: null,
    });
    stepSkydive.mockResolvedValue({
      summary: 'Ventana activa: Obsidian — cerebro-Alfred (1280×720).',
      width: 1280,
      height: 720,
      blocked: false,
    });

    const { result } = renderHook(() => useSkydive());
    expect(result.current.active).toBe(false);
    expect(result.current.busy).toBe(false);
    expect(result.current.lastSummary).toBe('');

    await act(async () => {
      await result.current.start();
    });
    expect(startSkydive).toHaveBeenCalledTimes(1);
    expect(result.current.active).toBe(true);
    expect(result.current.blockedReason).toBeNull();

    await act(async () => {
      await result.current.step('Describe la ventana');
    });
    expect(stepSkydive).toHaveBeenCalledWith({ prompt: 'Describe la ventana' });
    expect(result.current.lastSummary).toBe('Ventana activa: Obsidian — cerebro-Alfred (1280×720).');
    expect(result.current.error).toBe('');
    expect(result.current.busy).toBe(false);
  });

  it('bloqueo por contraseña (423) detiene sesión, expone blockedReason y permite limpiar', async () => {
    startSkydive.mockResolvedValue({ active: true });
    const blockedErr = new Error('Captura bloqueada: campo de contraseña o gestor de claves activo.');
    blockedErr.status = 423;
    blockedErr.blocked = true;
    blockedErr.blockedReason = 'password_field_active';
    stepSkydive.mockRejectedValue(blockedErr);

    const { result } = renderHook(() => useSkydive());

    await act(async () => {
      await result.current.start();
    });
    expect(result.current.active).toBe(true);

    await act(async () => {
      await result.current.step();
    });
    expect(result.current.active).toBe(false);
    expect(result.current.blockedReason).toBe('password_field_active');
    expect(result.current.error).toContain('contraseña');

    act(() => {
      result.current.clearError();
    });
    expect(result.current.blockedReason).toBeNull();
    expect(result.current.error).toBe('');
  });

  it('presionar Escape mientras active === true llama a stop() al instante y no dispara cuando está inactivo', async () => {
    startSkydive.mockResolvedValue({ active: true });
    stopSkydive.mockResolvedValue({ active: false });

    const { result } = renderHook(() => useSkydive());

    // Inactivo: Escape no debe disparar stop()
    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    });
    expect(stopSkydive).not.toHaveBeenCalled();

    // Activo: Escape debe llamar a stop() de inmediato
    await act(async () => {
      await result.current.start();
    });
    expect(result.current.active).toBe(true);

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    });
    expect(stopSkydive).toHaveBeenCalledTimes(1);
    expect(result.current.active).toBe(false);

    // Ya detenido: otro Escape no vuelve a llamar a stop()
    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    });
    expect(stopSkydive).toHaveBeenCalledTimes(1);
  });

  it('sincroniza getSkydiveStatus() al montar, enlaza Escape en fase capture y limpia lastSummary al reiniciar', async () => {
    getSkydiveStatus.mockResolvedValue({
      active: true,
      last_blocked_reason: null,
      steps_count: 2,
      last_summary: 'Resumen previo restaurado',
    });
    stopSkydive.mockResolvedValue({ active: false });
    startSkydive.mockResolvedValue({
      active: true,
      last_blocked_reason: null,
      steps_count: 0,
      last_summary: null,
    });

    const { result } = renderHook(() => useSkydive());

    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(getSkydiveStatus).toHaveBeenCalledTimes(1);
    expect(result.current.active).toBe(true);
    expect(result.current.lastSummary).toBe('Resumen previo restaurado');

    // Simula un hijo que llama stopPropagation() en fase bubble — capture: true debe interceptar igual
    const child = document.createElement('input');
    document.body.appendChild(child);
    const bubbleBlocker = (ev) => ev.stopPropagation();
    child.addEventListener('keydown', bubbleBlocker);
    try {
      await act(async () => {
        child.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      });
      expect(stopSkydive).toHaveBeenCalledTimes(1);
      expect(result.current.active).toBe(false);
    } finally {
      child.removeEventListener('keydown', bubbleBlocker);
      document.body.removeChild(child);
    }

    // Al reiniciar sesión con last_summary: null, debe limpiar el resumen previo
    await act(async () => {
      await result.current.start();
    });
    expect(result.current.active).toBe(true);
    expect(result.current.lastSummary).toBe('');
  });
});
