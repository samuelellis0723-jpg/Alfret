import { useCallback, useEffect, useRef, useState } from 'react';
import { speakText } from '../services/alfred-service.js';

const FFT_SIZE = 256;
const SMOOTHING_TIME_CONSTANT = 0.72;
const VOICE_MIN_HZ = 100;
const VOICE_MAX_HZ = 3000;
const NOISE_FLOOR = 0.04;
const ATTACK_ALPHA = 0.55;
const DECAY_ALPHA = 0.18;

function clamp01(value) {
  if (!Number.isFinite(value)) return 0;
  return Math.min(1, Math.max(0, value));
}

export function splitIntoSentences(text) {
  const input = String(text || '');
  if (!input.trim()) {
    return { sentences: [], remainder: '' };
  }

  const sentences = [];
  const boundaryRe = /(?:[.!?;]+(?=\s)|\r?\n+)/g;
  let lastIndex = 0;
  let match;

  while ((match = boundaryRe.exec(input)) !== null) {
    const endIdx = match.index + match[0].length;
    const chunk = input.slice(lastIndex, endIdx).trim();
    if (chunk) {
      sentences.push(chunk);
    }
    lastIndex = endIdx;
  }

  const remainder = input.slice(lastIndex).trimStart();
  return { sentences, remainder };
}

function computeSyntheticSpeechLevel() {
  const nowMs = typeof performance !== 'undefined' ? performance.now() : Date.now();
  const t = nowMs / 1000;
  // Combinar dos senoidales no armónicas para modular entre 0.15 y 0.85
  const wave = 0.6 * Math.sin(t * 13.7) + 0.4 * Math.sin(t * 23.3);
  return clamp01(0.15 + 0.35 * (wave + 1));
}

export default function useTtsPlayer() {
  const [isSpeaking, setIsSpeaking] = useState(false);
  const [error, setError] = useState('');

  const audioRef = useRef(null);
  const audioCtxRef = useRef(null);
  const sourceRef = useRef(null);
  const analyserRef = useRef(null);
  const freqBufferRef = useRef(null);
  const audioGraphFailedRef = useRef(false);

  const urlRef = useRef('');
  const abortRef = useRef(null);
  const utteranceRef = useRef(null);
  const isSpeakingRef = useRef(false);
  const syntheticActiveRef = useRef(false);
  const smoothedLevelRef = useRef(0);
  const queueRef = useRef([]);
  const activeRef = useRef(false);
  const playGenRef = useRef(0);

  const resetActivePlayback = useCallback(() => {
    playGenRef.current += 1;
    for (const item of queueRef.current) {
      item.controller.abort();
    }
    queueRef.current = [];
    activeRef.current = false;
    if (abortRef.current) {
      abortRef.current.abort();
      abortRef.current = null;
    }
    if (audioRef.current) {
      audioRef.current.onended = null;
      audioRef.current.onerror = null;
      audioRef.current.pause();
      if (typeof audioRef.current.removeAttribute === 'function') {
        audioRef.current.removeAttribute('src');
      } else {
        audioRef.current.src = '';
      }
    }
    if (urlRef.current) {
      URL.revokeObjectURL(urlRef.current);
      urlRef.current = '';
    }
    utteranceRef.current = null;
    if (typeof window !== 'undefined' && window.speechSynthesis) {
      window.speechSynthesis.cancel();
    }
    isSpeakingRef.current = false;
    syntheticActiveRef.current = false;
    smoothedLevelRef.current = 0;
  }, []);

  const stop = useCallback(() => {
    resetActivePlayback();
    setIsSpeaking(false);
  }, [resetActivePlayback]);

  const fallbackSpeak = useCallback((text) => {
    if (typeof window === 'undefined' || !window.speechSynthesis) {
      isSpeakingRef.current = false;
      syntheticActiveRef.current = false;
      smoothedLevelRef.current = 0;
      setIsSpeaking(false);
      return;
    }
    const utterance = new SpeechSynthesisUtterance(text);
    utterance.lang = 'es-MX';
    utteranceRef.current = utterance;

    const finishUtterance = () => {
      if (utteranceRef.current !== utterance) return;
      utteranceRef.current = null;
      isSpeakingRef.current = false;
      syntheticActiveRef.current = false;
      smoothedLevelRef.current = 0;
      setIsSpeaking(false);
    };

    utterance.onend = finishUtterance;
    utterance.onerror = finishUtterance;
    isSpeakingRef.current = true;
    syntheticActiveRef.current = true;
    setIsSpeaking(true);
    window.speechSynthesis.speak(utterance);
  }, []);

  const ensureAudioPipeline = useCallback(async () => {
    if (!audioRef.current) {
      audioRef.current = new Audio();
    }

    const AudioCtx =
      typeof window !== 'undefined' ? window.AudioContext || window.webkitAudioContext : null;

    if (AudioCtx && !audioCtxRef.current && !audioGraphFailedRef.current) {
      try {
        const ctx = new AudioCtx();
        const source = ctx.createMediaElementSource(audioRef.current);
        const analyser = ctx.createAnalyser();
        analyser.fftSize = FFT_SIZE;
        analyser.smoothingTimeConstant = SMOOTHING_TIME_CONSTANT;
        source.connect(analyser);
        analyser.connect(ctx.destination);

        audioCtxRef.current = ctx;
        sourceRef.current = source;
        analyserRef.current = analyser;
        freqBufferRef.current = new Uint8Array(analyser.frequencyBinCount);
      } catch {
        audioGraphFailedRef.current = true;
      }
    }

    const ctx = audioCtxRef.current;
    if (ctx && ctx.state === 'suspended') {
      await ctx.resume().catch(() => {});
    }

    return audioRef.current;
  }, []);

  const playNext = useCallback(
    async (gen) => {
      if (gen !== playGenRef.current) return;

      if (queueRef.current.length === 0) {
        activeRef.current = false;
        if (urlRef.current) {
          URL.revokeObjectURL(urlRef.current);
          urlRef.current = '';
        }
        isSpeakingRef.current = false;
        syntheticActiveRef.current = false;
        smoothedLevelRef.current = 0;
        setIsSpeaking(false);
        return;
      }

      activeRef.current = true;
      const item = queueRef.current.shift();
      abortRef.current = item.controller;

      try {
        const res = await item.promise;
        if (abortRef.current === item.controller) {
          abortRef.current = null;
        }
        if (gen !== playGenRef.current || item.controller.signal.aborted) {
          return;
        }
        if (!res.ok) {
          throw res.err;
        }
        const blob = res.blob;

        const audio = await ensureAudioPipeline();
        if (gen !== playGenRef.current || item.controller.signal.aborted) {
          return;
        }

        if (urlRef.current) {
          URL.revokeObjectURL(urlRef.current);
          urlRef.current = '';
        }
        const objectUrl = URL.createObjectURL(blob);
        urlRef.current = objectUrl;
        audio.src = objectUrl;
        if (typeof audio.load === 'function') {
          audio.load();
        }

        audio.onended = () => {
          if (gen === playGenRef.current) {
            void playNext(gen);
          }
        };
        audio.onerror = () => {
          if (gen === playGenRef.current) {
            resetActivePlayback();
            setError('Usando síntesis local del navegador.');
            fallbackSpeak(item.text);
          }
        };

        isSpeakingRef.current = true;
        syntheticActiveRef.current = false;
        setIsSpeaking(true);
        await audio.play();
      } catch (err) {
        if (abortRef.current === item.controller) {
          abortRef.current = null;
        }
        if (
          err?.name === 'AbortError' ||
          item.controller.signal.aborted ||
          gen !== playGenRef.current
        ) {
          return;
        }
        resetActivePlayback();
        setError('Usando síntesis local del navegador.');
        fallbackSpeak(item.text);
      }
    },
    [ensureAudioPipeline, fallbackSpeak, resetActivePlayback]
  );

  const enqueue = useCallback(
    (text, voice) => {
      const clean = String(text || '').trim();
      if (!clean) return Promise.resolve();

      setError('');
      const controller = new AbortController();
      const promise = speakText({ text: clean, voice, signal: controller.signal }).then(
        (blob) => ({ ok: true, blob }),
        (err) => ({ ok: false, err })
      );
      queueRef.current.push({ text: clean, controller, promise });
      if (!activeRef.current) {
        return playNext(playGenRef.current);
      }
      return Promise.resolve();
    },
    [playNext]
  );

  const speak = useCallback(
    async (text, voice) => {
      const clean = String(text || '').trim();
      if (!clean) return;

      stop();
      setError('');
      const { sentences, remainder } = splitIntoSentences(clean);
      const parts = [...sentences, ...(remainder.trim() ? [remainder.trim()] : [])];
      if (parts.length <= 1) {
        await enqueue(clean, voice);
        return;
      }
      const firstPromise = enqueue(parts[0], voice);
      for (let i = 1; i < parts.length; i += 1) {
        enqueue(parts[i], voice);
      }
      await firstPromise;
    },
    [enqueue, stop]
  );

  const getSpeechLevel = useCallback(() => {
    if (syntheticActiveRef.current) {
      return computeSyntheticSpeechLevel();
    }
    if (!isSpeakingRef.current) {
      return 0;
    }

    const analyser = analyserRef.current;
    const freqBuffer = freqBufferRef.current;
    const ctx = audioCtxRef.current;

    if (!analyser || !freqBuffer || !ctx) {
      return computeSyntheticSpeechLevel();
    }

    analyser.getByteFrequencyData(freqBuffer);
    const binCount = freqBuffer.length;
    if (binCount === 0) {
      return 0;
    }

    const sampleRate = ctx.sampleRate || 48000;
    const fftSize = analyser.fftSize || FFT_SIZE;
    const binHz = sampleRate / fftSize;
    const startBin = Math.max(0, Math.floor(VOICE_MIN_HZ / binHz));
    const endBin = Math.min(binCount - 1, Math.ceil(VOICE_MAX_HZ / binHz));

    if (endBin < startBin) {
      return 0;
    }

    let sum = 0;
    let peak = 0;
    for (let i = startBin; i <= endBin; i += 1) {
      const v = freqBuffer[i];
      sum += v;
      if (v > peak) peak = v;
    }

    const count = endBin - startBin + 1;
    const avgNorm = sum / (count * 255);
    const peakNorm = peak / 255;
    const raw = 0.45 * avgNorm + 0.55 * peakNorm;

    const gated = raw <= NOISE_FLOOR ? 0 : (raw - NOISE_FLOOR) / (1 - NOISE_FLOOR);
    const prev = smoothedLevelRef.current;
    const alpha = gated > prev ? ATTACK_ALPHA : DECAY_ALPHA;
    let next = prev + (gated - prev) * alpha;
    if (gated === 0 && next < 0.001) {
      next = 0;
    }

    const clamped = clamp01(next);
    smoothedLevelRef.current = clamped;
    return clamped;
  }, []);

  const clearError = useCallback(() => {
    setError('');
  }, []);

  useEffect(() => {
    return () => {
      resetActivePlayback();
      const ctx = audioCtxRef.current;
      if (ctx) {
        audioCtxRef.current = null;
        sourceRef.current = null;
        analyserRef.current = null;
        freqBufferRef.current = null;
        if (ctx.state !== 'closed' && typeof ctx.close === 'function') {
          Promise.resolve(ctx.close()).catch(() => {});
        }
      }
      audioRef.current = null;
    };
  }, [resetActivePlayback]);

  return { speak, enqueue, stop, isSpeaking, error, clearError, getSpeechLevel };
}
