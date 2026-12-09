//! Notificaciones de escritorio (sin dependencias: `osascript` en macOS, `notify-send` en Linux).

use std::process::{Command, Stdio};

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\n', '\r'], " ")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const BUNDLE_ID: &str = "es.multiworkia.app";

/// `terminal-notifier` (brew install terminal-notifier) permite que al pulsar la notificación
/// se abra MultiWorkIA; con `osascript` se abriría el Editor de Scripts.
#[cfg(target_os = "macos")]
fn terminal_notifier() -> Option<&'static str> {
    use std::sync::OnceLock;
    static PATH: OnceLock<Option<&'static str>> = OnceLock::new();
    *PATH.get_or_init(|| {
        ["/opt/homebrew/bin/terminal-notifier", "/usr/local/bin/terminal-notifier"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
    })
}

#[cfg(target_os = "macos")]
fn running_from_bundle() -> bool {
    std::env::current_exe().map(|p| p.to_string_lossy().contains(".app/Contents/MacOS/")).unwrap_or(false)
}

/// `sound`: nombre de un sonido de sistema de macOS (Glass, Funk, Ping, Hero…) o `None`.
/// `group`: las notificaciones con el mismo grupo se sustituyen en lugar de acumularse.
pub fn desktop(title: &str, subtitle: &str, body: &str, sound: Option<&str>, group: &str) {
    #[cfg(target_os = "macos")]
    {
        if let Some(tn) = terminal_notifier() {
            let mut cmd = Command::new(tn);
            cmd.args(["-title", title, "-subtitle", subtitle, "-message", body, "-group", group]);
            if let Some(s) = sound.filter(|s| !s.is_empty()) {
                cmd.args(["-sound", s]);
            }
            if running_from_bundle() {
                cmd.args(["-activate", BUNDLE_ID]);
            }
            if cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok() {
                return;
            }
        }
        let mut script = format!(
            "display notification \"{}\" with title \"{}\" subtitle \"{}\"",
            applescript_escape(body),
            applescript_escape(title),
            applescript_escape(subtitle)
        );
        if let Some(s) = sound.filter(|s| !s.is_empty()) {
            script.push_str(&format!(" sound name \"{}\"", applescript_escape(s)));
        }
        let _ = Command::new("osascript")
            .args(["-e", &script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (sound, group);
        let _ = Command::new("notify-send")
            .args(["--app-name=MultiWorkIA", &format!("{title} · {subtitle}"), body])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (title, subtitle, body, sound, group);
    }
}

/// Solo sonido (cuando las notificaciones de escritorio están desactivadas).
pub fn sound(name: &str) {
    #[cfg(target_os = "macos")]
    {
        let path = format!("/System/Library/Sounds/{name}.aiff");
        let _ = Command::new("afplay").arg(path).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes_quotes() {
        assert_eq!(super::applescript_escape("di \"hola\"\n"), "di \\\"hola\\\" ");
    }
}
