# Modelos e inicio de sesión

Esta página explica cómo conectar un modelo: con una suscripción, con una clave de API o en tu propio equipo.

## Iniciar sesión con una suscripción

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic abre una página de inicio de sesión en el navegador. Codex muestra un código que introduces en su sitio web. Hermes guarda sus propios datos de inicio de sesión y renueva los tokens.

`auth status` muestra de dónde viene el inicio de sesión y cuándo caduca. `auth logout` cierra la sesión.

## Usar una clave de API

Escribe la clave en `<home>/.env`:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` importa una clave de OpenRouter.

Si el mismo ajuste está en varios sitios, se aplica este orden:

1. una variable del proceso;
2. el archivo `.env`;
3. `config.yaml`.

El registro indica cuándo un valor sustituye a otro.

## Elegir un modelo

| Comando | Resultado |
|---|---|
| `/model` | Muestra los modelos que puedes usar |
| `/model gpt-4o` | Comprueba el modelo y cambia a él |
| `hermes-rs model` | Muestra la misma lista fuera del chat |
| `hermes-rs -m MODEL` | Inicia el chat con este modelo |

La lista llega en vivo de Anthropic, Codex y OpenAI. Una etiqueta indica cómo pagas: `[Claude plan]` o `[Codex plan]` con una suscripción, `[Paid $in/$out]` con una clave. El precio está en dólares estadounidenses por 1 millón de tokens.

## Ver el consumo y la cuota

`/usage` muestra los tokens, el gasto de la sesión y la parte de la última solicitud que vino de la caché. Con Anthropic, Codex y OpenRouter muestra también el consumo de la cuenta.

Con una suscripción de Claude o Codex, la línea de estado muestra cuánto queda:

```text
5 horas ▰▰▰▰▰▰▰▱▱▱ queda 70 %, se renueva en 2h 35m │ semana ▰▰▱▱▱▱▱▱▱▱ queda 25 %, se renueva en 8h 35m
```

El color cambia por debajo del 50 %, del 25 % y del 5 %. El signo `~` marca datos antiguos. Una raya significa que el proveedor no envió datos. En una ventana estrecha solo quedan los porcentajes.

Hermes puede detener el trabajo antes de que se agote la cuota. Consulta [Planes y objetivos](plans-and-goals.md#detenerse-antes-de-agotar-la-cuota).

## Usar un modelo local con Ollama

Inicia [Ollama](https://ollama.com) y selecciona un modelo que tengas instalado: `/model ollama:qwen:latest`. No hace falta ninguna clave.

Para conservar la elección, escríbela en `config.yaml`:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Ajuste | Dónde busca Hermes, en este orden |
|---|---|
| Dirección | `llm_providers.ollama.base_url`, después `OLLAMA_HOST`, después `http://127.0.0.1:11434` |
| Tamaño del contexto | `llm_providers.ollama.num_ctx`, después `num_ctx` del modelo, después la ventana del modelo hasta 65&nbsp;536 tokens |

Un contexto más grande necesita más memoria.

## Si falla una solicitud

Hermes repite la solicitud si se corta el flujo de datos, si el servidor da un error temporal o si se alcanza un límite de frecuencia. Si el modelo devolvió solo el razonamiento, Hermes le pide que termine la respuesta. El registro `<home>/logs/hermes.log` muestra el modelo y el ID de solicitud de cada error.

---

[Contenido](README.md) · Siguiente: [Terminal](terminal.md)
