# Preflight aislado antes de instalar

`claunch preflight --binary RUTA` ejecuta comprobaciones locales sobre un binario candidato en un directorio temporal privado. También se puede usar `--json` para automatizar la lectura del informe. Sin `--binary`, se comprueba el ejecutable actual.

El sandbox redirige HOME, XDG, APPDATA, `CLAUNCH_CONFIG`, `CLAUNCH_DATA_DIR`, CODEX_HOME, GEMINI_CLI_HOME y las rutas de datos de OpenCode y Pi a carpetas temporales; quita variables de credenciales conocidas y conserva PATH para resolver ejecutables. Al terminar elimina el sandbox. No modifica configuración real ni instala el candidato.

Las comprobaciones cubren versión y ayuda, consultas JSON de agentes/sesiones/sets, el handshake MCP `initialize` + `tools/list`, el ciclo local start/status/stop del supervisor (Unix) y `--version` de los CLIs instalados (Claude, Codex, OpenCode, Antigravity y Pi). Los procesos tienen límites de tiempo y salida capturada acotada; en Unix, cada probe usa su grupo de procesos para poder limpiar descendientes, y el servidor MCP se termina incluso al fallar el handshake. La consulta de versión no inicia chats ni llama deliberadamente a sus APIs. Cada resultado indica PASS, FAIL o SKIP y explica el motivo. El estado de salida es distinto de cero si falla una comprobación ejecutable.

Las conexiones remotas y las sesiones de agentes se marcan SKIP deliberadamente: probarlas requiere credenciales, puede consumir cuota o enviar trabajo. Este preflight no afirma haber comprobado la cuenta, el transporte vivo dentro de un arnés, servicios de traducción, APIs de uso ni una Mac remota. Ese alcance requiere un futuro modo live con consentimiento explícito, límites y operaciones de solo lectura claramente declaradas.

La aprobación e instalación siguen siendo una decisión y un comando separados. Un informe PASS no aprueba ni instala el binario.

```sh
cargo build --offline
target/debug/claunch preflight --binary target/debug/claunch
target/debug/claunch preflight --binary target/debug/claunch --json
```
