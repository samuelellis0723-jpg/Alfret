import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';

vi.mock('../services/alfred-service.js', () => ({
  speakText: vi.fn(),
}));

import { speakText } from '../services/alfred-service.js';
import useTtsPlayer, { splitIntoSentences } from './useTtsPlayer.js';

describe('useTtsPlayer', () => {
  const originalAudioContext = window.AudioContext;
  const originalWebkitAudioContext = window.webkitAudioContext;
  const originalAudio = globalThis.Audio;
  const originalCreateObjectURL = URL.createObjectURL;
  const originalRevokeObjectURL = URL.revokeObjectURL;
  const originalSpeechSynthesis = window.speechSynthesis;
  const originalSpeechSynthesisUtterance = globalThis.SpeechSynthesisUtterance;

  let mockAudioInstances;
  let mockAudioContexts;
  let mockAnalysers;
  let mockBins;
  let objectUrlCounter;

  function installAudioElementMock() {
    mockAudioInstances = [];
    globalThis.Audio = vi.fn(function MockAudio(initialSrc = '') {
      const instance = {
        src: initialSrc,
        onended: null,
        onerror: null,
        pause: vi.fn(),
        load: vi.fn(),
        play: vi.fn().mockResolvedValue(undefined),
        removeAttribute: vi.fn(function removeAttr(name) {
          if (name === 'src') this.src = '';
        }),
      };
      mockAudioInstances.push(instance);
      return instance;
    });
  }

  function installWebAudioMock({ sampleRate = 24000, initialState = 'running' } = {}) {
    mockAudioContexts = [];
    mockAnalysers = [];
    mockBins = new Uint8Array(128);

    const AudioContextMock = vi.fn(function MockAudioContext() {
      const analyser = {
        fftSize: 2048,
        smoothingTimeConstant: 0.8,
        get frequencyBinCount() {
          return this.fftSize / 2;
        },
        connect: vi.fn(),
        disconnect: vi.fn(),
        getByteFrequencyData: vi.fn((arr) => {
          arr.set(mockBins.subarray(0, arr.length));
        }),
      };
      mockAnalysers.push(analyser);

      const sourceNode = {
        connect: vi.fn(),
        disconnect: vi.fn(),
      };

      const ctx = {
        sampleRate,
        state: initialState,
        destination: { kind: 'destination' },
        createMediaElementSource: vi.fn(() => sourceNode),
        createAnalyser: vi.fn(() => analyser),
        resume: vi.fn(async () => {
          ctx.state = 'running';
        }),
        close: vi.fn(async () => {
          ctx.state = 'closed';
        }),
      };
      mockAudioContexts.push(ctx);
      return ctx;
    });

    window.AudioContext = AudioContextMock;
    window.webkitAudioContext = AudioContextMock;
  }

  beforeEach(() => {
    vi.clearAllMocks();
    objectUrlCounter = 0;
    URL.createObjectURL = vi.fn(() => `blob:alfred-${++objectUrlCounter}`);
    URL.revokeObjectURL = vi.fn();
    installAudioElementMock();
    installWebAudioMock({ sampleRate: 24000, initialState: 'running' });
  });

  afterEach(() => {
    window.AudioContext = originalAudioContext;
    window.webkitAudioContext = originalWebkitAudioContext;
    globalThis.Audio = originalAudio;
    URL.createObjectURL = originalCreateObjectURL;
    URL.revokeObjectURL = originalRevokeObjectURL;
    window.speechSynthesis = originalSpeechSynthesis;
    globalThis.SpeechSynthesisUtterance = originalSpeechSynthesisUtterance;
  });

  it('getSpeechLevel() devuelve 0 en reposo y mantiene referencia estable', () => {
    const { result, rerender } = renderHook(() => useTtsPlayer());
    const initialFn = result.current.getSpeechLevel;

    expect(typeof initialFn).toBe('function');
    expect(result.current.getSpeechLevel()).toBe(0);
    expect(result.current.isSpeaking).toBe(false);

    rerender();
    expect(result.current.getSpeechLevel).toBe(initialFn);
    expect(result.current.getSpeechLevel()).toBe(0);
  });

  it('lee solo bins de 100–3000 Hz, normaliza a (0, 1] y no provoca re-renders extra', async () => {
    speakText.mockResolvedValue(new Blob(['wav'], { type: 'audio/wav' }));

    let renderCount = 0;
    const { result } = renderHook(() => {
      renderCount += 1;
      return useTtsPlayer();
    });

    await act(async () => {
      await result.current.speak('Hola señor');
    });

    expect(mockAudioContexts).toHaveLength(1);
    expect(mockAnalysers).toHaveLength(1);
    expect(mockAnalysers[0].fftSize).toBe(256);
    expect(mockAnalysers[0].smoothingTimeConstant).toBeCloseTo(0.72, 5);
    expect(result.current.isSpeaking).toBe(true);

    // A 24000 Hz con fftSize=256: binHz = 93.75 Hz.
    // Bin 0 = 0..93.75 Hz (contiene 20 Hz, fuera de banda 100-3000 Hz).
    // Bins 1..32 = 100..3000 Hz.
    // Bin 85 ≈ 7969 Hz (~8000 Hz, fuera de banda).
    mockBins.fill(0);
    mockBins[0] = 255; // 20 Hz
    mockBins[85] = 255; // 8000 Hz

    const rendersBeforePolling = renderCount;
    expect(result.current.getSpeechLevel()).toBe(0);

    // Energía dentro de la banda vocal (~560 Hz -> bin 6)
    mockBins[6] = 220;
    const level1 = result.current.getSpeechLevel();
    expect(level1).toBeGreaterThan(0);
    expect(level1).toBeLessThanOrEqual(1);

    // Saturación en banda vocal debe seguir acotada a [0, 1]
    mockBins.fill(255, 1, 33);
    let levelMax = 0;
    for (let i = 0; i < 10; i += 1) {
      levelMax = result.current.getSpeechLevel();
    }
    expect(levelMax).toBeGreaterThan(0.5);
    expect(levelMax).toBeLessThanOrEqual(1);
    expect(Number.isFinite(levelMax)).toBe(true);

    // Hacer polling continuo no dispara ningún setState ni re-render
    expect(renderCount).toBe(rendersBeforePolling);

    act(() => {
      result.current.stop();
    });
    expect(result.current.getSpeechLevel()).toBe(0);
  });

  it('reutiliza el mismo HTMLAudioElement y AudioContext y llama createMediaElementSource una sola vez entre frases', async () => {
    installWebAudioMock({ sampleRate: 24000, initialState: 'suspended' });
    speakText.mockResolvedValue(new Blob(['wav'], { type: 'audio/wav' }));

    const { result } = renderHook(() => useTtsPlayer());

    await act(async () => {
      await result.current.speak('Primera frase');
    });

    expect(mockAudioInstances).toHaveLength(1);
    expect(mockAudioContexts).toHaveLength(1);
    expect(mockAudioContexts[0].resume).toHaveBeenCalledTimes(1);
    expect(mockAudioContexts[0].createMediaElementSource).toHaveBeenCalledTimes(1);
    expect(mockAudioContexts[0].createMediaElementSource).toHaveBeenCalledWith(mockAudioInstances[0]);

    await act(async () => {
      await result.current.speak('Segunda frase');
    });

    expect(mockAudioInstances).toHaveLength(1);
    expect(mockAudioContexts).toHaveLength(1);
    expect(mockAudioContexts[0].createMediaElementSource).toHaveBeenCalledTimes(1);
    expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:alfred-1');
    expect(mockAudioInstances[0].src).toBe('blob:alfred-2');
    expect(mockAudioInstances[0].play).toHaveBeenCalledTimes(2);
  });

  it('en fallback window.speechSynthesis devuelve nivel sintético en (0, 1] y vuelve a 0 con onend y stop()', async () => {
    speakText.mockRejectedValue(new Error('TTS backend caído'));

    const utterances = [];
    globalThis.SpeechSynthesisUtterance = vi.fn(function MockUtterance(text) {
      const u = { text, lang: '', onend: null, onerror: null };
      utterances.push(u);
      return u;
    });
    window.speechSynthesis = {
      speak: vi.fn(),
      cancel: vi.fn(),
    };

    const { result } = renderHook(() => useTtsPlayer());

    await act(async () => {
      await result.current.speak('Prueba de respaldo');
    });

    expect(result.current.isSpeaking).toBe(true);
    expect(result.current.error).toBe('Usando síntesis local del navegador.');
    expect(utterances).toHaveLength(1);

    const lvl = result.current.getSpeechLevel();
    expect(lvl).toBeGreaterThan(0);
    expect(lvl).toBeLessThanOrEqual(1);

    act(() => {
      utterances[0].onend();
    });

    expect(result.current.isSpeaking).toBe(false);
    expect(result.current.getSpeechLevel()).toBe(0);

    // Segunda ejecución detenida manualmente con stop()
    await act(async () => {
      await result.current.speak('Segunda prueba');
    });
    expect(result.current.getSpeechLevel()).toBeGreaterThan(0);

    act(() => {
      result.current.stop();
    });
    expect(window.speechSynthesis.cancel).toHaveBeenCalled();
    expect(result.current.isSpeaking).toBe(false);
    expect(result.current.getSpeechLevel()).toBe(0);
  });

  it('si AudioContext no está soportado reproduce Audio normalmente y usa modulación sintética hasta terminar', async () => {
    delete window.AudioContext;
    delete window.webkitAudioContext;
    speakText.mockResolvedValue(new Blob(['wav'], { type: 'audio/wav' }));

    const { result } = renderHook(() => useTtsPlayer());

    await act(async () => {
      await result.current.speak('Sin Web Audio');
    });

    expect(mockAudioInstances).toHaveLength(1);
    expect(mockAudioInstances[0].play).toHaveBeenCalledTimes(1);
    expect(result.current.isSpeaking).toBe(true);

    const lvl = result.current.getSpeechLevel();
    expect(lvl).toBeGreaterThan(0);
    expect(lvl).toBeLessThanOrEqual(1);

    act(() => {
      mockAudioInstances[0].onended();
    });
    expect(result.current.isSpeaking).toBe(false);
    expect(result.current.getSpeechLevel()).toBe(0);
  });

  it('cierra AudioContext y limpia recursos al desmontar', async () => {
    speakText.mockResolvedValue(new Blob(['wav'], { type: 'audio/wav' }));

    const { result, unmount } = renderHook(() => useTtsPlayer());

    await act(async () => {
      await result.current.speak('Desmontaje');
    });

    const ctx = mockAudioContexts[0];
    expect(ctx.close).not.toHaveBeenCalled();

    unmount();

    expect(mockAudioInstances[0].pause).toHaveBeenCalled();
    expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:alfred-1');
    expect(ctx.close).toHaveBeenCalledTimes(1);
  });

  it('splitIntoSentences divide oraciones completas y conserva el resto parcial sin romper decimales', () => {
    const { sentences, remainder } = splitIntoSentences(
      'Hola señor. La versión 1.5 está lista! ¿Desea continuar? Sí, por favor'
    );
    expect(sentences).toEqual([
      'Hola señor.',
      'La versión 1.5 está lista!',
      '¿Desea continuar?',
    ]);
    expect(remainder).toBe('Sí, por favor');
  });

  it('enqueue reproduce en orden y pre-descarga la siguiente oración en paralelo; stop() aborta pendientes', async () => {
    let resolveFirst;
    let resolveSecond;
    const signals = [];
    speakText
      .mockImplementationOnce(({ signal }) => {
        signals.push(signal);
        return new Promise((res) => {
          resolveFirst = res;
        });
      })
      .mockImplementationOnce(({ signal }) => {
        signals.push(signal);
        return new Promise((res) => {
          resolveSecond = res;
        });
      });

    const { result } = renderHook(() => useTtsPlayer());

    act(() => {
      result.current.enqueue('Primera oración.');
      result.current.enqueue('Segunda oración.');
    });

    // Ambas peticiones se lanzan (prefetch de la 2ª mientras la 1ª se prepara/reproduce)
    expect(speakText).toHaveBeenCalledTimes(2);

    await act(async () => {
      resolveFirst(new Blob(['wav1'], { type: 'audio/wav' }));
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(mockAudioInstances[0].src).toBe('blob:alfred-1');
    expect(mockAudioInstances[0].play).toHaveBeenCalledTimes(1);
    expect(result.current.isSpeaking).toBe(true);

    // Resuelve la 2ª mientras la 1ª sigue sonando: aún no debe pisar audio.src
    await act(async () => {
      resolveSecond(new Blob(['wav2'], { type: 'audio/wav' }));
      await Promise.resolve();
    });
    expect(mockAudioInstances[0].src).toBe('blob:alfred-1');

    // Al terminar la 1ª oración, pasa automáticamente a la 2ª ya pre-descargada
    await act(async () => {
      mockAudioInstances[0].onended();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(mockAudioInstances[0].src).toBe('blob:alfred-2');
    expect(mockAudioInstances[0].play).toHaveBeenCalledTimes(2);
    expect(result.current.isSpeaking).toBe(true);

    // Al terminar la 2ª, se apaga isSpeaking
    act(() => {
      mockAudioInstances[0].onended();
    });
    expect(result.current.isSpeaking).toBe(false);

    // Probar que stop() aborta prefetches pendientes en cola
    speakText.mockImplementation(({ signal }) => {
      signals.push(signal);
      return new Promise(() => {});
    });
    act(() => {
      result.current.enqueue('Tercera.');
      result.current.enqueue('Cuarta.');
    });
    expect(signals.length).toBeGreaterThanOrEqual(4);
    act(() => {
      result.current.stop();
    });
    expect(signals[2].aborted).toBe(true);
    expect(signals[3].aborted).toBe(true);
    expect(result.current.isSpeaking).toBe(false);
  });
});
