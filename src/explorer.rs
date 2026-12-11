//! Panel izquierdo: árbol de ficheros del proyecto de la pestaña activa, con estado de git
//! y búsqueda por nombre.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, FontId, Layout, RichText, ScrollArea, TextEdit};

use crate::git::{self, Job};
use crate::term::session::display_dir;
use crate::theme;

/// Carpetas pesadas: se muestran atenuadas y no se recorren al buscar.
const HEAVY: [&str; 12] =
    ["node_modules", ".git", "dist", "build", "target", ".angular", "coverage", "Pods", ".next", ".nx", ".gradle", "www"];
/// Nunca se muestran.
const HIDDEN: [&str; 2] = [".git", ".DS_Store"];

#[derive(Clone)]
struct Entry {
    name: String,
    path: PathBuf,
    is_dir: bool,
}

/// Lo que el explorador pide a la app.
pub enum ExplorerRequest {
    /// Abrir el archivo en el editor del panel.
    Open(PathBuf),
    /// Escribir `@ruta` en la terminal (para mencionar el archivo al agente).
    Mention(String),
}

#[derive(Default)]
pub struct Explorer {
    roots: Vec<PathBuf>,
    expanded: HashSet<PathBuf>,
    cache: HashMap<PathBuf, (Instant, Vec<Entry>)>,
    /// Estado git: ruta absoluta → letra (M, A, D, U…). Incluye carpetas que contienen cambios ('•').
    status: HashMap<PathBuf, char>,
    status_job: Option<Job<HashMap<PathBuf, char>>>,
    status_at: Option<Instant>,
    query: String,
    search: Option<(String, Job<Vec<PathBuf>>)>,
    results: Vec<PathBuf>,
    results_for: String,
    selected: Option<PathBuf>,
    pub requests: Vec<ExplorerRequest>,
}

fn list_dir(dir: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<Entry> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if HIDDEN.contains(&name.as_str()) {
                return None;
            }
            let path = e.path();
            let is_dir = path.is_dir();
            Some(Entry { name, path, is_dir })
        })
        .collect();
    v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

fn load_status(roots: &[PathBuf]) -> HashMap<PathBuf, char> {
    let mut map = HashMap::new();
    for r in roots {
        let Some(root) = git::repo_root(r) else { continue };
        let Ok(files) = git::status(&root) else { continue };
        for f in files {
            let full = root.join(&f.path);
            // Las carpetas que contienen cambios llevan un punto.
            let mut p = full.parent();
            while let Some(dir) = p {
                if !dir.starts_with(&root) || dir == root {
                    break;
                }
                map.entry(dir.to_path_buf()).or_insert('•');
                p = dir.parent();
            }
            map.insert(full, f.badge());
        }
    }
    map
}

/// Busca archivos cuyo nombre contenga todas las palabras de `query` (sin carpetas pesadas).
fn search_files(roots: &[PathBuf], query: &str, limit: usize) -> Vec<PathBuf> {
    let words: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
    let mut out = vec![];
    let mut stack: Vec<PathBuf> = roots.to_vec();
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            visited += 1;
            if visited > 60_000 || out.len() >= limit {
                return out;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let path = e.path();
            if path.is_dir() {
                if !HEAVY.contains(&name.as_str()) && !HIDDEN.contains(&name.as_str()) {
                    stack.push(path);
                }
            } else {
                let rel = roots
                    .iter()
                    .find_map(|r| path.strip_prefix(r).ok())
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_else(|| name.to_lowercase());
                if words.iter().all(|w| rel.contains(w)) {
                    out.push(path);
                }
            }
        }
    }
    out.sort();
    out
}

fn status_color(c: char) -> egui::Color32 {
    match c {
        'A' | 'U' => theme::DIFF_ADD_FG,
        'D' => theme::DIFF_DEL_FG,
        'R' | 'C' => theme::DIFF_HUNK_FG,
        '•' => theme::STATUS_APPROVAL,
        _ => theme::STATUS_APPROVAL,
    }
}

impl Explorer {
    /// Raíces a mostrar: la raíz del repo de cada carpeta de la pestaña (o la carpeta si no es repo).
    pub fn sync(&mut self, ctx: &egui::Context, dirs: &[PathBuf], visible: bool) {
        let mut roots: Vec<PathBuf> = vec![];
        for d in dirs {
            let r = git::repo_root(d).unwrap_or_else(|| d.clone());
            if !roots.contains(&r) {
                roots.push(r);
            }
        }
        if roots != self.roots {
            for r in &roots {
                self.expanded.insert(r.clone());
            }
            self.roots = roots;
            self.status.clear();
            self.status_at = None;
            self.results.clear();
            self.results_for.clear();
        }
        if !visible {
            return;
        }
        if let Some(job) = &self.status_job
            && let Some(res) = job.poll()
        {
            self.status_job = None;
            if let Some(map) = res {
                self.status = map;
            }
        }
        if self.status_job.is_none() && self.status_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            self.status_at = Some(Instant::now());
            let roots = self.roots.clone();
            self.status_job = Some(Job::spawn(ctx, move || load_status(&roots)));
        }
        if let Some((q, job)) = &self.search
            && let Some(res) = job.poll()
        {
            self.results_for = q.clone();
            self.results = res.unwrap_or_default();
            self.search = None;
        }
        ctx.request_repaint_after(Duration::from_secs(3));
    }

    fn children(&mut self, dir: &Path) -> Vec<Entry> {
        let fresh = self.cache.get(dir).is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(3));
        if !fresh {
            let v = list_dir(dir);
            self.cache.insert(dir.to_path_buf(), (Instant::now(), v));
        }
        self.cache.get(dir).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    fn rel(&self, p: &Path) -> String {
        self.roots
            .iter()
            .find_map(|r| p.strip_prefix(r).ok())
            .map(|r| r.to_string_lossy().to_string())
            .unwrap_or_else(|| p.display().to_string())
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, open: &mut bool) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Archivos").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("✕").on_hover_text("Cerrar (⌘B)").clicked() {
                    *open = false;
                }
                if ui.button("⟳").on_hover_text("Actualizar").clicked() {
                    self.cache.clear();
                    self.status_at = None;
                }
                if ui.button("⊟").on_hover_text("Plegar todo").clicked() {
                    self.expanded.retain(|p| self.roots.contains(p));
                }
            });
        });
        let r = ui.add(TextEdit::singleline(&mut self.query).hint_text("🔍 Buscar archivo…").desired_width(f32::INFINITY));
        if r.changed() {
            let q = self.query.trim().to_string();
            if q.len() >= 2 {
                let roots = self.roots.clone();
                let qq = q.clone();
                self.search = Some((q, Job::spawn(&ctx, move || search_files(&roots, &qq, 300))));
            } else {
                self.results.clear();
                self.results_for.clear();
            }
        }
        ui.add_space(2.0);

        ScrollArea::vertical().id_salt("explorer").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            if self.query.trim().len() >= 2 {
                self.results_ui(ui);
                return;
            }
            for root in self.roots.clone() {
                self.dir_row(ui, &root, 0, true);
            }
        });
    }

    fn results_ui(&mut self, ui: &mut egui::Ui) {
        if self.search.is_some() && self.results_for != self.query.trim() {
            ui.spinner();
            return;
        }
        if self.results.is_empty() {
            ui.label(RichText::new("Sin resultados").color(theme::MUTED));
            return;
        }
        for p in self.results.clone() {
            let rel = self.rel(&p);
            let (dir, name) = match rel.rfind('/') {
                Some(i) => (rel[..=i].to_string(), rel[i + 1..].to_string()),
                None => (String::new(), rel.clone()),
            };
            let mut job = egui::text::LayoutJob::default();
            let color = self.status.get(&p).map(|c| status_color(*c)).unwrap_or(theme::FG);
            job.append(&name, 0.0, egui::TextFormat::simple(FontId::proportional(13.0), color));
            job.append(&format!("  {dir}"), 0.0, egui::TextFormat::simple(FontId::proportional(11.0), theme::MUTED));
            job.wrap = egui::text::TextWrapping::truncate_at_width(ui.available_width());
            let resp = ui.selectable_label(self.selected.as_ref() == Some(&p), job);
            self.file_interactions(&resp, &p);
        }
    }

    fn dir_row(&mut self, ui: &mut egui::Ui, dir: &Path, depth: usize, is_root: bool) {
        let open = self.expanded.contains(dir);
        let name = if is_root {
            dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| display_dir(dir))
        } else {
            dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
        };
        let heavy = HEAVY.contains(&name.as_str());
        let mut job = egui::text::LayoutJob::default();
        let indent = "   ".repeat(depth);
        let arrow = if open { "▾ " } else { "▸ " };
        let color = if heavy {
            theme::STATUS_IDLE
        } else if is_root {
            theme::ACCENT
        } else {
            self.status.get(dir).map(|c| status_color(*c)).unwrap_or(theme::FG)
        };
        let font = if is_root { FontId::proportional(13.5) } else { FontId::proportional(13.0) };
        job.append(&format!("{indent}{arrow}"), 0.0, egui::TextFormat::simple(FontId::monospace(11.0), theme::MUTED));
        job.append(&name, 0.0, egui::TextFormat::simple(font, color));
        if self.status.get(dir) == Some(&'•') && !is_root {
            job.append("  •", 0.0, egui::TextFormat::simple(FontId::proportional(12.0), theme::STATUS_APPROVAL));
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(ui.available_width());
        let resp = ui.selectable_label(false, job);
        if resp.clicked() {
            if open {
                self.expanded.remove(dir);
            } else {
                self.expanded.insert(dir.to_path_buf());
            }
        }
        let d = dir.to_path_buf();
        resp.context_menu(|ui| {
            if ui.button("Abrir en VS Code").clicked() {
                crate::changes::open_in_code(None, &d);
                ui.close();
            }
            if ui.button("Mostrar en el Finder").clicked() {
                reveal(&d);
                ui.close();
            }
            if ui.button("Copiar ruta").clicked() {
                ui.ctx().copy_text(d.display().to_string());
                ui.close();
            }
            if !is_root && ui.button("Mencionar en la terminal (@carpeta)").clicked() {
                self.requests.push(ExplorerRequest::Mention(format!("@{}/ ", self.rel(&d))));
                ui.close();
            }
        });
        if !open {
            return;
        }
        for e in self.children(dir) {
            if e.is_dir {
                self.dir_row(ui, &e.path, depth + 1, false);
            } else {
                let mut job = egui::text::LayoutJob::default();
                let st = self.status.get(&e.path).copied();
                let color = st.map(status_color).unwrap_or(theme::FG);
                job.append(&format!("{}   ", "   ".repeat(depth + 1)), 0.0, egui::TextFormat::simple(FontId::monospace(11.0), theme::MUTED));
                job.append(&e.name, 0.0, egui::TextFormat::simple(FontId::proportional(13.0), color));
                if let Some(c) = st {
                    job.append(&format!("  {c}"), 0.0, egui::TextFormat::simple(FontId::monospace(11.0), color));
                }
                job.wrap = egui::text::TextWrapping::truncate_at_width(ui.available_width());
                let resp = ui.selectable_label(self.selected.as_ref() == Some(&e.path), job);
                self.file_interactions(&resp, &e.path);
            }
        }
    }

    fn file_interactions(&mut self, resp: &egui::Response, path: &Path) {
        if resp.clicked() {
            self.selected = Some(path.to_path_buf());
            self.requests.push(ExplorerRequest::Open(path.to_path_buf()));
        }
        if resp.double_clicked() {
            crate::changes::open_in_code(None, path);
        }
        let p = path.to_path_buf();
        let rel = self.rel(path);
        resp.context_menu(|ui| {
            if ui.button("Abrir en el editor").clicked() {
                self.requests.push(ExplorerRequest::Open(p.clone()));
                ui.close();
            }
            if ui.button("Abrir en VS Code").clicked() {
                crate::changes::open_in_code(None, &p);
                ui.close();
            }
            if ui.button("Mencionar en la terminal (@archivo)").on_hover_text("Escribe @ruta en el agente de esta pestaña").clicked() {
                self.requests.push(ExplorerRequest::Mention(format!("@{rel} ")));
                ui.close();
            }
            if ui.button("Mostrar en el Finder").clicked() {
                reveal(&p);
                ui.close();
            }
            if ui.button("Copiar ruta relativa").clicked() {
                ui.ctx().copy_text(rel.clone());
                ui.close();
            }
            if ui.button("Copiar ruta completa").clicked() {
                ui.ctx().copy_text(p.display().to_string());
                ui.close();
            }
        });
    }
}

fn reveal(p: &Path) {
    if cfg!(target_os = "macos") {
        let _ = std::process::Command::new("open").arg("-R").arg(p).spawn();
    } else {
        crate::changes::open_external(p.parent().unwrap_or(p));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_dirs_first_and_searches_without_heavy_dirs() {
        let base = std::env::temp_dir().join(format!("mwia-explorer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src/app")).unwrap();
        std::fs::create_dir_all(base.join("node_modules/lib")).unwrap();
        std::fs::write(base.join("README.md"), "").unwrap();
        std::fs::write(base.join(".DS_Store"), "").unwrap();
        std::fs::write(base.join("src/app/login.component.ts"), "").unwrap();
        std::fs::write(base.join("node_modules/lib/login.js"), "").unwrap();
        let names: Vec<String> = list_dir(&base).into_iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["node_modules", "src", "README.md"]);
        let found = search_files(std::slice::from_ref(&base), "login", 10);
        assert_eq!(found, vec![base.join("src/app/login.component.ts")]);
        let found = search_files(std::slice::from_ref(&base), "app comp", 10);
        assert_eq!(found.len(), 1);
    }
}
