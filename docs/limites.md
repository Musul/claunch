# Límites de uso de los agentes

claunch muestra en la cabecera una fila con todos los agentes instalados, cada uno en su color y con **un solo valor**: el
porcentaje de su ventana más apurada o, si el agente no tiene porcentaje, su consumo de hoy. La tecla `u` abre el panel de
detalle con la comparación de ventanas, el desglose del consumo, la antigüedad
del dato y de dónde sale. `claunch usage` imprime lo mismo en la terminal.

```
claude 61% · codex 12% · opencode 76% · agy sin datos · pi 0,7M · 74M · $0,42 hoy     u detalle
```

Si un dato no se puede leer con fiabilidad, el agente sigue en la fila con «sin datos» y el panel explica el motivo. En
cabeceras estrechas la fila se acorta (separadores, cifras del consumo, «sin datos» → «–», «límite · HH:MM» → «límite» y, por
último, sin el «hoy» del consumo). Con 100 columnas o más salen siempre todos; por debajo, si aun así no caben, se ocultan
primero los que no tienen datos y luego los menos apurados; los que quedan van de más a menos apurado y lo oculto se resume en
«+N». El panel `u` los enseña siempre todos.

El panel `u` empieza con una tabla comparativa de ventanas de **5 horas, semana y
mes**. Cada celda resume el porcentaje usado, una barra y el reinicio próximo;
los límites alcanzados se marcan en rojo y con `!`. «No compatible», «sin datos»,
«vencido» y «desactivado» son estados distintos; ninguno se representa como 0 %.
El detalle inferior complementa la tabla con fuente, antigüedad, presupuestos,
avisos y consumo de hoy; no vuelve a dibujar las mismas barras y porcentajes.
Si una fuente devuelve un último dato junto a un error, el panel lo atenúa y
muestra el motivo.

Para apagarlo: `show_usage = false` en `[general]`. Entonces no se lanza nada (ni la API de Claude, ni `opencode api`, ni agy)
y la fila de la cabecera muestra solo los agentes instalados.

## Qué lee y qué lanza claunch

Regla general: **local primero, red solo si hace falta**. claunch **no lee credenciales de ningún agente** salvo, como hasta
ahora, la de Claude Code.

| Agente | Qué se muestra | De dónde sale | Red | Cada cuánto |
|---|---|---|---|---|
| Claude Code | ventanas de 5 h, semana y semana por modelo | `GET api.anthropic.com/api/oauth/usage` con el token OAuth de `~/.claude/.credentials.json` (lo mismo que `/usage`) | sí, la de claunch | 1 min, compartido entre todas las ventanas de claunch; respeta los 429 |
| Codex | ventanas que manda el servidor (hoy, 5 h y semana) y plan | el último evento `token_count.rate_limits` de sus rollouts (`~/.codex/sessions/**/rollout-*.jsonl`), también de los hilos ocultos (subagentes, `exec`…) | no | 1 min |
| opencode | plan Go: 5 h, semana y mes; presupuestos de OpenCode Console | `opencode api experimental.usage.limits` (lo resuelve el propio opencode con sus credenciales) | sí, la de opencode | al abrir claunch, cada 5 min y con `r` en el panel |
| opencode | consumo de hoy y «límite alcanzado · vuelve a las HH:MM» | su base `opencode.db` (solo lectura): mensajes del asistente de hoy y errores `provider.go-limit` | no | 1 min |
| Antigravity | cuota semanal por grupo de modelos | `agy -p "/usage" --output-format json` (agy 1.1.11 o posterior) | sí, la de agy | **solo** con `r` en el panel o `claunch usage --agy` |
| Pi | consumo de hoy (Pi no tiene límites propios) | `message.usage` de sus sesiones JSONL | no | 1 min |

Detalles por agente:

- **Claude**: el token solo vive en memoria durante la consulta; nunca se registra, se muestra ni se escribe. claunch no lo
  renueva (rotaría las credenciales de Claude Code). La última lectura, sin token, queda en `<datos>/usage.json`, compartida con
  las demás ventanas de claunch (también con las de la 0.4, que siguen leyéndolo). La `r` del panel no adelanta esta consulta:
  sigue su minuto y la caché compartida, como en la 0.4 (así no se gastan consultas ni se provocan 429).
- **Codex**: son los porcentajes de la cuenta que manda el servidor, pero solo se registran cuando se usa Codex **en este
  equipo**, así que el dato puede ser viejo: el panel dice su antigüedad («dato de hace 4 meses»). Una ventana cuyo reinicio
  ya pasó no tiene dato (no se pinta 0 %: pudo haber uso desde otro equipo); si no queda ninguna, «sin datos». El porcentaje no
  se recorta (Codex puede pasar de 100 %). Nada de `codex app-server` ni de red. **Sin prueba real**: en el equipo donde se
  desarrolló no hay sesión de Codex reciente, así que solo se probó con datos inventados con la forma de sus rollouts.
- **opencode**: el porcentaje exacto exige haber iniciado sesión en OpenCode Console (`opencode auth login`). Sin sesión,
  opencode responde `data: null` y la fila muestra el consumo de hoy; el panel explica cómo iniciar sesión. **Sin
  estimaciones**: sin Console no hay porcentaje. Cada `opencode api` escribe una línea en el log de opencode. De la respuesta
  solo se usan las ventanas y los presupuestos; el workspace (id de organización, nombre, URL) no se guarda ni se registra.
- **Antigravity**: ejecutar agy usa la red con la cuenta del usuario, arranca un binario grande y puede disparar su
  actualizador; por eso solo se hace cuando el usuario lo pide. Se ejecuta en la carpeta de datos de claunch (no se toca ningún
  repo), en segundo plano y con 60 s como máximo (suele tardar unos 20 s). Entre medias se muestra el último dato con su
  antigüedad; caduca al pasar su hora de reinicio. Con un agy antiguo, o con `GEMINI_API_KEY` (sin cuota de cuenta), «sin
  datos» con el motivo.
- **Pi**: gasta de los planes de cada proveedor y no guarda límites. Su coste es una estimación a **precio de lista** que Pi
  calcula siempre, también con suscripción (el panel lo indica).

## Consumo de hoy

«Hoy» empieza a las 00:00 locales e incluye los subagentes. La fila muestra tres cifras: **tokens sin caché** (entrada nueva +
salida), **tokens totales** (con la caché leída y escrita) y **coste**; en anchos estrechos se quita primero el coste y luego el
total. Cada agente cuenta los tokens a su manera, así que se normalizan antes de sumar:

| Agente | entrada nueva | caché leída | caché escrita | salida (con razonamiento) |
|---|---|---|---|---|
| opencode | `tokens.input` | `tokens.cache.read` | `tokens.cache.write` | `tokens.output + tokens.reasoning` |
| Pi | `usage.input` | `usage.cacheRead` | `usage.cacheWrite` | `usage.output` (ya incluye `reasoning`) |

## Procesos hijos

`opencode api` y `agy -p` se lanzan fuera del hilo de la interfaz, con la entrada nula, sin ventana ni consola compartida en
Windows (`CREATE_NO_WINDOW`) y en una sesión propia en Unix (`setsid`). Su salida va a un archivo temporal de
`<datos>/usage/` (una tubería podría no cerrarse nunca si el hijo deja algo en segundo plano) que no se queda en disco aunque
claunch termine a mitad de la consulta: en Unix pierde su nombre nada más crearse (0600) y en Windows se borra en cuanto lo
cierran claunch y el hijo (`FILE_FLAG_DELETE_ON_CLOSE`). Su salida de errores se descarta. Al vencer el plazo (20 s para
opencode, 60 s para agy) se mata al proceso. En el log de claunch solo queda el motivo de un fallo, nunca la salida.

## Archivos

| Ruta | Qué guarda |
|---|---|
| `<datos>/usage.json` | última lectura de la API de Claude, sin token (formato de la 0.4, sin cambios) |
| `<datos>/usage/opencode.json` | último resultado bueno de `opencode api`: solo ventanas y presupuestos |
| `<datos>/usage/antigravity.json` | último resultado bueno de `agy -p "/usage"` |

Los dos últimos llevan `{"version":1,"saved_ms":…,"usage":…}`; otra versión se ignora. `<datos>` es `%LOCALAPPDATA%\claunch`
en Windows y `~/.local/share/claunch` en Linux (o `CLAUNCH_DATA_DIR`).

## `claunch usage`

```
claunch usage [--json] [--agy]
```

Recorre los agentes activos e instalados y consulta una vez cada fuente; Antigravity solo con `--agy` (sin la opción, su último
dato guardado). Se ejecuta aunque `show_usage = false`, porque es una orden explícita. Sale con código 0 si al menos un agente
tiene datos y con 1 si ninguno.

Con `--json` (contrato nuevo de la 0.5; ya no imprime la respuesta cruda de api.anthropic.com):

```json
{"version": 1,
 "agents": [{"harness": "claude", "state": "ready", "reason": null,
             "usage": {"harness": "claude", "plan": "Max", "windows": [{"label": "semana", "short": "semana", "pct": 61.0,
                       "resets_ms": 1795392000000, "active": true, "limited": false, "rank": 1}],
                       "today": null, "notice": null, "budgets": [], "source": "api", "observed_ms": 1795000000000,
                       "fetched_ms": 1795000000000}}]}
```

`state` es `ready`, `loading`, `no-data` (con `reason`) o `disabled`; `usage` es el último dato (puede venir con `no-data`) o
`null`. `pct` es el porcentaje **usado**, sin recortar; `source` es `api`, `agent-cli`, `local-log` o `local-db`.

## Sin verificar

- Codex: todo, con datos inventados (no hay sesión de Codex en el equipo de desarrollo).
- opencode: qué hace `opencode api` si su servicio no está en marcha (podría arrancarlo y dejarlo vivo); si opencode escribe algo
  antes del JSON (se busca a partir del primer `{`); nombres de ventana de `provider.go-limit` distintos de «5 hour» (entonces
  solo se muestra el aviso).
- Antigravity: grupos o ventanas distintos de los semanales vistos en la respuesta real (otras ventanas salen con su nombre tal
  cual y sin orden especial); cuotas por cantidad en vez de fracción (salen «sin dato»).
- Pi: si `cacheWrite1h` es parte de `cacheWrite` (no se suma).
