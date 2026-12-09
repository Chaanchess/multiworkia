//! Revisión de pull requests: interpreta la URL de la PR, encuentra el repo en local,
//! detecta el agente revisor de Copilot del proyecto y prepara un worktree con los cambios.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::WorktreeInfo;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    GitHub,
    BitbucketCloud,
    /// Bitbucket Server / Data Center (p. ej. https://bitbucket.empresa.com).
    BitbucketServer { base: String },
    GitLab { base: String },
    AzureDevOps { org: String },
}

impl Host {
    pub fn label(&self) -> &'static str {
        match self {
            Host::GitHub => "GitHub",
            Host::BitbucketCloud => "Bitbucket",
            Host::BitbucketServer { .. } => "Bitbucket Server",
            Host::GitLab { .. } => "GitLab",
            Host::AzureDevOps { .. } => "Azure DevOps",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRef {
    pub url: String,
    pub host: Host,
    /// Organización, workspace o proyecto.
    pub owner: String,
    pub repo: String,
    pub id: u64,
}

impl PrRef {
    pub fn label(&self) -> String {
        format!("{}/{} #{}", self.owner, self.repo, self.id)
    }

    /// Rama local donde se descargan los cambios de la PR.
    pub fn review_branch(&self) -> String {
        format!("review/pr-{}", self.id)
    }

    /// Referencia del servidor con el contenido de la PR (None si el servidor no la publica).
    pub fn fetch_ref(&self) -> Option<String> {
        match &self.host {
            Host::GitHub => Some(format!("pull/{}/head", self.id)),
            Host::BitbucketServer { .. } => Some(format!("refs/pull-requests/{}/from", self.id)),
            Host::GitLab { .. } => Some(format!("refs/merge-requests/{}/head", self.id)),
            Host::AzureDevOps { .. } => Some(format!("refs/pull/{}/merge", self.id)),
            // Bitbucket Cloud no publica refs de PR: hay que indicar la rama origen.
            Host::BitbucketCloud => None,
        }
    }

    pub fn clone_url(&self) -> String {
        match &self.host {
            Host::GitHub => format!("https://github.com/{}/{}.git", self.owner, self.repo),
            Host::BitbucketCloud => format!("https://bitbucket.org/{}/{}.git", self.owner, self.repo),
            Host::BitbucketServer { base } => {
                format!("{base}/scm/{}/{}.git", self.owner.to_lowercase(), self.repo)
            }
            Host::GitLab { base } => format!("{base}/{}/{}.git", self.owner, self.repo),
            Host::AzureDevOps { org } => format!("https://dev.azure.com/{org}/{}/_git/{}", self.owner, self.repo),
        }
    }
}

/// Interpreta la URL de una PR de GitHub, Bitbucket (Cloud y Server), GitLab o Azure DevOps.
pub fn parse_pr_url(input: &str) -> Option<PrRef> {
    let url = input.trim().trim_end_matches('/');
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_lowercase();
    let path = path.split(['?', '#']).next().unwrap_or("");
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let scheme = if url.starts_with("http://") { "http" } else { "https" };
    let id_at = |i: usize| seg.get(i).and_then(|s| s.parse::<u64>().ok());
    let mk = |host: Host, owner: &str, repo: &str, id: u64| PrRef {
        url: url.to_string(),
        host,
        owner: owner.to_string(),
        repo: repo.trim_end_matches(".git").to_string(),
        id,
    };

    if host == "github.com" || host == "www.github.com" {
        // /owner/repo/pull/123[/files]
        if seg.len() >= 4 && seg[2] == "pull" {
            return Some(mk(Host::GitHub, seg[0], seg[1], id_at(3)?));
        }
        return None;
    }
    if host == "bitbucket.org" {
        // /workspace/repo/pull-requests/45[/diff]
        if seg.len() >= 4 && seg[2] == "pull-requests" {
            return Some(mk(Host::BitbucketCloud, seg[0], seg[1], id_at(3)?));
        }
        return None;
    }
    if host == "dev.azure.com" {
        // /org/project/_git/repo/pullrequest/12
        if seg.len() >= 6 && seg[2] == "_git" && seg[4] == "pullrequest" {
            return Some(mk(Host::AzureDevOps { org: seg[0].into() }, seg[1], seg[3], id_at(5)?));
        }
        return None;
    }
    // Bitbucket Server: /projects/KEY/repos/repo/pull-requests/12[/overview] (o /users/nombre/repos/…)
    if let Some(p) = seg.iter().position(|s| *s == "pull-requests")
        && p >= 4
        && seg[p - 2] == "repos"
        && (seg[p - 4] == "projects" || seg[p - 4] == "users")
    {
        let base = format!("{scheme}://{host}{}", if p > 4 { format!("/{}", seg[..p - 4].join("/")) } else { String::new() });
        return Some(mk(Host::BitbucketServer { base }, seg[p - 3], seg[p - 1], id_at(p + 1)?));
    }
    // GitLab (incluido autoalojado): /grupo/subgrupo/repo/-/merge_requests/12
    if let Some(p) = seg.iter().position(|s| *s == "-")
        && seg.get(p + 1) == Some(&"merge_requests")
        && p >= 2
    {
        let owner = seg[..p - 1].join("/");
        return Some(mk(Host::GitLab { base: format!("{scheme}://{host}") }, &owner, seg[p - 1], id_at(p + 2)?));
    }
    None
}

/// Segmentos de ruta de una URL remota de git (https, ssh o scp), sin `.git` ni prefijos técnicos.
fn remote_segments(remote: &str) -> Vec<String> {
    let r = remote.trim();
    let path = if let Some(rest) = r.split_once("://").map(|(_, rest)| rest) {
        rest.split_once('/').map(|(_, p)| p).unwrap_or("")
    } else if let Some((_, p)) = r.split_once(':') {
        p // git@host:owner/repo.git
    } else {
        r
    };
    path.split('/')
        .filter(|s| !s.is_empty() && !matches!(*s, "scm" | "_git" | "v3"))
        .map(|s| s.trim_end_matches(".git").to_lowercase())
        .collect()
}

/// ¿Este remoto corresponde al repositorio de la PR?
pub fn remote_matches(remote: &str, pr: &PrRef) -> bool {
    let seg = remote_segments(remote);
    let repo = pr.repo.to_lowercase();
    let owner_last = pr.owner.rsplit('/').next().unwrap_or(&pr.owner).to_lowercase();
    match seg.as_slice() {
        [.., o, r] => *r == repo && *o == owner_last,
        _ => false,
    }
}

fn remote_url(dir: &Path) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(["remote", "get-url", "origin"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn is_git_dir(p: &Path) -> bool {
    p.join(".git").exists()
}

/// Busca clones locales del repo de la PR en `extra` y en los hijos (y nietos) de `search_dirs`.
/// Primero los que coinciden por remoto; si no hay, los que solo coinciden por nombre de carpeta.
pub fn find_local_repos(pr: &PrRef, search_dirs: &[PathBuf], extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = vec![];
    let mut push = |p: PathBuf| {
        if is_git_dir(&p) && !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    for d in extra {
        if let Some(root) = crate::git::repo_root(d) {
            push(root);
        }
    }
    for base in search_dirs {
        let Ok(rd) = std::fs::read_dir(base) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            if is_git_dir(&p) {
                push(p);
            } else if let Ok(rd2) = std::fs::read_dir(&p) {
                for e2 in rd2.flatten() {
                    let p2 = e2.path();
                    if p2.is_dir() && is_git_dir(&p2) {
                        push(p2);
                    }
                }
            }
        }
    }
    let mut exact = vec![];
    let mut by_name = vec![];
    for c in candidates {
        // Los worktrees de revisión que crea la app no cuentan como "el repo".
        if c.to_string_lossy().contains("-worktrees/") {
            continue;
        }
        if remote_url(&c).is_some_and(|r| remote_matches(&r, pr)) {
            exact.push(c);
        } else if c.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&pr.repo)) {
            by_name.push(c);
        }
    }
    if exact.is_empty() { by_name } else { exact }
}

// ------------------------------------------------------------------------------------------
// Agentes revisores (Copilot CLI)

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewAgent {
    /// Identificador para `copilot --agent`: nombre del archivo sin `.agent.md` / `.md`.
    pub id: String,
    pub path: PathBuf,
    pub description: String,
}

fn frontmatter_field(text: &str, key: &str) -> Option<String> {
    let body = text.strip_prefix("---")?;
    let end = body.find("\n---")?;
    body[..end].lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == key).then(|| v.trim().trim_matches(['"', '\'']).to_string())
    })
}

fn is_review_agent(id: &str, text: &str) -> bool {
    let id = id.to_lowercase();
    let desc = frontmatter_field(text, "description").unwrap_or_default().to_lowercase();
    let name = frontmatter_field(text, "name").unwrap_or_default().to_lowercase();
    let hay = format!("{id} {name} {desc}");
    let mentions_pr = ["pull request", "pull-request", "pullrequest", " pr ", "pr-", "-pr", "prs", "merge request"]
        .iter()
        .any(|k| format!(" {hay} ").contains(k));
    let mentions_review = ["review", "revis", "reviewer", "revisor"].iter().any(|k| hay.contains(k));
    mentions_review && (mentions_pr || id.contains("review") || id.contains("revis"))
}

/// Agentes de Copilot del proyecto (`.github/agents/`) que sirven para revisar PRs.
pub fn find_review_agents(root: &Path) -> Vec<ReviewAgent> {
    let dir = root.join(".github").join("agents");
    let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
    let mut v: Vec<ReviewAgent> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let fname = path.file_name()?.to_string_lossy().to_string();
            let id = fname.strip_suffix(".agent.md").or_else(|| fname.strip_suffix(".md"))?.to_string();
            let text = std::fs::read_to_string(&path).ok()?;
            is_review_agent(&id, &text).then(|| ReviewAgent {
                description: frontmatter_field(&text, "description").unwrap_or_default(),
                id,
                path,
            })
        })
        .collect();
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

/// Copia agentes, skills e instrucciones de Copilot de `from` a `to` (solo lo que falte).
/// Sirve para que el worktree de revisión tenga el agente aunque la rama de la PR no lo incluya.
pub fn copy_copilot_setup(from: &Path, to: &Path) {
    if from == to {
        return;
    }
    fn copy_dir(src: &Path, dst: &Path) {
        let Ok(rd) = std::fs::read_dir(src) else { return };
        let _ = std::fs::create_dir_all(dst);
        for e in rd.flatten() {
            let (s, d) = (e.path(), dst.join(e.file_name()));
            if s.is_dir() {
                copy_dir(&s, &d);
            } else if !d.exists() {
                let _ = std::fs::copy(&s, &d);
            }
        }
    }
    for rel in [".github/agents", ".github/skills"] {
        copy_dir(&from.join(rel), &to.join(rel));
    }
    let ci = ".github/copilot-instructions.md";
    if from.join(ci).is_file() && !to.join(ci).exists() {
        let _ = std::fs::copy(from.join(ci), to.join(ci));
    }
}

// ------------------------------------------------------------------------------------------
// Ramas y worktree de revisión

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "color.ui=never"])
        .args(args)
        .output()
        .map_err(|e| format!("No se pudo ejecutar git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Rama principal del remoto (origin/HEAD), p. ej. `main` o `develop`.
pub fn default_branch(root: &Path) -> Option<String> {
    git(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .ok()
        .and_then(|s| s.strip_prefix("origin/").map(str::to_string))
        .or_else(|| {
            ["main", "master", "develop"]
                .into_iter()
                .find(|b| git(root, &["rev-parse", "--verify", "-q", &format!("refs/remotes/origin/{b}")]).is_ok())
                .map(str::to_string)
        })
}

/// Resultado de preparar una revisión.
#[derive(Clone, Debug)]
pub struct PreparedReview {
    /// Carpeta donde trabajará el agente (worktree o el repo principal).
    pub dir: PathBuf,
    pub worktree: Option<WorktreeInfo>,
    pub report: PathBuf,
}

/// Ruta del informe local: en la copia principal (sobrevive al borrar el worktree).
pub fn report_path(repo_root: &Path, pr: &PrRef) -> PathBuf {
    repo_root.join(".pr-reviews").join(format!("PR-{}.md", pr.id))
}

/// Excluye `.pr-reviews/` en `.git/info/exclude` para que los informes no aparezcan como cambios.
fn exclude_reports(repo_root: &Path) {
    let Ok(git_dir) = git(repo_root, &["rev-parse", "--git-common-dir"]) else { return };
    let git_dir = if Path::new(&git_dir).is_absolute() { PathBuf::from(git_dir) } else { repo_root.join(git_dir) };
    let file = git_dir.join("info").join("exclude");
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    if !current.lines().any(|l| l.trim() == ".pr-reviews/") {
        let _ = std::fs::create_dir_all(file.parent().unwrap());
        let sep = if current.is_empty() || current.ends_with('\n') { "" } else { "\n" };
        let _ = std::fs::write(&file, format!("{current}{sep}.pr-reviews/\n"));
    }
}

/// Descarga la PR y la deja en la rama `review/pr-ID`, en un worktree aparte si `use_worktree`.
pub fn prepare_review(
    repo_root: &Path,
    pr: &PrRef,
    source_branch: Option<&str>,
    target: &str,
    use_worktree: bool,
) -> Result<PreparedReview, String> {
    let refspec = match (pr.fetch_ref(), source_branch.map(str::trim).filter(|s| !s.is_empty())) {
        (_, Some(b)) => b.to_string(),
        (Some(r), None) => r,
        (None, None) => {
            return Err("Bitbucket no publica la PR como referencia: indica la rama origen de la PR.".into());
        }
    };
    git(repo_root, &["fetch", "--quiet", "origin", &refspec])
        .map_err(|e| format!("No se pudo descargar la PR ({refspec}):\n{e}"))?;
    let sha = git(repo_root, &["rev-parse", "FETCH_HEAD"])?;
    if !target.trim().is_empty() {
        // Rama destino actualizada para que el diff sea correcto (si falla, seguimos).
        let _ = git(repo_root, &["fetch", "--quiet", "origin", target.trim()]);
    }
    exclude_reports(repo_root);
    let branch = pr.review_branch();
    let report = report_path(repo_root, pr);

    if !use_worktree {
        git(repo_root, &["branch", "-f", &branch, &sha])
            .map_err(|e| format!("No se pudo crear la rama {branch}: {e}"))?;
        return Ok(PreparedReview { dir: repo_root.to_path_buf(), worktree: None, report });
    }

    let path = crate::git::worktrees_dir(repo_root).join(format!("review-pr-{}", pr.id));
    if path.is_dir() {
        // Ya existía: la actualizamos si no tiene cambios locales.
        if !crate::git::is_dirty(&path) {
            git(&path, &["checkout", "-q", "-B", &branch, &sha])?;
        }
    } else {
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let p = path.to_string_lossy().to_string();
        git(repo_root, &["worktree", "add", "-q", "-B", &branch, &p, &sha])?;
    }
    copy_copilot_setup(repo_root, &path);
    let info = WorktreeInfo {
        repo_root: repo_root.to_path_buf(),
        path: path.clone(),
        branch,
        base_branch: target.trim().to_string(),
        review: true,
    };
    Ok(PreparedReview { dir: path, worktree: Some(info), report })
}

// ------------------------------------------------------------------------------------------
// Instrucciones para los agentes

pub fn review_prompt(pr: &PrRef, target: &str, in_worktree: bool, report: &Path) -> String {
    let branch = pr.review_branch();
    let t = if target.trim().is_empty() { "main".to_string() } else { target.trim().to_string() };
    let where_ = if in_worktree {
        format!("Estás en un worktree de revisión con la rama `{branch}` (los cambios de la PR) ya activa.")
    } else {
        format!("Los cambios de la PR están en la rama local `{branch}`: no la saques ni cambies de rama.")
    };
    format!(
        "Revisa la pull request #{id} de {label} ({url}). {where_} \
         La rama destino es `{t}`: revisa el diff con `git diff origin/{t}...{branch}` y los commits con \
         `git log origin/{t}..{branch}`. \
         IMPORTANTE: 1) Antes de publicar nada, genera el informe de revisión en un fichero local: si tu \
         agente ya define dónde guardarlo, usa esa ruta; si no, guárdalo en `{report}`. El informe debe ir \
         en español, con los hallazgos ordenados por severidad e indicando archivo y línea. \
         2) NO publiques comentarios en la PR hasta que yo lo confirme explícitamente. \
         3) No modifiques el código ni hagas commits.",
        id = pr.id,
        label = pr.label(),
        url = pr.url,
        report = report.display(),
    )
}

pub fn bootstrap_prompt(pr: &PrRef, report: &Path) -> String {
    format!(
        "Este repositorio no tiene un agente revisor de pull requests para GitHub Copilot CLI. Crea la \
         arquitectura necesaria para que Copilot revise las PRs de este proyecto, sin revisar tú la PR: \
         1) Analiza el proyecto: stack, estructura, convenciones, cómo se ejecutan tests y linters, y los \
         ficheros README, AGENTS.md, CLAUDE.md o .github/copilot-instructions.md si existen. \
         2) Crea el agente de Copilot `.github/agents/pr-reviewer.agent.md` (el nombre del archivo es \
         importante: MultiWorkIA lo lanzará con `copilot --agent pr-reviewer`), con frontmatter `name` y \
         `description` y un proceso de revisión: alcance del diff contra la rama destino, corrección, \
         seguridad, rendimiento, tests y convenciones del proyecto. El agente debe SIEMPRE: generar primero \
         un informe local en `.pr-reviews/PR-<número>.md` (en español, hallazgos por severidad con archivo y \
         línea), NO publicar comentarios en la PR hasta que el usuario lo confirme explícitamente, y no \
         modificar código. \
         3) Crea las skills de apoyo en `.github/skills/<nombre>/SKILL.md` (por ejemplo convenciones del \
         proyecto, checklist de seguridad y cómo ejecutar tests y lint). \
         4) Si no existe, crea `.github/copilot-instructions.md` con el contexto del proyecto. \
         No hagas commit de estos archivos. Al terminar, resume lo que has creado: MultiWorkIA pasará \
         entonces la revisión de la PR #{id} ({url}) a Copilot con ese agente (informe en `{report}`).",
        id = pr.id,
        url = pr.url,
        report = report.display(),
    )
}

/// Pone un texto entre comillas simples para el shell.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pr_urls() {
        let g = parse_pr_url("https://github.com/Chaanchess/multiworkia/pull/12/files").unwrap();
        assert_eq!((g.owner.as_str(), g.repo.as_str(), g.id, g.host.clone()), ("Chaanchess", "multiworkia", 12, Host::GitHub));
        assert_eq!(g.fetch_ref().as_deref(), Some("pull/12/head"));

        let b = parse_pr_url("https://bitbucket.org/garaje/sca-asyb-uxui/pull-requests/345/diff").unwrap();
        assert_eq!((b.owner.as_str(), b.repo.as_str(), b.id), ("garaje", "sca-asyb-uxui", 345));
        assert_eq!(b.fetch_ref(), None);
        assert_eq!(b.clone_url(), "https://bitbucket.org/garaje/sca-asyb-uxui.git");

        let s = parse_pr_url("https://git.empresa.com/projects/SCA/repos/portal/pull-requests/7/overview").unwrap();
        assert_eq!((s.owner.as_str(), s.repo.as_str(), s.id), ("SCA", "portal", 7));
        assert_eq!(s.host, Host::BitbucketServer { base: "https://git.empresa.com".into() });
        assert_eq!(s.clone_url(), "https://git.empresa.com/scm/sca/portal.git");

        let gl = parse_pr_url("https://gitlab.com/grupo/sub/app/-/merge_requests/3").unwrap();
        assert_eq!((gl.owner.as_str(), gl.repo.as_str(), gl.id), ("grupo/sub", "app", 3));

        let az = parse_pr_url("https://dev.azure.com/org/Proyecto/_git/api/pullrequest/99").unwrap();
        assert_eq!((az.owner.as_str(), az.repo.as_str(), az.id), ("Proyecto", "api", 99));

        assert!(parse_pr_url("https://github.com/a/b").is_none());
        assert!(parse_pr_url("no es una url").is_none());
    }

    #[test]
    fn matches_remotes() {
        let pr = parse_pr_url("https://bitbucket.org/garaje/sca-asyb-uxui/pull-requests/1").unwrap();
        assert!(remote_matches("git@bitbucket.org:garaje/sca-asyb-uxui.git", &pr));
        assert!(remote_matches("https://francisco@bitbucket.org/Garaje/SCA-ASYB-UXUI.git", &pr));
        assert!(!remote_matches("git@bitbucket.org:otro/sca-asyb-uxui.git", &pr));
        let s = parse_pr_url("https://git.empresa.com/projects/SCA/repos/portal/pull-requests/7").unwrap();
        assert!(remote_matches("ssh://git@git.empresa.com:7999/sca/portal.git", &s));
        assert!(remote_matches("https://git.empresa.com/scm/sca/portal.git", &s));
    }

    #[test]
    fn detects_review_agents() {
        let dir = std::env::temp_dir().join(format!("mwia-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let agents = dir.join(".github/agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("pr-reviewer.agent.md"), "---\nname: PR Reviewer\ndescription: Revisa pull requests\n---\nHola").unwrap();
        std::fs::write(agents.join("tester.agent.md"), "---\ndescription: Escribe tests\n---\n").unwrap();
        std::fs::write(agents.join("code-review.md"), "---\ndescription: Code review of changes\n---\n").unwrap();
        let found: Vec<String> = find_review_agents(&dir).into_iter().map(|a| a.id).collect();
        assert_eq!(found, vec!["code-review".to_string(), "pr-reviewer".to_string()]);
    }

    #[test]
    fn prepares_review_worktree_from_github_style_ref() {
        // "origin" bare con una PR en refs/pull/5/head, y un clon local.
        let base = std::env::temp_dir().join(format!("mwia-pr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let origin = base.join("origin.git");
        let work = base.join("seed");
        let sh = |dir: &Path, args: &[&str]| {
            let ok = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
            assert!(ok, "git {args:?}");
        };
        std::fs::create_dir_all(&work).unwrap();
        sh(&base, &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
        sh(&work, &["init", "-q", "-b", "main"]);
        sh(&work, &["config", "user.email", "t@t"]);
        sh(&work, &["config", "user.name", "T"]);
        std::fs::write(work.join("a.txt"), "1\n").unwrap();
        sh(&work, &["add", "-A"]);
        sh(&work, &["commit", "-qm", "base"]);
        sh(&work, &["remote", "add", "origin", origin.to_str().unwrap()]);
        sh(&work, &["push", "-q", "origin", "main"]);
        std::fs::write(work.join("a.txt"), "1\n2\n").unwrap();
        sh(&work, &["commit", "-qam", "cambio de la PR"]);
        sh(&work, &["push", "-q", "origin", "HEAD:refs/pull/5/head"]);

        let clone = base.join("proyectos").join("app");
        std::fs::create_dir_all(clone.parent().unwrap()).unwrap();
        sh(&base, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        // Agente revisor en la copia principal (sin commit): debe copiarse al worktree.
        std::fs::create_dir_all(clone.join(".github/agents")).unwrap();
        std::fs::write(clone.join(".github/agents/pr-reviewer.agent.md"), "---\ndescription: PR review\n---\n").unwrap();

        let pr = PrRef { url: "https://github.com/o/app/pull/5".into(), host: Host::GitHub, owner: "o".into(), repo: "app".into(), id: 5 };
        assert_eq!(default_branch(&clone).as_deref(), Some("main"));
        let prep = prepare_review(&clone, &pr, None, "main", true).unwrap();
        let wt = prep.worktree.clone().unwrap();
        assert!(wt.review);
        assert_eq!(std::fs::read_to_string(prep.dir.join("a.txt")).unwrap(), "1\n2\n");
        assert!(prep.dir.join(".github/agents/pr-reviewer.agent.md").is_file());
        assert_eq!(prep.report, clone.join(".pr-reviews/PR-5.md"));
        // Los informes no ensucian git status.
        std::fs::create_dir_all(clone.join(".pr-reviews")).unwrap();
        std::fs::write(&prep.report, "informe").unwrap();
        let st = git(&clone, &["status", "--porcelain"]).unwrap();
        assert!(!st.contains(".pr-reviews"), "{st}");
        // Repetir la revisión reutiliza el worktree.
        assert!(prepare_review(&clone, &pr, None, "main", true).is_ok());
        // Sin worktree: rama local review/pr-5.
        crate::git::remove_worktree(&wt, true).unwrap();
        let p2 = prepare_review(&clone, &pr, None, "main", false).unwrap();
        assert_eq!(p2.dir, clone);
        assert!(git(&clone, &["rev-parse", "--verify", "review/pr-5"]).is_ok());
        // Búsqueda del clon por remoto.
        let found = find_local_repos(&pr, &[base.join("proyectos")], &[]);
        assert_eq!(found, vec![clone.clone()], "por nombre de carpeta");
    }
}
