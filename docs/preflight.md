# Preflight aislado antes de instalar

`claunch preflight --binary RUTA` ejecuta comprobaciones locales sobre un binario candidato en un directorio temporal privado. También se puede usar `--json` para automatizar la lectura del informe. Sin `--binary`, se comprueba el ejecutable actual.

```sh
claunch preflight --binary /ruta/al/claunch-candidato
claunch preflight --binary /ruta/al/claunch-candidato --json
```

El sandbox redirige HOME, XDG, APPDATA, `CLAUNCH_CONFIG`, `CLAUNCH_DATA_DIR`, CODEX_HOME, GEMINI_CLI_HOME y las rutas de datos de OpenCode y Pi a carpetas temporales; quita variables de credenciales conocidas y conserva PATH para resolver ejecutables. Al terminar elimina el sandbox. No modifica configuración real ni instala el candidato.

Las comprobaciones cubren versión y ayuda, consultas JSON de solo lectura de agentes, sesiones, sets y consumo (`claunch agents --json`, `claunch sessions --json`, `claunch sets --json`, `claunch usage --json`; en consumo se acepta el código 1 cuando no hay datos en el sandbox pero el JSON es válido), el ciclo local start/status/stop del supervisor (solo Unix; en Windows queda `SKIP`) y `--version` de los CLIs instalados en PATH (Claude, Codex, OpenCode, Antigravity y Pi). No se comprueba MCP porque claunch no incluye un servidor MCP embebido. Los procesos tienen límites de tiempo y salida capturada acotada; en Unix, cada probe usa su grupo de procesos para poder limpiar descendientes al terminar o agotar el tiempo. La consulta de versión no inicia chats ni llama deliberadamente a sus APIs. Cada resultado indica PASS, FAIL o SKIP y explica el motivo. El estado de salida es distinto de cero si falla una comprobación ejecutable.

Agent Intercom, los servicios remotos y las sesiones reales de los agentes se marcan `SKIP` deliberadamente: probarlos requiere credenciales, puede consumir cuota o enviar trabajo. Este preflight no afirma haber comprobado la cuenta, el transporte vivo dentro de un arnés, servicios de traducción, APIs de uso ni una Mac remota. Ese alcance requiere un futuro modo live con consentimiento explícito, límites y operaciones de solo lectura claramente declaradas.

La aprobación e instalación siguen siendo una decisión y un comando separados. Un informe PASS no aprueba ni instala el binario.

```sh
cargo build --offline
target/debug/claunch preflight --binary target/debug/claunch
target/debug/claunch preflight --binary target/debug/claunch --json
```
