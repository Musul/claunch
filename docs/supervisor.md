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
- Cada solicitud JSON lleva `protocol_version: 1`, tiene un límite de 2 MiB y
  usa una conexión local de una sola petición. Las operaciones actuales son
  `ping`, anexar eventos, listar eventos por conversación y apagar el daemon.
- SQLite guarda eventos con inserción idempotente por `event_id` y unicidad por
  sesión/secuencia. `user_version` controla la migración; el journal es WAL y
  la base queda con modo `0600`.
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
está disponible, la TUI conserva su sondeo como alternativa. Todavía no
administra ejecuciones de comandos, captura salida, tareas, permisos,
conversaciones ni jobs remotos; tampoco implementa el IPC de named pipes de
Windows. Esas partes siguen pendientes en F1/F2. El rastreo actual parte de
sondeos del árbol de procesos, así que comandos más breves que el intervalo
pueden no aparecer; tampoco descubre procesos iniciados fuera del árbol
administrado ni garantiza observar todos los comandos del arnés. El proceso raíz
del arnés se apunta al lanzarlo y su exit code se toma del `wait` local; la
captura de hijos muy breves sigue sujeta al intervalo de sondeo. La salida PTY
contiene la pantalla del arnés y puede incluir texto sensible o entradas que el
terminal repite; permanece en almacenamiento privado del usuario y expira al
limpiarse después de 30 días. El agente solo puede leer el log asociado a los
eventos de su miembro del set, con fragmentos de hasta 32 KiB.
