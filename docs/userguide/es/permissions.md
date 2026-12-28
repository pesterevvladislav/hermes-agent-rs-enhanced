# Permisos y riesgos

Hermes ejecuta comandos en tu equipo. Esta página explica cuándo te pregunta antes, qué permite cada botón y qué riesgos quedan.

## Cuándo pregunta Hermes

Antes de un comando peligroso, Hermes muestra el comando y el motivo. En Telegram la pregunta espera 5 minutos; después, el comando se rechaza. `approval.timeout` define este tiempo en segundos. En la terminal la pregunta no tiene límite de tiempo.

Los subagentes, las tareas programadas, `chat -q` y la API no pueden preguntar. En esos casos, un comando peligroso se ejecuta solo si lo cubre una regla “Always Allow”.

> **Esto no es un sandbox.** Hermes compara el comando con una lista de patrones. Un comando que no coincide con ningún patrón se ejecuta sin que Hermes te pregunte. Para aislar al agente, ejecútalo en un contenedor o con un usuario aparte.

## Qué permite cada opción

| Opción | Qué permite | Cuánto dura |
|---|---|---|
| Allow Session | Exactamente este comando | En Telegram, hasta `/new`; en la terminal, hasta que cierres el programa |
| Always Allow | Todos los comandos con el mismo comienzo en esta carpeta | Para siempre, también después de un reinicio |
| `/yolo` | Todos los comandos sin preguntas, excepto los prohibidos | En Telegram, hasta `/new` o un reinicio; en la terminal, hasta que cierres el programa |

## Cómo funciona Always Allow

La regla es la carpeta más el comienzo del comando. La tarjeta muestra lo que Hermes va a recordar, por ejemplo `Always Allow: rm in /home/user/work/x`.

| Tu comando | Hermes recuerda |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- La regla vale solo en esta carpeta, no en sus subcarpetas.
- Hermes compara palabras completas: `rm` permite `rm x`, pero no `rmdir x`.
- Si una línea tiene varios comandos, cada uno necesita una regla.
- Si una línea tiene una redirección (`>`) o una sustitución (`$(…)`), Hermes pregunta siempre.
- Un script de `execute_code` no puede recibir una regla permanente.
- Los subagentes, las tareas programadas, `chat -q` y la API usan las mismas reglas.

## Retirar una regla

Las reglas están en `<home>/approval_allow.yaml`. Borra la línea de la regla.

`approval.allow_permanent: false` quita el botón “Always Allow”. Las reglas del archivo siguen vigentes.

## Prohibir un comando

Añade un patrón a `approval.deny` en `config.yaml`. `*` equivale a cualquier texto, `?` equivale a un solo carácter:

```yaml
approval:
  deny:
    - "git push --force*"
```

Estas reglas y las prohibiciones integradas prevalecen sobre “Always Allow” y `/yolo`.

## Riesgos conocidos

1. **“Always Allow” en un comando que ejecuta otros comandos tiene un alcance muy amplio.** `bash -c '…'` guarda `bash`, `sudo -n …` guarda `sudo`, `env A=1 …` guarda `env`, `timeout 60 …` guarda `timeout 60`. A partir de ahí, todo comando con ese comienzo se ejecuta en la carpeta sin que Hermes te pregunte. Lee la tarjeta antes de pulsar el botón.
2. **Sin `admin_users`, cualquier usuario permitido del bot puede llevarlo a cualquier carpeta.** `/cd PATH` cambia la carpeta de todos los chats. Define `admin_users` si más de una persona usa el bot.
3. **El registro contiene contraseñas.** `<home>/logs/hermes.log` guarda los comandos y su salida tal cual.
4. **Las líneas `MEDIA:/path` de Python Hermes no funcionan.** Una línea así se queda como texto. El agente envía archivos con `send_message`.

Si el control de habilidades rechaza una habilidad, Hermes escribe el rechazo en `<home>/failed-guards` y oculta los secretos que contiene. `HERMES_REFUSAL_DIR` define otra carpeta.

---

[Contenido](README.md) · Siguiente: [Honor y lecciones](honor.md)
