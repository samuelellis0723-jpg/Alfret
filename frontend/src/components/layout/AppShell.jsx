import { NavLink } from 'react-router';
import alfredMark from '../../assets/images/alfred-mark.svg';
import { useAlfred } from '../../context/AlfredContext.jsx';
import { BrainIcon, ChatIcon, SettingsIcon, SkillsIcon } from '../ui/Icons.jsx';

const NAV_ITEMS = [
  { to: '/', label: 'Chat', icon: ChatIcon, end: true },
  { to: '/cerebro', label: 'Cerebro', icon: BrainIcon },
  { to: '/skills', label: 'Skills', icon: SkillsIcon },
  { to: '/ajustes', label: 'Ajustes', icon: SettingsIcon },
];

export default function AppShell({ children }) {
  const { health, healthError, voiceStatus } = useAlfred();

  const serverOnline = Boolean(health?.status === 'ok' && !healthError);
  const serverLabel = serverOnline ? 'En línea' : 'Sin conexión';
  const serverTone = serverOnline ? 'ok' : 'err';

  const sttReady = Boolean(voiceStatus?.stt?.parakeet_installed);
  const voiceLabel = !voiceStatus
    ? 'Consultando'
    : sttReady
      ? 'Parakeet listo'
      : 'Sin modelo STT';
  const voiceTone = !voiceStatus ? '' : sttReady ? 'ok' : 'warn';

  return (
    <div className="app-shell">
      <a className="skip-link" href="#main-content">
        Saltar al contenido
      </a>
      <header className="mobile-topbar">
        <div className="brand-row">
          <img src={alfredMark} alt="" className="brand-mark" width="28" height="28" />
          <span className="brand-name">Alfred</span>
        </div>
        <div className="mobile-status-compact" aria-live="polite">
          <span className={`status-dot ${serverTone}`} aria-hidden="true" />
          <span>{serverLabel}</span>
        </div>
      </header>

      <aside className="app-sidebar" aria-label="Navegación principal">
        <div className="brand-row">
          <img src={alfredMark} alt="" className="brand-mark" width="32" height="32" />
          <span className="brand-name">Alfred</span>
        </div>

        <nav className="side-nav" aria-label="Secciones principales">
          {NAV_ITEMS.map(({ to, label, icon: Icon, end }) => (
            <NavLink
              key={to}
              to={to}
              end={end}
              className={({ isActive }) => `nav-link${isActive ? ' active' : ''}`}
            >
              <Icon size={18} />
              <span>{label}</span>
            </NavLink>
          ))}
        </nav>

        <div className="sidebar-status" aria-live="polite">
          <div className="status-line">
            <span className="status-label">Servidor</span>
            <span className="status-value">
              <span className={`status-dot ${serverTone}`} aria-hidden="true" />
              {serverLabel}
            </span>
          </div>
          <div className="status-line">
            <span className="status-label">Voz</span>
            <span className="status-value">
              <span className={`status-dot ${voiceTone}`} aria-hidden="true" />
              {voiceLabel}
            </span>
          </div>
          {health?.vault_exists && (
            <div className="status-line">
              <span className="status-label">Bóveda</span>
              <span className="status-value">{health.vault_note_count} notas</span>
            </div>
          )}
        </div>
      </aside>

      <main id="main-content" className="app-main" tabIndex={-1}>
        {children}
      </main>

      <nav className="mobile-bottomnav" aria-label="Navegación móvil">
        {NAV_ITEMS.map(({ to, label, icon: Icon, end }) => (
          <NavLink
            key={to}
            to={to}
            end={end}
            className={({ isActive }) => `mobile-nav-link${isActive ? ' active' : ''}`}
          >
            <Icon size={19} />
            <span>{label}</span>
          </NavLink>
        ))}
      </nav>
    </div>
  );
}
