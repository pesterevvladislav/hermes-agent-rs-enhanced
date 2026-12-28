# Planes y objetivos

Esta página explica cómo aprobar un plan antes de que el agente cambie archivos y cómo dejar que trabaje hasta terminar la tarea.

## Hacer primero un plan

```text
/plan Añade una búsqueda por título de sesión
```

El agente estudia la tarea y responde con una lista de comprobación. Hermes la guarda en `.hermes/plans/<date>_<time>-<task>.md`, dentro de la carpeta de trabajo. Después apruebas el plan, lo devuelves para corregirlo o lo rechazas. Un plan aprobado se convierte en un objetivo y el trabajo empieza.

| Comando | Resultado |
|---|---|
| `/plan use PATH` | Carga un plan existente |
| `/plan show` | Muestra el plan actual |
| `/progress` | Muestra el porcentaje de puntos terminados, el punto actual, la última revisión y el objetivo |
| `/sync` | Compara el plan con Git y corrige las marcas |
| `/review [PATH]` | Pide a un subagente con un contexto limpio que revise el trabajo |

## Establecer un objetivo

Con un objetivo, el agente continúa sin tus mensajes. Después de cada turno, un modelo comprueba el resultado. El trabajo termina cuando el objetivo se cumple, cuando algo lo bloquea o cuando se alcanza el límite de turnos.

| Comando | Resultado |
|---|---|
| `/goal TEXT` | Establece un objetivo sin plan |
| `/goal status` | Muestra el estado |
| `/goal pause`, `/goal resume` | Detiene el trabajo y lo continúa |
| `/goal clear` | Elimina el objetivo |
| `/goal add TEXT`, `/goal remove N` | Añade o elimina una condición del objetivo |
| `/goal subgoals` | Muestra las condiciones |

`goals.max_turns` define el límite: 20 turnos por defecto, 255 como máximo. Mientras trabajan los subagentes en segundo plano, el objetivo espera y no gasta turnos.

## Revisión automática

Cuando un plan parece terminado, la revisión empieza por sí sola. Responde `APPROVE` o `REQUEST_CHANGES`. El agente recibe los problemas críticos e importantes y los corrige. Después de tres rechazos, el objetivo se pone en pausa. `/goal resume` da tres intentos más.

## Qué no puede hacer el agente durante un plan

Durante `/plan` y `/sync` las herramientas de archivos están bloqueadas. Durante `/plan`, el kernel de Linux (Landlock) también impide los comandos de la terminal que crean, modifican, renombran o borran archivos. Por eso las compilaciones y `cargo test` no funcionan ahí.

Landlock necesita Linux 6.2 o posterior. Con un kernel más antiguo, y con una terminal en Docker, por SSH o en la nube, Hermes rechaza esos comandos.

La protección **no** cubre:

- los permisos y las fechas de los archivos;
- la red;
- los sockets Unix, por ejemplo `docker.sock`;
- las herramientas de los servidores MCP;
- los subagentes en segundo plano que empezaron antes del plan.

Durante `/sync` y `/review`, los comandos de la terminal pueden escribir archivos. Solo lo prohíbe la instrucción que recibe el modelo.

## Detenerse antes de agotar la cuota

Con una suscripción de Claude o Codex, Hermes vigila la cuota de 5 horas y se detiene a tiempo para que no se pierda ningún paso.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Ajuste | Cuando queda este porcentaje |
|---|---|
| `warn_at` | No se inicia ningún subagente nuevo |
| `stop_at` | El trabajo se detiene y el estado se guarda |

El valor `0` desactiva ese límite. Al llegar a `stop_at` ocurre esto:

1. Hermes detiene todos los subagentes y escribe el estado en el archivo de plan del chat.
2. El agente termina sus notas en ese archivo. No puede hacer nada más.
3. Hermes muestra la ruta del archivo en la terminal y en Telegram.
4. El objetivo queda en pausa hasta que lo continúes. La restricción termina cuando se renueva la cuota.

El archivo de plan es el último archivo `.md` que el chat cambió en `docs/tasks` o `docs/plans`. Si no hay ninguno, Hermes usa `<home>/plans/<chat>.md`.

---

[Contenido](README.md) · Siguiente: [Subagentes](subagents.md)
