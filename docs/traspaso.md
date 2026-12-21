# Continuar una sesión en otro agente

Con `c` sobre una sesión (en Recientes, en la pantalla de un repo o en el mapa)
claunch abre **«Continuar en…»**: exporta la conversación a un Markdown neutro y
abre una sesión **nueva** del agente que elijas, en la misma carpeta, con un
primer prompt que el agente envía solo. También se puede continuar en el mismo
agente (una sesión limpia con el historial a mano). La opción aparece además en
el aviso de «sesión ya abierta» cuando se abre una sola sesión (no con un set).

El modal pregunta cada vez dos cosas:

- **Agente**: cualquiera de los instalados, incluido el de origen. La sesión
  nueva usa los predeterminados de ese agente (`[harness.<id>]` en
  `config.toml`); el modal no pide modelo ni permisos.
- **Primer prompt**: «inicio + últimos turnos + ruta del archivo» o «solo la
  ruta del archivo». Sale marcada la última que usaste.

## Qué se exporta

Un Markdown por traspaso con la conversación **completa** de la sesión de
origen: los mensajes del usuario, las respuestas del agente, **una línea por
herramienta** (nombre y argumento principal: la ruta, el comando, el patrón…,
nunca su salida) y las **respuestas del usuario a las herramientas de pregunta**
(`AskUserQuestion` de Claude, `request_user_input` de Codex, `question` de
opencode), que son decisiones y nunca se resumen. Marcas de una línea para lo
demás: `— contexto compactado —`, `— interrumpido por el usuario —`,
`— el usuario rechazó la herramienta —`, `/comando args`.

No entran: el razonamiento, las salidas de herramientas, el contexto que inyecta
el agente o el IDE, los subagentes y las ramas abandonadas (un *rewind* de
Claude, una rama de `/tree` de Pi). Un turno con más de 30 herramientas muestra
las primeras y las últimas y resume el resto («… y 57 más (Read ×20, …)»).

El archivo empieza con una cabecera YAML (`claunch: traspaso/1`, agente, id,
título, carpeta, rama, modelo y fechas de la sesión) y cada turno lleva un
comentario `<!-- turno N · usuario · fecha -->`, para poder releerlo aunque el
texto del usuario tenga `##`.

De dónde sale cada historial:

| Agente | Fuente | Notas |
|---|---|---|
| Claude Code | el `.jsonl` de la sesión | se sigue la cadena de mensajes desde el último; en una compactación se salta a la historia anterior aunque su enlace esté roto o apunte hacia delante |
| Codex | el rollout de la sesión | orden del archivo; solo los hilos del usuario |
| opencode | `opencode.db` (solo lectura) | orden de `seq` |
| Antigravity | `brain/<id>/.system_generated/logs/transcript_full.jsonl` | sin esa carpeta, solo los prompts de la `.db` de la conversación; de un `.pb` heredado, solo el primer prompt y un aviso |
| Pi | el `.jsonl` de la sesión | el camino de la rama activa |

## Dónde se guarda y cuánto dura

- `<datos>/handoff/<token>/conversacion.md`, con `<datos>` la carpeta de datos de
  claunch (`%LOCALAPPDATA%\claunch`, `~/.local/share/claunch` o
  `CLAUNCH_DATA_DIR`) y `<token>` 32 caracteres hexadecimales. Una carpeta por
  traspaso: Claude recibe `--add-dir` solo de esa carpeta, no de las demás.
- `<datos>/handoff/<token>/checkpoint.json` registra la sesión y arnés de
  origen, destino, rama/modelo, fechas, conteos del historial,
  `language_instruction` si hay preferencia de idioma, `git_status` observado al
  exportar y `process_snapshot` con el inventario reciente de procesos (PID,
  nombre, estado y horas), sin argv ni salidas, siempre que encuentre un único
  marcador vivo de claunch para esa conversación. El snapshot puede faltar en
  sesiones externas, ambiguas o sin inventario vigente. El primer prompt indica
  al destino que lo lea junto con el historial.
- En Linux la carpeta se crea con permisos 0700 y el archivo con 0600 (también el
  spec de arranque de `<datos>/launch/`, que lleva el primer prompt).
- Las carpetas se borran solas a los **30 días** (al abrir claunch).
- `<datos>/handoff/links.json` recuerda qué sesión continúa a cuál: solo
  identificadores, agentes y fechas (ni texto ni títulos). Sobrevive al borrado
  de los Markdown y es lo que dibuja las marcas de las filas:
  `→ continuada en codex` en la de origen y `↪ desde claude` en la nueva. Un
  enlace se olvida cuando ya no existe ninguna de las dos sesiones, o cuando la
  sesión nueva no apareció en 30 días (mientras no aparezca, no se da por
  borrada). Se pone al día con el catálogo ya reindexado, nunca con el índice
  guardado que claunch enseña al arrancar.
- La sesión nueva se lista con el título de su origen (no con el texto del primer
  prompt). Si el origen ya no existe: «↪ sesión de Claude Code».

## Cómo recibe cada agente el primer prompt

Siempre al final de la línea de comandos, detrás de las opciones de claunch. El
prompt no pasa por ninguna shell: va en el spec JSON y `claunch run` lo entrega
tal cual al ejecutable.

Si la preferencia de idioma tiene `enforce = true` (ver [idioma](idioma.md)), la
instrucción viaja al final del primer prompt —separada por una línea en blanco
o por ` · ` en la plantilla de una línea— y queda registrada en el checkpoint.
Pide mantener código, rutas, URLs, identificadores y nombres de herramientas sin
traducir; el idioma solo cambia editando la configuración con `L`.

| Agente | Añadido | Lectura del archivo |
|---|---|---|
| Claude Code | `--add-dir=<carpeta del traspaso> -- "<prompt>"` | permitida por `--add-dir` |
| Codex | `-- "<prompt>"` | su sandbox permite leer fuera del proyecto |
| opencode | `--prompt=<prompt>` | permitida por defecto |
| Antigravity | `-i <prompt>` (sin `--add-dir`) | **pedirá permiso** para leer fuera de la carpeta: apruébalo |
| Pi | `"<prompt>"`; con el perfil «sin herramientas», `@<archivo> "<prompt>"` | sin sandbox; sin herramientas no puede leer, así que el archivo entero va en el primer mensaje |

Claude y Pi reciben además el título del origen como nombre (`-n`, `--name`) y el
id de la sesión nueva se fija al lanzar. Codex, opencode y Antigravity no dejan
fijarlo: claunch la reconoce porque la ruta del Markdown (con el token) va en la
**primera línea** del primer prompt. Si una carpeta de datos muy larga la sacara
de los 280 caracteres que guarda el índice, se usa la plantilla de una línea; y si
ni así cabe, claunch avisa de que la sesión nueva no quedará marcada.

En Windows, `opencode.cmd` y `pi.cmd` (los lanzadores de npm) se cambian por su
programa real (`opencode.exe`, `node …\cli.js`): por un `.cmd` no pasan saltos de
línea. Si el programa configurado es otro `.cmd` que claunch no sabe resolver, el
primer prompt va en una línea, solo con la ruta, y se avisa.

## Privacidad

- El Markdown es una copia de tu conversación fuera del historial del agente:
  vive en tu carpeta de datos y se borra a los 30 días.
- **opencode escribe en su log** (`~/.local/share/opencode/log`) la línea de
  comandos completa de cada arranque: un `--prompt=` con extractos de la
  conversación queda ahí en claro. El modal lo avisa; «solo la ruta del archivo»
  deja en el log solo la ruta.
- En **Linux**, la línea de comandos de un proceso (`/proc/<pid>/cmdline`) la
  pueden leer los demás usuarios del equipo mientras dura: en un equipo
  compartido, mejor «solo la ruta del archivo».
- claunch no registra nunca los argumentos del agente en su propio log.

## Lo que depende del agente y no está comprobado

- El envío automático del primer prompt: Codex lo cancela si pulsas una tecla
  mientras arranca; opencode solo lo envía si hay modelo listo y no tocaste la
  caja; en Antigravity `-i` con una sesión nueva solo está documentado en su
  ayuda.
- Que Antigravity guarde como primer prompt de su índice la primera línea del
  prompt recibido (si no, la marca de esa sesión no se une).
- Diálogos de confianza o de bienvenida del agente la primera vez en una carpeta.
- Que el respaldo de Claude ante una compactación con el enlace roto («la última
  línea anterior») coincida siempre con lo que vio el usuario.
