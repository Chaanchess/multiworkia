//! Panel lateral: cambios de git (varios repos), acciones (stage, descartar, commit),
//! worktrees, commits, CHANGELOG y un editor de texto.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Layout, RichText, ScrollArea, Sense, Stroke, TextEdit, vec2,
};

use crate::config::WorktreeInfo;
use crate::git::{self, Commit, DiffKind, FileChange, Job, ParsedDiff};
use crate::term::session::display_dir;
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PanelTab {
    Changes,
    Commits,
    Editor,
}

#[derive(Clone, PartialEq, Debug)]
enum DiffTarget {
    All(usize),
    File(usize, String),
    Commit(usize, String),
}

/// Peticiones que el panel hace a la app (afectan a pestañas).
pub enum PanelRequest {
    MergeWorktree(WorktreeInfo),
    RemoveWorktree(WorktreeInfo),
}

#[derive(Clone)]
pub struct RepoState {
    /// Carpeta de la pestaña (o del espacio de trabajo).
    pub dir: PathBuf,
    pub root: Option<PathBuf>,
    pub branch: Option<String>,
    pub files: Vec<FileChange>,
    pub error: Option<String>,
    pub changelog: Option<PathBuf>,
}

impl RepoState {
    pub fn name(&self) -> String {
        let p = self.root.as_ref().unwrap_or(&self.dir);
        p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| display_dir(p))
    }
}

struct StatusResult {
    dirs: Vec<PathBuf>,
    repos: Vec<RepoState>,
}

pub struct ChangesPanel {
    pub tab: PanelTab,
    dirs: Vec<PathBuf>,
    repos: Vec<RepoState>,
    worktrees: Vec<WorktreeInfo>,
    target: Option<DiffTarget>,
    diff: Option<ParsedDiff>,
    diff_title: String,
    commits: Vec<Commit>,
    commits_repo: usize,
    selected_commit: Option<String>,
    status_job: Option<Job<StatusResult>>,
    diff_job: Option<(DiffTarget, Job<String>)>,
    log_job: Option<Job<Result<Vec<Commit>, String>>>,
    action_job: Option<Job<Result<String, String>>>,
    last_refresh: Option<Instant>,
    commit_msgs: Vec<String>,
    confirm_discard: Option<(usize, FileChange)>,
    message: Option<(String, bool, Instant)>,
    pub requests: Vec<PanelRequest>,
    pub auto_refresh: bool,
    pub editor: Editor,
}

impl Default for ChangesPanel {
    fn default() -> Self {
        Self {
            tab: PanelTab::Changes,
            dirs: vec![],
            repos: vec![],
            worktrees: vec![],
            target: Some(DiffTarget::All(0)),
            diff: None,
            diff_title: String::new(),
            commits: vec![],
            commits_repo: 0,
            selected_commit: None,
            status_job: None,
            diff_job: None,
            log_job: None,
            action_job: None,
            last_refresh: None,
            commit_msgs: vec![],
            confirm_discard: None,
            message: None,
            requests: vec![],
            auto_refresh: true,
            editor: Editor::default(),
        }
    }
}

fn badge_color(b: char) -> Color32 {
    match b {
        'A' | 'U' => theme::DIFF_ADD_FG,
        'D' => theme::DIFF_DEL_FG,
        'R' | 'C' => theme::DIFF_HUNK_FG,
        _ => theme::STATUS_APPROVAL,
    }
}

fn load_repos(dirs: &[PathBuf]) -> Vec<RepoState> {
    let mut repos: Vec<RepoState> = vec![];
    for dir in dirs {
        let root = git::repo_root(dir);
        // Dos carpetas del mismo repo se muestran una sola vez.
        if root.is_some() && repos.iter().any(|r| r.root == root) {
            continue;
        }
        let (branch, files, changelog) = match &root {
            Some(r) => (git::branch(r), git::status(r), git::find_changelog(r)),
            None => (None, Ok(vec![]), git::find_changelog(dir)),
        };
        let (files, error) = match files {
            Ok(f) => (f, None),
            Err(e) => (vec![], Some(e)),
        };
        repos.push(RepoState { dir: dir.clone(), root, branch, files, error, changelog });
    }
    repos
}

impl ChangesPanel {
    /// Llamar cada frame con las carpetas de la pestaña activa (la principal primero)
    /// y los worktrees que tiene asociados.
    pub fn sync(&mut self, ctx: &egui::Context, dirs: Vec<PathBuf>, worktrees: Vec<WorktreeInfo>, visible: bool) {
        self.worktrees = worktrees;
        if dirs != self.dirs {
            self.dirs = dirs;
            self.repos.clear();
            self.diff = None;
            self.diff_job = None;
            self.commits.clear();
            self.commits_repo = 0;
            self.selected_commit = None;
            self.target = Some(DiffTarget::All(0));
            self.last_refresh = None;
            self.commit_msgs.clear();
            self.confirm_discard = None;
        }
        if let Some(job) = &self.status_job
            && let Some(res) = job.poll()
        {
            self.status_job = None;
            if let Some(res) = res.filter(|r| r.dirs == self.dirs) {
                self.repos = res.repos;
                self.commit_msgs.resize(self.repos.len(), String::new());
                // Si el archivo seleccionado ya no tiene cambios, volvemos a "todos".
                match self.target.clone() {
                    Some(DiffTarget::File(i, p))
                        if !self.repos.get(i).is_some_and(|r| r.files.iter().any(|f| f.path == p)) =>
                    {
                        self.target = Some(DiffTarget::All(i.min(self.repos.len().saturating_sub(1))));
                    }
                    Some(DiffTarget::All(i)) if i >= self.repos.len() => self.target = Some(DiffTarget::All(0)),
                    _ => {}
                }
                if visible && self.tab == PanelTab::Changes {
                    self.diff_job = None;
                    self.request_diff(ctx);
                }
            }
        }
        if let Some((target, job)) = &self.diff_job
            && let Some(res) = job.poll()
        {
            let target = target.clone();
            self.diff_job = None;
            if Some(&target) == self.target.as_ref() {
                self.diff = Some(git::parse_diff(&res.unwrap_or_default()));
            }
        }
        if let Some(job) = &self.log_job
            && let Some(res) = job.poll()
        {
            self.log_job = None;
            match res {
                Some(Ok(c)) => self.commits = c,
                Some(Err(e)) => self.flash(e, true),
                None => {}
            }
        }
        if let Some(job) = &self.action_job
            && let Some(res) = job.poll()
        {
            self.action_job = None;
            match res {
                Some(Ok(msg)) if !msg.is_empty() => self.flash(msg, false),
                Some(Err(e)) => self.flash(e, true),
                _ => {}
            }
            self.refresh(ctx);
        }

        let due = self.last_refresh.is_none_or(|t| t.elapsed() > Duration::from_secs(3));
        if visible && (self.auto_refresh || self.last_refresh.is_none()) && due && self.status_job.is_none() {
            self.refresh(ctx);
        }
        if visible && self.auto_refresh {
            ctx.request_repaint_after(Duration::from_secs(3));
        }
    }

    pub fn flash(&mut self, msg: impl Into<String>, error: bool) {
        self.message = Some((msg.into(), error, Instant::now()));
    }

    pub fn refresh(&mut self, ctx: &egui::Context) {
        if self.dirs.is_empty() {
            return;
        }
        let dirs = self.dirs.clone();
        self.last_refresh = Some(Instant::now());
        self.status_job = Some(Job::spawn(ctx, move || {
            let repos = load_repos(&dirs);
            StatusResult { dirs, repos }
        }));
        if self.tab == PanelTab::Commits {
            self.request_log(ctx);
        }
    }

    fn run_action(&mut self, ctx: &egui::Context, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        if self.action_job.is_none() {
            self.action_job = Some(Job::spawn(ctx, f));
        }
    }

    fn request_diff(&mut self, ctx: &egui::Context) {
        let Some(target) = self.target.clone() else { return };
        if self.diff_job.is_some() {
            return;
        }
        let idx = match &target {
            DiffTarget::All(i) | DiffTarget::File(i, _) | DiffTarget::Commit(i, _) => *i,
        };
        let Some(repo) = self.repos.get(idx).cloned() else { return };
        let Some(root) = repo.root.clone() else { return };
        let multi = self.repos.len() > 1;
        let prefix = if multi { format!("{} · ", self.display_name(&repo)) } else { String::new() };
        self.diff_title = match &target {
            DiffTarget::All(_) => format!("{prefix}Todos los cambios (vs. último commit)"),
            DiffTarget::File(_, p) => format!("{prefix}{p}"),
            DiffTarget::Commit(_, h) => format!("{prefix}Commit {}", &h[..h.len().min(8)]),
        };
        let files = repo.files.clone();
        let t = target.clone();
        let job = Job::spawn(ctx, move || match t {
            DiffTarget::All(_) => git::diff_all(&root, &files),
            DiffTarget::File(_, p) => match files.iter().find(|f| f.path == p) {
                Some(f) => git::diff_file(&root, f),
                None => String::new(),
            },
            DiffTarget::Commit(_, h) => git::show(&root, &h),
        });
        self.diff_job = Some((target, job));
    }

    fn request_log(&mut self, ctx: &egui::Context) {
        let Some(repo) = self.repos.get(self.commits_repo) else { return };
        let Some(root) = repo.root.clone() else { return };
        if self.log_job.is_none() {
            self.log_job = Some(Job::spawn(ctx, move || git::log(&root, 100)));
        }
    }

    pub fn open_in_editor(&mut self, path: PathBuf) {
        self.editor.open(path);
        self.tab = PanelTab::Editor;
    }

    pub fn changes_count(&self) -> usize {
        self.repos.iter().map(|r| r.files.len()).sum()
    }


    pub fn ui(&mut self, ui: &mut egui::Ui, open: &mut bool) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            let n = self.changes_count();
            let changes_label = if n > 0 { format!("Cambios ({n})") } else { "Cambios".into() };
            if ui.selectable_label(self.tab == PanelTab::Changes, changes_label).clicked() {
                self.tab = PanelTab::Changes;
                self.diff = None;
                self.diff_job = None;
                if matches!(self.target, Some(DiffTarget::Commit(..))) {
                    self.target = Some(DiffTarget::All(0));
                }
                self.request_diff(&ctx);
            }
            if ui.selectable_label(self.tab == PanelTab::Commits, "Commits").clicked() {
                self.tab = PanelTab::Commits;
                self.diff = None;
                self.request_log(&ctx);
            }
            let ed_label = if self.editor.dirty() { "Editor ●" } else { "Editor" };
            if ui.selectable_label(self.tab == PanelTab::Editor, ed_label).clicked() {
                self.tab = PanelTab::Editor;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("✕").on_hover_text("Cerrar panel (⌘E)").clicked() {
                    *open = false;
                }
                if ui.button("⟳").on_hover_text("Actualizar").clicked() {
                    self.refresh(&ctx);
                    self.diff_job = None;
                    self.request_diff(&ctx);
                }
                ui.toggle_value(&mut self.auto_refresh, "auto").on_hover_text("Actualizar cada 3 s");
                if self.action_job.is_some() || self.status_job.is_some() {
                    ui.spinner();
                }
            });
        });

        if let Some((msg, err, at)) = &self.message {
            if at.elapsed() < Duration::from_secs(if *err { 12 } else { 5 }) {
                ui.colored_label(if *err { theme::STATUS_EXITED } else { theme::STATUS_DONE }, msg);
            } else {
                self.message = None;
            }
        }
        ui.separator();

        match self.tab {
            PanelTab::Changes => self.changes_ui(ui),
            PanelTab::Commits => self.commits_ui(ui),
            PanelTab::Editor => {
                let base = self.repos.first().and_then(|r| r.root.clone()).or_else(|| self.dirs.first().cloned());
                self.editor.ui(ui, base.as_deref())
            }
        }
        self.discard_dialog(&ctx);
    }

    fn worktree_for(&self, repo: &RepoState) -> Option<WorktreeInfo> {
        let root = repo.root.as_ref()?;
        self.worktrees.iter().find(|w| &w.path == root).cloned()
    }

    /// Nombre a mostrar: en un worktree, el del repo original.
    fn display_name(&self, repo: &RepoState) -> String {
        match self.worktree_for(repo) {
            Some(w) => w.repo_root.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| repo.name()),
            None => repo.name(),
        }
    }

    fn repo_header(&mut self, ui: &mut egui::Ui, idx: usize) {
        let repo = self.repos[idx].clone();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("📁 {}", self.display_name(&repo))).strong());
            if let Some(b) = &repo.branch {
                ui.label(RichText::new(format!("⎇ {b}")).color(theme::ACCENT));
            }
            if !repo.files.is_empty() {
                ui.label(RichText::new(format!("{} cambios", repo.files.len())).color(theme::MUTED).size(12.0));
            }
            if let Some(cl) = repo.changelog.clone()
                && ui.small_button("📄 CHANGELOG").on_hover_text(cl.display().to_string()).clicked()
            {
                self.open_in_editor(cl);
            }
        });
        if let Some(wt) = self.worktree_for(&repo) {
            egui::Frame::new()
                .fill(Color32::from_rgb(0x1c, 0x26, 0x33))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(6)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if wt.review {
                            ui.label(
                                RichText::new(format!("🔍 Worktree de revisión «{}» · destino «{}»", wt.branch, wt.base_branch))
                                    .color(theme::DIFF_HUNK_FG)
                                    .size(12.5),
                            );
                            if ui.small_button("Eliminar worktree…").on_hover_text("Cuando termines la revisión").clicked() {
                                self.requests.push(PanelRequest::RemoveWorktree(wt.clone()));
                            }
                            return;
                        }
                        ui.label(
                            RichText::new(format!("🌿 Worktree «{}» · sale de «{}»", wt.branch, wt.base_branch))
                                .color(theme::DIFF_HUNK_FG)
                                .size(12.5),
                        );
                        if ui
                            .small_button(format!("Fusionar en {}", wt.base_branch))
                            .on_hover_text("Fusiona los commits de esta rama en la rama base del repo principal (merge --no-ff)")
                            .clicked()
                        {
                            self.requests.push(PanelRequest::MergeWorktree(wt.clone()));
                        }
                        if ui.small_button("Eliminar worktree…").clicked() {
                            self.requests.push(PanelRequest::RemoveWorktree(wt.clone()));
                        }
                    });
                });
        }
        if repo.root.is_none() {
            ui.label(RichText::new("No es un repositorio git.").color(theme::MUTED).size(12.0));
        }
        if let Some(e) = &repo.error {
            ui.colored_label(theme::STATUS_EXITED, e);
        }
    }

    fn commit_box(&mut self, ui: &mut egui::Ui, idx: usize) {
        let ctx = ui.ctx().clone();
        let repo = self.repos[idx].clone();
        let Some(root) = repo.root.clone() else { return };
        if repo.files.is_empty() {
            return;
        }
        let any_staged = repo.files.iter().any(|f| f.staged());
        if self.commit_msgs.len() <= idx {
            self.commit_msgs.resize(idx + 1, String::new());
        }
        let mut do_commit = false;
        let mut stage_all = false;
        ui.horizontal(|ui| {
            let r = ui.add(
                TextEdit::singleline(&mut self.commit_msgs[idx])
                    .hint_text("Mensaje de commit")
                    .desired_width((ui.available_width() - 190.0).max(120.0)),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                do_commit = true;
            }
            let label = if any_staged { "✔ Commit" } else { "✔ Commit (todo)" };
            let tip = if any_staged {
                "Hace commit de los archivos preparados (marcados con ●)"
            } else {
                "No hay nada preparado: prepara todos los cambios y hace commit"
            };
            let enabled = !self.commit_msgs[idx].trim().is_empty() && self.action_job.is_none();
            if ui.add_enabled(enabled, egui::Button::new(label)).on_hover_text(tip).clicked() {
                do_commit = true;
            }
            if ui.small_button("＋ todo").on_hover_text("Preparar todos los cambios (git add -A)").clicked() {
                stage_all = true;
            }
        });
        if do_commit && !self.commit_msgs[idx].trim().is_empty() {
            let msg = std::mem::take(&mut self.commit_msgs[idx]);
            let r = root.clone();
            self.run_action(&ctx, move || git::commit(&r, &msg, !any_staged).map(|s| format!("Commit creado: {s}")));
        }
        if stage_all {
            let r = root.clone();
            self.run_action(&ctx, move || git::stage_all(&r).map(|_| String::new()));
        }
    }

    fn changes_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.repos.is_empty() {
            if self.status_job.is_some() {
                ui.spinner();
            } else {
                ui.label(RichText::new("Sin carpeta").color(theme::MUTED));
            }
            return;
        }
        let total = self.changes_count();
        let list_h = (ui.available_height() * if total == 0 { 0.9 } else { 0.42 }).clamp(80.0, 380.0);
        let mut clicked: Option<DiffTarget> = None;
        let mut open_file: Option<PathBuf> = None;
        let mut action: Option<(usize, FileChange, &'static str)> = None;
        ScrollArea::vertical().id_salt("files").max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
            for idx in 0..self.repos.len() {
                if idx > 0 {
                    ui.add_space(6.0);
                    ui.separator();
                }
                self.repo_header(ui, idx);
                let repo = self.repos[idx].clone();
                if repo.root.is_some() && repo.files.is_empty() && repo.error.is_none() {
                    ui.label(RichText::new("✓ Sin cambios").color(theme::STATUS_DONE).size(12.5));
                    continue;
                }
                if repo.root.is_none() {
                    continue;
                }
                self.commit_box(ui, idx);
                let all_sel = self.target == Some(DiffTarget::All(idx));
                if ui.selectable_label(all_sel, RichText::new("Σ  Todos los cambios").strong()).clicked() {
                    clicked = Some(DiffTarget::All(idx));
                }
                for f in &repo.files {
                    let sel = self.target == Some(DiffTarget::File(idx, f.path.clone()));
                    let b = f.badge();
                    let (dir, name) = match f.path.rfind('/') {
                        Some(i) => (&f.path[..=i], &f.path[i + 1..]),
                        None => ("", f.path.as_str()),
                    };
                    ui.horizontal(|ui| {
                        let mut job = egui::text::LayoutJob::default();
                        let mono = FontId::monospace(12.0);
                        let staged_mark = if f.staged() { "●" } else { " " };
                        job.append(staged_mark, 0.0, egui::TextFormat::simple(mono.clone(), theme::DIFF_ADD_FG));
                        job.append(&format!("{b} "), 0.0, egui::TextFormat::simple(mono.clone(), badge_color(b)));
                        job.append(name, 0.0, egui::TextFormat::simple(FontId::proportional(13.0), theme::FG));
                        if !dir.is_empty() {
                            job.append(
                                &format!("  {dir}"),
                                0.0,
                                egui::TextFormat::simple(FontId::proportional(11.5), theme::MUTED),
                            );
                        }
                        // Recortamos para que una ruta larga no ensanche el panel.
                        job.wrap = egui::text::TextWrapping::truncate_at_width((ui.available_width() - 64.0).max(60.0));
                        let r = ui.selectable_label(sel, job);
                        let r = if f.staged() { r.on_hover_text("● = preparado para commit") } else { r };
                        if r.clicked() {
                            clicked = Some(DiffTarget::File(idx, f.path.clone()));
                        }
                        if r.double_clicked() && !f.deleted() {
                            open_file = repo.root.as_ref().map(|root| root.join(&f.path));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("↺").on_hover_text("Descartar cambios de este archivo").clicked() {
                                action = Some((idx, f.clone(), "discard"));
                            }
                            if f.staged() && !f.unstaged() {
                                if ui.small_button("−").on_hover_text("Quitar de preparados").clicked() {
                                    action = Some((idx, f.clone(), "unstage"));
                                }
                            } else if ui.small_button("＋").on_hover_text("Preparar para commit").clicked() {
                                action = Some((idx, f.clone(), "stage"));
                            }
                        });
                        r.context_menu(|ui| {
                            if !f.deleted() && ui.button("Abrir en el editor").clicked() {
                                open_file = repo.root.as_ref().map(|root| root.join(&f.path));
                                ui.close();
                            }
                            if !f.deleted()
                                && let Some(root) = repo.root.as_ref()
                                && ui.button("Abrir en VS Code").clicked()
                            {
                                open_in_code(Some(root), &root.join(&f.path));
                                ui.close();
                            }
                            if ui.button("Copiar ruta").clicked() {
                                ui.ctx().copy_text(f.path.clone());
                                ui.close();
                            }
                        });
                    });
                }
            }
        });
        if let Some((idx, f, kind)) = action
            && let Some(root) = self.repos.get(idx).and_then(|r| r.root.clone())
        {
            match kind {
                "stage" => self.run_action(&ctx, move || git::stage(&root, &f).map(|_| String::new())),
                "unstage" => self.run_action(&ctx, move || git::unstage(&root, &f).map(|_| String::new())),
                _ => self.confirm_discard = Some((idx, f)),
            }
        }
        if let Some(t) = clicked {
            self.target = Some(t);
            self.diff = None;
            self.diff_job = None;
            self.request_diff(&ctx);
        }
        if let Some(p) = open_file {
            self.open_in_editor(p);
            return;
        }
        if total == 0 {
            return;
        }
        ui.separator();
        self.diff_header(ui);
        if self.diff.is_none() && self.diff_job.is_none() {
            self.request_diff(&ctx);
        }
        self.diff_view(ui);
    }

    fn discard_dialog(&mut self, ctx: &egui::Context) {
        let Some((idx, f)) = self.confirm_discard.clone() else { return };
        let Some(root) = self.repos.get(idx).and_then(|r| r.root.clone()) else {
            self.confirm_discard = None;
            return;
        };
        let what = if f.untracked() {
            format!("Se borrará el archivo nuevo «{}». No se puede deshacer.", f.path)
        } else {
            format!("«{}» volverá a como estaba en el último commit y se perderán sus cambios. No se puede deshacer.", f.path)
        };
        egui::Modal::new(egui::Id::unique("discard")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("¿Descartar cambios?").strong());
            ui.label(what);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Descartar").color(theme::STATUS_EXITED)).clicked() {
                    let file = f.clone();
                    let r = root.clone();
                    self.run_action(ctx, move || git::discard(&r, &file).map(|_| format!("Descartado: {}", file.path)));
                    self.confirm_discard = None;
                }
                if ui.button("Cancelar").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.confirm_discard = None;
                }
            });
        });
    }

    fn diff_header(&mut self, ui: &mut egui::Ui) {
        ui.add(egui::Label::new(RichText::new(&self.diff_title).strong()).truncate());
        ui.horizontal(|ui| {
            if let Some(d) = &self.diff {
                ui.label(RichText::new(format!("+{}", d.added)).color(theme::DIFF_ADD_FG));
                ui.label(RichText::new(format!("−{}", d.removed)).color(theme::DIFF_DEL_FG));
            }
            if self.diff_job.is_some() {
                ui.spinner();
            }
            if let Some(DiffTarget::File(idx, p)) = self.target.clone()
                && let Some(root) = self.repos.get(idx).and_then(|r| r.root.clone())
            {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let full = root.join(&p);
                    if full.is_file() {
                        if ui.small_button("Abrir en VS Code").on_hover_text("Abre el proyecto en VS Code con este archivo").clicked() {
                            open_in_code(Some(&root), &full);
                        }
                        if ui.small_button("✎ Editar").clicked() {
                            self.open_in_editor(full);
                        }
                    }
                });
            }
        });
    }

    fn diff_view(&self, ui: &mut egui::Ui) {
        let Some(diff) = &self.diff else { return };
        let font = FontId::monospace(12.5);
        let (cw, row_h) = ui.ctx().fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font).ceil() + 2.0));
        let max_chars = diff.lines.iter().map(|l| l.text.chars().count()).max().unwrap_or(0);
        let gutter = cw * 11.0;
        let width = (gutter + cw * (max_chars as f32 + 2.0)).max(ui.available_width());
        // `show_rows` suma item_spacing.y a cada fila: lo ponemos a 0 antes para que el cálculo cuadre.
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::both().id_salt("diff").auto_shrink([false, false]).show_rows(
            ui,
            row_h,
            diff.lines.len(),
            |ui, range| {
                for line in &diff.lines[range] {
                    let (rect, _) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
                    let p = ui.painter();
                    let (bg, fg) = match line.kind {
                        DiffKind::Add => (Some(theme::DIFF_ADD_BG), theme::DIFF_ADD_FG),
                        DiffKind::Del => (Some(theme::DIFF_DEL_BG), theme::DIFF_DEL_FG),
                        DiffKind::Hunk => (Some(Color32::from_rgb(0x1c, 0x26, 0x33)), theme::DIFF_HUNK_FG),
                        DiffKind::FileHeader => (Some(Color32::from_rgb(0x26, 0x29, 0x31)), theme::FG),
                        DiffKind::Meta => (None, theme::MUTED),
                        DiffKind::Context => (None, Color32::from_rgb(0xb8, 0xbe, 0xc8)),
                    };
                    if let Some(bg) = bg {
                        p.rect_filled(rect, CornerRadius::ZERO, bg);
                    }
                    let fmt = |n: Option<u32>| n.map(|n| format!("{n:>4}")).unwrap_or_else(|| "    ".into());
                    let nums = format!("{} {}", fmt(line.old_no), fmt(line.new_no));
                    let y = rect.top() + 1.0;
                    p.text(egui::pos2(rect.left() + 4.0, y), egui::Align2::LEFT_TOP, nums, font.clone(), theme::STATUS_IDLE);
                    let text = line.text.replace('\t', "    ");
                    let bold = line.kind == DiffKind::FileHeader;
                    p.text(egui::pos2(rect.left() + gutter, y), egui::Align2::LEFT_TOP, &text, font.clone(), fg);
                    if bold {
                        p.text(egui::pos2(rect.left() + gutter + 0.6, y), egui::Align2::LEFT_TOP, text, font.clone(), fg);
                    }
                }
            },
        );
    }

    fn commits_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.repos.len() > 1 {
            let names: Vec<String> = self.repos.iter().map(|r| self.display_name(r)).collect();
            let mut sel = self.commits_repo.min(names.len() - 1);
            egui::ComboBox::from_label("Repositorio").selected_text(&names[sel]).show_ui(ui, |ui| {
                for (i, n) in names.iter().enumerate() {
                    ui.selectable_value(&mut sel, i, n);
                }
            });
            if sel != self.commits_repo {
                self.commits_repo = sel;
                self.commits.clear();
                self.selected_commit = None;
                self.log_job = None;
                self.diff = None;
                self.request_log(&ctx);
            }
        }
        if self.commits.is_empty() {
            if self.log_job.is_some() {
                ui.spinner();
            } else {
                self.request_log(&ctx);
                ui.label(RichText::new("Sin commits").color(theme::MUTED));
            }
            return;
        }
        let list_h = (ui.available_height() * 0.38).clamp(100.0, 320.0);
        let mut pick = None;
        ScrollArea::vertical().id_salt("commits").max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
            for c in &self.commits {
                let sel = self.selected_commit.as_deref() == Some(c.hash.as_str());
                let mut job = egui::text::LayoutJob::default();
                job.append(&c.short, 0.0, egui::TextFormat::simple(FontId::monospace(12.0), theme::ACCENT));
                job.append(&format!("  {}", c.subject), 0.0, egui::TextFormat::simple(FontId::proportional(13.0), theme::FG));
                job.append(
                    &format!("  · {} · {}", c.author, c.when),
                    0.0,
                    egui::TextFormat::simple(FontId::proportional(11.5), theme::MUTED),
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(ui.available_width().max(60.0));
                if ui.selectable_label(sel, job).on_hover_text(&c.subject).clicked() {
                    pick = Some(c.hash.clone());
                }
            }
        });
        if let Some(h) = pick {
            self.selected_commit = Some(h.clone());
            self.target = Some(DiffTarget::Commit(self.commits_repo, h));
            self.diff = None;
            self.diff_job = None;
            self.request_diff(&ctx);
        }
        ui.separator();
        if matches!(self.target, Some(DiffTarget::Commit(..))) {
            self.diff_header(ui);
            self.diff_view(ui);
        } else {
            ui.label(RichText::new("Selecciona un commit para ver su diff").color(theme::MUTED));
        }
    }
}

pub fn open_external(path: &Path) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(opener).arg(path).spawn();
}

/// Ejecutable `code` de VS Code. Una app abierta desde el Finder no tiene el PATH del usuario,
/// así que se busca también dentro del propio VS Code.
fn code_cli() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = vec![
        "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code".into(),
        "/opt/homebrew/bin/code".into(),
        "/usr/local/bin/code".into(),
        "/usr/bin/code".into(),
        "/snap/bin/code".into(),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.insert(1, home.join("Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Abre `file` en VS Code dentro de la ventana de su proyecto (`root`): si ese proyecto ya está
/// abierto se reutiliza su ventana. Si VS Code no está instalado, usa la app por defecto.
pub fn open_in_code(root: Option<&Path>, file: &Path) {
    let root = root.map(Path::to_path_buf).or_else(|| crate::git::repo_root(file.parent().unwrap_or(file)));
    if let Some(code) = code_cli() {
        let mut cmd = std::process::Command::new(code);
        if let Some(r) = &root {
            cmd.arg(r);
        }
        cmd.arg("-g").arg(file);
        if cmd.spawn().is_ok() {
            return;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        cmd.args(["-a", "Visual Studio Code"]);
        if let Some(r) = &root {
            cmd.arg(r);
        }
        if cmd.arg(file).status().is_ok_and(|s| s.success()) {
            return;
        }
    }
    open_external(file);
}

// ==========================================================================================

#[derive(Default)]
pub struct Editor {
    pub path: Option<PathBuf>,
    text: String,
    saved: String,
    message: Option<(String, bool)>,
    request_focus: bool,
}

impl Editor {
    pub fn dirty(&self) -> bool {
        self.path.is_some() && self.text != self.saved
    }

    pub fn open(&mut self, path: PathBuf) {
        match std::fs::read(&path) {
            Ok(bytes) => {
                if bytes.len() > 5 * 1024 * 1024 {
                    self.message = Some(("Archivo demasiado grande para el editor (>5 MB)".into(), true));
                    return;
                }
                if bytes.contains(&0) {
                    self.message = Some(("Parece un archivo binario; no se abre en el editor".into(), true));
                    return;
                }
                self.text = String::from_utf8_lossy(&bytes).into_owned();
                self.saved = self.text.clone();
                self.path = Some(path);
                self.message = None;
                self.request_focus = true;
            }
            Err(e) => self.message = Some((format!("No se pudo abrir: {e}"), true)),
        }
    }

    pub fn save(&mut self) {
        let Some(path) = &self.path else { return };
        match std::fs::write(path, &self.text) {
            Ok(_) => {
                self.saved = self.text.clone();
                self.message = Some(("Guardado".into(), false));
            }
            Err(e) => self.message = Some((format!("Error al guardar: {e}"), true)),
        }
    }

    fn language(&self) -> String {
        let Some(p) = &self.path else { return "txt".into() };
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if name == "dockerfile" {
            return "dockerfile".into();
        }
        if name == "makefile" {
            return "makefile".into();
        }
        p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "txt".into())
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, base_dir: Option<&Path>) {
        ui.horizontal(|ui| {
            if ui.button("📂 Abrir…").clicked() {
                let mut dlg = rfd::FileDialog::new();
                if let Some(d) = base_dir {
                    dlg = dlg.set_directory(d);
                }
                if let Some(p) = dlg.pick_file() {
                    self.open(p);
                }
            }
            let can_save = self.dirty();
            if ui.add_enabled(can_save, egui::Button::new("💾 Guardar")).on_hover_text("⌘S").clicked() {
                self.save();
            }
            if self.path.is_some() && ui.button("↺ Recargar").on_hover_text("Descartar cambios y releer del disco").clicked() {
                if let Some(p) = self.path.clone() {
                    self.open(p);
                }
            }
            if let Some(p) = &self.path
                && ui.small_button("Abrir en VS Code").on_hover_text("Abre el proyecto en VS Code con este archivo").clicked()
            {
                open_in_code(None, p);
            }
        });
        if let Some(p) = &self.path {
            let shown = match base_dir.and_then(|b| p.strip_prefix(b).ok()) {
                Some(rel) => rel.display().to_string(),
                None => display_dir(p),
            };
            let mut t = RichText::new(shown).monospace();
            if self.dirty() {
                t = t.color(theme::STATUS_APPROVAL);
            }
            ui.label(t);
        }
        if let Some((msg, err)) = &self.message {
            ui.colored_label(if *err { theme::STATUS_EXITED } else { theme::STATUS_DONE }, msg);
        }
        if self.path.is_none() {
            ui.add_space(20.0);
            ui.label(RichText::new("Abre un archivo, o haz doble clic en un archivo de la lista de cambios.").color(theme::MUTED));
            return;
        }

        // ⌘S / Ctrl+S
        let save_sc = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
        if ui.input_mut(|i| i.consume_shortcut(&save_sc)) {
            self.save();
        }

        let lang = self.language();
        let theme_code = egui_extras::syntax_highlighting::CodeTheme::dark(13.0);
        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
            let mut job = egui_extras::syntax_highlighting::highlight(ui.ctx(), ui.style(), &theme_code, buf.as_str(), &lang);
            job.wrap.max_width = wrap;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let frame = egui::Frame::new()
            .fill(theme::BG)
            .stroke(Stroke::new(1.0, theme::BORDER))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(6);
        frame.show(ui, |ui| {
            ScrollArea::both().id_salt("editor").auto_shrink([false, false]).show(ui, |ui| {
                let r = ui.add(
                    TextEdit::multiline(&mut self.text)
                        .font(egui::TextStyle::Monospace)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                        .desired_rows(40)
                        .lock_focus(true)
                        .frame(egui::Frame::NONE)
                        .layouter(&mut layouter),
                );
                if std::mem::take(&mut self.request_focus) {
                    r.request_focus();
                }
            });
        });
    }
}
