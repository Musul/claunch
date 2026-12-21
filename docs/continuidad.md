# Continuidad por límites

Claunch permite definir umbrales por arnés en `config.toml`. Las políticas son
**opt-in**: por defecto están vacías y no se activan hasta escribir
`enabled = true`.

```toml
[continuity.harness.claude]
enabled = true
warn_percent = 75
prepare_percent = 85
handoff_percent = 90
window_selection = "most_pressed_active"
destinations = ["codex", "opencode"]
max_metric_age_seconds = 120
destination_max_used_percent = 70
cooldown_seconds = 300
max_hops_per_task = 2
require_approved_policy = true
```

La configuración se valida al cargar y al guardar:

- Los porcentajes deben cumplir `warn_percent < prepare_percent <
  handoff_percent <= 100` y `destination_max_used_percent <= 100`.
- `max_metric_age_seconds`, `cooldown_seconds` y `max_hops_per_task` deben ser
  mayores que cero.
- Los destinos no pueden repetirse, no pueden ser el arnés de origen ni Pi, y
  el arnés destino debe estar habilitado en `[harness.<id>]`.
- Pi no puede ser origen de una política activa (todavía no publica métricas de
  cuota para continuidad).
- Una política activa requiere al menos un destino y
  `require_approved_policy = true`.
- El evaluador común vuelve a comprobar `enabled`: tener umbrales escritos en la
  configuración no habilita avisos por sí solo, y `ContinuityConfig::policy`
  ignora las políticas apagadas. Una política deshabilitada puede conservar
  umbrales escritos y `require_approved_policy = false`.

`window_selection` admite `most_pressed_active`, `five_hours`, `weekly` o
`monthly`. La métrica disponible es el porcentaje de cuota publicada por el
proveedor; el porcentaje de tokens diarios no se interpreta como cuota. La
evaluación usa el porcentaje más alto que publica el arnés en el periodo
elegido. Si no hay una métrica compatible, está vencida respecto a
`max_metric_age_seconds` o su hora de reinicio ya pasó, no se calcula un estado
de cuota utilizable. Para Claude, si todas las ventanas del periodo están
inactivas, se conserva el respaldo histórico de sus ventanas con dato.

Los estados del evaluador son `Disabled` (desactivada), `Missing` (sin métrica),
`Stale` (dato vencido), `Below` (normal), `Warn` (aviso), `Prepare`
(preparación) y `Handoff` (umbral crítico). Al cambiar a aviso, preparación o
umbral crítico, la TUI muestra un aviso una sola vez por transición, sin
repetirlo en cada actualización del dato. La vista de límites (`u`) añade bajo
cada arnés con política activa una línea con el porcentaje o estado actual, la
ventana elegida, los tres umbrales y el orden de destinos configurado.

En esta entrega las políticas **solo producen avisos y la línea informativa de
límites**: no deriva ni mueve tareas automáticamente, ni pausa o mata sesiones.
La transferencia automática de tareas se integrará con Agent Intercom en una
entrega posterior (PR7). El traspaso manual (`c`) sigue disponible y genera un
checkpoint con metadatos, estado Git, inventario de procesos observado e
instrucción de idioma; ver [traspaso](traspaso.md).

El modal **Integraciones opt-in** (`I`) muestra cuántas políticas hay
configuradas y activas y abre una ficha con el estado por arnés; las políticas
siguen viviendo en `[continuity.harness.<id>]` de `config.toml`. Las sesiones
externas y los procesos remotos no supervisados quedan fuera de esta
evaluación.
