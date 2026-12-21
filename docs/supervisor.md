# Supervisor local

El núcleo del supervisor está disponible en Linux y otros Unix. La TUI y el CLI
comparten un daemon local para registrar y consultar eventos de proceso; cerrar
la TUI no lo termina.

```sh
claunch supervisor status
claunch supervisor start
claunch supervisor stop
```

`claunch run` lo inicia al abrir una sesión administrada, y los clientes que
guardan eventos lo inician si aún no está activo. `serve` inicia el proceso en
primer plano para diagnóstico. `stop` cierra el listener de forma ordenada; el
siguiente cliente puede volver a iniciarlo.

## IPC y almacenamiento

- El IPC usa un socket Unix en `~/.local/share/claunch/runtime/supervisor.sock`
  (o bajo `XDG_DATA_HOME` / `CLAUNCH_DATA_DIR`). El directorio queda con modo
  `0700` y el socket con `0600`.
- El daemon mantiene un `flock` exclusivo en `runtime/supervisor.lock` durante
  toda su vida. Las solicitudes simultáneas de inicio pueden lanzar procesos
  candidatos, pero solo uno adquiere el lock y abre el monitor; los demás
  terminan sin retirar el socket activo. El archivo de lock queda con modo
  `0600` y no se elimina al apagar el daemon, para que distintas generaciones
  del proceso siempre bloqueen el mismo inode.
- Cada solicitud JSON lleva `protocol_version: 1`, tiene un límite de 2 MiB y
  usa una conexión local de una sola petición. Las operaciones actuales son
  `ping`, anexar eventos, listar eventos por conversación y apagar el daemon.
- SQLite guarda eventos con inserción idempotente por `event_id` y unicidad por
  sesión/secuencia, en una transacción que conserva como máximo las 2.000
  secuencias más recientes por conversación. `user_version` controla la
  migración; el journal es WAL y la base queda con modo `0600`.
- Los archivos `process-history` se conservan como copia local y permiten leer
  el historial aunque el daemon esté apagado. Cuando el daemon está activo, la
  consulta mezcla ambas fuentes por secuencia. Un catálogo grande consulta una
  sola vez qué conversaciones tienen eventos replicados en SQLite.
- En Unix, si stdin es una terminal, el arnés se conecta a una PTY que retransmite
  entrada, salida y cambios de tamaño. La salida se conserva en
  `runtime/output/<log_id>.log`, con modo `0600`, máximo de 8 MiB por sesión y
  limpieza diaria de archivos con más de 30 días. Un recolector separado
  (`claunch __capture-pty`) conserva salida de hijos que siguen escribiendo
  después de terminar el arnés raíz.

## Historial de procesos y eventos

Cada marcador de sesión viva mantiene un inventario de procesos observados bajo
el árbol del arnés: identidad local (`pid` y `proc_start`), nombre, estado
(`running`, `ended` o `detached`), primera y última observación, código de
salida si se conoce, set de origen y `output_log_id` del log PTY si existe. No se
guarda `argv` ni salida fuera del log privado.

Los archivos `process-history` se escriben de forma atómica, con permisos
privados en Unix, y conservan como máximo 500 procesos y 2.000 eventos por
sesión. Los eventos tienen `schema_version: 1`, un `event_id` estable derivado
del arnés, PID, identidad de proceso, tipo y hora, y secuencias crecientes por
conversación. Los tipos incluyen `process_started`, `process_ended`,
`process_detached`, `process_recovered` y
`local_process_lost_after_host_restart`.

Antes de que el arnés publique el id de su conversación, el marcador se archiva
con la identidad provisional `claunch:<pid>`. Cuando llega el id real, el
historial provisional se migra a la conversación definitiva, deduplicando por
`event_id` y conservando procesos y set.

Al terminar el proceso raíz, `finish_marker` fija su código de salida y separa
los descendientes que siguen vivos antes de archivar y borrar el marcador. Los
marcadores huérfanos que encuentra un escaneo también se completan y archivan.

En Linux, al reabrir claunch se compara el `boot_id` guardado en la identidad de
cada proceso con el arranque actual. Si no coincide, el evento identifica que el
proceso local se perdió durante un reinicio del host
(`local_process_lost_after_host_restart`) y el mapa lo distingue de una
finalización normal. Esto no prueba si un trabajo iniciado por SSH o un gestor
remoto sobrevivió; su estado queda sin comprobar hasta consultar ese gestor. En
otros sistemas la causa sigue siendo desconocida si no se obtuvo el código de
salida.

`claunch sessions --json` expone `process_history` (set, procesos y últimos 100
eventos) y, para sesiones vivas, los mismos campos de proceso con `set` y
`exit_code`. El detalle del mapa muestra procesos activos, finalizados,
separados y perdidos al reiniciar, con su último sondeo o finalización.

## Alcance actual

El daemon persiste eventos de procesos observados y se mantiene separado de la
TUI. Mientras haya marcadores de sesiones abiertas, sondea el árbol local cada
500 ms y archiva las transiciones aunque la TUI esté cerrada. Si el daemon no
está disponible, la TUI conserva su sondeo como alternativa; en las pruebas el
sondeo del cliente se aísla del supervisor real del equipo.

Todavía no administra ejecuciones como jobs relanzables ni cubre comandos de
arneses externos; tampoco administra tareas, permisos, conversaciones ni jobs
remotos, ni implementa el IPC de named pipes de Windows. En Windows el comando
`supervisor` informa de que no está disponible, pero el historial local, los
eventos y el sondeo de la TUI siguen funcionando. El rastreo del sistema
operativo parte de sondeos del árbol de procesos, así que comandos más breves
que el intervalo pueden no aparecer; tampoco descubre procesos iniciados fuera
del árbol administrado ni garantiza observar todos los comandos del arnés. El
proceso raíz del arnés se apunta al lanzarlo y su exit code se toma del `wait`
local; la captura de hijos muy breves sigue sujeta al intervalo de sondeo.

La salida PTY contiene la pantalla del arnés y puede incluir texto sensible o
entradas que el terminal repite; permanece en almacenamiento privado del usuario
y expira al limpiarse después de 30 días. El lector interno entrega fragmentos
UTF-8 seguros de hasta 32 KiB, sin escapes ANSI ni controles de terminal.

Si se actualiza claunch mientras una instancia sigue abierta, Linux puede
conservar su ruta como `.../claunch (deleted)`. Los lanzamientos de sesiones y el
recolector PTY vuelven a resolver `claunch` desde `PATH` al iniciar cada proceso
hijo, y los scripts de arranque generados comprueban la ruta al ejecutarse.
