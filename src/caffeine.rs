//! Botón ☕: mantiene la pantalla encendida lanzando `caffeinate -d` (macOS).

use std::process::{Child, Command, Stdio};

#[derive(Default)]
pub struct Caffeine {
    child: Option<Child>,
    pub error: Option<String>,
}

impl Caffeine {
    pub fn is_active(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                _ => self.child = None, // alguien lo mató desde fuera
            }
        }
        false
    }

    pub fn toggle(&mut self) {
        if self.is_active() {
            self.stop();
        } else {
            self.start();
        }
    }

    pub fn start(&mut self) {
        self.error = None;
        // `caffeinate -w <pid>` haría que muriera con nosotros, pero el usuario pidió exactamente
        // `caffeinate -d`; lo matamos nosotros al cerrar (Drop) para no dejarlo huérfano.
        let mut cmd = Command::new("caffeinate");
        cmd.arg("-d");
        match cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(child) => self.child = Some(child),
            Err(e) => {
                self.error = Some(if e.kind() == std::io::ErrorKind::NotFound {
                    "`caffeinate` no está disponible (solo existe en macOS)".into()
                } else {
                    format!("No se pudo lanzar caffeinate: {e}")
                })
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Caffeine {
    fn drop(&mut self) {
        self.stop();
    }
}
