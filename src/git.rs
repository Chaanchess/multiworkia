//! Utilidades git (a través del binario `git`) y trabajos en segundo plano.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// Trabajo en segundo plano cuyo resultado se recoge desde la UI sin bloquear.
pub struct Job<T> {
    rx: Receiver<T>,
}

impl<T: Send + 'static> Job<T> {
    pub fn spawn(ctx: &eframe::egui::Context, f: impl FnOnce() -> T + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
        Self { rx }
    }

    /// `Some(Some(v))` terminado, `Some(None)` falló el hilo, `None` aún en curso.
    pub fn poll(&self) -> Option<Option<T>> {
        match self.rx.try_recv() {
            Ok(v) => Some(Some(v)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        }
    }
}

fn run(dir: &Path, args: &[&str], ok_codes: &[i32]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "color.ui=never", "-c", "core.quotepath=off"])
        .args(args)
        .output()
        .map_err(|e| format!("No se pudo ejecutar git: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    if out.status.success() || ok_codes.contains(&code) {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let mut msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !stdout.is_empty() {
            if !msg.is_empty() {
                msg.push('\n');
            }
            msg.push_str(&stdout);
        }
        Err(if msg.is_empty() { format!("git {} falló", args.join(" ")) } else { msg })
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    run(dir, args, &[])
}

/// `git diff --no-index` devuelve 1 cuando hay diferencias.
fn git_diff_lenient(dir: &Path, args: &[&str]) -> Result<String, String> {
    run(dir, args, &[1])
}

pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    git(dir, &["rev-parse", "--show-toplevel"]).ok().map(|s| PathBuf::from(s.trim())).filter(|p| p.is_dir())
}

/// Rama actual. Funciona también en ramas recién creadas sin commits; en "detached HEAD"
/// devuelve `HEAD@<sha corto>`.
pub fn branch(root: &Path) -> Option<String> {
    if let Ok(b) = git(root, &["symbolic-ref", "--short", "-q", "HEAD"]) {
        let b = b.trim().to_string();
        if !b.is_empty() {
            return Some(b);
        }
    }
    let sha = git(root, &["rev-parse", "--short", "HEAD"]).ok()?;
    let sha = sha.trim();
    (!sha.is_empty()).then(|| format!("HEAD@{sha}"))
}

/// Rama remota que sigue la rama actual y commits por delante/detrás de ella.
/// `None` si la rama solo existe en local (no se ha subido / no tiene upstream).
pub fn upstream(root: &Path) -> Option<(String, usize, usize)> {
    let up = git(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).ok()?;
    let up = up.trim().to_string();
    if up.is_empty() {
        return None;
    }
    let counts = git(root, &["rev-list", "--left-right", "--count", "HEAD...@{u}"]).unwrap_or_default();
    let mut it = counts.split_whitespace().map(|n| n.parse::<usize>().unwrap_or(0));
    Some((up, it.next().unwrap_or(0), it.next().unwrap_or(0)))
}

fn has_head(root: &Path) -> bool {
    git(root, &["rev-parse", "--verify", "-q", "HEAD"]).map(|s| !s.trim().is_empty()).unwrap_or(false)
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    pub path: String,
    pub orig_path: Option<String>,
    /// Código XY de `git status --porcelain`.
    pub code: String,
}

impl FileChange {
    pub fn untracked(&self) -> bool {
        self.code == "??"
    }

    pub fn deleted(&self) -> bool {
        self.code.contains('D')
    }

    /// Tiene cambios en el índice (preparados para commit).
    pub fn staged(&self) -> bool {
        let x = self.code.chars().next().unwrap_or(' ');
        x != ' ' && x != '?' && x != '!'
    }

    /// Tiene cambios sin preparar en el directorio de trabajo.
    pub fn unstaged(&self) -> bool {
        self.untracked() || self.code.chars().nth(1).is_some_and(|y| y != ' ')
    }

    /// Letra a mostrar y color semántico (A/M/D/R/?).
    pub fn badge(&self) -> char {
        if self.untracked() {
            return 'U';
        }
        let c: Vec<char> = self.code.chars().collect();
        for ch in [c[0], c[1]] {
            if ch != ' ' && ch != '.' {
                return ch;
            }
        }
        'M'
    }
}

pub fn parse_status_z(out: &str) -> Vec<FileChange> {
    let mut items = out.split('\0').filter(|s| !s.is_empty());
    let mut res = vec![];
    while let Some(entry) = items.next() {
        if entry.len() < 4 {
            continue;
        }
        let code = entry[..2].to_string();
        let path = entry[3..].to_string();
        let orig_path = if code.contains('R') || code.contains('C') { items.next().map(|s| s.to_string()) } else { None };
        res.push(FileChange { path, orig_path, code });
    }
    res
}

pub fn status(root: &Path) -> Result<Vec<FileChange>, String> {
    let out = git(root, &["status", "--porcelain=v1", "-z", "-uall"])?;
    Ok(parse_status_z(&out))
}

pub fn diff_file(root: &Path, change: &FileChange) -> String {
    let res = if change.untracked() {
        git_diff_lenient(root, &["diff", "--no-index", "--", "/dev/null", &change.path])
    } else if has_head(root) {
        let mut args = vec!["diff", "-M", "HEAD", "--"];
        if let Some(o) = change.orig_path.as_deref() {
            args.push(o);
        }
        args.push(&change.path);
        git(root, &args)
    } else {
        git(root, &["diff", "--cached", "--", &change.path])
    };
    match res {
        Ok(s) if s.trim().is_empty() => "(sin diferencias de texto: archivo binario o solo cambio de permisos)".into(),
        Ok(s) => s,
        Err(e) => format!("error: {e}"),
    }
}

pub fn diff_all(root: &Path, changes: &[FileChange]) -> String {
    let mut out = if has_head(root) {
        git(root, &["diff", "-M", "HEAD"]).unwrap_or_else(|e| format!("error: {e}\n"))
    } else {
        git(root, &["diff", "--cached"]).unwrap_or_default()
    };
    for c in changes.iter().filter(|c| c.untracked()) {
        out.push_str(&diff_file(root, c));
    }
    out
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    pub when: String,
}

pub fn log(root: &Path, n: usize) -> Result<Vec<Commit>, String> {
    let out = git(root, &["log", &format!("-n{n}"), "--pretty=format:%H%x1f%h%x1f%s%x1f%an%x1f%cr"])?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split('\x1f').collect();
            (p.len() == 5).then(|| Commit {
                hash: p[0].into(),
                short: p[1].into(),
                subject: p[2].into(),
                author: p[3].into(),
                when: p[4].into(),
            })
        })
        .collect())
}

pub fn show(root: &Path, hash: &str) -> String {
    git(root, &["show", "--stat", "--patch", "-M", hash]).unwrap_or_else(|e| format!("error: {e}"))
}

pub fn find_changelog(root: &Path) -> Option<PathBuf> {
    ["CHANGELOG.md", "CHANGELOG", "Changelog.md", "changelog.md", "CHANGES.md", "HISTORY.md"]
        .iter()
        .map(|n| root.join(n))
        .find(|p| p.is_file())
}

/// Resumen rápido para mostrar siempre: rama del repo principal y número de cambios
/// sumando todos los repos de las carpetas dadas.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GitSummary {
    pub branch: Option<String>,
    pub changes: usize,
    pub is_repo: bool,
    /// Rama remota seguida y commits por subir (↑) / por bajar (↓). None = solo local.
    pub upstream: Option<(String, usize, usize)>,
}

pub fn summary(dirs: &[PathBuf]) -> GitSummary {
    let mut out = GitSummary::default();
    let mut roots: Vec<PathBuf> = vec![];
    for (i, d) in dirs.iter().enumerate() {
        let Some(root) = repo_root(d) else { continue };
        if roots.contains(&root) {
            continue;
        }
        if i == 0 {
            out.branch = branch(&root);
            out.upstream = upstream(&root);
            out.is_repo = true;
        }
        out.changes += status(&root).map(|v| v.len()).unwrap_or(0);
        roots.push(root);
    }
    out
}

// ------------------------------------------------------------------------------------------
// Acciones

pub fn stage(root: &Path, change: &FileChange) -> Result<(), String> {
    git(root, &["add", "-A", "--", &change.path]).map(|_| ())
}

pub fn unstage(root: &Path, change: &FileChange) -> Result<(), String> {
    if has_head(root) {
        let mut args = vec!["restore", "--staged", "--"];
        if let Some(o) = change.orig_path.as_deref() {
            args.push(o);
        }
        args.push(&change.path);
        git(root, &args).map(|_| ())
    } else {
        git(root, &["rm", "--cached", "-q", "--", &change.path]).map(|_| ())
    }
}

pub fn stage_all(root: &Path) -> Result<(), String> {
    git(root, &["add", "-A"]).map(|_| ())
}

/// Deja el archivo como en el último commit. Para archivos nuevos (sin seguimiento) lo borra.
pub fn discard(root: &Path, change: &FileChange) -> Result<(), String> {
    if change.untracked() {
        let p = root.join(&change.path);
        return if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) }
            .map_err(|e| format!("No se pudo borrar {}: {e}", change.path));
    }
    let added_new = change.code.starts_with('A');
    if added_new || !has_head(root) {
        // Archivo añadido en el índice que no existe en HEAD: se quita del índice y se borra.
        git(root, &["rm", "-f", "-q", "--", &change.path])?;
        return Ok(());
    }
    let mut args = vec!["restore", "--source=HEAD", "--staged", "--worktree", "--"];
    if let Some(o) = change.orig_path.as_deref() {
        args.push(o);
    }
    args.push(&change.path);
    git(root, &args)?;
    // En un renombrado, el archivo nuevo queda sin seguimiento: lo quitamos.
    if change.orig_path.is_some() {
        let p = root.join(&change.path);
        if p.exists() {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok(())
}

/// Hace commit de lo preparado; con `all` prepara antes todos los cambios.
pub fn commit(root: &Path, message: &str, all: bool) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err("Escribe un mensaje de commit".into());
    }
    if all {
        stage_all(root)?;
    }
    git(root, &["commit", "-q", "-m", message.trim()])?;
    git(root, &["log", "-1", "--pretty=format:%h %s"])
}

// ------------------------------------------------------------------------------------------
// Worktrees

fn slug(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    out.trim_matches('-').to_string()
}

pub fn branch_exists(root: &Path, branch: &str) -> bool {
    git(root, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).is_ok()
}

/// Valida un nombre de rama con `git check-ref-format`.
pub fn valid_branch_name(root: &Path, branch: &str) -> bool {
    !branch.trim().is_empty() && git(root, &["check-ref-format", "--branch", branch]).is_ok()
}

/// Carpeta donde se crean los worktrees de un repo: junto a él, en `<repo>-worktrees/`.
pub fn worktrees_dir(repo_root: &Path) -> PathBuf {
    let name = repo_root.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into());
    repo_root.parent().unwrap_or(repo_root).join(format!("{name}-worktrees"))
}

/// Crea un worktree con una rama nueva a partir del HEAD actual del repo.
pub fn create_worktree(repo_root: &Path, branch: &str) -> Result<crate::config::WorktreeInfo, String> {
    if !has_head(repo_root) {
        return Err(format!("{} no tiene ningún commit todavía", repo_root.display()));
    }
    if branch_exists(repo_root, branch) {
        return Err(format!("La rama «{branch}» ya existe en {}", repo_root.display()));
    }
    let base_branch = branch_name(repo_root).unwrap_or_else(|| "HEAD".into());
    let path = worktrees_dir(repo_root).join(slug(branch));
    if path.exists() {
        return Err(format!("Ya existe la carpeta {}", path.display()));
    }
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let p = path.to_string_lossy().to_string();
    git(repo_root, &["worktree", "add", "-q", "-b", branch, &p, "HEAD"])?;
    Ok(crate::config::WorktreeInfo { repo_root: repo_root.to_path_buf(), path, branch: branch.into(), base_branch, review: false })
}

fn branch_name(root: &Path) -> Option<String> {
    branch(root).filter(|b| b != "HEAD")
}

/// Cambios sin commit en una carpeta (ignorando archivos ignorados).
pub fn is_dirty(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain"]).map(|s| !s.trim().is_empty()).unwrap_or(false)
}

fn is_dirty_tracked(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain", "--untracked-files=no"]).map(|s| !s.trim().is_empty()).unwrap_or(false)
}

/// Número de commits de la rama del worktree que aún no están en la rama base.
pub fn commits_ahead(info: &crate::config::WorktreeInfo) -> usize {
    git(&info.repo_root, &["rev-list", "--count", &format!("{}..{}", info.base_branch, info.branch)])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Fusiona la rama del worktree en su rama base, dentro del repo principal.
pub fn merge_worktree(info: &crate::config::WorktreeInfo) -> Result<String, String> {
    if info.path.is_dir() && is_dirty(&info.path) {
        return Err("El worktree tiene cambios sin commit. Haz commit (o descártalos) antes de fusionar.".into());
    }
    let current = branch_name(&info.repo_root).unwrap_or_default();
    if current != info.base_branch {
        return Err(format!(
            "El repo principal está en la rama «{current}», no en «{}». Cámbialo antes de fusionar.",
            info.base_branch
        ));
    }
    if is_dirty_tracked(&info.repo_root) {
        return Err("El repo principal tiene cambios sin commit; fusionar podría mezclarlos.".into());
    }
    if commits_ahead(info) == 0 {
        return Err(format!("La rama «{}» no tiene commits nuevos que fusionar.", info.branch));
    }
    let msg = format!("Merge branch '{}' (MultiWorkIA)", info.branch);
    match git(&info.repo_root, &["merge", "--no-ff", "-m", &msg, &info.branch]) {
        Ok(_) => Ok(format!("«{}» fusionada en «{}»", info.branch, info.base_branch)),
        Err(e) => {
            // Dejamos el repo como estaba si hay conflictos.
            let _ = git(&info.repo_root, &["merge", "--abort"]);
            Err(format!("No se pudo fusionar (¿conflictos?). No se ha cambiado nada.\n{e}"))
        }
    }
}

/// Elimina el worktree y, opcionalmente, su rama.
pub fn remove_worktree(info: &crate::config::WorktreeInfo, delete_branch: bool) -> Result<(), String> {
    if info.path.exists() {
        let p = info.path.to_string_lossy().to_string();
        git(&info.repo_root, &["worktree", "remove", "--force", &p])?;
    } else {
        let _ = git(&info.repo_root, &["worktree", "prune"]);
    }
    if delete_branch {
        git(&info.repo_root, &["branch", "-D", &info.branch])?;
    }
    // Si la carpeta <repo>-worktrees quedó vacía, la quitamos.
    if let Some(parent) = info.path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    FileHeader,
    Meta,
    Hunk,
    Add,
    Del,
    Context,
}

#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
}

pub struct ParsedDiff {
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
}

fn parse_hunk_header(h: &str) -> Option<(u32, u32)> {
    // @@ -a,b +c,d @@
    let mut parts = h.split_whitespace().skip(1);
    let old = parts.next()?.trim_start_matches('-').split(',').next()?.parse().ok()?;
    let new = parts.next()?.trim_start_matches('+').split(',').next()?.parse().ok()?;
    Some((old, new))
}

pub fn parse_diff(text: &str) -> ParsedDiff {
    let mut lines = Vec::new();
    let (mut old, mut new) = (0u32, 0u32);
    let (mut added, mut removed) = (0, 0);
    let mut in_hunk = false;
    for raw in text.lines() {
        let (kind, o, n) = if raw.starts_with("diff --git") || raw.starts_with("commit ") {
            in_hunk = false;
            (DiffKind::FileHeader, None, None)
        } else if raw.starts_with("@@") {
            if let Some((a, b)) = parse_hunk_header(raw) {
                old = a;
                new = b;
            }
            in_hunk = true;
            (DiffKind::Hunk, None, None)
        } else if in_hunk && raw.starts_with('+') {
            added += 1;
            new += 1;
            (DiffKind::Add, None, Some(new - 1))
        } else if in_hunk && raw.starts_with('-') {
            removed += 1;
            old += 1;
            (DiffKind::Del, Some(old - 1), None)
        } else if in_hunk && (raw.starts_with(' ') || raw.is_empty()) {
            old += 1;
            new += 1;
            (DiffKind::Context, Some(old - 1), Some(new - 1))
        } else {
            (DiffKind::Meta, None, None)
        };
        lines.push(DiffLine { kind, text: raw.to_string(), old_no: o, new_no: n });
    }
    ParsedDiff { lines, added, removed }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
        assert!(ok, "git {args:?} falló");
    }

    /// Repo temporal con un commit en `main`.
    fn temp_repo(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("mwia-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["config", "user.email", "t@t"]);
        sh(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("a.txt"), "uno\n").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "inicial"]);
        repo
    }

    #[test]
    fn stage_commit_and_discard() {
        let repo = temp_repo("acciones");
        std::fs::write(repo.join("a.txt"), "uno\ndos\n").unwrap();
        std::fs::write(repo.join("nuevo.txt"), "x").unwrap();
        let files = status(&repo).unwrap();
        assert_eq!(files.len(), 2);
        let a = files.iter().find(|f| f.path == "a.txt").unwrap().clone();
        stage(&repo, &a).unwrap();
        let a2 = status(&repo).unwrap().into_iter().find(|f| f.path == "a.txt").unwrap();
        assert!(a2.staged());
        unstage(&repo, &a2).unwrap();
        assert!(!status(&repo).unwrap().into_iter().find(|f| f.path == "a.txt").unwrap().staged());
        // Descartar: el nuevo se borra y a.txt vuelve a su contenido.
        let nuevo = status(&repo).unwrap().into_iter().find(|f| f.path == "nuevo.txt").unwrap();
        discard(&repo, &nuevo).unwrap();
        assert!(!repo.join("nuevo.txt").exists());
        let a3 = status(&repo).unwrap().into_iter().find(|f| f.path == "a.txt").unwrap();
        discard(&repo, &a3).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "uno\n");
        assert!(status(&repo).unwrap().is_empty());
        // Commit de todo.
        std::fs::write(repo.join("b.txt"), "b").unwrap();
        assert!(commit(&repo, "  ", true).is_err());
        let out = commit(&repo, "añade b", true).unwrap();
        assert!(out.contains("añade b"));
        assert!(status(&repo).unwrap().is_empty());
    }

    #[test]
    fn worktree_create_merge_remove() {
        let repo = temp_repo("wt");
        let info = create_worktree(&repo, "ia/claude-prueba").unwrap();
        assert_eq!(info.base_branch, "main");
        assert!(info.path.join("a.txt").is_file());
        assert!(info.path.starts_with(worktrees_dir(&repo)));
        assert!(create_worktree(&repo, "ia/claude-prueba").is_err(), "rama duplicada");
        // Sin commits nuevos no hay nada que fusionar.
        assert!(merge_worktree(&info).is_err());
        // Cambios sin commit impiden fusionar.
        std::fs::write(info.path.join("c.txt"), "c").unwrap();
        assert!(merge_worktree(&info).unwrap_err().contains("sin commit"));
        commit(&info.path, "trabajo de la IA", true).unwrap();
        assert_eq!(commits_ahead(&info), 1);
        merge_worktree(&info).unwrap();
        assert!(repo.join("c.txt").is_file(), "el cambio llega a main");
        remove_worktree(&info, true).unwrap();
        assert!(!info.path.exists());
        assert!(!branch_exists(&repo, "ia/claude-prueba"));
        assert!(!worktrees_dir(&repo).exists(), "carpeta de worktrees vacía eliminada");
    }

    #[test]
    fn summary_counts_all_repos() {
        let a = temp_repo("sum-a");
        let b = temp_repo("sum-b");
        std::fs::write(a.join("a.txt"), "cambio").unwrap();
        std::fs::write(a.join("n.txt"), "nuevo").unwrap();
        std::fs::write(b.join("x.txt"), "x").unwrap();
        let s = summary(&[a.clone(), b.clone(), a.join("sub-inexistente")]);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert!(s.is_repo);
        assert_eq!(s.changes, 3);
        assert_eq!(summary(&[std::env::temp_dir()]).branch, None);
    }

    #[test]
    fn branch_local_unborn_detached_and_upstream() {
        let repo = temp_repo("ramas-locales");
        sh(&repo, &["checkout", "-q", "-b", "feature/solo-local"]);
        let s = summary(&[repo.clone()]);
        assert_eq!(s.branch.as_deref(), Some("feature/solo-local"));
        assert_eq!(s.upstream, None, "sin upstream = solo local");
        // Rama sin commits en un repo nuevo.
        let empty = repo.parent().unwrap().join("vacio");
        std::fs::create_dir_all(&empty).unwrap();
        sh(&empty, &["init", "-q", "-b", "main"]);
        sh(&empty, &["checkout", "-q", "-b", "feature/nueva"]);
        assert_eq!(branch(&empty).as_deref(), Some("feature/nueva"));
        // Detached HEAD.
        sh(&repo, &["checkout", "-q", "--detach"]);
        assert!(branch(&repo).unwrap().starts_with("HEAD@"));
        // Con upstream: commits por subir.
        let origin = repo.parent().unwrap().join("origin-up.git");
        sh(repo.parent().unwrap(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
        sh(&repo, &["checkout", "-q", "main"]);
        sh(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        sh(&repo, &["push", "-q", "-u", "origin", "main"]);
        std::fs::write(repo.join("z.txt"), "z").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "z"]);
        let up = upstream(&repo).unwrap();
        assert_eq!((up.0.as_str(), up.1, up.2), ("origin/main", 1, 0));
    }

    #[test]
    fn branch_name_validation() {
        let repo = temp_repo("ramas");
        assert!(valid_branch_name(&repo, "ia/claude-1209"));
        assert!(!valid_branch_name(&repo, "mal nombre"));
        assert!(!valid_branch_name(&repo, ""));
    }

    #[test]
    fn parses_status_with_rename() {
        let out = " M src/main.rs\0R  new.rs\0old.rs\0?? notas.txt\0";
        let v = parse_status_z(out);
        assert_eq!(v.len(), 3);
        assert_eq!(v[1].path, "new.rs");
        assert_eq!(v[1].orig_path.as_deref(), Some("old.rs"));
        assert_eq!(v[2].badge(), 'U');
        assert_eq!(v[0].badge(), 'M');
    }

    #[test]
    fn parses_diff_line_numbers() {
        let d = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -10,3 +10,4 @@ fn x\n a\n-b\n+c\n+d\n e\n";
        let p = parse_diff(d);
        assert_eq!(p.added, 2);
        assert_eq!(p.removed, 1);
        let add = p.lines.iter().find(|l| l.kind == DiffKind::Add).unwrap();
        assert_eq!(add.new_no, Some(11));
        let del = p.lines.iter().find(|l| l.kind == DiffKind::Del).unwrap();
        assert_eq!(del.old_no, Some(11));
        assert_eq!(p.lines[2].kind, DiffKind::Meta); // +++ b/x no cuenta como añadido
    }
}
