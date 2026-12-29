import { useCallback, useEffect, useRef, useState } from 'react';
import {
  createPlugin,
  createSkill,
  createSource,
  deletePlugin,
  deleteSkill,
  deleteSource,
  listPlugins,
  listSkills,
  listSources,
  querySource,
  updatePlugin,
  updateSkill,
  updateSource,
} from '../../services/alfred-service.js';

const TABS = [
  { id: 'skills', label: 'Skills' },
  { id: 'plugins', label: 'Plugins' },
  { id: 'sources', label: 'Fuentes' },
];

const EMPTY_SKILL = {
  name: '',
  origin: 'Usuario',
  purpose: '',
  when_to_use: '',
  status: 'disponible',
  instructions: '',
};

const EMPTY_PLUGIN = {
  name: '',
  kind: 'mcp',
  endpoint_or_cmd: '',
  description: '',
};

const EMPTY_SOURCE = {
  name: '',
  kind: 'api',
  url: '',
  method: 'GET',
  description: '',
  auth_header: '',
  auth_value: '',
};

export default function SkillsPage() {
  const [tab, setTab] = useState('skills');
  const [skills, setSkills] = useState([]);
  const [plugins, setPlugins] = useState([]);
  const [sources, setSources] = useState([]);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  const [pendingDelete, setPendingDelete] = useState(null); // { type, id, label }

  const [skillForm, setSkillForm] = useState(EMPTY_SKILL);
  const [pluginForm, setPluginForm] = useState(EMPTY_PLUGIN);
  const [sourceForm, setSourceForm] = useState(EMPTY_SOURCE);

  const [queryInputs, setQueryInputs] = useState({});
  const [queryResults, setQueryResults] = useState({});
  const [queryBusyId, setQueryBusyId] = useState('');

  const tabRefs = useRef({});

  const loadAll = useCallback(async () => {
    setLoading(true);
    setError('');
    try {
      const [sk, pl, sr] = await Promise.all([
        listSkills(),
        listPlugins(),
        listSources(),
      ]);
      setSkills(Array.isArray(sk) ? sk : []);
      setPlugins(Array.isArray(pl) ? pl : []);
      setSources(Array.isArray(sr) ? sr : []);
    } catch (err) {
      setError(err?.message || 'No se pudo cargar el catálogo.');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadAll();
  }, [loadAll]);

  const countFor = (tabId) => {
    if (tabId === 'skills') return skills.length;
    if (tabId === 'plugins') return plugins.length;
    return sources.length;
  };

  const handleTabKeyDown = (event, index) => {
    let nextIndex = -1;
    if (event.key === 'ArrowRight') {
      nextIndex = (index + 1) % TABS.length;
    } else if (event.key === 'ArrowLeft') {
      nextIndex = (index - 1 + TABS.length) % TABS.length;
    } else if (event.key === 'Home') {
      nextIndex = 0;
    } else if (event.key === 'End') {
      nextIndex = TABS.length - 1;
    }

    if (nextIndex !== -1) {
      event.preventDefault();
      const target = TABS[nextIndex].id;
      setTab(target);
      setPendingDelete(null);
      tabRefs.current[target]?.focus();
    }
  };

  const handleAddSkill = async (event) => {
    event.preventDefault();
    if (saving) return;
    setSaving(true);
    setError('');
    setNotice('');
    try {
      await createSkill(skillForm);
      setSkillForm(EMPTY_SKILL);
      setNotice('Skill guardada en 60-Skills/Catalogo.md.');
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo crear la skill.');
    } finally {
      setSaving(false);
    }
  };

  const handleToggleSkill = async (skill) => {
    const next = skill.status === 'activa' ? 'pausada' : 'activa';
    try {
      await updateSkill(skill.slug || skill.name, { status: next });
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo actualizar el estado de la skill.');
    }
  };

  const confirmDelete = async () => {
    if (!pendingDelete) return;
    const { type, id, label } = pendingDelete;
    setSaving(true);
    setError('');
    setNotice('');
    try {
      if (type === 'skill') {
        await deleteSkill(id);
        setNotice(`Skill "${label}" eliminada.`);
      } else if (type === 'plugin') {
        await deletePlugin(id);
        setNotice(`Plugin "${label}" eliminado.`);
      } else if (type === 'source') {
        await deleteSource(id);
        setNotice(`Fuente "${label}" eliminada.`);
      }
      setPendingDelete(null);
      await loadAll();
    } catch (err) {
      setError(err?.message || `No se pudo eliminar "${label}".`);
    } finally {
      setSaving(false);
    }
  };

  const handleAddPlugin = async (event) => {
    event.preventDefault();
    if (saving) return;
    setSaving(true);
    setError('');
    setNotice('');
    try {
      await createPlugin(pluginForm);
      setPluginForm(EMPTY_PLUGIN);
      setNotice('Plugin registrado.');
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo crear el plugin.');
    } finally {
      setSaving(false);
    }
  };

  const handleTogglePlugin = async (plugin) => {
    try {
      await updatePlugin(plugin.id, { enabled: !plugin.enabled });
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo actualizar el plugin.');
    }
  };

  const handleAddSource = async (event) => {
    event.preventDefault();
    if (saving) return;
    setSaving(true);
    setError('');
    setNotice('');
    try {
      await createSource(sourceForm);
      setSourceForm(EMPTY_SOURCE);
      setNotice('Fuente conectada.');
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo agregar la fuente.');
    } finally {
      setSaving(false);
    }
  };

  const handleToggleSource = async (source) => {
    try {
      await updateSource(source.id, { enabled: !source.enabled });
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo actualizar la fuente.');
    }
  };

  const handleTestSource = async (source) => {
    setQueryBusyId(source.id);
    setError('');
    try {
      const res = await querySource(source.id, {
        query: queryInputs[source.id] || '',
        allowDisabled: true,
      });
      setQueryResults((prev) => ({ ...prev, [source.id]: res }));
    } catch (err) {
      setError(err?.message || `Error probando ${source.name}.`);
    } finally {
      setQueryBusyId('');
    }
  };

  const renderDeleteControls = (type, id, label) => {
    const isPending = pendingDelete?.type === type && pendingDelete?.id === id;
    if (isPending) {
      return (
        <div className="inline-confirm" role="group" aria-label={`Confirmar eliminación de ${label}`}>
          <span className="inline-confirm-text">¿Eliminar &ldquo;{label}&rdquo;?</span>
          <button
            type="button"
            className="btn btn-compact btn-danger"
            disabled={saving}
            onClick={confirmDelete}
          >
            Confirmar eliminación
          </button>
          <button
            type="button"
            className="btn btn-compact"
            disabled={saving}
            onClick={() => setPendingDelete(null)}
          >
            Cancelar
          </button>
        </div>
      );
    }

    return (
      <button
        type="button"
        className="btn btn-compact btn-danger"
        onClick={() => setPendingDelete({ type, id, label })}
      >
        Eliminar
      </button>
    );
  };

  return (
    <div className="page-frame">
      <header className="page-header">
        <div>
          <h1 className="page-title">Skills y conexiones</h1>
          <p className="page-subtitle">
            Administra <code className="mono">60-Skills/Catalogo.md</code>, plugins MCP/CLI y fuentes externas con pruebas rápidas.
          </p>
        </div>
      </header>

      <div className="tabs-row" role="tablist" aria-label="Categorías">
        {TABS.map((item, idx) => {
          const selected = tab === item.id;
          return (
            <button
              key={item.id}
              ref={(el) => {
                tabRefs.current[item.id] = el;
              }}
              id={`tab-${item.id}`}
              type="button"
              role="tab"
              aria-selected={selected}
              aria-controls={`panel-${item.id}`}
              tabIndex={selected ? 0 : -1}
              className={`tab-btn${selected ? ' active' : ''}`}
              onClick={() => {
                setTab(item.id);
                setPendingDelete(null);
              }}
              onKeyDown={(e) => handleTabKeyDown(e, idx)}
            >
              {item.label} ({countFor(item.id)})
            </button>
          );
        })}
      </div>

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

      {tab === 'skills' && (
        <div id="panel-skills" role="tabpanel" aria-labelledby="tab-skills" style={{ display: 'flex', flexDirection: 'column', gap: 'var(--space-5)' }}>
          <section className="section-block">
            <h2 className="section-title">Agregar skill</h2>
            <form onSubmit={handleAddSkill} className="field">
              <div className="field-grid">
                <div className="field">
                  <label htmlFor="sk-name" className="field-label">Nombre</label>
                  <input id="sk-name" className="input" value={skillForm.name} onChange={(e) => setSkillForm({ ...skillForm, name: e.target.value })} required />
                </div>
                <div className="field">
                  <label htmlFor="sk-origin" className="field-label">Origen</label>
                  <input id="sk-origin" className="input" value={skillForm.origin} onChange={(e) => setSkillForm({ ...skillForm, origin: e.target.value })} />
                </div>
                <div className="field">
                  <label htmlFor="sk-status" className="field-label">Estado</label>
                  <select id="sk-status" className="select" value={skillForm.status} onChange={(e) => setSkillForm({ ...skillForm, status: e.target.value })}>
                    <option value="disponible">disponible</option>
                    <option value="activa">activa</option>
                    <option value="pausada">pausada</option>
                  </select>
                </div>
              </div>
              <div className="field-grid">
                <div className="field">
                  <label htmlFor="sk-purpose" className="field-label">Para qué sirve</label>
                  <input id="sk-purpose" className="input" value={skillForm.purpose} onChange={(e) => setSkillForm({ ...skillForm, purpose: e.target.value })} required />
                </div>
                <div className="field">
                  <label htmlFor="sk-when" className="field-label">Cuándo usarla</label>
                  <input id="sk-when" className="input" value={skillForm.when_to_use} onChange={(e) => setSkillForm({ ...skillForm, when_to_use: e.target.value })} />
                </div>
              </div>
              <div className="field">
                <label htmlFor="sk-instr" className="field-label">Instrucciones opcionales</label>
                <textarea id="sk-instr" className="textarea" value={skillForm.instructions} onChange={(e) => setSkillForm({ ...skillForm, instructions: e.target.value })} />
              </div>
              <div>
                <button type="submit" className="btn btn-primary" disabled={saving}>
                  {saving ? 'Guardando...' : 'Guardar skill'}
                </button>
              </div>
            </form>
          </section>

          <section className="section-block">
            <h2 className="section-title">Catálogo actual</h2>
            {loading ? (
              <p className="section-desc" aria-live="polite">Cargando catálogo...</p>
            ) : skills.length === 0 ? (
              <p className="section-desc">Aún no hay skills registradas.</p>
            ) : (
              <div className="item-list">
                {skills.map((skill) => {
                  const id = skill.slug || skill.name;
                  return (
                    <article key={id} className="item-row">
                      <div className="item-head">
                        <h3 className="item-name">{skill.name}</h3>
                        <span className={`state-tag ${skill.status === 'activa' ? 'ok' : ''}`}>
                          {skill.status}
                        </span>
                      </div>
                      <p className="item-meta">{skill.purpose}</p>
                      <p className="item-meta">Origen: {skill.origin} | Uso: {skill.when_to_use}</p>
                      <div className="item-actions">
                        <button type="button" className="btn btn-compact" onClick={() => handleToggleSkill(skill)}>
                          {skill.status === 'activa' ? 'Pausar' : 'Activar'}
                        </button>
                        {renderDeleteControls('skill', id, skill.name)}
                      </div>
                    </article>
                  );
                })}
              </div>
            )}
          </section>
        </div>
      )}

      {tab === 'plugins' && (
        <div id="panel-plugins" role="tabpanel" aria-labelledby="tab-plugins" style={{ display: 'flex', flexDirection: 'column', gap: 'var(--space-5)' }}>
          <section className="section-block">
            <h2 className="section-title">Registrar plugin</h2>
            <form onSubmit={handleAddPlugin} className="field">
              <div className="field-grid">
                <div className="field">
                  <label htmlFor="pl-name" className="field-label">Nombre</label>
                  <input id="pl-name" className="input" value={pluginForm.name} onChange={(e) => setPluginForm({ ...pluginForm, name: e.target.value })} required />
                </div>
                <div className="field">
                  <label htmlFor="pl-kind" className="field-label">Tipo</label>
                  <select id="pl-kind" className="select" value={pluginForm.kind} onChange={(e) => setPluginForm({ ...pluginForm, kind: e.target.value })}>
                    <option value="mcp">mcp</option>
                    <option value="cli">cli</option>
                    <option value="web">web</option>
                    <option value="other">other</option>
                  </select>
                </div>
              </div>
              <div className="field">
                <label htmlFor="pl-endpoint" className="field-label">Endpoint o comando</label>
                <input id="pl-endpoint" className="input mono" value={pluginForm.endpoint_or_cmd} onChange={(e) => setPluginForm({ ...pluginForm, endpoint_or_cmd: e.target.value })} />
              </div>
              <div className="field">
                <label htmlFor="pl-desc" className="field-label">Descripción</label>
                <input id="pl-desc" className="input" value={pluginForm.description} onChange={(e) => setPluginForm({ ...pluginForm, description: e.target.value })} />
              </div>
              <div>
                <button type="submit" className="btn btn-primary" disabled={saving}>
                  {saving ? 'Guardando...' : 'Guardar plugin'}
                </button>
              </div>
            </form>
          </section>

          <section className="section-block">
            <h2 className="section-title">Plugins registrados</h2>
            {loading ? (
              <p className="section-desc" aria-live="polite">Cargando plugins...</p>
            ) : plugins.length === 0 ? (
              <p className="section-desc">No hay plugins registrados.</p>
            ) : (
              <div className="item-list">
                {plugins.map((plugin) => (
                  <article key={plugin.id} className="item-row">
                    <div className="item-head">
                      <h3 className="item-name">{plugin.name}</h3>
                      <span className={`state-tag ${plugin.enabled ? 'ok' : ''}`}>
                        {plugin.kind} ({plugin.enabled ? 'habilitado' : 'deshabilitado'})
                      </span>
                    </div>
                    {plugin.description && <p className="item-meta">{plugin.description}</p>}
                    {plugin.endpoint_or_cmd && <p className="item-meta mono">{plugin.endpoint_or_cmd}</p>}
                    <div className="item-actions">
                      <button type="button" className="btn btn-compact" onClick={() => handleTogglePlugin(plugin)}>
                        {plugin.enabled ? 'Deshabilitar' : 'Habilitar'}
                      </button>
                      {renderDeleteControls('plugin', plugin.id, plugin.name)}
                    </div>
                  </article>
                ))}
              </div>
            )}
          </section>
        </div>
      )}

      {tab === 'sources' && (
        <div id="panel-sources" role="tabpanel" aria-labelledby="tab-sources" style={{ display: 'flex', flexDirection: 'column', gap: 'var(--space-5)' }}>
          <section className="section-block">
            <h2 className="section-title">Agregar fuente o API</h2>
            <form onSubmit={handleAddSource} className="field">
              <div className="field-grid">
                <div className="field">
                  <label htmlFor="sr-name" className="field-label">Nombre</label>
                  <input id="sr-name" className="input" value={sourceForm.name} onChange={(e) => setSourceForm({ ...sourceForm, name: e.target.value })} required />
                </div>
                <div className="field">
                  <label htmlFor="sr-kind" className="field-label">Tipo</label>
                  <select id="sr-kind" className="select" value={sourceForm.kind} onChange={(e) => setSourceForm({ ...sourceForm, kind: e.target.value })}>
                    <option value="api">api</option>
                    <option value="local_dir">local_dir</option>
                  </select>
                </div>
                {sourceForm.kind === 'api' && (
                  <div className="field">
                    <label htmlFor="sr-method" className="field-label">Método</label>
                    <select id="sr-method" className="select" value={sourceForm.method} onChange={(e) => setSourceForm({ ...sourceForm, method: e.target.value })}>
                      <option value="GET">GET</option>
                      <option value="POST">POST</option>
                    </select>
                  </div>
                )}
              </div>
              <div className="field">
                <label htmlFor="sr-url" className="field-label">
                  {sourceForm.kind === 'api' ? 'URL pública' : 'Ruta de carpeta local'}
                </label>
                <input id="sr-url" className="input mono" value={sourceForm.url} onChange={(e) => setSourceForm({ ...sourceForm, url: e.target.value })} placeholder={sourceForm.kind === 'api' ? 'https://api.ejemplo.com/buscar?q={query}' : '/home/panterita/documentos'} required />
              </div>
              <div className="field">
                <label htmlFor="sr-desc" className="field-label">Descripción</label>
                <input id="sr-desc" className="input" value={sourceForm.description} onChange={(e) => setSourceForm({ ...sourceForm, description: e.target.value })} />
              </div>
              {sourceForm.kind === 'api' && (
                <div className="field-grid">
                  <div className="field">
                    <label htmlFor="sr-ah" className="field-label">Header de autenticación (opcional)</label>
                    <input id="sr-ah" className="input mono" value={sourceForm.auth_header} onChange={(e) => setSourceForm({ ...sourceForm, auth_header: e.target.value })} placeholder="Authorization" />
                  </div>
                  <div className="field">
                    <label htmlFor="sr-av" className="field-label">Valor de autenticación (opcional)</label>
                    <input id="sr-av" type="password" className="input mono" value={sourceForm.auth_value} onChange={(e) => setSourceForm({ ...sourceForm, auth_value: e.target.value })} placeholder="Bearer ..." />
                  </div>
                </div>
              )}
              <div>
                <button type="submit" className="btn btn-primary" disabled={saving}>
                  {saving ? 'Guardando...' : 'Guardar fuente'}
                </button>
              </div>
            </form>
          </section>

          <section className="section-block">
            <h2 className="section-title">Fuentes conectadas</h2>
            {loading ? (
              <p className="section-desc" aria-live="polite">Cargando fuentes...</p>
            ) : sources.length === 0 ? (
              <p className="section-desc">No hay fuentes conectadas.</p>
            ) : (
              <div className="item-list">
                {sources.map((src) => {
                  const res = queryResults[src.id];
                  return (
                    <article key={src.id} className="item-row">
                      <div className="item-head">
                        <h3 className="item-name">{src.name}</h3>
                        <span className={`state-tag ${src.enabled ? 'ok' : ''}`}>
                          {src.kind} ({src.enabled ? 'habilitada' : 'deshabilitada'})
                        </span>
                      </div>
                      <p className="item-meta mono">{src.method} {src.url}</p>
                      {src.description && <p className="item-meta">{src.description}</p>}
                      {src.has_auth && (
                        <p className="item-meta mono">Auth: {src.auth_header} ({src.auth_preview})</p>
                      )}
                      <div className="item-actions">
                        <button type="button" className="btn btn-compact" onClick={() => handleToggleSource(src)}>
                          {src.enabled ? 'Deshabilitar' : 'Habilitar'}
                        </button>
                        {renderDeleteControls('source', src.id, src.name)}
                      </div>

                      <div className="query-box">
                        <div className="key-input-group">
                          <label htmlFor={`q-${src.id}`} className="sr-only">
                            Consulta de prueba para {src.name}
                          </label>
                          <input
                            id={`q-${src.id}`}
                            className="input"
                            placeholder="Texto de prueba..."
                            value={queryInputs[src.id] || ''}
                            onChange={(e) =>
                              setQueryInputs((prev) => ({ ...prev, [src.id]: e.target.value }))
                            }
                          />
                          <button
                            type="button"
                            className="btn"
                            disabled={queryBusyId === src.id}
                            onClick={() => handleTestSource(src)}
                          >
                            {queryBusyId === src.id ? 'Probando...' : 'Probar fuente'}
                          </button>
                        </div>
                        {res && (
                          <>
                            <p className={`state-tag ${res.ok ? 'ok' : 'err'}`}>
                              HTTP {res.status_code} en {res.ms} ms
                            </p>
                            <pre className="query-output">{res.data}</pre>
                          </>
                        )}
                      </div>
                    </article>
                  );
                })}
              </div>
            )}
          </section>
        </div>
      )}
    </div>
  );
}
