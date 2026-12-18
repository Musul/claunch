# Supervisor local

El núcleo del supervisor está disponible en Linux y otros Unix. La TUI, el CLI
y MCP comparten un daemon local para registrar y consultar eventos de proceso;
cerrar la TUI no lo termina.

```sh
claunch supervisor status
claunch supervisor start
claunch supervisor stop
```

El CLI y MCP lo inician al guardar eventos si aún no está activo; `claunch run`
también lo inicia al abrir una sesión administrada. `serve` inicia el proceso en
primer plano para diagnóstico. `stop` cierra el listener de forma ordenada; el
siguiente cliente puede volver a iniciarlo.

## IPC y almacenamiento

- El IPC usa un socket Unix en
  `~/.local/share/claunch/runtime/supervisor.sock` (o bajo
  `XDG_DATA_HOME` / `CLAUNCH_DATA_DIR`). El directorio queda con modo `0700` y
  el socket con `0600`.
- El daemon mantiene un `flock` exclusivo en
  `runtime/supervisor.lock` durante toda su vida. Las solicitudes simultáneas
  de inicio pueden lanzar procesos candidatos, pero solo uno adquiere el lock
  y abre el monitor; los demás terminan sin retirar el socket activo. El archivo
  de lock queda con modo `0600` y no se elimina al apagar el daemon, para que
  distintas generaciones del proceso siempre bloqueen el mismo inode.
- Cada solicitud JSON lleva `protocol_version: 1`, tiene un límite de 2 MiB y
  usa una conexión local de una sola petición. Las operaciones actuales son
  `ping`, anexar eventos, listar eventos por conversación y apagar el daemon.
- SQLite guarda eventos con inserción idempotente por `event_id` y unicidad por
  sesión/secuencia, en una transacción que conserva como máximo las 2.000
  secuencias más recientes por conversación. `user_version` controla la
  migración; el journal es WAL y la base queda con modo `0600`.
- Los archivos `process-history` se conservan como copia local y permiten leer
  el historial aunque el daemon esté apagado. Cuando el daemon está activo, la
  consulta mezcla ambas fuentes por secuencia.
- En Unix, si stdin es una terminal, el arnés se conecta a una PTY que retransmite
  entrada, salida y cambios de tamaño. La salida se conserva en
  `runtime/output/<log_id>.log`, con modo `0600`, máximo de 8 MiB por sesión y
  limpieza diaria de archivos con más de 30 días. Un recolector separado conserva
  salida de hijos que siguen escribiendo después de terminar el arnés raíz.

## Alcance actual

El daemon persiste eventos de procesos observados y se mantiene separado de la
TUI. Mientras haya marcadores de sesiones abiertas, sondea el árbol local cada
500 ms y archiva las transiciones aunque la TUI esté cerrada. Si el daemon no
está disponible, la TUI conserva su sondeo como alternativa. Todavía no administra ejecuciones como jobs relanzables ni cubre comandos de
arneses externos; tampoco administra tareas, permisos,
conversaciones ni jobs remotos, ni implementa el IPC de named pipes de Windows.
La vista central de chat y el detalle del mapa muestran los últimos procesos
observados de la sesión seleccionada, con estado, código de salida disponible
y la hora relativa del último sondeo o finalización observada. `l` abre desde
el chat el log PTY más reciente de esa sesión, muestra hasta 8 KiB recientes y
`r` lee más salida; el visor indica que el log puede mezclar texto de varias
herramientas. Solo hay visor si la sesión tiene captura PTY administrada. El mapa incluye
los mismos detalles cuando hay espacio. Esas partes de ejecución gestionada
siguen pendientes en F1/F2. Para Codex integrado, claunch consume los eventos estructurados
`item/started` y `item/completed` del App Server; OpenCode aporta los eventos
JSONL Bash cuando su CLI los incluye: el chat
muestra comando, estado, duración y código de salida cuando el protocolo los
entrega, y reconstruye la lista desde los items del hilo al reabrirlo. También
asocia las deltas de salida al comando y las guarda en `chat_execution` en la
SQLite privada del supervisor. El esquema v4 conserva además las horas de inicio
y fin observadas, y los vínculos disponibles de ejecución/set/miembro/tarea. La
tarea se captura al observar por primera vez el comando y solo se atribuye si
hay una única tarea activa para ese miembro; MCP identifica ese vínculo como
`unique_active_assignee`. La vista muestra cuándo se ejecutó o terminó el comando. Si el
arnés solo entrega un resultado final con duración, la hora de inicio se estima
a partir de esa duración. Los registros previos a la migración conservan sus
estados y salidas, pero sus horas quedan desconocidas. Conserva hasta 64 KiB
recientes por comando, 100 ejecuciones por sesión y 1.000 en total; elimina
registros después de 30 días. Claude integrado también persiste el uso de Bash y
su resultado final cuando el flujo `stream-json` los entrega; por diseño no se
inventa un exit code ausente. Se rehidratan estado, código y salida al abrir de nuevo el chat. Esta
persistencia no convierte el comando en un job relanzable. La salida puede
contener datos sensibles y aparece en el chat local. Las
asignaciones y opciones que coinciden con patrones frecuentes de credenciales
se enmascaran en el texto del comando. Esto cubre Codex y OpenCode integrados,
no los arneses abiertos externamente. El rastreo del sistema operativo parte de sondeos del árbol de
procesos, así que comandos más breves que el intervalo
pueden no aparecer; tampoco descubre procesos iniciados fuera del árbol
administrado ni garantiza observar todos los comandos del arnés. El proceso raíz
del arnés se apunta al lanzarlo y su exit code se toma del `wait` local; la
captura de hijos muy breves sigue sujeta al intervalo de sondeo. La salida PTY
contiene la pantalla del arnés y puede incluir texto sensible o entradas que el
terminal repite; permanece en almacenamiento privado del usuario y expira al
limpiarse después de 30 días. El agente solo puede leer el log asociado a los
eventos de su miembro del set, con fragmentos de hasta 32 KiB.

En Linux, al reabrir claunch se compara el `boot_id` guardado en la identidad de
cada proceso con el arranque actual. Si no coincide, el evento identifica que el
proceso local se perdió durante un reinicio del host y el chat/mapa lo distingue
de una finalización normal. Esto no prueba si un trabajo iniciado por SSH o un
gestor remoto sobrevivió; su estado queda sin comprobar hasta consultar ese
gestor. En otros sistemas la causa sigue siendo desconocida si no se obtuvo el
código de salida.

Si se actualiza claunch mientras una instancia sigue abierta, Linux puede
conservar su ruta como `.../claunch (deleted)`. Desde esta versión, los
lanzamientos de sesiones, subagentes y el recolector PTY vuelven a resolver
`claunch` desde `PATH` al iniciar cada proceso hijo. Los scripts de arranque
generados también comprueban la ruta al ejecutarse y usan `PATH` si el binario
capturado ya fue sustituido. La instalación/actualización y la configuración de
MCP también eligen un binario vigente. Una instancia que ya estaba abierta
antes de instalar esta corrección debe reiniciarse una vez para cargarla; que haya otra
sesión de Claude en el set no cambia la ruta del ejecutable usado para iniciar
Codex u otro subagente.
Para un miembro principal del set que aún no tiene sesión asociada, una
notificación `delivery="principal"` inicia su arnés con la identidad de ese
miembro. Si ya tiene una sesión viva, el mensaje queda en el buzón del principal
para su siguiente turno. Solo `delivery="subagent"` inicia una sub sesión
auxiliar vinculada al miembro. Las tareas asignadas y respuestas entre sets
devuelven por separado el estado de negocio y el estado de la notificación, con
el error de inicio cuando lo hay.
