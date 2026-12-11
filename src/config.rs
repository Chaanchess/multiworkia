//! Configuración persistente (~/Library/Application Support/multiworkia/config.json en macOS).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Agent {
    pub name: String,
    pub command: String,
    /// Comando para reanudar la última conversación al restaurar la sesión (vacío = `command`).
    #[serde(default)]
    pub resume_command: String,
    /// Parámetro para dar acceso a carpetas extra (Claude y Copilot: `--add-dir`). Vacío = no admite.
    #[serde(default = "default_add_dir_flag")]
    pub add_dir_flag: String,
}

fn default_add_dir_flag() -> String {
    "--add-dir".into()
}

/// Espacio de trabajo: varias carpetas (la primera es la principal) para que un agente trabaje en todas.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct Workspace {
    pub name: String,
    pub folders: Vec<PathBuf>,
}

/// Worktree de git creado por la app para una pestaña.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WorktreeInfo {
    /// Raíz del repositorio original.
    pub repo_root: PathBuf,
    /// Carpeta del worktree.
    pub path: PathBuf,
    pub branch: String,
    /// Rama de la que partió (donde se fusionará).
    pub base_branch: String,
    /// Worktree de revisión de una PR (no se fusiona; solo se elimina).
    #[serde(default)]
    pub review: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedTab {
    pub title: Option<String>,
    pub cwd: PathBuf,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub extra_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub worktrees: Vec<WorktreeInfo>,
    #[serde(default)]
    pub show_changes: bool,
    #[serde(default)]
    pub show_files: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub font_size: f32,
    /// Shell a usar; vacío = $SHELL.
    pub shell: String,
    pub option_as_meta: bool,
    pub agents: Vec<Agent>,
    pub recent_projects: Vec<PathBuf>,
    pub workspaces: Vec<Workspace>,
    /// Dónde abre ⌘T las pestañas nuevas: "ask" (preguntar), "current" (carpeta actual) o "home".
    pub new_tab_location: String,
    /// Carpetas donde buscar los repos de las PRs a revisar (se miran sus hijos y nietos).
    pub project_dirs: Vec<PathBuf>,
    /// Agente que revisa las PRs (nombre de la lista de agentes).
    pub review_agent: String,
    /// Agente que crea el revisor cuando el proyecto no tiene uno.
    pub bootstrap_agent: String,
    /// Skill de Copilot que revisa una PR (`/<skill> <ID>`).
    pub review_skill: String,
    /// Proyecto cuya arquitectura de Copilot sirve de ejemplo al crear la de otro.
    pub review_reference_repo: PathBuf,
    /// Texto que se envía a Copilot para revisar. Marcadores: {skill}, {id}, {url}.
    pub review_command_template: String,

    pub notify_desktop: bool,
    pub notify_sound: bool,
    pub bounce_dock: bool,
    /// Avisar también si la pestaña está visible y la ventana tiene el foco.
    pub notify_active_tab: bool,
    /// Avisar cuando termine un comando largo en una pestaña sin agente.
    pub notify_long_commands: bool,
    pub sound_done: String,
    pub sound_approval: String,
    /// Segundos sin salida para dar por terminado un trabajo detectado por actividad.
    pub idle_secs: f32,
    /// Duración mínima de actividad para avisar cuando termina un comando "normal".
    pub min_work_secs: f32,
    /// Expresiones regulares (sin distinguir mayúsculas) que indican que se pide aprobación.
    pub approval_patterns: Vec<String>,
    /// Expresiones regulares que indican que un agente está trabajando.
    pub working_patterns: Vec<String>,

    pub restore_session: bool,
    pub session: Vec<SavedTab>,
    pub changes_panel_width: f32,
    pub explorer_width: f32,
    pub show_changes_panel: bool,
}

pub fn default_approval_patterns() -> Vec<String> {
    [
        // Claude Code
        r"do you want to (proceed|make this edit|create|run|allow|apply|overwrite|delete|fetch|use)",
        r"yes, and don'?t ask again",
        r"❯\s*1\.\s*yes",
        // GitHub Copilot CLI y genéricos
        r"allow (this|once|always|for this session)",
        r"approve (this|the) (command|tool|action|change)",
        r"(confirm|permission) (to run|required|needed)",
        r"waiting for (your )?(approval|confirmation|permission)",
        r"\((y/n|yes/no)\)\s*\??\s*$",
        r"\[(y/n|y/N|Y/n)\]\s*\??\s*$",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

pub fn default_working_patterns() -> Vec<String> {
    [r"esc to interrupt", r"esc to cancel", r"ctrl\+c to (interrupt|cancel)"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            shell: String::new(),
            option_as_meta: false,
            agents: vec![
                Agent {
                    name: "Claude".into(),
                    command: "claude".into(),
                    resume_command: "claude --continue".into(),
                    add_dir_flag: default_add_dir_flag(),
                },
                Agent {
                    name: "Copilot".into(),
                    command: "copilot".into(),
                    resume_command: "copilot --continue".into(),
                    add_dir_flag: default_add_dir_flag(),
                },
            ],
            recent_projects: vec![],
            workspaces: vec![],
            new_tab_location: "ask".into(),
            project_dirs: dirs::home_dir().map(|h| vec![h.join("proyectos")]).unwrap_or_default(),
            review_agent: "Copilot".into(),
            bootstrap_agent: "Claude".into(),
            review_skill: "review-pr-bb".into(),
            review_command_template: "/{skill} {id}".into(),
            review_reference_repo: dirs::home_dir().map(|h| h.join("proyectos").join("sca-asyb-uxui")).unwrap_or_default(),
            notify_desktop: true,
            notify_sound: true,
            bounce_dock: true,
            notify_active_tab: false,
            notify_long_commands: true,
            sound_done: "Glass".into(),
            sound_approval: "Funk".into(),
            idle_secs: 4.0,
            min_work_secs: 10.0,
            approval_patterns: default_approval_patterns(),
            working_patterns: default_working_patterns(),
            restore_session: true,
            session: vec![],
            changes_panel_width: 560.0,
            explorer_width: 260.0,
            show_changes_panel: false,
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("multiworkia").join("config.json"))
    }

    /// Si existe la configuración de la versión anterior (Cafetera), la mueve a la nueva carpeta.
    fn migrate_from_cafetera() {
        let Some(base) = dirs::config_dir() else { return };
        let (old, new) = (base.join("cafetera"), base.join("multiworkia"));
        if old.join("config.json").is_file() && !new.exists() {
            let _ = std::fs::rename(&old, &new);
        }
    }

    pub fn load() -> Self {
        Self::migrate_from_cafetera();
        let Some(path) = Self::path() else { return Self::default() };
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                eprintln!("config.json inválido ({e}); uso valores por defecto");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn push_recent(&mut self, dir: PathBuf) {
        self.recent_projects.retain(|d| d != &dir);
        self.recent_projects.insert(0, dir);
        self.recent_projects.truncate(15);
    }

    pub fn workspace(&self, name: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.name == name)
    }

    pub fn shell(&self) -> Option<String> {
        let s = self.shell.trim();
        (!s.is_empty()).then(|| s.to_string())
    }
}

/// Añade `"preferredNotifChannel": "terminal_bell"` a ~/.claude/settings.json conservando el resto.
pub fn enable_claude_terminal_bell() -> Result<PathBuf, String> {
    let path = dirs::home_dir().ok_or("No encuentro la carpeta de usuario")?.join(".claude").join("settings.json");
    let mut value: serde_json::Value = match std::fs::read_to_string(&path) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text)
            .map_err(|e| format!("{} no es JSON válido ({e}); no lo toco", path.display()))?,
        _ => serde_json::json!({}),
    };
    let obj = value.as_object_mut().ok_or("settings.json no es un objeto JSON")?;
    obj.insert("preferredNotifChannel".into(), serde_json::Value::String("terminal_bell".into()));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    std::fs::write(&path, text + "\n").map_err(|e| e.to_string())?;
    Ok(path)
}
