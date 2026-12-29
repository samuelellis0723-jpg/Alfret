import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import * as THREE from 'three';
import { resolveStageState as resolveStageStateDirect } from './alfred-stage-state.js';
import { Stage3DErrorBoundary } from '../../pages/chat/ChatPage.jsx';
import AlfredStage3D, {
  MAX_HEAD_YAW,
  MAX_HEAD_PITCH,
  CONFIRM_HEAD_ROLL,
  clampHeadRotation,
  resolveStageState,
  getEmissiveStyle,
  createFallbackAlfred,
} from './AlfredStage3D.jsx';

describe('AlfredStage3D helpers puros', () => {
  it('clampHeadRotation limita estrictamente a ±35° yaw y ±20° pitch', () => {
    expect(MAX_HEAD_YAW).toBeCloseTo((35 * Math.PI) / 180, 6);
    expect(MAX_HEAD_PITCH).toBeCloseTo((20 * Math.PI) / 180, 6);

    const high = clampHeadRotation(1.5, 1.2);
    expect(high.yaw).toBeCloseTo((35 * Math.PI) / 180, 6);
    expect(high.pitch).toBeCloseTo((20 * Math.PI) / 180, 6);

    const low = clampHeadRotation(-2.4, -0.9);
    expect(low.yaw).toBeCloseTo((-35 * Math.PI) / 180, 6);
    expect(low.pitch).toBeCloseTo((-20 * Math.PI) / 180, 6);

    const within = clampHeadRotation(0.25, -0.15);
    expect(within.yaw).toBeCloseTo(0.25, 6);
    expect(within.pitch).toBeCloseTo(-0.15, 6);

    const invalid = clampHeadRotation(Number.NaN, Number.POSITIVE_INFINITY);
    expect(invalid).toEqual({ yaw: 0, pitch: 0 });
  });

  it('resolveStageState prioriza confirm > speaking > thinking > listening > idle', () => {
    expect(
      resolveStageState({
        pendingConfirm: { id: 'a1' },
        isSpeaking: true,
        streaming: true,
        toolStatus: 'Consultando…',
        vadStatus: 'listening',
      })
    ).toBe('confirm');

    expect(
      resolveStageState({
        pendingConfirm: null,
        isSpeaking: true,
        streaming: true,
        toolStatus: 'Consultando…',
        vadStatus: 'listening',
      })
    ).toBe('speaking');

    expect(
      resolveStageState({
        pendingConfirm: null,
        isSpeaking: false,
        streaming: true,
        toolStatus: '',
        vadStatus: 'listening',
      })
    ).toBe('thinking');

    expect(
      resolveStageState({
        pendingConfirm: null,
        isSpeaking: false,
        streaming: false,
        toolStatus: 'Consultando bóveda…',
        vadStatus: 'idle',
      })
    ).toBe('thinking');

    expect(
      resolveStageState({
        pendingConfirm: null,
        isSpeaking: false,
        streaming: false,
        toolStatus: '',
        vadStatus: 'listening',
      })
    ).toBe('listening');

    expect(
      resolveStageState({
        pendingConfirm: null,
        isSpeaking: false,
        streaming: false,
        toolStatus: '',
        vadStatus: 'speaking',
      })
    ).toBe('listening');

    expect(
      resolveStageState({
        pendingConfirm: null,
        isSpeaking: false,
        streaming: false,
        toolStatus: '',
        vadStatus: 'transcribing',
      })
    ).toBe('listening');

    expect(resolveStageState({})).toBe('idle');
    expect(resolveStageState()).toBe('idle');
    expect(resolveStageState({ toolStatus: '   ' })).toBe('idle');
    expect(resolveStageStateDirect).toBe(resolveStageState);
  });

  it('getEmissiveStyle cubre los 5 estados, pulso ámbar en thinking y modo reducedMotion', () => {
    const idle = getEmissiveStyle('idle', 0, false);
    expect(idle.colorHex).toBe('#FFB85C');
    expect(idle.emissiveIntensity).toBeCloseTo(1.6, 2);
    expect(idle.headRollOffset).toBe(0);

    const listening = getEmissiveStyle('listening', 0.5, false);
    expect(listening.colorHex).toBe('#4ADE80');
    expect(listening.emissiveIntensity).toBeCloseTo(2.4, 2);
    expect(listening.headPitchOffset).toBeGreaterThan(0);

    const listeningReduced = getEmissiveStyle('listening', 0.5, true);
    expect(listeningReduced.colorHex).toBe('#4ADE80');
    expect(listeningReduced.headPitchOffset).toBe(0);

    const thinkA = getEmissiveStyle('thinking', 0, false);
    const thinkB = getEmissiveStyle('thinking', 0.25, false);
    expect(thinkA.colorHex).toBe('#F59E0B');
    expect(thinkB.colorHex).toBe('#F59E0B');
    expect(thinkA.emissiveIntensity).not.toBeCloseTo(thinkB.emissiveIntensity, 2);

    const thinkReducedA = getEmissiveStyle('thinking', 0, true);
    const thinkReducedB = getEmissiveStyle('thinking', 0.25, true);
    expect(thinkReducedA.colorHex).toBe('#F59E0B');
    expect(thinkReducedA.emissiveIntensity).toBe(thinkReducedB.emissiveIntensity);
    expect(thinkReducedA.headRollOffset).toBe(0);

    const confirm = getEmissiveStyle('confirm', 0, false);
    expect(confirm.colorHex).toBe('#EAB308');
    expect(confirm.headRollOffset).toBeCloseTo(CONFIRM_HEAD_ROLL, 4);
    expect(Math.abs(confirm.headRollOffset)).toBeCloseTo((8 * Math.PI) / 180, 4);

    const speaking = getEmissiveStyle('speaking', 0, false);
    expect(speaking.colorHex).toBe('#FFC872');
    expect(speaking.emissiveIntensity).toBeGreaterThan(1.6);
  });

  it('createFallbackAlfred construye jerarquía Cuerpo -> Cabeza -> Bigote con morph hablar y material aro_luz', () => {
    const group = createFallbackAlfred();
    expect(group).toBeInstanceOf(THREE.Group);

    const cuerpo = group.getObjectByName('Cuerpo');
    const cabeza = cuerpo?.getObjectByName('Cabeza');
    const bigote = cabeza?.getObjectByName('Bigote');

    expect(cuerpo).toBeTruthy();
    expect(cabeza).toBeTruthy();
    expect(bigote).toBeTruthy();

    expect(cabeza.parent).toBe(cuerpo);
    expect(bigote.parent).toBe(cabeza);

    const hablarIndex = bigote.morphTargetDictionary?.hablar;
    expect(hablarIndex).toBe(0);
    expect(Array.isArray(bigote.morphTargetInfluences)).toBe(true);
    expect(bigote.morphTargetInfluences[hablarIndex]).toBe(0);
    expect(bigote.geometry.morphAttributes.position).toHaveLength(1);

    const aroMaterials = [];
    group.traverse((child) => {
      if (!child.isMesh || !child.material) return;
      const mats = Array.isArray(child.material) ? child.material : [child.material];
      for (const mat of mats) {
        if (mat.name === 'aro_luz') aroMaterials.push(mat);
      }
    });
    expect(aroMaterials.length).toBeGreaterThan(0);
    expect(aroMaterials[0].emissive).toBeInstanceOf(THREE.Color);
  });
});

describe('AlfredStage3D degradación sin WebGL en jsdom', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('renderiza fallback silencioso data-stage-fallback="no-webgl" sin errores ni warnings de consola', () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});

    const { container } = render(
      <AlfredStage3D state="idle" layout="desktop" getSpeechLevel={() => 0} />
    );

    const fallback = container.querySelector('[data-stage-fallback="no-webgl"]');
    expect(fallback).toBeInTheDocument();
    expect(fallback).toHaveAttribute('aria-hidden', 'true');
    expect(screen.queryByRole('img')).not.toBeInTheDocument();
    expect(errorSpy).not.toHaveBeenCalled();
    expect(warnSpy).not.toHaveBeenCalled();
  });

  it('Stage3DErrorBoundary captura fallos del chunk lazy y renderiza null sin afectar el resto', () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    function FailingStage() {
      throw new Error('ChunkLoadError');
    }

    const { container } = render(
      <div>
        <Stage3DErrorBoundary>
          <FailingStage />
        </Stage3DErrorBoundary>
        <span>Chat operativo</span>
      </div>
    );

    expect(screen.getByText('Chat operativo')).toBeInTheDocument();
    expect(container.querySelector('.alfred-stage-3d')).not.toBeInTheDocument();
    expect(errorSpy).toHaveBeenCalled();
  });
});
