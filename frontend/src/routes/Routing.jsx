import { Navigate, Route, Routes } from 'react-router';
import AppShell from '../components/layout/AppShell.jsx';
import BrainPage from '../pages/brain/BrainPage.jsx';
import ChatPage from '../pages/chat/ChatPage.jsx';
import SettingsPage from '../pages/settings/SettingsPage.jsx';
import SkillsPage from '../pages/skills/SkillsPage.jsx';

export default function Routing() {
  return (
    <AppShell>
      <Routes>
        <Route path="/" element={<ChatPage />} />
        <Route path="/cerebro" element={<BrainPage />} />
        <Route path="/skills" element={<SkillsPage />} />
        <Route path="/ajustes" element={<SettingsPage />} />
        <Route path="*" element={<Navigate to="/" replace />} />
      </Routes>
    </AppShell>
  );
}
