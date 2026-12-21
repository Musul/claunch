# Agentes compatibles

claunch indexa y lanza sesiones de cinco agentes. Cada uno guarda su historial a
su manera; aquí está qué lee claunch de cada uno, con qué argumentos lo lanza y
qué no se puede hacer. Todo se lee **en solo lectura**: claunch no modifica los
datos de ningún agente ni los ejecuta para listar sesiones. Las bases SQLite se
abren en solo lectura y sin hacer checkpoint; al leerlas, SQLite puede dejar
junto a la base sus archivos auxiliares (`-shm`, `-wal`).

`claunch agents` muestra qué agentes ve claunch en tu equipo, con qué ejecutable
los lanza, dónde busca sus datos y cuántas sesiones encontró (`--json` para
scripts; `--installed` da solo los nombres de los instalados, sin indexar nada).

## Qué es igual para todos

- **Detección**: un agente está disponible si su ejecutable está en el `PATH` (o
  en una de sus ubicaciones habituales). Sus sesiones se listan aunque el
  ejecutable falte; al abrir una, claunch dice cómo instalarlo.
- **Configuración** (`config.toml`): `[harness.<id>]` con `enabled = false` (ni
  se indexa ni se ofrece), `command = ["ruta", "arg"]` (otro ejecutable o
  argumentos previos), `home = "carpeta"` (otra carpeta de datos) y los
  predeterminados `model` y `permission_mode` (ver abajo). Los `id` son
  `claude`, `codex`, `opencode`, `antigravity` y `pi`.
- **Predeterminados**: `model` y `permission_mode` de `[harness.<id>]` se usan en
  las sesiones **nuevas** de ese agente (`⏎` en «Nueva sesión», entradas de set
  que abren una sesión nueva y sin modelo ni permisos propios, y «Continuar
  en…»). `ctrl+s` en las opciones de una sesión nueva guarda los elegidos (un
  campo en blanco los borra). Al reanudar o bifurcar no se aplican. El modelo se
  elige en un selector que combina las opciones fijas del agente, el catálogo
  local consultado en segundo plano, los modelos vistos en sesiones recientes y
  una sugerencia inicial. Solo valen los campos que el agente admite; un modo
  de permisos que el agente no conoce se pasa tal cual.
- **Chat central** (`i`): Codex, Claude Code y OpenCode tienen adaptadores
  integrados; Pi y Antigravity siguen abriéndose en su terminal. Detalles de
  transporte, permisos, traducción opt-in y salida en [chat.md](chat.md).
- **Sesión nueva**: en la pantalla de un repo, `⇥` elige el agente y `⏎` la abre.
  `general.default_harness` fija el agente inicial; sin esa clave es el primero
  instalado, en el orden Claude Code, Codex, opencode, Antigravity y Pi.
- **Nombre del agente**: ninguno es el implícito. Cada fila de sesión lleva la
  etiqueta de su agente (también la usa el filtro `/`), y las pestañas se
  titulan `repo · claude · nueva`, `repo · codex · última`…
- **Filtro `/`**: busca también en los prompts del usuario de cada sesión, con
  los mismos lectores que el traspaso (los de la tabla de
  [traspaso.md](traspaso.md)), en un índice propio (`prompt-index.json`, en la
  carpeta de datos de claunch). De un `.pb` antiguo de Antigravity no hay
  prompts que leer: esas conversaciones solo se encuentran por lo que enseña su
  fila (título, repo, rama, agente).
- **Límites** (`u`): cada agente con lo que se puede leer de él; qué fuente usa
  cada uno, en [limites.md](limites.md) y en la sección de cada agente.
- **Continuar en…** (`c`): cualquier sesión se exporta a Markdown y se abre una
  nueva en cualquier agente instalado, también el mismo
  ([traspaso.md](traspaso.md)).
- **Carpeta**: Claude arranca con la unidad en minúscula (`c:\…`, ver
  [diagnostico-resume-mayusculas.md](diagnostico-resume-mayusculas.md)); los
  demás, con la ruta como la da Windows (`C:\…`).
- **Sesiones en vivo**: Claude publica el estado de cada proceso y claunch lo
  lee. Los demás no: claunch marca como abiertas las sesiones que abrió él
  (mientras viva el proceso) y, con la marca `ext`, las abiertas en otra
  terminal cuando su proceso la nombra sin dudas (tiene bloqueado su archivo o
  se lanzó con su id; ver [sesiones-externas.md](sesiones-externas.md)).
  Deduce «trabajando» de lo último que el agente guardó y no distingue «espera
  un permiso». Si un agente muere a mitad de un turno, su sesión no queda como abierta (el
  proceso ya no existe), aunque su historial diga que trabajaba; al reanudarla
  no sale «trabajando» hasta que el proceso nuevo guarda algo.
- **Sesiones nuevas sin id** (Codex, opencode y Antigravity no dejan fijarlo):
  la pestaña sale como abierta desde el principio y claunch la une a su sesión
  cuando esta aparece, normalmente con el primer prompt. Solo lo hace si no hay
  duda. Con varias pestañas nuevas del mismo agente en la misma carpeta que aún
  no tienen sesión, la sesión es de la única que acababa de abrirse cuando
  nació: 30 s en Codex, que fecha la sesión al arrancar, y 10 min en opencode y
  Antigravity, que la crean con el primer prompt. Si no hay una sola (se
  abrieron a la vez, o llevan todas un rato sin usar), no se sabe de cuál es y
  esas pestañas siguen como abiertas sin más detalle. Por lo mismo, si abres
  una pestaña de opencode o Antigravity y, sin usarla, escribes antes de 10 min
  en otra más antigua que seguía sin estrenar, la sesión se atribuye a la
  nueva. Si dentro del agente empiezas otra sesión (`/new`), claunch sigue
  mostrando la primera. Una sesión creada en esa carpeta desde otra terminal
  mientras la pestaña sigue sin usar puede tomarse por la suya.
- **Lo que solo tiene Claude**: mapa de mensajes entre sesiones, subagentes
  activos, el estado «espera tu respuesta» y bypass global de permisos.

## Claude Code (`claude`)

- **Datos**: `~/.claude/projects/*/<uuid>.jsonl` (o `CLAUDE_CONFIG_DIR`). Lista
  las sesiones de la CLI, de VS Code y de la aplicación de escritorio.
- **Lanzamiento**: nueva `claude --session-id <uuid>` (claunch fija el id),
  reanudar `claude -r <id>`, fork `claude -r <id> --fork-session`.
- **Opciones**: modelo (`--model`), permisos (`--permission-mode`), nombre (`-n`)
  y worktree (`-w`).
- **Ejecutable**: `claude` del `PATH`; si no está, `~/.local/bin/claude` (donde
  lo deja su instalador).
- **En vivo**: `~/.claude/sessions/<pid>.json` (trabajando, espera, inactiva),
  también para sesiones abiertas fuera de claunch (sin marca `ext`: Claude las
  publica él mismo).
- **Límites**: ventanas de 5 h, semana y semana por modelo, de la API de su plan
  con el token de Claude Code (la única credencial que lee claunch), cada
  minuto y compartida entre ventanas.
- **Traspaso**: como origen, el `.jsonl` de la sesión siguiendo la cadena de
  mensajes; como destino, id fijado de antemano, el título del origen como
  nombre y acceso solo a la carpeta del traspaso (`--add-dir`).
- **Chat central**: `claude --print` con entrada y salida `stream-json`, más
  `--permission-prompts none`: las acciones que piden aprobación interactiva se
  deniegan y se resuelven abriendo la sesión en la terminal. El historial se lee
  del transcript local sin razonamiento ni salidas extensas; el modelo se elige
  en el modal del chat y la traducción es opt-in.

## Codex (`codex`)

- **No probado en real** con la 0.5: en el equipo de desarrollo no hay
  sesiones de Codex recientes. Sus límites, su traspaso y su detección fuera de
  claunch se han probado solo con datos inventados con la forma de los suyos.
- **Datos**: los rollouts `.jsonl` de `~/.codex/sessions` (o `CODEX_HOME`).
  claunch no abre las bases SQLite de Codex. Sus bloqueos
  (`thread-writer-locks/`) solo se miran para la marca `ext`.
- **Qué lista**: las sesiones del usuario creadas desde la CLI, VS Code o la
  aplicación, incluidas sus bifurcaciones. Quedan fuera los subagentes, los
  hilos hijos, las sesiones no interactivas (`exec`, `mcp`), las archivadas y
  los rollouts comprimidos (`.zst`). Muestra carpeta, rama, modelo, superficie,
  número de prompts y primer y último prompt (sin el contexto que añade el IDE).
  El título es el nombre del hilo (`session_index.jsonl`) o, si no tiene, el
  primer prompt.
- **Lanzamiento**: nueva `codex`, reanudar `codex resume <id>`, fork
  `codex fork <id>`. Codex no deja fijar el id ni el nombre de una sesión nueva.
- **Opciones**: selector de modelo (catálogo local, historial y sugerencias) y permisos:

  | Modo | Flags |
  |---|---|
  | preguntar | `-a on-request -s workspace-write` |
  | solo lectura | `-s read-only` |
  | sin preguntar | `-a never -s workspace-write` |
  | sin sandbox | `--dangerously-bypass-approvals-and-sandbox` |

- **Ejecutable**: `codex` del `PATH`; si no está, el más reciente entre los de
  la aplicación de escritorio, la extensión de VS Code, el paquete que gestiona
  Codex en `CODEX_HOME` y `~/.local/bin`. Un ejecutable
  antiguo puede no reanudar sesiones creadas por uno más nuevo: instala la CLI
  (`npm install -g @openai/codex`) o fija la ruta en `[harness.codex] command`.
- **En vivo**: «trabajando» es un turno empezado y sin terminar en el rollout.
  Codex no guarda cuándo espera una aprobación.
- **Chat central**: `codex app-server --listen stdio://` por conversación, con
  reanudación por hilo, texto incremental, herramientas, comandos con salida
  acotada a 64 KiB, código de salida y aprobaciones que se responden con `a`/`d`
  desde la vista. Las ejecuciones observadas se guardan en SQLite.
- **Fuera de claunch** (`ext`): cuando el proceso `codex` es el único que tiene
  bloqueado el lock de ese hilo. Con su servidor compartido (daemon) el lock es
  del daemon y no se marca; `codex resume <id>` por sí solo tampoco basta.
- **Límites**: el último `token_count.rate_limits` de sus rollouts (también de
  los hilos ocultos), sin red. Solo se escribe cuando se usa Codex en este
  equipo: el panel dice la antigüedad del dato.
- **Traspaso**: como origen, el rollout en el orden del archivo; como destino,
  el primer prompt detrás de `--`. No deja fijar el id: la sesión nueva se une
  al traspaso por el token de la primera línea del prompt. Codex cancela el
  envío automático si se pulsa una tecla mientras arranca.
- **Sin verificar**: Linux y versiones de Codex posteriores a la 0.145 (los
  datos de prueba llegan hasta ahí).

## opencode 2.x (`opencode`)

- **Datos**: la base SQLite `~/.local/share/opencode/opencode.db` (también en
  Windows; respeta `XDG_DATA_HOME` y `OPENCODE_DB`). claunch la abre en solo
  lectura y con consultas cortas; si está ocupada o ilegible, conserva la lista
  anterior y lo anota una vez en el log.
- **Qué lista**: las sesiones raíz no archivadas y los forks. Quedan fuera los
  subagentes (sesiones hijas) y las archivadas. Muestra título, carpeta, primer y
  último prompt, número de prompts y modelo (`proveedor/modelo#variante`). La
  base no guarda rama git ni desde dónde se creó la sesión.
- **Lanzamiento**: nueva `opencode`, reanudar `opencode --session <id>`; si se
  elige modelo, `opencode mini --model <proveedor/modelo>` (la TUI raíz no
  admite `--model`).
- **Opciones**: selector de modelo (catálogo local, historial y sugerencias) y
  permisos «por defecto» o «auto» (`--auto`: aprueba lo que no esté denegado).
  La interfaz de opencode no admite por línea de comandos fork, nombre ni
  worktree, así que claunch no los ofrece.
- **Chat central**: `opencode run --format json` con un proceso por turno,
  reanudación por `--session` y modelo opcional con `--model`; el historial se
  lee de los mensajes visibles de su base SQLite. No muestra formularios de
  permiso: si el modo necesita interacción, se resuelve en la terminal.
- **Ejecutable**: `opencode` del `PATH`; si no está, `~/.opencode/bin/opencode`
  (donde lo deja su instalador).
- **Versiones**: solo opencode 2.x (tabla `session_v2`). Con una base de otra
  versión no lista sesiones y lo anota en el log.
- **Fuera de claunch** (`ext`): la TUI o `opencode mini` lanzados con
  `-s/--session <id>` (sin `--fork`). `opencode` a secas o `-c` no nombran
  sesión y no se marcan.
- **Límites**: el porcentaje del plan Go (5 h, semana y mes) se lo pregunta al
  propio opencode (`opencode api experimental.usage.limits`, cada 5 min y con
  `r`); exige haber iniciado sesión en OpenCode Console. Sin ella, el consumo de
  hoy (de su base) y el aviso «límite alcanzado · vuelve a las HH:MM».
- **Traspaso**: como origen, su base en el orden de `seq`; como destino,
  `--prompt=<prompt>`, que opencode copia en su log (el modal lo avisa). Solo lo
  envía si hay modelo listo y no se toca la caja al arrancar.
- **Sin verificar**: Linux (los datos de prueba son de Windows) y el efecto exacto de `--auto`.

## Antigravity (`agy`)

- **Datos**: los índices `conversation_summaries.db` (SQLite, en solo lectura)
  de `~/.gemini/antigravity-cli` (CLI) y `~/.gemini/antigravity` (aplicación e
  IDE). claunch nunca ejecuta `agy` para listar: arrancarlo, incluso con
  `--help`, dispara su actualizador y escribe en su carpeta.
- **Qué lista**: las conversaciones con carpeta de trabajo, del CLI y también de
  la aplicación y el IDE. Quedan fuera las hijas, las de subagentes y las
  archivadas. Muestra título, carpeta, rama, fechas y, si la conversación está
  en formato `.db`, modelo, número de prompts y último prompt. Las `.pb`
  antiguas no son legibles: se listan solo con lo que dice el índice.
- **Lanzamiento**: nueva `agy`, reanudar `agy --conversation <id>`. No hay fork,
  nombre, worktree ni id fijado por línea de comandos.
- **Opciones**: modelo (`--model`, elegido de `agy models` y del historial
  reciente) y permisos: `accept-edits`, `auto` y `plan` (`--mode`), o `bypass`
  (`--dangerously-skip-permissions`). Sin chat central: se abre en su terminal.
- **Ejecutable**: `~/.gemini/bin/agy` (el que mantiene al día su actualizador);
  si no existe, el del `PATH` o `~/.local/bin/agy`. Ese puede ser un `agy`
  1.0.x, que no tiene `--mode`: al abrir una sesión con uno de esos modos,
  claunch lo comprueba en su `--help` y, si no lo admite, la abre con los
  permisos por defecto y lo avisa en la pestaña.
- **Fuera de claunch** (`ext`): cuando el proceso `agy` es el único que tiene
  bloqueado `presence/<id>.lock` y, si ningún lock dice otra cosa,
  `agy --conversation <id>`.
- **Límites**: la cuota semanal de cada grupo de modelos, de
  `agy -p "/usage" --output-format json` (agy 1.1.11 o posterior), **solo**
  cuando se pulsa `r` en el panel o con `claunch usage --agy`: arrancar agy
  puede disparar su actualizador. Entre consulta y consulta, el último dato con
  su antigüedad.
- **Traspaso**: como origen, `brain/<id>/…/transcript_full.jsonl` (sin él, los
  prompts de la `.db`; de un `.pb`, solo el primer prompt); como destino,
  `-i <prompt>` sin `--add-dir`, así que agy **pide permiso** para leer el
  Markdown fuera de la carpeta.
- **Sin verificar**: que `agy --conversation` continúe una conversación creada
  en la aplicación o el IDE (puede que la clone), el formato de las
  conversaciones creadas por el CLI y todo lo de Linux.

## Pi (`pi`)

- **Datos**: los `.jsonl` de `~/.pi/agent/sessions` (o `PI_CODING_AGENT_DIR`,
  `PI_CODING_AGENT_SESSION_DIR` o el `sessionDir` absoluto de `settings.json`).
- **Qué lista**: las sesiones con al menos un mensaje del usuario. Muestra el
  nombre (`/name` o `--name`; el último gana), carpeta, primer y último prompt,
  número de prompts y modelo (`proveedor/modelo`). Las sesiones con un mensaje de
  contenido nulo no se listan, igual que en Pi.
- **Lanzamiento**: nueva `pi --session-id <uuid>` (claunch fija el id), reanudar
  `pi --session <archivo .jsonl>`, fork `pi --fork <archivo> --session-id <uuid>`.
- **Opciones**: modelo (`--model proveedor/modelo`, elegido de `pi --list-models`
  y del historial reciente), nombre (`--name`) y perfil de herramientas. Pi no
  tiene permisos ni sandbox: «solo lectura» deja `read`, `grep`, `find` y `ls`
  (`--tools`) y «sin herramientas» usa `--no-tools`. Sin chat central: se abre
  en su terminal.
- **Qué no se puede**: sin worktree ni rama git (Pi no las guarda). El número de prompts
  cuenta todas las ramas de `/tree`. No se ven las sesiones que un proyecto
  guarda en su propia carpeta (`sessionDir` relativo o `.pi/settings.json`).
- **Fuera de claunch** (`ext`), solo en Windows: `pi --session-id <id>` en la
  carpeta de esa sesión, `pi --session <ruta o id>` sin dudas y
  `pi --fork … --session-id <id>`. En Linux Pi cambia el título de su proceso
  al arrancar, el sistema pierde con ello su línea de comandos y no queda nada
  que lo una a su sesión.
- **Límites**: Pi no tiene; la fila enseña su consumo de hoy (de `message.usage`
  de sus sesiones) con un coste a precio de lista.
- **Traspaso**: como origen, la rama activa del `.jsonl`; como destino, id
  fijado de antemano y el título del origen como nombre. Con el perfil «sin
  herramientas» no puede leer el archivo, así que va entero en el primer
  mensaje (el modal lo avisa).
- **Sin verificar**: Linux y formatos de sesión anteriores a la versión 3 (solo
  con datos de prueba).
