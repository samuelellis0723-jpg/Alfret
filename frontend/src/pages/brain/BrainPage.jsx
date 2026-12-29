import { useCallback, useEffect, useRef, useState } from 'react';
import ConfirmCard from '../../components/ui/ConfirmCard.jsx';
import {
  confirmAction,
  getBrain,
  readBrainNote,
  writeBrainNote,
} from '../../services/alfredApi.js';

function parseFrontmatter(markdown = '') {
  const match = markdown.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/);
  if (!match) {
    return { entries: [], body: markdown };
  }
  const entries = match[1]
    .split(/\r?\n/)
    .map((line) => {
      const idx = line.indexOf(':');
      if (idx === -1) return null;
      return {
        key: line.slice(0, idx).trim(),
        value: line.slice(idx + 1).trim(),
      };
    })
    .filter(Boolean);
  return { entries, body: match[2].trimStart() };
}

function defaultCapturePath() {
  const today = new Date().toISOString().slice(0, 10);
  return `00-Capturas/${today}-captura.md`;
}

export default function BrainPage() {
  const [folders, setFolders] = useState([]);
  const [vaultStatus, setVaultStatus] = useState(null);
  const [selectedPath, setSelectedPath] = useState('');
  const [noteContent, setNoteContent] = useState('');
  const [loadingNote, setLoadingNote] = useState(false);
  const [loading, setLoading] = useState(true);
  const noteReqRef = useRef(0);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  const [capturePath, setCapturePath] = useState(defaultCapturePath);
  const [captureBody, setCaptureBody] = useState('');
  const [saving, setSaving] = useState(false);

  const [pendingApproval, setPendingApproval] = useState(null);
  const [confirmBusy, setConfirmBusy] = useState(false);

  const loadTree = useCallback(async () => {
    setLoading(true);
    setError('');
    try {
      const data = await getBrain();
      setVaultStatus(data?.status || null);
      setFolders(Array.isArray(data?.folders) ? data.folders : []);
    } catch (err) {
      setError(err?.message || 'No se pudo cargar el árbol de la bóveda.');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadTree();
  }, [loadTree]);

  const openNote = async (path) => {
    const reqId = ++noteReqRef.current;
    setSelectedPath(path);
    setNoteContent('');
    setLoadingNote(true);
    setError('');
    try {
      const note = await readBrainNote(path);
      if (noteReqRef.current === reqId) {
        setNoteContent(note?.content || '');
      }
    } catch (err) {
      if (noteReqRef.current === reqId) {
        setNoteContent('');
        setError(err?.message || `No se pudo leer ${path}.`);
      }
    } finally {
      if (noteReqRef.current === reqId) {
        setLoadingNote(false);
      }
    }
  };

  const handleCaptureSubmit = async (event) => {
    event.preventDefault();
    const target = capturePath.trim();
    const raw = captureBody.trim();
    if (!target || !raw) return;

    setSaving(true);
    setError('');
    setNotice('');
    setPendingApproval(null);

    const today = new Date().toISOString().slice(0, 10);
    const content = raw.startsWith('---')
      ? raw
      : `---\ntipo: captura\nestado: pendiente\nactualizado: ${today}\n---\n\n${raw}\n`;

    try {
      const { status, data } = await writeBrainNote({
        path: target,
        content,
        conversationId: 'default',
      });

      if (status === 202 && data?.status === 'requires_approval') {
        setPendingApproval({
          id: data.action_id,
          conversation_id: data.conversation_id || 'default',
          path: data.path,
          reason: data.reason,
          description: `Guardar cambios en la ruta protegida ${data.path}.`,
        });
      } else {
        setNotice(`Nota guardada en ${data?.path || target}.`);
        setCaptureBody('');
        await loadTree();
        if (data?.path) {
          openNote(data.path);
        }
      }
    } catch (err) {
      setError(err?.message || 'No se pudo guardar la nota.');
    } finally {
      setSaving(false);
    }
  };

  const handleApprovalDecision = async (action, approved) => {
    setConfirmBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await confirmAction(action.conversation_id || 'default', {
        approved,
        actionId: action.id,
      });
      setPendingApproval(null);
      if (approved && res?.status === 'approved') {
        setNotice(res.message || `Nota ${action.path} actualizada.`);
        setCaptureBody('');
        await loadTree();
        openNote(action.path);
      } else if (res?.status === 'cancelled') {
        setNotice('Operación cancelada. No se modificó la bóveda.');
      } else if (res?.status === 'expired') {
        setError('La confirmación expiró. Vuelve a enviar el guardado.');
      }
    } catch (err) {
      setError(err?.message || 'No se pudo resolver la confirmación.');
    } finally {
      setConfirmBusy(false);
    }
  };

  const parsed = parseFrontmatter(noteContent);

  return (
    <div className="page-frame">
      <header className="page-header">
        <div>
          <h1 className="page-title">Cerebro</h1>
          <p className="page-subtitle">
            Explorador de la bóveda{' '}
            <code className="mono">{vaultStatus?.path || 'cerebro-Alfred'}</code>
            {vaultStatus?.exists ? ` (${vaultStatus.note_count} notas)` : ''}.
          </p>
        </div>
        <button type="button" className="btn" onClick={loadTree} disabled={loading}>
          Actualizar árbol
        </button>
      </header>

      {error && (
        <div className="banner banner-err" role="alert">
          <span>{error}</span>
        </div>
      )}

      {notice && (
        <div className="banner banner-ok" role="status">
          <span>{notice}</span>
        </div>
      )}

      {pendingApproval && (
        <ConfirmCard
          action={pendingApproval}
          busy={confirmBusy}
          ttlSeconds={120}
          onConfirm={(action) => handleApprovalDecision(action, true)}
          onCancel={(action) => handleApprovalDecision(action, false)}
        />
      )}

      <div className="brain-layout">
        <aside className="vault-tree" aria-label="Carpetas de la bóveda">
          {loading ? (
            <p className="section-desc">Cargando notas...</p>
          ) : folders.length === 0 ? (
            <p className="section-desc">No hay notas disponibles en la bóveda.</p>
          ) : (
            folders.map((group) => (
              <div key={group.folder}>
                <h2 className="vault-folder-title">{group.folder}</h2>
                <ul className="vault-note-list">
                  {group.notes.map((note) => (
                    <li key={note.path}>
                      <button
                        type="button"
                        className={`vault-note-btn${selectedPath === note.path ? ' active' : ''}`}
                        onClick={() => openNote(note.path)}
                      >
                        {note.name}
                      </button>
                    </li>
                  ))}
                </ul>
              </div>
            ))
          )}
        </aside>

        <div className="brain-main">
          <section className="section-block" aria-labelledby="capture-heading">
            <h2 id="capture-heading" className="section-title">
              Captura rápida
            </h2>
            <form onSubmit={handleCaptureSubmit} className="field">
              <div className="field">
                <label htmlFor="capture-path" className="field-label">
                  Ruta relativa
                </label>
                <input
                  id="capture-path"
                  type="text"
                  className="input mono"
                  value={capturePath}
                  onChange={(e) => setCapturePath(e.target.value)}
                  required
                />
                <span className="field-hint">
                  Escritura directa en <code className="mono">00-Capturas/</code>; rutas protegidas solicitan confirmación.
                </span>
              </div>

              <div className="field">
                <label htmlFor="capture-content" className="field-label">
                  Contenido en Markdown
                </label>
                <textarea
                  id="capture-content"
                  className="textarea"
                  value={captureBody}
                  onChange={(e) => setCaptureBody(e.target.value)}
                  placeholder="Anota una idea, pendiente o enlace..."
                  required
                />
              </div>

              <div>
                <button type="submit" className="btn btn-primary" disabled={saving}>
                  {saving ? 'Guardando...' : 'Guardar nota'}
                </button>
              </div>
            </form>
          </section>

          <section className="section-block" aria-labelledby="viewer-heading">
            <h2 id="viewer-heading" className="section-title">
              {selectedPath ? (
                <code className="mono">{selectedPath}</code>
              ) : (
                'Visor de notas'
              )}
            </h2>

            {!selectedPath ? (
              <p className="section-desc">
                Selecciona una nota del árbol izquierdo para leer su contenido y metadatos.
              </p>
            ) : loadingNote ? (
              <p className="section-desc" aria-live="polite">
                Cargando nota...
              </p>
            ) : (
              <>
                {parsed.entries.length > 0 && (
                  <table className="frontmatter-table" aria-label="Metadatos YAML">
                    <tbody>
                      {parsed.entries.map((row) => (
                        <tr key={row.key}>
                          <th>{row.key}</th>
                          <td>{row.value}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}
                <pre className="note-pre">{parsed.body || noteContent}</pre>
              </>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}
