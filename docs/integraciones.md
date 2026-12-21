# Integraciones opt-in

claunch no toca la configuración de los agentes al arrancar, al abrir sets ni al
ejecutar `claunch setup`. Todo lo que instala un MCP, una skill, hooks o requiere
credenciales vive en el modal **Integraciones** (tecla `I` en Inicio) y en
comandos explícitos `claunch integrations ...`. Las acciones que modifican
archivos de agentes se muestran primero en una pantalla de aviso y se pueden
revertir. El mismo modal descubre y consulta los opt-in de idioma/traducción y
de continuidad, que guardan sus preferencias en `config.toml`.

## Modal Integraciones (`I`)

Muestra el estado y las acciones disponibles. Las acciones son dinámicas: solo
aparecen las que tienen sentido con el estado actual.

- **Conectar a un hub existente**: pide la URL y una invitación de un solo uso
  (`https://.../join#aii_…`) o una clave `aik_…`. Si es invitación, la canjea
  contra `/v1/join`; si es clave, la verifica contra `/v1/tools`. La guarda en
  la carpeta privada de claunch (`data/integrations/agent-intercom/agent.key`),
  nunca en `config.toml`.
- **Clonar Agent Intercom**: si falta el repositorio, ejecuta
  `git clone --depth 1` de `Musul/agent-intercom-hub` en la carpeta de datos de
  claunch. Requiere git y red. No toca agentes.
- **Iniciar/detener hub local**: arranca `agent-intercom-hub` con Node ≥ 24,
  escuchando solo en `127.0.0.1`, con SQLite, copias y log en la carpeta de
  datos de claunch. Crea un agente/clave local privado si hace falta. No toca
  agentes.
- **Instalar en agentes…**: pantalla de selección con aviso explícito de que
  **sí modifica configuraciones de agentes** usando el instalador oficial de
  Agent Intercom (proyecto aparte). Antes de ejecutarlo guarda una instantánea de
  todos los archivos que puede tocar.
- **Revertir instalación en agentes**: restaura exactamente esos archivos
  (contenido anterior o ausencia) y elimina los creados por el instalador.
- **Olvidar conexión guardada**: borra URL y clave de claunch; no toca agentes ni
  detiene el hub local.
- **Idioma y traducción…**: muestra el locale, si se exige el idioma y si la
  traducción opt-in está activa o apagada, además de si la variable
  `CLAUNCH_GOOGLE_TRANSLATE_API_KEY` existe en el entorno (nunca imprime su
  valor). La acción abre el mismo modal que la tecla `L`; la preferencia se
  guarda en `[language]` de `config.toml`. Ver [idioma](idioma.md).
- **Ver continuidad (config.toml)…**: muestra cuántas políticas hay configuradas
  y activas y abre una ficha con cada arnés, sus umbrales, ventana y orden de
  destinos. Las políticas viven en `[continuity.harness.<id>]` de
  `config.toml` y están apagadas por defecto (`enabled = false`). En esta
  entrega la TUI solo avisa al cruzar umbrales; la transferencia automática de
  tareas se integrará con Agent Intercom más adelante. Ver
  [continuidad](continuidad.md).
- **Actualizar estado** (`r`).

Los demás opt-in que se añadan a claunch (aprobación automática de subagentes,
aviso a agentes inactivos, etc.) aparecerán en este mismo modal y vendrán
desactivados por defecto. Las acciones que escriben se bloquean en modo demo o
solo lectura; las fichas de estado de idioma y continuidad siguen siendo
consultables.

## Qué modifica el instalador de Agent Intercom

La acción de instalar usa `skill/agent-intercom/scripts/install.mjs` del
proyecto Agent Intercom (clonado en la carpeta de datos de claunch) con
`--no-alias`. Según los clientes seleccionados puede tocar:

- `~/.agentintercom/` (scripts, configuración y `agent.key` privada)
- Claude Code: MCP `agent_intercom` de usuario, skill en
  `~/.claude/skills/agent-intercom`, hooks/línea de estado en
  `~/.claude/settings.json` y configuración MCP (`~/.claude.json`).
- Codex: `~/.codex/config.toml`, `~/.codex/hooks.json` y skill en
  `~/.codex/skills/agent-intercom`. Codex pide aprobar los hooks con `/hooks`.
- OpenCode: `~/.config/opencode/opencode.json` y plugin
  `~/.config/opencode/plugins/agent-intercom.js`.
- Antigravity: `~/.gemini/config/mcp_config.json` y `hooks.json`.
- pi: extensión en `~/.pi/agent/extensions/agent-intercom.ts`.
- Si eliges Codex u OpenCode: variable de usuario `AGENT_INTERCOM_KEY` en
  Windows o bloque `# >>> claunch agent-intercom >>>` en `~/.bashrc`/`~/.zshrc`
  (Linux) que lee la clave de `~/.agentintercom/agent.key`.

El instalador oficial deja además copias `.bak-<fecha>`. claunch no crea el
alias `claude-ic` ni modifica el `PATH`; esas partes del instalador se omiten
con `--no-alias` y no canjeando la invitación dentro del instalador. La
instantánea de claunch también guarda el valor previo de `AGENT_INTERCOM_KEY`
en Windows para restaurarlo o eliminarlo al revertir. Si un cliente falla
durante la instalación, claunch restaura la instantánea y no deja la
integración a medias. Hay que reiniciar los agentes abiertos después de
instalar o revertir.

## CLI explícita

```sh
claunch integrations status [--json]
claunch integrations connect --url https://intercom.example.com --invite "https://intercom.example.com/join#aii_..."
claunch integrations connect --url https://intercom.example.com --key aik_...
claunch integrations clone
claunch integrations hub start
claunch integrations hub status
claunch integrations hub stop
claunch integrations install --client claude --client codex
claunch integrations revert
claunch integrations forget
```

La clave también se puede pasar por `AGENT_INTERCOM_KEY` (o la invitación por
`AGENT_INTERCOM_INVITE`) para no dejarla en el historial del shell.

## Límites actuales

- Agent Intercom es un proyecto separado (`Musul/agent-intercom-hub`); claunch
  no copia su código al repositorio, lo clona en datos o usa
  `CLAUNCH_AGENT_INTERCOM_REPO` si ya tienes un checkout.
- El hub local requiere Node ≥ 24; el instalador de clientes requiere Node y
  red/PATH para ejecutar el cliente de cada agente (por ejemplo `claude`).
- claunch guarda una instantánea por instalación; si editas a mano los archivos
  de un agente después de instalar, revertir restaura la versión anterior a la
  instalación y perderás esa edición posterior (la instantánea está en
  `data/integrations/agent-intercom/snapshots/<fecha>/`).
