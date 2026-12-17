# MCP de claunch

`claunch mcp serve --stdio` inicia un servidor MCP local. Lee una solicitud
JSON-RPC por línea desde stdin y escribe únicamente respuestas MCP por stdout;
los errores de arranque van a stderr. El cliente MCP debe cerrar stdin al
desconectarse.

Además de consultas generales, el servidor expone coordinación solo cuando
recibe un token emitido por claunch al abrir un set. Ese token limita cada
llamada al miembro y al set correspondientes. Las acciones de coordinación
pueden crear tareas, entregar mensajes como sub sesiones y abrir una delegación
en un arnés local; no pueden añadir repositorios ni leer historiales privados.
La delegación a otro arnés requiere que el usuario la haya pedido explícitamente.
Pi no está habilitado para coordinación automática.

## Herramientas

| Herramienta | Argumentos | Resultado |
|---|---|---|
| `agents_list` | Ninguno | Arneses, configuración, sesiones contadas y disponibilidad (`agents --json`). |
| `sessions_list` | `harness`, `repo`, `limit` opcionales | Sesiones indexadas, repo, rama y estado; incluye inventario y últimas 100 transiciones durables de procesos por sesión/set; omite prompts, argumentos y salida de procesos (`sessions --json`). |
| `sets_list` | Ninguno | Sets configurados y entradas sin abrirlos (`sets --json`). |
| `usage_get` | `refresh_antigravity` opcional | Límites y consumo (`usage --json`). Si se activa, pregunta explícitamente a Antigravity y puede tardar. |
| `coordination_context` | Ninguno | Identidad acotada, miembro y sesión vinculada (si se conoce), rol, repo, tareas e instrucciones del set actual. |
| `coordination_runtime_events_read` | `after_id`, `limit` opcionales | Eventos durables de procesos locales vinculados a este miembro: inicio/fin, exit code disponible, separación y recuperación. El cursor permite releer sin duplicar; argv y salida no se incluyen. |
| `coordination_execution_log_read` | `log_id`, `offset`, `limit` opcionales | Fragmento de hasta 32 KiB del log PTY asociado a un evento del miembro. El acceso se valida contra run/miembro; la salida del arnés puede contener información sensible. |
| `coordination_skills_list`, `coordination_skill_read` | `skill_id` devuelto por la lista | Descubre y lee skills disponibles en los directorios locales del usuario y del repo para el arnés autenticado (por ejemplo, contexto de `mac-build`). El contenido se devuelve como referencia; no se instala ni ejecuta. |
| `coordination_set_propose` | Nombre, miembros `{repo, harness, branch?, title?}`, clave idempotente | Solo el principal propone un set nuevo. No cambia la configuración hasta la aprobación humana con `claunch coordination approve <id>`; al abrirlo, la primera conversación reanudada queda como principal; si todas son nuevas, lo será la primera. |
| `coordination_proposals_list` | Ninguno | Lee propuestas y decisiones de la ejecución del set actual. |
| `coordination_message_send`, `coordination_task_create` | Miembro destinatario o responsable, texto, clave idempotente | Guarda y entrega el trabajo como sub sesión del arnés destino; si está ocupado, lo deja en cola. |
| `coordination_sets_list`, `coordination_cross_set_send` | `target_run_id`, pregunta y clave idempotente | Dirige una consulta al principal de otro set y activa una sub sesión cuando queda libre. |
| `coordination_cross_set_inbox`, `coordination_cross_set_reply` | `request_id` y respuesta | Lee y responde consultas entre sets; la respuesta también activa o encola una sub sesión del solicitante. |
| `coordination_branches_list`, `coordination_delegate` | Miembro repo, rama elegida, arnés, instrucción autorizante y tarea | Abre una sub sesión vinculada al solicitante. El arnés destino debe ser Claude Code, Codex, OpenCode o Antigravity. |
| `coordination_turn_finished` | Ninguno | Marca el fin del turno y despacha lo que esperaba en la cola. |

Al abrir un set, claunch crea una identidad independiente y se la entrega a
cada agente, también al reanudar una conversación existente. Si hay una
conversación reanudada o bifurcada, la primera de ellas según el orden del set
es principal; si todas son nuevas, la primera sesión nueva es principal. El
contexto MCP muestra el ID de conversación cuando el arnés lo conoce. Para
continuar una conversación previa, configura la entrada del set con esa sesión
o con «última»; una entrada «nueva» crea una conversación vacía por diseño.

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
integrations install` agrega `CLAUNCH_COORDINATION_TOKEN`, `CLAUNCH_SET_RUN_ID`
y `CLAUNCH_SET_MEMBER_ID` a `env_vars` para que el proceso MCP reciba la
identidad efímera del miembro. Los valores de esos tokens nunca se escriben en
`config.toml`. Después de reparar o instalar la integración, reinicia Codex y
abre el miembro desde el set para que su proceso herede la identidad correcta.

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
