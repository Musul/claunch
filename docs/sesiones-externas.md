# Sesiones abiertas fuera de claunch

Claude Code publica cada proceso suyo con su sesión, y claunch lo lee. Codex,
opencode, Antigravity y Pi no publican nada: claunch sabe qué sesiones abrió él
(deja un aviso mientras vive el proceso), pero no las que se abrieron a mano en
otra terminal. Desde la 0.5 mira también los procesos del sistema y marca como
abiertas esas sesiones, con la marca **`ext`** junto al icono de sesión viva.

Solo lo hace cuando la unión entre el proceso y la sesión es **segura**. Una
sesión que sale como abierta sin estarlo es peor que una sin marcar, así que
claunch no adivina: no une por «mismo agente, misma carpeta y hora parecida»
(con dos terminales en la misma carpeta habría que elegir una).

Una sesión externa cuenta como abierta en todo: el aviso de «ya abierta» al
reanudarla (`abierta fuera de claunch · pid N · trabajando · desde …`), los
contadores de la cabecera y el mapa. Si trabaja o no se deduce, como con las
que abre claunch, de lo último que guardó el agente (y solo si lo guardó ese
proceso).

## Vinculación automática a sets

Cuando hay un único miembro activo cuyo arnés y repositorio coinciden con la
sesión externa, claunch la añade a las conversaciones de ese miembro. Así, al
abrir un set con una sesión ya abierta desde otra terminal, el miembro puede
reutilizar esa conversación y recibir su identidad MCP. No se cambia el rol
principal del miembro ni se crea un subagente. La vinculación es idempotente.

Si dos sets activos contienen el mismo arnés y repositorio, claunch conserva la
sesión como externa y no escoge uno al azar. Para que se vincule, deja activo un
solo miembro coincidente o abre la conversación desde el set. La TUI muestra
una sesión no vinculada como externa; los errores de conflicto se escriben en
el log local de coordinación.

## Qué se detecta

| Agente | Se une si… | Windows | Linux |
|---|---|---|---|
| Codex | un CLI interactivo tiene el lock del hilo, o el proceso `codex app-server` conserva ese lock para un hilo cargado | sí | sí |
| Antigravity | el proceso `agy` es el único titular de `presence/<id>.lock` (en `~/.gemini/antigravity-cli` o `~/.gemini/antigravity`); si no hay lock que diga otra cosa, también `agy --conversation <id>` | sí | sí |
| opencode | la TUI o `opencode mini` se lanzó con `-s/--session <id>` (sin `--fork`) y ese id está en el índice local | sí | sí |
| Pi | `pi --session-id <id>` en la carpeta de esa sesión; `pi --session <ruta>`; `pi --session <id o prefijo>` si en la carpeta del proceso hay **una** sesión que casa; `pi --fork … --session-id <id>` | sí | **no** |

El titular de un lock es, en Windows, el único proceso que tiene abierto el
archivo mientras está bloqueado; en Linux, el único que lo tiene bloqueado
según `/proc/locks`.

Lo que no se une nunca:

- **Procesos sin sesión interactiva**: `codex exec`/`review`, `app-server`
  sin locks de hilos visibles, `opencode run`/`serve` y su servicio
  (`opencode-cli`, `opencode-pty`), la
  aplicación de escritorio de opencode, `agy -p` y sus subcomandos, su
  actualizador (un `agy` hijo de otro), `pi -p`, `pi --mode rpc|json`,
  `--no-session`, `--export` y los subcomandos de cada uno.
- **Formas que abren otra sesión**: `codex fork`, `opencode mini -s <id>
  --fork`, `pi --fork` sin `--session-id`, `pi --session <id>` de otro
  proyecto (Pi bifurca a una sesión nueva) y `pi --session-id <id>` desde otra
  carpeta (Pi crea otra sesión con el mismo id).
- **Lo que no nombra ninguna sesión**: `-c`/`--continue`, `codex resume
  --last`, el selector de sesiones, una sesión nueva sin id.
- **Lo que claunch abrió**: el proceso de cada aviso y sus descendientes; cada
  `claunch run` y sus descendientes (también en el instante entre que arranca
  el agente y publica su aviso), y los hijos directos de una TUI de claunch,
  esta u otra (el agente de «Esta terminal» antes de su aviso, las consultas
  de límites). Lo que se abre a mano en una ventana que abrió claunch (la shell
  que se queda abierta al salir del agente, en una consola o un emulador que
  son hijos de la TUI) no es de claunch y sí se detecta.

## Por qué hay huecos

- **Codex con servidor compartido (daemon)**: claunch puede atribuirle los
  hilos cuyo lock conserva y listarlos como abiertos/en reposo. El daemon puede
  mantener cargados varios hilos incluso al cambiar la conversación mostrada;
  por eso claunch no afirma cuál está seleccionado. Tampoco puede asegurar que
  cada hilo cargado siga visible en una terminal. El id de `codex resume <id>`
  por sí solo no basta: dice con qué hilo arrancó, no cuál está seleccionado.
- **Pi en Linux**: Pi cambia el título de su proceso a `pi` y con eso el kernel
  pierde su argv (`/proc/<pid>/cmdline` queda en `pi`). No queda nada que una el
  proceso a su sesión.
- **Procesos elevados** («como administrador»): en Windows se lee su argv, pero
  no su carpeta. Pi necesita la carpeta para saber el proyecto, así que no se
  une; los demás sí (no la usan).
- **Sesiones dentro de WSL** vistas desde Windows (o al revés): son procesos de
  otro sistema y no se ven.
- **Otros usuarios**: en Linux, de sus procesos no se leen ni la carpeta ni los
  descriptores.
- **La sesión inicial**: las uniones por argv (opencode, Pi y `agy
  --conversation`) dicen con qué sesión arrancó el proceso. Si dentro se cambia
  a otra (`/resume`, otra pestaña de opencode), la marca se queda en la primera.
  Las de Codex y Antigravity siguen al lock y no tienen ese problema.
- **Un subcomando o un prompt de una palabra**: `codex hola` se confunde con un
  subcomando y esa sesión no se marca; un subcomando nuevo de un agente que
  claunch no conozca tampoco.
- **Un lock que cambia de manos** (Windows): saber quién tiene un lock cuesta
  y se guarda unos segundos (ver abajo). Si el hilo pasa de una terminal a otro
  proceso que ya estaba en marcha (VS Code, la aplicación), la marca puede
  seguir en la terminal hasta 6 s.

## Cómo se mira

Cada 1,5 s, con la detección de sesiones vivas, y solo si hay sesiones de esos
agentes en el índice (con Claude solo no se mira nada).

- **Windows**: la lista de procesos sale de `NtQuerySystemInformation` (unos
  4 ms). Solo se abren los procesos con nombre de agente (`codex.exe`,
  `opencode.exe`, `agy.exe`, `node.exe`); su línea de comandos y su carpeta se
  leen una vez por proceso, salvo los de Pi interactivo (su carpeta decide la
  sesión) y los que no se dejaron leer, que se releen cada 4 pasadas. Para los
  locks se abre el archivo compartido y se lee un byte: si otro lo tiene
  bloqueado, la lectura falla. Esto no toma ningún lock ni puede estorbar al
  agente. Solo cuando un lock aparece bloqueado se pregunta quién lo tiene
  abierto (`NtQueryInformationFile`, 15-30 ms), y la respuesta se guarda: se
  vuelve a preguntar cada 15 s (cada 6 s si el titular es una terminal del
  agente, la que daría la marca), cuando cambian los procesos de ese agente y
  cuando muere el titular.
- **Linux**: `/proc/<pid>/stat` de todos los procesos. Los candidatos se eligen
  por `comm` (`codex`, `opencode*`, `agy`) y, si no casa, por el nombre de
  `/proc/<pid>/exe`, leído una vez por proceso: `comm` es el nombre con el que
  se invocó, y un enlace `oc -> opencode` se llama `oc`. De los candidatos se
  leen `cmdline`, `cwd` y `fd`, con las mismas relecturas que en Windows.
  `/proc/locks` dice qué locks están bloqueados y por quién; se lee en cada
  pasada, sin guardar los titulares. En Codex, los locks del app-server se
  asocian a cada hilo visible y se presentan como abiertos/en reposo.
- **Procesos de claunch** (`claunch.exe`, `claunch`): se lee su línea de
  comandos una vez, solo para saber si son un `claunch run` (se guarda eso y
  nada más).
- Un proceso se identifica por su pid **y** su hora de creación: los pids se
  reciclan en segundos. Un «padre» nacido después que su hijo es otro proceso.
- Las clases de `ntdll` y el bloque de entorno del proceso que se leen no son
  API pública estable: si un Windows futuro las cambia, claunch se queda sin
  datos (no marca nada) en vez de fallar. Un antivirus que vigile la lectura de
  memoria de otros procesos podría avisar de ello (sin comprobar).

## Privacidad

La línea de comandos de un agente puede llevar el prompt inicial o una clave
(`pi --api-key`). claunch la clasifica en memoria y la suelta: no la guarda en
disco, ni en el log, ni en la caché (que solo conserva qué tipo de proceso es y
qué sesión nombra).

## Sin comprobar en vivo

Las reglas salen del código fuente y de la ayuda de cada agente, no de sesiones
reales:

- que la TUI de Codex en modo embebido tenga el lock de su hilo, y que en modo
  daemon lo tenga el daemon;
- el `presence` de Antigravity: en qué carpeta lo deja el CLI, cuándo lo toma y
  si lo suelta (si no se comporta así, cuenta `--conversation`);
- que opencode en Linux conserve su argv (lanzado por un enlace con otro
  nombre, se reconoce por su ejecutable);
- que Codex en Linux se llame `codex` (lo es con el paquete de npm actual).
