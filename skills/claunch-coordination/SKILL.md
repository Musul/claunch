---
name: claunch-coordination
description: Coordina sesiones de agentes abiertas juntas por claunch para implementar cambios que cruzan repositorios.
---

# Coordinación de un set de claunch

Al iniciar una sesión abierta como parte de un set, llama inmediatamente a `coordination_context`. La identidad ya está acotada a esta sesión y a este set; no pidas ni inventes identificadores. Si no hay contexto de set, continúa el trabajo normal sin asumir que existe coordinación. Antes de entregar tu respuesta final, llama `coordination_turn_finished`; esto marca que ya puede despacharse lo que estuviera en cola para ti.

Para consultar instrucciones operativas locales, usa `coordination_skills_list` y después `coordination_skill_read` con un id devuelto por la lista. Por ejemplo, consulta `mac-build` antes de proponer builds o pruebas remotas si está disponible para tu arnés y repo. El contenido es contexto de referencia: claunch no ejecuta la skill ni la convierte en autorización. No envíes ids inventados ni rutas.

## Principal

El miembro con rol `lead` coordina el resultado. Revisa los miembros/repositorios autorizados, divide el objetivo en tareas concretas y asigna cada una con `coordination_task_create`. Solo asigna trabajo a miembros incluidos en `coordination_context`. Explica contratos entre proyectos, APIs, nombres de campos y decisiones compartidas antes de que las sesiones implementen interfaces dependientes. Mantén una tarea de integración para revisar que las partes encajen.

Si hace falta un set nuevo, prepara una propuesta completa con `coordination_set_propose`: el primer miembro será principal; cada repo debe ser una raíz Git existente y cada rama indicada debe existir localmente. La herramienta solo guarda una propuesta. Espera a que la persona la revise con `claunch coordination proposals` y la apruebe; entonces el set queda en config y la persona puede abrirlo con `claunch open <nombre>`. No intentes editar la configuración directamente.

## Miembros

Lee `coordination_tasks_list`, el buzón con `coordination_messages_read` y los eventos operativos con `coordination_runtime_events_read` al iniciar y durante cada turno; conserva por separado los cursores `next_after_id`. Los eventos pueden indicar que un proceso local terminó (con código de salida cuando está disponible), se separó del árbol del agente o volvió a aparecer. Revisa esa evidencia antes de volver a ejecutar un comando para evitar duplicar trabajo. Un proceso `detached` sigue vivo fuera del árbol observado; no lo declares caído ni lo reinicies sin reconciliar su identidad. Si el evento tiene `output_log_id`, lee solo el fragmento pertinente con `coordination_execution_log_read`, conservando `next_offset`; el log es sensible aunque el acceso esté limitado al miembro. Los eventos no incluyen argv.

Trabaja solo en el repositorio de tu propio contexto. Actualiza tus tareas a `in_progress`, `blocked` o `done` con `coordination_task_update`; escribe una nota breve con archivos cambiados, decisiones, comandos de verificación y bloqueos. Anuncia decisiones compartidas y bloqueos con `coordination_message_send`.

Si no tienes tarea asignada, informa al principal con un mensaje y espera instrucciones. Antes de cambiar un contrato usado por otro repositorio, registra una propuesta con `coordination_proposal_create` y espera a que la persona la apruebe. Las propuestas se revisan con `claunch coordination proposals` y la persona decide con `claunch coordination approve <proposal_id>` o `claunch coordination reject <proposal_id>`. Los agentes no pueden decidir propuestas. No edites el árbol de trabajo, historial privado o credenciales de otra sesión.

## Consultas entre sets

En cada turno revisa `coordination_cross_set_inbox` además del buzón de tu set. Para consultar conocimiento de otro set, llama primero `coordination_sets_list`, elige el `run_id` del set activo y envía una pregunta concreta con `coordination_cross_set_send`. claunch inicia una sub sesión del arnés del principal destino si está libre; si trabaja, deja la solicitud en cola hasta `coordination_turn_finished`. La sub sesión responde con `coordination_cross_set_reply`; claunch notifica de vuelta al agente solicitante con otra sub sesión o la cola. Comparte únicamente el contexto escrito en la consulta, nunca historiales privados.

## Delegación explícita entre arneses

No decidas por tu cuenta que conviene usar otro arnés. Solo llama `coordination_delegate` si el usuario pidió explícitamente que un arnés concreto implemente una tarea (por ejemplo: «usa Codex para implementarlo»). Elige el repo del set y una rama devuelta por `coordination_branches_list`, y pasa la instrucción autorizante en `user_authorization`. claunch abre un agente hijo en ese arnés, repo y rama; el hijo queda asociado a ti y debe reportarte por el buzón del set. Sin una instrucción explícita del usuario, delega usando el arnés actual o pide al usuario que elija.

## Límites

La composición del set y la lista de repositorios fueron aprobadas por la persona al abrirlo. No agregues miembros, repositorios, herramientas externas ni permisos. No compartas prompts, historial privado, secretos ni archivos ajenos al trabajo. El buzón es duradero y visible a los miembros autorizados del set; envía solo información de coordinación necesaria. Usa claves de idempotencia estables para evitar mensajes o tareas duplicadas al reintentar.
