import { useCallback, useEffect, useRef, useState } from 'react';
import { transcribeAudio } from '../services/alfred-service.js';

const TARGET_SAMPLE_RATE = 16000;
const RMS_THRESHOLD = 0.022;
const ONSET_MS = 140;
const SILENCE_END_MS = 1100;
const MAX_UTTERANCE_MS = 20000;
const PRE_ROLL_CHUNKS = 4;

function resampleTo16k(samples, inputRate) {
  if (inputRate === TARGET_SAMPLE_RATE) {
    return samples;
  }
  const ratio = inputRate / TARGET_SAMPLE_RATE;
  const outputLength = Math.max(1, Math.round(samples.length / ratio));
  const result = new Float32Array(outputLength);
  for (let i = 0; i < outputLength; i += 1) {
    const start = Math.floor(i * ratio);
    const end = Math.min(samples.length, Math.floor((i + 1) * ratio));
    if (end <= start) {
      result[i] = samples[Math.min(start, samples.length - 1)] || 0;
    } else {
      let sum = 0;
      for (let j = start; j < end; j += 1) {
        sum += samples[j];
      }
      result[i] = sum / (end - start);
    }
  }
  return result;
}

export function encodeMonoWav16k(chunks, inputSampleRate) {
  let totalLength = 0;
  for (const chunk of chunks) {
    totalLength += chunk.length;
  }
  const merged = new Float32Array(totalLength);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }

  const pcm = resampleTo16k(merged, inputSampleRate);
  const buffer = new ArrayBuffer(44 + pcm.length * 2);
  const view = new DataView(buffer);

  const writeAscii = (pos, text) => {
    for (let i = 0; i < text.length; i += 1) {
      view.setUint8(pos + i, text.charCodeAt(i));
    }
  };

  writeAscii(0, 'RIFF');
  view.setUint32(4, 36 + pcm.length * 2, true);
  writeAscii(8, 'WAVE');
  writeAscii(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, TARGET_SAMPLE_RATE, true);
  view.setUint32(28, TARGET_SAMPLE_RATE * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeAscii(36, 'data');
  view.setUint32(40, pcm.length * 2, true);

  let byteOffset = 44;
  for (let i = 0; i < pcm.length; i += 1) {
    const s = Math.max(-1, Math.min(1, pcm[i]));
    view.setInt16(byteOffset, s < 0 ? s * 0x8000 : s * 0x7fff, true);
    byteOffset += 2;
  }

  return new Blob([buffer], { type: 'audio/wav' });
}

function computeRms(frame) {
  let sum = 0;
  for (let i = 0; i < frame.length; i += 1) {
    sum += frame[i] * frame[i];
  }
  return Math.sqrt(sum / Math.max(1, frame.length));
}

export default function useHandsFreeVad({ onTranscript, onBargeIn }) {
  const [status, setStatus] = useState('idle');
  const [mode, setMode] = useState('none');
  const [error, setError] = useState('');

  const onTranscriptRef = useRef(onTranscript);
  const onBargeInRef = useRef(onBargeIn);
  const streamRef = useRef(null);
  const audioCtxRef = useRef(null);
  const processorRef = useRef(null);
  const sourceRef = useRef(null);
  const modeRef = useRef('none');
  const sampleRateRef = useRef(TARGET_SAMPLE_RATE);
  const sessionGenRef = useRef(0);
  const mountedRef = useRef(true);

  const preRollRef = useRef([]);
  const captureChunksRef = useRef([]);
  const speakingRef = useRef(false);
  const speechAccumMsRef = useRef(0);
  const silenceAccumMsRef = useRef(0);
  const utteranceStartRef = useRef(0);
  const busyTranscribingRef = useRef(false);

  useEffect(() => {
    onTranscriptRef.current = onTranscript;
  }, [onTranscript]);

  useEffect(() => {
    onBargeInRef.current = onBargeIn;
  }, [onBargeIn]);

  const teardownAudio = useCallback(() => {
    if (processorRef.current) {
      processorRef.current.onaudioprocess = null;
      try {
        processorRef.current.disconnect();
      } catch {
        // Ignorar desconexión previa
      }
      processorRef.current = null;
    }
    if (sourceRef.current) {
      try {
        sourceRef.current.disconnect();
      } catch {
        // Ignorar desconexión previa
      }
      sourceRef.current = null;
    }
    if (streamRef.current) {
      for (const track of streamRef.current.getTracks()) {
        track.stop();
      }
      streamRef.current = null;
    }
    if (audioCtxRef.current) {
      audioCtxRef.current.close().catch(() => {});
      audioCtxRef.current = null;
    }
    preRollRef.current = [];
    captureChunksRef.current = [];
    speakingRef.current = false;
    speechAccumMsRef.current = 0;
    silenceAccumMsRef.current = 0;
  }, []);

  const sendChunksForTranscription = useCallback(
    async (chunks, originMode, sessionGen) => {
      if (!chunks.length || busyTranscribingRef.current) return;
      busyTranscribingRef.current = true;
      if (mountedRef.current) {
        setStatus('transcribing');
        setError('');
      }

      try {
        const wav = encodeMonoWav16k(chunks, sampleRateRef.current);
        const res = await transcribeAudio(wav, 'voz.wav');
        const text = String(res?.text || '').trim();

        const suppressed =
          !mountedRef.current ||
          (originMode === 'handsfree' &&
            (sessionGenRef.current !== sessionGen || modeRef.current !== 'handsfree'));

        if (!suppressed && text) {
          onTranscriptRef.current?.(text, originMode);
        }
      } catch (err) {
        if (mountedRef.current && (originMode === 'ptt' || sessionGenRef.current === sessionGen)) {
          setError(err?.message || 'No se pudo transcribir el audio.');
          setStatus('error');
        }
        return;
      } finally {
        busyTranscribingRef.current = false;
      }

      if (mountedRef.current) {
        setStatus(modeRef.current === 'handsfree' ? 'listening' : 'idle');
      }
    },
    []
  );

  const openMic = useCallback(
    async (targetMode) => {
      if (!navigator.mediaDevices?.getUserMedia) {
        setError('Este navegador no permite acceso al micrófono en este contexto.');
        setStatus('error');
        return false;
      }

      const myGen = ++sessionGenRef.current;
      teardownAudio();
      setError('');

      try {
        const stream = await navigator.mediaDevices.getUserMedia({
          audio: {
            channelCount: 1,
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
          },
        });

        // Cancelar inmediatamente si se detuvo o desmontó mientras getUserMedia estaba pendiente
        if (!mountedRef.current || sessionGenRef.current !== myGen) {
          for (const track of stream.getTracks()) {
            track.stop();
          }
          return false;
        }

        const AudioCtx = window.AudioContext || window.webkitAudioContext;
        const ctx = new AudioCtx();
        if (ctx.state === 'suspended') {
          await ctx.resume();
        }

        if (!mountedRef.current || sessionGenRef.current !== myGen) {
          for (const track of stream.getTracks()) {
            track.stop();
          }
          ctx.close().catch(() => {});
          return false;
        }

        const source = ctx.createMediaStreamSource(stream);
        const processor = ctx.createScriptProcessor(4096, 1, 1);

        streamRef.current = stream;
        audioCtxRef.current = ctx;
        sourceRef.current = source;
        processorRef.current = processor;
        sampleRateRef.current = ctx.sampleRate || TARGET_SAMPLE_RATE;
        modeRef.current = targetMode;
        setMode(targetMode);
        setStatus(targetMode === 'handsfree' ? 'listening' : 'speaking');

        processor.onaudioprocess = (event) => {
          if (sessionGenRef.current !== myGen) return;
          const input = event.inputBuffer.getChannelData(0);
          const copy = new Float32Array(input.length);
          copy.set(input);
          const chunkMs = (copy.length / sampleRateRef.current) * 1000;

          if (modeRef.current === 'ptt') {
            captureChunksRef.current.push(copy);
            return;
          }

          if (busyTranscribingRef.current) {
            return;
          }

          const rms = computeRms(copy);
          if (!speakingRef.current) {
            preRollRef.current.push(copy);
            if (preRollRef.current.length > PRE_ROLL_CHUNKS) {
              preRollRef.current.shift();
            }

            if (rms >= RMS_THRESHOLD) {
              speechAccumMsRef.current += chunkMs;
              if (speechAccumMsRef.current >= ONSET_MS) {
                speakingRef.current = true;
                silenceAccumMsRef.current = 0;
                utteranceStartRef.current = Date.now();
                captureChunksRef.current = [...preRollRef.current];
                preRollRef.current = [];
                setStatus('speaking');
                onBargeInRef.current?.();
              }
            } else {
              speechAccumMsRef.current = 0;
            }
            return;
          }

          captureChunksRef.current.push(copy);
          if (rms >= RMS_THRESHOLD) {
            silenceAccumMsRef.current = 0;
          } else {
            silenceAccumMsRef.current += chunkMs;
          }

          const elapsed = Date.now() - utteranceStartRef.current;
          if (silenceAccumMsRef.current >= SILENCE_END_MS || elapsed >= MAX_UTTERANCE_MS) {
            const finalized = captureChunksRef.current;
            captureChunksRef.current = [];
            speakingRef.current = false;
            speechAccumMsRef.current = 0;
            silenceAccumMsRef.current = 0;
            sendChunksForTranscription(finalized, 'handsfree', myGen);
          }
        };

        source.connect(processor);
        processor.connect(ctx.destination);
        return true;
      } catch (err) {
        if (sessionGenRef.current === myGen) {
          teardownAudio();
          modeRef.current = 'none';
          if (mountedRef.current) {
            setMode('none');
            setError(err?.message || 'No se pudo abrir el micrófono.');
            setStatus('error');
          }
        }
        return false;
      }
    },
    [sendChunksForTranscription, teardownAudio]
  );

  const startHandsFree = useCallback(() => {
    onBargeInRef.current?.();
    return openMic('handsfree');
  }, [openMic]);

  const stopHandsFree = useCallback(() => {
    sessionGenRef.current += 1;
    modeRef.current = 'none';
    setMode('none');
    teardownAudio();
    setStatus('idle');
  }, [teardownAudio]);

  const startPushToTalk = useCallback(() => {
    onBargeInRef.current?.();
    return openMic('ptt');
  }, [openMic]);

  const stopPushToTalk = useCallback(async () => {
    const activeGen = sessionGenRef.current;
    const chunks = captureChunksRef.current;
    sessionGenRef.current += 1;
    modeRef.current = 'none';
    setMode('none');
    teardownAudio();
    if (chunks.length > 0) {
      await sendChunksForTranscription(chunks, 'ptt', activeGen);
    } else {
      setStatus('idle');
    }
  }, [sendChunksForTranscription, teardownAudio]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      sessionGenRef.current += 1;
      modeRef.current = 'none';
      teardownAudio();
    };
  }, [teardownAudio]);

  return {
    status,
    mode,
    error,
    isActive: mode !== 'none',
    isHandsFree: mode === 'handsfree',
    isRecordingPtt: mode === 'ptt',
    startHandsFree,
    stopHandsFree,
    startPushToTalk,
    stopPushToTalk,
  };
}
