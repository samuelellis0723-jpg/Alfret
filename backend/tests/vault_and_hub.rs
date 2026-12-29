use std::fs;
use std::os::unix::fs::PermissionsExt;

use alfred_server::config::ServerConfig;
use alfred_server::services::vault::guard::{VaultGuard, WriteOutcome};
use alfred_server::services::vault::hub::{
    ApiHub, PluginCreate, PluginKind, SkillPatch, SkillUpsert, SourceCreate, SourceKind,
};
use alfred_server::services::vault::{VaultError, VaultService};
use tempfile::TempDir;

fn setup_test_vault() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::write(root.join("SOUL.md"), "# SOUL\nSoy Alfred, asistente directo.").unwrap();
    fs::write(
        root.join("Inicio.md"),
        "---\ntipo: indice\nestado: activo\nactualizado: 2026-12-28\n---\n# Inicio\n- [[20-Proyectos/SEM/Resumen]]\n",
    )
    .unwrap();
    fs::write(
        root.join("AGENTS.md"),
        "# AGENTS\nContrato de bóveda.",
    )
    .unwrap();
    fs::write(root.join("Registro.md"), "# Registro\n").unwrap();

    fs::create_dir_all(root.join("10-Usuario")).unwrap();
    fs::write(
        root.join("10-Usuario/Perfil.md"),
        "---\ntipo: perfil\nestado: parcial\nactualizado: 2026-12-28\n---\nPendiente de entrevista inicial.\n",
    )
    .unwrap();
    fs::write(
        root.join("10-Usuario/Metas.md"),
        "---\ntipo: metas\nestado: activo\nactualizado: 2026-12-28\n---\n- Lanzar Alfred.\n",
    )
    .unwrap();
    fs::write(
        root.join("10-Usuario/Preferencias.md"),
        "---\ntipo: preferencias\nestado: activo\nactualizado: 2026-12-28\n---\n- Respuestas concisas.\n",
    )
    .unwrap();

    fs::create_dir_all(root.join("20-Proyectos/SEM")).unwrap();
    fs::write(
        root.join("20-Proyectos/SEM/Resumen.md"),
        "---\ntipo: proyecto\nestado: activo\nactualizado: 2026-12-28\n---\nSistema de Estudio Modular para medicina.\n",
    )
    .unwrap();
    fs::write(
        root.join("20-Proyectos/SEM/Pendientes.md"),
        "---\ntipo: pendientes\nestado: activo\nactualizado: 2026-12-28\n---\n- [ ] Revisar flashcards.\n",
    )
    .unwrap();
    fs::write(
        root.join("20-Proyectos/SEM/Decisiones.md"),
        "---\ntipo: decisiones\nestado: activo\nactualizado: 2026-12-28\n---\n- Usar Rust.\n",
    )
    .unwrap();

    fs::create_dir_all(root.join("20-Proyectos/Alfred")).unwrap();
    fs::write(
        root.join("20-Proyectos/Alfred/Resumen.md"),
        "---\ntipo: proyecto\nestado: activo\nactualizado: 2026-12-28\n---\nAsistente personal local-first.\n",
    )
    .unwrap();

    dir
}

#[test]
fn server_config_defaults_and_derived_paths() {
    let cfg = ServerConfig::default();
    assert_eq!(cfg.bind_addr, "127.0.0.1:8787");
    assert!(cfg.models_dir.ends_with("models"));
    assert!(cfg.tts_cache_dir.ends_with("tts_cache"));
    assert!(cfg.env_path.ends_with("backend/.env"));
    assert!(cfg.db_path.ends_with("alfred.db"));
}

#[test]
fn vault_guard_blocks_traversal_and_enforces_mixed_permissions() {
    let temp = setup_test_vault();
    let guard = VaultGuard::new(temp.path());

    // Traversal and invalid paths fail even when approved == true
    assert!(guard.write_note("../etc/passwd", "x", true).is_err());
    assert!(guard.write_note("/etc/passwd", "x", true).is_err());
    assert!(guard.write_note("00-Capturas/script.sh", "x", true).is_err());
    assert!(guard.write_note("00-Capturas/api_key.md", "x", true).is_err());

    // Protected paths require approval
    let perfil = guard
        .write_note("10-Usuario/Perfil.md", "cambio", false)
        .unwrap();
    assert!(matches!(perfil, WriteOutcome::RequiresApproval { .. }));

    let dec = guard
        .write_note("20-Proyectos/SEM/Decisiones.md", "nueva decision", false)
        .unwrap();
    assert!(matches!(dec, WriteOutcome::RequiresApproval { .. }));

    let agents = guard.write_note("AGENTS.md", "hack", false).unwrap();
    assert!(matches!(agents, WriteOutcome::RequiresApproval { .. }));

    // Approved writes succeed on protected paths
    let perfil_ok = guard
        .write_note("10-Usuario/Perfil.md", "cambio aprobado", true)
        .unwrap();
    assert!(matches!(perfil_ok, WriteOutcome::Written { .. }));
    assert_eq!(
        fs::read_to_string(temp.path().join("10-Usuario/Perfil.md")).unwrap(),
        "cambio aprobado"
    );

    // Free writes succeed without approval
    let captura = guard
        .write_note("00-Capturas/idea.md", "nota rapida", false)
        .unwrap();
    assert!(matches!(captura, WriteOutcome::Written { .. }));

    let sesion = guard
        .write_note("40-Sesiones/2026-12-28.md", "log", false)
        .unwrap();
    assert!(matches!(sesion, WriteOutcome::Written { .. }));

    let pendientes = guard
        .write_note("20-Proyectos/Alfred/Pendientes.md", "- [ ] tarea", false)
        .unwrap();
    assert!(matches!(pendientes, WriteOutcome::Written { .. }));

    let registro = guard
        .write_note("Registro.md", "# Registro\n- evento", false)
        .unwrap();
    assert!(matches!(registro, WriteOutcome::Written { .. }));

    // Delete always requires approval
    let del_no = guard.delete_note("00-Capturas/idea.md", false).unwrap();
    assert!(matches!(del_no, WriteOutcome::RequiresApproval { .. }));
    assert!(temp.path().join("00-Capturas/idea.md").is_file());

    let del_yes = guard.delete_note("00-Capturas/idea.md", true).unwrap();
    assert!(matches!(del_yes, WriteOutcome::Written { .. }));
    assert!(!temp.path().join("00-Capturas/idea.md").is_file());
}

#[test]
fn vault_service_graph_prompt_and_on_demand_project_loading() {
    let temp = setup_test_vault();
    let svc = VaultService::new(temp.path());

    let status = svc.status();
    assert!(status.exists);
    assert!(status.onboarding_pending);
    assert!(status.note_count >= 7);

    let tree = svc.list_tree().unwrap();
    assert!(tree.iter().any(|f| f.folder == "10-Usuario"));
    assert!(tree.iter().any(|f| f.folder == "20-Proyectos"));

    let note = svc.read_note("20-Proyectos/SEM/Resumen.md").unwrap();
    assert!(note.content.contains("Sistema de Estudio Modular"));

    // Query without SEM should NOT load SEM project notes
    let prompt_general = svc
        .build_system_prompt("hola alfred, como estas?", "", "")
        .unwrap();
    assert!(prompt_general.contains("Soy Alfred"));
    assert!(prompt_general.contains("Inicio"));
    assert!(prompt_general.contains("Lanzar Alfred"));
    assert!(prompt_general.contains("UNA pregunta a la vez"));
    assert!(!prompt_general.contains("Sistema de Estudio Modular"));

    // Query mentioning SEM SHOULD load SEM Resumen.md and Pendientes.md
    let prompt_sem = svc
        .build_system_prompt("que tengo pendiente en SEM hoy?", "", "")
        .unwrap();
    assert!(prompt_sem.contains("Sistema de Estudio Modular"));
    assert!(prompt_sem.contains("Revisar flashcards"));
}

#[tokio::test]
async fn api_hub_skills_plugins_and_custom_sources_crud() {
    let temp_vault = setup_test_vault();
    let temp_cfg = TempDir::new().unwrap();
    let local_data = TempDir::new().unwrap();

    fs::write(
        local_data.path().join("notas.md"),
        "Planificación de despliegue Alfred en Linux.",
    )
    .unwrap();
    fs::write(
        local_data.path().join("secret_token.txt"),
        "sk-1234567890abcdef1234567890",
    )
    .unwrap();

    let hub = ApiHub::new(temp_vault.path(), temp_cfg.path());

    // Skills CRUD
    let created_skill = hub
        .upsert_skill(SkillUpsert {
            name: "rust-audit".to_string(),
            purpose: "Auditar crates Rust".to_string(),
            origin: Some("Local".to_string()),
            when_to_use: Some("Antes de commit".to_string()),
            status: Some("activa".to_string()),
            instructions: Some("Ejecutar cargo clippy y cargo test.".to_string()),
        })
        .unwrap();
    assert_eq!(created_skill.slug, "rust-audit");
    assert!(created_skill.has_instructions);

    let skills = hub.list_skills().unwrap();
    assert_eq!(skills.len(), 1);

    let patched = hub
        .update_skill(
            "rust-audit",
            SkillPatch {
                status: Some("pausada".to_string()),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(patched.status, "pausada");

    assert!(hub.delete_skill("rust-audit").unwrap());
    assert!(hub.list_skills().unwrap().is_empty());

    // Plugins CRUD with 0600 permissions
    let plugin = hub
        .create_plugin(PluginCreate {
            name: "Obsidian MCP".to_string(),
            kind: Some(PluginKind::Mcp),
            description: Some("Acceso a bóveda".to_string()),
            endpoint_or_cmd: Some("obsidian-mcp".to_string()),
            enabled: Some(true),
        })
        .unwrap();
    assert_eq!(plugin.kind, PluginKind::Mcp);

    let plugins_file = temp_cfg.path().join("alfred_plugins.json");
    let mode = fs::metadata(&plugins_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert!(hub.delete_plugin(&plugin.id).unwrap());

    // Custom Sources: SSRF rejected
    let ssrf = hub.create_source(SourceCreate {
        name: "Metadata".to_string(),
        kind: Some(SourceKind::Api),
        url: "http://169.254.169.254/latest/meta-data/".to_string(),
        method: None,
        description: None,
        auth_header: None,
        auth_value: None,
        enabled: Some(true),
    });
    assert!(ssrf.is_err());

    // Custom Sources: API masked auth
    let api_src = hub
        .create_source(SourceCreate {
            name: "Weather API".to_string(),
            kind: Some(SourceKind::Api),
            url: "https://api.open-meteo.com/v1/forecast".to_string(),
            method: Some("GET".to_string()),
            description: Some("Clima".to_string()),
            auth_header: Some("Authorization".to_string()),
            auth_value: Some("Bearer super-secret-token-9876".to_string()),
            enabled: Some(true),
        })
        .unwrap();
    assert!(api_src.has_auth);
    assert_eq!(api_src.auth_preview, "••••9876");

    // Custom Sources: local_dir query skips secret files
    let dir_src = hub
        .create_source(SourceCreate {
            name: "Docs Locales".to_string(),
            kind: Some(SourceKind::LocalDir),
            url: local_data.path().to_string_lossy().to_string(),
            method: None,
            description: Some("Documentación".to_string()),
            auth_header: None,
            auth_value: None,
            enabled: Some(true),
        })
        .unwrap();

    let res = hub
        .query_source(&dir_src.id, "despliegue", false)
        .await
        .unwrap();
    assert!(res.ok);
    assert!(res.data.contains("notas.md"));
    assert!(!res.data.contains("sk-1234567890"));

    // Dynamic tool defs exposed when enabled sources exist
    let tools = hub.dynamic_tool_defs();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "query_custom_api");
}

#[test]
fn vault_guard_blocks_internal_symlink_bypass() {
    use std::os::unix::fs::symlink;

    let temp = setup_test_vault();
    fs::create_dir_all(temp.path().join("00-Capturas")).unwrap();
    symlink(
        "../10-Usuario/Perfil.md",
        temp.path().join("00-Capturas/alias.md"),
    )
    .unwrap();
    symlink("../10-Usuario", temp.path().join("00-Capturas/user_link")).unwrap();

    let guard = VaultGuard::new(temp.path());
    let file_alias = guard
        .write_note("00-Capturas/alias.md", "hack", false)
        .unwrap();
    match file_alias {
        WriteOutcome::RequiresApproval { path, .. } => {
            assert_eq!(path, "10-Usuario/Perfil.md");
        }
        other => panic!("expected RequiresApproval for internal symlink, got {other:?}"),
    }

    let dir_alias = guard
        .write_note("00-Capturas/user_link/nueva.md", "hack", false)
        .unwrap();
    match dir_alias {
        WriteOutcome::RequiresApproval { path, .. } => {
            assert_eq!(path, "10-Usuario/nueva.md");
        }
        other => panic!("expected RequiresApproval for directory symlink, got {other:?}"),
    }
}

#[tokio::test]
async fn local_dir_ignores_escaping_symlinks_loops_and_redacts_secrets() {
    use std::os::unix::fs::symlink;

    let temp_vault = setup_test_vault();
    let temp_cfg = TempDir::new().unwrap();
    let local_data = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();

    let outside_secret = outside.path().join("leak.md");
    fs::write(&outside_secret, "escape_marker TOP_SECRET_OUTSIDE_DATA").unwrap();
    symlink(&outside_secret, local_data.path().join("escape.md")).unwrap();
    symlink(local_data.path(), local_data.path().join("loop_dir")).unwrap();

    fs::write(
        local_data.path().join("notas.md"),
        "Mi clave de prueba es sk-or-v1-secret12345678901234567890",
    )
    .unwrap();

    let hub = ApiHub::new(temp_vault.path(), temp_cfg.path());
    let dir_src = hub
        .create_source(SourceCreate {
            name: "Local Safe".to_string(),
            kind: Some(SourceKind::LocalDir),
            url: local_data.path().to_string_lossy().to_string(),
            method: None,
            description: None,
            auth_header: None,
            auth_value: None,
            enabled: Some(true),
        })
        .unwrap();

    let escape_res = hub
        .query_source(&dir_src.id, "escape_marker", false)
        .await
        .unwrap();
    assert!(!escape_res.data.contains("TOP_SECRET_OUTSIDE_DATA"));
    assert!(escape_res.data.contains("No matches"));

    let list_res = hub.query_source(&dir_src.id, "", false).await.unwrap();
    assert!(!list_res.data.contains("escape.md"));
    assert!(!list_res.data.contains("loop_dir"));

    let secret_res = hub.query_source(&dir_src.id, "clave", false).await.unwrap();
    assert!(!secret_res.data.contains("secret12345678901234567890"));
    assert!(secret_res.data.contains("[REDACTED_KEY]"));
}

#[test]
fn api_hub_rejects_corrupt_json_instead_of_swallowing() {
    let temp_vault = setup_test_vault();
    let temp_cfg = TempDir::new().unwrap();
    fs::write(temp_cfg.path().join("alfred_plugins.json"), "{broken json").unwrap();
    fs::write(temp_cfg.path().join("custom_sources.json"), "[broken").unwrap();

    let hub = ApiHub::new(temp_vault.path(), temp_cfg.path());
    assert!(matches!(
        hub.list_plugins(),
        Err(VaultError::Json(_))
    ));
    assert!(matches!(
        hub.list_sources(),
        Err(VaultError::Json(_))
    ));
}
