# Honor y lecciones

El honor (`Honor` en la pantalla) es una puntuación que das al agente. Una puntuación baja limita al agente, y cada error grave se convierte en una lección escrita. El honor está desactivado por defecto.

## Activar el honor

Usa `/honor on` en el chat o actívalo en `config.yaml`:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Modo | Resultado |
|---|---|
| `observe` | Hermes solo cuenta los puntos y guarda las lecciones |
| `enforce` | Una puntuación baja también limita al agente. Este es el modo predeterminado. |

## Leer la puntuación

La puntuación va de −25 a +25. Una estrella equivale a 5 puntos. La línea sobre el campo de entrada la muestra:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` es la puntuación de esta sesión. Una sesión nueva empieza en 0. `H` es la puntuación a largo plazo: la mediana de tres medianas, la del proyecto, la del agente y la del nivel de razonamiento.

## Cómo cambia la puntuación

Solo tú das honor. El agente no puede ganarlo con sus propias comprobaciones.

| Suceso | Puntos |
|---|---|
| Envías `/honor +N` (N de 1 a 25) | +N |
| Tu comprobación `! COMMAND` fallaba antes y pasa después de una edición que no cambió ninguna prueba | +2 |
| Envías `/honor -N` (N de 1 a 25) | −N |
| Una edición del agente rompió una comprobación que antes pasaba | −5 |
| Prohíbes lo que hizo el agente (“no vuelvas a hacer eso nunca”) | −5 |
| El agente repite la misma llamada fallida sin ningún cambio | −1 |

Para anular un `/honor -10` equivocado, envía `/honor +10`.

## Qué provoca una puntuación baja

Estos niveles funcionan solo en el modo `enforce`:

| Puntuación | Resultado |
|---|---|
| −5 | El agente ve los motivos |
| −10 | El agente debe escribir las lecciones |
| −15 | Las herramientas de archivos se bloquean hasta que la lección esté escrita |
| −20 | Las herramientas de archivos siguen bloqueadas hasta que, además, subas la puntuación por encima de −15 |
| −25 | El turno se detiene y el objetivo queda en pausa hasta `/goal resume` |

La terminal sigue disponible, así que el agente todavía puede buscar la causa. El honor nunca cambia las aprobaciones ni las reglas de protección.

## Lecciones

Después de una penalización de 3 puntos o más, el agente escribe una lección con las partes `What:`, `Why:` y `Right:`. La línea `Match:` es opcional. Hermes comprueba el archivo y muestra la lección antes de una llamada parecida.

| Comando | Resultado |
|---|---|
| `/honor` | Muestra las puntuaciones y los motivos |
| `/honor on`, `/honor off` | Activa o desactiva el honor y guarda el ajuste |
| `/study` | Muestra las lecciones |
| `/study quiz` | Hace al agente una pregunta sobre una lección |

En Telegram solo un administrador puede cambiar el honor. Si no hay ningún administrador definido, puede hacerlo cualquier usuario de `allowed_users`. En Telegram, `on` y `off` surten efecto solo después de reiniciar el bot.

## Dónde están los datos

- Lecciones: la carpeta `honor.lessons_dir`, por defecto `<home>/lessons`.
- Puntuaciones: `<home>/honor.db`.
- Diarios: `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` y `honor-session.jsonl` en `/var/log/hermes-rs`. Crea esta carpeta y da a tu usuario permiso para escribir en ella. Sin la carpeta, las líneas esperan en la base de datos.

El agente se ejecuta con tu usuario. El honor ayuda contra los errores, no contra un programa que se oculta a propósito.

---

[Contenido](README.md) · Siguiente: [Comandos](commands.md)
