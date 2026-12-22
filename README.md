# ❯ claunch

**El centro de mando de tus agentes de código en Windows y Linux.** Claude Code,
Codex, opencode, Antigravity y Pi: todas tus sesiones, de todos tus repos, en una
sola pantalla. Ábrelas en un clic con el agente que quieras, mira cuáles están
trabajando ahora mismo, cuánto te queda en el plan de cada agente y pasa una
conversación de un agente a otro sin perder el hilo.

[![ci](https://github.com/Musul/claunch/actions/workflows/ci.yml/badge.svg)](https://github.com/Musul/claunch/actions/workflows/ci.yml)
![Windows 10/11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6)
![Linux x86_64](https://img.shields.io/badge/Linux-x86__64-FCC624)
![Rust](https://img.shields.io/badge/hecho%20en-Rust-B7410E)

![claunch: repos, sesiones recientes de varios agentes y sets, con los límites de cada agente y las sesiones en vivo arriba](docs/img/home.png)

## Instálalo en un comando

**Windows**: abre PowerShell y pega:

```powershell
irm https://raw.githubusercontent.com/Musul/claunch/main/install.ps1 | iex
```

**Linux**: abre una terminal y pega:

```bash
curl -fsSL https://raw.githubusercontent.com/Musul/claunch/main/install.sh | sh
```

Listo: abre una terminal nueva y escribe `claunch` (en Windows también tienes el
perfil **claunch** de Windows Terminal). Para actualizar, vuelve a ejecutar el
mismo comando o escribe `claunch update`.

### Qué hace en Windows

1. Revisa Git for Windows y Windows Terminal y ofrece instalar lo que falte
   (winget).
2. Descarga `claunch.exe` de la última versión publicada y **verifica su SHA-256**
   antes de instalar nada.
3. Mira qué agentes tienes. Basta con uno; si no hay ninguno, te ofrece los
   cinco y instala el que elijas con su instalador oficial.
4. Lo copia a `%USERPROFILE%\.local\bin`, lo añade a tu PATH y crea los perfiles
   «claunch» y «claunch · Git Bash» en Windows Terminal, con el esquema de
   colores «claunch». Si venías de una versión anterior, renombra en el
   `settings.json` de Windows Terminal el perfil «Claude · Git Bash» (solo ese
   nombre, con copia de seguridad `settings.json.bak-claunch-perfil-<fecha>`) y
   avisa si `defaultProfile` o alguna acción lo siguen nombrando por el nombre
   viejo; un `wt_profile` con ese nombre en `config.toml` pasa a su GUID. El
   esquema antiguo «Claude Warm» se sigue definiendo, igual que «claunch».

> ¿Prefieres compilarlo tú? Desde un clon:
> `powershell -ExecutionPolicy Bypass -File .\install.ps1` (usa la release
> publicada o, con `CLAUNCH_FROM_SOURCE=1`, compila con `cargo`).

### Qué hace en Linux

Revisa tmux, descarga el binario estático para x86_64 (funciona en cualquier
distribución), **verifica su SHA-256**, mira qué agentes tienes (si no hay
ninguno, te ofrece los cinco e instala el que elijas) y lo deja en
`~/.local/bin`; si esa carpeta no está en tu `PATH`, ofrece añadirla a
`~/.bashrc` o `~/.zshrc`. En otras arquitecturas (ARM) compila con `cargo`.
Desde un clon: `sh install.sh`.

Dónde se abren las sesiones en Linux:

| Si claunch corre… | Pestaña nueva / set en pestañas | Set en paneles | Ventana nueva |
|---|---|---|---|
| **dentro de tmux** (recomendado) | ventana de tmux | paneles en una ventana (`tiled`) | ventana de tmux |
| en un escritorio, sin tmux | ventana del emulador | una ventana por sesión | ventana del emulador |
| por SSH, sin tmux | solo «Esta terminal» | — | — |

El emulador se elige solo: `general.terminal` si lo configuras, luego
`$TERMINAL`, el del escritorio (GNOME Terminal, Konsole, Xfce Terminal, MATE
Terminal) y después `x-terminal-emulator`, kitty, Alacritty, WezTerm, Ghostty,
foot, Terminator o xterm. En Linux no hay opción de shell: la sesión arranca con
`/bin/sh` y, si `keep_shell_open = true`, al salir del agente queda tu `$SHELL`.
Para Kitty con tmux, configura `terminal = ["kitty", "tmux"]`: fuera de tmux
abre Kitty conectada a una sesión tmux de claunch; dentro de tmux reutiliza la
sesión actual. En el editor de sets, los paneles admiten cuadrícula, columnas,
filas, panel principal a la izquierda o arriba; puedes ajustar su tamaño y
reordenar las sesiones para elegir cuál ocupa el panel principal.

### Opciones del instalador

Variables de entorno, iguales en Windows y Linux: `CLAUNCH_VERSION=v0.2.0`
(versión concreta), `CLAUNCH_FROM_SOURCE=1` (compilar), `CLAUNCH_YES=1` (sin
preguntas; no elige agente por ti: si no tienes ninguno, solo te los lista),
`CLAUNCH_DRY_RUN=1` (probar sin instalar). En Linux van delante de
`sh`: `curl -fsSL … | CLAUNCH_YES=1 sh`.

## Agentes compatibles

claunch trabaja con los agentes que encuentre instalados; no hace falta tenerlos
todos. `claunch agents` dice cuáles ve, con qué ejecutable los lanza y cuántas
sesiones tiene cada uno.

| Agente | Ejecutable | Sesiones que lista | Reanudar | Fork | Al abrir puedes elegir |
|---|---|---|---|---|---|
| **Claude Code** | `claude` | CLI, VS Code y Desktop | `claude -r <id>` | ✓ | modelo, permisos, nombre, worktree |
| **Codex** | `codex` | CLI, VS Code y aplicación | `codex resume <id>` | ✓ | modelo, aprobación y sandbox |
| **opencode 2.x** | `opencode` | las de su base de datos | `opencode --session <id>` · `opencode mini --model …` | — | modelo (con `mini`), permisos (`--auto`) |
| **Antigravity** | `agy` | CLI, aplicación e IDE | `agy --conversation <id>` | — | modelo, modo de permisos |
| **Pi** | `pi` | las de `~/.pi/agent/sessions` | `pi --session <archivo>` | ✓ | modelo, herramientas, nombre |

Con todos funcionan los límites de uso (`u`), «Continuar en…» (`c`), la
búsqueda en los prompts (`/`), los predeterminados por agente y la marca de
sesiones abiertas fuera de claunch (`ext`), cada uno hasta donde deja el
agente. Lo que es solo de Claude Code: el mapa de mensajes entre sesiones, los
subagentes activos, el estado «espera tu respuesta» y el bypass global de
permisos.

> **Codex no está probado en real** con esta versión: en el equipo donde se
> desarrolla no hay sesiones de Codex recientes, así que sus límites, su
> traspaso y su detección fuera de claunch solo se han probado con datos
> inventados con la forma de los suyos.

Detalles de cada agente (qué se lee, qué flags se usan y qué no se puede hacer):
[docs/agentes.md](docs/agentes.md).

## Por qué claunch

| | |
|---|---|
| **Todas tus sesiones, ordenadas** | De los cinco agentes y de todas sus superficies (CLI, VS Code, aplicación de escritorio), agrupadas por repo y con la más reciente arriba. Título, agente, rama, PR y último prompt de un vistazo. |
| **El agente que quieras, donde quieras** | En cada repo, `⇥` elige con qué agente se abre la sesión nueva, con su modelo y permisos predeterminados (`ctrl+s` en las opciones los guarda). Las existentes se reanudan con el suyo y con sus propias opciones (modelo, permisos, fork si lo admite). El modelo se elige de un selector que combina opciones fijas, catálogo local, historial y sugerencia. |
| **Los límites de todos tus agentes** | En la cabecera, cada agente con su porcentaje más apurado (o su consumo de hoy si no tiene límites); `u` abre el detalle con cada ventana y su hora de reinicio. Sin abrir `/usage` en cada uno. |
| **Idioma fijado** (`L`) | Configura locale, exigencia e instrucción de idioma; se aplica al arrancar Claude/Pi/Codex CLI, en traspasos manuales y como prompt de cada turno en el chat central. La traducción opt-in de respuestas del chat con Google se activa con una clave en el entorno, nunca guardada en `config.toml`; `v` en el chat alterna original y traducción. |
| **Chat central** (`i`) | Codex, Claude Code y OpenCode integrados en la propia TUI: conversaciones, envío de mensajes, herramientas y comandos con salida acotada, permisos de Codex, historial al reabrir, traducción opt-in y visor de salida de terminal (`l`). Pi y Antigravity se abren en su terminal. `i` en Inicio, Recientes o un repo abre o crea el chat. |
| **Continuidad por umbrales** (opt-in) | Políticas por arnés en `config.toml`, apagadas por defecto: la vista de límites muestra estado, ventana, umbrales y destinos, y la TUI avisa una vez por transición. En esta entrega solo avisa; la transferencia automática se integrará con Agent Intercom. |
| **Integraciones opt-in** (`I`) | Agent Intercom local/remoto e instalación en agentes con instantánea y reversión; interruptores opt-in apagados por defecto para aprobación automática en segundo plano y aviso wake PTY; provisión de sets en el hub local con tokens `aim_…` por sesión vía `CLAUNCH_INTERCOM_SET_TOKEN` (nunca en argv/logs). |
| **Continuar en otro agente** (`c`) | ¿Se acabó la cuota o quieres otra opinión? Exporta la conversación a un Markdown y abre una sesión nueva de otro agente (o del mismo, limpia) que arranca leyéndola. |
| **Busca en lo que pediste** (`/`) | El filtro encuentra una sesión por cualquier prompt que le escribiste, no solo por su título, y enseña el trozo donde está. |
| **Qué está pasando ahora** | Junto a las sesiones activas, cuántas están **trabajando** y cuántas **esperan tu respuesta**. Cada sesión muestra su estado en la lista, también las que abriste fuera de claunch (`ext`). |
| **Mapa de sesiones** (`m` / `M`) | Un grafo de quién habla con quién: sesiones vivas de esta máquina, subagentes activos y los mensajes viajando en vivo del emisor al receptor. `m` abre el mapa del set seleccionado y `M` el mapa general; `g` vuelve del mapa de un set al general. |
| **Tu espacio de trabajo en un comando** | *Sets*: abre varias sesiones de golpe, de uno o de varios agentes, en pestañas, paneles divididos o ventanas. Cada entrada puede anclarse a una rama local con su propio worktree y designarse como principal del set. `claunch open "Mi proyecto"` desde cualquier sitio. |
| **Sin pisar historiales** | Si la sesión ya está abierta, te ofrece abrirla como *fork* (si el agente sabe bifurcar) o continuarla en otro agente. Con Claude lo detecta en cualquier terminal o en VS Code; con los demás, si la abrió claunch, si se ve abierta fuera (`ext`) o si tuvo actividad en los últimos 90 s. |
| **Rápido** | Escrito en Rust, índice incremental: arranca al instante aunque tengas miles de sesiones. |

### El mapa de sesiones

Pulsa `m` para ver las sesiones del set seleccionado o `M` para abrir el mapa
general; `g` cambia de un mapa de set al general. Verás qué sesiones están
conectadas, cuáles trabajan y por dónde viajan los mensajes ahora mismo. A la
derecha, el detalle de la sesión elegida: con quién habla, cuántos mensajes y
hace cuánto. Las fichas usan bordes y acentos por estado e incluyen el número de
conexiones; con dos o tres sesiones se agrupan cerca del centro en vez de
ocupar extremos opuestos del mapa. Los mensajes entre sesiones son de Claude
Code; las sesiones de otros agentes aparecen cuando están abiertas.

![Mapa de sesiones: fichas por sesión, conexiones y mensajes en vivo](docs/img/map.png)

### Sets: tu espacio de trabajo en un comando

![Editor de sets con vista previa de paneles](docs/img/sets.png)

Al editar un set, claunch muestra una estimación del contexto por sesión y del
total acumulado: archivos de instrucciones (`CLAUDE.md` y equivalentes), metadatos
del catálogo de skills y servidores MCP configurados. Las skills completas se
cuentan aparte como contenido bajo demanda. MCP usa una reserva aproximada por
servidor; claunch no inicia los servidores para leer sus herramientas. Es una
estimación local (≈1 token por 3,5 caracteres), no incluye prompt base ni
historial y puede variar según el agente/modelo.

Cada entrada del set puede anclarse a una rama local: selecciona la entrada y
pulsa `b`. El selector consulta las ramas del repo y permite buscarlas con `/`;
al abrir el set, claunch usa o prepara un worktree para esa rama sin cambiar el
checkout principal. Las conversaciones existentes conservan su rama detectada y
el selector evita reanudarlas si la conversación indica otra rama.

En el editor, selecciona una entrada y pulsa `p` para designarla principal del
set (se muestra con `★ principal` y se guarda como `lead = true`). Como máximo
hay un principal explícito por set.

### Chat central (`i`)

`i` abre el chat central: a la izquierda, las conversaciones abiertas y las
sesiones del catálogo; a la derecha, el historial, el compositor y el estado de
procesos y comandos. Codex usa su App Server (`codex app-server`), Claude Code
su CLI `--print` con `stream-json` y OpenCode `opencode run --format json` un
proceso por turno. Pi y Antigravity siguen abriéndose en su terminal.

- **Aprobaciones**: Codex permite aceptar (`a`) o rechazar (`d`) sus solicitudes
  desde la vista. Claude Code usa `--permission-prompts none`: las acciones que
  requieren aprobación interactiva se deniegan y se resuelven abriendo la
  sesión en la terminal. OpenCode no muestra formularios de permiso en el chat;
  si su modo necesita interacción, se resuelve en su terminal.
- **Modelo**: al crear un chat se elige con el mismo selector de las opciones
  (catálogo local consultado en segundo plano, modelos vistos en sesiones
  recientes y sugerencia del agente).
- **Ejecuciones**: los comandos observados se muestran con su estado, código de
  salida cuando existe y salida reciente acotada a 64 KiB; se guardan en SQLite
  con retención de 30 días (100 por sesión, 1 000 en total) y se rehidratan al
  reabrir. Claude no publica el código de salida numérico de Bash.
- **Salida de terminal (`l`)**: abre el visor del log PTY local de la sesión
  (`r` actualiza, `↑↓`/`PgUp`/`PgDn` desplazan, `Esc` vuelve). La captura PTY es
  solo Unix; en Windows el visor lo avisa.
- **Traducción**: con `[language] auto_translate = true`, un locale y
  `CLAUNCH_GOOGLE_TRANSLATE_API_KEY`, las respuestas del asistente se traducen
  al terminar el turno; `v` alterna entre original y traducción. Desactivada por
  defecto. Detalles y limitaciones en [docs/chat.md](docs/chat.md).

### Abrir con opciones

Destino, shell, agente, reanudar o fork, modelo y permisos, con el comando
resultante (`claude …`, `codex …`) a la vista antes de abrir. En una sesión
nueva, modelo y permisos empiezan en los predeterminados del agente y `ctrl+s`
guarda los que elijas como predeterminados. El campo de modelo es un selector:
ofrece las opciones fijas del agente, los modelos que descubre su catálogo local
en segundo plano y los vistos en sesiones recientes.

![Modal de opciones de una sesión nueva, con ctrl+s para guardar los predeterminados](docs/img/options.png)

### Límites de todos los agentes

La cabecera enseña cada agente instalado con su ventana más apurada (`claude
61%`) o, si no tiene límites, su consumo de hoy (`pi 0,7M · 74M · $0,42 hoy`).
`u` abre el detalle: todas las ventanas con su barra y su hora de reinicio, el
desglose del consumo y de dónde sale cada dato. Cada agente se lee de lo que
deja en tu equipo siempre que se puede; qué se consulta y cuándo, en
[docs/limites.md](docs/limites.md). Las políticas opt-in de continuidad por
umbral (apagadas por defecto) se describen en
[docs/continuidad.md](docs/continuidad.md).

![Panel de límites con las ventanas de cada agente](docs/img/limits.png)

### Continuar en otro agente

`c` sobre una sesión exporta la conversación entera a un Markdown (mensajes,
respuestas y una línea por herramienta) y abre una sesión **nueva** del agente
que elijas, en la misma carpeta, con un primer prompt que se envía solo y le
pide leerla. Puede ser el mismo agente, para seguir con el contexto limpio. La
sesión de origen queda marcada `→ continuada en codex` y la nueva `↪ desde
claude`. Detalles en [docs/traspaso.md](docs/traspaso.md).

![Modal «Continuar en…»](docs/img/handoff.png)

> Las capturas usan datos de ejemplo: `claunch demo` abre la interfaz con
> ese mismo equipo ficticio, sin tocar nada real.

## Uso

```bash
claunch                      # la interfaz
claunch open "Mi proyecto"   # abre un set sin interfaz
claunch agents               # agentes detectados: ejecutable, datos y sesiones (--json para scripts)
claunch sessions --json      # sesiones, repo, rama y estado (--harness / --repo / --limit)
claunch sets --json          # sets configurados; solo lectura
claunch supervisor status    # estado del supervisor local
claunch supervisor start     # lo inicia en segundo plano
claunch supervisor stop      # lo cierra sin borrar sus eventos
claunch preflight --binary RUTA   # comprobaciones aisladas de un binario candidato
claunch preflight --binary RUTA --json
claunch usage                # límites y consumo de hoy de todos los agentes (--agy pregunta también a Antigravity)
claunch usage --json         # lo mismo en JSON, un objeto por agente (formato nuevo de la 0.5: docs/limites.md)
claunch demo                 # la interfaz con datos de ejemplo (para mostrarla)
claunch bypass status        # estado del bypass global de permisos de Claude
claunch bypass on --yes      # activa permissions.defaultMode = bypassPermissions
claunch bypass off
claunch update               # última versión publicada en GitHub: descarga, verifica SHA-256 e instala
claunch update --check       # solo dice si hay una versión nueva
claunch update --version v0.5.0   # instala o reinstala una release concreta
claunch setup                # reinstala el ejecutable (y en Windows, los perfiles de Windows Terminal)
claunch setup --uninstall    # borra los perfiles de Windows Terminal
```

`claunch sessions --json` y `claunch sets --json` permiten consultar sesiones,
sets y arneses desde scripts o agentes sin abrir la interfaz. El supervisor Unix
conserva eventos de proceso aunque cierres la interfaz; consulta el alcance
actual en [docs/supervisor.md](docs/supervisor.md).

Antes de instalar un binario candidato, `claunch preflight` ejecuta
comprobaciones CLI locales en un HOME y directorio de datos temporales, con
salida `PASS`/`FAIL`/`SKIP` y sin instalar ni abrir sesiones reales; el detalle
está en [docs/preflight.md](docs/preflight.md).

`claunch update` usa las mismas variables que los instaladores:
`CLAUNCH_REPO=owner/repo` (fork), `CLAUNCH_VERSION=vX.Y.Z` (versión concreta) y
`CLAUNCH_DOWNLOAD_URL=https://…` (espejo con el binario y su `.sha256`). Si
GitHub limita las peticiones anónimas, respeta `GH_TOKEN` o `GITHUB_TOKEN`. No
instala versiones anteriores a la tuya salvo con `--force` o `--version`; si tu
binario es de desarrollo y va por delante de la última release, lo dice y no
toca nada.

### Pantallas

| Pantalla | Qué muestra |
|---|---|
| Inicio | Repositorios, Recientes (sesiones de todos los agentes y superficies) y Sets. Arriba, los límites de cada agente y las sesiones en vivo |
| Repo | «Nueva sesión» siempre primero (con el agente elegido) y luego sus sesiones, más recientes primero; `i` abre o crea el chat |
| Chat central (`i`) | Conversaciones abiertas y sesiones; chat integrado para Codex, Claude y OpenCode, estado de procesos y comandos, traducción opt-in y vuelta al historial |
| Mapa (`m` / `M`) | `m` abre el mapa de sesiones activas del set seleccionado y sus conexiones; `M` abre el mapa general y `g` cambia al general. Última hora, 24 h o 7 días (`t` cambia), detalle de estado, subagentes y mensajes por conexión |
| Set | Nombre, diseño (pestañas / paneles / ventanas), entradas (con su rama anclada y principal), vista previa del diseño y estimación de contexto |

### Teclas

`↑↓`/`jk` mover · `⏎` abrir · `o` abrir con opciones (`ctrl+s` dentro: guardar
modelo y permisos como predeterminados) · `⇥`/`←→`/`1 2 3` panel · `⇥` en un
repo: agente de «Nueva sesión» · `/` filtrar (⏎ abre) · `u` límites de todos los
agentes · `i` chat central · `L` idioma · `I` integraciones opt-in · `c`
continuar la sesión en otro agente · `m` mapa del set seleccionado
· `M` mapa general · `n` nuevo set · `e` editar set · `d` borrar ·
`a` añadir sesión al set · `b` anclar rama · `p` principal del set · `⇧↑↓`
reordenar · `B` bypass global de Claude · `r` reescanear · `?` ayuda · `q`
salir. En el mapa de un set, `g` cambia al mapa general. En el chat: `↑↓`
elige sesión o conversación, `⏎` abre o envía, `n` nuevo chat, `i` abre la
sesión en el chat, `o` la abre en su terminal, `l` muestra la salida de
terminal, `v` alterna original/traducción, `a`/`d` aprueban o rechazan permisos
de Codex, `Ctrl+Enter` agrega línea, `Ctrl+X` o `Ctrl+C` interrumpe el turno y
`Esc` vuelve. En el visor de salida (`l`): `r` actualiza, `↑↓`/`PgUp`/`PgDn`
desplazan y `Esc` cierra. Ratón: click, doble click y rueda.

### Filtrar y buscar en los prompts

`/` filtra la lista que tienes delante: en Recientes, todas las sesiones; en la
pantalla de un repo, las suyas. Busca en el título, el repo, la rama, el nombre
del agente y **en todo lo que le pediste a cada sesión**, sin distinguir
mayúsculas ni tildes. Cada palabra puede estar en cualquiera de esos sitios
(`codex postgres`: sesiones de Codex en las que hablaste de Postgres). Si una
sesión aparece solo por un prompt, su segunda línea enseña el trozo donde está
la palabra. Repositorios busca solo nombres y rutas; no hay búsqueda global.

Los prompts salen de un índice propio, `prompt-index.json` en la carpeta de
datos, que claunch construye en segundo plano (la primera vez tarda un poco con
historiales grandes: hasta que termina, el filtro busca en lo que ya ha leído).
Guarda solo tus prompts, tal como los escribiste (para buscar sin mayúsculas ni
tildes los pliega en memoria), como mucho 256 KB por sesión, y se poda al
borrarse las sesiones. En `claunch demo`, prueba `/idempotencia` en Recientes.

### Estados en vivo

| Icono | Estado |
|---|---|
| `▝` (animado) | Trabajando: el agente está procesando un turno |
| `◐` | Espera tu respuesta o un permiso (solo Claude Code) |
| `●` | Abierta e inactiva |
| `ext` | Junto al icono: abierta fuera de claunch, vista por su proceso |
| `○` | Cerrada (en el mapa) |
| `◇` | Sesión de otra máquina (en el mapa) |

La animación de «trabajando» se elige con `spinner` en `[general]`:
`cuadrante` (`▖ ▘ ▝ ▗`, la de por defecto), `braille` (`⠋ ⠙ ⠹ ⠸ …`), `pulso`
(`· ∙ • ● • ∙`) o `clasico` (`· ✢ ✳ ✶ ✻ ✽`, ida y vuelta, la de Claude Code). Los
iconos fijos de «trabajando» usan un fotograma de la elegida.

En la segunda línea de una fila, `→ continuada en codex` y `↪ desde claude`
marcan las sesiones unidas por un traspaso (`c`), cada agente en su color.

De dónde salen:

- **Claude Code** publica cada proceso (CLI, VS Code y Desktop) en
  `~/.claude/sessions/<pid>.json`, con su estado; claunch valida que el proceso
  siga vivo. Por eso ve también las sesiones abiertas fuera de claunch.
- **Los demás agentes** no publican sus procesos. claunch sabe que una sesión
  está abierta cuando la abrió él (deja un aviso mientras vive el proceso) y,
  si la abriste tú en otra terminal, cuando su proceso la nombra sin dudas: el
  proceso tiene bloqueado el archivo de esa sesión (Codex, Antigravity) o se
  lanzó con su id (`opencode -s <id>`, `agy --conversation <id>`,
  `pi --session-id <id>`…). Esas llevan la marca `ext`; con dudas no se marca
  nada. Si trabaja se deduce de lo último que el agente guardó en su historial;
  «espera un permiso» no se distingue. Qué se detecta en cada sistema y por qué
  hay huecos: [docs/sesiones-externas.md](docs/sesiones-externas.md).

### Opciones al abrir (`o`)

Destino (pestaña nueva, ventana nueva o esta terminal), shell (solo Windows:
Git Bash por defecto, PowerShell o CMD), agente (sesiones nuevas), modo
(reanudar o fork), modelo, permisos y, para sesiones nuevas, nombre y worktree.
Solo aparecen las opciones que el agente admite. Muestra el comando resultante
antes de abrir.

**Predeterminados por agente**: el modelo y los permisos con los que claunch
abre las sesiones **nuevas** de cada agente (con `⏎` en «Nueva sesión», en las
entradas de un set que abren una sesión nueva y al continuar en otro agente).
Se guardan con `ctrl+s` en las opciones de una sesión nueva, o a mano en
`[harness.<id>]` (ver Configuración). En esas opciones, modelo y permisos
empiezan en los predeterminados, y la opción en blanco dice
«predeterminado (opus)»: elegirla es seguirlo. Al reanudar o bifurcar una
sesión no se aplican: sigue con su modelo y sus permisos.

## Privacidad y seguridad

- **Solo lectura**: claunch lee el historial que cada agente guarda en tu equipo
  (archivos `.jsonl` y bases SQLite, estas abiertas en solo lectura) para sacar
  título, carpeta, fecha y prompts. No modifica esos datos ni ejecuta los
  agentes para listar sesiones. Al leer una base, SQLite puede dejar junto a
  ella sus archivos auxiliares (`-shm`, `-wal`). La única credencial que lee es
  el token de Claude Code para sus límites (siguiente punto); de los demás
  agentes no abre ninguna.
- **Límites**: local primero, red solo si hace falta. Codex y Pi se leen de sus
  historiales y el consumo de opencode de su base, sin red. Para Claude, claunch
  lee el token OAuth que Claude Code guarda en `~/.claude/.credentials.json` y
  consulta `api.anthropic.com/api/oauth/usage` (lo mismo que hace `/usage`) una
  vez por minuto, compartida entre todas las ventanas de claunch (la última
  lectura, sin token, queda en `usage.json`, en la carpeta de datos de
  claunch). El token solo vive en memoria durante la consulta: nunca se
  escribe, se registra ni se muestra, y claunch no lo renueva (si venció, abre
  `claude` y se renueva solo). Si la API pide esperar (429), claunch espera lo
  indicado y muestra el último dato atenuado. Es un endpoint no documentado: si
  cambia, la fila lo avisa y el motivo queda en el log. El porcentaje de
  opencode se lo pregunta al propio opencode (`opencode api`, con sus
  credenciales y su red; cada consulta deja una línea en su log) y el de
  Antigravity a `agy`, **solo** cuando pulsas `r` en el panel. Para apagarlo
  todo: `show_usage = false`. Detalle en [docs/limites.md](docs/limites.md).
- **Traspasos** (`c`): el Markdown con la conversación completa va a
  `handoff/<token>/` en la carpeta de datos de claunch (en Linux, carpeta 0700
  y archivo 0600) y se borra solo a los 30 días. El registro que dibuja las
  marcas de las filas guarda solo identificadores, agentes y fechas. opencode
  copia el primer prompt en su log (el modal lo avisa).
- **Índice de prompts**: `prompt-index.json` en la carpeta de datos guarda tus
  prompts (no las respuestas) para el filtro `/`; en Linux, 0600. También van
  en 0600 el índice de sesiones (`index.json`, con el primer y el último prompt
  de cada una) y un `claunch.log` nuevo (puede citar títulos de sesión).
- **Sesiones fuera de claunch**: para verlas, claunch lee la lista de procesos
  y, de los de los agentes, su línea de comandos y su carpeta. Lo clasifica en
  memoria y lo suelta: no se guarda en disco ni en el log (puede llevar un
  prompt o una clave).
- **Mapa**: se construye solo con archivos locales (`~/.claude/projects/*.jsonl`
  y `~/.claude/sessions/`). Del contenido de los mensajes entre sesiones no se
  guarda nada: solo quién habló con quién y cuándo.
- **Chat central**: las ejecuciones de comandos observadas se guardan en
  `runtime/supervisor.sqlite3` (comando saneado y salida reciente hasta 64 KiB),
  con retención de 30 días; tus mensajes se envían al CLI del agente que elijas
  y los historiales se leen de sus almacenes locales. La traducción solo hace
  red si activas `auto_translate` y configuras la clave de Google en el entorno.
- **Actualizaciones** (`claunch update`): consulta `api.github.com` para ver la
  última release publicada y descarga el binario de tu plataforma y su `.sha256`
  desde GitHub (o desde `CLAUNCH_DOWNLOAD_URL` si lo indicas); el SHA-256 se
  verifica antes de sustituir `~/.local/bin/claunch`. No envía nada tuyo: solo
  la petición de descarga.
- Ninguna otra conexión de red. Los archivos `.key` de `~/.claude/sessions` no se abren.

## Configuración

`%APPDATA%\claunch\config.toml` en Windows o `~/.config/claunch/config.toml`
en Linux (la interfaz lo reescribe al editar sets o guardar predeterminados).
Índice de sesiones y de prompts, log, límites y traspasos van en
`%LOCALAPPDATA%\claunch\` o `~/.local/share/claunch/`.

```toml
[general]
scan_roots = ["~/Desktop", "~/Documents"]
default_harness = "codex"       # opcional; sin la clave, el primero instalado: claude | codex | opencode | antigravity | pi
spinner = "cuadrante"           # animación de «trabajando»: cuadrante | braille | pulso | clasico
default_shell = "git-bash"      # git-bash | powershell | cmd (solo Windows)
default_target = "tab"          # tab | window | here (por SSH sin tmux: "here")
keep_shell_open = true          # al salir del agente queda la shell en la carpeta
exit_after_launch = false
show_usage = true               # fila de límites de todos los agentes; false = no se consulta nada
wt_profile = ""                 # Windows: GUID de perfil WT (setup pone «claunch · Git Bash»)
terminal = ["kitty", "tmux"]   # Linux: Kitty + tmux; también ["kitty"], ["tmux"] o [] para autodetectar
tab_color = ""                  # vacío: cada agente usa su color; "#RRGGBB": el mismo para todas

[harness.codex]                 # opcional, igual para claude, opencode, antigravity y pi
enabled = true                  # false: ni se indexa ni se ofrece
command = []                    # ejecutable y argumentos previos; vacío = el del PATH
home = ""                       # carpeta de datos del agente; vacío = la suya
model = "gpt-5.6"               # opcional: modelo predeterminado de las sesiones nuevas (ctrl+s lo guarda)
permission_mode = "ask"         # opcional: permisos predeterminados, uno de los modos del agente

[language]                      # opcional; la instrucción se aplica al arrancar y en traspasos
response_locale = "es-VE"       # etiqueta BCP 47; vacío = sin instrucción
enforce = true                  # exige responder en ese idioma
auto_translate = false          # opt-in: Google con CLAUNCH_GOOGLE_TRANSLATE_API_KEY (no va aquí)
provider = "google"             # proveedor de traducción si auto_translate = true

[continuity.harness.claude]     # opcional y opt-in: apagado por defecto
enabled = false                 # true exige destinos y require_approved_policy = true
warn_percent = 75
prepare_percent = 85
handoff_percent = 90
window_selection = "most_pressed_active"  # five_hours | weekly | monthly
destinations = []               # orden de preferencia; sin repetir, ni el origen, ni pi, ni desactivados
max_metric_age_seconds = 120
destination_max_used_percent = 70
cooldown_seconds = 300
max_hops_per_task = 2
require_approved_policy = true

[opt_in]                        # opcional y opt-in: apagado por defecto (no se escribe si todo es false)
background_auto_approval = false # aprobación automática solo para lanzadores en segundo plano
wake_inactive = false            # aviso PTY local a sesiones inactivas (solo Unix)

[[set]]
name = "Mi proyecto"
layout = "panes"                # tabs | panes | windows
window = "new"                  # new | current

[[set.entry]]
repo = 'c:\Users\yo\Github\api-pagos'
session = "latest"              # new | latest | <id>
title = "API"
branch = "main"                 # opcional: rama local anclada (worktree propio al abrir)
lead = true                     # opcional: principal explícito del set (uno como máximo)
model = "opus"

[[set.entry]]
repo = 'c:\Users\yo\Github\api-pagos'
session = "new"
harness = "codex"               # sin indicar, Claude Code
permission_mode = "read-only"   # los modos dependen del agente
```

`session = "latest"` es la sesión más reciente **de ese agente** en la carpeta.
Una entrada sin `model` ni `permission_mode` que abre una sesión nueva usa los
predeterminados de su agente (y los sigue si cambian); la que retoma una sesión
no. `claude_command` sigue valiendo como atajo de `[harness.claude] command`. Las
configuraciones anteriores con `tab_color = "#D97757"` (el valor de fábrica hasta
la 0.4) siguen significando «cada agente con su color», y las que dicen
`default_harness = "claude"` siguen abriendo Claude. La sección `[language]` y
las políticas de `[continuity.harness.<id>]` son opcionales y no se escriben si
no se configuran; las políticas se validan al cargar y guardar y permanecen
apagadas hasta `enabled = true` (ver [idioma](docs/idioma.md) y
[continuidad](docs/continuidad.md)). La tabla `[opt_in]` también es opcional y
sus dos interruptores (aprobación automática en segundo plano y aviso wake PTY)
están apagados por defecto hasta activarlos en el modal Integraciones (`I`).

## Bypass global de permisos (Claude Code)

`B` en la interfaz o `claunch bypass on --yes` escribe
`permissions.defaultMode = "bypassPermissions"` en `~/.claude/settings.json`:
**todas** las sesiones nuevas de Claude ejecutan herramientas sin pedir permiso,
también en repos de producción. Cada cambio respalda el archivo como
`settings.json.bak-claunch-bypass-<AAAAMMDD>`, conserva orden y valores del
resto y verifica que solo cambió esa clave. Al desactivar restaura el modo
anterior. Para una sola sesión es más seguro `o` → Permisos. No afecta a los
demás agentes.

## Cómo funciona

- **Índice**: cada agente tiene su lector (`src/harness/`). Los que guardan un
  archivo por sesión (Claude, Codex, Pi) se leen de forma incremental (solo los
  bytes añadidos, validados con una huella del final ya leído); los que usan
  SQLite (opencode, Antigravity) se consultan en solo lectura y solo se vuelven
  a leer las sesiones que cambiaron. Todo queda en `index.json`, en la carpeta
  de datos. Título: nombre puesto por el usuario > título automático > primer prompt.
- **Repos**: escanea `general.scan_roots` (por defecto Desktop, Documents,
  Downloads, source, Projects, dev, code, repos y, en Linux, también projects,
  src, git, work y workspace; profundidad 5). La lista principal muestra solo
  repositorios con un directorio `.git` dentro de esas raíces; también aparecen
  aunque todavía no tengan sesiones. Subcarpetas y worktrees se agrupan bajo su
  repo. Para limitar la búsqueda a una carpeta, configura por ejemplo:

  ```toml
  [general]
  scan_roots = ["~/Documentos/repos"]
  scan_depth = 5
  ```

  Las sesiones de otros directorios se siguen indexando para Recientes, pero no
  añaden carpetas ajenas a la lista de repos.
- **Mapa**: cada mensaje entre sesiones de Claude queda en el historial del emisor
  (`SendMessage`) y del receptor (`origin.kind = "peer"`); claunch los cruza, los
  cuenta sin duplicar y reconoce las sesiones por su tubería de mensajería, su id
  de Remote Control o su nombre. El mapa operativo dibuja solo procesos vivos y
  etiqueta cada sesión con su agente, repo y set de origen cuando se abrió desde
  uno; el mapa de un set filtra nodos y conexiones a ese set.
- **Guarda contra doble apertura**: antes de reanudar mira si la sesión sigue
  viva o tuvo actividad hace menos de 90 s y ofrece fork (si el agente lo
  admite), abrir igual, continuar en otro agente (si es una sola sesión) o
  cancelar.
- **Sesiones en vivo**: las de Claude, por `~/.claude/sessions/<pid>.json`; las
  de los demás, por el aviso que deja `claunch run` en su carpeta de datos
  (`live/<pid>.json`) y, las abiertas fuera, por los procesos del sistema y los
  locks de sus sesiones ([docs/sesiones-externas.md](docs/sesiones-externas.md)).
  Siempre se comprueba que el pid siga vivo y que sea el mismo proceso, por su
  momento de inicio (Win32 en Windows, `/proc` en Linux).
- **Límites**: un hilo propio lee los registros locales cada minuto, la API de
  Claude cada minuto y `opencode api` cada 5 min; `agy` solo cuando se pide
  ([docs/limites.md](docs/limites.md)).
- **Actualización**: `claunch update` pide la última release a la API de GitHub
  (o usa `--version`/`CLAUNCH_VERSION`), descarga el `.zip`/`.tar.gz` de la
  plataforma y su `.sha256`, compara la versión, verifica el hash y reemplaza el
  binario de `~/.local/bin` (renombrándolo antes si está en uso en Windows).
- **Traspaso**: un lector por agente saca del historial los mensajes, las
  respuestas y una línea por herramienta; el Markdown se escribe en segundo
  plano y la sesión nueva se lanza con el primer prompt detrás de sus
  argumentos. Claude y Pi reciben el id de antemano; con los demás, la sesión
  nueva se une al traspaso por el token que lleva la primera línea del prompt
  ([docs/traspaso.md](docs/traspaso.md)).
- **Índice de prompts**: otro hilo lee los prompts de cada sesión con los mismos
  lectores del traspaso y solo vuelve a leer una sesión cuando cambia su número
  de prompts (o su archivo encoge), no cada vez que el agente responde.
- **Unidad en minúscula** (Windows, solo Claude): arranca Claude con `c:\...`, igual
  que la extensión de VS Code, para que `/resume` vea las sesiones de ambas
  superficies (ver
  [docs/diagnostico-resume-mayusculas.md](docs/diagnostico-resume-mayusculas.md)).
  Los demás agentes arrancan con la ruta como la da Windows (`C:\...`).
- **Windows Terminal**: `wt -w 0 new-tab` (pestaña), `-w new` (ventana); los
  sets en paneles se reparten en columnas iguales. Cada agente tiñe su pestaña
  de su color.
- **tmux** (Linux): `tmux new-window` por sesión; los sets en paneles,
  `split-window` + `select-layout tiled`.

## Desarrollo

Requiere Rust y un compilador de C (SQLite va incluido y se compila con el
proyecto). En Windows, toolchain MSVC y Visual Studio Build Tools con la carga
C++; en Linux, `build-essential` o equivalente.

```bash
cargo test
cargo build --release
./target/release/claunch setup     # claunch.exe en Windows
```

Para revisar el diseño sin abrir la interfaz:
`claunch snapshot <home|recents|sets|repo|map|map-week|options|new|guard|editor|editor-panes|editor-windows|help|bypass|limits|handoff> 140x40 salida.html [--demo]`.
Con `--demo` usa los datos de ejemplo; así se generan las capturas de
`docs/img` (`home`, `map`, `editor-panes` → `sets.png`, `new` → `options.png`,
`limits` y `handoff`; HTML → PNG con Edge sin interfaz:
`msedge --headless=new --window-size=1244,786 --screenshot=home.png salida.html`).

Para probar sin tocar tu configuración ni tu índice: `CLAUNCH_CONFIG=<archivo>`
y `CLAUNCH_DATA_DIR=<carpeta>`.

En Windows el ejecutable lleva el icono de `assets/claunch.res`, que `build.rs`
pasa al enlazador de MSVC (no hace falta `rc.exe`). El `.res` y el `.ico` se
versionan; si cambias el dibujo, regenéralos con
`powershell -ExecutionPolicy Bypass -File assets\icono.ps1` y pasa `cargo test`
(una prueba revisa la estructura del `.res`).

### Publicar una versión

1. Sube `version` en `Cargo.toml` (y `cargo build` para el `Cargo.lock`).
2. Commit en `main`, etiqueta y push: `git tag v0.2.0 && git push origin v0.2.0`.
3. El workflow `release` prueba y compila en Windows y Linux, y publica
   `claunch-windows-x64.zip` y `claunch-linux-x64.tar.gz` (estático, musl) con sus
   `.sha256`. Si uno falla no se publica nada. Desde ese momento los comandos de
   instalación descargan esa versión y `claunch update` la ofrece a quien tenga
   una anterior.

Para ensayar sin publicar (p. ej. tras tocar `release.yml`): Actions → release →
*Run workflow*. Compila, empaqueta y verifica los SHA-256, pero no crea la release.

### Archivos

- `src/harness/`: un módulo por agente (dónde guarda sus datos, cómo se indexan sus sesiones y con qué argumentos se lanza) y la interfaz común.
- `src/data/`: índice de sesiones, repos, sesiones vivas, sesiones abiertas fuera (`external.rs`, `procs.rs`), límites (`limits/`), índice de prompts (`prompt_index.rs`) y grafo (`graph.rs`).
- `src/chat/`: chat central: bucle de conversación, eventos, ejecuciones y adaptadores de Codex, Claude Code y OpenCode.
- `src/model_catalog.rs`: descubrimiento acotado de modelos disponibles por agente.
- `src/handoff/`: «Continuar en…»: lectores de cada agente, Markdown, plantillas del primer prompt y registro.
- `src/launch.rs`: Windows Terminal y `claunch run`.
- `src/terminal.rs`: Linux, tmux o emulador gráfico.
- `src/claude_settings.rs`: interruptor del bypass global de Claude.
- `src/update.rs`: `claunch update` (release de GitHub, SHA-256 y reemplazo del binario).
- `src/ui/`: interfaz (ratatui + tachyonfx); `demo.rs`, los datos de ejemplo.
- `install.ps1` / `install.sh`: instaladores de un comando (Windows / Linux).
- `assets/`: icono del ejecutable (`claunch.ico`, `claunch.res`) y el script que los genera; `build.rs` lo enlaza en Windows.
- `legacy/cc.sh`: la función `cc` de Git Bash anterior.
- `docs/`: capturas (`img/`), agentes compatibles (`agentes.md`), chat central (`chat.md`), límites (`limites.md`), continuidad (`continuidad.md`), idioma y traducción (`idioma.md`), traspaso (`traspaso.md`), sesiones abiertas fuera (`sesiones-externas.md`), supervisor (`supervisor.md`), preflight (`preflight.md`), integraciones opt-in (`integraciones.md`), diagnóstico del problema de `/resume` y memoria asociada.

## Integraciones opt-in (`I`)

claunch no toca la configuración de tus agentes al arrancar ni durante `claunch setup`. Pulsa `I` en Inicio para abrir el modal **Integraciones opt-in**: conectar un hub de Agent Intercom existente o correr el hub en local, instalarlo en agentes seleccionados (con aviso de qué archivos modifica) y revertir exactamente esos cambios. Agent Intercom es un proyecto aparte; el modal también aloja el resto de opciones opt-in, incluido el acceso a la configuración de idioma/traducción (`L`) y a la ficha de políticas de continuidad en `config.toml`.

Dentro del mismo modal están los dos interruptores opt-in de seguridad, ambos con `[ ]` por defecto y guardados en `[opt_in]` de `config.toml` al activarlos con `⏎` o espacio (no se escriben si siguen apagados):

- **Aprobación automática de subagentes en segundo plano**: habilita el modo de aprobación automática del arnés (Claude `auto`, Codex `--approve-for-me`, OpenCode `--auto`, Antigravity `--mode auto`) solo para lanzadores en segundo plano que consulten `Harness::background_permission_if`; nunca usa modos sin sandbox ni cambia sesiones ya abiertas.
- **Aviso en el prompt a agentes inactivos (wake)**: habilita en Unix el puente PTY local (socket privado 0600 por sesión, aviso fijo saneado y Enter diferido) para que una fuente local avise a una sesión en reposo; `CLAUNCH_NO_WAKE=1` lo desactiva. Agent Intercom entrega sus propios avisos por sus hooks/canal/vigilante; claunch no embebe mensajería.

Al abrir un set (TUI o `claunch open`) con el hub local de Agent Intercom activo, el repo listo, Node ≥ 24 y clientes instalados, claunch provisiona el set con su CLI (`set:create`, `member:add`), guarda solo el mapa de sets en `provisioned_sets.json` (0600), cierra el set anterior del mismo nombre y pasa a cada sesión su token `aim_…` únicamente como variable de entorno `CLAUNCH_INTERCOM_SET_TOKEN` (nunca en `argv` ni en logs). Si la provisión falla, avisa y abre el set sin tokens. Con un hub remoto no hay administración HTTP: los sets y tokens deben crearse manualmente. Detalles, modos por arnés, alcance de tokens y límites en [docs/integraciones.md](docs/integraciones.md).
