# Subagentes

Un subagente es un agente independiente que hace una parte del trabajo. Esta página explica cómo iniciar subagentes, seguirlos y corregirlos.

## Iniciar un subagente

Pídelo con tus propias palabras, por ejemplo: “Revisa los tres módulos en paralelo con subagentes”. El agente usa la herramienta `delegate_task`. Puede iniciar una tarea o varias a la vez.

Para iniciar tú una tarea en segundo plano, usa `/background TEXT`.

Cada subagente puede tener su propio rol, modelo y perfil. Con un perfil, recibe el `SOUL.md` de ese perfil. Nunca recibe el `SOUL.md` del agente principal. Un subagente no puede iniciar sus propios subagentes.

## Trabajar en segundo plano

En segundo plano, el agente principal no espera. Cuando un subagente termina, el chat empieza un turno nuevo con su resultado. Si el chat está ocupado, el resultado espera.

Las tareas programadas, la API y `chat -q` no tienen un turno posterior. Ahí la llamada espera el resultado.

## Seguir a los subagentes

Ctrl+T abre la lista. Enter abre la ventana de un subagente con su tarea, su razonamiento, sus llamadas a herramientas y sus respuestas.

| Tecla en la ventana | Resultado |
|---|---|
| Flechas, PageUp, PageDown, rueda del ratón | Desplazarse |
| Tab | Siguiente subagente |
| `e` | Corregir la tarea |
| `x` | Detener el subagente |

`/agents` muestra la lista con ordenación, filtros, historial y una línea de tiempo. Las listas muestran solo los subagentes del chat abierto. Si sales del chat, sus subagentes continúan, y los ves de nuevo cuando vuelves.

## Corregir o detener

| Comando | Resultado |
|---|---|
| `/steer ID TEXT` | Envía una corrección a un subagente |
| `/stop ID` | Detiene un subagente |
| `/stop` | Detiene el turno actual y todos los subagentes en segundo plano |

Ctrl+C detiene solo el turno actual. Los subagentes en segundo plano continúan.

## Establecer límites

Por defecto no hay límites. Puedes definirlos en `config.yaml`:

| Ajuste | Límite |
|---|---|
| `delegation.max_iterations` | Número de pasos |
| `delegation.child_timeout_seconds` | Tiempo sin actividad |

## Permisos de un subagente

Un subagente no puede preguntarte por un comando peligroso. Ese comando se ejecuta solo si lo cubre una regla “Always Allow”. Consulta [Permisos y riesgos](permissions.md).

## Dónde están los resultados

Hermes guarda los pasos en `<home>/subagents/<id>.jsonl`. Solo el propietario puede leer este archivo. Después de reiniciar el programa, el agente puede leer un informe terminado con la herramienta `subagents`.

---

[Contenido](README.md) · Siguiente: [Bot de Telegram](telegram.md)
