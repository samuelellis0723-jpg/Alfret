export function resolveStageState({
  pendingConfirm,
  isSpeaking,
  streaming,
  toolStatus,
  vadStatus,
} = {}) {
  if (pendingConfirm) return 'confirm';
  if (isSpeaking) return 'speaking';
  if (streaming || Boolean(String(toolStatus || '').trim())) return 'thinking';
  if (vadStatus === 'listening' || vadStatus === 'speaking' || vadStatus === 'transcribing') {
    return 'listening';
  }
  return 'idle';
}
