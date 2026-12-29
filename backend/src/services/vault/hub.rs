use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alfred_core::{SafetyError, SafetyGuard, ToolDef};
use chrono::Local;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::guard::{VaultError, SKIP_DIRS};

const VALID_SKILL_STATUSES: &[&str] = &["activa", "disponible", "pausada"];
const TEXT_EXTS: &[&str] = &["md", "txt", "json", "csv"];
const MAX_OUTPUT_CHARS: usize = 3500;

/// Skill entry parsed from `60-Skills/Catalogo.md` and optional `<slug>.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub origin: String,
    pub purpose: String,
    pub when_to_use: String,
    pub status: String,
    pub slug: String,
    pub has_instructions: bool,
    pub instructions: String,
}

/// Input for creating or replacing a skill in `60-Skills/Catalogo.md`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SkillUpsert {
    pub name: String,
    pub purpose: String,
    pub origin: Option<String>,
    pub when_to_use: Option<String>,
    pub status: Option<String>,
    pub instructions: Option<String>,
}

/// Partial update for an existing skill.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SkillPatch {
    pub origin: Option<String>,
    pub purpose: Option<String>,
    pub when_to_use: Option<String>,
    pub status: Option<String>,
    pub instructions: Option<String>,
}

/// Supported plugin kinds in `alfred_plugins.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PluginKind {
    Mcp,
    Cli,
    Web,
    #[default]
    Other,
}

/// Plugin entry stored in `alfred_plugins.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    pub id: String,
    pub name: String,
    pub kind: PluginKind,
    pub description: String,
    pub endpoint_or_cmd: String,
    pub enabled: bool,
}

/// Input for registering a new plugin.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PluginCreate {
    pub name: String,
    pub kind: Option<PluginKind>,
    pub description: Option<String>,
    pub endpoint_or_cmd: Option<String>,
    pub enabled: Option<bool>,
}

/// Partial update for an existing plugin.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PluginPatch {
    pub name: Option<String>,
    pub kind: Option<PluginKind>,
    pub description: Option<String>,
    pub endpoint_or_cmd: Option<String>,
    pub enabled: Option<bool>,
}

/// Kind of custom data source in `custom_sources.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[default]
    Api,
    LocalDir,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSource {
    id: String,
    name: String,
    kind: SourceKind,
    url: String,
    #[serde(default = "default_get")]
    method: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    auth_header: String,
    #[serde(default)]
    auth_value: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_get() -> String {
    "GET".to_string()
}

fn default_true() -> bool {
    true
}

/// Public representation of a custom source with `auth_value` masked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskedSource {
    pub id: String,
    pub name: String,
    pub kind: SourceKind,
    pub url: String,
    pub method: String,
    pub description: String,
    pub auth_header: String,
    pub has_auth: bool,
    pub auth_preview: String,
    pub enabled: bool,
}

/// Input for creating a new custom source.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SourceCreate {
    pub name: String,
    pub kind: Option<SourceKind>,
    pub url: String,
    pub method: Option<String>,
    pub description: Option<String>,
    pub auth_header: Option<String>,
    pub auth_value: Option<String>,
    pub enabled: Option<bool>,
}

/// Partial update for an existing custom source.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SourcePatch {
    pub name: Option<String>,
    pub kind: Option<SourceKind>,
    pub url: Option<String>,
    pub method: Option<String>,
    pub description: Option<String>,
    pub auth_header: Option<String>,
    pub auth_value: Option<String>,
    pub clear_auth: Option<bool>,
    pub enabled: Option<bool>,
}

/// Result returned when querying a custom source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceQueryResult {
    pub ok: bool,
    pub status_code: u16,
    pub data: String,
    pub ms: f64,
    pub source_name: String,
}

/// Manages Skills (`60-Skills/Catalogo.md`), Plugins (`alfred_plugins.json`),
/// and Custom Sources (`custom_sources.json`).
#[derive(Debug, Clone)]
pub struct ApiHub {
    vault_root: PathBuf,
    config_dir: PathBuf,
}

#[derive(Debug, Clone)]
struct CatalogRow {
    name: String,
    origin: String,
    purpose: String,
    when_to_use: String,
    status: String,
}

impl ApiHub {
    /// Creates a new `ApiHub` backed by `vault_root` and `config_dir`.
    pub fn new(vault_root: impl Into<PathBuf>, config_dir: impl Into<PathBuf>) -> Self {
        Self {
            vault_root: vault_root.into(),
            config_dir: config_dir.into(),
        }
    }

    fn catalog_path(&self) -> PathBuf {
        self.vault_root.join("60-Skills").join("Catalogo.md")
    }

    fn plugins_path(&self) -> PathBuf {
        self.config_dir.join("alfred_plugins.json")
    }

    fn sources_path(&self) -> PathBuf {
        self.config_dir.join("custom_sources.json")
    }

    fn ensure_catalog_text(&self) -> Result<String, VaultError> {
        let p = self.catalog_path();
        if p.is_file() {
            return Ok(fs::read_to_string(&p)?);
        }
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        let initial = format!(
            "---\ntipo: catalogo-skills\nestado: activo\nactualizado: {today}\n---\n\n\
            # Catálogo de Skills\n\n\
            Volver a [[Inicio]] | Consultar reglas en [[AGENTS]].\n\n\
            > [!NOTE]\n\
            > Ningún agente debe activar skills ni plugins por iniciativa propia. \
            Solo se sugieren y activan tras aprobación explícita del usuario.\n\n\
            | Skill | Origen | Para qué sirve | Cuándo usarla | Estado |\n\
            | :--- | :--- | :--- | :--- | :--- |\n"
        );
        fs::write(&p, &initial)?;
        Ok(initial)
    }

    /// Lists all skills from `60-Skills/Catalogo.md`.
    pub fn list_skills(&self) -> Result<Vec<SkillEntry>, VaultError> {
        let text = self.ensure_catalog_text()?;
        let (_, rows, _) = parse_catalog_rows(&text);
        Ok(rows.into_iter().map(|r| self.enrich_skill(r)).collect())
    }

    /// Creates or replaces a skill row in `60-Skills/Catalogo.md` and optional `<slug>.md`.
    pub fn upsert_skill(&self, input: SkillUpsert) -> Result<SkillEntry, VaultError> {
        let clean_name = clean_cell(&input.name);
        if clean_name.is_empty() {
            return Err(VaultError::Validation(
                "El nombre de la skill es obligatorio.".to_string(),
            ));
        }
        let clean_status = normalize_skill_status(input.status.as_deref());
        let text = self.ensure_catalog_text()?;
        let (prefix, mut rows, suffix) = parse_catalog_rows(&text);

        let new_row = CatalogRow {
            name: clean_name.clone(),
            origin: non_empty_or(clean_cell(input.origin.as_deref().unwrap_or("")), "Usuario"),
            purpose: non_empty_or(clean_cell(&input.purpose), "Skill personalizada"),
            when_to_use: non_empty_or(
                clean_cell(input.when_to_use.as_deref().unwrap_or("")),
                "Cuando el usuario lo pida",
            ),
            status: clean_status.clone(),
        };

        if let Some(existing) = rows
            .iter_mut()
            .find(|r| r.name.eq_ignore_ascii_case(&clean_name))
        {
            *existing = new_row.clone();
        } else {
            rows.push(new_row.clone());
        }

        self.write_catalog(&prefix, &rows, &suffix)?;
        if let Some(instr) = input.instructions.as_deref().filter(|s| !s.trim().is_empty()) {
            self.write_skill_note(&clean_name, &clean_status, instr)?;
        }
        Ok(self.enrich_skill(new_row))
    }

    /// Updates an existing skill by name or slug.
    pub fn update_skill(
        &self,
        name: &str,
        patch: SkillPatch,
    ) -> Result<Option<SkillEntry>, VaultError> {
        let target = percent_decode(name).trim().to_ascii_lowercase();
        let text = self.ensure_catalog_text()?;
        let (prefix, mut rows, suffix) = parse_catalog_rows(&text);

        let Some(idx) = rows
            .iter()
            .position(|r| r.name.to_ascii_lowercase() == target || skill_slug(&r.name) == target)
        else {
            return Ok(None);
        };

        let mut updated = rows[idx].clone();
        if let Some(origin) = patch.origin {
            let c = clean_cell(&origin);
            if !c.is_empty() {
                updated.origin = c;
            }
        }
        if let Some(purpose) = patch.purpose {
            let c = clean_cell(&purpose);
            if !c.is_empty() {
                updated.purpose = c;
            }
        }
        if let Some(when) = patch.when_to_use {
            let c = clean_cell(&when);
            if !c.is_empty() {
                updated.when_to_use = c;
            }
        }
        if let Some(status) = patch.status {
            let st = status.trim().to_ascii_lowercase();
            if VALID_SKILL_STATUSES.contains(&st.as_str()) {
                updated.status = st;
            }
        }

        rows[idx] = updated.clone();
        self.write_catalog(&prefix, &rows, &suffix)?;
        if let Some(instr) = patch.instructions.as_deref().filter(|s| !s.trim().is_empty()) {
            self.write_skill_note(&updated.name, &updated.status, instr)?;
        }
        Ok(Some(self.enrich_skill(updated)))
    }

    /// Deletes a skill row from `60-Skills/Catalogo.md`.
    pub fn delete_skill(&self, name: &str) -> Result<bool, VaultError> {
        let target = percent_decode(name).trim().to_ascii_lowercase();
        let text = self.ensure_catalog_text()?;
        let (prefix, rows, suffix) = parse_catalog_rows(&text);
        let orig_len = rows.len();
        let kept: Vec<CatalogRow> = rows
            .into_iter()
            .filter(|r| r.name.to_ascii_lowercase() != target && skill_slug(&r.name) != target)
            .collect();
        if kept.len() == orig_len {
            return Ok(false);
        }
        self.write_catalog(&prefix, &kept, &suffix)?;
        Ok(true)
    }

    /// Returns a concise summary of skills marked `activa`.
    pub fn active_skills_summary(&self) -> Result<String, VaultError> {
        let skills = self.list_skills()?;
        let lines: Vec<String> = skills
            .into_iter()
            .filter(|s| s.status == "activa")
            .map(|s| format!("- **{}**: {} ({})", s.name, s.purpose, s.when_to_use))
            .collect();
        Ok(lines.join("\n"))
    }

    fn enrich_skill(&self, row: CatalogRow) -> SkillEntry {
        let slug = skill_slug(&row.name);
        let note_path = self.vault_root.join("60-Skills").join(format!("{slug}.md"));
        let instructions = fs::read_to_string(&note_path).unwrap_or_default();
        SkillEntry {
            name: row.name,
            origin: row.origin,
            purpose: row.purpose,
            when_to_use: row.when_to_use,
            status: row.status,
            slug,
            has_instructions: !instructions.trim().is_empty(),
            instructions,
        }
    }

    fn write_catalog(
        &self,
        prefix: &[String],
        rows: &[CatalogRow],
        suffix: &[String],
    ) -> Result<(), VaultError> {
        let today = Local::now().format("%Y-%m-%d").to_string();
        let mut lines: Vec<String> = prefix
            .iter()
            .map(|ln| {
                if ln.starts_with("actualizado:") {
                    format!("actualizado: {today}")
                } else {
                    ln.clone()
                }
            })
            .collect();

        for r in rows {
            lines.push(format!(
                "| {} | {} | {} | {} | {} |",
                clean_cell(&r.name),
                clean_cell(&r.origin),
                clean_cell(&r.purpose),
                clean_cell(&r.when_to_use),
                clean_cell(&r.status),
            ));
        }
        lines.extend(suffix.iter().cloned());
        let content = format!("{}\n", lines.join("\n").trim_end());
        fs::write(self.catalog_path(), content)?;
        Ok(())
    }

    fn write_skill_note(
        &self,
        name: &str,
        status: &str,
        instructions: &str,
    ) -> Result<(), VaultError> {
        let slug = skill_slug(name);
        let note = self.vault_root.join("60-Skills").join(format!("{slug}.md"));
        if let Some(parent) = note.parent() {
            fs::create_dir_all(parent)?;
        }
        let clean_body = instructions.trim();
        if clean_body.starts_with("---") {
            fs::write(note, format!("{clean_body}\n"))?;
            return Ok(());
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        let doc = format!(
            "---\ntipo: skill\nestado: {status}\nactualizado: {today}\n---\n\n\
            # Skill: {name}\n\n\
            Volver a [[60-Skills/Catalogo]] | [[Inicio]].\n\n\
            {clean_body}\n"
        );
        fs::write(note, doc)?;
        Ok(())
    }

    /// Lists all plugins from `alfred_plugins.json`.
    pub fn list_plugins(&self) -> Result<Vec<PluginEntry>, VaultError> {
        load_json_list(&self.plugins_path())
    }

    /// Registers a new plugin in `alfred_plugins.json` with `0o600` permissions.
    pub fn create_plugin(&self, input: PluginCreate) -> Result<PluginEntry, VaultError> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(VaultError::Validation(
                "El nombre del plugin es obligatorio.".to_string(),
            ));
        }
        let mut items: Vec<PluginEntry> = self.list_plugins()?;
        let existing: HashSet<String> = items.iter().map(|p| p.id.clone()).collect();
        let entry = PluginEntry {
            id: unique_slug(&name, &existing, "plugin"),
            name,
            kind: input.kind.unwrap_or(PluginKind::Other),
            description: input.description.unwrap_or_default().trim().to_string(),
            endpoint_or_cmd: input.endpoint_or_cmd.unwrap_or_default().trim().to_string(),
            enabled: input.enabled.unwrap_or(true),
        };
        items.push(entry.clone());
        save_json_atomic_0600(&self.plugins_path(), &items)?;
        Ok(entry)
    }

    /// Updates an existing plugin by ID.
    pub fn update_plugin(
        &self,
        id: &str,
        patch: PluginPatch,
    ) -> Result<Option<PluginEntry>, VaultError> {
        let mut items = self.list_plugins()?;
        let Some(item) = items.iter_mut().find(|p| p.id == id) else {
            return Ok(None);
        };
        if let Some(name) = patch.name.filter(|s| !s.trim().is_empty()) {
            item.name = name.trim().to_string();
        }
        if let Some(kind) = patch.kind {
            item.kind = kind;
        }
        if let Some(desc) = patch.description {
            item.description = desc.trim().to_string();
        }
        if let Some(ep) = patch.endpoint_or_cmd {
            item.endpoint_or_cmd = ep.trim().to_string();
        }
        if let Some(enabled) = patch.enabled {
            item.enabled = enabled;
        }
        let updated = item.clone();
        save_json_atomic_0600(&self.plugins_path(), &items)?;
        Ok(Some(updated))
    }

    /// Deletes a plugin by ID.
    pub fn delete_plugin(&self, id: &str) -> Result<bool, VaultError> {
        let items = self.list_plugins()?;
        let orig_len = items.len();
        let kept: Vec<PluginEntry> = items.into_iter().filter(|p| p.id != id).collect();
        if kept.len() == orig_len {
            return Ok(false);
        }
        save_json_atomic_0600(&self.plugins_path(), &kept)?;
        Ok(true)
    }

    /// Lists all custom sources with `auth_value` masked.
    pub fn list_sources(&self) -> Result<Vec<MaskedSource>, VaultError> {
        let raw: Vec<StoredSource> = load_json_list(&self.sources_path())?;
        Ok(raw.iter().map(mask_source).collect())
    }

    /// Creates a new custom source, validating API URLs against SSRF and `local_dir` existence.
    pub fn create_source(&self, input: SourceCreate) -> Result<MaskedSource, VaultError> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(VaultError::Validation(
                "El nombre es obligatorio.".to_string(),
            ));
        }
        let kind = input.kind.unwrap_or(SourceKind::Api);
        let validated_url = validate_source_target(kind, &input.url)?;
        let method = if kind == SourceKind::Api {
            normalize_method(input.method.as_deref())
        } else {
            "GET".to_string()
        };

        let mut items: Vec<StoredSource> = load_json_list(&self.sources_path())?;
        let existing: HashSet<String> = items.iter().map(|s| s.id.clone()).collect();
        let entry = StoredSource {
            id: unique_slug(&name, &existing, "source"),
            name,
            kind,
            url: validated_url,
            method,
            description: input.description.unwrap_or_default().trim().to_string(),
            auth_header: input.auth_header.unwrap_or_default().trim().to_string(),
            auth_value: input.auth_value.unwrap_or_default().trim().to_string(),
            enabled: input.enabled.unwrap_or(true),
        };
        items.push(entry.clone());
        save_json_atomic_0600(&self.sources_path(), &items)?;
        Ok(mask_source(&entry))
    }

    /// Updates an existing custom source by ID.
    pub fn update_source(
        &self,
        id: &str,
        patch: SourcePatch,
    ) -> Result<Option<MaskedSource>, VaultError> {
        let mut items: Vec<StoredSource> = load_json_list(&self.sources_path())?;
        let Some(item) = items.iter_mut().find(|s| s.id == id) else {
            return Ok(None);
        };
        if let Some(name) = patch.name.filter(|s| !s.trim().is_empty()) {
            item.name = name.trim().to_string();
        }
        if patch.kind.is_some() || patch.url.is_some() {
            let kind = patch.kind.unwrap_or(item.kind);
            let raw_url = patch.url.unwrap_or_else(|| item.url.clone());
            item.kind = kind;
            item.url = validate_source_target(kind, &raw_url)?;
        }
        if let Some(method) = patch.method {
            item.method = normalize_method(Some(&method));
        }
        if let Some(desc) = patch.description {
            item.description = desc.trim().to_string();
        }
        if let Some(ah) = patch.auth_header {
            item.auth_header = ah.trim().to_string();
        }
        if patch.clear_auth.unwrap_or(false) {
            item.auth_value.clear();
        } else if let Some(av) = patch.auth_value.filter(|s| !s.trim().is_empty()) {
            item.auth_value = av.trim().to_string();
        }
        if let Some(enabled) = patch.enabled {
            item.enabled = enabled;
        }
        let masked = mask_source(item);
        save_json_atomic_0600(&self.sources_path(), &items)?;
        Ok(Some(masked))
    }

    /// Deletes a custom source by ID.
    pub fn delete_source(&self, id: &str) -> Result<bool, VaultError> {
        let items: Vec<StoredSource> = load_json_list(&self.sources_path())?;
        let orig_len = items.len();
        let kept: Vec<StoredSource> = items.into_iter().filter(|s| s.id != id).collect();
        if kept.len() == orig_len {
            return Ok(false);
        }
        save_json_atomic_0600(&self.sources_path(), &kept)?;
        Ok(true)
    }

    /// Queries an API or local directory source by ID or name, redacting any secrets.
    pub async fn query_source(
        &self,
        id_or_name: &str,
        query: &str,
        allow_disabled: bool,
    ) -> Result<SourceQueryResult, VaultError> {
        let items: Vec<StoredSource> = load_json_list(&self.sources_path())?;
        let key = id_or_name.trim().to_ascii_lowercase();
        let src = items
            .iter()
            .find(|s| s.id.to_ascii_lowercase() == key)
            .or_else(|| items.iter().find(|s| s.name.to_ascii_lowercase() == key));

        let Some(src) = src else {
            return Ok(SourceQueryResult {
                ok: false,
                status_code: 404,
                data: format!("Data source '{id_or_name}' not found."),
                ms: 0.0,
                source_name: id_or_name.to_string(),
            });
        };

        if !allow_disabled && !src.enabled {
            return Ok(SourceQueryResult {
                ok: false,
                status_code: 400,
                data: format!("Data source '{}' is disabled.", src.name),
                ms: 0.0,
                source_name: src.name.clone(),
            });
        }

        let start = Instant::now();
        if src.kind == SourceKind::LocalDir {
            let out = query_local_dir(Path::new(&src.url), query);
            let redacted = SafetyGuard::redact(&out);
            let ms = (start.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
            return Ok(SourceQueryResult {
                ok: true,
                status_code: 200,
                data: truncate_chars(&redacted, MAX_OUTPUT_CHARS),
                ms,
                source_name: src.name.clone(),
            });
        }

        SafetyGuard::validate_public_url(&src.url)?;
        let q = query.trim();

        let mut target_url = if src.url.contains("{query}") {
            let encoded = url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>();
            let replaced = src.url.replace("{query}", &encoded);
            SafetyGuard::validate_public_url(&replaced)?
        } else {
            SafetyGuard::validate_public_url(&src.url)?
        };
        if !src.url.contains("{query}")
            && src.method != "POST"
            && !q.is_empty()
            && !src.url.contains("q=")
        {
            target_url.query_pairs_mut().append_pair("q", q);
        }

        let (resolved_domain, resolved_addrs) = resolve_public_addrs(&target_url).await?;
        let has_custom_auth = !src.auth_header.is_empty() && !src.auth_value.is_empty();
        let pinned_origin = has_custom_auth.then(|| origin_key(&target_url));
        let resolved_pin = resolved_domain
            .as_deref()
            .map(|domain| (domain, resolved_addrs.as_slice()));
        let client = build_safe_http_client_with_options(pinned_origin, resolved_pin)?;

        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("application/json, text/plain;q=0.9"),
        );
        if has_custom_auth {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(src.auth_header.as_bytes()),
                HeaderValue::from_str(&src.auth_value),
            ) {
                headers.insert(hn, hv);
            }
        }

        let req = if src.method == "POST" {
            if src.url.contains("{query}") {
                client.post(target_url).headers(headers)
            } else {
                let body = if q.is_empty() {
                    json!({})
                } else {
                    json!({ "query": q })
                };
                client.post(target_url).headers(headers).json(&body)
            }
        } else {
            client.get(target_url).headers(headers)
        };

        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let ok = resp.status().is_success();
        let raw_body = resp.text().await?;
        let extra = if src.auth_value.is_empty() {
            Vec::new()
        } else {
            vec![src.auth_value.clone()]
        };
        let redacted = SafetyGuard::redact_with_secrets(&raw_body, &extra);
        let ms = (start.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;

        Ok(SourceQueryResult {
            ok,
            status_code: status,
            data: truncate_chars(&redacted, MAX_OUTPUT_CHARS),
            ms,
            source_name: src.name.clone(),
        })
    }

    /// Exposes `query_custom_api` as a dynamic `ToolDef` when enabled sources exist.
    pub fn dynamic_tool_defs(&self) -> Vec<ToolDef> {
        let enabled: Vec<MaskedSource> = self
            .list_sources()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.enabled)
            .collect();
        if enabled.is_empty() {
            return Vec::new();
        }
        let ids: Vec<String> = enabled.iter().map(|s| s.id.clone()).collect();
        vec![ToolDef {
            name: "query_custom_api".to_string(),
            description: format!(
                "Consulta una fuente de datos externa o carpeta local conectada en Alfred. Fuentes disponibles: {}",
                ids.join(", ")
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "source_id": {
                        "type": "string",
                        "description": "ID o nombre de la fuente de datos"
                    },
                    "query": {
                        "type": "string",
                        "description": "Consulta o términos de búsqueda"
                    }
                },
                "required": ["source_id"]
            }),
        }]
    }

    /// Formats enabled custom sources for inclusion in the LLM system prompt.
    pub fn enabled_sources_prompt(&self) -> String {
        let enabled: Vec<MaskedSource> = self
            .list_sources()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.enabled)
            .collect();
        enabled
            .into_iter()
            .map(|s| {
                let kind = match s.kind {
                    SourceKind::Api => "api",
                    SourceKind::LocalDir => "local_dir",
                };
                format!("- `{}` ({}, {}): {}", s.id, s.name, kind, s.description)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn validate_source_target(kind: SourceKind, raw: &str) -> Result<String, VaultError> {
    let val = raw.trim();
    if val.is_empty() {
        return Err(VaultError::Validation("URL o ruta requerida.".to_string()));
    }
    match kind {
        SourceKind::Api => {
            SafetyGuard::validate_public_url(val)?;
            Ok(val.to_string())
        }
        SourceKind::LocalDir => {
            let p = fs::canonicalize(val).map_err(|_| {
                VaultError::Validation(format!("La carpeta local no existe: {val}"))
            })?;
            if !p.is_dir() {
                return Err(VaultError::Validation(format!(
                    "La carpeta local no existe: {}",
                    p.display()
                )));
            }
            Ok(p.to_string_lossy().to_string())
        }
    }
}

fn mask_source(src: &StoredSource) -> MaskedSource {
    let len = src.auth_value.chars().count();
    let preview = if len >= 4 {
        let tail: String = src
            .auth_value
            .chars()
            .rev()
            .take(4)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("••••{tail}")
    } else if len > 0 {
        "••••".to_string()
    } else {
        String::new()
    };

    MaskedSource {
        id: src.id.clone(),
        name: src.name.clone(),
        kind: src.kind,
        url: src.url.clone(),
        method: src.method.clone(),
        description: src.description.clone(),
        auth_header: src.auth_header.clone(),
        has_auth: !src.auth_value.is_empty(),
        auth_preview: preview,
        enabled: src.enabled,
    }
}

fn query_local_dir(root: &Path, query: &str) -> String {
    if !root.is_dir() {
        return format!("Local directory not found: {}", root.display());
    }
    let mut files = Vec::new();
    let mut visited_dirs = HashSet::new();
    if let Ok(canon_root) = fs::canonicalize(root) {
        visited_dirs.insert(canon_root);
    }
    collect_text_files(root, &mut visited_dirs, &mut files, 400);

    if query.trim().is_empty() {
        files.sort();
        let listing: Vec<String> = files
            .iter()
            .take(25)
            .filter_map(|p| p.strip_prefix(root).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        return if listing.is_empty() {
            "No readable text/markdown/json/csv files found.".to_string()
        } else {
            listing.join("\n")
        };
    }

    let tokens: Vec<String> = query
        .to_ascii_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let mut scored: Vec<(usize, PathBuf, String)> = Vec::new();
    for p in files {
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let text = truncate_chars(&raw, 8000);
        let rel = p
            .strip_prefix(root)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let hay = format!("{rel}\n{text}").to_ascii_lowercase();
        let hits = tokens.iter().filter(|tok| hay.contains(tok.as_str())).count();
        if hits > 0 {
            scored.push((hits, p, text));
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    if scored.is_empty() {
        let dir_name = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("directory");
        return format!("No matches for '{query}' in {dir_name}.");
    }

    let mut chunks = Vec::new();
    let mut used = 0usize;
    for (_, p, text) in scored.into_iter().take(3) {
        let rel = p
            .strip_prefix(root)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let snippet = truncate_chars(&text, 1100).trim().to_string();
        let block = format!("--- {rel} ---\n{snippet}");
        if used + block.len() > MAX_OUTPUT_CHARS {
            break;
        }
        used += block.len() + 2;
        chunks.push(block);
    }
    chunks.join("\n\n")
}

fn collect_text_files(
    dir: &Path,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if out.len() >= limit {
            break;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if SKIP_DIRS.contains(&name) || SafetyGuard::looks_secret(name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let Ok(canon_dir) = fs::canonicalize(&p) else {
                continue;
            };
            if visited_dirs.insert(canon_dir) {
                collect_text_files(&p, visited_dirs, out, limit);
            }
        } else if meta.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| TEXT_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        {
            out.push(p);
        }
    }
}

fn load_json_list<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>, VaultError> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&raw).map_err(VaultError::Json)
}

fn save_json_atomic_0600<T: Serialize>(path: &Path, items: &[T]) -> Result<(), VaultError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let json = serde_json::to_string_pretty(items)?;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(json.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn parse_catalog_rows(text: &str) -> (Vec<String>, Vec<CatalogRow>, Vec<String>) {
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let Some(header_idx) = lines
        .iter()
        .position(|l| l.trim().starts_with("| Skill ") && l.contains("| Estado |"))
    else {
        return (lines, Vec::new(), Vec::new());
    };
    let sep_idx = header_idx + 1;
    let start_rows = if sep_idx < lines.len() && lines[sep_idx].trim().starts_with("| :") {
        sep_idx + 1
    } else {
        sep_idx
    };

    let mut rows = Vec::new();
    let mut end_rows = start_rows;
    for (offset, line) in lines[start_rows..].iter().enumerate() {
        let s = line.trim();
        if !s.starts_with('|') {
            break;
        }
        end_rows = start_rows + offset + 1;
        let parts: Vec<String> = s
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim().to_string())
            .collect();
        let get = |i: usize| parts.get(i).cloned().unwrap_or_default();
        rows.push(CatalogRow {
            name: get(0),
            origin: get(1),
            purpose: get(2),
            when_to_use: get(3),
            status: non_empty_or(get(4), "disponible"),
        });
    }

    (
        lines[..start_rows].to_vec(),
        rows,
        lines[end_rows..].to_vec(),
    )
}

fn skill_slug(name: &str) -> String {
    let raw = slug_chars(name);
    if raw.is_empty() {
        "skill".to_string()
    } else {
        raw
    }
}

fn unique_slug(name: &str, existing: &HashSet<String>, fallback: &str) -> String {
    let mut base = slug_chars(name);
    if base.is_empty() {
        base = fallback.to_string();
    }
    let base_40: String = base.chars().take(40).collect();
    let mut slug = base_40.clone();
    let mut i = 2usize;
    while existing.contains(&slug) {
        let prefix: String = base.chars().take(36).collect();
        slug = format!("{prefix}-{i}");
        i += 1;
    }
    slug
}

fn slug_chars(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn clean_cell(val: &str) -> String {
    val.replace('|', "/")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_skill_status(status: Option<&str>) -> String {
    let st = status.unwrap_or("disponible").trim().to_ascii_lowercase();
    if VALID_SKILL_STATUSES.contains(&st.as_str()) {
        st
    } else {
        "disponible".to_string()
    }
}

fn normalize_method(method: Option<&str>) -> String {
    match method.unwrap_or("GET").trim().to_ascii_uppercase().as_str() {
        "POST" => "POST".to_string(),
        _ => "GET".to_string(),
    }
}

fn non_empty_or(val: String, default: &str) -> String {
    if val.is_empty() {
        default.to_string()
    } else {
        val
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("k={s}").as_bytes())
        .find_map(|(k, v)| if k == "k" { Some(v.into_owned()) } else { None })
        .unwrap_or_else(|| s.to_string())
}

type OriginKey = (String, String, Option<u16>);

fn origin_key(url: &url::Url) -> OriginKey {
    (
        url.scheme().to_ascii_lowercase(),
        url.host_str().unwrap_or_default().to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}

async fn resolve_public_addrs(
    url: &url::Url,
) -> Result<(Option<String>, Vec<SocketAddr>), VaultError> {
    let host = url
        .host()
        .ok_or_else(|| SafetyError::InvalidUrl("missing host".to_string()))?;
    let port = url.port_or_known_default().unwrap_or(80);
    match host {
        url::Host::Ipv4(ip) => {
            let ip_addr = IpAddr::V4(ip);
            if !SafetyGuard::is_public_ip(ip_addr) {
                return Err(VaultError::Safety(SafetyError::BlockedUrl(format!(
                    "blocked private/special IPv4 `{ip}`"
                ))));
            }
            Ok((None, vec![SocketAddr::new(ip_addr, port)]))
        }
        url::Host::Ipv6(ip) => {
            let ip_addr = IpAddr::V6(ip);
            if !SafetyGuard::is_public_ip(ip_addr) {
                return Err(VaultError::Safety(SafetyError::BlockedUrl(format!(
                    "blocked private/special IPv6 `{ip}`"
                ))));
            }
            Ok((None, vec![SocketAddr::new(ip_addr, port)]))
        }
        url::Host::Domain(domain) => {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
                .await
                .map_err(|e| {
                    VaultError::Validation(format!("DNS lookup failed for `{domain}`: {e}"))
                })?
                .collect();
            if addrs.is_empty() {
                return Err(VaultError::Validation(format!(
                    "DNS lookup returned no addresses for `{domain}`"
                )));
            }
            for addr in &addrs {
                if !SafetyGuard::is_public_ip(addr.ip()) {
                    return Err(VaultError::Safety(SafetyError::BlockedUrl(format!(
                        "domain `{domain}` resolved to non-public IP `{}`",
                        addr.ip()
                    ))));
                }
            }
            Ok((Some(domain.to_string()), addrs))
        }
    }
}

struct PublicDnsResolver;

impl reqwest::dns::Resolve for PublicDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS lookup returned no addresses for `{host}`"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                if !SafetyGuard::is_public_ip(addr.ip()) {
                    return Err(Box::new(SafetyError::BlockedUrl(format!(
                        "domain `{host}` resolved to non-public IP `{}`",
                        addr.ip()
                    ))) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

#[cfg(test)]
fn build_safe_http_client() -> Result<reqwest::Client, reqwest::Error> {
    build_safe_http_client_with_options(None, None)
}

fn build_safe_http_client_with_options(
    pinned_origin: Option<OriginKey>,
    resolved: Option<(&str, &[SocketAddr])>,
) -> Result<reqwest::Client, reqwest::Error> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if let Some(ref expected) = pinned_origin {
            if origin_key(attempt.url()) != *expected {
                return attempt.error("cross-origin redirect blocked when custom auth header is set");
            }
        }
        match SafetyGuard::validate_public_url(attempt.url().as_str()) {
            Ok(_) => attempt.follow(),
            Err(err) => attempt.error(err),
        }
    });
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .dns_resolver(Arc::new(PublicDnsResolver))
        .redirect(policy);
    if let Some((domain, addrs)) = resolved {
        builder = builder.resolve_to_addrs(domain, addrs);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn redirect_to_loopback_is_blocked() {
        let secret_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let secret_addr = secret_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = secret_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nTOP_SECRET_LOCAL";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let redirect_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_addr = redirect_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = redirect_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{secret_addr}/secret\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = build_safe_http_client().unwrap();
        let res = client.get(format!("http://{redirect_addr}/")).send().await;
        assert!(
            res.is_err(),
            "expected SSRF redirect to loopback to be blocked, got: {res:?}"
        );
    }

    #[tokio::test]
    async fn redirect_to_metadata_is_blocked() {
        let redirect_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_addr = redirect_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = redirect_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let resp = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = build_safe_http_client().unwrap();
        let res = client.get(format!("http://{redirect_addr}/")).send().await;
        assert!(
            res.is_err(),
            "expected SSRF redirect to metadata IP to be blocked, got: {res:?}"
        );
    }

    #[tokio::test]
    async fn cross_origin_redirect_with_auth_header_is_blocked() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let leaked = Arc::new(AtomicBool::new(false));
        let leaked_clone = Arc::clone(&leaked);

        let other_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_addr = other_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = other_listener.accept().await {
                leaked_clone.store(true, Ordering::SeqCst);
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let origin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = origin_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{other_addr}/steal\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let origin_url = url::Url::parse(&format!("http://{origin_addr}/start")).unwrap();
        let client = build_safe_http_client_with_options(Some(origin_key(&origin_url)), None)
            .unwrap();
        let res = client
            .get(origin_url)
            .header("X-Custom-Auth", "secret-token")
            .send()
            .await;
        let err = res.expect_err("expected cross-origin redirect with auth header to fail");
        let debug_err = format!("{err:?}").to_ascii_lowercase();
        assert!(
            debug_err.contains("cross-origin"),
            "expected cross-origin error, got: {err:?}"
        );
        assert!(
            !leaked.load(Ordering::SeqCst),
            "custom auth header must not be redirected to another origin"
        );
    }

    #[tokio::test]
    async fn resolve_public_addrs_handles_ip_literals_without_dns() {
        let public_url = url::Url::parse("https://8.8.8.8/resolve").unwrap();
        let (domain, addrs) = resolve_public_addrs(&public_url).await.unwrap();
        assert!(domain.is_none());
        assert_eq!(addrs.len(), 1);
        assert_eq!(addrs[0].ip(), "8.8.8.8".parse::<std::net::IpAddr>().unwrap());

        let private_url = url::Url::parse("http://127.0.0.1:8080/secret").unwrap();
        assert!(resolve_public_addrs(&private_url).await.is_err());
    }
}
