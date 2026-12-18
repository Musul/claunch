# MCP de claunch

`claunch mcp serve --stdio` inicia un servidor MCP local. Lee una solicitud
JSON-RPC por línea desde stdin y escribe únicamente respuestas MCP por stdout;
los errores de arranque van a stderr. El cliente MCP debe cerrar stdin al
desconectarse.

En `initialize`, claunch añade al campo MCP `instructions` el idioma configurado
cuando `[language].enforce = true`. Los clientes que incorporan instrucciones
del servidor al contexto reciben esta guía antes de usar herramientas. Es una
instrucción de contexto, no una restricción técnica: no puede garantizar el
idioma en clientes que ignoran `instructions`, ni traducir la respuesta.

Además de consultas generales, el servidor expone coordinación con el token
emitido al abrir un set o, para una sesión local reconocible, cuando el proceso
ancestro identifica el arnés y su carpeta coincide con un único miembro de un
set activo. Si hay varias coincidencias o no se puede identificar el arnés, no
se infiere una identidad. Ese token limita cada llamada al miembro y al set
correspondientes. Las acciones no añaden repositorios ni leen historiales
privados. Los mensajes usan `delivery="principal"` por defecto y solo crean
subagentes con `delivery="subagent"` explícito. Las conversaciones externas
se asocian a un miembro cuando arnés y repositorio dan una única coincidencia;
si hay más de una, claunch conserva la sesión sin vincular y reporta la
ambigüedad en el registro. La delegación a otro arnés
requiere que el usuario la haya pedido explícitamente. Pi no está habilitado
para coordinación automática.

## Herramientas

| Herramienta | Argumentos | Resultado |
|---|---|---|
| `agents_list` | Ninguno | Arneses, configuración, sesiones contadas y disponibilidad (`agents --json`). |
| `sessions_list` | `harness`, `repo`, `limit` opcionales | Sesiones indexadas, repo, rama y estado; incluye inventario y últimas 100 transiciones durables de procesos por sesión/set; omite prompts, argumentos y salida de procesos (`sessions --json`). |
| `sets_list` | Ninguno | Sets configurados y entradas sin abrirlos (`sets --json`). |
| `usage_get` | `refresh_antigravity` opcional | Límites y consumo (`usage --json`). Si se activa, pregunta explícitamente a Antigravity y puede tardar. |
| `coordination_context` | Ninguno | Identidad acotada, miembro y sesión vinculada (si se conoce), rol, repo, tareas, miembros principales e instrucciones del set actual. Las sesiones hijas aparecen por separado en `subagents`, con su `parent_member_id`. |
| `coordination_runtime_events_read` | `after_id`, `limit` opcionales | Eventos durables de procesos locales vinculados a este miembro: inicio/fin, exit code disponible, separación y recuperación. El cursor permite releer sin duplicar; argv y salida no se incluyen. |
| `coordination_execution_log_read` | `log_id`, `offset`, `limit` opcionales | Fragmento de hasta 32 KiB del log PTY asociado a un evento del miembro. El acceso se valida contra run/miembro; la salida del arnés puede contener información sensible. |
| `coordination_command_executions_list` | `session_id`, `limit` opcionales | Comandos estructurados de Codex y eventos Bash de OpenCode vinculados al miembro, con estado, exit code, duración, horas de inicio/fin observadas y tamaño de salida. Incluye `set_run_id` y `member_id`; `task_id` solo aparece cuando hay una única tarea activa asignada y se marca `task_link_kind=unique_active_assignee`. No incluye salida. |
| `coordination_command_execution_read` | `session_id`, `execution_id`, `offset`, `limit` | Fragmento de hasta 32 KiB de salida estructurada y los vínculos disponibles con set, miembro y tarea. Valida pertenencia de la sesión al miembro y entrega cursor UTF-8 seguro. |
| `coordination_skills_list`, `coordination_skill_read` | `skill_id` devuelto por la lista | Descubre y lee skills disponibles en los directorios locales del usuario y del repo para el arnés autenticado (por ejemplo, contexto de `mac-build`). El contenido se devuelve como referencia; no se instala ni ejecuta. |
| `coordination_set_propose` | Nombre, miembros `{repo, harness, branch?, title?}`, clave idempotente | Solo el principal propone un set nuevo. No cambia la configuración ni abre sesiones hasta la aprobación humana con `claunch coordination approve <id>`; aprobar guarda y abre el set. La primera conversación reanudada queda como principal; si todas son nuevas, lo será la primera. |
| `coordination_proposals_list` | Ninguno | Lee propuestas y decisiones de la ejecución del set actual. |
| `coordination_message_send` | Miembro destinatario, texto, clave idempotente y modo opcional | `delivery="principal"` (predeterminado) deja el mensaje en el buzón de la sesión vinculada y no abre conversaciones auxiliares; `delivery="subagent"` abre explícitamente una sub sesión si el destino está disponible. `coordination_messages_read` muestra modo, estado, motivo y error. Al responder a una notificación, usa su `notification_id` como `reply_to`. El chat Codex central carga los 50 mensajes entrantes más recientes y sigue los nuevos por cursor, sin mezclar historiales privados ni otros sets. |
| `coordination_task_create` | Responsable, título, instrucciones y clave idempotente | Asigna una tarea y la encola para el principal del miembro; no abre automáticamente un subagente. Devuelve `notification_id`, modo, estado, motivo, `delivery_error` literal y cantidad de procesos iniciados. |
| `coordination_message_retry` | `notification_id` y `delivery` opcional | El emisor o el principal pueden reintentar una entrega fallida o cambiar una entrega principal pendiente a `subagent`. Claunch solo inicia el subagente si el destino está inactivo. |
| `coordination_task_handoff_confirm` | `transfer_id` | Solo el miembro receptor de un handoff preparado puede confirmarlo. `coordination_context` marca la tarea con `pending_handoff_id` mientras espera; nadie puede actualizarla por MCP hasta que el receptor la confirme o claunch cancele el intento. La operación transaccional cambia el responsable y la generación de la tarea. |
| `coordination_sets_list`, `coordination_cross_set_send` | `target_run_id`, pregunta, clave idempotente y modo opcional | Consulta al principal de otro set. `delivery="principal"` conserva la consulta para el siguiente turno; `delivery="subagent"` abre explícitamente una sub sesión. `dispatched` solo indica que inició la entrega, no que haya respuesta. |
| `coordination_cross_set_wait` | `request_id`, `timeout_ms` opcional | Espera hasta 120 s por la respuesta a una consulta propia. Devuelve `answered` con el texto o `pending` si vence el plazo; la consulta permanece en la bandeja. |
| `coordination_cross_set_inbox`, `coordination_cross_set_reply` | `request_id` y respuesta | Lee y responde consultas entre sets. La respuesta se registra como `request_status="answered"`; el campo `delivery` informa por separado si la notificación al principal solicitante inició, sigue pendiente o falló, junto con el motivo y error literal. |
| `coordination_branches_list`, `coordination_delegate` | Miembro repo, rama elegida, arnés, instrucción autorizante y tarea | Abre un subagente vinculado al solicitante. En tmux queda en segundo plano y se identifica bajo `<set> · Subagentes`; el arnés destino debe ser Claude Code, Codex, OpenCode o Antigravity. |
| `coordination_turn_finished` | Ninguno | Marca el fin del turno y despacha lo que esperaba en la cola. Si el arnés omite esta llamada, claunch también sincroniza el estado al detectar que la sesión quedó en reposo; mientras siga ocupada, los mensajes siguen en cola y no se presentan como entregados. |

Al abrir un set, claunch crea una identidad independiente y se la entrega a
cada agente, también al reanudar una conversación existente. Si hay una
conversación reanudada o bifurcada, la primera de ellas según el orden del set
es principal; si todas son nuevas, la primera sesión nueva es principal. El
contexto MCP muestra el ID principal y la lista de conversaciones asociadas al
miembro. claunch conserva esa relación para varias sesiones del mismo miembro.
Una conversación no puede abrirse simultáneamente bajo dos sets activos: así
su identidad sigue siendo inequívoca al reabrirla desde la vista central.
Para continuar una conversación previa, configura la entrada del set con esa
sesión o con «última»; una entrada «nueva» crea una conversación vacía por diseño.
Los chats Codex nuevos abiertos desde la vista central heredan la identidad del
chat seleccionado; desde un repo, claunch la resuelve por arnés y repo solo si
hay exactamente un miembro activo coincidente. Al reabrir desde la vista central
una conversación Codex aún no asociada, intenta la misma resolución por repo.
Si más de un set coincide, avisa y no asigna una identidad de forma arbitraria.
Cuando un arnés no entrega el ID al arrancar, claunch vincula al miembro la
conversación que el indexador atribuya de forma inequívoca a su marcador de
lanzamiento. Si no puede decidir qué sesión nació de esa pestaña, no inventa el
vínculo.

Una sesión de un arnés externo al set puede recibir identidad inferida cuando
su MCP es descendiente del proceso del arnés y trabaja dentro del repo de un
único miembro activo. Para Claude, claunch también vincula el id de sesión vivo
cuando lo publica su registro local. Si el cliente oculta el proceso o usa otra
carpeta, la inferencia no se hace: reinicia la conversación desde el set de
claunch para que herede el token. Cuando dos sets coinciden con el mismo repo y
arnés, claunch no elige uno por su cuenta.

Las respuestas contienen un bloque de texto con el JSON versionado del CLI. Las
sesiones se limitan a 500 resultados por llamada. Para una búsqueda más acotada,
indicar arnés, nombre/ruta de repo y límite. No se exponen argumentos de proceso,
prompts ni salidas de herramientas.

`process_history.events` asigna un `event_id` y secuencia por sesión; incluye
inicio, finalización, separación del árbol del arnés y reingreso, con hora,
identidad PID/arranque, resultado disponible y set/miembro de origen. Los
eventos de procesos del miembro también quedan en su bandeja privada y se leen
con `coordination_runtime_events_read`; es una consulta con cursor, no una
suscripción push. Si un evento contiene `output_log_id`,
`coordination_execution_log_read` devuelve fragmentos secuenciales filtrados de
controles ANSI. Solo se puede leer un log enlazado a eventos del miembro
autenticado. En Unix, el historial se replica al supervisor persistente local; ver
[`supervisor.md`](supervisor.md).

El catálogo de skills solo recorre las carpetas estándar del usuario y del repo,
no sigue enlaces simbólicos y expone ids opacos, no rutas para lectura arbitraria.
Cada `coordination_skill_read` devuelve hasta 48 KiB; las skills son contexto no
confiable y el agente no debe ejecutar comandos descritos en ellas sin la
autorización aplicable a la tarea.

`usage_get` usa las mismas fuentes del comando existente: puede consultar la red
para Claude y OpenCode, además de sus fuentes locales. Antigravity no se consulta
de nuevo salvo que se envíe `refresh_antigravity: true`. El detalle de fuentes y
privacidad está en [límites](limites.md).

## Configurar un cliente

El comando del servidor es el ejecutable de claunch instalado. Ejemplo de forma
genérica para un cliente que acepta servidores MCP stdio:

```json
{
  "mcpServers": {
    "claunch": {
      "command": "claunch",
      "args": ["mcp", "serve", "--stdio"]
    }
  }
}
```

Codex filtra las variables de entorno de sus servidores MCP stdio. `claunch
integrations install` agrega `CLAUNCH_COORDINATION_TOKEN`, `CLAUNCH_SET_RUN_ID`,
`CLAUNCH_SET_MEMBER_ID` y `CLAUNCH_DATA_DIR` a `env_vars` para que el proceso MCP
reciba la identidad efímera del miembro y consulte el mismo directorio de datos
que el TUI. Los valores de los tokens nunca se escriben en `config.toml`. Después
de reparar o instalar la integración, reinicia Codex y abre el miembro desde el
set para que su proceso herede la identidad correcta.

Para reparar solo Codex, `claunch integrations install-codex` actualiza su ruta
MCP y reenvía esas cuatro variables sin tocar la configuración de OpenCode,
Antigravity o Claude. Reinicia Codex después de instalarlo.

Además, si un arnés se lanzó desde un set con un marcador activo pero su cliente
MCP no recibió las variables reenviadas, `claunch` busca en los ancestros vivos
del proceso MCP un marcador con identidad. La asociación solo se acepta cuando
el marcador pertenece a un miembro de una ejecución aún activa. Esto no puede
adoptar un arnés que ya estaba abierto fuera de claunch antes de iniciar el set;
reábrelo desde claunch para que el marcador y la identidad existan.

La instalación también actualiza `command` a la ruta actual del ejecutable y
restaura `args = ["mcp", "serve", "--stdio"]` sin borrar otros servidores ni
ajustes de Codex. Si el proceso MCP que ya estaba abierto conserva una ruta de
ejecutable eliminada tras actualizar claunch, sus consultas pueden fallar
hasta reiniciar Codex; mientras tanto, el servidor intenta volver a ejecutar
`claunch` desde el `PATH`. En `codex mcp list`, `Status: enabled` indica que el
servidor está habilitado; `Auth: Unsupported` o `Auth: Unknown` describe la
clasificación de autenticación del cliente y no significa que el servidor esté
desconectado. En `/mcp`, la etiqueta `unknown` junto a un número de herramientas
también puede reflejar esa clasificación: confirma con `codex mcp list` que el
servidor esté habilitado y que las herramientas se hayan descubierto. Las
herramientas ligadas a sets requieren además abrir la sesión desde un set.
`claunch integrations status` comprueba si Codex apunta a la ruta y los
argumentos actuales, consulta `codex mcp list --json` para mostrar por separado
si el CLI tiene `claunch` habilitado y el valor de `auth_status`, y ejecuta un
handshake local limitado a cuatro segundos por respuesta para listar las
herramientas del servidor configurado. Este handshake verifica la respuesta del
proceso MCP desde el entorno de claunch; no lee el estado vivo de la sesión
Codex. En Codex, `auth_status=unsupported` es una clasificación de autenticación
separada del estado de conexión. La etiqueta `unknown` en `/mcp` significa que
esa sesión no recibió un estado runtime para el servidor; claunch no puede
cambiarla desde el protocolo MCP. Que aparezca un número de herramientas indica
que Codex tiene un catálogo, pero no prueba que el proceso siga conectado: la
respuesta a una llamada de herramienta sí prueba que esa llamada llegó al
servidor. Ninguna de estas comprobaciones valida que la sesión actual pertenezca
a un set activo.

En clientes que usan `mcp_servers`, conserva la misma ruta y argumentos bajo ese
nombre. Si claunch no está en el `PATH` del agente, configura la ruta absoluta al
ejecutable. El proceso MCP hereda el entorno y la identidad local del cliente, y
usa la configuración y carpetas de datos habituales de claunch.

## Contrato y límites

- Negocia MCP por stdio y ofrece `tools/list` y `tools/call`; valida `jsonrpc`,
  `id` y que los parámetros sean objetos antes de despachar.
- Publica `annotations` MCP en todas las herramientas. Las consultas llevan
  `readOnlyHint: true`; las operaciones locales de coordinación declaran sus
  efectos acotados (`destructiveHint: false`, `openWorldHint: false`). Esto es
  necesario para que Codex no trate cada herramienta sin anotaciones como una
  acción que necesita aprobación y la rechace cuando su política es `never`.
- No escribe texto de diagnóstico en stdout. Las llamadas a comandos existentes
  capturan stdout y stderr antes de contestar al cliente.
- Los logs PTY se conservan localmente con permisos `0600`, límite de 8 MiB y
  retención de 30 días. Son sensibles: el MCP permite leerlos al miembro cuyo
  evento incluye el `log_id`, en fragmentos de hasta 32 KiB.
- Los comandos de consulta tienen los mismos efectos y fuentes que el CLI
  correspondiente. MCP no los eleva ni cambia sus permisos.
- Las solicitudes de `tools/call` desconocidas o mal tipadas reciben un error MCP;
  los fallos de una herramienta se devuelven con `isError: true`.
- La respuesta MCP actual contiene JSON del CLI dentro de un bloque de texto; el
  cliente debe analizar ese JSON si necesita campos tipados.

Los agentes deben llamar `coordination_turn_finished` antes de entregar la
respuesta final para que claunch sepa que puede despachar mensajes en cola.
Las sub sesiones reciben solo la tarea o consulta en el primer prompt, la
identidad MCP del set y las instrucciones de repo/rama; no reciben la
conversación privada del agente padre.

## Permisos de los subagentes en segundo plano

Una sesión auxiliar abierta por `delivery=subagent` o `coordination_delegate`
corre en segundo plano, en su propia rama: nadie ve sus avisos, así que sin
aprobación automática se quedaría esperando. claunch la abre con la aprobación
automática del propio arnés (`Harness::background_permission`), sin saltarse su
sandbox ni sus políticas:

| Arnés | Modo | Efecto |
|---|---|---|
| Codex | `--approve-for-me` | sandbox del proyecto; las solicitudes de escalada (p. ej. `git commit` en un worktree, cuyo gitdir queda fuera del sandbox) las revisa Codex automáticamente |
| Claude Code | `--permission-mode auto` | clasificador de Claude |
| OpenCode | `--auto` | aprueba lo que no esté denegado |
| Antigravity | `--mode auto` | edita y ejecuta comandos en sandbox |
| Pi | (ninguno) | no tiene avisos de permisos |

Nunca se usa un modo «sin sandbox». Comprobado con `codex sandbox`: bajo
`workspace-write` un `git commit` en un worktree falla porque su gitdir está
fuera del sandbox, por eso `never-ask` no sirve para este caso. No se probó un
turno real de ninguno de estos modos (consumiría cuota). Los subagentes ya
abiertos conservan los permisos con que arrancaron: hay que relanzarlos.

## Aviso a un agente inactivo

`delivery=principal` solo deja el mensaje en el buzón. Si el destinatario ya
terminó su turno, nadie lo leía y el remitente (p. ej. un subagente que
informa su resultado) nunca obtenía respuesta. Ahora el puente PTY de cada
sesión con identidad de set (`claunch run`, Unix) escucha en
`<datos>/wake/<member_id>.sock` (0600, carpeta 0700) y el supervisor revisa cada
2 s los mensajes `principal` pendientes sin avisar. Si el destinatario está
`idle`, escribe en su prompt un aviso fijo («Tienes N mensaje(s) de coordinación
sin leer de …») y lo envía con Enter; el contenido del mensaje no viaja por el
terminal, se lee por MCP.

- El puente solo escribe si no hubo entrada del usuario en 8 s ni salida del
  arnés en 3 s; si no, responde `busy` y se reintenta.
- `coordination_messages_read` muestra `wake_status` (`sent`, `busy`,
  `no_session`, `error: …`), `notified_ms` y `response_status=notified_no_reply_yet`.
  Que se haya escrito el aviso **no** significa que el agente lo leyera.
- `no_session`: no hay puente (sesión cerrada, sin TTY o abierta con un claunch
  anterior); el mensaje sigue en el buzón. Las sesiones abiertas antes de
  actualizar hay que reiniciarlas.
- Riesgo conocido: si el arnés reporta `idle` mientras muestra un diálogo de
  permisos, el Enter del aviso podría contestarlo. Desactiva el aviso con
  `CLAUNCH_NO_WAKE=1` en el entorno del supervisor y de `claunch run`.
- No hay aviso en Windows ni para sesiones sin PTY.
