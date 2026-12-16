//! Revisión de pull requests: interpreta la URL de la PR, encuentra el repo en local,
//! detecta el agente revisor de Copilot del proyecto y prepara un worktree con los cambios.

use std::path::{Path, PathBuf};
use std::process::Command;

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
// Skill de revisión (Copilot CLI)

/// Carpetas de skills de proyecto que reconoce Copilot CLI (la primera es la habitual).
const SKILL_DIRS: [&str; 3] = [".github/skills", ".claude/skills", ".agents/skills"];

/// Ruta del SKILL.md de la skill de revisión si el proyecto la tiene.
pub fn find_review_skill(root: &Path, skill: &str) -> Option<PathBuf> {
    SKILL_DIRS.iter().map(|d| root.join(d).join(skill).join("SKILL.md")).find(|p| p.is_file())
}

/// Lo que se le escribe a Copilot: la skill con el ID de la PR (como lo harías a mano).
/// `template` admite {skill}, {id} y {url}; vacío = "/{skill} {id}".
/// Lo que se le pasa al agente revisor: la invocación de la skill más los comentarios adicionales
/// del usuario («es la segunda revisión, mira solo los commits nuevos»…). Va en una sola línea para
/// que los comentarios lleguen como argumentos de la skill. Si la plantilla tiene `{notes}`, se
/// ponen ahí; si no, al final.
pub fn review_prompt(template: &str, skill: &str, pr: &PrRef, notes: &str) -> String {
    let t = if template.trim().is_empty() { "/{skill} {id}" } else { template.trim() };
    let notes = notes.split_whitespace().collect::<Vec<_>>().join(" ");
    let extra = if notes.is_empty() { String::new() } else { format!("Comentarios adicionales: {notes}") };
    let base = t.replace("{skill}", skill).replace("{id}", &pr.id.to_string()).replace("{url}", &pr.url);
    if base.contains("{notes}") {
        base.replace("{notes}", &extra).trim().to_string()
    } else if extra.is_empty() {
        base
    } else {
        format!("{base} {extra}")
    }
}

/// Instrucción para que Claude cree la arquitectura de Copilot del proyecto.
pub fn bootstrap_prompt(pr: &PrRef, skill: &str, reference: Option<&Path>) -> String {
    let reference_part = match reference {
        Some(r) => format!(
            "Toma como referencia la arquitectura del proyecto `{}` (tienes acceso a esa carpeta): misma estructura \
             de carpetas dentro de `.github/` (agentes, instructions, skills, prompts…) y mismos tipos de artefactos. \
             Pero NO la copies tal cual: adáptala a ESTE proyecto, a su versión de Angular, sus dependencias, su \
             estructura y sus reglas de negocio; no traslades lógica del proyecto de referencia que aquí no aplique.",
            r.display()
        ),
        None => "No hay proyecto de referencia disponible: diseña la arquitectura siguiendo las buenas prácticas \
                 de Copilot (`.github/agents`, `.github/instructions`, `.github/skills`, `.github/copilot-instructions.md`)."
            .to_string(),
    };
    format!(
        "Este proyecto no tiene la skill de revisión de pull requests `{skill}` para GitHub Copilot CLI. \
         Crea la arquitectura de Copilot del proyecto: agentes, instructions, skills y lo que corresponda. \
         {reference_part} \
         Antes de escribir, analiza el proyecto (package.json y versión de Angular, estructura, convenciones, cómo \
         se ejecutan tests y lint, README y documentación). \
         Requisito imprescindible: debe quedar la skill `.github/skills/{skill}/SKILL.md`, que en Copilot se lanza \
         como `/{skill} <ID de la PR>` y revisa esa pull request con el mismo funcionamiento que la de referencia, \
         incluido generar primero un informe local con lo que hay que mejorar y no publicar comentarios en la PR \
         hasta que el usuario lo confirme. \
         No revises la PR tú y no hagas commit de los archivos. Al terminar, resume lo que has creado: MultiWorkIA \
         lanzará entonces Copilot con `/{skill} {id}` para revisar la PR #{id} ({url}).",
        id = pr.id,
        url = pr.url,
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

        let b = parse_pr_url("https://bitbucket.org/garaje/sca-asyb-uxui/pull-requests/345/diff").unwrap();
        assert_eq!((b.owner.as_str(), b.repo.as_str(), b.id), ("garaje", "sca-asyb-uxui", 345));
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
    fn detects_review_skill_and_builds_prompts() {
        let dir = std::env::temp_dir().join(format!("mwia-skill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".github/skills/otra")).unwrap();
        std::fs::write(dir.join(".github/skills/otra/SKILL.md"), "x").unwrap();
        assert!(find_review_skill(&dir, "review-pr-bb").is_none());
        std::fs::create_dir_all(dir.join(".github/skills/review-pr-bb")).unwrap();
        std::fs::write(dir.join(".github/skills/review-pr-bb/SKILL.md"), "---\nname: review-pr-bb\n---\n").unwrap();
        assert!(find_review_skill(&dir, "review-pr-bb").is_some());

        let pr = parse_pr_url("https://bitbucket.org/garaje/app/pull-requests/345").unwrap();
        assert_eq!(review_prompt("", "review-pr-bb", &pr, ""), "/review-pr-bb 345");
        assert_eq!(
            review_prompt("", "review-pr-bb", &pr, "  Segunda revisión:\n revisa solo\tlos commits nuevos "),
            "/review-pr-bb 345 Comentarios adicionales: Segunda revisión: revisa solo los commits nuevos"
        );
        assert_eq!(review_prompt("", "review-pr-bb", &pr, " \n "), "/review-pr-bb 345");
        assert_eq!(
            review_prompt("/{skill} {id} {notes} (desde MultiWorkIA)", "review-pr-bb", &pr, "ojo al login"),
            "/review-pr-bb 345 Comentarios adicionales: ojo al login (desde MultiWorkIA)"
        );
        assert_eq!(
            review_prompt("Usa la skill {skill} para revisar la PR {id} ({url})", "review-pr-bb", &pr, ""),
            "Usa la skill review-pr-bb para revisar la PR 345 (https://bitbucket.org/garaje/app/pull-requests/345)"
        );
        let p = bootstrap_prompt(&pr, "review-pr-bb", Some(Path::new("/Users/f/proyectos/sca-asyb-uxui")));
        assert!(p.contains(".github/skills/review-pr-bb/SKILL.md"));
        assert!(p.contains("sca-asyb-uxui"));
        assert!(p.contains("/review-pr-bb 345"));
        assert!(p.contains("versión de Angular"));
    }

    #[test]
    fn finds_local_clone_by_remote_or_name() {
        let base = std::env::temp_dir().join(format!("mwia-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mk = |name: &str, remote: Option<&str>| {
            let d = base.join("proyectos").join(name);
            std::fs::create_dir_all(&d).unwrap();
            Command::new("git").arg("-C").arg(&d).args(["init", "-q"]).output().unwrap();
            if let Some(r) = remote {
                Command::new("git").arg("-C").arg(&d).args(["remote", "add", "origin", r]).output().unwrap();
            }
            d
        };
        let exact = mk("mi-copia", Some("git@bitbucket.org:garaje/sca-asyb-uxui.git"));
        let by_name = mk("sca-asyb-uxui", None);
        let pr = parse_pr_url("https://bitbucket.org/garaje/sca-asyb-uxui/pull-requests/1").unwrap();
        // Coincide por remoto: gana a la carpeta que solo se llama igual.
        assert_eq!(find_local_repos(&pr, &[base.join("proyectos")], &[]), vec![exact]);
        let other = parse_pr_url("https://bitbucket.org/otro/sca-asyb-uxui/pull-requests/1").unwrap();
        assert_eq!(find_local_repos(&other, &[base.join("proyectos")], &[]), vec![by_name]);
    }
}
