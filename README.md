# Alfred

Asistente personal de voz bilingüe (**Español / Inglés**) construido de forma nativa en **Rust** con interfaz Web/PWA en **React 19 + Vite 8**, escenario interactivo **3D (Three.js)**, memoria persistente en bóveda Markdown (compatible con Obsidian) y nodo móvil dedicado (`alfred-edge`) para Android sobre **Tailscale**.

---

## Características principales

- **Voz 100 % local y offline (STT + TTS en ONNX Runtime)**:
  - **Reconocimiento de voz (STT)**: `transcribe-rs` con **Parakeet V3 int8** multilingüe (ES/EN) + **Silero VAD** y decodificación de audio multi-formato (`symphonia` + `symphonia-opus`).
  - **Síntesis de voz (TTS)**: **Piper VITS ONNX** de baja latencia (`< 300 ms`, voces `es_MX-ald-medium` y `en_GB-alan-medium` con precalentamiento y streaming por oración) y **Kokoro-82M int8 ONNX** (`em_alex` / `bm_george`), con fonemización vía `espeak-ng` y caché WAV SHA-256.
- **Interfaz PWA + Escenario Estudio 3D**:
  - Frontend ligero en **JavaScript puro (`.jsx`)** y **CSS puro** compilado con **Vite 8 (Rolldown + Oxc)**.
  - Avatar 3D (`alfred.glb`) renderizado con `three` puro y sincronizado en tiempo real con la frecuencia de la voz (`Web Audio API` / `AnalyserNode`), acompañado de **Bottom Sheet** adaptable para escritorio y móvil.
- **Router LLM nativo con *failover*** (`alfred-core`):
  - Cliente streaming SSE compatible con la API de OpenAI y conmutación automática ante errores o límites de cuota entre **OpenRouter**, **Groq**, **Gemini**, **OpenAI** y **Ollama** local.
- **Memoria por grafo y defensa en profundidad**:
  - **`VaultService` + `VaultGuard`**: navegación por `[[wikilinks]]` sobre bóveda Markdown respetando permisos mixtos (escritura libre en bitácoras/pendientes y bloqueo con propuesta previa en notas protegidas).
  - **`SafetyGuard`**: redacción automática de claves API, tokens, tarjetas y códigos OTP antes de enviar contexto al LLM, además de protección anti-SSRF.
  - **`ConfirmationGate`**: confirmación explícita `"Sí / Cancelar"` con expiración (TTL 120 s) fuera del control del modelo antes de ejecutar comandos, acciones de sistema o envíos de correo.
  - **`TailscaleAuth`**: autenticación en tiempo constante mediante `X-Alfred-Token` y validación de cabeceras de proxy.
- **Controladores deterministas de escritorio y conectores**:
  - Controladores separados por dominio (`ComputerController`, `BrowserController`, `TerminalController`) para Linux X11.
  - **Modo Pantalla (`SkydiveSession`)**: captura X11 (`x11rb`) + inspección de accesibilidad AT-SPI (`zbus`) con bloqueo *fail-closed* ante campos de contraseña y freno físico inmediato (`Esc` o movimiento de ratón `> 40 px`).
  - Investigación web con extracción limpia a Markdown, clima vía **Open-Meteo** (sin API key) y conectores opcionales para **Gmail** (`tokio-rustls` IMAP + `lettre` SMTP) y **Calendario** (`.ics` RFC 5545).
- **Nodo móvil `alfred-edge` (`aarch64-unknown-linux-musl`)**:
  - Demonio estático en Rust para Android (Magisk), conectado por túnel WebSocket saliente sobre Tailscale, emparejamiento por código QR y modo centinela autónomo con cola offline en SQLite.

---

## Estructura del repositorio

```text
alfred/
├── Cargo.toml                  # Workspace Cargo (alfred-core, alfred-server, alfred-edge)
├── crates/
│   ├── alfred-core/            # Tipos compartidos, SecretStore (0600), SafetyGuard y LlmRouter
│   └── alfred-edge/            # Demonio estático Android (aarch64-musl), telemetría y cola SQLite
├── backend/                    # Crate `alfred-server` (Axum, Tokio, STT/TTS ONNX, bóveda, NOCA/Skydive)
│   ├── .env.example            # Plantilla de variables de entorno
│   ├── src/                    # Controladores HTTP/WS, servicios y guardas de seguridad
│   └── tests/                  # Suite de integración del servidor
├── frontend/                   # PWA en React 19 + Vite 8 (JS .jsx + CSS puro + Three.js)
│   ├── public/                 # Activos estáticos, manifiesto PWA y modelo 3D (`alfred.glb`)
│   └── src/                    # Jerarquía: components → pages → routes → App → main
├── deploy/magisk/              # Script de arranque `alfred-edge.sh` para `/data/adb/service.d/`
├── tools/blender/              # Scripts de construcción del modelo 3D
├── LICENSE                     # Apache License 2.0
└── NOTICE                      # Avisos de atribución requeridos
```

---

## Requisitos

- **Sistema operativo (servidor)**: Linux `x86_64` (sesión X11 para funciones de escritorio/AT-SPI; `libespeak-ng1` instalado para fonemización TTS).
- **Rust**: `1.85+` (`cargo` y `rustc`). Para compilar el nodo móvil: target `aarch64-unknown-linux-musl`.
- **Node.js**: `v20+` / `v24+` con `npm`.
- **Modelos locales de voz** (ubicados bajo `~/.config/alfred/models/` o descargados según configuración local):
  - STT: Parakeet V3 int8 + Silero VAD.
  - TTS: Piper VITS (`es_MX-ald-medium`, `en_GB-alan-medium`) y/o Kokoro-82M int8 ONNX.

---

## Configuración y puesta en marcha

### 1. Configurar variables de entorno

Copia la plantilla en `backend/.env` y asigna permisos restringidos (`0600`):

```bash
cp backend/.env.example backend/.env
chmod 600 backend/.env
```

Edita `backend/.env` definiendo la ruta de tu bóveda Markdown (`ALFRED_VAULT_PATH`) y al menos una clave de proveedor LLM (por ejemplo `OPENROUTER_API_KEY`, `GROQ_API_KEY`, `GEMINI_API_KEY`, `OPENAI_API_KEY` u `OLLAMA_BASE_URL`). Las integraciones de Gmail y Calendar son opcionales.

### 2. Compilar el frontend (PWA)

```bash
cd frontend
npm install
npm run build
```

Copia o apunta `ALFRED_STATIC_DIR` hacia los estáticos generados (`backend/static` o `frontend/dist`).

### 3. Compilar y ejecutar el servidor

Desde la raíz del proyecto:

```bash
cargo run -p alfred-server --release
```

Por defecto el servidor escucha en `http://127.0.0.1:8787`.

### 4. Compilar el nodo móvil `alfred-edge` (opcional)

```bash
cargo build -p alfred-edge --release --target aarch64-unknown-linux-musl
```

---

## Pruebas

```bash
# Suite completa en Rust (alfred-core, alfred-server y alfred-edge)
cargo test --workspace

# Linter estricto de Rust
cargo clippy --workspace --all-targets -- -D warnings

# Tests unitarios y de interfaz del frontend (Vitest + Testing Library)
cd frontend && npm test
```

---

## Licencia y atribuciones

Distribuido bajo la licencia **Apache License 2.0**. Consulta los archivos [LICENSE](./LICENSE) y [NOTICE](./NOTICE) para ver el texto completo de la licencia y las atribuciones correspondientes a **OpenJarvis** y **OpenUltron**.
