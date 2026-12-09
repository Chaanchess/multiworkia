# MultiWorkIA

Terminal con pestañas escrita en Rust para tener **varias sesiones de Claude Code o GitHub Copilot CLI** trabajando a la vez, cada una en su proyecto, su espacio de trabajo o su worktree. (Antes se llamaba *Cafetera*.)

## Qué hace

- **Pestañas** con una terminal real cada una (motor de Alacritty), colores, historial, selección y copiar/pegar.
- **Espacios de trabajo**: agrupa varias carpetas (por ejemplo app + backend + librería). El agente arranca en la principal y recibe acceso a las demás con `--add-dir`. También puedes añadir una carpeta a una sesión abierta (clic derecho en la pestaña → *Añadir carpeta a esta sesión…*).
- **Worktrees por sesión** 🌿: abre un agente en una rama y una copia de trabajo aparte (en `<repo>-worktrees/` junto al repo), también para todos los repos de un espacio a la vez. Al terminar: **Fusionar en la rama base** o **Eliminar worktree** (con o sin la rama).
- **Avisos** cuando una pestaña **termina** o **necesita tu aprobación**: icono en la pestaña, notificación de macOS con sonido, rebote del Dock, aviso en la app y contador en el título.
- **Panel de cambios** (⌘E) de todos los repos de la pestaña:
  - el diff se actualiza cada 3 s;
  - preparar (＋) o quitar (−) archivos, **descartar** cambios (↺, con confirmación) y **commit** con mensaje (si no has preparado nada, hace commit de todo);
  - historial de commits, `CHANGELOG` y un **editor** con resaltado de sintaxis.
- **Pantalla dividida** (⌘D): dos pestañas a la vez, una al lado de la otra, con divisor arrastrable (doble clic = mitad y mitad). Clic derecho en otra pestaña → *Ver al lado de la pestaña actual*.
- **Abrir en VS Code**: los archivos del panel se abren en VS Code dentro de la ventana de su proyecto.
- **☕** lanza o para `caffeinate -d`.
- **Paleta de comandos** (⌘P), renombrar, duplicar y reiniciar pestañas, y **restaurar la sesión** al abrir (Claude con `claude --continue`, Copilot con `copilot --continue`).

## Instalar o actualizar (macOS)

Descomprime el zip en Descargas y ejecuta en Terminal:

```bash
cd ~/Downloads/multiworkia && bash scripts/instalar-macos.sh
```

El script instala lo necesario (herramientas de Xcode y Rust) si falta, compila y cierra Cafetera/MultiWorkIA si están abiertas. Después **desinstala Cafetera**, copia `MultiWorkIA.app` a Aplicaciones y la abre. La primera compilación tarda unos minutos.

Tu configuración y tus pestañas de Cafetera pasan solas a MultiWorkIA la primera vez que se abre.

Recomendado: `brew install terminal-notifier`, para que al pulsar un aviso se abra MultiWorkIA.

## Atajos

| Atajo | Acción |
|---|---|
| ⌘T | Nueva terminal: pregunta dónde (Enter = carpeta actual). Configurable en Ajustes |
| ⌘⇧1 / ⌘⇧2 | Nuevo Claude / nuevo Copilot (pregunta dónde) |
| ⌘D | Pantalla dividida con la pestaña anterior / quitarla |
| ⌘⇧R | Revisar una pull request |
| ⌘W | Cerrar pestaña (pide confirmación si hay un agente abierto) |
| ⌘1…⌘8, ⌘9 | Ir a la pestaña N / a la última |
| ⌘⇧] / ⌘⇧[ , Ctrl+Tab | Pestaña siguiente / anterior |
| **⌘J** | **Saltar a la siguiente pestaña que te necesita** |
| ⌘E | Panel de cambios, commits y editor de la pestaña actual (cada pestaña recuerda el suyo) |
| ⌘P | Paleta: pestañas, proyectos, espacios, worktrees y acciones |
| ⌘K | Limpiar el historial de la terminal |
| ⌘+ / ⌘- / ⌘0 | Tamaño de letra |
| ⌘, | Ajustes |
| ⌘S | Guardar en el editor |
| ⇧Enter | Nueva línea en Claude/Copilot sin enviar |

Arrastra una pestaña para cambiarla de sitio (o clic derecho → ◀ Mover / Mover ▶). Debajo del título de cada pestaña se ve su rama de git; el botón «Cambios N» muestra siempre el número de cambios.

## Revisar pull requests (⌘⇧R)

1. Menú **+ → 🔍 Revisar pull request…**, ⌘⇧R, o desde el selector de pestaña nueva (⌘T). Si tienes la URL copiada, se rellena sola.
2. Pega la URL de la PR (GitHub, Bitbucket Cloud/Server, GitLab o Azure DevOps). MultiWorkIA detecta repo y número y busca tu clon local en las carpetas de proyectos (por defecto `~/proyectos`; configurable en Ajustes). Si no lo encuentra, puedes elegir la carpeta o clonarlo.
3. Descarga la PR en la rama `review/pr-<id>`, por defecto en un **worktree de revisión** (`<repo>-worktrees/review-pr-<id>`), sin tocar tu copia de trabajo. En Bitbucket Cloud indica la rama origen de la PR.
4. **Si el proyecto tiene agente revisor** de Copilot (`.github/agents/*.agent.md` que hable de review/revisión de PRs), lanza `copilot --agent <id>` con la instrucción de revisar la PR.
5. **Si no lo tiene**, Claude crea en tu copia del repo `.github/agents/pr-reviewer.agent.md`, las skills (`.github/skills/…`) y `copilot-instructions.md`. Cuando termina, MultiWorkIA pasa la revisión a Copilot con ese agente automáticamente. Esos archivos quedan sin commit para que los revises.
6. Siempre se exige un **informe local antes de comentar nada en la PR**, y no se publica ningún comentario sin tu confirmación. Si el agente no define ruta propia, el informe va a `.pr-reviews/PR-<id>.md` en tu copia principal (excluido de git). MultiWorkIA avisa cuando aparece; ábrelo con clic derecho en la pestaña → *Abrir informe de la PR*.
7. Al acabar, borra el worktree desde el panel de cambios (*Eliminar worktree…*).

## Espacios de trabajo y worktrees

- **Crear un espacio**: menú **+** → *Gestionar espacios…* (o ⌘P → «Gestionar espacios»). Añade las carpetas; la marcada con ★ es la principal.
- **Abrir**: menú **+** → *Espacios de trabajo* → nombre del espacio → Terminal, Claude, Copilot, o «… en worktree nuevo».
- **Worktree de la pestaña actual**: menú **+** → *🌿 En worktree nuevo*. Eliges el nombre de la rama (por defecto `ia/claude-MMDD-HHMM`) y con qué agente abrirlo.
- **Al terminar**: en el panel de cambios, haz commit en el worktree y pulsa *Fusionar en main/master*. Para la fusión, el repo principal debe estar en la rama base y sin cambios pendientes; si hay conflictos, no se toca nada. Luego, *Eliminar worktree…*.
- En un worktree nuevo no existen `node_modules`, `Pods`, etc.: instala las dependencias ahí si las necesitas.

## Cómo detecta «terminado» y «necesita aprobación»

1. **Campana y notificaciones del programa** (BEL, OSC 9/777/99). Para Claude Code, pulsa en *Ajustes* «Activarlo en ~/.claude/settings.json», o añade `"preferredNotifChannel": "terminal_bell"` a ese archivo.
2. **Texto en pantalla**: diálogos de permiso (`Do you want to proceed?`, `❯ 1. Yes`…) y el indicador `esc to interrupt`. Los patrones se pueden editar en *Ajustes → Detección*.
3. **Actividad**: comandos largos en terminales normales.

## Configuración

`~/Library/Application Support/multiworkia/config.json` — se edita desde *Ajustes* (⌘,): shell, agentes (comando, comando para reanudar y parámetro de carpetas extra), sonidos, detección, espacios de trabajo y restauración de sesión.

## Desarrollo

```bash
cargo run            # ejecutar en modo desarrollo
cargo test           # tests (incluye PTY real con agente simulado, y git/worktrees con repos temporales)
bash scripts/instalar-macos.sh   # compilar e instalar la versión actual
```

```
src/
  main.rs            arranque (eframe/egui)
  app.rs             pestañas, lanzador, espacios, worktrees, atajos, avisos, ☕, paleta y ajustes
  attention.rs       detector de "trabajando / terminado / necesita aprobación"
  changes.rs         panel multi-repo: diff, stage/descartar/commit, worktrees, commits, editor
  git.rs             llamadas a git, worktrees y parseo de diffs
  pr.rs              revisión de PRs: URL, clon local, agente revisor, worktree e instrucciones
  caffeine.rs · notify.rs · config.rs · theme.rs
  term/              PTY + emulador, pintado, teclado
```
