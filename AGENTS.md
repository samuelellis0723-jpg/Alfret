# AGENTS — Contrato del proyecto Alfred

Este repositorio implementa **Alfred** en `/home/panterita/Alfred/alfred` (Fase 1: backend Rust por capas, voz Handy/Edge, bóveda y PWA).

## Estructura del proyecto
- `frontend/` — PWA en React 19 + Vite 8 (Rolldown/Oxc) + `.jsx` + CSS puro (`src/assets/styles/`, `src/components/`, `src/pages/`, `src/routes/`, `src/services/{api-client.js,alfred-service.js}`, `src/context/`, `src/hooks/`), compilada hacia `backend/static/`.
- `backend/` — Servidor HTTP/SSE en Rust (`alfred-server`) organizado por capas (`src/config/`, `src/routes/`, `src/controllers/`, `src/services/`, `src/models/`, `src/middlewares/`, `src/app.rs`, `src/main.rs`, `.env.example`).
- `crates/alfred-core/` — Núcleo compartido (`SecretStore`, `SafetyGuard`, `LlmRouter`, tipos).
- `crates/alfred-edge/` — Miembro del workspace reservado para el demonio del Moto G31 (Fase 3).

## Memoria y reglas maestras
- Contrato universal multi-agente: [AGENTS.md](file:///home/panterita/cerebro-Alfred/AGENTS.md)
- Identidad y estilo de Alfred: [SOUL.md](file:///home/panterita/cerebro-Alfred/SOUL.md)
- Documentación del proyecto en la bóveda:
  - [Resumen.md](file:///home/panterita/cerebro-Alfred/20-Proyectos/Alfred/Resumen.md)
  - [Decisiones.md](file:///home/panterita/cerebro-Alfred/20-Proyectos/Alfred/Decisiones.md)
  - [Pendientes.md](file:///home/panterita/cerebro-Alfred/20-Proyectos/Alfred/Pendientes.md)
  - [Diseño de arquitectura](file:///home/panterita/cerebro-Alfred/20-Proyectos/Alfred/2026-12-28-diseno-alfred-rust.md)
  - [Plan de construcción](file:///home/panterita/cerebro-Alfred/20-Proyectos/Alfred/2026-12-28-plan-construccion-alfred.md)

## Reglas operativas obligatorias
- **Permisos mixtos de `cerebro-Alfred`**: escritura libre en `40-Sesiones/`, `Pendientes.md`, `50-Agenda/Recordatorios.md`, `Registro.md`, `00-Capturas/` y notas nuevas; aprobación previa obligatoria para `10-Usuario/`, `Decisiones.md` existentes y borrados.
- **Cero secretos en el repo o bóveda**: credenciales únicamente en `backend/.env` (permisos `0600`, ignorado por `.gitignore`).
- **Cumplimiento Apache 2.0**: conservar intactos `LICENSE` y `NOTICE` originales en la raíz del repositorio.
- **Stack estricto**: backend 100% Rust (`alfred-core`, `alfred-server`, `alfred-edge`) y frontend 100% React 19 + Vite 8 (Rolldown/Oxc) + JavaScript puro (`.jsx`) + CSS puro, sin Python, TypeScript, Tailwind, OmniRoute, Telegram, PostHog ni Tauri.
- **Respaldo legacy**: `/home/panterita/Alfred/OpenUltron-main 27-12-26` es estrictamente de solo lectura.
