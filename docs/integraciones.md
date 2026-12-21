# Integraciones opt-in

claunch no toca la configuración de los agentes al arrancar, al abrir sets ni al
Ejecutar `claunch setup`. Todo lo que instala un MCP, una skill, hooks o requiere
credenciales vive en el modal **Integraciones** (tecla `I` en Inicio) y en
comandos explícitos `claunch integrations ...`. Las acciones que modifican
archivos de agentes se muestran primero en una pantalla de aviso y se pueden
revertir. El mismo modal descubre y consulta los opt-in de idioma/traducción, de
continuidad y de seguridad (aprobación automática en segundo plano y aviso PTY a
sesiones inactivas), que guardan sus preferencias en `config.toml`.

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
- **Aprobación automática de subagentes en segundo plano** (`[ ]` / `[x]`):
  alterna `[opt_in] background_auto_approval` en `config.toml` y guarda con
  `save_config`. Apagada por defecto. Solo habilita el modo de aprobación
  automática del propio arnés para lanzadores en segundo plano que consulten
  `Harness::background_permission_if` (por ejemplo Agent Intercom); claunch no
  abre subagentes de mensajería ni cambia los permisos de sesiones ya abiertas.
  Modos: Claude `--permission-mode auto`, Codex `--approve-for-me`, OpenCode
  `--auto`, Antigravity `--mode auto`; Pi no tiene avisos de permisos. Nunca se
  usa un modo sin sandbox.
- **Aviso en el prompt a agentes inactivos (wake)** (`[ ]` / `[x]`): alterna
  `[opt_in] wake_inactive` y guarda con `save_config`. Apagado por defecto y
  solo actúa en Unix con PTY. Habilita el puente local que escribe un aviso fijo
  y saneado en el prompt de una sesión en reposo (socket privado 0600 por
  sesión, Enter diferido y tiempos de silencio); `CLAUNCH_NO_WAKE=1` lo
  desactiva aunque el opt-in esté activo. claunch no embebe un origen de
  mensajes: Agent Intercom entrega sus propios avisos con sus hooks, canal y
  vigilante. Este interruptor solo deja disponible el transporte de aviso PTY
  para una fuente local que lo use; no inventa avisos ni lee buzones.
- **Actualizar estado** (`r`).

Los interruptores opt-in se muestran con `[ ]` (apagado) o `[x]` (activado) y
se alternan con `⏎` o espacio. Todos vienen desactivados por defecto. Las
acciones que escriben se bloquean en modo demo o solo lectura; las fichas de
estado de idioma, continuidad y los propios interruptores siguen siendo
consultables sin guardar.

## Opt-in de seguridad en `config.toml`

```toml
[opt_in]
background_auto_approval = false  # aprobación automática solo para lanzadores en segundo plano
wake_inactive = false             # aviso PTY local a sesiones inactivas (solo Unix)
```

Si ambos están en `false`, la tabla `[opt_in]` no se escribe. Activar
`background_auto_approval` no toca sesiones ya abiertas ni cambia los
predeterminados de `[harness.<id>]`: solo los lanzadores en segundo plano que
usen `Harness::background_permission_if(&cfg)` obtienen el modo automático del
arnés. Activar `wake_inactive` sin el opt-in no activa nada; con él, cada sesión
lanzada en Unix escucha en `<datos>/wake/<token-de-sesión>.sock` (0600) y, si
está en reposo, acepta un texto fijo saneado para escribirlo en su prompt. El
hook periódico del supervisor (cada 2 s) queda disponible para una fuente local;
Agent Intercom despierta sus sesiones por su propio canal/hooks/vigilante.

## Sets y Agent Intercom (hub local)

Al abrir un set (desde la TUI o con `claunch open <set>`), si el hub activo es
el **local** de Agent Intercom (en marcha y configurado en `127.0.0.1`), el
repositorio está clonado, Node ≥ 24 está presente y hay clientes instalados,
claunch provisiona el set antes de lanzar sus entradas:

1. Asegura el agente local `claunch-local` y su clave con el flujo existente
   (`ensure_local_key`, guardada en `agent.key` 0600).
2. Si había un set creado antes por claunch para el mismo nombre de set, lo
   cierra con `set:close <id>` (sus tokens dejan de valer).
3. Crea un set nuevo único `claunch:<nombre-del-set>:<timestamp>` (máximo 100
   caracteres, sin controles) con el CLI del hub local (`set:create`).
4. Añade una entrada por miembro con `member:add`: nombre único y determinista
   a partir del título (o carpeta del repo) + harness + índice, rol `lead` si la
   entrada tiene `lead = true` (si no `member`), harness y ruta del repo. El
   token `aim_…` se lee de la salida del CLI (se muestra una sola vez).
5. Guarda el mapa privado `provisioned_sets.json` (0600) en
   `data/integrations/agent-intercom/` con nombre del set de claunch → id y
   nombre del set del hub y fecha. Los tokens **no** se guardan en ese archivo
   ni se imprimen o registran en logs.
6. Adjunta a cada `LaunchItem`/`RunSpec` el token de su entrada. La especificación
   privada del lanzamiento (0600) lo contiene solo para pasarlo al arnés como
   variable de entorno `CLAUNCH_INTERCOM_SET_TOKEN`; nunca va en `argv`, en el
   banner ni en el log. Los scripts de Agent Intercom leen esa variable y
   reenvían la cabecera `X-Intercom-Set-Token`. El token queda acotado al set y
   al miembro correspondiente.

Si la creación de un miembro o el guardado del mapa fallan, claunch cierra el
set recién creado y devuelve el error; en la apertura del set se muestra un
aviso (`ToastKind::Warn`) y el set se abre igualmente sin tokens, sin bloquear
el lanzamiento. Si no hay hub local activo (por ejemplo, solo hay un hub
remoto), no hay clientes instalados o falta Node/repo, la provisión devuelve
todos los tokens vacíos en silencio. En modo demo o solo lectura no se provisiona
ni se escribe nada.

**Limitación del hub remoto**: claunch no tiene una superficie HTTP de
administración para crear sets/miembros en un hub remoto; en ese caso el
operador debe provisionar los sets y tokens manualmente y no se inyectan tokens
de set desde claunch. Los tokens son de un solo uso: volver a abrir el set lo
provisiona de nuevo y los tokens anteriores quedan invalidados al cerrar el set
anterior.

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
- La provisión de sets solo funciona con el hub local activo y con clientes
  instalados; un hub remoto no expone administración por HTTP a claunch y sus
  sets/tokens deben crearse a mano. El aviso wake solo existe en Unix y el
  transporte PTY no envía avisos por sí solo.
- Los tokens `aim_…` se muestran una sola vez en la salida del CLI del hub y no
  se guardan ni aparecen en logs o en la interfaz; para renovarlos hay que
  volver a abrir el set.
