# Plan de evolución de claunch: chat, orquestación y continuidad

Fecha: 2026-12-18. Estado: implementación incremental; el progreso de cada frente se registra en la sección 11.

Este documento define el resultado buscado, la arquitectura propuesta, las reglas
operativas y la evidencia necesaria para dar cada etapa por terminada. Algunas
funciones ya forman parte de claunch, y otras siguen siendo propuestas. La sección
11 y la documentación enlazada identifican lo implementado; aprobar este plan no
autoriza por sí solo servicios remotos, traducción externa ni acciones de agentes.

## 1. Objetivo y alcance

Convertir claunch en un espacio central para conversar con distintos agentes,
organizar su trabajo en sets, supervisar sus ejecuciones y continuar tareas entre
arneses sin perder decisiones, procesos ni contexto operativo.

| Área | Resultado requerido |
|---|---|
| Chat | Crear, retomar y manejar conversaciones desde la misma vista, con mensajes, herramientas, permisos y ejecuciones distinguibles. |
| Orquestación | Un agente principal designado o agentes autorizados proponen y ejecutan planes de sets mediante MCP, dentro de una aprobación explícita del usuario. |
| Continuidad | Derivar trabajo al alcanzar porcentajes configurables por arnés, con destino, alcance y condiciones conocidos. |
| Panel de uso | Comparar cuotas en una tabla visual por arnés, con segmentos de 5 horas, semanal y mensual según compatibilidad, reinicios y calidad del dato. |
| Mapa de sesiones | Mostrar el mapa del set seleccionado desde el panel Sets y permitir volver al mapa general. El mapa debe incluir solo los miembros vivos de ese set y sus conexiones internas. |
| Supervisión | Vincular comandos y programas con tareas, sesiones y ejecuciones de sets; recuperar su estado después de caídas locales o remotas. |
| Idioma | Fijar el idioma de respuesta y traducir automáticamente la prosa cuando el agente no lo respete. |

La primera interfaz seguirá siendo la TUI existente. No se requiere construir una
aplicación web para cumplir estos objetivos. La separación del núcleo permitirá
incorporar otra interfaz posteriormente sin duplicar la lógica.

### Entorno multi-repo con ramas aisladas

Un set puede representar un producto compuesto por varios repositorios que deben
trabajar juntos. Cada miembro declara su repositorio, arnés, rama y worktree
propios, objetivo, dependencias y responsabilidades. Dos agentes sobre el mismo
repositorio siempre reciben directorios modificables distintos. El set abre sus
miembros juntos y conserva por separado el historial, la rama y el estado de cada
uno.

El usuario designa un miembro como principal. Este puede dividir el objetivo,
asignar y consultar tareas y compartir decisiones/resultados a través del núcleo
de claunch. Los especialistas reciben el contexto compartido autorizado y el
contexto necesario para su repositorio; no obtienen el historial privado de los
demás. La integración entre ramas/repos y las acciones que amplíen el plan
requieren aprobación explícita. El principal no puede autoaprobarse.

Ejemplo de destino solicitado (nombres de rutas y ramas provisionales; el bloque
no es configuración válida en la versión actual):

| Miembro | Repositorio | Rama aislada | Papel |
|---|---|---|---|
| Principal | Sestia | `cliente-turpial-test` | Coordina dependencias e integración |
| Especialista | Milware de Kiu | `testing-enployment` | Servicio e integración |
| Especialista | Web de ventas | `testing-enployments` | Interfaz e integración |

La vista central agrupa los chats de esos miembros y deja cambiar de conversación
sin interrumpir turnos. Cada mensaje compartido indica autor, tarea y repositorio;
el tablero del set muestra dependencias, ramas, comandos y estado de cada miembro.

## 2. Punto de partida verificado

El repositorio está en la versión 0.5.0 de `Cargo.toml` y ya contiene:

- Índice de sesiones y lectores por arnés en `src/harness/` y `src/data/`.
- CLI con `agents --json`, `usage --json` y apertura de sets en `src/main.rs`.
- Lanzamiento en terminales y seguimiento del proceso principal en `src/launch.rs`.
- Estados de sesiones vivas en `src/data/live.rs` y detección externa en
  `src/data/external.rs`.
- Cuotas y consumo por arnés en `src/data/limits/`.
- Exportación y traspaso manual en `src/handoff/` y `src/ui/handoff_view.rs`.
- Configuración y definición de sets en `src/config.rs`.
- Los sets ya aceptan varias entradas, pero no tienen principal, tareas o
  mensajería agente-a-agente, ni rama/worktree genéricos por miembro. El worktree
  actual depende de flags del arnés y solo se ofrece a Claude.
- La inspección local indexó 12 sesiones Codex, 18 Claude, 29 OpenCode y 4
  Antigravity. En ese entorno de diagnóstico no se encontró un proceso CLI
  interactivo con TTY; por eso no se pudo comprobar en vivo la conversación
  actual. El proceso `codex` visible no tenía TTY. La presencia de historiales no
  demuestra que una sesión esté abierta; los locks de app-server ahora permiten
  listar hilos cargados como abiertos/en reposo, sin afirmar cuál está
  seleccionado.

Faltan adaptadores y recuperación de chat, partes de MCP de escritura/orquestación,
un ejecutor de trabajos uniforme y la derivación autónoma segura. Ya hay supervisor,
continuidad por umbral, instrucciones básicas de idioma y traducción optativa en
el chat Codex integrado, todos parciales. El MCP de consulta ya existe. El traspaso actual
exporta mensajes y referencias de herramientas, pero no sus salidas completas ni
el estado operativo de los programas. Sus plantillas piden al receptor explicar el
estado antes de modificar nada; no equivalen a continuación autónoma.

La documentación advierte que varias integraciones de Codex se probaron con datos
sintéticos. Cada capacidad nueva requerirá verificación real por arnés y versión;
no se heredará una promesa de compatibilidad por el mero hecho de poder lanzarlo.

Referencias del proyecto: [agentes](agentes.md), [límites](limites.md),
[traspasos](traspaso.md) y [sesiones externas](sesiones-externas.md).

## 3. Reglas que deben mantenerse

1. La interfaz, el CLI y el MCP usan el mismo núcleo y las mismas validaciones.
2. Cerrar la TUI no debe cancelar trabajos supervisados salvo petición expresa.
3. Una desconexión no demuestra una caída. El estado desconocido se muestra como
   tal hasta obtener evidencia.
4. No se repite un comando con efectos desconocidos para intentar recuperar su
   estado. Se reconcilia antes de reejecutar.
5. Los agentes no pueden aprobar sus propios planes ni concederse permisos.
6. Un traspaso mantiene el alcance autorizado; no amplía permisos, destinos,
   presupuesto ni acciones por cambiar de arnés.
7. El idioma de presentación no altera comandos, código, permisos ni evidencia.
8. Los historiales de los arneses siguen siendo de solo lectura. claunch conserva
   su estado y sus mensajes derivados en almacenamiento propio.
9. La interfaz identifica las capacidades y los huecos de observación de cada
   sesión. No presenta inferencias como seguimiento completo.

## 4. Arquitectura propuesta

```text
TUI de chat / CLI / servidor MCP
                  |
          Núcleo de aplicación
       políticas + aprobaciones
                  |
       Supervisor local persistente
       |           |              |
  Adaptadores   Registro       Conectores remotos
  de arnés      persistente    macbuild / servicios
       |           |              |
  Chat o PTY    eventos,       ejecutores y gestores
               tareas,        persistentes remotos
               procesos
```

El supervisor será un proceso independiente de la TUI. Mantendrá conexiones,
ejecuciones, eventos y recuperación. Su canal local tendrá control de acceso del
usuario del sistema: socket Unix o named pipe según plataforma. Evitar que varias
TUI o varios procesos MCP creen supervisores independientes para el mismo almacén.

Usar SQLite propio con migraciones, transacciones y recuperación, más archivos de
salida y artefactos con referencias desde la base. Las bases de los arneses no se
usan como almacén de claunch. La elección del modo de journal, sincronización y
política de copias se validará con pruebas de caída; no se asumirá que WAL permite
copiar una base abierta sin un procedimiento de backup.

### 4.1 Entidades e identidad

| Entidad | Datos mínimos y propósito |
|---|---|
| SetDefinition / SetRun | Configuración versionada frente a una ejecución concreta, con participantes y alcance aprobado. |
| Session / SessionRun | Conversación estable frente a cada arranque del agente; arnés, versión, carpeta y relación con el set. |
| Task | Objetivo, estado, agente responsable, dependencias, recursos y criterios de terminación. |
| Message | Autor, canal, contenido original, partes estructuradas, secuencia y traducciones relacionadas. |
| ToolCall | Invocación del arnés, argumentos protegidos, resultado y vínculo con ejecución cuando esté disponible. |
| Execution | Comando o programa, host, tarea, sesión, set, ejecutor, intento y evidencia de terminación. |
| Process / Service / Tunnel | Identidad de proceso, grupo o contenedor; servicio persistente; túnel hacia un servicio remoto. |
| Event | Identificador estable, origen, secuencia, timestamps, entidad y versión del esquema. |
| Approval | Usuario, revisión/hash del plan, alcance, presupuesto, vigencia, decisión y revocación. |
| Handoff | Origen, destino, motivo, checkpoint, autorización, estado y confirmación del receptor. |
| ContextBundle | Objetivo, decisiones, skills y versiones, recursos y estado de recuperación entregados al agente. |

Toda ejecución de un set tiene un `set_run_id`; toda sesión arrancada tiene un
`session_run_id`. Una sesión individual puede carecer de set. La pertenencia
histórica de un proceso no se cambia al mover una conversación entre sets.

El registro debe permitir reconstruir el estado con eventos y checkpoints,
deduplicar notificaciones y reanudar lectura desde una secuencia confirmada. Una
operación externa y una transacción local no son atómicas: se conservará la fase
de preparación y una clave de correlación para reconciliar resultados ambiguos.

## 5. Frente 1: chat centralizado y especializado

### 5.1 Experiencia requerida

- Navegación por repositorio, set, tarea y conversación sin abrir una terminal
  externa por cada sesión.
- Conversaciones nuevas y reanudadas; búsqueda, historial paginado y cambio de
  sesión mientras otras siguen trabajando, con regreso al listado central sin
  cerrar ni perder el turno activo.
- Composición multilínea, adjuntos cuando el arnés los soporte, envío,
  interrupción de turno y respuesta a preguntas o permisos.
- Mensajes del usuario, agente principal y especialistas claramente identificados.
- Herramientas desplegables con comando, salida, duración, estado y vínculo a la
  ejecución supervisada; mostrar también salidas truncadas y acceso al registro
  retenido cuando exista.
- Panel de procesos, servicios, cuotas y recuperación junto al chat.
- Revisión del contexto de cada miembro del set antes de abrirlo: instrucciones
  `CLAUDE.md`/equivalentes, catálogo de skills y servidores MCP configurados,
  con estimación por sesión y acumulada para el set. Indicar archivos detectados,
  habilidades bajo demanda y fuentes no inspeccionadas.
- Avisos que sobreviven al cambio de conversación: fallo, permiso pendiente,
  derivación y finalización de un trabajo.

Los perfiles especializados definen responsabilidad —por ejemplo implementación,
revisión o pruebas en la Mac—, contexto y recursos accesibles. No implican abrir
agentes adicionales sin el plan aprobado correspondiente.

### 5.2 Adaptadores y compatibilidad

Definir una interfaz de capacidades por arnés y versión: listar/reanudar, enviar
mensaje, transmitir eventos, contestar permiso, cancelar turno, obtener métricas y
relacionar herramientas con ejecuciones. Los eventos normalizados incluirán al
menos texto parcial/final, llamada/resultado de herramienta, permiso pendiente,
inicio/fin de turno, error y conexión recuperada.

Preferir interfaces estructuradas soportadas por el arnés. No extraer un chat
fiable únicamente analizando colores o posiciones de pantalla. Cuando no exista
una integración estructurada, ofrecer una terminal incrustada mediante PTY
(ConPTY en Windows o solución equivalente), rotulada con sus limitaciones.

Una PTY no garantiza identificar todos los comandos, resolver permisos como
objetos ni recuperar el estado de un chat. El seguimiento de procesos del frente
4 debe existir aparte. El camino externo actual seguirá disponible para arneses
sin integración suficiente.

### 5.3 Criterios de aceptación

- Crear y retomar una sesión, enviar dos turnos y cambiar de conversación sin
  perder salida ni abrir ventanas externas en el modo integrado. Volver al
  listado y cambiar a otra sesión no interrumpe el turno en curso.
- Reabrir la TUI y recuperar el historial y el turno activo desde el supervisor.
- Cancelar un turno distingue entre petición enviada y cancelación confirmada.
- Un permiso conserva su id y significado aunque se traduzca su explicación.
- Publicar una matriz real por arnés: chat estructurado, PTY o apertura externa;
  no habilitar capacidades que el adaptador no pueda demostrar.
- Al editar un set, ver la estimación de instrucciones, skills y MCP por miembro
  y el agregado. Distinguir el costo del catálogo de skills del contenido que
  solo se carga al invocarlas; MCP no arranca para obtener el inventario.
- Mostrar el margen de error y no presentar el agregado del set como si fuera
  el contexto de un solo modelo. No incluir historial, prompt base ni archivos
  de código en esta estimación parcial.

## 6. Frente 2: MCP, agente principal y sets aprobados

### 6.1 Designación y aprobación explícita

El usuario puede designar un agente principal por set o proyecto. En el editor
de sets, `p` marca el miembro seleccionado como principal; solo se permite uno.
Si no se marca ninguno, por compatibilidad se usa la primera conversación
reanudada o, si todas son nuevas, la primera entrada. Otros agentes pueden tener
capacidades acotadas por tarea. Conectarse al MCP no convierte a un agente en
principal ni lo autoriza a abrir más agentes.

Para un set multi-repo, cada miembro tiene una identidad estable, su propio
worktree y una tarea con dependencias. El principal coordina por el buzón de
mensajes de claunch: sus asignaciones y resultados quedan registrados y visibles
en el chat central. Los agentes no escriben en el historial privado de otro
arnés. El contexto compartido se limita a instrucciones, decisiones, contratos,
commits y resultados necesarios para la tarea.

Flujo obligatorio para orquestar o crear/modificar un set mediante agentes:

1. El agente consulta sesiones, cuotas, capacidades y contexto permitido.
2. Propone un plan versionado con objetivo, miembros, arneses/modelos, carpetas,
   especialidades, dependencias, concurrencia, recursos remotos y políticas de
   derivación, recuperación y presupuesto.
3. claunch muestra la propuesta concreta al usuario. Un indicador de «aprobado»
   escrito por un agente en el chat no vale como decisión del usuario.
4. El usuario aprueba o rechaza desde un canal confiable de claunch. La aprobación
   se vincula a la revisión/hash y al alcance exacto del plan.
5. El núcleo valida vigencia y ejecuta únicamente ese plan. Cambios fuera de
   alcance requieren otra aprobación; los ya cubiertos no vuelven a preguntarse.
6. El usuario puede detener el set o revocar su autorización. La interfaz indica
   qué trabajos continúan, se cancelan o requieren reconciliación.

La política aprobada puede autorizar derivaciones y recuperaciones automáticas
dentro de destinos y acciones definidos. No se pedirá permiso para cada operación
de consulta ni para cada paso que ya forme parte del alcance aprobado.

### 6.2 Superficie MCP y CLI propuesta

| Grupo | Herramientas MCP candidatas | Efecto |
|---|---|---|
| Consulta | `capabilities.get`, `sessions.list/get`, `sets.list/get`, `usage.get` | Información filtrada por identidad y ámbito. |
| Contexto | `context.get`, `skills.list/read`, `resources.list/status` | Objetivos, decisiones y documentación autorizada. |
| Propuesta | `sets.propose`, `orchestration.propose`, `recovery.propose` | Crea una revisión pendiente; no ejecuta. |
| Ejecución | `plans.execute`, `tasks.assign`, `messages.send`, `handoff.request` | Requiere autorización vigente para el ámbito concreto. |
| Supervisión | `executions.list/get/logs`, `events.read`, `remote_jobs.status` | Estado, evidencia y lectura desde cursor. |
| Control | `executions.cancel`, `services.restart` | Sólo recursos propios y acciones autorizadas; registra resultado. |

La aprobación y la designación del principal pertenecen al usuario: no exponer una
herramienta MCP con la que el agente pueda producir su propia aprobación.

Implementar primero `claunch mcp serve --stdio`, como fachada del supervisor, sin
mezclar logs con el protocolo. Añadir herramientas y recursos MCP con esquemas
versionados, errores estructurados, paginación y límites de salida. No depender de
que todos los clientes tengan suscripciones: mantener consulta con cursor como
alternativa. La identidad del agente debe vincularse a credenciales/capacidades
emitidas por claunch; no basta un `session_id` declarado por el cliente.

El CLI expondrá operaciones equivalentes con `--json` y códigos de salida
documentados. Los reintentos de ejecución usarán claves de idempotencia. No
publicar un endpoint remoto abierto por defecto; un transporte HTTP futuro
requerirá autenticación y una revisión de su alcance.

### 6.3 Centralización de skills y mac-build

Crear un catálogo de skills por origen, ruta, versión/hash, referencias,
capacidades necesarias y disponibilidad. Leer las referencias pertinentes, no
inyectar todos los archivos en cada turno. Resolver duplicados y avisar si una
copia difiere de la fuente elegida. Una skill aporta instrucciones; no otorga
permiso adicional ni sustituye las restricciones del núcleo.

La fuente de mac-build debe ser configurable y portable. En el entorno revisado,
su documentación identifica el repositorio dedicado `mac-build` como fuente;
existen copias instaladas en varios arneses. No fijar rutas personales ni copiar
credenciales en el repositorio de claunch.

El conector mac-build debe proporcionar:

- Diagnóstico de conexión, cola e inventario mediante las herramientas existentes.
- `MACBUILD_INSTANCE`, propietario y destino únicos por ejecución/agente, sin
  alterar la concurrencia compartida de **1** ni cancelar trabajos ajenos.
- Builds, suites pesadas, pruebas visuales y carga mediante `macbuild submit`;
  nunca saltar la cola con `devlink run/exec`.
- Registro del id remoto, `status`, salida de `logs` y código de finalización.
  Perder una llamada `wait` no debe volver a enviar el trabajo.
- Separación entre jobs finitos y servicios persistentes. Un servidor o visor no
  permanece indefinidamente dentro de la cola.
- Exclusiones explícitas para `.env`, `.env.*` y secretos al sincronizar;
  directorios persistentes y temporales identificados antes de usar `--delete`.
- Contexto para el agente con lo disponible, reglas aplicables, jobs propios,
  evidencia, servicios y túneles; nunca secretos o un inventario asumido vigente.
- Actualizar o instalar una skill en otros arneses como acción separada y visible,
  sólo cuando esté autorizada; no hacerlo por consultar el catálogo.

### 6.4 Criterios de aceptación

- Un agente propone un set; no se abre ninguna sesión hasta la aprobación humana.
- Cambiar miembros o recursos después de aprobar invalida la revisión anterior.
- Un agente secundario no puede designarse principal, autoaprobarse ni operar
  sobre ejecuciones de otro ámbito.
- Repetir `plans.execute` con la misma clave no duplica sesiones ni jobs.
- El receptor de una tarea obtiene objetivo, decisiones, reglas de mac-build y
  estado de recursos pertinentes, sin credenciales ni contexto de otros sets.
- El set Turpial abre Sestia, Milware de Kiu y Web de ventas como miembros
  separados, con chats identificables por repo y rama.
- Dos miembros sobre el mismo repo tienen worktrees distintos; los cambios de
  uno no aparecen en el `git status` del otro antes de una integración aprobada.
- El principal asigna y consulta tareas por MCP dentro del set autorizado, pero
  no puede aprobar planes ni ampliar su alcance.
- Codex abierto en reposo continúa listado como `idle`; un daemon con locks
  huérfanos no se presenta como conversación activa. El estado desconocido se
  distingue del cerrado cuando no haya evidencia suficiente.
- Cada conversación nueva o reanudada abierta dentro de un set queda vinculada
  a su miembro; `coordination_context` muestra todos sus IDs y no asigna a una
  conversación que ya esté en otro set activo.
- Si varios miembros o sets pueden reclamar un chat nuevo para el mismo repo y
  arnés, claunch no lo abre sin vínculo ni elige uno de forma arbitraria.

## 7. Frente 3: derivación por límites de cada arnés

### 7.1 Política configurable

Separar cuota de cuenta/proveedor, ventana de uso, presupuesto monetario y
ocupación de contexto. No tratar el consumo diario de tokens como porcentaje de
un límite si el proveedor no publica ese límite.

Por arnés, permitir activar/desactivar, elegir métricas y ventanas, porcentaje de
aviso, preparación y traspaso, destinos ordenados, vigencia máxima del dato,
reserva mínima del destino, espera entre derivaciones y máximo de saltos por
tarea. La política también puede restringirse por set o tarea. La cuota puede
ser compartida por varios modelos: no asumir que cambiar de modelo libera cuota.

Ejemplo conceptual de configuración **nueva**, no válido como funcionalidad actual:

```toml
[continuity.harness.claude]
enabled = true
metric = "quota_used_percent"
window_selection = "most_pressed_active"
warn_percent = 75
prepare_percent = 85
handoff_percent = 90
destinations = ["codex", "opencode"]
max_metric_age_seconds = 120
destination_max_used_percent = 70
cooldown_seconds = 300
max_hops_per_task = 2
on_missing_metric = "notify"
on_no_destination = "checkpoint_and_pause"
require_approved_policy = true

[continuity.harness.codex]
enabled = false
metric = "quota_used_percent"
warn_percent = 80
prepare_percent = 88
handoff_percent = 93
destinations = ["claude"]
require_approved_policy = true
```

Cada política se valida por completo antes de activarse: porcentajes ordenados,
destinos habilitados, datos disponibles y compatibilidad de permisos. No debe
activarse por añadir claves que una versión antigua ignore silenciosamente.
Una política de contexto será independiente y sólo estará disponible cuando el
adaptador exponga una medida suficientemente fiable.

### 7.2 Procedimiento de traspaso

1. Detectar el umbral usando un dato fresco con fuente y hora visibles.
2. Preparar checkpoint antes del agotamiento: objetivo, pendientes, decisiones,
   cambios/estado Git, pruebas, autorizaciones, skills y ejecuciones activas.
3. Elegir un destino disponible con capacidad comprobada y política aprobada.
4. Alcanzar un punto de pausa, bloquear nuevas escrituras del origen y transferir
   la responsabilidad mediante lease y número de generación. Si el adaptador no
   puede detener al origen de forma fiable, no autorizar escritura concurrente.
5. Iniciar el receptor, entregar el contexto y exigir confirmación de recepción
   antes de declarar el traspaso completado.
6. Comunicar el cambio al usuario y registrar la relación entre sesiones y tarea.

Las ejecuciones existentes mantienen su identidad y propietario histórico. El
receptor se vincula a ellas; no vuelve a lanzar tests o servicios que siguen
activos. Si una operación externa no acepta fencing, el núcleo debe impedir
solapamientos mediante exclusión y confirmación de parada, o bloquear el traspaso
automático. No prometer ejecución «exactamente una vez» sobre sistemas externos.

Si todos los destinos están limitados, guardar checkpoint y pausar o esperar
según política. Si faltan datos o están vencidos, avisar sin inventar porcentajes.
Si varios trabajos comparten cuota, coordinar selección y reservas para evitar
que todos migren a la vez al mismo destino. Una recuperación puede terminar un
traspaso a medias sin crear una segunda sesión receptora.

### 7.3 Criterios de aceptación

- Umbrales diferentes de Claude y Codex producen decisiones independientes.
- Datos viejos o inexistentes no disparan una migración automática.
- Cruzar repetidamente un umbral no produce bucles ni múltiples receptores.
- El origen y el destino no escriben a la vez sobre una tarea transferida.
- Una caída en cada etapa del traspaso permite retomar o revertir la operación
  sin perder el checkpoint ni duplicar trabajos.

### 7.4 Panel de uso: tabla visual y segmentada

Ampliación solicitada a partir de la captura del panel «Límites de uso»: sustituir
la lista compacta de ventanas por una tabla que facilite comparar arneses y
detectar qué límite impide continuar. Mantener `u` como acceso al detalle y el
resumen de cabecera como entrada rápida.

La tabla principal tendrá filas por arnés/cuenta o grupo de cuota y columnas
estables para **5 horas**, **semanal** y **mensual**. Cada celda compatible mostrará
porcentaje **usado**, barra discreta de ancho uniforme, estado y tiempo hasta el
reinicio. El detalle de la fila mostrará fecha/hora absoluta con zona horaria,
fuente y antigüedad del dato. Plan, cuenta identificada mediante alias y grupo de
modelos deben distinguirse cuando afecten al alcance de la cuota.

Ejemplo conceptual con valores ficticios, inspirado en la captura; no es una
promesa de compatibilidad de todos los planes o versiones:

| Arnés / plan | 5 horas · usado | Semanal · usado | Mensual · usado | Actualización |
|---|---|---|---|---|
| Claude Code · Team | 100 % · alcanzado | 34 % · no aplica ahora | No compatible | Ahora · API |
| Codex · Team | 87 % · reinicia en 1 h 58 min | 28 % · reinicia en 6 d | No compatible | Ahora · registro local |
| OpenCode · Go | 0 % · reinicia en 4 h | 0 % · reinicia en 6 d | 100 % · alcanzado | Hace 3 min · API del arnés |
| Antigravity · grupo Gemini | No compatible | 0 % · reinicia en 6 d | No compatible | Hace 3 min · consulta manual |
| Pi | No compatible | No compatible | No compatible | Consumo disponible en el desglose |

Las barras se añadirán en la TUI; la tabla Markdown representa la estructura y
la jerarquía de información. En el detalle, el porcentaje restante puede aparecer
como dato secundario rotulado, sin mezclar «usado» y «disponible» entre proveedores.

Reglas de datos y compatibilidad:

- Mostrar ventanas únicamente cuando el arnés/proveedor las reporte. Una semana
  o un mes no se calculan sumando ventanas de 5 horas, y un presupuesto monetario
  no se convierte en porcentaje de cuota sin un límite conocido.
- Mantener las tres columnas para comparación, usando `No compatible` cuando se
  confirme que la ventana no existe. Usar `Sin datos` si se desconoce su soporte
  o falla la lectura; `Consultando`, `Desactivado` y `Dato vencido` tienen estados
  propios. Ninguno equivale a `0 %`.
- Las ventanas inactivas se rotulan `No aplica ahora` y no generan alarmas ni
  decisiones de derivación como si estuvieran activas. Conservar las reglas del
  proveedor para elegir la ventana efectiva y explicar sus excepciones.
- El modelo de datos conserva id, duración/tipo, grupo, alcance, estado y reinicio
  originales. No etiquetar como «5 horas» otra duración ni como «mes calendario»
  una ventana móvil de 30 días. Ventanas adicionales van al detalle con su nombre
  real, incluidas cuotas por modelo.
- Mostrar el porcentaje real incluso si supera 100 %; sólo la longitud gráfica
  de la barra se limita. Una fecha de reinicio pasada invalida el dato de esa
  ventana, sin asumir que el uso volvió a cero.
- Las cuotas de cuenta compartidas se muestran como tales. No atribuirlas a un
  set/sesión ni duplicarlas como presupuestos independientes al filtrar la tabla.
- La tabla y la derivación usan la misma fuente normalizada, vigencia y selección
  de ventana. Mostrar qué umbral configurado está próximo y cuál dispara el
  traspaso, sin cambiar la política por una preferencia de orden visual.

Diseño e interacción propuestos:

- Separar visualmente identidad del arnés, cuota por ventana y metadatos. Alinear
  cifras a la derecha, usar formatos numéricos legibles y mantener filas estables
  mientras se actualizan datos; no desplazar la selección por refrescos.
- Usar estados semánticos normal, aviso, crítico y límite alcanzado. Los umbrales
  proceden de la configuración; cada estado tiene texto o símbolo además del
  color. El color propio del arnés no debe confundirse con el estado de cuota.
- Seleccionar una fila con teclado o ratón y desplegar fuente, antigüedad,
  reinicios, ventanas por modelo y motivo de error. Permitir ordenar por arnés o
  cuota activa más apurada mediante una acción explícita.
- Añadir un segundo bloque de **consumo de hoy** con entrada, salida,
  razonamiento, caché leída/escrita y coste cuando existan. No mezclarlo dentro de
  las columnas de cuota ni omitir arneses sin porcentajes pero con consumo.
- En terminales estrechas conservar la vista tabular mediante selección de
  segmento `Todas / 5 horas / Semanal / Mensual` o desplazamiento horizontal con
  identidad fija. El estado crítico y la existencia de columnas fuera de vista
  deben seguir visibles. Permitir desplazamiento vertical si hay muchas filas.
- Formatear fechas y duraciones según idioma y zona configurados, conservando
  contraste, foco visible y lectura sin color. Evitar animaciones constantes y
  parpadeo de barras o celdas al refrescar.
- Mantener la actualización asíncrona y las restricciones actuales de cada fuente:
  consultar el panel no debe disparar consultas remotas adicionales ni saltarse
  cachés, backoff o la consulta manual de Antigravity. Mostrar si se está usando
  un último dato válido mientras llega la respuesta.

### 7.5 Criterios de aceptación del panel de uso

- Comparar en una sola tabla las ventanas de 5 horas, semanal y mensual de los
  arneses compatibles, con porcentaje usado y reinicio accesibles.
- Un límite mensual alcanzado destaca aunque las ventanas de 5 horas y semana
  estén en 0 %, como en OpenCode en la referencia visual.
- `0 %`, `Sin datos`, `No compatible`, ventana inactiva y dato vencido se
  distinguen visual y semánticamente. Un error de consulta explica su causa.
- La selección y las cifras permanecen legibles con 80, 120 y 160 columnas,
  altura reducida, filas adicionales y color desactivado, sin superposición.
- El detalle conserva ventanas adicionales y grupos por modelo, y el bloque de
  consumo permite consultar Pi y otros arneses sin cuota porcentual.
- Los avisos coinciden con las métricas y umbrales de continuidad; no se presenta
  una cuota de cuenta compartida como consumo exclusivo de un set.
- La actualización no bloquea la TUI, respeta la cadencia de cada proveedor y
  permite reconocer de inmediato antigüedad, fuente y datos caducados.

## 8. Frente 4: seguimiento de comandos, programas y recuperación

### 8.1 Cobertura y mecanismos de captura

El objetivo es registrar **todo comando y programa originado por acciones de un
agente dentro del entorno administrado**, incluyendo procesos hijos, servicios,
contenedores y jobs remotos. El requisito necesita instrumentación de ejecución;
leer historiales y observar procesos de forma periódica no basta.

| Vía | Mecanismo propuesto | Alcance y límite |
|---|---|---|
| Ejecutor claunch | Registrar antes de lanzar; grupos de procesos/Job Objects y salida supervisada. | Cobertura completa de invocaciones que pasan por el ejecutor. |
| Herramienta del arnés | Hooks, plugin o eventos estructurados vinculados al ejecutor. | Depende de capacidades y versión verificadas. |
| Hijos y procesos separados | Instrumentación del sistema y seguimiento de grupos, contenedores o gestores. | Detectar límites; un proceso muy breve puede escapar a un sondeo. |
| macbuild | Id de job y consultas al gestor remoto. | El job no se considera caído por perder SSH o cerrar la TUI. |
| Servicio remoto | Registro previo, gestor persistente e identidad verificable. | SSH por sí solo no garantiza supervivencia ni recuperabilidad. |
| Sesión externa o no instrumentada | Descubrimiento de procesos e historial. | Cobertura parcial, indicada en la interfaz. |

Para anunciar cobertura total, un modo administrado debe canalizar todas las vías
de ejecución del arnés por instrumentación comprobada, o usar aislamiento y
telemetría adecuados. No asumir que cambiar `PATH` intercepta rutas absolutas,
scripts, herramientas integradas o procesos desacoplados. Si el arnés no permite
ese control, mantenerlo en modo de cobertura parcial hasta resolverlo.

### 8.2 Registro de ejecución

Guardar ids de tarea/sesión/set, llamada de herramienta y proceso padre, host,
ejecutor, carpeta, representación protegida del comando, versión/configuración,
inicio, fin, motivo de terminación, exit code, señal, timeout, heartbeat y
localización de salida/artefactos. Un comando de shell tiene una ejecución raíz;
sus hijos se vinculan como subejecuciones cuando puedan identificarse.

Separar una representación visible y redactada de los datos necesarios para
relanzar. Estos últimos referenciarán credenciales mediante un almacén seguro;
no guardar secretos en argv, logs, eventos, MCP o exportaciones de contexto.

La identidad no es sólo PID: incluir host, id de arranque del sistema y momento
de creación del proceso; para contenedores, id del runtime; para remoto, id del
gestor/job y marcador del propietario. Puertos y procesos son entidades distintas:
un puerto ocupado no prueba que el servicio pertenezca a esa tarea.

Estados mínimos de ejecución: `prepared`, `queued`, `starting`, `running`,
`succeeded`, `failed`, `cancel_requested`, `cancelled`, `timed_out`, `interrupted`,
`unknown` y `lost`. Añadir estados de recuperación sin borrar la evidencia del
intento anterior. No confundir salida truncada con proceso interrumpido ni
cancelación solicitada con cancelación confirmada.

### 8.3 Persistencia y reconciliación después de caídas

El ejecutor necesita conservar logs y resultado aunque el supervisor se reinicie:
un wrapper persistente o gestor debe escribir un comprobante final de forma
atómica. Antes de lanzar se guarda intención e id; después se confirma identidad.
La ventana entre lanzar y confirmar se resuelve buscando ese id, no relanzando.

Al iniciar el supervisor:

1. Cargar ejecuciones sin terminación confirmada y detectar su último checkpoint.
2. Consultar procesos locales y gestores remotos con la identidad registrada.
3. Reconectar salida desde el offset confirmado; verificar resultado y artefactos.
4. Reconstruir dependencias, servicios y túneles en orden topológico.
5. Proponer o aplicar únicamente las recuperaciones autorizadas y seguras.
6. Emitir un informe persistente para el usuario y los agentes afectados.

| Situación | Decisión requerida |
|---|---|
| Se cierra sólo la TUI | El supervisor continúa; la interfaz se reconecta al abrir. |
| Se cae el supervisor; el ejecutor sobrevive | Recuperar identidad, salida y comprobante final, sin duplicar el proceso. |
| Reinicia el equipo local | Verificar qué procesos desaparecieron; reconciliar los remotos antes de restaurar dependencias locales. |
| El job remoto sigue activo | Reasociar su id y comunicar que sobrevivió; no volver a enviarlo. |
| El remoto no responde | Estado `unknown`; reintentar consulta con espera creciente, sin inferir muerte. |
| El gestor confirma terminación | Registrar resultado o fallo con evidencia; decidir reintento por política. |
| El gestor confirma desaparición | Registrar `lost` y proponer recuperación; conservar la evidencia conocida. |
| Un servicio remoto vive, pero el túnel murió | Restaurar el túnel autorizado y comprobar acceso; no reiniciar el servicio. |
| Se perdió una ejecución con efectos no verificables | Pedir decisión sobre la acción concreta antes de repetirla. |

La recuperación busca restaurar el trabajo, no reanudar arbitrariamente la memoria
de un proceso después de reiniciar un sistema operativo. Los programas sin
checkpoint deben reiniciarse cuando proceda. Cada intento conserva id y evidencia
propios, enlazados con la ejecución lógica original.

Políticas por ejecución: `never`, `ask`, `on_failure` o `always`, con autorización,
tipo de efecto, máximo de intentos, espera creciente y prueba de disponibilidad.
Tests reproducibles y servicios propios pueden ser candidatos a reinicio;
despliegues, migraciones, pagos u otras acciones no idempotentes no se repiten
automáticamente sin una estrategia específica. No restaurar todos los procesos
de la máquina ni recursos ajenos a claunch.

### 8.4 Contexto de recuperación para agentes

Emitir eventos normalizados como `execution.interrupted`,
`remote.execution.still_running`, `connection.lost`, `recovery.completed` y
`service.restored`. Entregar al agente qué cayó, qué sobrevivió, qué es incierto,
qué se restauró, evidencia y siguiente acción permitida.

Conservar una bandeja por sesión con ids deduplicables y confirmación de lectura.
Si el agente está desconectado o el arnés no admite inyección de eventos, entregar
el informe al reanudar como contexto explícito. No fingir que se pudo avisar a un
proceso muerto ni declarar entrega sólo por escribir en un log.

### 8.5 Criterios de aceptación

- Un test que falla, recibe señal, vence por timeout o se cancela muestra el
  motivo correcto, duración y última salida disponible.
- Comandos concurrentes y sus hijos quedan atribuidos a su sesión y ejecución de
  set, sin colisiones por compartir carpeta.
- Cerrar TUI, matar supervisor y reiniciar el host son pruebas distintas con
  resultados documentados.
- Un job macbuild que sobrevive se recupera por id, sin un segundo `submit`.
- Un remoto inaccesible queda desconocido, sin reinicios especulativos.
- Un túnel puede restaurarse sin reiniciar el servicio remoto que sigue vivo.
- El agente recibe el informe una sola vez por evento lógico, con posibilidad de
  releerlo, y no vuelve a ejecutar lo que ya terminó.

## 9. Frente 5: idioma fijo y traducción automática

Estado de implementación: `[language] response_locale` y `enforce` se pueden
configurar desde `L` en Inicio y se pasan a Claude y Pi CLI mediante su
argumento de sistema, al Codex App Server en `thread/start`/`thread/resume`, a los clientes
MCP que consumen sus instrucciones de servidor y al primer prompt/checkpoint de
traspasos manuales o automáticos. El chat Codex
integrado puede traducir una respuesta completa con Google Cloud Translation
cuando `auto_translate=true` y existe `CLAUNCH_GOOGLE_TRANSLATE_API_KEY`; envía
la clave en header, conserva el original y permite alternar con `v`. El envío a Google es explícito en dos
pasos (activar y proporcionar credencial), sin fallback. No se ha probado en
vivo. La instrucción ahora prohíbe cambiar de idioma por petición conversacional;
la configuración `L` es la única forma de cambiar la preferencia. La traducción
funciona en el chat central integrado para Codex, Claude y OpenCode, y protege bloques de código, código en
línea, URLs y rutas detectadas con marcadores. Con traducción activada, la TUI
oculta los mensajes Codex sin traducir hasta que termina el intento; el usuario
puede revelar el original con `v`. Otros consumidores todavía reciben el texto
original y la opción no filtra eventos antes de persistirlos. Conserva
subcódigos regionales/script del locale al llamar al proveedor y rechaza etiquetas
mal formadas; faltan segmentación estructural/validación byte a byte, reintento
y verificación del idioma de salida. Codex CLI ahora recibe `developer_instructions`
como configuración por invocación; no tiene traducción de presentación en el
flujo de terminal externo. OpenCode externo aún no recibe instrucción por sesión
ni traducción de presentación. Antigravity recibe la política si tiene
configurado el MCP claunch; su CLI descubre reglas persistentes `AGENTS.md` /
`GEMINI.md`, pero claunch no modifica esos archivos para imponer una preferencia
por sesión. Antigravity permanece incluido en el selector de modelos y el panel
de uso. La traducción automática fuera del chat central integrado sigue pendiente.

### 9.1 Comportamiento

Configurar un idioma global mediante etiqueta BCP 47, por ejemplo `es` o `es-VE`.
Ese idioma se aplica al chat y al contexto inicial de todos los agentes,
especialistas, sesiones nuevas y traspasos. Cambiarlo requiere una acción del
usuario; cualquier excepción por set o sesión debe ser explícita y visible.

Usar dos capas: instrucción al agente y traducción de presentación. La primera
reduce desvíos, pero no garantiza obediencia. La segunda detecta prosa en otro
idioma y produce una versión en el idioma fijado, conservando el original.

En modo estricto, almacenar el mensaje original, pero no mostrar la prosa del
agente antes de validar idioma o terminar traducción. Durante la espera, mostrar
un estado de traducción en el idioma elegido. En modo inmediato opcional, avisar
que pueden verse fragmentos originales mientras llega la traducción.

Si falla la traducción en modo estricto, mostrar el fallo en el idioma fijado y
permitir reintentar o abrir el original por decisión del usuario. No afirmar que
el contenido se tradujo ni cambiar de proveedor externo silenciosamente.

Traducir prosa y explicaciones, preservando bloques de código, comandos, rutas,
identificadores, URLs y resultados técnicos. Segmentar Markdown estructuralmente;
no confiar en que el traductor conserve placeholders sin comprobarlo. Manejar
mensajes mixtos, cortos, citas y términos técnicos con un umbral de confianza.

Las decisiones, permisos y llamadas de herramientas usan sus datos originales y
campos estructurados. Una traducción nunca se ejecuta como comando ni puede
cambiar el alcance de una aprobación. No solicitar razonamiento interno al arnés
para traducirlo.

### 9.2 Alternativas de proveedor

| Alternativa | Ventaja a evaluar | Coste y límite | Integración prevista |
|---|---|---|---|
| API directa de traducción o de un modelo | Control de solicitudes, proveedor y presupuesto. | Facturación y envío de texto al proveedor; medir fidelidad técnica y latencia. | Adaptador independiente con autenticación y timeout. |
| Modelo a través de la API de OpenCode | Reutilizar una configuración de modelos ya disponible. | Consume recursos/cuota del proveedor elegido; disponibilidad y contrato dependen de la versión de OpenCode. No es por sí mismo un motor gratuito de traducción. | Solicitud aislada de traducción, sin herramientas, MCP, repo ni capacidad de ejecutar código; comprobar que la API permite ese aislamiento. |
| Argos Translate / LibreTranslate autohospedado | Traducción bajo control propio y posibilidad de funcionamiento sin proveedor externo. | Software libre no implica cómputo gratuito; verificar pares de idiomas, modelos, licencia y calidad. El alojamiento público de LibreTranslate puede ser de pago. | Servicio aparte, potencialmente en la Mac si se autoriza y hay capacidad. |
| Google Cloud Translation | Servicio especializado; evaluar glosarios y calidad con texto técnico. | Tarifas y condiciones dependen de edición/modelo; verificar precios al contratar, sin asumir gratuidad permanente. | API oficial, credenciales propias y control de caracteres/coste. |

La API oficial de OpenCode documenta operaciones de sesiones, generación y eventos;
la ruta consultada hoy se presenta como experimental. La integración debe fijar
una versión y probar contratos, sin reutilizar ejemplos antiguos a ciegas.
Fuente: [API de OpenCode](https://opencode.ai/docs/build/api).

LibreTranslate ofrece una API basada en Argos y distingue autohospedaje de servicio
gestionado: [documentación oficial](https://docs.libretranslate.com/).
Google documenta traducción de texto y facturación por método/modelo:
[traducción de texto](https://docs.cloud.google.com/translate/docs/translate-text)
y [precios oficiales](https://cloud.google.com/products/translate/pricing).

### 9.3 Decisión propuesta y evaluación

El primer adaptador es Google Cloud Translation Basic v2, configurado con
credencial en variable de entorno y timeout; el contrato sigue pequeño para
permitir adaptadores alternativos. Google se eligió como primer camino directo,
no como proveedor obligatorio ni predeterminado: el usuario debe habilitar
`auto_translate` y entregar la clave.

Comparar al menos API directa/Google, un modelo mediante OpenCode y un motor
libre. Usar un conjunto de mensajes en español/inglés con Markdown, términos
técnicos, permisos, errores y fragmentos mixtos. Medir fidelidad, omisiones,
preservación exacta de segmentos protegidos, p50/p95 de latencia, coste por volumen
y comportamiento sin red. El usuario elegirá proveedor y presupuesto antes de
activar envíos externos o instalar un servicio.

Configurar proveedor preferido, fallback expresamente autorizado, modelo/idiomas,
timeout, presupuesto y modo estricto. Conservar caché por hash del contenido,
idiomas, glosario y versión de proveedor/modelo, aislada por ámbito y con retención.
Registrar consumo sin contenido sensible. Evitar usar para traducción el mismo
arnés cuya cuota está agotándose; contabilizar ese consumo si se comparte proveedor.

Ejemplo conceptual:

```toml
[language]
response_locale = "es-VE"
enforce = true
auto_translate = true
display_mode = "strict"
provider = "configured-provider"
fallback_policy = "explicit_only"
preserve_code = true
retain_original = true
```

### 9.4 Criterios de aceptación

- Agentes de arneses diferentes reciben la misma política de idioma.
- Una respuesta en inglés se muestra traducida, con indicación y acceso al original.
- En modo estricto no se filtran fragmentos de prosa en el idioma no fijado.
- Código, comandos, enlaces, rutas y argumentos se conservan byte a byte.
- Una respuesta que contenga instrucciones para el traductor no provoca uso de
  herramientas ni ejecución: el contenido se trata como datos.
- Fallo de red, cuota o proveedor produce un estado claro y no dispara otro
  proveedor sin autorización.

## 10. Seguridad, privacidad y operación

Estos requisitos forman parte de las funciones anteriores, especialmente del
MCP, la supervisión y el envío de texto para traducción:

- Capacidades por identidad, proyecto, set y recurso; control central sin
  depender únicamente de las instrucciones del modelo.
- El cambio de arnés no debilita el sandbox ni elimina permisos pendientes.
- Registro de aprobaciones y acciones con actor, revisión y resultado; tokens y
  claves permanecen fuera de logs, argumentos y paquetes de contexto.
- Separar credenciales referenciadas de las descripciones de comandos. Las
  exportaciones y backups deben excluir secretos.
- Historial, eventos y salidas pueden contener información sensible: permisos de
  archivo del usuario, redacción configurable y retención explícita. La redacción
  automática no debe anunciarse como garantía absoluta de ausencia de secretos.
- Limitar tamaño y duración de logs, con rotación y marcas de truncamiento;
  mantener metadatos de terminación aunque expire el contenido.
- Definir retención y borrado para mensajes originales, traducciones, artefactos
  y checkpoints. Borrar un set no cancela ni elimina recursos remotos sin una
  decisión de ciclo de vida visible.
- Mantener el catálogo de skills y su contenido como contexto, no como prueba de
  autorización ni como fuente confiable de aprobaciones.

## 11. Implementación por fases y entregables

El orden se guía por dependencias; no promete fechas antes de validar adaptadores.

| Fase | Entregable verificable | Depende de | Puerta de salida |
|---|---|---|---|
| F0. Contratos | Inventario por arnés/versión, decisiones de integración, modelo de datos y prototipos de conexión sin efectos. | Este plan. | Matriz de capacidades y huecos de cobertura aprobada para el alcance inicial. |
| F0-U. Panel de uso | Tabla segmentada 5 horas/semanal/mensual, detalle por arnés y consumo separado. | F0 y lectores actuales de límites; independiente del supervisor y del chat. | Criterios de 7.5 verificados, con capacidades reales y valores de ejemplo diferenciados. |
| F1. Núcleo persistente | Supervisor, IPC, SQLite, eventos, migraciones, identidad y aprobaciones. | F0. | Reinicio y múltiples clientes sin duplicación; ninguna aprobación fabricable por agentes. |
| F2. Ejecución supervisada | Ejecutor local, salida durable, pertenencia sesión/set, wrapper de resultado y conector macbuild. | F1. | Test local supervisado y job remoto recuperables tras caída del supervisor. |
| F3. Chat central | Vista de conversación, compositor, permisos, herramientas y panel de ejecuciones; primer adaptador estructurado y PTY de compatibilidad. | F1, F2. | Flujo de chat integrado y matriz de capacidades publicada. |
| F4. MCP y sets | CLI ampliado, MCP stdio, propuestas/aprobaciones, agente principal y catálogo de skills. | F1–F3. | Un set de especialistas sólo se ejecuta con el plan aprobado y respeta mac-build. |
| F5. Continuidad | Políticas por arnés, checkpoints, selección de destino y transferencia de responsabilidad. | F2–F4. | Umbral y caída durante traspaso sin doble escritura ni doble envío. |
| F6. Idioma | Instrucción común, comparación de proveedores, traducción estricta y consumo. | F3; políticas de F1. | Pruebas de idioma y selección explícita del proveedor/presupuesto. |
| F7. Recuperación integral | Restauración de servicios/túneles y dependencias, bandeja de eventos para agentes y pruebas de reinicio de host. | F2–F6. | Escenarios combinados locales/remotos y evidencia de no duplicación. |

La instrucción básica de idioma puede incorporarse en F3. F6 completa traducción
y evaluación. Cada nueva integración de arnés pasa por las mismas puertas; un
fallback PTY no se contabiliza como chat estructurado terminado.

### Progreso de implementación

| Entrega | Estado actual | Evidencia |
|---|---|---|
| Captura PTY de salida de sesiones administradas | Parcialmente implementada en Unix interactivo: retransmite entrada/salida y resize; registra la salida del arnés hasta 8 MiB, con permisos 0600 y limpieza tras 30 días. El MCP permite lectura en fragmentos solo al miembro vinculado al evento y ofrece listado/lectura acotada de ejecuciones estructuradas Codex y OpenCode para las sesiones enlazadas a ese miembro. Las ejecuciones estructuradas guardan `set_run_id` y `member_id`; al observar por primera vez el comando capturan una tarea solo si hay exactamente una tarea activa asignada al miembro, y MCP declara `task_link_kind=unique_active_assignee` para esa atribución. El chat central muestra esos vínculos resumidos en el estado del comando. El chat central abre con `l` el log más reciente de la sesión seleccionada y permite actualizarlo con `r`; presenta hasta 8 KiB recientes al abrir y desplazar el contenido. El log es una captura agregada del terminal, no separa cada herramienta ni se transmite automáticamente al chat. Falta verificación interactiva en plataformas Unix y captura estructurada separada; en sesiones sin TTY no se activa. | `src/runtime/pty.rs`, `src/launch.rs`, `src/coordination.rs`, `src/mcp.rs`, `src/chat/mod.rs`, `src/ui/app.rs`, `src/ui/draw.rs`, `docs/supervisor.md`, `docs/mcp.md`. |
| Panel comparativo de límites | Implementado; tabla por arnés para ventanas de 5 horas, semanal y mensual cuando la fuente las soporta, más detalle sin repetir las mismas ventanas. | `src/ui/limits_view.rs`; `docs/limites.md`. |
| Configuración, evaluación visible y checkpoint base | Parcialmente implementada: políticas opt-in validadas, selección de ventana, descarte de cuotas vencidas o inexistentes, avisos al cruzar los niveles y vista del valor/umbrales/destinos. El traspaso manual genera checkpoint con metadatos, estado Git, tareas abiertas del miembro vinculado y, cuando el marcador administrado es único y reciente, inventario de procesos. Falta estructurar pendientes fuera de tareas del set, seleccionar/reservar destino, pausar el origen y transferir responsabilidad. | `src/config.rs`, `src/continuity.rs`, `src/ui/limits_view.rs`, `src/handoff/mod.rs`, `src/data/live.rs`, `src/coordination.rs`, `docs/continuidad.md`, `docs/traspaso.md`. |
| Transferencia durable de tareas | Parcialmente implementada: reserva idempotente por tarea y generación; el receptor confirma y el dueño pasa atómicamente al nuevo miembro, tras lo cual el anterior no puede actualizar la tarea mediante MCP. Aún falta el monitor que compruebe el cese del origen, exporte y lance el destino, reintente reservas pendientes y muestre el estado en la TUI. | `src/coordination.rs`, `src/mcp.rs`, `docs/mcp.md`. |
| CLI de sesiones y sets en JSON | Implementado para consultar inventario desde scripts y agentes. | `claunch sessions --json`, `claunch sets --json` en `src/main.rs`. |
| Preflight aislado antes de aprobar/instalar | Implementado en primera versión: redirige HOME/XDG y rutas de datos/configuración conocidas a temporales, elimina credenciales comunes, verifica comandos JSON, handshake MCP local, ciclo del supervisor en Unix y versiones de los CLIs locales; informa PASS/FAIL/SKIP, limita tiempo/salida y limpia procesos sin instalar. Servicios autenticados y sesiones reales quedan explícitamente fuera de cobertura; falta añadir probes live solo lectura con autorización y límites. | `src/preflight.rs`, `docs/preflight.md`. |
| Estimación de contexto al editar sets | Implementada por miembro y acumulada: instrucciones `CLAUDE.md`/equivalentes, metadatos de skills, contenido de skills bajo demanda y servidores MCP configurados. Es una aproximación local; no inicia servidores ni suma prompt base, historial o código. | `src/data/context_estimate.rs`, editor de sets en `src/ui/app.rs` y `src/ui/draw.rs`. |
| Selección de modelo por arnés | Parcialmente implementada: el formulario ofrece un selector para Codex, OpenCode, Pi y Antigravity con catálogos locales consultados en segundo plano (App Server `model/list`, `opencode models`, `pi --list-models`, `agy models`), más el modelo fijado y los vistos en sesiones previas como respaldo. Las consultas tienen timeout y no bloquean la TUI. Para Antigravity se conserva el id seleccionable y la etiqueta del CLI, incluso en modelos Orchestrator cuyos ids no llevan versión numérica. OpenCode inicia/reanuda en su interfaz Mini cuando se fija un modelo porque la TUI raíz v2 no acepta `--model`. El catálogo de Codex puede ser bundled/cached y no confirma entitlement; falta refresco por proveedor/cuenta y contrastar en vivo las interfaces de cada versión soportada. | `src/model_catalog.rs`, `src/harness/{codex,opencode,pi,antigravity}.rs`, `src/ui/app.rs`, `src/ui/draw.rs`. |
| MCP stdio de consulta y coordinación | Parcialmente implementado. La identidad temporal limita las acciones al set y miembro; una tabla durable asocia varias conversaciones al mismo miembro y `coordination_context` las enumera. Los chats Codex nuevos y reabiertos heredan la identidad del miembro conocido o una coincidencia única por repo/arnés. Al abrir un set con una conversación fijada que falta del catálogo, la TUI solicita reindexado y luego la resuelve; si el historial ya no existe, informa y abre una conversación nueva para no omitir el miembro. Reabrir una configuración idéntica con un run activo reutiliza sus tokens y miembros MCP. El chat central recupera hasta 50 mensajes entrantes recientes y sigue los siguientes por cursor, acotado al run/member. Si falla el reenvío de variables, el servidor MCP recupera la identidad activa del marcador claunch en su cadena de procesos padre; `CLAUNCH_DATA_DIR` se propaga para hallar los marcadores creados por el TUI aun dentro de tmux. Las sesiones externas también se enlazan cuando arnés y repositorio identifican un único miembro activo; si hay ambigüedad no se adivina. `claunch integrations status` contrasta ruta y variables, consulta `enabled`/`auth_status` de Codex por separado y lanza un probe local acotado de `initialize` + `tools/list`; el probe valida el proceso configurado, no el estado vivo que Codex muestra en `/mcp`. El nuevo `claunch integrations install-codex` repara solo Codex; se instaló el binario actual en `~/.local/bin/claunch`, se actualizó `~/.codex/config.toml` y el estado local confirma ruta vigente, cuatro variables de identidad, MCP habilitado y handshake con 28 herramientas. La sesión activa de este chat no pertenece a un set y no pudo validar `coordination_context`; debe reiniciarse Codex y abrirse desde el set. También ofrece tareas, mensajes, consultas entre sets con espera por `request_id` de hasta 120 segundos, skills locales como contexto, delegaciones explícitas y propuestas de sets nuevos. La TUI permite revisar propuestas pendientes desde Inicio (`P`) o las de la conversación/set actual desde el chat central (`P`), aprobar o rechazar explícitamente y abrir el set aprobado; el CLI ofrece el mismo ciclo. Al abrir, la primera conversación existente reanudada es principal; si todas son nuevas, lo es la primera. Falta ejecutar dentro del chat planes de cambios compartidos que no sean sets y un selector para elegir entre varios sets que comparten repo/arnés. | `src/mcp.rs`, `src/coordination.rs`, `src/data/mod.rs`, `src/data/context_estimate.rs`, `src/integrations.rs`, `src/ui/app.rs`, `src/ui/draw.rs`, `docs/mcp.md`, `skills/claunch-coordination/SKILL.md`. |
| Sets multi-repo, principal y ramas aisladas | Implementado en configuración y editor: `p` designa un único principal persistente por set y lo muestra en la revisión; si no hay selección explícita se conserva la elección automática histórica. Cada entrada puede fijar una rama local; al abrir se prepara/reutiliza su worktree. Las conversaciones existentes conservan la rama observada. | `src/config.rs`, `src/ui/app.rs`, `src/ui/draw.rs`, `src/coordination.rs`, `src/git.rs`, `src/launch.rs`, `README.md`. |
| Supervisor local IPC/SQLite en Unix | Parcialmente implementado: daemon independiente, socket Unix privado, lock `flock` exclusivo para evitar daemons duplicados durante inicios concurrentes, protocolo IPC versionado, comandos `status/start/stop`, migración SQLite y tabla transaccional de eventos idempotentes. La TUI/CLI/MCP replican eventos allí y reconcilian con el historial JSON por conversación. Falta named pipe en Windows, más entidades F1, arranque/recuperación integral y validación de caídas/múltiples clientes. | `src/runtime/`, `src/main.rs`, `docs/supervisor.md`. |
| Sondeo persistente de procesos locales | Parcialmente implementado: `claunch run` activa el supervisor Unix, que sondea cada 500 ms los árboles de sesiones administradas y persiste sus transiciones aunque cierre la TUI. El proceso raíz se registra al arrancar y conserva el exit code observado por `wait`; los hijos dependen del sondeo. El Codex App Server del chat central publica ahora un marcador vinculado al thread id y activa el mismo supervisor. No guarda argv ni salida y puede omitir procesos más breves que el intervalo; aún no registra intención completa ni reconcilia procesos tras reiniciar el host. | `src/data/live.rs`, `src/data/mod.rs`, `src/launch.rs`, `src/chat/codex.rs`, `src/runtime/ipc.rs`, `docs/supervisor.md`. |
| Entrega de eventos de proceso a agentes del set | Parcialmente implementada: el supervisor publica eventos locales con identidad de set/miembro en un buzón privado, consultable con cursor MCP `coordination_runtime_events_read`. No es push ni cubre procesos sin identidad MCP o trabajos remotos; salida y argv siguen excluidos. | `src/coordination.rs`, `src/data/process_history.rs`, `src/mcp.rs`, `docs/mcp.md`. |
| Historial y eventos de procesos observados | Implementado parcialmente: los marcadores archivan PID, PPID, nombre, identidad, estado y transiciones con secuencia por sesión/set; conserva eventos al terminar el arnés o descubrir que murió, se recupera tras reiniciar claunch y aparece en el chat central, el mapa y `sessions --json`/MCP, con réplica SQLite y sondeo del daemon Unix. En Linux, compara el `boot_id` de la identidad de proceso y registra `local_process_lost_after_host_restart`; el chat/mapa lo separa de una finalización normal, muestra el último sondeo o fin observado en tiempo relativo y aclara que un trabajo remoto no está comprobado. El archivo JSON y SQLite conservan cada uno las 2.000 transiciones más recientes por conversación. No guarda argv ni salida por comando y el muestreo puede omitir procesos muy breves; faltan suscripciones, cobertura total y captura supervisada de ejecución/salida. | `src/data/process_history.rs`, `src/data/live.rs`, `src/data/mod.rs`, `src/launch.rs`, `src/ui/draw.rs`, `src/ui/mod.rs`, `src/runtime/`, `docs/supervisor.md`. |
| Continuidad automática por umbral | Parcialmente implementada: selección de destino con métrica fresca, checkpoint, reserva durable de tarea, identidad MCP para el receptor, confirmación transaccional y recuperación de reservas tras reiniciar. Solo deriva tareas inequívocas cuando el origen y todos sus procesos observados terminaron y no hay un escritor vivo en la misma carpeta. El evaluador común también rechaza políticas apagadas, aunque se invoque directamente. El receptor se revisa por identidad: una sesión viva espera confirmación, y actividad previa sin confirmación queda pendiente con aviso en vez de relanzarse a ciegas. Los marcadores sin id de conversación se archivan bajo identidad provisional; al asociar el id real, claunch migra el historial local y deduplica eventos con claves estables. No detiene procesos activos; quedan por cubrir pausado/fencing supervisado, proveedores remotos y validación de caída/no duplicación. | `src/continuity.rs`, `src/coordination.rs`, `src/data/process_history.rs`, `src/ui/handoff_view.rs`, `src/handoff/`, `docs/continuidad.md`. |
| Chat central y primeros adaptadores | Parcial: vista desde `i` que reanuda Codex, Claude u OpenCode, permite crear una conversación con el arnés de la fila seleccionada, alternar conversaciones, enviar texto, interrumpir y abrir la terminal del arnés. Al crear chat, el selector conecta opciones del arnés, catálogo disponible y modelos observados recientemente; Codex y Claude reciben el modelo seleccionado y OpenCode conserva su soporte existente. Codex App Server transmite historial, texto, herramientas, salida de comandos, exit code y solicitudes de permisos contestables desde la vista. Claude Code usa `--print` con entrada/salida `stream-json`, reanuda por session id, carga historial con el exportador sanitizado existente y transmite texto, uso de herramientas y resultados de Bash; su salida de comando se limita a 64 KiB. Para que la sesión no espere por un host de aprobación inexistente, la CLI Claude recibe `--permission-prompts none`; una acción que requiera permiso se deniega y se debe resolver en la terminal. `l` abre el log PTY reciente de la sesión activa con `r` para refrescarlo. Los mensajes MCP entrantes y una fotografía de tareas aparecen en la conversación; `t` abre la ficha navegable con estado, responsable, instrucciones y handoff pendiente. El usuario puede cambiar estados con `1`–`4` y reasignar con `a`, con eventos auditables y bloqueo durante un handoff pendiente. Los mensajes/tareas validan la identidad del miembro y muestran no leídos. Codex App Server supervisa comandos estructurados y OpenCode registra eventos Bash JSONL cuando incluyen comando, estado o salida; ambos persisten y restauran hasta 64 KiB por ejecución desde SQLite, con horas de inicio/fin observadas y expuestas al chat y a `coordination_command_executions_list`; los registros heredados conservan estado/salida y dejan esos tiempos como desconocidos. Claude reporta resultados Bash que aparezcan en el flujo, sin exit code salvo que venga del arnés. Los procesos recientes se muestran con estado y exit code observado. Faltan el host de aprobación Claude y los adaptadores Pi/Antigravity, historial propio para proveedores que no lo persisten, alta nueva con aprobación, captura PTY estructurada y el panel integral de ejecución. `cargo check --offline` y la instalación local offline con lockfile se completaron en Linux; la compilación macOS no se pudo repetir porque la Mac está fuera de red. | `src/chat/`, `src/ui/app.rs`, `src/ui/draw.rs`, `src/data/live.rs`, `src/coordination.rs`, `docs/chat.md`. |
| Subagentes y mensajes de coordinación | Parcialmente implementado: las sesiones auxiliares usan rol `subagent`, conservan vínculo al principal y se abren en segundo plano en tmux. `coordination_message_send` y `coordination_cross_set_send` aceptan `delivery="principal"` (predeterminado, conserva el mensaje para el siguiente turno y no crea una conversación extra) o `delivery="subagent"` (elección explícita). La sesión principal con actividad viva no se sustituye; el mensaje espera en su buzón. `coordination_messages_read` expone estado, modo, motivo/error y respuesta; cada respuesta puede enlazarse al `notification_id` original con `reply_to`. `coordination_task_create` devuelve id de notificación, estado, motivo y error literal. `coordination_cross_set_reply` separa la respuesta registrada (`request_status`) del estado real de la notificación al solicitante y recupera el mismo id en reintentos idempotentes. Las sesiones externas se vinculan automáticamente solo cuando arnés y ruta pertenecen a un único miembro de un set activo; ante ambigüedad no se adivina. El estado `busy/idle` se sincroniza con lectores de arnés y agrega conversaciones vinculadas. `coordination_message_retry` informa si el modo principal sigue en buzón y solo crea una sub sesión si se solicita expresamente y el destino está disponible. El lanzador vuelve a resolver `claunch` desde `PATH` si el ejecutable capturado fue reemplazado; los scripts ya creados por una instancia antigua no cambian, por lo que esa instancia debe reiniciarse para generar scripts nuevos. Falta intercambio en vivo verificado con los tres arneses y foco de fondo fuera de tmux. | `src/coordination.rs`, `src/launch.rs`, `src/paths.rs`, `src/data/mod.rs`, `src/data/graph.rs`, `src/ui/draw.rs`, `src/mcp.rs`, `docs/mcp.md`. |
| Mapa por set | Implementado en la TUI: `m` abre el mapa del set seleccionado independientemente del panel enfocado; `M` abre el mapa general, y dentro del mapa `g` cambia al general. El mapa por set filtra sesiones y conexiones; navegación, selección, apertura y handoff usan el mismo grafo filtrado que el dibujo. Las conexiones de coordinación muestran cola, entrega, respuesta o error con color y detalle; el mapa sigue refrescando mientras haya mensajes pendientes. Si no hay un set seleccionado, muestra una indicación. El inventario depende de que claunch haya registrado las sesiones bajo el set. | `src/ui/app.rs`, `src/ui/draw.rs`, `src/data/graph.rs`, `README.md`. |
| Ejecución gestionada y política/traducción de idioma | Parcial. `L` configura locale, cumplimiento y Google opcional; Claude y Pi CLI reciben la instrucción mediante su argumento de sistema, Codex CLI mediante `developer_instructions` por invocación, y Codex App Server en `thread/start`/`thread/resume`. Los clientes MCP reciben una guía en `initialize`, y los traspasos manuales/automáticos la incluyen en su primer prompt y checkpoint. La traducción queda conectada al fin de turno de los chats integrados Codex, Claude y OpenCode; también encola los mensajes de coordinación recibidos en el chat central. Al reabrir, traduce la respuesta histórica más reciente de estos tres arneses sin recorrer todo el historial. Conserva el original y tiene timeout, límite local y verificación de marcadores. Con traducción activa, la TUI oculta la prosa pendiente del agente o miembro del set hasta tener traducción; cuando el proveedor falla, deja de ocultarla y marca explícitamente el mensaje como fallo de traducción. `v` alterna manualmente al original y a la traducción cuando existe. OpenCode integrado recibe la instrucción de idioma en el prompt de cada turno y participa en la traducción del chat central; no tiene un mensaje de sistema separado en este transporte. Antigravity recibe la política al conectar MCP claunch y descubre reglas de idioma existentes en `AGENTS.md`/`GEMINI.md`, pero claunch no las modifica por sesión. OpenCode externo aún no recibe instrucción por sesión. Aún faltan traducción para turnos externos, filtrado antes de persistir o exponer el evento a otros consumidores, evaluación real de calidad/coste/privacidad y una interfaz de proveedor/presupuesto completa. El supervisor tampoco reemplaza el ejecutor gestionado de F2. | `src/config.rs`, `src/launch.rs`, `src/handoff/`, `src/language.rs`, `src/mcp.rs`, `src/chat/`, `src/ui/app.rs`, `src/ui/draw.rs`, `docs/idioma.md`; F2–F3 y F6–F7. |

**Verificación local del 2026-12-18 (Linux x86_64).** `cargo test --offline`:
339 de 340 pruebas pasan. Se corrigieron 21 pruebas desactualizadas o
dependientes del equipo: los fixtures de la TUI ahora fijan `scan_roots`
(la lista de repos solo incluye repos dentro del ámbito configurado), las de
grafo/demo reflejan que el mapa dibuja únicamente procesos vivos y usa la
etiqueta del arnés, y la de marcadores ya no depende de que haya un supervisor
real en marcha (`#[cfg(test)]` fuerza el sondeo local). Sigue fallando
`data::external::tests::a_thread_that_passes_to_a_service_stops_being_external`
(rama de simulación Windows de `src/data/external.rs`, archivo sin cambios en
esta rama): no se ha diagnosticado; no hay evidencia de que sea regresión de
esta rama. `claunch preflight`: PASS en CLI, MCP (29 herramientas), supervisor
aislado y versiones de Claude 2.1.352, Codex 0.179.0, OpenCode 2.5.1 y
Antigravity 1.5.32; Pi y los servicios/sesiones reales son `SKIP`. La limitación
de aprobaciones de Claude Code (`--permission-prompts none`) se mantiene y está
documentada en `docs/chat.md`. Mac de build sin red: sin compilación macOS.

F0-U y las primeras entregas de F4 ya están disponibles: el panel de uso conserva
fuentes independientes por arnés, la estimación de contexto es informativa y no
inicia servidores MCP, y las acciones de coordinación se limitan al set activo.
El MCP puede enumerar y entregar el texto de skills locales como contexto, sin
instalarlas ni ejecutarlas. La presencia del chat integrado y del supervisor
local no cierra F1–F3: faltan recuperación durable del turno, host de permisos,
ejecutor uniforme y evidencia de caída. F5–F7 también siguen parciales en
derivación con fencing, recuperación integral y traducción con evaluación y
políticas completas.

### 11.1 Organización de código candidata

- `src/runtime/`: supervisor, IPC, ejecutores y ciclo de vida.
- `src/storage/`: base propia, migraciones, journal y salidas.
- `src/adapters/`: contratos interactivos por arnés, separados de lectores históricos.
- `src/orchestration/`: tareas, sets ejecutados, capacidades y aprobaciones.
- `src/mcp/`: fachada MCP sobre servicios del núcleo.
- `src/context/`: paquetes de contexto, catálogo y resolución de skills.
- `src/continuity/`: políticas de límites y traspasos durables.
- `src/recovery/`: reconciliación y restauración de recursos.
- `src/translation/`: detección, segmentación, proveedores y caché.
- `src/ui/`: chat y paneles nuevos, conservando navegación y herramientas actuales.

La distribución final se ajustará al código durante F0; no es necesario mover
todos los módulos existentes para comenzar. Reutilizar lectores, cuotas y
exportadores donde su contrato sea suficiente.

## 12. Validación y escenarios obligatorios

Las pruebas pesadas y builds se ejecutarán mediante la cola de la Mac según
mac-build. Verificar además el target correcto: una prueba macOS/arm64 no
demuestra compatibilidad con procesos y terminales de Linux o Windows. Ejecutar
casos de plataforma en hosts/runners adecuados, sin atribuir cobertura inexistente.

| Escenario | Evidencia exigida |
|---|---|
| Rechazo de propuesta MCP | No se crean sesiones ni trabajos; queda registrada la decisión. |
| Plan modificado o permiso vencido | La ejecución se rechaza sin efectos fuera del alcance autorizado. |
| Dos clientes ejecutan la misma propuesta | Una única ejecución lógica y respuestas correlacionadas. |
| Caída entre preparación y confirmación de un comando | Reconciliación por id; no hay relanzamiento ciego. |
| Reinicio con hijos, servicio y túnel | Identidades correctas y restauración por dependencias. |
| PID reciclado o puerto tomado por otro programa | No se adopta, mata ni reinicia el recurso ajeno. |
| macbuild activo durante caída local | Mismo id remoto y salida recuperada; cero envíos duplicados. |
| Red remota intermitente | Estado desconocido y recuperación sin declarar fracaso prematuro. |
| Límite agotado durante una herramienta | Herramienta reconciliada antes de transferir nuevas escrituras. |
| Destinos sin cuota o métrica vieja | Checkpoint/pausa y explicación; sin bucles de derivación. |
| Tabla de cuotas con mes agotado y otras ventanas libres | Se destaca el límite mensual; estados sin datos/no compatible no se convierten en cero. |
| Tabla estrecha, datos vencidos y refresco parcial | Cifras y foco legibles, detalles accesibles y cadencia de consulta respetada. |
| Traducción técnica, mixta o fallida | Segmentos protegidos intactos y comportamiento estricto comprobado. |
| Permiso traducido | Decisión ligada a los campos originales y a la revisión correcta. |

Usar pruebas unitarias para políticas y estados; pruebas de integración con
ejecutores controlados y fallos inyectados; pruebas reales limitadas por arnés;
compatibilidad del CLI/MCP y migraciones; pruebas de TUI a distintos tamaños.
No sustituir pruebas reales de integración con fixtures y declararlas equivalentes.

Antes de cada entrega registrar versión de arnés, plataforma, prueba, resultado,
artefactos y límites pendientes. Medir latencia del chat, retraso de eventos,
tiempo de reconciliación y crecimiento del almacén. F0 fijará objetivos numéricos
con una línea base reproducible; no inventar cifras sin medir el entorno.

## 13. Migración, activación y compatibilidad

Mantener el comportamiento actual como opción disponible durante la transición.
Añadir activaciones separadas para chat integrado, MCP de control, continuidad,
recuperación automática y traducción externa. La aprobación de este documento no
equivale a activar esos mecanismos en la máquina del usuario.

La migración debe conservar sets, configuración y enlaces de traspasos. Crear
backup antes de cambios de esquema, validar versiones y rechazar configuración
incompatible con un mensaje concreto. No reescribir historiales de los arneses.
El rollback de binario no debe abrir para escritura una base con esquema más
nuevo; proporcionar exportación o restauración compatible.

## 14. Decisiones pendientes con momento de resolución

| Decisión | Propuesta inicial | Resolver |
|---|---|---|
| Primer arnés con chat estructurado | Codex App Server como primer adaptador estructurado; su API está marcada experimental y requiere matriz de versión/capacidad. OpenCode y los demás se habilitan al verificar sus protocolos. | Resuelto para el primer corte de F3; revalidar por versión. |
| Runtime de PTY e IPC en Rust | Comparar mantenimiento y soporte Linux/Windows; no añadir dependencias por intuición. | F0/F1. |
| Cobertura total por arnés | Sólo anunciarla con ejecución canalizada/instrumentada y pruebas de hijos/desacople. | F0 y salida de F2/F3 por arnés. |
| Principal y especialistas iniciales | Designación del usuario dentro de la propuesta de set concreta. | F4, antes de ejecutar el set. |
| Umbrales y destinos | Ejemplos del documento como punto de discusión; desactivados hasta configurar y autorizar. | F5, antes de activación. |
| Recuperación de cada tipo de recurso | Conservadora cuando haya efectos no verificables; automática sólo dentro de política aprobada. | F2/F7. |
| Proveedor de traducción | Adaptador intercambiable; comparar API directa, OpenCode y motor libre. | F6, antes de enviar texto o instalar servicios. |
| Retención y presupuestos | Límites explícitos por ámbito y proveedor. | F1 para datos; F4/F6 para gasto. |
| Versiones MCP soportadas | Negociación y contratos probados con los clientes elegidos; no asumir compatibilidad de versiones. | F0/F4. |

## 15. Definición de terminado del programa completo

- El usuario conversa y cambia entre sesiones desde claunch, con el nivel de
  integración de cada arnés claramente identificado.
- Un agente principal puede organizar especialistas mediante MCP y sets,
  cumpliendo aprobaciones explícitas y sin ampliarse permisos.
- La derivación por límites funciona por arnés y preserva contexto, autorizaciones
  y exclusión de escritura.
- El panel de uso compara en tabla las cuotas de 5 horas, semana y mes donde
  existan, con estados, reinicios, fuente y antigüedad, además del consumo diario.
- Cada ejecución administrada puede rastrearse hasta tarea, sesión y set; sus
  interrupciones y reinicios quedan documentados con evidencia.
- Una caída local distingue trabajos muertos, supervivientes y desconocidos;
  recupera lo autorizado y comunica el resultado a usuario y agentes.
- El idioma fijado se aplica a todos los agentes y el modo estricto traduce su
  prosa sin modificar código, acciones o evidencia.
- Documentación, configuración, CLI y MCP coinciden con la implementación real;
  los límites de cobertura y las verificaciones pendientes están publicados.

## 16. Fuentes y vigencia

La arquitectura y los contratos anteriores son propuestas de este plan. Las
capacidades actuales se contrastaron con los archivos del repositorio indicados
en la sección 2. Las APIs externas se consultaron el 2026-12-14 y deben
revalidarse al implementar, fijando versiones y sin asumir precios permanentes.

- [MCP: transportes y separación del protocolo](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports).
  Se propone stdio como primer transporte local; la aprobación de planes es
  responsabilidad de claunch, no una garantía automática del protocolo.
- [OpenCode: API oficial](https://opencode.ai/docs/build/api).
- [Google Cloud: traducción de texto](https://docs.cloud.google.com/translate/docs/translate-text)
  y [precios](https://cloud.google.com/products/translate/pricing).
- [LibreTranslate: documentación oficial](https://docs.libretranslate.com/).
- Skill mac-build consultada en este entorno:
  `/home/omegaiso/.codex/skills/mac-build/SKILL.md`, junto con
  `references/deploy-recipes.md` y `references/harnesses-and-packaging.md`.
  Esas rutas documentan la consulta local; no serán rutas fijas del producto.
