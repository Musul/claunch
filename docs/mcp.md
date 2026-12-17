# MCP de claunch

`claunch mcp serve --stdio` inicia un servidor MCP local. Lee una solicitud
JSON-RPC por línea desde stdin y escribe únicamente respuestas MCP por stdout;
los errores de arranque van a stderr. El cliente MCP debe cerrar stdin al
desconectarse.

La versión inicial es de **consulta**. No abre sesiones, ejecuta sets, modifica
configuración, aprueba planes ni administra procesos. Para proponer y ejecutar
sets desde agentes aún falta el flujo de aprobación humana del plan de evolución.

## Herramientas

| Herramienta | Argumentos | Resultado |
|---|---|---|
| `agents_list` | Ninguno | Arneses, configuración, sesiones contadas y disponibilidad (`agents --json`). |
| `sessions_list` | `harness`, `repo`, `limit` opcionales | Sesiones indexadas, repo, rama y estado; incluye el inventario observado de procesos y el set de origen; omite prompts y argumentos (`sessions --json`). |
| `sets_list` | Ninguno | Sets configurados y entradas sin abrirlos (`sets --json`). |
| `usage_get` | `refresh_antigravity` opcional | Límites y consumo (`usage --json`). Si se activa, pregunta explícitamente a Antigravity y puede tardar. |

Las respuestas contienen un bloque de texto con el JSON versionado del CLI. Las
sesiones se limitan a 500 resultados por llamada. Para una búsqueda más acotada,
indicar arnés, nombre/ruta de repo y límite. No se exponen argumentos de proceso,
prompts ni salidas de herramientas.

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

En clientes que usan `mcp_servers`, conserva la misma ruta y argumentos bajo ese
nombre. Si claunch no está en el `PATH` del agente, configura la ruta absoluta al
ejecutable. El proceso MCP hereda el entorno y la identidad local del cliente, y
usa la configuración y carpetas de datos habituales de claunch.

## Contrato y límites

- Negocia MCP por stdio y ofrece `tools/list` y `tools/call`; valida `jsonrpc`,
  `id` y que los parámetros sean objetos antes de despachar.
- No escribe texto de diagnóstico en stdout. Las llamadas a comandos existentes
  capturan stdout y stderr antes de contestar al cliente.
- Los comandos de consulta tienen los mismos efectos y fuentes que el CLI
  correspondiente. MCP no los eleva ni cambia sus permisos.
- Las solicitudes de `tools/call` desconocidas o mal tipadas reciben un error MCP;
  los fallos de una herramienta se devuelven con `isError: true`.
- La respuesta MCP actual contiene JSON del CLI dentro de un bloque de texto; el
  cliente debe analizar ese JSON si necesita campos tipados.

No conectes este primer servidor a agentes que necesiten escribir sets o abrir
sesiones: tales herramientas aún no existen. La aprobación explícita no está
completa hasta que claunch entregue la propuesta a una interfaz de usuario y
vincule la decisión a la revisión exacta del plan.
