# Terminal

Esta página explica cómo trabajar en el chat de la terminal: escribir un mensaje, adjuntar archivos, leer la pantalla y corregir al agente mientras trabaja.

## Buscar un archivo con @

Escribe `@` y una parte de la ruta. Hermes busca en segundo plano en todo el árbol de carpetas y muestra las coincidencias al instante.

La búsqueda omite los archivos de `.gitignore`. Define `display.respect_gitignore: false` para verlos también. Para encontrar un archivo oculto, empieza con un punto, por ejemplo `@.gitignore`.

## Adjuntar una imagen

| Acción | Resultado |
|---|---|
| Ctrl+V o `/paste` | Adjunta la imagen del portapapeles |
| `/image PATH` | Adjunta un archivo de imagen |
| Arrastrar una imagen a la ventana | Adjunta esa imagen |

Hermes acepta PNG, JPEG, GIF y WebP. Reduce las imágenes grandes y guarda una copia en `<home>/images`.

La imagen aparece en el campo de entrada como `[Image #1]`. Una sola pulsación de Backspace borra la marca completa, y la imagen no se envía. Un texto largo pegado funciona igual.

Si el modelo no puede ver imágenes, Hermes usa la herramienta `vision_analyze`. Sin esta herramienta, tu mensaje se queda en el campo de entrada y Hermes te explica el motivo.

## Seguir el trabajo

El razonamiento, el texto y las llamadas a herramientas aparecen en el orden en que ocurren. Cada llamada a una herramienta ocupa una línea:

```text
💻 $ cargo test  12.4s
```

Una llamada fallida empieza con una `✗` roja y termina con el motivo, por ejemplo `[exit 1]`. La respuesta final aparece bajo el encabezado `☤ Hermes`.

| Para hacer esto | Usa |
|---|---|
| Abrir la salida de la última llamada | Enter con el campo de entrada vacío durante el trabajo |
| Ocultar o mostrar el razonamiento | `/reasoning` |
| Ocultar el razonamiento desde el principio | `display.show_reasoning: false` |
| Ocultar o mostrar las líneas de herramientas | `/verbose` |
| Sustituir los emojis por puntos | `display.tool_icons: false` |
| Usar el modo de pantalla completa | `hermes-rs --fullscreen` |

## Leer la línea de estado

La línea bajo el campo de entrada muestra el modelo, el tamaño del contexto y estos signos:

| Signo | Significado |
|---|---|
| `◎` | Parte del prompt que vino de la caché |
| `●` o `○ cold` | La caché de prompts está activa (con los minutos que le quedan) o ha caducado |
| `◷` | Tiempo medio por solicitud |
| `↑` | Velocidad |
| `⏲` | Duración del último turno |
| `✓` | Tiempo desde la última respuesta |

La línea también muestra la antigüedad del chat, la carpeta y la rama de Git. Una ventana estrecha muestra menos elementos.

## Escribir mientras el agente trabaja

Un mensaje que envías durante el trabajo entra en una cola.

| Tecla | Resultado |
|---|---|
| Enter | Pone el mensaje al final de la cola. El turno actual continúa. |
| ↑ con el campo de entrada vacío | Abre un mensaje de la cola para editarlo. Enter lo devuelve al principio. |
| Ctrl+X y luego Ctrl+S | Envía la cola ahora. Si hay un mensaje normal en espera, el turno actual se detiene. |
| Ctrl+Enter | Hace lo mismo en una terminal con el protocolo de teclado de kitty |
| Ctrl+X sobre un mensaje de la cola | Lo borra. Si pulsas Ctrl+S justo después, el texto borrado se envía primero. |
| Esc después de Ctrl+X | Cancela la espera de la segunda tecla |

Hermes une los mensajes normales en una sola solicitud, hasta la primera línea con `/command` o `!`. Los comandos se ejecutan de uno en uno.

El encabezado de la cola muestra qué teclas funcionan en tu terminal. Si Ctrl+Enter actúa como Enter, usa Ctrl+X y luego Ctrl+S. En WezTerm, define `enable_kitty_keyboard = true` en `wezterm.lua`.

Para corregir al agente sin detenerlo, escribe `/steer TEXT`. El agente lee el texto después de su próxima llamada a una herramienta.

## Detener el trabajo

| Comando | Qué se detiene |
|---|---|
| Ctrl+C | El turno actual. Los subagentes en segundo plano continúan. |
| `/stop` | El turno actual y todos los subagentes en segundo plano |

Hermes termina la solicitud al modelo y pide al comando en ejecución que se detenga. Después de 2 segundos lo termina por la fuerza. La parte de la respuesta que ya estaba lista se queda en el chat.

## Reiniciar el programa

`/restart` vuelve a iniciar Hermes en la misma terminal y abre el mismo chat. Úsalo después de una nueva compilación. El modelo, el objetivo, la cola y los subagentes en segundo plano continúan.

- Durante un turno, `/restart` detiene primero el turno. El agente recibe un aviso para que compruebe la llamada que quedó cortada.
- Un comando en segundo plano de la herramienta `terminal` sigue activo. Un proceso cuya salida lee Hermes se detiene, y el agente recibe un aviso.
- Las líneas de la cola que empiezan con `/` o `!` solo se muestran, no se ejecutan.
- Si falta el archivo del programa, Hermes rechaza el reinicio y no se detiene nada.

---

[Contenido](README.md) · Siguiente: [Sesiones e historial](sessions.md)
