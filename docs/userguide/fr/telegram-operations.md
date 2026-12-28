# Telegram&nbsp;: scripts et redémarrages

Cette page s’adresse à la personne qui gère le bot. Elle montre comment envoyer des messages depuis un script, relier un sujet à une conversation du terminal et redémarrer le bot sans perdre de travail.

## Envoyer un message depuis un script

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` crée un sujet dans une conversation privée et affiche son adresse, même avec `-q`, qui masque le message de réussite. Pour cela, le bot a besoin de Threaded Mode. La commande lit aussi le texte sur stdin.

L’agent n’a pas besoin de cette commande. Il envoie les messages avec son outil `send_message`.

Le texte est en Markdown. `platforms.telegram.parse_markdown: false` envoie du texte brut. Ce réglage s’applique aussi aux réponses du bot.

## D’où vient le jeton

Hermes cherche le jeton dans cet ordre&nbsp;:

1. `TELEGRAM_BOT_TOKEN` dans l’environnement&nbsp;;
2. `TELEGRAM_BOT_TOKEN` dans `<home>/.env`&nbsp;;
3. `platforms.telegram.token` dans `config.yaml`.

`platforms.telegram.base_url: http://HOST:PORT` envoie les requêtes à votre propre serveur Bot API.

## Continuer une conversation du terminal dans Telegram

Quand une conversation du terminal écrit dans un sujet, ce sujet devient celui de la conversation.

- Votre message dans le sujet arrive comme une saisie dans le terminal ouvert et interrompt le tour en cours.
- Une réponse à un message d’un sous-agent va à ce sous-agent.
- Si le terminal est fermé, le bot exécute le tour dans le dossier de la conversation et répond dans le sujet.
- Un texte venu de Telegram n’approuve jamais une commande dangereuse du terminal.

| Réglage dans `platforms.telegram` | Résultat |
|---|---|
| `autostart: false` | Le terminal ne lance pas le bot |
| `report_turns: true` | La réponse de chaque tour du terminal va aussi dans le sujet |

L’agent lit son sujet avec l’outil `read_topic`.

## Redémarrer le bot sans perdre de travail

```bash
hermes-rs gateway restart --detach
```

Un processus séparé attend la fin de tous les tours, sous-agents, tâches en arrière-plan et tâches planifiées. L’attente n’a pas de limite de temps, et le bot continue de répondre. Ensuite, le nouveau bot démarre avec les mêmes arguments, le même dossier et le même environnement.

Hermes surveille le nouveau bot pendant 15 secondes. S’il ne démarre pas, le programme précédent redémarre depuis `<home>/backup/hermes-gateway-prev`. Le journal est `<home>/logs/gateway-restart.log`.

Pour lancer une autre version compilée, ajoutez `--binary PATH`.

`gateway restart` sans `--detach` arrête le travail immédiatement et lance le bot dans ce terminal. Les sous-agents en cours sont perdus.

## Ce qui reste après un redémarrage

- Les conversations et leurs réglages restent dans `<home>/gateway/sessions`.
- Un tour interrompu par le redémarrage continue si la dernière activité dans sa conversation date de moins de 1 heure.
- Le mode `/yolo` est désactivé après un redémarrage.
- `gateway restart` répond aux messages arrivés pendant le redémarrage. `gateway start` ne répond pas aux messages arrivés pendant que le bot était arrêté.

## Si Telegram limite les requêtes

Quand Telegram répond par l’erreur 429, `send` affiche le temps d’attente, attend et réessaie. La commande attend 3 fois au maximum. Si Telegram demande plus de 300 secondes, elle échoue immédiatement.

`hermes-rs -v send …` affiche chaque requête sans le texte et sans le jeton. Pour le bot, définissez `RUST_LOG=hermes_gateway=debug`.

Si c’est le terminal qui a lancé le bot, le journal de celui-ci est `<home>/logs/gateway-autostart.log`.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Autorisations et risques](permissions.md)
