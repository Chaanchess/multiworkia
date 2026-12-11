//! MultiWorkIA — gestor de terminales con pestañas para trabajar con varios agentes de IA a la vez.

mod app;
mod attention;
mod caffeine;
mod changes;
mod config;
mod explorer;
mod git;
mod notify;
mod pr;
mod term;
mod theme;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MultiWorkIA")
            .with_app_id("multiworkia")
            .with_inner_size([1320.0, 840.0])
            .with_min_inner_size([640.0, 400.0])
            // Sin esto eframe pone su propio logo en el Dock mientras la app está abierta.
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
                    .expect("assets/icon.png no es un PNG válido"),
            ),
        ..Default::default()
    };
    eframe::run_native("MultiWorkIA", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}

#[cfg(test)]
mod e2e_tests {
    use std::time::{Duration, Instant};

    use crate::attention::{Alert, Inputs, Patterns, TabStatus, Tracker};
    use crate::config::Config;
    use crate::term::session::{SpawnOptions, TermSession};

    /// Lanza un PTY real con un "agente" falso y comprueba la secuencia de avisos.
    #[test]
    fn fake_agent_lifecycle() {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests_support/fake_agent.sh");
        let ctx = eframe::egui::Context::default();
        let mut s = TermSession::spawn(
            SpawnOptions {
                cwd: std::env::temp_dir(),
                shell: Some("/bin/bash".into()),
                startup_command: Some(script.display().to_string()),
                tab_id: 1,
                size: Some((80, 24)),
                env: vec![],
            },
            ctx,
        )
        .unwrap();
        s.resize(80, 24, 8.0, 16.0);
        let cfg = Config::default();
        let pats = Patterns::from_config(&cfg);
        let mut tr = Tracker::new(true);
        let mut log: Vec<String> = vec![];
        let mut answered = false;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(200));
            let tail = s.screen_tail(16);
            let inputs = Inputs {
                now: Instant::now(),
                exited: s.is_exited(),
                signal: pats.classify(&tail),
                since_last_output: s.shared.since_last_output(),
                burst: s.shared.burst_duration(),
                bell_count: 0,
                osc_messages: vec![],
            };
            let before = tr.status;
            let alert = tr.tick(inputs, &cfg);
            if tr.status != before {
                log.push(format!("{:?}", tr.status));
            }
            match alert {
                Some(Alert::Approval(m)) => {
                    log.push(format!("ALERTA aprobación: {m}"));
                    if !answered {
                        answered = true;
                        std::thread::sleep(Duration::from_millis(300));
                        s.input(b"1\r");
                    }
                }
                Some(Alert::Done(m)) => {
                    log.push(format!("ALERTA terminado: {m}"));
                    break;
                }
                None => {}
            }
        }
        println!("{log:#?}");
        let approval = log.iter().position(|l| l.starts_with("ALERTA aprobación")).expect("sin aviso de aprobación");
        let done = log.iter().position(|l| l.starts_with("ALERTA terminado")).expect("sin aviso de terminado");
        assert!(approval < done);
        assert_eq!(log.iter().filter(|l| l.starts_with("ALERTA")).count(), 2, "avisos duplicados");
        assert_eq!(tr.status, TabStatus::Done);
    }
}
