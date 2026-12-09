//! Detecta cuándo una pestaña está trabajando, ha terminado o necesita aprobación.
//!
//! Combina varias señales, de más a menos fiable:
//! 1. Notificaciones explícitas del programa (OSC 9 / 777 / 99) y la campana (BEL).
//! 2. Texto en pantalla: diálogos de permiso ("Do you want to proceed?", "❯ 1. Yes"…) y el
//!    indicador de trabajo de los agentes ("esc to interrupt").
//! 3. Actividad: ráfagas de salida largas seguidas de silencio.

use std::time::{Duration, Instant};

use regex::Regex;

use crate::config::Config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabStatus {
    Idle,
    Working,
    NeedsApproval,
    Done,
    Exited,
}

impl TabStatus {
    pub fn label(self) -> &'static str {
        match self {
            TabStatus::Idle => "En espera",
            TabStatus::Working => "Trabajando…",
            TabStatus::NeedsApproval => "Necesita tu aprobación",
            TabStatus::Done => "Terminado",
            TabStatus::Exited => "Proceso finalizado",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Alert {
    Approval(String),
    Done(String),
}

pub struct Patterns {
    approval: Vec<Regex>,
    working: Vec<Regex>,
}

#[derive(Default, Clone, Debug)]
pub struct Signal {
    /// Línea que coincide con un patrón de aprobación.
    pub approval: Option<String>,
    pub working: bool,
}

fn compile(list: &[String]) -> Vec<Regex> {
    list.iter()
        .filter(|p| !p.trim().is_empty())
        .filter_map(|p| match Regex::new(&format!("(?im){p}")) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("patrón inválido {p:?}: {e}");
                None
            }
        })
        .collect()
}

fn clean_line(line: &str) -> String {
    line.trim_matches(|c: char| c.is_whitespace() || "│┃|╭╮╰╯─━>❯*•·".contains(c))
        .to_string()
}

impl Patterns {
    pub fn from_config(cfg: &Config) -> Self {
        Self { approval: compile(&cfg.approval_patterns), working: compile(&cfg.working_patterns) }
    }

    /// `tail`: últimas líneas con contenido de la pantalla.
    pub fn classify(&self, tail: &str) -> Signal {
        let mut sig = Signal::default();
        for re in &self.approval {
            if let Some(m) = re.find(tail) {
                // Buscamos la línea completa donde está la coincidencia para usarla en el aviso.
                let start = tail[..m.start()].rfind('\n').map(|i| i + 1).unwrap_or(0);
                let end = tail[m.end()..].find('\n').map(|i| m.end() + i).unwrap_or(tail.len());
                sig.approval = Some(clean_line(&tail[start..end]));
                break;
            }
        }
        sig.working = self.working.iter().any(|re| re.is_match(tail));
        sig
    }
}

pub struct Inputs {
    pub now: Instant,
    pub exited: bool,
    pub signal: Signal,
    pub since_last_output: Duration,
    pub burst: Option<Duration>,
    pub bell_count: u64,
    pub osc_messages: Vec<String>,
}

pub struct Tracker {
    pub status: TabStatus,
    /// La pestaña ejecuta un agente (Claude, Copilot…).
    pub is_agent: bool,
    working_since: Option<Instant>,
    indicator_seen: bool,
    notified_this_cycle: bool,
    last_bell_count: u64,
    pub last_message: Option<String>,
}

impl Tracker {
    pub fn new(is_agent: bool) -> Self {
        Self {
            status: TabStatus::Idle,
            is_agent,
            working_since: None,
            indicator_seen: false,
            notified_this_cycle: false,
            last_bell_count: 0,
            last_message: None,
        }
    }

    /// El usuario ha visto la pestaña: "Terminado" pasa a "En espera".
    pub fn mark_seen(&mut self) {
        if self.status == TabStatus::Done {
            self.status = TabStatus::Idle;
        }
    }

    pub fn needs_attention(&self) -> bool {
        matches!(self.status, TabStatus::NeedsApproval | TabStatus::Done)
    }

    pub fn tick(&mut self, inp: Inputs, cfg: &Config) -> Option<Alert> {
        let mut alert = None;

        if inp.exited {
            if self.status != TabStatus::Exited {
                self.status = TabStatus::Exited;
                if self.is_agent {
                    return Some(Alert::Done("La sesión ha finalizado".into()));
                }
            }
            return None;
        }

        // 1) Señales explícitas del programa.
        for msg in inp.osc_messages {
            let lower = msg.to_lowercase();
            let is_approval = ["permission", "approv", "confirm", "allow", "permiso", "aprob"]
                .iter()
                .any(|k| lower.contains(k));
            self.last_message = Some(msg.clone());
            if is_approval {
                self.status = TabStatus::NeedsApproval;
                alert = Some(Alert::Approval(msg));
            } else if self.status != TabStatus::Done || !self.notified_this_cycle {
                if self.status != TabStatus::NeedsApproval {
                    self.status = TabStatus::Done;
                }
                self.notified_this_cycle = true;
                alert = Some(Alert::Done(msg));
            }
        }
        let new_bells = inp.bell_count.saturating_sub(self.last_bell_count);
        self.last_bell_count = inp.bell_count;

        // 2) Diálogo de aprobación en pantalla.
        if let Some(line) = inp.signal.approval.clone() {
            if self.status != TabStatus::NeedsApproval {
                self.status = TabStatus::NeedsApproval;
                self.last_message = Some(line.clone());
                if !matches!(alert, Some(Alert::Approval(_))) {
                    alert = Some(Alert::Approval(line));
                }
            }
            return alert;
        }

        // Campana sin diálogo visible: el programa pide atención (Claude Code con `terminal_bell`).
        if new_bells > 0 && alert.is_none() && !inp.signal.working && !self.notified_this_cycle {
            self.status = TabStatus::Done;
            self.notified_this_cycle = true;
            return Some(Alert::Done("Requiere tu atención".into()));
        }

        // 3) ¿Está trabajando?
        let activity_working = inp.burst.is_some_and(|b| b >= Duration::from_secs(3))
            && inp.since_last_output < Duration::from_millis(1000)
            && (self.is_agent || cfg.notify_long_commands);
        if inp.signal.working || activity_working {
            if self.status != TabStatus::Working {
                self.working_since = Some(inp.now);
                self.notified_this_cycle = false;
                self.indicator_seen = false;
            }
            self.status = TabStatus::Working;
            self.indicator_seen |= inp.signal.working;
            return alert;
        }

        match self.status {
            TabStatus::Working => {
                let settled = if self.indicator_seen {
                    inp.since_last_output >= Duration::from_millis(800)
                } else {
                    inp.since_last_output >= Duration::from_secs_f32(cfg.idle_secs.max(0.5))
                };
                if settled {
                    let dur = self.working_since.map(|s| inp.now - s).unwrap_or_default();
                    let min = if self.is_agent { 2.0 } else { cfg.min_work_secs };
                    if self.indicator_seen || dur >= Duration::from_secs_f32(min) {
                        self.status = TabStatus::Done;
                        if !self.notified_this_cycle {
                            self.notified_this_cycle = true;
                            alert = alert.or(Some(Alert::Done(if self.is_agent {
                                "Ha terminado y espera tu siguiente instrucción".into()
                            } else {
                                format!("Comando terminado ({}s)", dur.as_secs())
                            })));
                        }
                    } else {
                        self.status = TabStatus::Idle;
                    }
                    self.indicator_seen = false;
                }
            }
            TabStatus::NeedsApproval => {
                // El diálogo ha desaparecido: el usuario ya respondió.
                self.status = TabStatus::Idle;
            }
            _ => {}
        }
        alert
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::default()
    }

    fn inputs(now: Instant, signal: Signal, quiet_ms: u64, burst_s: Option<f32>) -> Inputs {
        Inputs {
            now,
            exited: false,
            signal,
            since_last_output: Duration::from_millis(quiet_ms),
            burst: burst_s.map(Duration::from_secs_f32),
            bell_count: 0,
            osc_messages: vec![],
        }
    }

    #[test]
    fn detects_claude_permission_dialog() {
        let p = Patterns::from_config(&cfg());
        let screen = "⏺ Bash(rm -rf build)\n\n╭──────────────╮\n│ Bash command │\n│ Do you want to proceed?\n│ ❯ 1. Yes\n│   2. Yes, and don't ask again for rm commands\n│   3. No, and tell Claude what to do differently (esc)\n╰──────────────╯\n";
        let s = p.classify(screen);
        assert_eq!(s.approval.as_deref(), Some("Do you want to proceed?"));
    }

    #[test]
    fn detects_working_indicator() {
        let p = Patterns::from_config(&cfg());
        let s = p.classify("✻ Pondering… (12s · ↑ 1.2k tokens · esc to interrupt)\n╭───╮\n│ > │\n╰───╯\n");
        assert!(s.working);
        assert!(s.approval.is_none());
    }

    #[test]
    fn yn_prompt_only_at_end_of_line() {
        let p = Patterns::from_config(&cfg());
        assert!(p.classify("Overwrite file? (y/n) ").approval.is_some());
        assert!(p.classify("Continue? [Y/n]\n").approval.is_some());
        assert!(p.classify("usage: answer (y/n) when asked, then continue reading\n").approval.is_none());
    }

    #[test]
    fn working_then_done_by_indicator() {
        let c = cfg();
        let mut t = Tracker::new(true);
        let t0 = Instant::now();
        let working = Signal { approval: None, working: true };
        assert_eq!(t.tick(inputs(t0, working, 0, Some(0.5)), &c), None);
        assert_eq!(t.status, TabStatus::Working);
        // El indicador desaparece pero aún hay salida reciente.
        assert_eq!(t.tick(inputs(t0 + Duration::from_secs(5), Signal::default(), 200, None), &c), None);
        assert_eq!(t.status, TabStatus::Working);
        let a = t.tick(inputs(t0 + Duration::from_secs(6), Signal::default(), 1500, None), &c);
        assert!(matches!(a, Some(Alert::Done(_))));
        assert_eq!(t.status, TabStatus::Done);
        // No se repite el aviso.
        assert_eq!(t.tick(inputs(t0 + Duration::from_secs(7), Signal::default(), 2500, None), &c), None);
        t.mark_seen();
        assert_eq!(t.status, TabStatus::Idle);
    }

    #[test]
    fn approval_alert_once() {
        let c = cfg();
        let mut t = Tracker::new(true);
        let now = Instant::now();
        let sig = Signal { approval: Some("Do you want to proceed?".into()), working: false };
        assert!(matches!(t.tick(inputs(now, sig.clone(), 100, None), &c), Some(Alert::Approval(_))));
        assert_eq!(t.tick(inputs(now, sig, 100, None), &c), None);
        assert_eq!(t.status, TabStatus::NeedsApproval);
        t.tick(inputs(now, Signal::default(), 100, None), &c);
        assert_eq!(t.status, TabStatus::Idle);
    }

    #[test]
    fn short_shell_command_does_not_notify() {
        let c = cfg();
        let mut t = Tracker::new(false);
        let t0 = Instant::now();
        t.tick(inputs(t0, Signal::default(), 100, Some(3.5)), &c);
        assert_eq!(t.status, TabStatus::Working);
        let a = t.tick(inputs(t0 + Duration::from_secs(8), Signal::default(), 5000, None), &c);
        assert_eq!(a, None);
        assert_eq!(t.status, TabStatus::Idle);
    }

    #[test]
    fn osc_permission_message() {
        let c = cfg();
        let mut t = Tracker::new(true);
        let mut i = inputs(Instant::now(), Signal::default(), 100, None);
        i.osc_messages = vec!["Claude needs your permission to use Bash".into()];
        assert!(matches!(t.tick(i, &c), Some(Alert::Approval(_))));
    }
}
