//! Una sesión de terminal: proceso hijo en un PTY + emulador `alacritty_terminal`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use eframe::egui;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::theme;

/// Estado compartido entre el hilo lector, el listener del emulador y la UI.
pub struct Shared {
    writer: Mutex<Box<dyn Write + Send>>,
    pub title: Mutex<Option<String>>,
    pub bell_count: AtomicU64,
    /// Notificaciones que el programa pidió mediante OSC 9 / 777 / 99.
    pub osc_notifications: Mutex<Vec<String>>,
    pub clipboard_request: Mutex<Option<String>>,
    pub exited: AtomicBool,
    window_size: Mutex<WindowSize>,
    start: Instant,
    /// ms desde `start` de la última salida del programa.
    last_output_ms: AtomicU64,
    /// ms desde `start` de la última pulsación enviada por el usuario.
    last_input_ms: AtomicU64,
    /// ms desde `start` del inicio de la ráfaga de salida actual (0 = ninguna).
    burst_start_ms: AtomicU64,
    /// ms desde `start` del último cambio de tamaño (el programa se redibuja entero).
    last_resize_ms: AtomicU64,
    /// ms desde `start` de la última vez que el usuario pulsó Enter.
    last_enter_ms: AtomicU64,
}

impl Shared {
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64 + 1
    }

    pub fn write(&self, bytes: &[u8]) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    pub fn since_last_output(&self) -> Duration {
        let last = self.last_output_ms.load(Ordering::Relaxed);
        if last == 0 {
            return Duration::from_secs(3600);
        }
        Duration::from_millis(self.now_ms().saturating_sub(last))
    }

    /// Duración de la ráfaga de salida continua actual (no causada por eco de teclado).
    pub fn burst_duration(&self) -> Option<Duration> {
        let b = self.burst_start_ms.load(Ordering::Relaxed);
        if b == 0 {
            None
        } else {
            Some(Duration::from_millis(self.now_ms().saturating_sub(b)))
        }
    }

    fn mark_output(&self) {
        let now = self.now_ms();
        let last = self.last_output_ms.swap(now, Ordering::Relaxed);
        let last_input = self.last_input_ms.load(Ordering::Relaxed);
        let last_resize = self.last_resize_ms.load(Ordering::Relaxed);
        // El eco del teclado y el redibujado tras cambiar el tamaño no son "trabajo".
        let is_echo = (last_input != 0 && now.saturating_sub(last_input) < 250)
            || (last_resize != 0 && now.saturating_sub(last_resize) < 2000);
        let gap = now.saturating_sub(last);
        if is_echo {
            // El eco de lo que teclea el usuario no cuenta como "trabajo".
            if gap > 1000 {
                self.burst_start_ms.store(0, Ordering::Relaxed);
            }
        } else if gap > 1000 || self.burst_start_ms.load(Ordering::Relaxed) == 0 {
            self.burst_start_ms.store(now, Ordering::Relaxed);
        }
    }

    fn mark_input(&self, bytes: &[u8]) {
        let now = self.now_ms();
        self.last_input_ms.store(now, Ordering::Relaxed);
        if bytes.contains(&b'\r') {
            self.last_enter_ms.store(now, Ordering::Relaxed);
        }
    }

    /// Tiempo desde el último Enter (para refrescar la rama justo tras un `git checkout`).
    pub fn since_enter(&self) -> Duration {
        let e = self.last_enter_ms.load(Ordering::Relaxed);
        if e == 0 { Duration::from_secs(3600) } else { Duration::from_millis(self.now_ms().saturating_sub(e)) }
    }
}

#[derive(Clone)]
pub struct Listener(Arc<Shared>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let s = &self.0;
        match event {
            Event::PtyWrite(text) => s.write(text.as_bytes()),
            Event::Title(t) => *s.title.lock().unwrap() = Some(t),
            Event::ResetTitle => *s.title.lock().unwrap() = None,
            Event::Bell => {
                s.bell_count.fetch_add(1, Ordering::Relaxed);
            }
            Event::ClipboardStore(_, text) => *s.clipboard_request.lock().unwrap() = Some(text),
            Event::ColorRequest(idx, fmt) => {
                let c = theme::default_indexed(idx);
                s.write(fmt(theme::to_rgb(c)).as_bytes());
            }
            Event::TextAreaSizeRequest(fmt) => {
                let ws = *s.window_size.lock().unwrap();
                s.write(fmt(ws).as_bytes());
            }
            Event::ChildExit(_) | Event::Exit => s.exited.store(true, Ordering::Relaxed),
            _ => {}
        }
    }
}

/// Detecta secuencias OSC de notificación (iTerm2 `OSC 9`, `OSC 777;notify`, kitty `OSC 99`).
#[derive(Default)]
pub struct OscScanner {
    state: u8, // 0 normal, 1 visto ESC, 2 dentro de OSC, 3 ESC dentro de OSC
    buf: Vec<u8>,
}

impl OscScanner {
    pub fn scan(&mut self, bytes: &[u8], mut on_message: impl FnMut(String)) {
        for &b in bytes {
            match self.state {
                0 => {
                    if b == 0x1b {
                        self.state = 1;
                    }
                }
                1 => {
                    if b == b']' {
                        self.state = 2;
                        self.buf.clear();
                    } else {
                        self.state = if b == 0x1b { 1 } else { 0 };
                    }
                }
                2 => match b {
                    0x07 => {
                        self.finish(&mut on_message);
                        self.state = 0;
                    }
                    0x1b => self.state = 3,
                    _ => {
                        if self.buf.len() < 4096 {
                            self.buf.push(b);
                        }
                    }
                },
                _ => {
                    // ESC \ (ST) termina el OSC
                    if b == b'\\' {
                        self.finish(&mut on_message);
                        self.state = 0;
                    } else if b == b']' {
                        self.state = 2;
                        self.buf.clear();
                    } else {
                        self.state = 0;
                    }
                }
            }
        }
    }

    fn finish(&mut self, on_message: &mut impl FnMut(String)) {
        let payload = String::from_utf8_lossy(&self.buf).to_string();
        self.buf.clear();
        if let Some(msg) = parse_osc_notification(&payload) {
            on_message(msg);
        }
    }
}

pub fn parse_osc_notification(payload: &str) -> Option<String> {
    if let Some(rest) = payload.strip_prefix("9;") {
        // OSC 9;4;... es la barra de progreso de ConEmu/Windows Terminal, no una notificación.
        if rest.starts_with("4;") || rest == "4" {
            return None;
        }
        return Some(rest.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(rest) = payload.strip_prefix("777;notify;") {
        let mut parts = rest.splitn(2, ';');
        let title = parts.next().unwrap_or("").trim();
        let body = parts.next().unwrap_or("").trim();
        let msg = match (title.is_empty(), body.is_empty()) {
            (false, false) => format!("{title}: {body}"),
            (false, true) => title.to_string(),
            _ => body.to_string(),
        };
        return Some(msg).filter(|s| !s.is_empty());
    }
    if let Some(rest) = payload.strip_prefix("99;") {
        let body = rest.rsplit(';').next().unwrap_or("").trim();
        return Some(body.to_string()).filter(|s| !s.is_empty());
    }
    None
}

pub struct SpawnOptions {
    pub cwd: PathBuf,
    pub shell: Option<String>,
    /// Comando que se escribe en el shell tras arrancar (p. ej. `claude`).
    pub startup_command: Option<String>,
    pub tab_id: u64,
    /// Tamaño inicial (columnas, filas); así el programa arranca ya con el tamaño real.
    pub size: Option<(u16, u16)>,
    /// Variables de entorno extra (p. ej. la instrucción larga para un agente).
    pub env: Vec<(String, String)>,
}

pub struct TermSession {
    pub term: Arc<FairMutex<Term<Listener>>>,
    parser: Arc<Mutex<Processor<StdSyncHandler>>>,
    pub shared: Arc<Shared>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    size: (u16, u16),
    /// Tamaño pedido que aún no se ha aplicado (se espera a que deje de cambiar).
    pending_size: Option<((u16, u16), Instant)>,
    ctx: egui::Context,
    pub cwd: Arc<Mutex<Option<PathBuf>>>,
    cwd_poll_inflight: Arc<AtomicBool>,
    last_cwd_poll: Option<Instant>,
}

pub fn default_shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        if cfg!(target_os = "macos") { "/bin/zsh".into() } else { "/bin/bash".into() }
    })
}

impl TermSession {
    pub fn spawn(opts: SpawnOptions, ctx: egui::Context) -> anyhow_lite::Result<Self> {
        let (cols, rows) = opts.size.unwrap_or((100, 30));
        let pty = native_pty_system();
        let pair = pty.openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;

        let shell = opts.shell.clone().unwrap_or_else(default_shell);
        let mut cmd = CommandBuilder::new(&shell);
        // Shell de login: una app lanzada desde el Finder no hereda el PATH del usuario,
        // y lo necesitamos para encontrar `claude`, `copilot`, `node`, etc.
        if !cfg!(windows) {
            cmd.arg("-l");
        }
        cmd.cwd(&opts.cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "MultiWorkIA");
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        cmd.env("MULTIWORKIA_TAB_ID", opts.tab_id.to_string());
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        if std::env::var("LANG").map(|l| l.is_empty()).unwrap_or(true) {
            cmd.env("LANG", "es_ES.UTF-8");
        }

        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let shared = Arc::new(Shared {
            writer: Mutex::new(writer),
            title: Mutex::new(None),
            bell_count: AtomicU64::new(0),
            osc_notifications: Mutex::new(Vec::new()),
            clipboard_request: Mutex::new(None),
            exited: AtomicBool::new(false),
            window_size: Mutex::new(WindowSize { num_lines: rows, num_cols: cols, cell_width: 8, cell_height: 16 }),
            start: Instant::now(),
            last_output_ms: AtomicU64::new(0),
            last_input_ms: AtomicU64::new(0),
            burst_start_ms: AtomicU64::new(0),
            last_resize_ms: AtomicU64::new(0),
            last_enter_ms: AtomicU64::new(0),
        });

        let config = Config { scrolling_history: 20_000, ..Config::default() };
        let term = Term::new(config, &TermSize::new(cols as usize, rows as usize), Listener(shared.clone()));
        let term = Arc::new(FairMutex::new(term));
        let parser = Arc::new(Mutex::new(Processor::<StdSyncHandler>::new()));

        {
            let term = term.clone();
            let parser = parser.clone();
            let shared = shared.clone();
            let ctx = ctx.clone();
            thread::Builder::new()
                .name(format!("pty-reader-{}", opts.tab_id))
                .spawn(move || {
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut osc = OscScanner::default();
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let bytes = &buf[..n];
                                osc.scan(bytes, |msg| shared.osc_notifications.lock().unwrap().push(msg));
                                {
                                    let mut p = parser.lock().unwrap();
                                    let mut t = term.lock();
                                    p.advance(&mut *t, bytes);
                                }
                                shared.mark_output();
                                ctx.request_repaint();
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    shared.exited.store(true, Ordering::Relaxed);
                    ctx.request_repaint();
                })?;
        }

        let session = Self {
            term,
            parser,
            shared,
            master: pair.master,
            child,
            size: (cols, rows),
            pending_size: None,
            ctx: ctx.clone(),
            cwd: Arc::new(Mutex::new(Some(opts.cwd.clone()))),
            cwd_poll_inflight: Arc::new(AtomicBool::new(false)),
            last_cwd_poll: None,
        };

        if let Some(c) = opts.startup_command.as_ref().filter(|c| !c.trim().is_empty()) {
            // El PTY guarda lo escrito hasta que el shell lo lea, así que no hace falta esperar.
            session.shared.write(format!("{c}\r").as_bytes());
        }
        Ok(session)
    }

    /// Envía bytes tecleados por el usuario.
    pub fn input(&self, bytes: &[u8]) {
        self.shared.mark_input(bytes);
        // Si el usuario estaba viendo el historial, volvemos al final.
        {
            let mut t = self.term.lock();
            if t.grid().display_offset() != 0 {
                t.scroll_display(Scroll::Bottom);
            }
        }
        self.shared.write(bytes);
    }

    pub fn paste(&self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            let clean = text.replace('\x1b', "");
            self.input(format!("\x1b[200~{clean}\x1b[201~").as_bytes());
        } else {
            let t = text.replace("\r\n", "\r").replace('\n', "\r");
            self.input(t.as_bytes());
        }
    }

    /// Pide un tamaño nuevo. Se aplica cuando lleva 150 ms sin cambiar, para no hacer que
    /// los programas se redibujen en cada fotograma mientras se arrastra un divisor.
    pub fn resize(&mut self, cols: u16, rows: u16, cell_w: f32, cell_h: f32) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        if (cols, rows) == self.size {
            self.pending_size = None;
            return;
        }
        match self.pending_size {
            Some((sz, since)) if sz == (cols, rows) => {
                if since.elapsed() < Duration::from_millis(150) {
                    self.ctx.request_repaint_after(Duration::from_millis(160));
                    return;
                }
            }
            _ => {
                self.pending_size = Some(((cols, rows), Instant::now()));
                self.ctx.request_repaint_after(Duration::from_millis(160));
                return;
            }
        }
        self.pending_size = None;
        self.shared.last_resize_ms.store(self.shared.now_ms(), Ordering::Relaxed);
        self.size = (cols, rows);
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: (cols as f32 * cell_w) as u16,
            pixel_height: (rows as f32 * cell_h) as u16,
        });
        *self.shared.window_size.lock().unwrap() = WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: cell_w as u16,
            cell_height: cell_h as u16,
        };
        self.term.lock().resize(TermSize::new(cols as usize, rows as usize));
    }

    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    pub fn is_exited(&mut self) -> bool {
        if self.shared.exited.load(Ordering::Relaxed) {
            return true;
        }
        if let Ok(Some(_)) = self.child.try_wait() {
            self.shared.exited.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// ¿Hay un programa (claude, copilot, vim…) en primer plano en lugar del propio shell?
    pub fn foreground_is_program(&self) -> bool {
        #[cfg(unix)]
        {
            match (self.master.process_group_leader(), self.pid()) {
                (Some(fg), Some(shell)) => fg as u32 != shell,
                _ => false,
            }
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Termina las actualizaciones sincronizadas (DEC 2026) que hayan caducado.
    pub fn tick_sync_timeout(&self) {
        let mut p = self.parser.lock().unwrap();
        if let Some(deadline) = p.sync_timeout().sync_timeout()
            && deadline <= Instant::now()
        {
            let mut t = self.term.lock();
            p.stop_sync(&mut *t);
        }
    }

    /// Texto de las últimas `n` líneas con contenido de la pantalla (ignorando el scroll del usuario).
    pub fn screen_tail(&self, n: usize) -> String {
        let t = self.term.lock();
        let grid = t.grid();
        let lines = grid.screen_lines();
        let cols = grid.columns();
        let mut rows: Vec<String> = Vec::with_capacity(lines);
        for l in 0..lines {
            let row = &grid[Line(l as i32)];
            let mut line = String::with_capacity(cols);
            for c in 0..cols {
                let ch = row[Column(c)].c;
                line.push(if ch == '\0' { ' ' } else { ch });
            }
            rows.push(line.trim_end().to_string());
        }
        let last = rows.iter().rposition(|r| !r.is_empty()).map(|i| i + 1).unwrap_or(0);
        let start = last.saturating_sub(n);
        let mut out = rows[start..last].join("\n");
        out.push('\n');
        out
    }

    pub fn clear_scrollback(&self) {
        let mut t = self.term.lock();
        t.grid_mut().clear_history();
        t.scroll_display(Scroll::Bottom);
    }

    /// Actualiza en segundo plano el directorio actual del shell (cada `every`).
    pub fn poll_cwd(&mut self, every: Duration) {
        if self.last_cwd_poll.is_some_and(|t| t.elapsed() < every) {
            return;
        }
        if self.cwd_poll_inflight.swap(true, Ordering::Relaxed) {
            return;
        }
        self.last_cwd_poll = Some(Instant::now());
        let Some(pid) = self.pid() else {
            self.cwd_poll_inflight.store(false, Ordering::Relaxed);
            return;
        };
        let slot = self.cwd.clone();
        let flag = self.cwd_poll_inflight.clone();
        thread::spawn(move || {
            if let Some(dir) = process_cwd(pid) {
                *slot.lock().unwrap() = Some(dir);
            }
            flag.store(false, Ordering::Relaxed);
        });
    }

    pub fn current_dir(&self) -> Option<PathBuf> {
        self.cwd.lock().unwrap().clone()
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }
}

impl Drop for TermSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// Directorio de trabajo de un proceso.
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        return std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = std::process::Command::new("lsof")
            .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .find_map(|l| l.strip_prefix('n'))
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
    }
}

pub fn display_dir(p: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = p.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) };
    }
    p.display().to_string()
}

/// Mini-tipo de error para no añadir dependencias.
pub mod anyhow_lite {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc9_message() {
        let mut s = OscScanner::default();
        let mut got = vec![];
        s.scan(b"hola\x1b]9;Claude needs your permission\x07fin", |m| got.push(m));
        assert_eq!(got, vec!["Claude needs your permission".to_string()]);
    }

    #[test]
    fn osc_split_across_chunks_and_st() {
        let mut s = OscScanner::default();
        let mut got = vec![];
        s.scan(b"\x1b]777;notify;Copilot;", |m| got.push(m));
        s.scan(b"Task complete\x1b\\", |m| got.push(m));
        assert_eq!(got, vec!["Copilot: Task complete".to_string()]);
    }

    #[test]
    fn osc9_progress_ignored_and_title_ignored() {
        let mut s = OscScanner::default();
        let mut got = vec![];
        s.scan(b"\x1b]9;4;1;50\x07\x1b]0;my title\x07", |m| got.push(m));
        assert!(got.is_empty());
    }
}
