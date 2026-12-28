# Telegram: scripts y reinicios

Esta página es para la persona que mantiene el bot. Explica cómo enviar mensajes desde un script, vincular un tema a un chat de la terminal y reiniciar el bot sin perder trabajo.

## Enviar un mensaje desde un script

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` crea un tema en un chat privado e imprime su dirección, también con `-q`, que oculta el mensaje de éxito. Para esto el bot necesita Threaded Mode. El comando también lee el texto de stdin.

El agente no necesita este comando. Envía mensajes con su herramienta `send_message`.

El texto es Markdown. `platforms.telegram.parse_markdown: false` envía texto sin formato. Este ajuste se aplica también a las respuestas del bot.

## De dónde sale el token

Hermes busca el token en este orden:

1. `TELEGRAM_BOT_TOKEN` en el entorno;
2. `TELEGRAM_BOT_TOKEN` en `<home>/.env`;
3. `platforms.telegram.token` en `config.yaml`.

`platforms.telegram.base_url: http://HOST:PORT` envía las solicitudes a tu propio servidor de la Bot API.

## Continuar un chat de la terminal en Telegram

Cuando un chat de la terminal escribe en un tema, ese tema pasa a ser el tema del chat.

- Tu mensaje en el tema llega a la terminal abierta como entrada e interrumpe el turno actual.
- Una respuesta a un mensaje de un subagente llega a ese subagente.
- Si la terminal está cerrada, el bot ejecuta el turno en la carpeta del chat y responde en el tema.
- Un texto de Telegram nunca aprueba un comando peligroso de la terminal.

| Ajuste en `platforms.telegram` | Resultado |
|---|---|
| `autostart: false` | La terminal no inicia el bot |
| `report_turns: true` | La respuesta de cada turno de la terminal llega también al tema |

El agente lee su tema con la herramienta `read_topic`.

## Reiniciar el bot sin perder trabajo

```bash
hermes-rs gateway restart --detach
```

Un proceso aparte espera a que terminen todos los turnos, los subagentes, las tareas en segundo plano y las tareas programadas. La espera no tiene límite de tiempo, y el bot sigue respondiendo. Después, el bot nuevo se inicia con los mismos argumentos, la misma carpeta y el mismo entorno.

Hermes vigila el bot nuevo durante 15 segundos. Si no arranca, el programa anterior se inicia de nuevo desde `<home>/backup/hermes-gateway-prev`. El registro es `<home>/logs/gateway-restart.log`.

Para iniciar otra compilación, añade `--binary PATH`.

`gateway restart` sin `--detach` detiene el trabajo de inmediato e inicia el bot en esta terminal. Los subagentes en ejecución se pierden.

## Qué se conserva después de un reinicio

- Los chats y sus ajustes se conservan en `<home>/gateway/sessions`.
- Un turno que el reinicio cortó continúa si la última actividad de su chat fue hace menos de 1 hora.
- El modo `/yolo` queda desactivado después de un reinicio.
- `gateway restart` responde a los mensajes que llegaron durante el reinicio. `gateway start` no responde a los mensajes que llegaron mientras el bot estaba apagado.

## Si Telegram limita las solicitudes

Cuando Telegram responde con el error 429, `send` imprime el tiempo de espera, espera y lo intenta de nuevo. Espera 3 veces como máximo. Si Telegram pide más de 300 segundos, el comando falla de inmediato.

`hermes-rs -v send …` muestra cada solicitud sin el texto y sin el token. Para el bot, define `RUST_LOG=hermes_gateway=debug`.

Si la terminal inició el bot, el registro del bot es `<home>/logs/gateway-autostart.log`.

---

[Contenido](README.md) · Siguiente: [Permisos y riesgos](permissions.md)
