# Chat central

Abre `i` desde Inicio o Recientes. En el chat, selecciona una conversación
existente y pulsa `Enter` para activarla; `n` crea otra conversación usando el
arnés de la fila seleccionada. Codex, Claude Code y OpenCode tienen adaptadores
integrados. Pi y Antigravity siguen abriéndose en su terminal.

## Adaptadores actuales

| Arnés | Transporte | Historial | Mensajes y herramientas | Permisos |
|---|---|---|---|---|
| Codex | Codex App Server sobre stdio | App Server al reanudar | Texto, eventos de herramienta, comandos, salida, exit code y permisos | La vista puede aceptar o rechazar las solicitudes que Codex publica. |
| Claude Code | CLI `--print` con entrada y salida `stream-json` | Lector sanitizado del transcript local; la CLI reanuda por session id | Texto incremental, uso de herramientas, resultados de Bash y traducción automática | Se pasa `--permission-prompts none`: las acciones que requieren aprobación interactiva se deniegan; no se aprueban desde la vista. Abre la sesión en la terminal para resolverlas. Requiere Claude Code 2.1.259 o posterior. |
| OpenCode | `opencode run --format json`, un proceso por turno | Lector de mensajes visibles en la base SQLite; reanuda por session id | Texto y eventos JSONL de herramientas; los resultados Bash se muestran y persisten si el CLI incluye estado/salida; traducción al fin del turno si está activa | Conserva la política configurada por OpenCode. No muestra formularios de permiso en claunch; si el modo necesita interacción, abre la sesión en su terminal. |

### Aprobaciones de Claude Code: limitación vigente

Verificado el 2026-12-18 con `claude --help` (Claude Code 2.1.352): en modo
`--print`, `--permission-prompts` acepta `host` (responde el host del SDK o la
herramienta de `--permission-prompt-tool`) o `none` (todo lo que pediría permiso
se deniega automáticamente). claunch usa `none`, de modo que **no hay
aprobaciones desde la vista y las acciones que las requieren se deniegan**;
se resuelven abriendo la sesión en la terminal.

Integrar `host` exige implementar el canal de control de `stream-json`
(solicitudes de permiso del CLI y respuestas allow/deny ligadas a cada
solicitud). No se ha integrado porque esa ruta solo se puede validar con un turno
real, que consume cuota y credenciales, y una aprobación mal correlacionada
podría conceder permisos equivocados. Mientras no exista una prueba live
autorizada, la limitación se mantiene publicada y no se simula con un fixture.

Claude Code y OpenCode conservan el directorio de trabajo y la identidad MCP del
miembro al que pertenece la sesión. Un chat nuevo crea una sesión del arnés al
enviar el primer mensaje. Para consultar una conversación existente, ábrela
desde la lista de sesiones; el historial inicial omite razonamiento y resultados
extensos de herramientas.

La salida estructurada de Bash se limita a 64 KiB recientes por comando. Para
Codex y OpenCode también se guardan las horas de inicio y fin que pueden
observarse; la vista indica la hora relativa del último cambio. La captura de
comandos no pretende sustituir el registro PTY ni muestra un exit
code cuando Claude no incluye ese dato en el resultado de la herramienta.
Las ejecuciones centralizadas muestran en su estado los identificadores cortos
del set y miembro asociados. Si al observar el comando había una única tarea
activa para ese miembro, también muestran su id con la marca «tarea única»;
esa asociación se captura al inicio y no cambia si luego cambia la asignación.
Los comandos Bash de Claude también quedan en el supervisor y se rehidratan al
reabrir el chat, aunque el código de salida solo aparece si Claude lo publica.
Cancelar Claude envía `SIGINT` en Unix; OpenCode detiene el proceso de turno.

La vista se mantiene abierta mientras el proceso del arnés vive. Los chats
nuevos se guardan en los almacenes de conversación del propio arnés, no en un
historial privado paralelo de claunch. Al crear un chat integrado se puede
seleccionar el modelo con las opciones del arnés, el catálogo disponible y los
modelos observados en sesiones recientes. En sesiones reanudadas se conserva el
modelo asociado a la sesión cuando el arnés lo admite.

Referencias del transporte Claude Code: [referencia CLI](https://code.claude.com/docs/en/cli-reference), [ejecución programática y streaming](https://code.claude.com/docs/en/headless).
OpenCode documenta `run --format json`, reanudación por `--session` y selección
de modelo con `--model` en [comandos CLI](https://opencode.ai/docs/cli/commands/).
En el chat central, el locale se agrega al prompt de cada turno; el CLI no
recibe un mensaje de sistema separado por este adaptador.
