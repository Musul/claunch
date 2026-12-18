# Idioma y traducción

Pulsa `L` desde Inicio para configurar el locale (por ejemplo `es-VE`), exigirlo
en la instrucción de sistema para Claude y Pi, mediante `developer_instructions`
en Codex CLI y en el chat integrado de Codex, y en la instrucción inicial de
cada turno OpenCode integrado. También permite habilitar la
traducción de presentación de respuestas del chat central y mensajes recibidos
de otros miembros del set.

La traducción usa Google Cloud Translation Basic v2. Para habilitarla, exporta
`CLAUNCH_GOOGLE_TRANSLATE_API_KEY` en el entorno de `claunch` y activa
«Traducir respuestas» en la configuración. Las respuestas completas de Codex,
Claude y OpenCode integrados se encolan al finalizar el turno; los mensajes de
coordinación del set se encolan al llegar al chat central. Al reabrir una
conversación, también se traduce la respuesta más reciente del historial de
Codex, Claude u OpenCode, sin recorrer todo el historial. El texto original
se conserva en la conversación. No hay fallback a otro proveedor. Mientras se
procesa la traducción, claunch oculta la prosa y muestra un aviso; si el
proveedor falla, deja de ocultarla, identifica el mensaje como fallo de
traducción y muestra el original. `v` alterna manualmente entre original y
traducción cuando esta existe. El código en bloques,
el código entre backticks, URLs y rutas detectadas se sustituyen temporalmente
por marcadores antes de enviar el texto. El destino conserva los subcódigos de
región/script admitidos (por ejemplo, `zh-TW`) en lugar de reducirlos siempre al
idioma base; si el proveedor no admite el código, informa el error sin cambiar
silenciosamente el destino.

La clave se transmite en el header `x-goog-api-key`, no en la URL. La traducción
es optativa y puede incurrir en cargos de Google Cloud. El límite
local actual es 24 KiB por respuesta y el timeout es de 30 segundos. Si falta la
clave, falla la red o Google devuelve error, claunch conserva el texto original
y muestra el estado del fallo. La clave no se guarda en `config.toml`.

La traducción de presentación se intenta al finalizar el turno de los chats
integrados; el adaptador OpenCode la inicia tras recibir su evento de fin de
turno. La preferencia de idioma también se inyecta al iniciar Claude o Pi,
Codex CLI mediante `developer_instructions` de configuración por invocación y al
crear o reanudar chats Codex integrados. OpenCode integrado recibe la instrucción
en el prompt de cada turno porque su adaptador `run` no establece un mensaje de
sistema separado; el modo de terminal externo aún no recibe una instrucción por
sesión. Antigravity recibe la política cuando tiene configurado el MCP claunch,
igual que los demás clientes MCP. Su CLI documenta reglas persistentes en
archivos `AGENTS.md`/`GEMINI.md`, no una opción de sistema por sesión; claunch no
modifica el repositorio o las reglas globales del usuario para inyectarla. `-i`
enviaría un turno inicial adicional. claunch mantiene Antigravity
en el selector de modelos y el panel de uso. Los clientes MCP reciben el idioma
en el campo `instructions` de `initialize`, siempre que respeten instrucciones
de servidor.
Los traspasos manuales y automáticos incluyen
la misma instrucción en el primer prompt del destino y en `checkpoint.json`; en
wrappers que no aceptan saltos de línea se agrega en una sola línea. La
instrucción fija el idioma aunque el usuario pida cambiarlo en el chat; para
cambiarlo hay que modificar la configuración `L`. Mantiene código, rutas, URLs,
identificadores, nombres propios y nombres de herramientas sin traducir. El
cumplimiento de la instrucción tampoco se valida.
