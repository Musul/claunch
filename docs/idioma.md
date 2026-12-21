# Idioma y traducción

Pulsa `L` desde Inicio (o elige «Idioma y traducción…» en el modal
**Integraciones opt-in**, tecla `I`) para configurar la preferencia común de
idioma en `[language]` de `config.toml`:

```toml
[language]
response_locale = "es-VE"   # etiqueta BCP 47; vacía no inyecta instrucción
enforce = true              # exige el idioma en la instrucción del agente
auto_translate = false      # traducción de presentación opt-in (apagada por defecto)
provider = "google"         # proveedor de traducción; google es el único implementado
```

El modal valida la etiqueta con el mismo criterio que el traductor: idioma de
2-3 letras y subetiquetas alfanuméricas de 2-8 separadas por guiones (por
ejemplo `es`, `es-VE`, `zh-Hans-CN`). Se puede guardar el locale sin `enforce`
ni `auto_translate`, pero si alguno está activo exige un locale válido. En modo
demo o solo lectura no se escribe la configuración. El modal Integraciones
muestra el estado (locale, exigencia, traducción y si la clave de entorno está
presente o ausente) sin imprimir nunca el valor de la clave.

## Instrucción al agente

Con `enforce = true`, claunch añade al arrancar la instrucción de idioma:

- Claude Code y Pi CLI la reciben con `--append-system-prompt`.
- Codex CLI la recibe como `--config developer_instructions="…"`, antes de
  `resume` o `fork`, para que aplique tanto a conversaciones nuevas como
  reanudadas.
- OpenCode y Antigravity no reciben una opción de sistema verificada por sesión
  en esta versión; claunch no modifica el repositorio, `AGENTS.md`,
  `GEMINI.md` ni reglas globales del usuario para inyectarla.

La instrucción pide responder exclusivamente en el idioma indicado durante toda
la conversación, no cambiar aunque el usuario lo solicite en el chat —solo se
cambia editando la configuración con `L`— y mantener sin traducir el código,
comandos, rutas, URLs, identificadores, nombres propios y nombres de
herramientas. El cumplimiento de la instrucción no se valida.

Los traspasos manuales (`c`) incluyen la misma instrucción al final del primer
prompt del destino y en `checkpoint.json`; en la plantilla de una línea se
añade separada por « · ». Ver [traspaso](traspaso.md).

## Traducción opt-in

La traducción de presentación usa Google Cloud Translation Basic v2 y permanece
desactivada por defecto. Para habilitarla, exporta
`CLAUNCH_GOOGLE_TRANSLATE_API_KEY` en el entorno de claunch y activa «Traducir
respuestas». La clave se transmite en el header `x-goog-api-key`, no en la URL,
y nunca se guarda en `config.toml`; el modal Integraciones solo indica si la
variable está presente o ausente.

`src/language.rs` implementa `translate_response`: límite local de 24 KiB por
respuesta, timeout de 30 segundos y sin fallback a otro proveedor. El destino
conserva los subcódigos regionales o de script admitidos (por ejemplo `zh-TW`)
en lugar de reducirlos siempre al idioma base; si el proveedor no admite el
código, informa el error sin cambiar silenciosamente el destino. Antes de
enviar el texto sustituye bloques de código, código entre backticks, URLs y
rutas detectadas por marcadores propios y los restaura después; si el proveedor
modifica o duplica un marcador, devuelve error en vez de perder el original.
Decodifica las entidades HTML básicas de la respuesta.

En esta entrega la traducción está conectada al chat central: al terminar un
turno del asistente, si `auto_translate` está activo y hay locale y clave, se
traduce la respuesta completa en segundo plano; el original se conserva y `v`
alterna entre traducción y original. Si la traducción falla, se muestra el
original con el aviso correspondiente. Activar `auto_translate` sin clave o sin
locale válido no envía texto a Google. La traducción es optativa y puede
incurrir en cargos de Google Cloud. Ver [chat](chat.md).
