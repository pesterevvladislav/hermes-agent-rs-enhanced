# Comandos

Esta página enumera los comandos del programa y los comandos del chat. `hermes-rs --help` y `/help` muestran la misma información para tu versión.

## Comandos del programa

Escríbelos después de `hermes-rs`.

### Chat y tareas

| Comando | Función |
|---|---|
| sin comando | Abre el chat |
| `chat -q "TEXT"` | Ejecuta una sola solicitud y termina |
| `send` | Envía un mensaje a Telegram |
| `cron` | Ejecuta tareas programadas: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Enumera, exporta, renombra y borra los chats guardados |

### Configuración inicial

| Comando | Función |
|---|---|
| `setup` | Inicia el asistente de configuración |
| `auth` | Inicia y cierra sesión: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Muestra los modelos con el tipo de acceso y el precio |
| `config` | Muestra, comprueba y cambia los ajustes |
| `profile` | Enumera, crea y cambia perfiles |
| `memory` | Conecta un servicio de memoria: `setup`, `status`, `off` |

### Herramientas y extensiones

| Comando | Función |
|---|---|
| `tools` | Activa y desactiva herramientas |
| `skills` | Busca, instala y comprueba habilidades |
| `plugins` | Instala y actualiza plugins |
| `mcp` | Gestiona los servidores MCP |

### Servidores

| Comando | Función |
|---|---|
| `gateway` | Inicia, detiene y reinicia el bot de los servicios de mensajería |
| `serve` | Inicia la API HTTP con la pasarela y las tareas programadas |
| `acp` | Conecta un editor |
| `cloud` | Ejecuta agentes en la nube |

### Mantenimiento

| Comando | Función |
|---|---|
| `doctor` | Encuentra problemas en la configuración |
| `status` | Muestra el estado |
| `logs` | Muestra el registro, `-f` lo sigue en vivo |
| `backup`, `import` | Guarda la configuración y la restaura |
| `update`, `version`, `uninstall` | Actualiza el programa, muestra la versión, elimina el programa |
| `completion` | Imprime el script de autocompletado para tu shell |

### Opciones comunes

| Opción | Función |
|---|---|
| `-c`, `--continue` | Abre el chat más reciente |
| `--resume ID` | Abre un chat por su ID |
| `-m MODEL` | Selecciona el modelo |
| `-p NAME` | Selecciona el perfil |
| `-v` | Muestra más detalles |
| `--fullscreen` | Usa el modo de pantalla completa |

## Comandos del chat

Escribe `/` para ver la lista. Enter ejecuta el comando marcado.

### Chat e historial

| Comando | Función |
|---|---|
| `/new`, `/clear` | Empieza un chat nuevo. En Telegram, `/clear` vacía el chat actual, igual que `/reset` |
| `/reset` | Vacía el chat actual |
| `/retry` | Envía otra vez el último mensaje |
| `/undo`, `/redo`, `/rewind` | Retrocede y avanza en los mensajes |
| `/resume [ID]`, `/sessions` | Abre un chat guardado |
| `/save`, `/load`, `/export [PATH]` | Guarda, carga y exporta el chat |
| `/title`, `/history`, `/copy [N]` | Título, mensajes, copia de una respuesta |

### Control del trabajo

| Comando | Función |
|---|---|
| `/stop [ID]` | Detiene el trabajo o un subagente |
| `/steer [ID] TEXT` | Corrige al agente o a un subagente durante el trabajo |
| `/queue TEXT` | Envía el texto después del turno actual |
| `/background TEXT` | Inicia una tarea en segundo plano |
| `/agents` | Muestra los subagentes |
| `/restart` | Reinicia el programa con el mismo chat |

### Planes, objetivos y honor

| Comando | Función |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Trabaja con un [plan](plans-and-goals.md) |
| `/goal` | Trabaja con un [objetivo](plans-and-goals.md#establecer-un-objetivo) |
| `/honor`, `/score`, `/study` | Muestra y cambia la [puntuación y las lecciones](honor.md). `/score` es lo mismo que `/honor` |

### Archivos e imágenes

| Comando | Función |
|---|---|
| `/cd [PATH]` | Muestra o cambia la carpeta de trabajo |
| `/diff` | Muestra los cambios en Git |
| `/rollback [N]` | Restaura los archivos de los últimos turnos |
| `/paste`, `/image PATH` | Adjunta una imagen |
| `/init [NOTES]` | Escribe `AGENTS.md` |

### Modelo y contexto

| Comando | Función |
|---|---|
| `/model [NAME]` | Muestra o cambia el modelo |
| `/reasoning` | Oculta o muestra el razonamiento |
| `/usage` | Muestra los tokens, el gasto y la cuota |
| `/context`, `/compress` | Muestra el contexto o lo comprime |
| `/memory` | Muestra la memoria del agente |
| `/personality` | Muestra o cambia la personalidad |

### Ajustes y herramientas

| Comando | Función |
|---|---|
| `/config` | Muestra o cambia los ajustes |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Muestra lo que está conectado |
| `/reload_mcp` | Lee de nuevo los servidores MCP de la configuración |
| `/verbose` | Oculta o muestra las líneas de herramientas |
| `/yolo` | Desactiva o activa las preguntas sobre comandos peligrosos |
| `/policy` | Gestiona las políticas. Necesita `HERMES_POLICY_ADMIN_TOKEN`. |
| `/status`, `/help`, `/quit` | Estado, ayuda, salida |

---

[Contenido](README.md) · Siguiente: [Integraciones](integrations.md)
