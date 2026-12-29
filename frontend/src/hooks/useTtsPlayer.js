import { useCallback, useEffect, useRef, useState } from 'react';
import { speakText } from '../services/alfred-service.js';

export default function useTtsPlayer() {
  const [isSpeaking, setIsSpeaking] = useState(false);
  const [error, setError] = useState('');

  const audioRef = useRef(null);
  const urlRef = useRef('');
  const abortRef = useRef(null);

  const stop = useCallback(() => {
    if (abortRef.current) {
      abortRef.current.abort();
      abortRef.current = null;
    }
    if (audioRef.current) {
      audioRef.current.pause();
      audioRef.current.src = '';
      audioRef.current = null;
    }
    if (urlRef.current) {
      URL.revokeObjectURL(urlRef.current);
      urlRef.current = '';
    }
    if (typeof window !== 'undefined' && window.speechSynthesis) {
      window.speechSynthesis.cancel();
    }
    setIsSpeaking(false);
  }, []);

  const fallbackSpeak = useCallback((text) => {
    if (typeof window === 'undefined' || !window.speechSynthesis) {
      setIsSpeaking(false);
      return;
    }
    const utterance = new SpeechSynthesisUtterance(text);
    utterance.lang = 'es-MX';
    utterance.onend = () => setIsSpeaking(false);
    utterance.onerror = () => setIsSpeaking(false);
    setIsSpeaking(true);
    window.speechSynthesis.speak(utterance);
  }, []);

  const speak = useCallback(
    async (text, voice) => {
      const clean = String(text || '').trim();
      if (!clean) return;

      stop();
      setError('');
      const controller = new AbortController();
      abortRef.current = controller;

      try {
        const blob = await speakText({ text: clean, voice, signal: controller.signal });
        if (controller.signal.aborted) return;

        const objectUrl = URL.createObjectURL(blob);
        urlRef.current = objectUrl;
        const audio = new Audio(objectUrl);
        audioRef.current = audio;

        audio.onended = () => {
          stop();
        };
        audio.onerror = () => {
          stop();
          fallbackSpeak(clean);
        };

        setIsSpeaking(true);
        await audio.play();
      } catch (err) {
        if (err?.name === 'AbortError') return;
        setError('Usando síntesis local del navegador.');
        fallbackSpeak(clean);
      } finally {
        if (abortRef.current === controller) {
          abortRef.current = null;
        }
      }
    },
    [fallbackSpeak, stop]
  );

  const clearError = useCallback(() => {
    setError('');
  }, []);

  useEffect(() => stop, [stop]);

  return { speak, stop, isSpeaking, error, clearError };
}
