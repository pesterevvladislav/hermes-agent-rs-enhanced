# Bot de Telegram

Esta página explica cómo conectar tu propio bot, elegir quién puede usarlo y dar tareas desde el teléfono.

## Configurar el bot

1. Crea un bot en [@BotFather](https://t.me/BotFather) y copia su token.
2. Guarda el token: `hermes-rs auth login telegram`.
3. Añade tu ID numérico de Telegram a `<home>/config.yaml`:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Inicia el bot:

```bash
hermes-rs gateway start
```

Para usar el bot con otro modelo, ejecuta `hermes-rs gateway -m MODEL start`.

`home_channel` es tu chat. El agente escribe ahí cuando le pides un mensaje en Telegram. La variable `TELEGRAM_HOME_CHANNEL` hace lo mismo.

## Elegir quién puede usar el bot

El bot responde solo a los usuarios de `allowed_users` y `admin_users`. Esta regla se aplica en los chats privados, en los grupos y en los botones de aprobación. El bot descarta los mensajes de otras personas y escribe el motivo en el registro.

**Define `admin_users` si más de una persona usa el bot.** Sin este ajuste, cualquier usuario permitido puede cambiar la carpeta de trabajo de todos los chats.

Con `platforms.telegram.unauthorized_dm_behavior: pair`, una persona desconocida recibe instrucciones para pedir acceso. El bot no avisa al administrador. Un administrador admite a la persona con `/approve ID` o la rechaza con `/deny ID`. Esta aprobación vale hasta que el bot se reinicia. Para dar acceso permanente, añade el ID a `allowed_users`.

## Trabajar con temas

Cada tema es un chat aparte con su propio historial. Puedes llevar varias tareas en paralelo.

Para activar los temas en un chat privado, abre la Mini App de BotFather: My bots → tu bot → Bot Settings → Threads Settings → Threaded Mode.

- Un mensaje normal fuera de un tema abre un tema nuevo. La primera línea se convierte en su nombre.
- `/new [NAME]` abre un tema nuevo con una sesión nueva.
- `/reset` y `/clear` vacían la sesión en el mismo tema.
- En un grupo, un tema tiene una sola sesión para todos sus miembros. Fuera de un tema, cada persona tiene una sesión aparte.
- Un hilo de respuestas en un grupo corriente no es un tema.

## Seguir el trabajo

Mientras el agente trabaja, el bot muestra su razonamiento, sus llamadas a herramientas y su texto en un solo mensaje, y lo va actualizando. Después de 3 minutos escribe también lo que hace en ese momento, por ejemplo `⏳ Working — 3 min — running terminal`.

La respuesta final llega como un mensaje nuevo, así que tu teléfono muestra una notificación. Una respuesta larga llega en partes de hasta 4096 caracteres. Los enlaces, las listas y el código conservan su formato.

`/reasoning` oculta o muestra el razonamiento en este chat.

## Escribir mientras el agente trabaja

| Lo que envías | Resultado |
|---|---|
| Un mensaje normal | Detiene el turno actual y empieza el siguiente. El texto escrito hasta entonces se conserva. |
| `/queue TEXT` | Espera a que termine el turno |
| `/steer TEXT` | Corrige al agente después de su próxima llamada a una herramienta |
| `/btw TEXT` | Hace una pregunta aparte, sin el contexto del chat |
| `/stop` | Detiene el turno y los subagentes en segundo plano, vacía la cola |
| `/status`, `/usage`, `/help` | Responde de inmediato |

Un mensaje normal no detiene los subagentes en segundo plano.

## Comandos en el chat

La mayoría de los comandos de la terminal también funcionan en Telegram, por ejemplo los planes, los objetivos y `/undo`. `/help` los muestra todos. **Se ejecutan en el equipo del bot**, por eso algunos actúan de otra manera:

| Comando | En Telegram |
|---|---|
| `/copy [N]` | Envía la respuesta como bloque de código. Un toque la copia. |
| `/paste`, `/image PATH` | Toma la imagen del equipo del bot |
| `/cd PATH` | Cambia la carpeta de todos los chats. Con `admin_users`, solo puede hacerlo un administrador. |
| `/export NAME` | Escribe el archivo en `<home>/exports` y lo envía al chat. Con `admin_users`, solo puede hacerlo un administrador. |
| `/diff`, `/config` | Envía un archivo si la salida es larga |
| `/config set` | Rechazado. Usa `/model`, `/personality` o el archivo de configuración. |
| `/init [NOTES]` | Pone una tarea en la cola: el agente escribe `AGENTS.md` |

También puedes enviar una foto al bot. Un modelo que puede ver la recibe como imagen.

## Aprobar comandos peligrosos

El bot muestra una tarjeta con el comando, el motivo y los botones. Si nadie responde en 5 minutos, el comando no se ejecuta. [Permisos y riesgos](permissions.md) explica cada botón.

---

[Contenido](README.md) · Siguiente: [Telegram: scripts y reinicios](telegram-operations.md)
