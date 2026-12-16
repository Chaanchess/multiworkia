//! Ventana principal: pestañas, lanzador, avisos, panel de cambios, ☕ y ajustes.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key, KeyboardShortcut, Layout, Modifiers, Pos2, Rect,
    RichText, Sense, Shape, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use crate::attention::{Alert, Inputs, Patterns, TabStatus, Tracker};
use crate::caffeine::Caffeine;
use crate::changes::{ChangesPanel, PanelRequest};
use crate::explorer::{Explorer, ExplorerRequest};
use crate::config::{Agent, Config, SavedTab, Workspace, WorktreeInfo, default_approval_patterns, default_working_patterns};
use crate::git;
use crate::notify;
use crate::pr::{self, PrRef};
use crate::term::session::{SpawnOptions, TermSession, display_dir};
use crate::term::view::{self, ViewOptions, ViewState};
use crate::theme;

pub struct Tab {
    pub id: u64,
    pub session: TermSession,
    view: ViewState,
    pub tracker: Tracker,
    pub custom_title: Option<String>,
    /// Nombre del agente con el que se abrió (Claude, Copilot…).
    pub agent: Option<String>,
    pub initial_cwd: PathBuf,
    /// Carpetas extra a las que tiene acceso el agente (espacio de trabajo o añadidas a mano).
    pub extra_dirs: Vec<PathBuf>,
    pub workspace: Option<String>,
    /// Worktrees creados para esta pestaña.
    pub worktrees: Vec<WorktreeInfo>,
    /// Panel de cambios abierto en esta pestaña.
    pub show_changes: bool,
    /// Árbol de ficheros abierto en esta pestaña.
    pub show_files: bool,
    seen_since: Option<Instant>,
    /// Rama y número de cambios, actualizados en segundo plano.
    git: std::sync::Arc<std::sync::Mutex<git::GitSummary>>,
    git_inflight: std::sync::Arc<std::sync::atomic::AtomicBool>,
    git_polled: Option<Instant>,
    /// Pestaña de revisión de una PR (para avisar cuando esté el informe).
    pub review: Option<ReviewTab>,
    /// Claude está creando el agente revisor; al terminar se lanza Copilot.
    handoff: Option<Handoff>,
    handoff_checked: Option<Instant>,
}

#[derive(Clone)]
pub struct ReviewTab {
    pub pr: PrRef,
}

/// Claude está creando la arquitectura de Copilot; cuando exista la skill se lanza la revisión.
#[derive(Clone)]
struct Handoff {
    pr: PrRef,
    repo_root: PathBuf,
    /// Comentarios adicionales para la revisión, que se pasan a Copilot en el relevo.
    notes: String,
}

struct PrDialog {
    url: String,
    /// Comentarios adicionales para el agente revisor.
    notes: String,
    pr: Option<PrRef>,
    searched: Option<PrRef>,
    search_job: Option<git::Job<Vec<PathBuf>>>,
    candidates: Vec<PathBuf>,
    repo: Option<PathBuf>,
    loaded_repo: Option<PathBuf>,
    /// SKILL.md de la skill de revisión, si el proyecto la tiene.
    skill: Option<PathBuf>,
    error: Option<String>,
}

impl Tab {
    fn dir(&self) -> PathBuf {
        self.session.current_dir().unwrap_or_else(|| self.initial_cwd.clone())
    }

    /// Carpeta principal + carpetas extra (para el panel de cambios).
    fn all_dirs(&self) -> Vec<PathBuf> {
        let mut v = vec![self.dir()];
        for d in &self.extra_dirs {
            if !v.contains(d) {
                v.push(d.clone());
            }
        }
        v
    }

    pub fn title(&self) -> String {
        if let Some(t) = &self.custom_title {
            return t.clone();
        }
        let base = match &self.workspace {
            Some(ws) => ws.clone(),
            None => {
                let dir = self.dir();
                dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| display_dir(&dir))
            }
        };
        match &self.agent {
            Some(a) => format!("{a} · {base}"),
            None => base,
        }
    }

    pub fn git(&self) -> git::GitSummary {
        self.git.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Texto de rama para mostrar: "⎇ main ↑2 ↓1", "⎇ feature/x · local" (sin subir),
    /// o "🌿 rama" si es un worktree de la app.
    pub fn branch_label(&self) -> Option<String> {
        let g = self.git();
        let b = g.branch?;
        let wt = self.worktrees.iter().any(|w| w.branch == b);
        let mut s = if wt { format!("🌿 {b}") } else { format!("⎇ {b}") };
        match g.upstream {
            None if !b.starts_with("HEAD@") => s.push_str(" · local"),
            Some((_, ahead, behind)) => {
                if ahead > 0 {
                    s.push_str(&format!(" ↑{ahead}"));
                }
                if behind > 0 {
                    s.push_str(&format!(" ↓{behind}"));
                }
            }
            _ => {}
        }
        Some(s)
    }

    /// Explicación para el tooltip de la rama.
    pub fn branch_tooltip(&self) -> String {
        let g = self.git();
        match (&g.branch, &g.upstream) {
            (Some(b), None) if b.starts_with("HEAD@") => "Sin rama (HEAD desacoplado)".into(),
            (Some(_), None) => "Rama solo local: todavía no está en el remoto (git push -u origin <rama>)".into(),
            (Some(_), Some((up, a, b))) => format!("Sigue a {up} · {a} commit(s) por subir · {b} por bajar"),
            _ => "No es un repositorio git".into(),
        }
    }

    /// Refresca rama y cambios en segundo plano cada `every`.
    fn poll_git(&mut self, ctx: &egui::Context, every: Duration) {
        use std::sync::atomic::Ordering as O;
        if self.git_polled.is_some_and(|t| t.elapsed() < every) || self.git_inflight.swap(true, O::Relaxed) {
            return;
        }
        self.git_polled = Some(Instant::now());
        let dirs = self.all_dirs();
        let slot = self.git.clone();
        let flag = self.git_inflight.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let sum = git::summary(&dirs);
            let changed = slot.lock().map(|mut g| {
                let c = *g != sum;
                *g = sum;
                c
            });
            flag.store(false, O::Relaxed);
            if changed.unwrap_or(false) {
                ctx.request_repaint();
            }
        });
    }

    fn launch(&self) -> Launch {
        Launch {
            cwd: self.dir(),
            agent: self.agent.clone(),
            title: self.custom_title.clone(),
            extra_dirs: self.extra_dirs.clone(),
            workspace: self.workspace.clone(),
            worktrees: self.worktrees.clone(),
            show_changes: self.show_changes,
            show_files: self.show_files,
            resume: false,
            ..Default::default()
        }
    }

    fn program_title(&self) -> Option<String> {
        self.session.shared.title.lock().unwrap().clone().filter(|t| !t.trim().is_empty())
    }
}

/// Todo lo necesario para abrir una pestaña.
#[derive(Clone, Default)]
pub struct Launch {
    pub cwd: PathBuf,
    pub agent: Option<String>,
    pub title: Option<String>,
    pub extra_dirs: Vec<PathBuf>,
    pub workspace: Option<String>,
    pub worktrees: Vec<WorktreeInfo>,
    pub show_changes: bool,
    pub show_files: bool,
    /// Usar el comando de "reanudar" del agente (al restaurar la sesión).
    pub resume: bool,
    /// Comando concreto a lanzar (en lugar del comando normal del agente).
    pub command: Option<String>,
    pub env: Vec<(String, String)>,
    pub review: Option<ReviewTab>,
    handoff: Option<Handoff>,
}

/// Pone una ruta entre comillas simples para el shell.
pub fn shell_quote(p: &std::path::Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
}

/// Comando completo de un agente, con `--add-dir` para cada carpeta extra.
pub fn agent_command(agent: &Agent, extra_dirs: &[PathBuf], resume: bool) -> String {
    let base = if resume && !agent.resume_command.trim().is_empty() { &agent.resume_command } else { &agent.command };
    let mut cmd = base.trim().to_string();
    if !agent.add_dir_flag.trim().is_empty() {
        for d in extra_dirs {
            cmd.push_str(&format!(" {} {}", agent.add_dir_flag.trim(), shell_quote(d)));
        }
    }
    cmd
}

struct WorktreeDialog {
    dirs: Vec<PathBuf>,
    /// Raíces de los repos implicados (calculadas al abrir el diálogo).
    repos: Vec<PathBuf>,
    agent: Option<String>,
    workspace: Option<String>,
    branch: String,
    error: Option<String>,
}

struct RemoveWorktreeDialog {
    /// El worktree pulsado y los de la misma sesión en otros repos (misma rama).
    infos: Vec<WorktreeInfo>,
    dirty: bool,
    ahead: usize,
    delete_branch: bool,
}

/// Dos pestañas vistas a la vez, una al lado de la otra.
struct Split {
    left: u64,
    right: u64,
    /// Fracción del ancho para el panel izquierdo.
    ratio: f32,
}

#[derive(Clone, PartialEq)]
enum PaletteMode {
    Commands,
    /// Elegir dónde abrir una pestaña nueva (con el agente indicado).
    NewTab { agent: Option<String> },
}

struct WorkspaceEditor {
    list: Vec<Workspace>,
    selected: usize,
}

#[derive(Clone)]
enum Action {
    NewTab { cwd: Option<PathBuf>, agent: Option<String> },
    OpenWorkspace { name: String, agent: Option<String>, worktree: bool },
    /// Abre el diálogo para crear worktree(s) de las carpetas de la pestaña actual.
    NewWorktree { agent: Option<String> },
    OpenWorkspaceManager,
    AddDirToTab(usize),
    /// ⌘T / ⌘⇧N: según el ajuste, pregunta dónde o abre directamente.
    NewTabShortcut { agent: Option<String> },
    ToggleSplit,
    SplitWith(usize),
    Unsplit,
    OpenInCode(usize),
    /// Mueve la pestaña `from` a la posición `to`.
    MoveTab { from: usize, to: usize },
    ReviewPr,
    MergeWorktree(WorktreeInfo),
    RemoveWorktree(WorktreeInfo),
    PickFolder { agent: Option<String> },
    Select(usize),
    Close(usize),
    CloseForce(usize),
    CloseOthers(usize),
    Duplicate(usize),
    StartRename(usize),
    Restart(usize),
    ToggleCaffeine,
    ToggleChanges,
    ToggleFiles,
    OpenSettings,
    NextPending,
    ClearScrollback,
    FontDelta(f32),
    FontReset,
    OpenPalette,
}

struct Toast {
    tab_id: u64,
    title: String,
    text: String,
    approval: bool,
    until: Instant,
}

struct SettingsDraft {
    cfg: Config,
    approval: String,
    working: String,
    message: Option<(String, bool)>,
}

pub struct App {
    cfg: Config,
    patterns: Patterns,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    caffeine: Caffeine,
    changes: ChangesPanel,
    explorer: Explorer,
    settings: Option<SettingsDraft>,
    renaming: Option<(u64, String)>,
    confirm_close: Option<u64>,
    focus_terminal: bool,
    last_tick: Instant,
    toasts: Vec<Toast>,
    window_focused: bool,
    palette: Option<(String, usize)>,
    pending_actions: Vec<Action>,
    error: Option<String>,
    /// Último tamaño de la rejilla de la terminal (columnas, filas).
    grid: Option<(u16, u16)>,
    last_title: String,
    worktree_dialog: Option<WorktreeDialog>,
    remove_dialog: Option<RemoveWorktreeDialog>,
    ws_editor: Option<WorkspaceEditor>,
    info: Option<String>,
    split: Option<Split>,
    /// Pestaña que se está arrastrando en la barra para cambiarla de sitio.
    tab_drag: Option<u64>,
    /// Pestaña que estaba activa antes de la actual (para ⌘D).
    prev_active: Option<u64>,
    palette_mode: PaletteMode,
    pr_dialog: Option<PrDialog>,
}

/// Consume un atajo comparando tanto la tecla lógica como la física: en teclados no ingleses
/// ⌘⇧1 puede llegar como "!" y ⌘⇧] como otra tecla.
fn consume_shortcut(ctx: &egui::Context, sc: &KeyboardShortcut, exact: bool) -> bool {
    ctx.input_mut(|i| {
        let mut hit = false;
        i.events.retain(|e| {
            if hit {
                return true;
            }
            if let egui::Event::Key { key, physical_key, pressed: true, modifiers, .. } = e {
                let key_ok = *key == sc.logical_key || *physical_key == Some(sc.logical_key);
                let mods_ok = if exact {
                    modifiers.matches_exact(sc.modifiers)
                } else {
                    modifiers.matches_logically(sc.modifiers)
                };
                if key_ok && mods_ok {
                    hit = true;
                    return false;
                }
            }
            true
        });
        hit
    })
}

fn shortcut(key: Key, shift: bool) -> KeyboardShortcut {
    let mut m = if cfg!(target_os = "macos") { Modifiers::MAC_CMD } else { Modifiers::CTRL | Modifiers::SHIFT };
    if shift {
        m = m | Modifiers::SHIFT;
    }
    KeyboardShortcut::new(m, key)
}

pub fn kbd(key: Key, shift: bool) -> String {
    let base = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+Shift+" };
    let shift = if shift && cfg!(target_os = "macos") { "⇧" } else { "" };
    let k = match key {
        Key::OpenBracket => "[".to_string(),
        Key::CloseBracket => "]".to_string(),
        Key::Comma => ",".to_string(),
        Key::Equals => "+".to_string(),
        Key::Minus => "-".to_string(),
        other => other.name().to_string(),
    };
    format!("{shift}{base}{k}")
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_style(&cc.egui_ctx);
        let cfg = Config::load();
        let patterns = Patterns::from_config(&cfg);
        let mut app = Self {
            patterns,
            tabs: vec![],
            active: 0,
            next_id: 1,
            caffeine: Caffeine::default(),
            changes: ChangesPanel::default(),
            explorer: Explorer::default(),
            settings: None,
            renaming: None,
            confirm_close: None,
            focus_terminal: true,
            last_tick: Instant::now(),
            toasts: vec![],
            window_focused: true,
            palette: None,
            pending_actions: vec![],
            error: None,
            grid: None,
            last_title: String::new(),
            worktree_dialog: None,
            remove_dialog: None,
            ws_editor: None,
            info: None,
            split: None,
            tab_drag: None,
            prev_active: None,
            palette_mode: PaletteMode::Commands,
            pr_dialog: None,
            cfg,
        };
        app.changes.auto_refresh = true;
        if app.cfg.restore_session && !app.cfg.session.is_empty() {
            for saved in app.cfg.session.clone() {
                let cwd = if saved.cwd.is_dir() { saved.cwd.clone() } else { home() };
                let agent = saved.agent.filter(|n| app.agent(n).is_some());
                app.spawn(&cc.egui_ctx, Launch {
                    cwd,
                    agent,
                    title: saved.title,
                    extra_dirs: saved.extra_dirs.into_iter().filter(|d| d.is_dir()).collect(),
                    workspace: saved.workspace,
                    worktrees: saved.worktrees.into_iter().filter(|w| w.path.is_dir()).collect(),
                    show_changes: saved.show_changes,
                    show_files: saved.show_files,
                    resume: true,
                    ..Default::default()
                });
            }
            app.active = 0;
        }
        if app.tabs.is_empty() {
            app.spawn(&cc.egui_ctx, Launch { cwd: home(), ..Default::default() });
        }
        app
    }

    fn select(&mut self, i: usize) {
        if i < self.tabs.len() {
            if i != self.active {
                self.prev_active = self.tabs.get(self.active).map(|t| t.id);
            }
            self.active = i;
            self.focus_terminal = true;
        }
    }

    /// Índices (izquierda, derecha) si la pestaña activa forma parte de la pantalla dividida.
    fn split_panes(&self) -> Option<(usize, usize)> {
        let sp = self.split.as_ref()?;
        let l = self.tabs.iter().position(|t| t.id == sp.left)?;
        let r = self.tabs.iter().position(|t| t.id == sp.right)?;
        (self.active == l || self.active == r).then_some((l, r))
    }

    fn split_partner(&self) -> Option<usize> {
        self.split_panes().map(|(l, r)| if self.active == l { r } else { l })
    }

    fn changes_visible(&self) -> bool {
        self.tabs.get(self.active).is_some_and(|t| t.show_changes)
    }

    fn agent(&self, name: &str) -> Option<&Agent> {
        self.cfg.agents.iter().find(|a| a.name == name)
    }

    fn spawn(&mut self, ctx: &egui::Context, l: Launch) {
        let id = self.next_id;
        self.next_id += 1;
        let command = l.command.clone().or_else(|| {
            l.agent.as_deref().and_then(|n| self.agent(n)).map(|a| agent_command(a, &l.extra_dirs, l.resume))
        });
        let opts = SpawnOptions {
            cwd: l.cwd.clone(),
            shell: self.cfg.shell(),
            startup_command: command,
            tab_id: id,
            size: self.grid,
            env: l.env.clone(),
        };
        match TermSession::spawn(opts, ctx.clone()) {
            Ok(session) => {
                let is_agent = l.agent.is_some();
                let cwd = l.cwd.clone();
                self.tabs.push(Tab {
                    id,
                    session,
                    view: ViewState::default(),
                    tracker: Tracker::new(is_agent),
                    custom_title: l.title,
                    agent: l.agent,
                    initial_cwd: l.cwd,
                    extra_dirs: l.extra_dirs,
                    workspace: l.workspace,
                    worktrees: l.worktrees,
                    show_changes: l.show_changes,
                    show_files: l.show_files,
                    seen_since: None,
                    git: Default::default(),
                    git_inflight: Default::default(),
                    git_polled: None,
                    review: l.review,
                    handoff: l.handoff,
                    handoff_checked: None,
                });
                self.active = self.tabs.len() - 1;
                self.focus_terminal = true;
                if cwd != home() && self.tabs.last().is_some_and(|t| t.worktrees.is_empty()) {
                    self.cfg.push_recent(cwd);
                }
            }
            Err(e) => self.error = Some(format!("No se pudo abrir la terminal: {e}")),
        }
    }

    fn new_tab(&mut self, ctx: &egui::Context, cwd: Option<PathBuf>, agent: Option<String>) {
        let cwd = cwd
            .or_else(|| self.tabs.get(self.active).map(|t| t.dir()))
            .filter(|p| p.is_dir())
            .unwrap_or_else(home);
        self.spawn(ctx, Launch { cwd, agent, ..Default::default() });
    }

    fn open_workspace(&mut self, ctx: &egui::Context, name: &str, agent: Option<String>, worktree: bool) {
        let Some(ws) = self.cfg.workspace(name).cloned() else { return };
        let folders: Vec<PathBuf> = ws.folders.iter().filter(|f| f.is_dir()).cloned().collect();
        if folders.is_empty() {
            self.error = Some(format!("Ninguna carpeta del espacio «{name}» existe"));
            return;
        }
        if worktree {
            self.open_worktree_dialog(folders, agent, Some(ws.name));
            return;
        }
        self.spawn(ctx, Launch {
            cwd: folders[0].clone(),
            agent,
            extra_dirs: folders[1..].to_vec(),
            workspace: Some(ws.name),
            ..Default::default()
        });
    }

    fn open_worktree_dialog(&mut self, dirs: Vec<PathBuf>, agent: Option<String>, workspace: Option<String>) {
        let who = agent.clone().unwrap_or_else(|| "tarea".into()).to_lowercase();
        let stamp = std::process::Command::new("date")
            .arg("+%m%d-%H%M")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "nueva".into());
        let mut repos: Vec<PathBuf> = vec![];
        for d in &dirs {
            if let Some(r) = git::repo_root(d)
                && !repos.contains(&r)
            {
                repos.push(r);
            }
        }
        self.worktree_dialog = Some(WorktreeDialog {
            dirs,
            repos,
            agent,
            workspace,
            branch: format!("ia/{who}-{stamp}"),
            error: None,
        });
    }

    /// Crea un worktree por cada repo de `dirs` (misma rama en todos) y abre la pestaña.
    fn create_worktrees_and_open(&mut self, ctx: &egui::Context) {
        let Some(d) = self.worktree_dialog.as_mut() else { return };
        let branch = d.branch.trim().to_string();
        let mut created: Vec<WorktreeInfo> = vec![];
        let mut mapped: Vec<PathBuf> = vec![];
        let mut failure: Option<String> = None;
        for dir in &d.dirs {
            match git::repo_root(dir) {
                Some(root) => {
                    if !git::valid_branch_name(&root, &branch) {
                        failure = Some(format!("«{branch}» no es un nombre de rama válido"));
                        break;
                    }
                    let info = match created.iter().find(|w| w.repo_root == root) {
                        Some(w) => w.clone(),
                        None => match git::create_worktree(&root, &branch) {
                            Ok(w) => {
                                created.push(w.clone());
                                w
                            }
                            Err(e) => {
                                failure = Some(e);
                                break;
                            }
                        },
                    };
                    let rel = dir.strip_prefix(&root).unwrap_or(std::path::Path::new(""));
                    mapped.push(if rel.as_os_str().is_empty() { info.path.clone() } else { info.path.join(rel) });
                }
                None => mapped.push(dir.clone()),
            }
        }
        if failure.is_none() && created.is_empty() {
            failure = Some("Ninguna de las carpetas es un repositorio git con commits".into());
        }
        if let Some(e) = failure {
            // Deshacemos lo que se hubiera creado.
            for w in &created {
                let _ = git::remove_worktree(w, true);
            }
            d.error = Some(e);
            return;
        }
        let d = self.worktree_dialog.take().unwrap();
        self.spawn(ctx, Launch {
            cwd: mapped[0].clone(),
            agent: d.agent,
            extra_dirs: mapped[1..].to_vec(),
            workspace: d.workspace,
            worktrees: created,
            show_changes: true,
            ..Default::default()
        });
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let mut tab = self.tabs.remove(idx);
        tab.session.kill();
        if self.split.as_ref().is_some_and(|s| s.left == tab.id || s.right == tab.id) {
            self.split = None;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        } else if idx < self.active {
            self.active -= 1;
        }
        self.focus_terminal = true;
    }

    fn save_session(&mut self) {
        self.cfg.session = self
            .tabs
            .iter()
            .map(|t| SavedTab {
                title: t.custom_title.clone(),
                cwd: t.dir(),
                agent: t.agent.clone(),
                extra_dirs: t.extra_dirs.clone(),
                workspace: t.workspace.clone(),
                worktrees: t.worktrees.clone(),
                show_changes: t.show_changes,
                show_files: t.show_files,
            })
            .collect();
        self.cfg.save();
    }

    // --------------------------------------------------------------------------------------
    // Avisos

    fn tick(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if now - self.last_tick < Duration::from_millis(250) {
            return;
        }
        self.last_tick = now;
        let mut alerts = vec![];
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.session.tick_sync_timeout();
            tab.session.poll_cwd(Duration::from_secs(if i == self.active { 2 } else { 8 }));
            // Tras pulsar Enter (p. ej. `git checkout -b …`) se refresca casi al momento.
            let every = if i != self.active {
                Duration::from_secs(10)
            } else if tab.session.shared.since_enter() < Duration::from_secs(6) {
                Duration::from_millis(700)
            } else {
                Duration::from_secs(3)
            };
            tab.poll_git(ctx, every);
            let exited = tab.session.is_exited();
            let tail = if exited { String::new() } else { tab.session.screen_tail(16) };
            let signal = self.patterns.classify(&tail);
            let shared = &tab.session.shared;
            let osc = std::mem::take(&mut *shared.osc_notifications.lock().unwrap());
            let inputs = Inputs {
                now,
                exited,
                signal,
                since_last_output: shared.since_last_output(),
                burst: shared.burst_duration(),
                bell_count: shared.bell_count.load(Ordering::Relaxed),
                osc_messages: osc,
            };
            if let Some(a) = tab.tracker.tick(inputs, &self.cfg) {
                alerts.push((i, a));
            }
            // "Terminado" se considera visto tras un momento con la pestaña delante.
            let visible = i == self.active && self.window_focused;
            if visible {
                let since = *tab.seen_since.get_or_insert(now);
                if now - since > Duration::from_millis(800) {
                    tab.tracker.mark_seen();
                }
            } else {
                tab.seen_since = None;
            }
        }
        for (i, a) in alerts {
            self.fire(ctx, i, a);
        }
        self.check_reviews(ctx, now);
        // Al mirar una pestaña desaparece su aviso emergente.
        let viewing = self.window_focused.then(|| self.tabs.get(self.active).map(|t| t.id)).flatten();
        self.toasts.retain(|t| t.until > now && Some(t.tab_id) != viewing);
    }

    fn fire(&mut self, ctx: &egui::Context, idx: usize, alert: Alert) {
        let tab = &self.tabs[idx];
        let visible = idx == self.active && self.window_focused;
        if visible && !self.cfg.notify_active_tab {
            return;
        }
        let title = tab.title();
        let (subtitle, body, sound, approval) = match &alert {
            Alert::Approval(m) => ("Necesita tu aprobación", m.clone(), self.cfg.sound_approval.clone(), true),
            Alert::Done(m) => ("Ha terminado", m.clone(), self.cfg.sound_done.clone(), false),
        };
        let sound = self.cfg.notify_sound.then_some(sound);
        if self.cfg.notify_desktop {
            notify::desktop(
                &format!("☕ {title}"),
                subtitle,
                &body,
                sound.as_deref(),
                &format!("multiworkia-{}", tab.id),
            );
        } else if let Some(s) = &sound {
            notify::sound(s);
        }
        if self.cfg.bounce_dock && !self.window_focused {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                if approval { egui::UserAttentionType::Critical } else { egui::UserAttentionType::Informational },
            ));
        }
        self.toasts.retain(|t| t.tab_id != tab.id);
        self.toasts.push(Toast {
            tab_id: tab.id,
            title,
            text: format!("{subtitle}: {body}"),
            approval,
            until: Instant::now() + Duration::from_secs(8),
        });
    }

    fn pending_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.tracker.needs_attention()).count()
    }

    // --------------------------------------------------------------------------------------
    // Acciones

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let mut acts = vec![];
        // `exact`: los modificadores (incl. ⇧) deben coincidir exactamente.
        let mut on = |key: Key, shift: bool, exact: bool, a: Action| {
            if consume_shortcut(ctx, &shortcut(key, shift), exact) {
                acts.push(a);
            }
        };
        let n = self.tabs.len();
        // Primero los que llevan ⇧, para que ⌘⇧1 no se interprete como ⌘1.
        let agent_keys = [Key::Num1, Key::Num2, Key::Num3, Key::Num4];
        for (i, a) in self.cfg.agents.iter().enumerate().take(agent_keys.len()) {
            on(agent_keys[i], true, true, Action::NewTabShortcut { agent: Some(a.name.clone()) });
        }
        if n > 0 {
            let next = (self.active + 1) % n;
            let prev = (self.active + n - 1) % n;
            on(Key::CloseBracket, true, false, Action::Select(next));
            on(Key::OpenBracket, true, false, Action::Select(prev));
            let nums = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8];
            for (i, k) in nums.into_iter().enumerate() {
                if i < n {
                    on(k, false, true, Action::Select(i));
                }
            }
            on(Key::Num9, false, true, Action::Select(n - 1));
            on(Key::W, false, true, Action::Close(self.active));
            on(Key::K, false, true, Action::ClearScrollback);
        }
        on(Key::T, false, true, Action::NewTabShortcut { agent: None });
        on(Key::D, false, true, Action::ToggleSplit);
        on(Key::R, true, true, Action::ReviewPr);
        on(Key::E, false, true, Action::ToggleChanges);
        on(Key::B, false, true, Action::ToggleFiles);
        on(Key::J, false, true, Action::NextPending);
        on(Key::P, false, true, Action::OpenPalette);
        on(Key::Comma, false, true, Action::OpenSettings);
        on(Key::Equals, false, false, Action::FontDelta(1.0));
        on(Key::Plus, false, false, Action::FontDelta(1.0));
        on(Key::Minus, false, false, Action::FontDelta(-1.0));
        on(Key::Num0, false, true, Action::FontReset);
        if n > 0 {
            let next = (self.active + 1) % n;
            let prev = (self.active + n - 1) % n;
            if consume_shortcut(ctx, &KeyboardShortcut::new(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab), true) {
                acts.push(Action::Select(prev));
            }
            if consume_shortcut(ctx, &KeyboardShortcut::new(Modifiers::CTRL, Key::Tab), true) {
                acts.push(Action::Select(next));
            }
        }
        self.pending_actions.extend(acts);
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::NewTab { cwd, agent } => self.new_tab(ctx, cwd, agent),
            Action::NewTabShortcut { agent } => match self.cfg.new_tab_location.as_str() {
                "current" => self.new_tab(ctx, None, agent),
                "home" => self.new_tab(ctx, Some(home()), agent),
                _ => {
                    self.palette_mode = PaletteMode::NewTab { agent };
                    self.palette = Some((String::new(), 0));
                }
            },
            Action::ToggleSplit => {
                if self.split_partner().is_some() {
                    self.split = None;
                    self.focus_terminal = true;
                } else if let Some(cur) = self.tabs.get(self.active).map(|t| t.id) {
                    let partner = self
                        .prev_active
                        .and_then(|id| self.tabs.iter().position(|t| t.id == id))
                        .filter(|&i| i != self.active)
                        .or_else(|| (self.tabs.len() > 1).then(|| (self.active + 1) % self.tabs.len()));
                    match partner {
                        Some(p) => {
                            let other = self.tabs[p].id;
                            self.split = Some(Split { left: cur, right: other, ratio: 0.5 });
                        }
                        None => {
                            // Solo hay una pestaña: abrimos otra terminal en la misma carpeta.
                            self.new_tab(ctx, None, None);
                            if let Some(new_id) = self.tabs.last().map(|t| t.id).filter(|&id| id != cur) {
                                self.split = Some(Split { left: cur, right: new_id, ratio: 0.5 });
                            }
                        }
                    }
                    self.focus_terminal = true;
                }
            }
            Action::SplitWith(i) => {
                if let (Some(cur), Some(other)) = (self.tabs.get(self.active).map(|t| t.id), self.tabs.get(i).map(|t| t.id))
                    && cur != other
                {
                    self.split = Some(Split { left: cur, right: other, ratio: 0.5 });
                    self.focus_terminal = true;
                }
            }
            Action::ReviewPr => self.open_pr_dialog(),
            Action::MoveTab { from, to } => {
                if from < self.tabs.len() && from != to {
                    let active_id = self.tabs.get(self.active).map(|t| t.id);
                    let tab = self.tabs.remove(from);
                    let to = to.min(self.tabs.len());
                    self.tabs.insert(to, tab);
                    if let Some(id) = active_id {
                        self.active = self.tabs.iter().position(|t| t.id == id).unwrap_or(0);
                    }
                }
            }
            Action::Unsplit => {
                self.split = None;
                self.focus_terminal = true;
            }
            Action::OpenInCode(i) => {
                if let Some(t) = self.tabs.get(i) {
                    let dir = t.dir();
                    let root = git::repo_root(&dir).unwrap_or(dir);
                    crate::changes::open_in_code(None, &root);
                }
            }
            Action::OpenWorkspace { name, agent, worktree } => self.open_workspace(ctx, &name, agent, worktree),
            Action::NewWorktree { agent } => {
                let dirs = self.tabs.get(self.active).map(|t| t.all_dirs()).unwrap_or_default();
                let ws = self.tabs.get(self.active).and_then(|t| t.workspace.clone());
                let has_repo = dirs.iter().any(|d| git::repo_root(d).is_some());
                if has_repo {
                    self.open_worktree_dialog(dirs, agent, ws);
                } else {
                    self.error = Some("La pestaña actual no está en un repositorio git".into());
                }
            }
            Action::OpenWorkspaceManager => {
                let mut list = self.cfg.workspaces.clone();
                if list.is_empty() {
                    list.push(Workspace { name: "Nuevo espacio".into(), folders: vec![] });
                }
                self.ws_editor = Some(WorkspaceEditor { list, selected: 0 });
            }
            Action::AddDirToTab(i) => {
                let start = self.tabs.get(i).map(|t| t.dir());
                let mut dlg = rfd::FileDialog::new().set_title("Carpeta que añadir a esta sesión");
                if let Some(d) = start.as_ref().and_then(|d| d.parent()) {
                    dlg = dlg.set_directory(d);
                }
                if let Some(dir) = dlg.pick_folder() {
                    let flag_ok = self
                        .tabs
                        .get(i)
                        .and_then(|t| t.agent.as_deref())
                        .and_then(|n| self.agent(n))
                        .is_some_and(|a| !a.add_dir_flag.trim().is_empty());
                    if let Some(t) = self.tabs.get_mut(i) {
                        if !t.extra_dirs.contains(&dir) {
                            t.extra_dirs.push(dir.clone());
                        }
                        // Claude Code y Copilot CLI tienen el comando /add-dir.
                        if flag_ok && !t.session.is_exited() {
                            t.session.input(format!("/add-dir {}", dir.display()).as_bytes());
                            t.session.input(b"\r");
                        }
                    }
                    self.focus_terminal = true;
                }
            }
            Action::MergeWorktree(info) => match git::merge_worktree(&info) {
                Ok(msg) => {
                    self.info = Some(format!(
                        "✅ {msg}.\n\nLos cambios ya están en «{}» de {}. Si has terminado con esta rama, puedes eliminar el worktree.",
                        info.base_branch,
                        display_dir(&info.repo_root)
                    ));
                    self.changes.refresh(ctx);
                }
                Err(e) => self.error = Some(e),
            },
            Action::RemoveWorktree(info) => {
                let mut infos = vec![info.clone()];
                for t in self.tabs.iter().filter(|t| t.worktrees.contains(&info)) {
                    for w in &t.worktrees {
                        if w.branch == info.branch && !infos.contains(w) {
                            infos.push(w.clone());
                        }
                    }
                }
                let dirty = infos.iter().any(|w| w.path.is_dir() && git::is_dirty(&w.path));
                let review = infos.iter().all(|w| w.review);
                let ahead = if review { 0 } else { infos.iter().map(git::commits_ahead).sum() };
                self.remove_dialog = Some(RemoveWorktreeDialog { infos, dirty, ahead, delete_branch: ahead == 0 });
            }
            Action::PickFolder { agent } => {
                let mut dlg = rfd::FileDialog::new().set_title("Elige la carpeta del proyecto");
                if let Some(t) = self.tabs.get(self.active) {
                    dlg = dlg.set_directory(t.dir());
                }
                if let Some(dir) = dlg.pick_folder() {
                    self.new_tab(ctx, Some(dir), agent);
                }
            }
            Action::Select(i) => self.select(i),
            Action::Close(i) => {
                if let Some(t) = self.tabs.get_mut(i) {
                    let running_agent = t.agent.is_some() && !t.session.is_exited();
                    if running_agent {
                        self.confirm_close = Some(t.id);
                    } else {
                        self.close_tab(i);
                    }
                }
            }
            Action::CloseForce(i) => self.close_tab(i),
            Action::CloseOthers(i) => {
                if let Some(keep) = self.tabs.get(i).map(|t| t.id) {
                    while let Some(pos) = self.tabs.iter().position(|t| t.id != keep) {
                        self.close_tab(pos);
                    }
                    self.active = 0;
                }
            }
            Action::Duplicate(i) => {
                if let Some(t) = self.tabs.get(i) {
                    let l = Launch { title: None, ..t.launch() };
                    self.spawn(ctx, l);
                }
            }
            Action::StartRename(i) => {
                if let Some(t) = self.tabs.get(i) {
                    self.renaming = Some((t.id, t.title()));
                }
            }
            Action::Restart(i) => {
                if i < self.tabs.len() {
                    let l = self.tabs[i].launch();
                    let before = self.tabs.len();
                    self.spawn(ctx, l);
                    if self.tabs.len() == before {
                        return; // no se pudo abrir: dejamos la pestaña como estaba
                    }
                    let new_tab = self.tabs.pop().unwrap();
                    let mut old = std::mem::replace(&mut self.tabs[i], new_tab);
                    old.session.kill();
                    self.active = i;
                }
            }
            Action::ToggleCaffeine => self.caffeine.toggle(),
            Action::ToggleFiles => {
                let Some(t) = self.tabs.get_mut(self.active) else { return };
                t.show_files = !t.show_files;
                self.focus_terminal = true;
            }
            Action::ToggleChanges => {
                let Some(t) = self.tabs.get_mut(self.active) else { return };
                t.show_changes = !t.show_changes;
                if !t.show_changes {
                    self.focus_terminal = true;
                }
            }
            Action::OpenSettings => {
                self.settings = Some(SettingsDraft {
                    approval: self.cfg.approval_patterns.join("\n"),
                    working: self.cfg.working_patterns.join("\n"),
                    cfg: self.cfg.clone(),
                    message: None,
                })
            }
            Action::NextPending => {
                let n = self.tabs.len();
                let start = self.active;
                // Primero los que piden aprobación, luego los terminados.
                let pick = (1..=n)
                    .map(|k| (start + k) % n)
                    .find(|&i| self.tabs[i].tracker.status == TabStatus::NeedsApproval)
                    .or_else(|| (1..=n).map(|k| (start + k) % n).find(|&i| self.tabs[i].tracker.needs_attention()));
                if let Some(i) = pick {
                    self.active = i;
                    self.focus_terminal = true;
                }
            }
            Action::ClearScrollback => {
                if let Some(t) = self.tabs.get(self.active) {
                    t.session.clear_scrollback();
                }
            }
            Action::FontDelta(d) => {
                self.cfg.font_size = (self.cfg.font_size + d).clamp(8.0, 32.0);
                self.cfg.save();
            }
            Action::FontReset => {
                self.cfg.font_size = Config::default().font_size;
                self.cfg.save();
            }
            Action::OpenPalette => {
                self.palette_mode = PaletteMode::Commands;
                self.palette = Some((String::new(), 0));
            }
        }
    }

    // --------------------------------------------------------------------------------------
    // UI

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let time = ui.input(|i| i.time);
        let split_partner = self.split_partner();
        let n_tabs = self.tabs.len();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add_space(6.0);
            let mut tab_rects: Vec<Rect> = Vec::with_capacity(self.tabs.len());
            for (i, tab) in self.tabs.iter().enumerate() {
                let active = i == self.active;
                let title = tab.title();
                let branch = tab.branch_label();
                let font = FontId::proportional(13.0);
                let small = FontId::proportional(10.5);
                let tw = ui.painter().layout_no_wrap(title.clone(), font.clone(), theme::FG).size().x;
                let bw = branch
                    .as_ref()
                    .map(|b| ui.painter().layout_no_wrap(b.clone(), small.clone(), theme::FG).size().x)
                    .unwrap_or(0.0);
                let w = (tw.max(bw) + 58.0).clamp(110.0, 260.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click_and_drag());
                tab_rects.push(rect);
                if resp.drag_started() {
                    self.tab_drag = Some(tab.id);
                }
                let dragging_this = self.tab_drag == Some(tab.id) && resp.dragged();
                let hovered = resp.hovered();
                let p = ui.painter();
                let bg = if dragging_this {
                    theme::BORDER
                } else if active {
                    theme::TAB_ACTIVE_BG
                } else if hovered {
                    theme::TAB_HOVER_BG
                } else {
                    theme::TAB_BAR_BG
                };
                p.rect_filled(rect, CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 }, bg);
                let is_partner = split_partner == Some(i);
                if active || is_partner {
                    let c = if active { theme::ACCENT } else { theme::ACCENT.gamma_multiply(0.45) };
                    p.line_segment(
                        [rect.left_top() + vec2(8.0, 0.5), rect.right_top() + vec2(-8.0, 0.5)],
                        Stroke::new(2.0, c),
                    );
                }
                // Indicador de estado
                let dot_c = pos2(rect.left() + 14.0, rect.center().y);
                paint_status(p, dot_c, tab.tracker.status, time);
                // Título y, debajo, la rama (recortados)
                let max_w = rect.width() - 50.0;
                let text_color = if active { theme::FG } else { theme::MUTED };
                let shown = elide(ui, &title, &font, max_w);
                match &branch {
                    Some(b) => {
                        p.text(pos2(rect.left() + 26.0, rect.center().y - 6.5), Align2::LEFT_CENTER, shown, font, text_color);
                        let bc = if active { theme::ACCENT } else { theme::ACCENT.gamma_multiply(0.6) };
                        let b = elide(ui, b, &small, max_w);
                        p.text(pos2(rect.left() + 26.0, rect.center().y + 7.5), Align2::LEFT_CENTER, b, small, bc);
                    }
                    None => {
                        p.text(pos2(rect.left() + 26.0, rect.center().y), Align2::LEFT_CENTER, shown, font, text_color);
                    }
                }
                // Botón cerrar
                let close_rect = Rect::from_center_size(pos2(rect.right() - 14.0, rect.center().y), vec2(16.0, 16.0));
                let close_resp = ui.interact(close_rect, ui.scope_id().with(("close", tab.id)), Sense::click());
                if hovered || active || close_resp.hovered() {
                    if close_resp.hovered() {
                        p.rect_filled(close_rect, CornerRadius::same(4), theme::BORDER);
                    }
                    p.text(close_rect.center(), Align2::CENTER_CENTER, "×", FontId::proportional(14.0), theme::MUTED);
                }
                if close_resp.clicked() {
                    self.pending_actions.push(Action::Close(i));
                } else if resp.middle_clicked() {
                    self.pending_actions.push(Action::Close(i));
                } else if resp.double_clicked() {
                    self.pending_actions.push(Action::StartRename(i));
                } else if resp.clicked() {
                    self.pending_actions.push(Action::Select(i));
                }
                let mut tip = format!("{}\n{}", tab.tracker.status.label(), display_dir(&tab.dir()));
                if let Some(pt) = tab.program_title() {
                    tip.push_str(&format!("\n“{pt}”"));
                }
                if let Some(m) = &tab.tracker.last_message {
                    tip.push_str(&format!("\nÚltimo aviso: {m}"));
                }
                let resp = resp.on_hover_text(tip);
                resp.context_menu(|ui| {
                    if ui.button("Renombrar").clicked() {
                        self.pending_actions.push(Action::StartRename(i));
                        ui.close();
                    }
                    if ui.button("Duplicar").clicked() {
                        self.pending_actions.push(Action::Duplicate(i));
                        ui.close();
                    }
                    if ui.button("Reiniciar").clicked() {
                        self.pending_actions.push(Action::Restart(i));
                        ui.close();
                    }
                    if ui.button("Añadir carpeta a esta sesión…").clicked() {
                        self.pending_actions.push(Action::AddDirToTab(i));
                        ui.close();
                    }
                    if ui.button("Abrir el proyecto en VS Code").clicked() {
                        self.pending_actions.push(Action::OpenInCode(i));
                        ui.close();
                    }
                    if let Some(r) = &tab.review
                        && ui.button(format!("🌐 Abrir la PR #{} en el navegador", r.pr.id)).clicked()
                    {
                        crate::changes::open_external(std::path::Path::new(&r.pr.url));
                        ui.close();
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(i > 0, egui::Button::new("◀ Mover")).on_hover_text("Mover a la izquierda").clicked() {
                            self.pending_actions.push(Action::MoveTab { from: i, to: i - 1 });
                            ui.close();
                        }
                        if ui.add_enabled(i + 1 < n_tabs, egui::Button::new("Mover ▶")).on_hover_text("Mover a la derecha").clicked() {
                            self.pending_actions.push(Action::MoveTab { from: i, to: i + 1 });
                            ui.close();
                        }
                    });
                    ui.separator();
                    if split_partner == Some(i) || (active && split_partner.is_some()) {
                        if ui.button("Quitar pantalla dividida").clicked() {
                            self.pending_actions.push(Action::Unsplit);
                            ui.close();
                        }
                    } else if !active {
                        if ui.button(format!("Ver al lado de la pestaña actual  ({})", kbd(Key::D, false))).clicked() {
                            self.pending_actions.push(Action::SplitWith(i));
                            ui.close();
                        }
                    } else if ui.button(format!("Dividir pantalla  ({})", kbd(Key::D, false))).clicked() {
                        self.pending_actions.push(Action::ToggleSplit);
                        ui.close();
                    }
                    for wt in &tab.worktrees {
                        ui.separator();
                        if !wt.review && ui.button(format!("🌿 Fusionar «{}» en {}", wt.branch, wt.base_branch)).clicked() {
                            self.pending_actions.push(Action::MergeWorktree(wt.clone()));
                            ui.close();
                        }
                        if ui.button(format!("🌿 Eliminar worktree «{}»…", wt.branch)).clicked() {
                            self.pending_actions.push(Action::RemoveWorktree(wt.clone()));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button("Cerrar").clicked() {
                        self.pending_actions.push(Action::Close(i));
                        ui.close();
                    }
                    if ui.button("Cerrar las demás").clicked() {
                        self.pending_actions.push(Action::CloseOthers(i));
                        ui.close();
                    }
                });
            }
            // Arrastrar para reordenar: marca dónde caerá y mueve al soltar.
            if let Some(drag_id) = self.tab_drag {
                let from = self.tabs.iter().position(|t| t.id == drag_id);
                let pos = ui.input(|i| i.pointer.interact_pos().or(i.pointer.hover_pos()));
                let down = ui.input(|i| i.pointer.primary_down());
                match (from, pos) {
                    (Some(from), Some(pos)) if !tab_rects.is_empty() => {
                        let to_slot = tab_rects.iter().filter(|r| r.center().x < pos.x).count();
                        let target = if to_slot > from { to_slot - 1 } else { to_slot };
                        if down {
                            if target != from {
                                let x = if to_slot < tab_rects.len() {
                                    tab_rects[to_slot].left() - 1.0
                                } else {
                                    tab_rects.last().unwrap().right() + 1.0
                                };
                                let y0 = tab_rects[0].top() + 2.0;
                                let y1 = tab_rects[0].bottom() - 2.0;
                                ui.painter().line_segment([pos2(x, y0), pos2(x, y1)], Stroke::new(3.0, theme::ACCENT));
                            }
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        } else {
                            if target != from {
                                self.pending_actions.push(Action::MoveTab { from, to: target });
                            }
                            self.tab_drag = None;
                        }
                    }
                    _ => {
                        if !down {
                            self.tab_drag = None;
                        }
                    }
                }
            }
            ui.add_space(4.0);
            self.new_tab_menu(ui);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                if ui.add(egui::Button::new(RichText::new("⚙").size(16.0)).frame(false)).on_hover_text(format!("Ajustes ({})", kbd(Key::Comma, false))).clicked() {
                    self.pending_actions.push(Action::OpenSettings);
                }
                let n = if self.changes_visible() {
                    self.changes.changes_count()
                } else {
                    self.tabs.get(self.active).map(|t| t.git().changes).unwrap_or(0)
                };
                let label = if n > 0 { format!("Cambios {n}") } else { "Cambios".to_string() };
                let files_on = self.tabs.get(self.active).is_some_and(|t| t.show_files);
                if ui
                    .selectable_label(self.changes_visible(), RichText::new(label).size(13.0))
                    .on_hover_text(format!("Panel de cambios, diff y editor ({})", kbd(Key::E, false)))
                    .clicked()
                {
                    self.pending_actions.push(Action::ToggleChanges);
                }
                if ui
                    .selectable_label(files_on, RichText::new("Archivos").size(13.0))
                    .on_hover_text(format!("Árbol de ficheros del proyecto ({})", kbd(Key::B, false)))
                    .clicked()
                {
                    self.pending_actions.push(Action::ToggleFiles);
                }
                let active = self.caffeine.is_active();
                let tip = if active {
                    "caffeinate -d activo: la pantalla no se apagará. Clic para desactivar."
                } else {
                    "Activar caffeinate -d (evita que la pantalla se apague)"
                };
                if coffee_button(ui, active, time).on_hover_text(tip).clicked() {
                    self.pending_actions.push(Action::ToggleCaffeine);
                }
                let pending = self.pending_count();
                if pending > 0
                    && ui
                        .add(egui::Button::new(
                            RichText::new(format!("● {pending} pendiente{}", if pending == 1 { "" } else { "s" }))
                                .color(theme::STATUS_APPROVAL)
                                .size(12.5),
                        ).frame(false))
                        .on_hover_text(format!("Ir a la siguiente pestaña que te necesita ({})", kbd(Key::J, false)))
                        .clicked()
                {
                    self.pending_actions.push(Action::NextPending);
                }
            });
        });
    }

    fn new_tab_menu(&mut self, ui: &mut egui::Ui) {
        let agents = self.cfg.agents.clone();
        let workspaces = self.cfg.workspaces.clone();
        let recents: Vec<PathBuf> = self.cfg.recent_projects.iter().filter(|p| p.is_dir()).take(10).cloned().collect();
        let resp = ui.menu_button(RichText::new(" + ").size(16.0), |ui| {
            ui.set_min_width(240.0);
            if ui.button("Terminal aquí").clicked() {
                self.pending_actions.push(Action::NewTab { cwd: None, agent: None });
                ui.close();
            }
            for (i, a) in agents.iter().enumerate() {
                let hint = if i < 4 { format!("    {}", kbd([Key::Num1, Key::Num2, Key::Num3, Key::Num4][i], true)) } else { String::new() };
                if ui.button(format!("{} aquí{hint}", a.name)).clicked() {
                    self.pending_actions.push(Action::NewTab { cwd: None, agent: Some(a.name.clone()) });
                    ui.close();
                }
            }
            if ui.button(format!("🔍 Revisar pull request…    {}", kbd(Key::R, true))).clicked() {
                self.pending_actions.push(Action::ReviewPr);
                ui.close();
            }
            if ui.button(format!("◫ Dividir pantalla    {}", kbd(Key::D, false))).clicked() {
                self.pending_actions.push(Action::ToggleSplit);
                ui.close();
            }
            ui.menu_button("🌿 En worktree nuevo", |ui| {
                ui.label(RichText::new("Rama y copia aparte de las carpetas de esta pestaña").color(theme::MUTED).size(11.0));
                for a in &agents {
                    if ui.button(format!("{}…", a.name)).clicked() {
                        self.pending_actions.push(Action::NewWorktree { agent: Some(a.name.clone()) });
                        ui.close();
                    }
                }
                if ui.button("Terminal…").clicked() {
                    self.pending_actions.push(Action::NewWorktree { agent: None });
                    ui.close();
                }
            });
            ui.separator();
            ui.label(RichText::new("Espacios de trabajo").color(theme::MUTED).size(11.5));
            for w in &workspaces {
                ui.menu_button(format!("🗂 {}", w.name), |ui| {
                    ui.label(RichText::new(format!("{} carpetas", w.folders.len())).color(theme::MUTED).size(11.0));
                    if ui.button("Terminal").clicked() {
                        self.pending_actions.push(Action::OpenWorkspace { name: w.name.clone(), agent: None, worktree: false });
                        ui.close();
                    }
                    for a in &agents {
                        if ui.button(&a.name).clicked() {
                            self.pending_actions.push(Action::OpenWorkspace { name: w.name.clone(), agent: Some(a.name.clone()), worktree: false });
                            ui.close();
                        }
                    }
                    ui.separator();
                    for a in &agents {
                        if ui.button(format!("{} en worktree nuevo 🌿", a.name)).clicked() {
                            self.pending_actions.push(Action::OpenWorkspace { name: w.name.clone(), agent: Some(a.name.clone()), worktree: true });
                            ui.close();
                        }
                    }
                });
            }
            if ui.button("Gestionar espacios…").clicked() {
                self.pending_actions.push(Action::OpenWorkspaceManager);
                ui.close();
            }
            ui.separator();
            ui.label(RichText::new("En otra carpeta…").color(theme::MUTED).size(11.5));
            if ui.button("📂 Terminal en carpeta…").clicked() {
                self.pending_actions.push(Action::PickFolder { agent: None });
                ui.close();
            }
            for a in &agents {
                if ui.button(format!("📂 {} en carpeta…", a.name)).clicked() {
                    self.pending_actions.push(Action::PickFolder { agent: Some(a.name.clone()) });
                    ui.close();
                }
            }
            if !recents.is_empty() {
                ui.separator();
                ui.label(RichText::new("Proyectos recientes").color(theme::MUTED).size(11.5));
                for dir in &recents {
                    let name = dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    ui.menu_button(format!("🗀 {name}"), |ui| {
                        ui.label(RichText::new(display_dir(dir)).color(theme::MUTED).size(11.0));
                        if ui.button("Terminal").clicked() {
                            self.pending_actions.push(Action::NewTab { cwd: Some(dir.clone()), agent: None });
                            ui.close();
                        }
                        for a in &agents {
                            if ui.button(&a.name).clicked() {
                                self.pending_actions.push(Action::NewTab { cwd: Some(dir.clone()), agent: Some(a.name.clone()) });
                                ui.close();
                            }
                        }
                    });
                }
            }
        });
        resp.response.on_hover_text("Nueva pestaña");
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let time = ui.input(|i| i.time);
        ui.horizontal_centered(|ui| {
            ui.add_space(8.0);
            if let Some(tab) = self.tabs.get(self.active) {
                let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                paint_status(ui.painter(), rect.center(), tab.tracker.status, time);
                ui.label(RichText::new(tab.tracker.status.label()).size(12.0).color(status_color(tab.tracker.status)));
                ui.label(RichText::new("·").color(theme::MUTED));
                if let Some(ws) = &tab.workspace {
                    ui.label(RichText::new(format!("🗂 {ws} · {} carpetas", tab.extra_dirs.len() + 1)).size(12.0).color(theme::FG));
                } else if !tab.extra_dirs.is_empty() {
                    ui.label(RichText::new(format!("+{} carpetas", tab.extra_dirs.len())).size(12.0).color(theme::FG));
                }
                ui.label(RichText::new(display_dir(&tab.dir())).size(12.0).color(theme::MUTED).monospace());
                if let Some(b) = tab.branch_label() {
                    ui.label(RichText::new(b).size(12.5).strong().color(theme::ACCENT)).on_hover_text(tab.branch_tooltip());
                }
                let (c, r) = tab.session.size();
                ui.label(RichText::new(format!("{c}×{r}")).size(11.0).color(theme::STATUS_IDLE));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                let hints = format!(
                    "{} paleta · {} nueva · {} dividir · {} cambios · {} pendiente",
                    kbd(Key::P, false),
                    kbd(Key::T, false),
                    kbd(Key::D, false),
                    kbd(Key::E, false),
                    kbd(Key::J, false)
                );
                ui.label(RichText::new(hints).size(11.0).color(theme::STATUS_IDLE));
                if self.caffeine.is_active() {
                    ui.label(RichText::new("☕ pantalla siempre encendida").size(11.5).color(theme::ACCENT));
                }
            });
        });
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        if self.tabs.is_empty() {
            self.welcome(ui);
            return;
        }
        const HEADER: f32 = 26.0;
        const DIV: f32 = 6.0;
        let request_focus = std::mem::take(&mut self.focus_terminal)
            && self.settings.is_none()
            && self.palette.is_none()
            && self.renaming.is_none()
            && self.ws_editor.is_none()
            && self.pr_dialog.is_none()
            && self.worktree_dialog.is_none();
        self.active = self.active.min(self.tabs.len() - 1);
        let full = ui.available_rect_before_wrap();
        let ctx = ui.ctx().clone();

        // Rectángulos de los paneles visibles.
        let panes: Vec<(usize, Rect)> = match (self.split_panes(), self.split.as_ref()) {
            (Some((l, r)), Some(sp)) => {
                let lw = ((full.width() - DIV) * sp.ratio).round();
                let left = Rect::from_min_size(full.min, vec2(lw, full.height()));
                let right = Rect::from_min_max(pos2(left.right() + DIV, full.top()), full.max);
                vec![(l, left), (r, right)]
            }
            _ => vec![(self.active, full)],
        };
        let split = panes.len() == 2;
        let body = |r: Rect| if split { Rect::from_min_max(r.min + vec2(0.0, HEADER), r.max) } else { r };

        // Tamaño de cada pestaña: las visibles, el de su panel; las demás, el de la vista normal
        // (contando si tienen su propio panel de cambios abierto). Así no se reorganizan al mirarlas.
        let side_w = |t: &Tab, cfg: &Config| {
            (if t.show_changes { cfg.changes_panel_width + 1.0 } else { 0.0 })
                + (if t.show_files { cfg.explorer_width + 1.0 } else { 0.0 })
        };
        let active_side = side_w(&self.tabs[self.active], &self.cfg);
        let (gc, gr, _) = view::grid_for(&ctx, full, self.cfg.font_size);
        self.grid = Some((gc, gr));
        for (i, t) in self.tabs.iter_mut().enumerate() {
            let rect = match panes.iter().find(|(pi, _)| *pi == i) {
                Some((_, r)) => body(*r),
                None => {
                    let mut r = full;
                    r.max.x += active_side - side_w(t, &self.cfg);
                    if r.width() < 200.0 {
                        r.max.x = r.min.x + 200.0;
                    }
                    r
                }
            };
            let (c, rows, cell) = view::grid_for(&ctx, rect, self.cfg.font_size);
            t.session.resize(c, rows, cell.x, cell.y);
        }

        // Divisor arrastrable
        if split {
            let div = Rect::from_min_max(pos2(panes[0].1.right(), full.top()), pos2(panes[1].1.left(), full.bottom()));
            let resp = ui
                .interact(div, ui.scope_id().with("split_divider"), Sense::click_and_drag())
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            if resp.dragged()
                && let (Some(pos), Some(sp)) = (resp.interact_pointer_pos(), self.split.as_mut())
            {
                sp.ratio = ((pos.x - full.left()) / full.width()).clamp(0.2, 0.8);
            }
            if resp.double_clicked()
                && let Some(sp) = self.split.as_mut()
            {
                sp.ratio = 0.5;
            }
            let color = if resp.hovered() || resp.dragged() { theme::ACCENT } else { theme::BORDER };
            ui.painter().rect_filled(div, CornerRadius::ZERO, theme::TAB_BAR_BG);
            ui.painter().line_segment([div.center_top(), div.center_bottom()], Stroke::new(1.0, color));
        }

        let time = ui.input(|i| i.time);
        for (idx, rect) in panes {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("pane", self.tabs[idx].id)));
            let is_active = idx == self.active;
            if split {
                let hr = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER));
                let hresp = child.allocate_rect(hr, Sense::click());
                let p = child.painter();
                p.rect_filled(hr, CornerRadius::ZERO, if is_active { theme::TAB_ACTIVE_BG } else { theme::TAB_BAR_BG });
                p.line_segment(
                    [hr.left_bottom(), hr.right_bottom()],
                    Stroke::new(if is_active { 2.0 } else { 1.0 }, if is_active { theme::ACCENT } else { theme::BORDER }),
                );
                let tab = &self.tabs[idx];
                paint_status(p, pos2(hr.left() + 14.0, hr.center().y), tab.tracker.status, time);
                let font = FontId::proportional(12.5);
                let full_title = match tab.branch_label() {
                    Some(b) => format!("{}   {b}", tab.title()),
                    None => tab.title(),
                };
                let title = elide(&child, &full_title, &font, hr.width() - 60.0);
                p.text(
                    pos2(hr.left() + 26.0, hr.center().y),
                    Align2::LEFT_CENTER,
                    title,
                    font,
                    if is_active { theme::FG } else { theme::MUTED },
                );
                let close = Rect::from_center_size(pos2(hr.right() - 14.0, hr.center().y), vec2(18.0, 18.0));
                let cresp = child
                    .interact(close, child.scope_id().with(("pane_close", tab.id)), Sense::click())
                    .on_hover_text("Quitar pantalla dividida (⌘D)");
                if cresp.hovered() {
                    child.painter().rect_filled(close, CornerRadius::same(4), theme::BORDER);
                }
                child.painter().text(close.center(), Align2::CENTER_CENTER, "×", FontId::proportional(14.0), theme::MUTED);
                if cresp.clicked() {
                    // Cerrar este panel: se queda la otra pestaña a pantalla completa.
                    self.split = None;
                    if idx == self.active {
                        if let Some(p) = self.prev_active.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
                            self.active = p;
                        }
                    }
                    self.focus_terminal = true;
                } else if hresp.clicked() && !is_active {
                    self.select(idx);
                }
            }
            let opts = ViewOptions {
                font_size: self.cfg.font_size,
                option_as_meta: self.cfg.option_as_meta,
                request_focus: request_focus && is_active,
            };
            let mut body_ui = child.new_child(egui::UiBuilder::new().max_rect(body(rect)));
            let tab = &mut self.tabs[idx];
            let exited = tab.tracker.status == TabStatus::Exited;
            let resp = view::show(&mut body_ui, &mut tab.session, &mut tab.view, &opts);
            if (resp.clicked() || resp.drag_started()) && !is_active {
                self.select(idx);
            }
            if exited {
                let r = resp.rect;
                let banner = Rect::from_min_size(pos2(r.left() + 12.0, r.bottom() - 52.0), vec2(r.width() - 24.0, 40.0));
                let mut bchild = body_ui.new_child(egui::UiBuilder::new().max_rect(banner));
                egui::Frame::new()
                    .fill(Color32::from_rgb(0x2a, 0x1f, 0x22))
                    .stroke(Stroke::new(1.0, theme::STATUS_EXITED))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(8)
                    .show(&mut bchild, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("El proceso de esta pestaña ha terminado.").color(theme::FG));
                            if ui.button("↻ Reiniciar").clicked() {
                                self.pending_actions.push(Action::Restart(idx));
                            }
                            if ui.button("Cerrar pestaña").clicked() {
                                self.pending_actions.push(Action::CloseForce(idx));
                            }
                        });
                    });
            }
        }
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.22);
            ui.label(RichText::new("☕").size(56.0));
            ui.label(RichText::new("MultiWorkIA").size(28.0).strong());
            ui.label(RichText::new("Varias sesiones de IA, un solo sitio.").color(theme::MUTED));
            ui.add_space(16.0);
            if ui.button(RichText::new(format!("Nueva terminal   {}", kbd(Key::T, false))).size(15.0)).clicked() {
                self.pending_actions.push(Action::NewTabShortcut { agent: None });
            }
            for a in self.cfg.agents.clone() {
                if ui.button(RichText::new(format!("{} en carpeta…", a.name)).size(15.0)).clicked() {
                    self.pending_actions.push(Action::PickFolder { agent: Some(a.name.clone()) });
                }
            }
        });
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let mut goto = None;
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -34.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    let color = if t.approval { theme::STATUS_APPROVAL } else { theme::STATUS_DONE };
                    let resp = egui::Frame::new()
                        .fill(theme::PANEL_BG)
                        .stroke(Stroke::new(1.0, color))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(10)
                        .show(ui, |ui| {
                            ui.set_max_width(320.0);
                            ui.label(RichText::new(&t.title).strong().color(color));
                            ui.label(RichText::new(&t.text).size(12.5));
                        })
                        .response
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        goto = Some(t.tab_id);
                    }
                    ui.add_space(6.0);
                }
            });
        if let Some(id) = goto
            && let Some(i) = self.tabs.iter().position(|t| t.id == id)
        {
            self.active = i;
            self.focus_terminal = true;
            self.toasts.retain(|t| t.tab_id != id);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        // Renombrar
        if let Some((id, mut text)) = self.renaming.take() {
            let mut keep = true;
            let mut apply = false;
            egui::Modal::new(egui::Id::unique("rename")).show(ctx, |ui| {
                ui.set_width(320.0);
                ui.label(RichText::new("Renombrar pestaña").strong());
                let r = ui.text_edit_singleline(&mut text);
                r.request_focus();
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    apply = true;
                }
                ui.horizontal(|ui| {
                    if ui.button("Aceptar").clicked() {
                        apply = true;
                    }
                    if ui.button("Quitar nombre").clicked() {
                        text.clear();
                        apply = true;
                    }
                    if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        keep = false;
                    }
                });
            });
            if apply {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    t.custom_title = (!text.trim().is_empty()).then(|| text.trim().to_string());
                }
                keep = false;
                self.focus_terminal = true;
            }
            if keep {
                self.renaming = Some((id, text));
            }
        }

        // Confirmar cierre de un agente en marcha
        if let Some(id) = self.confirm_close {
            let title = self.tabs.iter().find(|t| t.id == id).map(|t| t.title()).unwrap_or_default();
            egui::Modal::new(egui::Id::unique("confirm_close")).show(ctx, |ui| {
                ui.set_width(360.0);
                ui.label(RichText::new(format!("¿Cerrar «{title}»?")).strong());
                ui.label("La sesión del agente sigue abierta y se perderá lo que no esté guardado.");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Cerrar").color(theme::STATUS_EXITED)).clicked()
                        || ui.input(|i| i.key_pressed(Key::Enter))
                    {
                        if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                            self.pending_actions.push(Action::CloseForce(i));
                        }
                        self.confirm_close = None;
                    }
                    if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        self.confirm_close = None;
                        self.focus_terminal = true;
                    }
                });
            });
        }

        if let Some(err) = self.error.clone() {
            egui::Modal::new(egui::Id::unique("error")).show(ctx, |ui| {
                ui.label(RichText::new("Error").strong().color(theme::STATUS_EXITED));
                ui.label(err);
                if ui.button("Aceptar").clicked() {
                    self.error = None;
                }
            });
        }
        if let Some(err) = self.caffeine.error.clone() {
            egui::Modal::new(egui::Id::unique("caf_error")).show(ctx, |ui| {
                ui.label(RichText::new("☕ caffeinate").strong());
                ui.label(err);
                if ui.button("Aceptar").clicked() {
                    self.caffeine.error = None;
                }
            });
        }

        self.worktree_dialog_ui(ctx);
        self.pr_dialog_ui(ctx);
        self.remove_dialog_ui(ctx);
        self.ws_editor_ui(ctx);
        if let Some(text) = self.info.clone() {
            egui::Modal::new(egui::Id::unique("info")).show(ctx, |ui| {
                ui.set_max_width(440.0);
                ui.label(text);
                ui.add_space(6.0);
                if ui.button("Aceptar").clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    self.info = None;
                }
            });
        }
        self.palette_ui(ctx);
        self.settings_ui(ctx);
    }


    fn worktree_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = self.worktree_dialog.as_mut() else { return };
        let agents: Vec<String> = self.cfg.agents.iter().map(|a| a.name.clone()).collect();
        let mut create = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("worktree_dialog")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.label(RichText::new("🌿 Nueva sesión en worktree").strong().size(16.0));
            ui.label(
                RichText::new(
                    "Se crea una rama nueva y una copia de trabajo aparte de cada repositorio. \
                     El agente trabaja ahí sin tocar tu copia principal; al acabar puedes fusionar o descartar.",
                )
                .color(theme::MUTED)
                .size(12.5),
            );
            ui.add_space(6.0);
            for r in &d.repos {
                ui.label(
                    RichText::new(format!("• {}  →  {}", display_dir(r), display_dir(&git::worktrees_dir(r))))
                        .monospace()
                        .size(11.5),
                );
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Rama nueva");
                let r = ui.add(egui::TextEdit::singleline(&mut d.branch).desired_width(260.0));
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    create = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Abrir con");
                let current = d.agent.clone().unwrap_or_else(|| "Terminal".into());
                egui::ComboBox::from_id_salt("wt_agent").selected_text(current).show_ui(ui, |ui| {
                    ui.selectable_value(&mut d.agent, None, "Terminal");
                    for a in &agents {
                        ui.selectable_value(&mut d.agent, Some(a.clone()), a);
                    }
                });
            });
            ui.label(
                RichText::new("Consejo: si el proyecto necesita dependencias (npm install, pod install…), instálalas también en el worktree.")
                    .color(theme::MUTED)
                    .size(11.5),
            );
            if let Some(e) = &d.error {
                ui.colored_label(theme::STATUS_EXITED, e);
            }
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                create = true;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Crear y abrir").strong()).clicked() {
                    create = true;
                }
                if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.worktree_dialog = None;
            self.focus_terminal = true;
        } else if create {
            self.create_worktrees_and_open(ctx);
        }
    }

    fn remove_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(d) = self.remove_dialog.as_mut() else { return };
        let mut confirm = false;
        let mut cancel = false;
        let branch = d.infos[0].branch.clone();
        let inside = |p: &std::path::Path, infos: &[WorktreeInfo]| infos.iter().any(|w| p.starts_with(&w.path));
        let affected = self.tabs.iter().filter(|t| inside(&t.dir(), &d.infos)).count();
        egui::Modal::new(egui::Id::unique("remove_wt")).show(ctx, |ui| {
            ui.set_width(460.0);
            let what = if d.infos.len() > 1 { format!("los {} worktrees", d.infos.len()) } else { "el worktree".into() };
            ui.label(RichText::new(format!("¿Eliminar {what} de «{branch}»?")).strong());
            for w in &d.infos {
                ui.label(RichText::new(display_dir(&w.path)).monospace().size(11.5));
            }
            ui.add_space(4.0);
            if d.dirty {
                ui.colored_label(theme::STATUS_EXITED, "⚠ Hay cambios sin commit: se perderán.");
            }
            ui.checkbox(&mut d.delete_branch, format!("Borrar también la rama «{branch}»"));
            if d.delete_branch && d.ahead > 0 {
                ui.colored_label(
                    theme::STATUS_EXITED,
                    format!("⚠ La rama tiene {} commit(s) sin fusionar: se perderán.", d.ahead),
                );
            } else if !d.delete_branch {
                ui.label(RichText::new("La rama se conserva: podrás fusionarla o recuperarla más tarde.").color(theme::MUTED).size(12.0));
            }
            if affected > 0 {
                ui.label(format!("Se cerrarán {affected} pestaña(s) que trabajan dentro."));
            }
            ui.label(RichText::new("No se puede deshacer.").color(theme::MUTED).size(12.0));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Eliminar").color(theme::STATUS_EXITED)).clicked() {
                    confirm = true;
                }
                if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.remove_dialog = None;
            return;
        }
        if !confirm {
            return;
        }
        let d = self.remove_dialog.take().unwrap();
        // Primero cerramos las pestañas que tienen procesos dentro de los worktrees.
        let mut i = self.tabs.len();
        while i > 0 {
            i -= 1;
            if inside(&self.tabs[i].dir(), &d.infos) {
                self.close_tab(i);
            }
        }
        for t in &mut self.tabs {
            t.worktrees.retain(|w| !d.infos.contains(w));
            t.extra_dirs.retain(|p| !inside(p, &d.infos));
        }
        let errors: Vec<String> = d
            .infos
            .iter()
            .filter_map(|w| git::remove_worktree(w, d.delete_branch).err().map(|e| format!("{}: {e}", display_dir(&w.path))))
            .collect();
        if errors.is_empty() {
            self.info = Some(format!(
                "Worktree «{branch}» eliminado{}.",
                if d.delete_branch { " junto con su rama" } else { " (la rama se conserva)" }
            ));
        } else {
            self.error = Some(format!("No se pudo eliminar todo:\n{}", errors.join("\n")));
        }
        if self.tabs.is_empty() {
            self.spawn(ctx, Launch { cwd: d.infos[0].repo_root.clone(), ..Default::default() });
        }
    }

    fn ws_editor_ui(&mut self, ctx: &egui::Context) {
        let Some(mut ed) = self.ws_editor.take() else { return };
        let agents: Vec<String> = self.cfg.agents.iter().map(|a| a.name.clone()).collect();
        let mut open = true;
        let mut save = false;
        let mut launch: Option<Action> = None;
        egui::Window::new("🗂 Espacios de trabajo")
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .collapsible(false)
            .default_width(680.0)
            .default_height(420.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "Un espacio agrupa varias carpetas. El agente arranca en la primera y recibe acceso a las demás (--add-dir).",
                    )
                    .color(theme::MUTED)
                    .size(12.5),
                );
                ui.separator();
                ui.horizontal_top(|ui| {
                    // Lista de espacios
                    ui.vertical(|ui| {
                        ui.set_width(170.0);
                        for (i, w) in ed.list.iter().enumerate() {
                            let name = if w.name.trim().is_empty() { "(sin nombre)" } else { w.name.as_str() };
                            if ui.selectable_label(i == ed.selected, name).clicked() {
                                ed.selected = i;
                            }
                        }
                        ui.add_space(6.0);
                        if ui.button("＋ Nuevo espacio").clicked() {
                            ed.list.push(Workspace { name: format!("Espacio {}", ed.list.len() + 1), folders: vec![] });
                            ed.selected = ed.list.len() - 1;
                        }
                    });
                    ui.separator();
                    // Detalle
                    ui.vertical(|ui| {
                        let Some(w) = ed.list.get_mut(ed.selected) else { return };
                        ui.horizontal(|ui| {
                            ui.label("Nombre");
                            ui.add(egui::TextEdit::singleline(&mut w.name).desired_width(240.0));
                        });
                        ui.add_space(4.0);
                        ui.label(RichText::new("Carpetas (la primera es la principal)").strong());
                        let mut remove = None;
                        let mut promote = None;
                        for (i, f) in w.folders.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if i == 0 {
                                    ui.label(RichText::new("★").color(theme::ACCENT)).on_hover_text("Carpeta principal");
                                } else if ui.small_button("↑").on_hover_text("Hacer principal").clicked() {
                                    promote = Some(i);
                                }
                                let color = if f.is_dir() { theme::FG } else { theme::STATUS_EXITED };
                                ui.label(RichText::new(display_dir(f)).monospace().color(color));
                                if ui.small_button("🗑").clicked() {
                                    remove = Some(i);
                                }
                            });
                        }
                        if let Some(i) = remove {
                            w.folders.remove(i);
                        }
                        if let Some(i) = promote {
                            let f = w.folders.remove(i);
                            w.folders.insert(0, f);
                        }
                        if ui.button("📂 Añadir carpetas…").clicked()
                            && let Some(dirs) = rfd::FileDialog::new().set_title("Carpetas del espacio").pick_folders()
                        {
                            for d in dirs {
                                if !w.folders.contains(&d) {
                                    w.folders.push(d);
                                }
                            }
                        }
                        ui.add_space(8.0);
                        if !w.folders.is_empty() && !w.name.trim().is_empty() {
                            ui.label(RichText::new("Abrir").strong());
                            ui.horizontal_wrapped(|ui| {
                                let name = w.name.clone();
                                if ui.button("Terminal").clicked() {
                                    launch = Some(Action::OpenWorkspace { name: name.clone(), agent: None, worktree: false });
                                }
                                for a in &agents {
                                    if ui.button(a).clicked() {
                                        launch = Some(Action::OpenWorkspace { name: name.clone(), agent: Some(a.clone()), worktree: false });
                                    }
                                    if ui.button(format!("{a} en worktree 🌿")).clicked() {
                                        launch = Some(Action::OpenWorkspace { name: name.clone(), agent: Some(a.clone()), worktree: true });
                                    }
                                }
                            });
                        }
                        ui.add_space(8.0);
                        if ui.small_button(RichText::new("Eliminar este espacio").color(theme::STATUS_EXITED)).clicked() {
                            ed.list.remove(ed.selected);
                            ed.selected = ed.selected.saturating_sub(1);
                        }
                    });
                });
                ui.separator();
                if ui.button(RichText::new("Guardar").strong()).clicked() {
                    save = true;
                }
            });
        if save || launch.is_some() {
            // Nombres únicos y no vacíos.
            let mut seen = std::collections::HashSet::new();
            ed.list.retain(|w| !w.name.trim().is_empty() && seen.insert(w.name.trim().to_string()));
            for w in &mut ed.list {
                w.name = w.name.trim().to_string();
            }
            self.cfg.workspaces = ed.list.clone();
            self.cfg.save();
        }
        if let Some(a) = launch {
            self.pending_actions.push(a);
            return; // se cierra el editor
        }
        if open && !save {
            self.ws_editor = Some(ed);
        } else {
            self.focus_terminal = true;
        }
    }

    fn new_tab_items(&self, agent: &Option<String>) -> Vec<(String, Action)> {
        let what = agent.clone().unwrap_or_else(|| "Terminal".into());
        let mut v = vec![];
        if let Some(t) = self.tabs.get(self.active) {
            let d = t.dir();
            v.push((format!("{what} aquí: {}", display_dir(&d)), Action::NewTab { cwd: Some(d), agent: agent.clone() }));
        }
        v.push((format!("{what} en la carpeta personal (~)"), Action::NewTab { cwd: Some(home()), agent: agent.clone() }));
        for w in &self.cfg.workspaces {
            v.push((
                format!("{what} en el espacio {}", w.name),
                Action::OpenWorkspace { name: w.name.clone(), agent: agent.clone(), worktree: false },
            ));
        }
        for dir in self.cfg.recent_projects.iter().filter(|p| p.is_dir()) {
            v.push((format!("{what} en {}", display_dir(dir)), Action::NewTab { cwd: Some(dir.clone()), agent: agent.clone() }));
        }
        v.push((format!("{what} en otra carpeta…"), Action::PickFolder { agent: agent.clone() }));
        v.push(("🔍 Revisar una pull request…".into(), Action::ReviewPr));
        v.push((format!("{what} en worktree nuevo (carpetas de esta pestaña)"), Action::NewWorktree { agent: agent.clone() }));
        v
    }


    // --------------------------------------------------------------------------------------
    // Revisión de pull requests

    fn agent_cmd_or(&self, name: &str, fallback: &str) -> String {
        self.agent(name).map(|a| a.command.trim().to_string()).filter(|c| !c.is_empty()).unwrap_or_else(|| fallback.into())
    }

    fn open_pr_dialog(&mut self) {
        // Si hay una URL de PR en el portapapeles, la usamos.
        #[allow(unused_mut)]
        let mut url = String::new();
        #[cfg(target_os = "macos")]
        if let Ok(out) = std::process::Command::new("pbpaste").output() {
            let clip = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if pr::parse_pr_url(&clip).is_some() {
                url = clip;
            }
        }
        self.pr_dialog = Some(PrDialog {
            url,
            notes: String::new(),
            pr: None,
            searched: None,
            search_job: None,
            candidates: vec![],
            repo: None,
            loaded_repo: None,
            skill: None,
            error: None,
        });
    }

    fn pr_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.pr_dialog.take() else { return };
        let skill_name = self.cfg.review_skill.trim().to_string();
        // Interpretar la URL y buscar el repo en local.
        d.pr = pr::parse_pr_url(&d.url);
        if let Some(p) = d.pr.clone()
            && d.searched.as_ref() != Some(&p)
        {
            d.searched = Some(p.clone());
            d.candidates.clear();
            d.repo = None;
            d.loaded_repo = None;
            let dirs = self.cfg.project_dirs.clone();
            let mut extra: Vec<PathBuf> = self.cfg.recent_projects.clone();
            extra.extend(self.cfg.workspaces.iter().flat_map(|w| w.folders.clone()));
            extra.extend(self.tabs.iter().map(|t| t.initial_cwd.clone()));
            d.search_job = Some(git::Job::spawn(ctx, move || pr::find_local_repos(&p, &dirs, &extra)));
        }
        if let Some(job) = &d.search_job
            && let Some(res) = job.poll()
        {
            d.search_job = None;
            d.candidates = res.unwrap_or_default();
            d.repo = d.candidates.first().cloned();
        }
        if d.repo != d.loaded_repo {
            d.loaded_repo = d.repo.clone();
            d.skill = d.repo.as_ref().and_then(|r| pr::find_review_skill(r, &skill_name));
        }

        let mut close = false;
        let mut start = false;
        let mut clone_repo = false;
        // ⌘Intro empieza la revisión desde cualquier campo (se lee antes de que el campo de
        // comentarios, que es multilínea, se quede con la tecla).
        let cmd_enter = ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Enter));
        egui::Modal::new(egui::Id::unique("pr_dialog")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new("🔍 Revisar pull request").strong().size(16.0));
            ui.add_space(4.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut d.url)
                    .hint_text("Pega la URL de la PR (Bitbucket, GitHub, GitLab o Azure DevOps)")
                    .desired_width(f32::INFINITY),
            );
            if d.url.is_empty() {
                r.request_focus();
            }
            let Some(p) = d.pr.clone() else {
                if !d.url.trim().is_empty() {
                    ui.colored_label(theme::STATUS_EXITED, "No reconozco esa URL como una pull request.");
                }
                ui.add_space(6.0);
                if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    close = true;
                }
                return;
            };
            ui.label(
                RichText::new(format!("{} · {}/{} · PR #{}", p.host.label(), p.owner, p.repo, p.id))
                    .color(theme::ACCENT)
                    .strong(),
            );
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label("Repositorio local");
                if d.search_job.is_some() {
                    ui.spinner();
                    ui.label(RichText::new("buscando…").color(theme::MUTED));
                } else if d.candidates.is_empty() {
                    ui.colored_label(theme::STATUS_APPROVAL, "no lo encuentro");
                } else {
                    let sel = d.repo.as_ref().map(|r| display_dir(r)).unwrap_or_default();
                    egui::ComboBox::from_id_salt("pr_repo").selected_text(sel).width(300.0).show_ui(ui, |ui| {
                        for c in d.candidates.clone() {
                            let label = display_dir(&c);
                            ui.selectable_value(&mut d.repo, Some(c), label);
                        }
                    });
                }
            });
            ui.horizontal(|ui| {
                if ui.small_button("📂 Elegir carpeta…").clicked()
                    && let Some(dir) = rfd::FileDialog::new().set_title("Clon local del repositorio").pick_folder()
                {
                    match git::repo_root(&dir) {
                        Some(root) => {
                            if !d.candidates.contains(&root) {
                                d.candidates.insert(0, root.clone());
                            }
                            d.repo = Some(root);
                        }
                        None => d.error = Some("Esa carpeta no es un repositorio git".into()),
                    }
                }
                if d.candidates.is_empty() && d.search_job.is_none() {
                    let dest = self.cfg.project_dirs.first().cloned().unwrap_or_else(home);
                    if ui
                        .small_button(format!("⬇ Clonar en {}", display_dir(&dest)))
                        .on_hover_text(p.clone_url())
                        .clicked()
                    {
                        clone_repo = true;
                    }
                    if ui.small_button("↻ Buscar otra vez").clicked() {
                        d.searched = None;
                    }
                }
            });

            if d.repo.is_some() {
                ui.add_space(8.0);
                match &d.skill {
                    Some(_) => {
                        ui.label(
                            RichText::new(format!("✓ El proyecto tiene la skill «{skill_name}»"))
                                .color(theme::STATUS_DONE)
                                .strong(),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} se abrirá en el proyecto y lanzará  {}",
                                self.cfg.review_agent,
                                pr::review_prompt(&self.cfg.review_command_template, &skill_name, &p, &d.notes)
                            ))
                            .color(theme::MUTED)
                            .size(12.5),
                        );
                    }
                    None => {
                        ui.label(
                            RichText::new(format!("✗ El proyecto no tiene la skill «{skill_name}»"))
                                .color(theme::STATUS_APPROVAL)
                                .strong(),
                        );
                        let reference = &self.cfg.review_reference_repo;
                        let ref_txt = if reference.is_dir() {
                            format!("tomando {} como referencia", display_dir(reference))
                        } else {
                            format!("(no encuentro el proyecto de referencia {}; ajústalo en Ajustes)", display_dir(reference))
                        };
                        ui.label(
                            RichText::new(format!(
                                "{} creará los agentes, instructions y skills del proyecto {ref_txt}, adaptados a su versión \
                                 de Angular y su lógica. Cuando termine, {} lanzará {}.",
                                self.cfg.bootstrap_agent,
                                self.cfg.review_agent,
                                pr::review_prompt(&self.cfg.review_command_template, &skill_name, &p, &d.notes)
                            ))
                            .color(theme::MUTED)
                            .size(12.5),
                        );
                    }
                }
            }
            ui.add_space(8.0);
            ui.label("Comentarios adicionales (opcional)");
            let notes_resp = ui.add(
                egui::TextEdit::multiline(&mut d.notes)
                    .hint_text("p. ej. Es la segunda revisión de esta PR: revisa solo los commits nuevos")
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
            ui.label(
                RichText::new(format!(
                    "Se añaden a la llamada a la skill. Desde este campo, {} empieza la revisión.",
                    if cfg!(target_os = "macos") { "⌘Intro" } else { "Ctrl+Intro" }
                ))
                    .color(theme::MUTED)
                    .size(11.5),
            );
            if let Some(e) = &d.error {
                ui.colored_label(theme::STATUS_EXITED, e);
            }
            ui.add_space(6.0);
            // En el campo de comentarios, Intro hace salto de línea y ⌘Intro empieza la revisión.
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            let enter_starts = cmd_enter || (enter && !notes_resp.has_focus());
            ui.horizontal(|ui| {
                if ui.add_enabled(d.repo.is_some(), egui::Button::new(RichText::new("Empezar revisión").strong())).clicked()
                    || (d.repo.is_some() && enter_starts)
                {
                    start = true;
                }
                if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    close = true;
                }
            });
        });

        if close {
            self.focus_terminal = true;
            return;
        }
        if clone_repo && let Some(p) = d.pr.clone() {
            let dest = self.cfg.project_dirs.first().cloned().filter(|p| p.is_dir()).unwrap_or_else(home);
            let cmd = format!("git clone {} && cd {}", pr::quote(&p.clone_url()), pr::quote(&p.repo));
            let keep = self.active;
            self.spawn(ctx, Launch { cwd: dest, command: Some(cmd), title: Some(format!("Clonando {}", p.repo)), ..Default::default() });
            if !self.tabs.is_empty() {
                self.active = keep.min(self.tabs.len() - 1);
            }
            d.error = Some("Clonando en una pestaña nueva. Cuando termine, pulsa «Buscar otra vez».".into());
        }
        if start && let (Some(p), Some(repo)) = (d.pr.clone(), d.repo.clone()) {
            let notes = d.notes.trim().to_string();
            match d.skill {
                Some(_) => self.launch_copilot_review(ctx, &p, &repo, &notes),
                None => self.launch_bootstrap(ctx, &p, &repo, &notes),
            }
            return; // diálogo cerrado
        }
        self.pr_dialog = Some(d);
    }

    /// Copilot en el proyecto, lanzando la skill de revisión con el ID de la PR.
    fn launch_copilot_review(&mut self, ctx: &egui::Context, p: &PrRef, repo: &std::path::Path, notes: &str) {
        let copilot = self.agent_cmd_or(&self.cfg.review_agent.clone(), "copilot");
        let skill = self.cfg.review_skill.trim().to_string();
        self.spawn(ctx, Launch {
            cwd: repo.to_path_buf(),
            agent: self.agent(&self.cfg.review_agent).map(|a| a.name.clone()),
            title: Some(format!("PR #{} · {}", p.id, p.repo)),
            command: Some(format!("{copilot} -i \"$MULTIWORKIA_PROMPT\"")),
            env: vec![("MULTIWORKIA_PROMPT".to_string(), pr::review_prompt(&self.cfg.review_command_template, &skill, p, notes))],
            review: Some(ReviewTab { pr: p.clone() }),
            ..Default::default()
        });
    }

    /// Claude crea la arquitectura de Copilot (con la skill de revisión) y luego se pasa a Copilot.
    fn launch_bootstrap(&mut self, ctx: &egui::Context, p: &PrRef, repo: &std::path::Path, notes: &str) {
        let claude = self.agent_cmd_or(&self.cfg.bootstrap_agent.clone(), "claude");
        let reference = Some(self.cfg.review_reference_repo.clone()).filter(|r| r.is_dir() && r != repo);
        let mut cmd = claude;
        if let Some(r) = &reference {
            // Para que Claude pueda leer el proyecto de referencia.
            cmd.push_str(&format!(" --add-dir {}", shell_quote(r)));
        }
        cmd.push_str(" \"$MULTIWORKIA_PROMPT\"");
        let prompt = pr::bootstrap_prompt(p, self.cfg.review_skill.trim(), reference.as_deref());
        self.spawn(ctx, Launch {
            cwd: repo.to_path_buf(),
            agent: self.agent(&self.cfg.bootstrap_agent).map(|a| a.name.clone()),
            title: Some(format!("Arquitectura Copilot · {}", p.repo)),
            command: Some(cmd),
            env: vec![("MULTIWORKIA_PROMPT".to_string(), prompt)],
            handoff: Some(Handoff { pr: p.clone(), repo_root: repo.to_path_buf(), notes: notes.to_string() }),
            ..Default::default()
        });
    }

    /// Relevo Claude → Copilot: cuando existe la skill y Claude ha terminado. Se llama desde `tick`.
    fn check_reviews(&mut self, ctx: &egui::Context, now: Instant) {
        let skill = self.cfg.review_skill.trim().to_string();
        let mut launches: Vec<(PrRef, PathBuf, String)> = vec![];
        let mut notes: Vec<(u64, String, String)> = vec![];
        for t in &mut self.tabs {
            if let Some(h) = &t.handoff
                && t.handoff_checked.is_none_or(|c| now - c > Duration::from_secs(2))
            {
                t.handoff_checked = Some(now);
                let settled = matches!(t.tracker.status, TabStatus::Done | TabStatus::Idle)
                    && t.session.shared.since_last_output() > Duration::from_secs(3);
                if settled && pr::find_review_skill(&h.repo_root, &skill).is_some() {
                    launches.push((h.pr.clone(), h.repo_root.clone(), h.notes.clone()));
                    notes.push((
                        t.id,
                        format!("Skill «{skill}» creada"),
                        format!("Copilot empieza la revisión de la PR #{}", h.pr.id),
                    ));
                    t.handoff = None;
                }
            }
        }
        let keep = self.tabs.get(self.active).map(|t| t.id);
        for (p, repo, notes) in launches {
            self.launch_copilot_review(ctx, &p, &repo, &notes);
        }
        if let Some(id) = keep {
            self.active = self.tabs.iter().position(|t| t.id == id).unwrap_or(self.active);
        }
        for (tab_id, title, text) in notes {
            if self.cfg.notify_desktop {
                notify::desktop(
                    &format!("☕ {title}"),
                    "MultiWorkIA",
                    &text,
                    self.cfg.notify_sound.then_some(self.cfg.sound_done.as_str()),
                    &format!("multiworkia-{tab_id}"),
                );
            }
            self.toasts.push(Toast { tab_id, title, text, approval: false, until: Instant::now() + Duration::from_secs(10) });
        }
    }

    fn palette_items(&self) -> Vec<(String, Action)> {
        if let PaletteMode::NewTab { agent } = &self.palette_mode {
            return self.new_tab_items(agent);
        }
        let mut v = vec![];
        for (i, t) in self.tabs.iter().enumerate() {
            v.push((format!("Ir a pestaña: {}  ({})", t.title(), t.tracker.status.label()), Action::Select(i)));
        }
        v.push(("Nueva terminal aquí".into(), Action::NewTab { cwd: None, agent: None }));
        for a in &self.cfg.agents {
            v.push((format!("Nuevo {} aquí", a.name), Action::NewTab { cwd: None, agent: Some(a.name.clone()) }));
            v.push((format!("Nuevo {} en carpeta…", a.name), Action::PickFolder { agent: Some(a.name.clone()) }));
        }
        for dir in self.cfg.recent_projects.iter().filter(|p| p.is_dir()) {
            let d = display_dir(dir);
            v.push((format!("Terminal en {d}"), Action::NewTab { cwd: Some(dir.clone()), agent: None }));
            for a in &self.cfg.agents {
                v.push((format!("{} en {d}", a.name), Action::NewTab { cwd: Some(dir.clone()), agent: Some(a.name.clone()) }));
            }
        }
        for w in &self.cfg.workspaces {
            v.push((format!("Espacio {}: terminal", w.name), Action::OpenWorkspace { name: w.name.clone(), agent: None, worktree: false }));
            for a in &self.cfg.agents {
                v.push((
                    format!("Espacio {}: {}", w.name, a.name),
                    Action::OpenWorkspace { name: w.name.clone(), agent: Some(a.name.clone()), worktree: false },
                ));
                v.push((
                    format!("Espacio {}: {} en worktree nuevo", w.name, a.name),
                    Action::OpenWorkspace { name: w.name.clone(), agent: Some(a.name.clone()), worktree: true },
                ));
            }
        }
        for a in &self.cfg.agents {
            v.push((format!("{} en worktree nuevo (carpetas de esta pestaña)", a.name), Action::NewWorktree { agent: Some(a.name.clone()) }));
        }
        v.push(("Revisar pull request…".into(), Action::ReviewPr));
        v.push(("Gestionar espacios de trabajo".into(), Action::OpenWorkspaceManager));
        if self.split_partner().is_some() {
            v.push(("Quitar pantalla dividida".into(), Action::Unsplit));
        }
        for (i, t) in self.tabs.iter().enumerate() {
            if i != self.active {
                v.push((format!("Pantalla dividida con: {}", t.title()), Action::SplitWith(i)));
            }
        }
        if !self.tabs.is_empty() {
            v.push(("Abrir el proyecto en VS Code".into(), Action::OpenInCode(self.active)));
        }
        if !self.tabs.is_empty() {
            v.push(("Añadir carpeta a esta sesión".into(), Action::AddDirToTab(self.active)));
        }
        v.push(("Ir a la siguiente pestaña pendiente".into(), Action::NextPending));
        v.push((
            format!("{} cafeína (caffeinate -d)", if self.tabs.is_empty() { "Alternar" } else { "Activar/desactivar" }),
            Action::ToggleCaffeine,
        ));
        v.push(("Mostrar/ocultar panel de cambios".into(), Action::ToggleChanges));
        v.push(("Mostrar/ocultar árbol de ficheros".into(), Action::ToggleFiles));
        v.push(("Limpiar historial de la terminal".into(), Action::ClearScrollback));
        if !self.tabs.is_empty() {
            v.push(("Renombrar pestaña actual".into(), Action::StartRename(self.active)));
            v.push(("Duplicar pestaña actual".into(), Action::Duplicate(self.active)));
            v.push(("Reiniciar pestaña actual".into(), Action::Restart(self.active)));
        }
        v.push(("Ajustes".into(), Action::OpenSettings));
        v
    }

    fn palette_ui(&mut self, ctx: &egui::Context) {
        let Some((mut query, mut sel)) = self.palette.take() else { return };
        let items = self.palette_items();
        let words: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
        let filtered: Vec<&(String, Action)> =
            items.iter().filter(|(label, _)| { let l = label.to_lowercase(); words.iter().all(|w| l.contains(w)) }).collect();
        sel = sel.min(filtered.len().saturating_sub(1));
        let mut close = false;
        let mut run: Option<Action> = None;
        let (down, up, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if down {
            sel = (sel + 1).min(filtered.len().saturating_sub(1));
        }
        if up {
            sel = sel.saturating_sub(1);
        }
        if enter && let Some((_, a)) = filtered.get(sel) {
            run = Some(a.clone());
        }
        if esc {
            close = true;
        }
        let hint = match &self.palette_mode {
            PaletteMode::NewTab { agent } => format!(
                "¿Dónde abro {}? Escribe para filtrar · Enter",
                agent.as_deref().map(|a| format!("{a}")).unwrap_or_else(|| "la terminal".into())
            ),
            PaletteMode::Commands => "Escribe un comando, una pestaña o un proyecto…".into(),
        };
        let modal = egui::Modal::new(egui::Id::unique("palette")).show(ctx, |ui| {
            ui.set_width(560.0);
            if matches!(self.palette_mode, PaletteMode::NewTab { .. }) {
                ui.label(RichText::new("Nueva pestaña").strong());
            }
            let r = ui.add(
                egui::TextEdit::singleline(&mut query)
                    .hint_text(hint.as_str())
                    .desired_width(f32::INFINITY),
            );
            r.request_focus();
            if r.changed() {
                sel = 0;
            }
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for (i, (label, a)) in filtered.iter().enumerate() {
                    let resp = ui.selectable_label(i == sel, label.as_str());
                    if i == sel && (down || up) {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() {
                        run = Some(a.clone());
                    }
                }
                if filtered.is_empty() {
                    ui.label(RichText::new("Sin resultados").color(theme::MUTED));
                }
            });
        });
        if modal.should_close() {
            close = true;
        }
        if let Some(a) = run {
            self.pending_actions.push(a);
            self.focus_terminal = true;
            return;
        }
        if close {
            self.focus_terminal = true;
            return;
        }
        self.palette = Some((query, sel));
    }

    fn settings_ui(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.settings.take() else { return };
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        let mut draft_msg = draft.message.take();
        egui::Window::new("Ajustes")
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .default_height(620.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().max_height(ctx.content_rect().height() - 160.0).show(ui, |ui| {
                    let c = &mut draft.cfg;
                    ui.heading("Terminal");
                    ui.horizontal(|ui| {
                        ui.label("Tamaño de letra");
                        ui.add(egui::Slider::new(&mut c.font_size, 8.0..=32.0).step_by(1.0));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Shell");
                        ui.add(egui::TextEdit::singleline(&mut c.shell).hint_text("vacío = $SHELL"));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Carpetas donde buscar repos para revisar PRs");
                        let mut text = c.project_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
                        if ui.add(egui::TextEdit::singleline(&mut text).desired_width(280.0)).changed() {
                            c.project_dirs = text
                                .split(',')
                                .map(|s| s.trim())
                                .filter(|s| !s.is_empty())
                                .map(|s| PathBuf::from(s.replacen('~', &home().to_string_lossy(), 1)))
                                .collect();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Skill de revisión de PRs");
                        ui.add(egui::TextEdit::singleline(&mut c.review_skill).desired_width(140.0));
                        ui.label("Proyecto de referencia");
                        let mut r = c.review_reference_repo.display().to_string();
                        if ui.add(egui::TextEdit::singleline(&mut r).desired_width(220.0)).changed() {
                            c.review_reference_repo = PathBuf::from(r.replacen('~', &home().to_string_lossy(), 1));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Texto que se envía a Copilot");
                        ui.add(egui::TextEdit::singleline(&mut c.review_command_template).desired_width(220.0))
                            .on_hover_text("Marcadores: {skill}, {id} y {url}. Por defecto: /{skill} {id}");
                    });
                    ui.checkbox(&mut c.option_as_meta, "La tecla ⌥ Opción + letra actúa como Meta (Alt)")
                        .on_hover_text("⌥+flechas, ⌥+borrar y ⌥+Enter funcionan siempre. Los números y símbolos (⌥2 = @ en teclado español) nunca se alteran.");
                    ui.checkbox(&mut c.restore_session, "Restaurar las pestañas al abrir la app");
                    ui.horizontal(|ui| {
                        ui.label("Las pestañas nuevas (⌘T, ⌘⇧1…) se abren en");
                        let label = match c.new_tab_location.as_str() {
                            "current" => "la carpeta de la pestaña actual",
                            "home" => "la carpeta personal",
                            _ => "preguntar cada vez",
                        };
                        egui::ComboBox::from_id_salt("new_tab_loc").selected_text(label).show_ui(ui, |ui| {
                            ui.selectable_value(&mut c.new_tab_location, "ask".to_string(), "preguntar cada vez");
                            ui.selectable_value(&mut c.new_tab_location, "current".to_string(), "la carpeta de la pestaña actual");
                            ui.selectable_value(&mut c.new_tab_location, "home".to_string(), "la carpeta personal");
                        });
                    });

                    ui.add_space(8.0);
                    ui.heading("Agentes");
                    ui.label(RichText::new("Comandos que se lanzan en las pestañas de IA. «Reanudar» se usa al restaurar la sesión.").color(theme::MUTED).size(12.0));
                    let mut remove = None;
                    egui::Grid::new("agents").num_columns(5).spacing([8.0, 4.0]).show(ui, |ui| {
                        ui.label("Nombre");
                        ui.label("Comando");
                        ui.label("Reanudar");
                        ui.label("Carpetas extra").on_hover_text("Parámetro para dar acceso a más carpetas (espacios de trabajo). Claude y Copilot: --add-dir. Vacío si el agente no lo admite.");
                        ui.end_row();
                        for (i, a) in c.agents.iter_mut().enumerate() {
                            ui.add_sized([80.0, 22.0], egui::TextEdit::singleline(&mut a.name));
                            ui.add_sized([150.0, 22.0], egui::TextEdit::singleline(&mut a.command));
                            ui.add_sized([150.0, 22.0], egui::TextEdit::singleline(&mut a.resume_command));
                            ui.add_sized([80.0, 22.0], egui::TextEdit::singleline(&mut a.add_dir_flag));
                            if ui.small_button("🗑").clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
                    if let Some(i) = remove {
                        c.agents.remove(i);
                    }
                    if ui.button("+ Añadir agente").clicked() {
                        c.agents.push(Agent {
                            name: "Nuevo".into(),
                            command: String::new(),
                            resume_command: String::new(),
                            add_dir_flag: "--add-dir".into(),
                        });
                    }

                    ui.add_space(8.0);
                    ui.heading("Avisos");
                    ui.checkbox(&mut c.notify_desktop, "Notificación de escritorio");
                    ui.checkbox(&mut c.notify_sound, "Sonido");
                    ui.horizontal(|ui| {
                        ui.label("Sonido al terminar");
                        ui.add(egui::TextEdit::singleline(&mut c.sound_done).desired_width(90.0));
                        ui.label("al pedir aprobación");
                        ui.add(egui::TextEdit::singleline(&mut c.sound_approval).desired_width(90.0));
                    });
                    ui.checkbox(&mut c.bounce_dock, "Hacer rebotar el icono del Dock si la ventana no está activa");
                    ui.checkbox(&mut c.notify_active_tab, "Avisar también de la pestaña que estoy mirando");
                    ui.checkbox(&mut c.notify_long_commands, "Avisar cuando termine un comando largo en terminales normales");
                    ui.horizontal(|ui| {
                        ui.label("Silencio para dar por terminado (s)");
                        ui.add(egui::DragValue::new(&mut c.idle_secs).range(0.5..=60.0).speed(0.1));
                        ui.label("Duración mínima de un comando largo (s)");
                        ui.add(egui::DragValue::new(&mut c.min_work_secs).range(1.0..=600.0).speed(0.5));
                    });

                    ui.add_space(8.0);
                    ui.heading("Detección");
                    ui.label(RichText::new("Expresiones regulares (una por línea, sin distinguir mayúsculas) que se buscan en las últimas líneas de la pantalla.").color(theme::MUTED).size(12.0));
                    ui.label("Piden aprobación:");
                    ui.add(egui::TextEdit::multiline(&mut draft.approval).code_editor().desired_rows(6).desired_width(f32::INFINITY));
                    ui.label("Indican que el agente está trabajando:");
                    ui.add(egui::TextEdit::multiline(&mut draft.working).code_editor().desired_rows(3).desired_width(f32::INFINITY));
                    if ui.button("Restaurar patrones por defecto").clicked() {
                        draft.approval = default_approval_patterns().join("\n");
                        draft.working = default_working_patterns().join("\n");
                    }

                    ui.add_space(8.0);
                    ui.heading("Consejo para Claude Code");
                    ui.label("Haz que Claude Code toque la campana del terminal al terminar o al pedir permiso: MultiWorkIA la detecta al instante y sin depender del texto en pantalla.");
                    ui.horizontal(|ui| {
                        ui.code("\"preferredNotifChannel\": \"terminal_bell\"");
                        ui.label(RichText::new("en ~/.claude/settings.json (o /config → Notifications)").color(theme::MUTED).size(12.0));
                    });
                    if ui.button("Activarlo en ~/.claude/settings.json").clicked() {
                        draft_msg = Some(match crate::config::enable_claude_terminal_bell() {
                            Ok(p) => (format!("Hecho: {} actualizado. Reinicia las sesiones de Claude.", p.display()), false),
                            Err(e) => (e, true),
                        });
                    }
                    if let Some((m, err)) = &draft_msg {
                        ui.colored_label(if *err { theme::STATUS_EXITED } else { theme::STATUS_DONE }, m);
                    }
                    if let Some(p) = Config::path() {
                        ui.add_space(6.0);
                        ui.label(RichText::new(format!("Archivo de configuración: {}", p.display())).size(11.0).color(theme::MUTED));
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Guardar").strong()).clicked() {
                        save = true;
                    }
                    if ui.button("Cancelar").clicked() {
                        cancel = true;
                    }
                });
            });
        if save {
            let lines = |s: &str| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect::<Vec<_>>();
            draft.cfg.approval_patterns = lines(&draft.approval);
            draft.cfg.working_patterns = lines(&draft.working);
            draft.cfg.agents.retain(|a| !a.name.trim().is_empty() && !a.command.trim().is_empty());
            // Conservamos lo que haya cambiado mientras tanto fuera del diálogo.
            draft.cfg.recent_projects = self.cfg.recent_projects.clone();
            draft.cfg.session = self.cfg.session.clone();
            self.cfg = draft.cfg;
            self.patterns = Patterns::from_config(&self.cfg);
            for t in &mut self.tabs {
                t.tracker.is_agent = t.agent.is_some();
            }
            self.cfg.save();
            self.focus_terminal = true;
            return;
        }
        if open && !cancel {
            draft.message = draft_msg;
            self.settings = Some(draft);
        } else {
            self.focus_terminal = true;
        }
    }
}

impl eframe::App for App {
    /// Se llama también con la ventana minimizada u oculta: aquí vigilamos las pestañas
    /// para que los avisos lleguen aunque no estés mirando la app.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.window_focused = ctx.input(|i| {
            let v = i.viewport();
            v.focused.unwrap_or(true) && !v.minimized.unwrap_or(false)
        });
        self.tick(ctx);
        // Seguimos evaluando el estado de las pestañas aunque no llegue salida nueva.
        ctx.request_repaint_after(Duration::from_millis(400));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        let modal_open = self.palette.is_some()
            || self.renaming.is_some()
            || self.confirm_close.is_some()
            || self.worktree_dialog.is_some()
            || self.remove_dialog.is_some()
            || self.pr_dialog.is_some()
            || self.info.is_some();
        if !modal_open {
            self.handle_shortcuts(&ctx);
        }

        egui::Panel::top("tabs")
            .exact_size(38.0)
            .frame(egui::Frame::new().fill(theme::TAB_BAR_BG).inner_margin(egui::Margin { left: 0, right: 0, top: 6, bottom: 0 }))
            .show(ui, |ui| self.tab_bar(ui));

        egui::Panel::bottom("status")
            .exact_size(24.0)
            .frame(egui::Frame::new().fill(theme::TAB_BAR_BG).stroke(Stroke::new(1.0, theme::BORDER)))
            .show(ui, |ui| self.status_bar(ui));

        let (dirs, worktrees) = self
            .tabs
            .get(self.active)
            .map(|t| (t.all_dirs(), t.worktrees.clone()))
            .unwrap_or_default();
        let files_visible = self.tabs.get(self.active).is_some_and(|t| t.show_files);
        self.explorer.sync(&ctx, &dirs, files_visible);
        if files_visible {
            let mut open = true;
            let max_w = (ctx.content_rect().width() * 0.45).max(220.0);
            let resp = egui::Panel::left("explorer")
                .resizable(true)
                .default_size(self.cfg.explorer_width.clamp(180.0, max_w))
                .min_size(180.0)
                .max_size(max_w)
                .frame(egui::Frame::new().fill(theme::PANEL_BG).inner_margin(8).stroke(Stroke::new(1.0, theme::BORDER)))
                .show(ui, |ui| self.explorer.ui(ui, &mut open));
            self.cfg.explorer_width = resp.response.rect.width();
            if !open {
                self.pending_actions.push(Action::ToggleFiles);
            }
        }
        for r in std::mem::take(&mut self.explorer.requests) {
            match r {
                ExplorerRequest::Open(path) => {
                    if let Some(t) = self.tabs.get_mut(self.active) {
                        t.show_changes = true;
                    }
                    self.changes.open_in_editor(path);
                }
                ExplorerRequest::Mention(text) => {
                    if let Some(t) = self.tabs.get(self.active) {
                        t.session.paste(&text);
                    }
                    self.focus_terminal = true;
                }
            }
        }
        let visible = self.changes_visible();
        self.changes.sync(&ctx, dirs, worktrees, visible);
        if visible {
            let mut open = true;
            // Como mucho el 70 % de la ventana, para que siempre se vea la terminal.
            let max_w = (ctx.content_rect().width() * 0.7).max(340.0);
            let resp = egui::Panel::right("changes")
                .resizable(true)
                .default_size(self.cfg.changes_panel_width.clamp(320.0, max_w))
                .min_size(320.0)
                .max_size(max_w)
                .frame(egui::Frame::new().fill(theme::PANEL_BG).inner_margin(10).stroke(Stroke::new(1.0, theme::BORDER)))
                .show(ui, |ui| self.changes.ui(ui, &mut open));
            self.cfg.changes_panel_width = resp.response.rect.width();
            if !open {
                self.pending_actions.push(Action::ToggleChanges);
            }
        }
        for r in std::mem::take(&mut self.changes.requests) {
            self.pending_actions.push(match r {
                PanelRequest::MergeWorktree(w) => Action::MergeWorktree(w),
                PanelRequest::RemoveWorktree(w) => Action::RemoveWorktree(w),
            });
        }

        egui::CentralPanel::no_frame().show(ui, |ui| self.central(ui));

        self.toasts_ui(&ctx);
        self.dialogs(&ctx);

        for a in std::mem::take(&mut self.pending_actions) {
            self.apply(&ctx, a);
        }

        // Título de la ventana con el número de pestañas que te esperan.
        let pending = self.pending_count();
        let title = if pending > 0 { format!("MultiWorkIA — {pending} pendiente(s)") } else { "MultiWorkIA".to_string() };
        if self.last_title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_session();
        self.caffeine.stop();
    }
}

// ------------------------------------------------------------------------------------------
// Helpers de pintado

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

fn status_color(s: TabStatus) -> Color32 {
    match s {
        TabStatus::Idle => theme::STATUS_IDLE,
        TabStatus::Working => theme::STATUS_WORKING,
        TabStatus::NeedsApproval => theme::STATUS_APPROVAL,
        TabStatus::Done => theme::STATUS_DONE,
        TabStatus::Exited => theme::STATUS_EXITED,
    }
}

fn paint_status(p: &egui::Painter, c: Pos2, s: TabStatus, time: f64) {
    let color = status_color(s);
    match s {
        TabStatus::Working => {
            // Arco giratorio
            let r = 5.0;
            let start = (time * 5.0) as f32;
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let a = start + i as f32 / 16.0 * std::f32::consts::PI * 1.4;
                    c + vec2(a.cos() * r, a.sin() * r)
                })
                .collect();
            p.circle_stroke(c, r, Stroke::new(1.5, color.gamma_multiply(0.25)));
            p.add(Shape::line(pts, Stroke::new(1.8, color)));
        }
        TabStatus::NeedsApproval => {
            let pulse = 0.55 + 0.45 * ((time * 4.0).sin() as f32).abs();
            p.circle_filled(c, 6.5, color.gamma_multiply(0.25 * pulse));
            p.circle_filled(c, 4.2, color);
            p.text(c, Align2::CENTER_CENTER, "!", FontId::proportional(8.0), theme::TAB_BAR_BG);
        }
        TabStatus::Done => {
            p.circle_filled(c, 5.0, color);
            p.add(Shape::line(
                vec![c + vec2(-2.4, 0.2), c + vec2(-0.6, 2.0), c + vec2(2.6, -1.8)],
                Stroke::new(1.5, theme::TAB_BAR_BG),
            ));
        }
        TabStatus::Exited => {
            p.circle_stroke(c, 4.0, Stroke::new(1.5, color));
        }
        TabStatus::Idle => {
            p.circle_filled(c, 3.5, color);
        }
    }
}

/// Icono de taza de café pintado a mano (con vapor cuando está activo).
fn coffee_button(ui: &mut egui::Ui, active: bool, time: f64) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(36.0, 28.0), Sense::click());
    let p = ui.painter();
    let hovered = resp.hovered();
    if active {
        p.rect_filled(rect, CornerRadius::same(6), theme::ACCENT.gamma_multiply(0.18));
        p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6)), StrokeKind::Inside);
    } else if hovered {
        p.rect_filled(rect, CornerRadius::same(6), theme::TAB_HOVER_BG);
    }
    let color = if active {
        theme::ACCENT
    } else if hovered {
        theme::FG
    } else {
        theme::MUTED
    };
    let c = rect.center() + vec2(-1.0, 3.0);
    let stroke = Stroke::new(1.6, color);
    // Cuerpo de la taza
    let body = vec![c + vec2(-7.0, -4.0), c + vec2(5.0, -4.0), c + vec2(3.6, 5.0), c + vec2(-5.6, 5.0)];
    if active {
        p.add(Shape::convex_polygon(body, color, Stroke::NONE));
    } else {
        p.add(Shape::closed_line(body, stroke));
    }
    // Asa
    let handle: Vec<Pos2> = (0..=12)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 / 12.0 * std::f32::consts::PI;
            c + vec2(5.0, 0.4) + vec2(a.cos() * 3.0, a.sin() * 3.0)
        })
        .collect();
    p.add(Shape::line(handle, stroke));
    // Plato
    p.line_segment([c + vec2(-9.0, 7.5), c + vec2(7.5, 7.5)], stroke);
    // Vapor
    if active || hovered {
        let t = if hovered { time as f32 } else { 0.0 };
        for k in 0..3 {
            let x0 = -4.0 + k as f32 * 3.6;
            let pts: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let y = -6.0 - i as f32 * 0.9;
                    let x = x0 + ((y * 0.7) + t * 5.0 + k as f32).sin() * 1.1;
                    c + vec2(x, y)
                })
                .collect();
            let alpha = if active { 0.9 } else { 0.4 };
            p.add(Shape::line(pts, Stroke::new(1.2, color.gamma_multiply(alpha))));
        }
        if hovered {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn elide(ui: &egui::Ui, text: &str, font: &FontId, max_w: f32) -> String {
    let width = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE).size().x;
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut n = chars.len();
    while n > 1 {
        n -= 1;
        let s: String = chars[..n].iter().collect::<String>() + "…";
        if width(&s) <= max_w {
            return s;
        }
    }
    "…".into()
}

pub fn setup_style(ctx: &egui::Context) {
    ctx.global_style_mut(|style| {
        style.visuals = egui::Visuals::dark();
        let v = &mut style.visuals;
        v.panel_fill = theme::PANEL_BG;
        v.window_fill = theme::PANEL_BG;
        v.extreme_bg_color = theme::BG;
        v.selection.bg_fill = theme::ACCENT.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0, theme::ACCENT);
        v.hyperlink_color = theme::ACCENT;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, theme::BORDER);
        v.window_corner_radius = CornerRadius::same(10);
        style.spacing.button_padding = Vec2::new(8.0, 4.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_command_with_extra_dirs_and_quotes() {
        let a = Agent {
            name: "Claude".into(),
            command: "claude".into(),
            resume_command: "claude --continue".into(),
            add_dir_flag: "--add-dir".into(),
        };
        let dirs = vec![PathBuf::from("/p/api"), PathBuf::from("/p/mis cosas/it's")];
        assert_eq!(
            agent_command(&a, &dirs, false),
            "claude --add-dir '/p/api' --add-dir '/p/mis cosas/it'\\''s'"
        );
        assert_eq!(agent_command(&a, &[], true), "claude --continue");
        let no_flag = Agent { add_dir_flag: String::new(), ..a };
        assert_eq!(agent_command(&no_flag, &dirs, false), "claude");
    }
}
