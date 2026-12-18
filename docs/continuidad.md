# Continuidad por límites

Claunch permite definir umbrales por arnés en `config.toml`:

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

Las políticas son opt-in y se desactivan si no tienen `enabled = true`. La
configuración rechaza porcentajes fuera de orden, métricas con antigüedad cero,
destinos repetidos, el arnés de origen como destino, Pi y arneses desactivados.
Una política activa siempre requiere `require_approved_policy = true`.
El evaluador común vuelve a comprobar `enabled`; tener umbrales escritos en la
configuración no habilita avisos ni derivaciones por sí solo.

`window_selection` admite `most_pressed_active`, `five_hours`, `weekly` o
`monthly`. La métrica disponible es el porcentaje de cuota publicada por el
proveedor; el porcentaje de tokens diarios no se interpreta como cuota. La vista
de límites muestra la cuota actual, el periodo elegido, los tres umbrales y el
orden de destinos. La evaluación usa el porcentaje más alto que publica el arnés
en el periodo elegido;
si no hay métrica compatible o su lectura supera `max_metric_age_seconds`, no
calcula un estado de cuota utilizable. No deriva porcentajes de tokens diarios.
Al cambiar a aviso, preparación o umbral crítico, la TUI muestra un aviso una
vez por transición, sin repetirlo en cada actualización del dato.

Cuando el uso llega a `handoff_percent`, la TUI solo deriva una tarea `in_progress`
si está vinculada sin ambigüedad a una sesión de un set activo. El origen debe
estar cerrado, tener procesos observados y terminados, y no puede haber otra
sesión viva escribiendo en la misma carpeta de trabajo. La primera opción de
`destinations` que tenga arnés instalado y una métrica reciente por debajo del
límite de destino recibe un checkpoint y una sesión nueva. No se mata ni se
pausa una sesión activa para forzar la transferencia.

El checkpoint registra contexto del set y tareas abiertas. La tarea conserva
su responsable original hasta que el receptor lee el checkpoint y confirma por
`coordination_task_handoff_confirm`; esa operación transfiere la responsabilidad
de forma transaccional y bloquea actualizaciones tardías del agente anterior.
Si el lanzamiento falla, claunch cancela la reserva y mantiene la tarea con el
origen. Una reserva pendiente se puede reanudar después de reiniciar claunch,
si el origen sigue detenido, no hay escritor concurrente y la política todavía
autoriza el destino.

Antes de reanudar, claunch comprueba si el miembro receptor ya tiene una sesión
viva o si existe historial durable de procesos asociados a esa identidad. Si el
receptor sigue vivo, espera su confirmación. Si ya hubo actividad pero no llegó
la confirmación, conserva el handoff pendiente y avisa que requiere revisión;
no repite el lanzamiento a ciegas. Los procesos se archivan incluso antes de
que el arnés publique el id de conversación, bajo un id provisional asociado
al miembro. Cuando aparece el id real, claunch migra el historial local y usa
ids de evento estables para no duplicar las notificaciones de proceso.

El flujo es deliberadamente conservador: si no hay una tarea única, sesión
indexada, procesos observados terminados, métrica fresca o destino disponible,
se muestra el umbral y no se deriva nada. Las sesiones externas y los procesos
remotos no supervisados siguen fuera de esta garantía. Los pendientes generales
que no sean tareas del set aún no tienen campos estructurados en el checkpoint.

