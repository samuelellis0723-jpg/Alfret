use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use alfred_core::SafetyGuard;
use serde::{Deserialize, Serialize};

use super::guard::{VaultError, VaultGuard, SKIP_DIRS};

/// High-level status of the user's Obsidian vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStatus {
    pub path: String,
    pub exists: bool,
    pub note_count: usize,
    pub onboarding_pending: bool,
}

/// Summary metadata for a single markdown note in the vault tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultNoteSummary {
    pub path: String,
    pub name: String,
    pub tipo: String,
    pub estado: String,
    pub actualizado: String,
    pub size: u64,
}

/// Group of notes under a top-level vault folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultFolder {
    pub folder: String,
    pub notes: Vec<VaultNoteSummary>,
}

/// Full content of a read vault note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteContent {
    pub path: String,
    pub content: String,
}

/// Graph-first Obsidian vault reader and prompt builder.
#[derive(Debug, Clone)]
pub struct VaultService {
    vault_root: PathBuf,
    guard: VaultGuard,
}

impl VaultService {
    /// Creates a new `VaultService` rooted at `vault_root`.
    pub fn new(vault_root: impl Into<PathBuf>) -> Self {
        let root = vault_root.into();
        let guard = VaultGuard::new(root.clone());
        Self {
            vault_root: root,
            guard,
        }
    }

    /// Returns the vault root path.
    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    /// Returns existence, note count, and onboarding status for the vault.
    pub fn status(&self) -> VaultStatus {
        let path_str = self.vault_root.to_string_lossy().to_string();
        if !self.vault_root.is_dir() {
            return VaultStatus {
                path: path_str,
                exists: false,
                note_count: 0,
                onboarding_pending: false,
            };
        }
        let mut count = 0usize;
        collect_md_files(&self.vault_root, &self.vault_root, &mut |_, _| {
            count += 1;
        });
        VaultStatus {
            path: path_str,
            exists: true,
            note_count: count,
            onboarding_pending: self.is_onboarding_pending(),
        }
    }

    /// Lists all non-secret markdown notes grouped by top-level folder.
    pub fn list_tree(&self) -> Result<Vec<VaultFolder>, VaultError> {
        if !self.vault_root.is_dir() {
            return Ok(Vec::new());
        }
        let mut groups: BTreeMap<String, Vec<VaultNoteSummary>> = BTreeMap::new();
        collect_md_files(&self.vault_root, &self.vault_root, &mut |abs, rel| {
            let folder = match rel.split_once('/') {
                Some((top, _)) => top.to_string(),
                None => "Raíz".to_string(),
            };
            let head = fs::read_to_string(abs)
                .map(|s| s.chars().take(800).collect::<String>())
                .unwrap_or_default();
            let size = fs::metadata(abs).map(|m| m.len()).unwrap_or(0);
            let fm = parse_frontmatter(&head);
            let name = abs
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            groups.entry(folder).or_default().push(VaultNoteSummary {
                path: rel.to_string(),
                name,
                tipo: fm.get("tipo").cloned().unwrap_or_default(),
                estado: fm.get("estado").cloned().unwrap_or_default(),
                actualizado: fm.get("actualizado").cloned().unwrap_or_default(),
                size,
            });
        });

        let mut folders: Vec<VaultFolder> = groups
            .into_iter()
            .map(|(folder, mut notes)| {
                notes.sort_by(|a, b| a.path.cmp(&b.path));
                VaultFolder { folder, notes }
            })
            .collect();

        folders.sort_by(|a, b| {
            let ka = if a.folder == "Raíz" {
                String::new()
            } else {
                a.folder.to_ascii_lowercase()
            };
            let kb = if b.folder == "Raíz" {
                String::new()
            } else {
                b.folder.to_ascii_lowercase()
            };
            ka.cmp(&kb)
        });

        Ok(folders)
    }

    /// Reads a note by relative path after validating confinement via `VaultGuard`.
    pub fn read_note(&self, rel: &str) -> Result<NoteContent, VaultError> {
        let (target, rel_norm) = self.guard.normalize_note_path(rel)?;
        if !target.is_file() {
            return Err(VaultError::NotFound(rel_norm));
        }
        let content = fs::read_to_string(&target)?;
        Ok(NoteContent {
            path: rel_norm,
            content,
        })
    }

    /// Returns `true` if `10-Usuario/{Perfil,Metas,Preferencias}.md` still indicate
    /// that the initial onboarding interview has not been completed.
    pub fn is_onboarding_pending(&self) -> bool {
        let files = [
            "10-Usuario/Perfil.md",
            "10-Usuario/Metas.md",
            "10-Usuario/Preferencias.md",
        ];
        for rel in files {
            let path = self.vault_root.join(rel);
            if let Ok(text) = fs::read_to_string(&path) {
                let lower = text.to_ascii_lowercase();
                if lower.contains("entrevista inicial")
                    || lower.contains("pendiente de entrevista")
                    || lower.contains("estado: parcial")
                {
                    return true;
                }
            }
        }
        false
    }

    /// Builds a graph-first system prompt: loads `SOUL.md`, `Inicio.md`, `10-Usuario/`,
    /// and opens `Resumen.md` + `Pendientes.md` for any active project under `20-Proyectos/`
    /// mentioned in `query`.
    pub fn build_system_prompt(
        &self,
        query: &str,
        active_skills_summary: &str,
        sources_prompt: &str,
    ) -> Result<String, VaultError> {
        let mut sections = Vec::new();

        for (label, rel) in [
            ("SOUL", "SOUL.md"),
            ("Inicio", "Inicio.md"),
            ("Perfil", "10-Usuario/Perfil.md"),
            ("Metas", "10-Usuario/Metas.md"),
            ("Preferencias", "10-Usuario/Preferencias.md"),
        ] {
            if let Ok(note) = self.read_note(rel) {
                sections.push(format!("## {label} ({})\n{}", note.path, note.content.trim()));
            }
        }

        // On-demand project loading from 20-Proyectos/<Proyecto>/
        let projects_dir = self.vault_root.join("20-Proyectos");
        if projects_dir.is_dir() && !query.trim().is_empty() {
            let query_lower = query.to_ascii_lowercase();
            let mut entries: Vec<PathBuf> = fs::read_dir(&projects_dir)?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            entries.sort();

            for dir in entries {
                let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                if query_mentions_project(&query_lower, &name.to_ascii_lowercase()) {
                    for doc in ["Resumen.md", "Pendientes.md"] {
                        let rel = format!("20-Proyectos/{name}/{doc}");
                        if let Ok(note) = self.read_note(&rel) {
                            sections.push(format!(
                                "## Proyecto {name} — {doc}\n{}",
                                note.content.trim()
                            ));
                        }
                    }
                }
            }
        }

        if self.is_onboarding_pending() {
            sections.push(
                "## Entrevista inicial pendiente\n\
                El perfil del usuario aún está incompleto. Durante la conversación, haz UNA pregunta \
                a la vez de forma natural para conocer su contexto personal, metas y rutinas/horarios, \
                y propón guardar las respuestas en 10-Usuario/."
                    .to_string(),
            );
        }

        if !active_skills_summary.trim().is_empty() {
            sections.push(format!("## Skills activas\n{}", active_skills_summary.trim()));
        }

        if !sources_prompt.trim().is_empty() {
            sections.push(format!("## Fuentes conectadas\n{}", sources_prompt.trim()));
        }

        Ok(sections.join("\n\n"))
    }
}

fn query_mentions_project(query_lower: &str, project_lower: &str) -> bool {
    if project_lower.is_empty() {
        return false;
    }
    if project_lower.len() >= 3 {
        return query_lower.contains(project_lower);
    }
    query_lower
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .any(|tok| tok == project_lower)
}

fn collect_md_files(root: &Path, dir: &Path, cb: &mut impl FnMut(&Path, &str)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if SKIP_DIRS.contains(&name) || SafetyGuard::looks_secret(name) {
            continue;
        }
        if path.is_dir() {
            collect_md_files(root, &path, cb);
        } else if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                cb(&path, &rel_str);
            }
        }
    }
}

pub(crate) fn parse_frontmatter(text: &str) -> BTreeMap<String, String> {
    let mut meta = BTreeMap::new();
    let Some(rest) = text.strip_prefix("---") else {
        return meta;
    };
    let Some(end) = rest.find("\n---") else {
        return meta;
    };
    for line in rest[..end].lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if !key.is_empty() {
                meta.insert(key, val);
            }
        }
    }
    meta
}
