# Guía de usuario de Hermes Agent

Hermes es un agente de IA escrito en Rust. Lee y modifica archivos, ejecuta comandos, busca en la web y maneja un navegador. Tú le das una tarea en la terminal, en Telegram o a través de una API HTTP.

¿Es tu primera vez? Lee [Instalación](installation.md) y después [Modelos e inicio de sesión](models.md). Con esas dos páginas ya puedes empezar tu primer chat.

## Contenido

### Primeros pasos

| Página | Qué aprenderás |
|---|---|
| [Instalación](installation.md) | Compilar el programa, usarlo junto a Python Hermes, trabajar con perfiles |
| [Modelos e inicio de sesión](models.md) | Iniciar sesión con una suscripción o una clave, cambiar de modelo, usar Ollama |

### Trabajo diario

| Página | Qué aprenderás |
|---|---|
| [Terminal](terminal.md) | Escribir, buscar archivos con `@`, adjuntar imágenes, usar la cola de mensajes |
| [Sesiones e historial](sessions.md) | Continuar un chat, exportarlo, deshacer cambios, comprimir el contexto |
| [Planes y objetivos](plans-and-goals.md) | Aprobar un plan antes de empezar, dejar que el agente trabaje hasta cumplir el objetivo |
| [Subagentes](subagents.md) | Repartir partes de una tarea entre otros agentes y seguirlos en vivo |

### Telegram

| Página | Qué aprenderás |
|---|---|
| [Bot de Telegram](telegram.md) | Crear el bot, elegir quién puede usarlo, trabajar con temas |
| [Telegram: scripts y reinicios](telegram-operations.md) | Enviar mensajes desde un script, vincular un tema a una terminal, reiniciar el bot |

### Seguridad y control

| Página | Qué aprenderás |
|---|---|
| [Permisos y riesgos](permissions.md) | Qué comandos necesitan tu aprobación y qué permite “Always Allow” |
| [Honor y lecciones](honor.md) | Puntuar al agente y hacer que aprenda de sus errores |

### Referencia

| Página | Qué aprenderás |
|---|---|
| [Comandos](commands.md) | Todos los comandos del programa y del chat |
| [Integraciones](integrations.md) | API HTTP, MCP, editores, hooks, terminales en Docker y por SSH |
| [Desarrollo](development.md) | Estructura del código fuente, aplicaciones cliente, pruebas |

## Términos de esta guía

| Término | Significado |
|---|---|
| `hermes-rs` | El comando que inicia el programa. La [página de instalación](installation.md) explica cómo crearlo. |
| `<home>` | La carpeta con tu configuración; por defecto, `~/.hermes-rs` |
| Turno | Un mensaje tuyo y todo el trabajo del agente hasta su respuesta |
| Sesión | Un chat con su historial |
| Pasarela | El proceso que conecta el agente con Telegram y otros servicios de mensajería |

## Otros idiomas

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
