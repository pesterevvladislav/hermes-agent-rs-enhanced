# Sesiones e historial

Esta página explica cómo continuar un chat antiguo, guardarlo como archivo, deshacer cambios y mantener rápido un chat largo.

## Continuar un chat

Hermes guarda el chat después de cada paso. Si un turno falla o lo detienes, los pasos terminados se conservan.

| Comando | Resultado |
|---|---|
| `hermes-rs -c` | Abre el chat más reciente |
| `hermes-rs --resume ID` | Abre un chat por su ID o por el comienzo del ID |
| `/resume`, `/sessions` | Muestra los chats guardados |
| `/resume ID` | Abre uno de ellos |

El agente también puede buscar en el texto de los chats antiguos con la herramienta `session_search`.

## Gestionar el chat actual

| Comando | Resultado |
|---|---|
| `/new` | Empieza un chat nuevo |
| `/reset` | Vacía el chat actual |
| `/retry` | Envía otra vez el último mensaje |
| `/title [NAME]` | Muestra o cambia el título |
| `/history` | Muestra los mensajes |
| `/copy [N]` | Copia una respuesta |
| `/save`, `/load` | Guarda el chat o carga uno guardado |

`/load` recupera un objetivo activo en estado de pausa.

## Deshacer mensajes y cambios en archivos

| Comando | Resultado |
|---|---|
| `/undo` | Elimina el último intercambio |
| `/redo` | Lo recupera |
| `/rewind` | Vuelve a un mensaje que elijas |
| `/rollback [N]` | Restaura los archivos que cambiaron los últimos turnos |
| `/diff [staged\|all] [--stat] [PATH]` | Muestra los cambios en Git |

`/rollback` solo conoce los cambios de las herramientas `write_file` y `patch`. No puede deshacer lo que hizo un comando de la terminal.

## Exportar un chat

`/export [PATH]` escribe el chat en Markdown: texto, razonamiento, llamadas a herramientas y resultados. El archivo predeterminado es `<home>/exports/<session_id>.md`.

Lee el archivo antes de compartirlo. Puede contener contraseñas y datos privados.

## Mantener rápido un chat largo

`/context` muestra lo llena que está la ventana de contexto. Hermes comprime el chat cuando una solicitud alcanza 100&nbsp;000 tokens o la mitad de la ventana del modelo, lo que sea menor. Un segundo modelo escribe un resumen de los mensajes antiguos. Si eso falla, el historial no cambia.

| Ajuste en `config.yaml` | Resultado |
|---|---|
| `session.compression_threshold_tokens: 60000` | Comprime antes |
| `session.compression_threshold_tokens: 0` | Usa solo el límite de la mitad de la ventana |
| `session.compression_enabled: false` | Desactiva la compresión automática |

`/compress` comprime el chat de inmediato.

También puedes usar el proxy billion-context. Si `config.yaml` contiene la dirección `http://127.0.0.1:8787/bili/`, el proxy se encarga de la compresión. El script de inicio arranca `bili` si no está en marcha. El proxy sigue en marcha después de cerrar Hermes.

## Dar instrucciones permanentes al agente

Hermes lee las reglas del proyecto en `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` y `.cursorrules`. `/init` crea o actualiza `AGENTS.md`.

`/memory` muestra lo que el agente recuerda entre un chat y otro. `hermes-rs memory setup` conecta un servicio de memoria externo.

## Dónde están los archivos

| Archivo | Contenido |
|---|---|
| `<home>/sessions/<session_id>.json` | El chat |
| `<home>/exports/` | Chats exportados |
| `<home>/images/` | Imágenes adjuntas |
| `<home>/logs/hermes.log` | El registro |

**El registro lo guarda todo tal cual**: mensajes, respuestas, comandos y su salida. Una contraseña dentro de un comando se ve ahí. Solo el propietario del archivo puede leerlo. Nunca adjuntes el registro completo a un issue público.

`logging.max_size_mb` define el tamaño del archivo de registro (por defecto, 5), `logging.backup_count` define el número de copias antiguas (por defecto, 3).

---

[Contenido](README.md) · Siguiente: [Planes y objetivos](plans-and-goals.md)
