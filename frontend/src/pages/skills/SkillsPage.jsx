import { useCallback, useEffect, useState } from 'react';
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
} from '../../services/alfredApi.js';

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
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  const [skillForm, setSkillForm] = useState(EMPTY_SKILL);
  const [pluginForm, setPluginForm] = useState(EMPTY_PLUGIN);
  const [sourceForm, setSourceForm] = useState(EMPTY_SOURCE);

  const [queryInputs, setQueryInputs] = useState({});
  const [queryResults, setQueryResults] = useState({});
  const [queryBusyId, setQueryBusyId] = useState('');

  const loadAll = useCallback(async () => {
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
    }
  }, []);

  useEffect(() => {
    loadAll();
  }, [loadAll]);

  const handleAddSkill = async (event) => {
    event.preventDefault();
    setError('');
    setNotice('');
    try {
      await createSkill(skillForm);
      setSkillForm(EMPTY_SKILL);
      setNotice('Skill guardada en 60-Skills/Catalogo.md.');
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo crear la skill.');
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

  const handleDeleteSkill = async (skill) => {
    try {
      await deleteSkill(skill.slug || skill.name);
      setNotice(`Skill "${skill.name}" eliminada.`);
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo eliminar la skill.');
    }
  };

  const handleAddPlugin = async (event) => {
    event.preventDefault();
    setError('');
    setNotice('');
    try {
      await createPlugin(pluginForm);
      setPluginForm(EMPTY_PLUGIN);
      setNotice('Plugin registrado.');
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo crear el plugin.');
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

  const handleDeletePlugin = async (plugin) => {
    try {
      await deletePlugin(plugin.id);
      setNotice(`Plugin "${plugin.name}" eliminado.`);
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo eliminar el plugin.');
    }
  };

  const handleAddSource = async (event) => {
    event.preventDefault();
    setError('');
    setNotice('');
    try {
      await createSource(sourceForm);
      setSourceForm(EMPTY_SOURCE);
      setNotice('Fuente conectada.');
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo agregar la fuente.');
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

  const handleDeleteSource = async (source) => {
    try {
      await deleteSource(source.id);
      setNotice(`Fuente "${source.name}" eliminada.`);
      await loadAll();
    } catch (err) {
      setError(err?.message || 'No se pudo eliminar la fuente.');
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
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'skills'}
          className={`tab-btn${tab === 'skills' ? ' active' : ''}`}
          onClick={() => setTab('skills')}
        >
          Skills ({skills.length})
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'plugins'}
          className={`tab-btn${tab === 'plugins' ? ' active' : ''}`}
          onClick={() => setTab('plugins')}
        >
          Plugins ({plugins.length})
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'sources'}
          className={`tab-btn${tab === 'sources' ? ' active' : ''}`}
          onClick={() => setTab('sources')}
        >
          Fuentes ({sources.length})
        </button>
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
        <>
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
                <button type="submit" className="btn btn-primary">Guardar skill</button>
              </div>
            </form>
          </section>

          <section className="section-block">
            <h2 className="section-title">Catálogo actual</h2>
            {skills.length === 0 ? (
              <p className="section-desc">Aún no hay skills registradas.</p>
            ) : (
              <div className="item-list">
                {skills.map((skill) => (
                  <article key={skill.slug || skill.name} className="item-row">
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
                      <button type="button" className="btn btn-compact btn-danger" onClick={() => handleDeleteSkill(skill)}>
                        Eliminar
                      </button>
                    </div>
                  </article>
                ))}
              </div>
            )}
          </section>
        </>
      )}

      {tab === 'plugins' && (
        <>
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
                <button type="submit" className="btn btn-primary">Guardar plugin</button>
              </div>
            </form>
          </section>

          <section className="section-block">
            <h2 className="section-title">Plugins registrados</h2>
            {plugins.length === 0 ? (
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
                      <button type="button" className="btn btn-compact btn-danger" onClick={() => handleDeletePlugin(plugin)}>
                        Eliminar
                      </button>
                    </div>
                  </article>
                ))}
              </div>
            )}
          </section>
        </>
      )}

      {tab === 'sources' && (
        <>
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
                <button type="submit" className="btn btn-primary">Guardar fuente</button>
              </div>
            </form>
          </section>

          <section className="section-block">
            <h2 className="section-title">Fuentes conectadas</h2>
            {sources.length === 0 ? (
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
                        <button type="button" className="btn btn-compact btn-danger" onClick={() => handleDeleteSource(src)}>
                          Eliminar
                        </button>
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
        </>
      )}
    </div>
  );
}
