# Sessions et historique

Cette page montre comment reprendre une ancienne conversation, l’enregistrer dans un fichier, annuler des modifications et garder rapide une longue conversation.

## Reprendre une conversation

Hermes enregistre la conversation après chaque étape. Si un tour échoue ou si vous l’arrêtez, les étapes terminées restent.

| Commande | Résultat |
|---|---|
| `hermes-rs -c` | Ouvre la conversation la plus récente |
| `hermes-rs --resume ID` | Ouvre une conversation par son identifiant ou par le début de celui-ci |
| `/resume`, `/sessions` | Affiche les conversations enregistrées |
| `/resume ID` | Ouvre l’une d’elles |

L’agent peut aussi chercher dans le texte des anciennes conversations avec l’outil `session_search`.

## Gérer la conversation en cours

| Commande | Résultat |
|---|---|
| `/new` | Ouvre une nouvelle conversation |
| `/reset` | Vide la conversation en cours |
| `/retry` | Renvoie le dernier message |
| `/title [NAME]` | Affiche ou change le titre |
| `/history` | Affiche les messages |
| `/copy [N]` | Copie une réponse |
| `/save`, `/load` | Enregistre la conversation ou en charge une |

`/load` rétablit un objectif actif, mais en pause.

## Annuler des messages et des modifications de fichiers

| Commande | Résultat |
|---|---|
| `/undo` | Retire le dernier échange |
| `/redo` | Le remet |
| `/rewind` | Revient à un message que vous choisissez |
| `/rollback [N]` | Restaure les fichiers modifiés par les derniers tours |
| `/diff [staged\|all] [--stat] [PATH]` | Affiche les modifications dans Git |

`/rollback` ne connaît que les modifications des outils `write_file` et `patch`. Cette commande ne peut pas annuler l’effet d’une commande du terminal.

## Exporter une conversation

`/export [PATH]` écrit la conversation en Markdown&nbsp;: texte, raisonnement, appels d’outils et résultats. Le fichier par défaut est `<home>/exports/<session_id>.md`.

Lisez le fichier avant de le partager. Il peut contenir des mots de passe et des données privées.

## Garder rapide une longue conversation

`/context` montre à quel point la fenêtre de contexte est remplie. Hermes compresse la conversation quand une requête atteint 100&nbsp;000 tokens ou la moitié de la fenêtre du modèle, selon la valeur la plus basse. Un second modèle écrit un résumé des anciens messages. Si cela échoue, l’historique ne change pas.

| Réglage dans `config.yaml` | Résultat |
|---|---|
| `session.compression_threshold_tokens: 60000` | Compresse plus tôt |
| `session.compression_threshold_tokens: 0` | N’utilise que la limite de la moitié de la fenêtre |
| `session.compression_enabled: false` | Désactive la compression automatique |

`/compress` compresse la conversation immédiatement.

Vous pouvez aussi utiliser le proxy billion-context. Si `config.yaml` contient l’adresse `http://127.0.0.1:8787/bili/`, c’est le proxy qui fait la compression. Le script de lancement démarre `bili` s’il ne tourne pas encore. Le proxy continue de tourner après la fermeture de Hermes.

## Donner à l’agent des consignes permanentes

Hermes lit les règles du projet dans `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` et `.cursorrules`. `/init` crée ou met à jour `AGENTS.md`.

`/memory` affiche ce que l’agent retient d’une conversation à l’autre. `hermes-rs memory setup` connecte un service de mémoire externe.

## Où se trouvent les fichiers

| Fichier | Contenu |
|---|---|
| `<home>/sessions/<session_id>.json` | La conversation |
| `<home>/exports/` | Les conversations exportées |
| `<home>/images/` | Les images jointes |
| `<home>/logs/hermes.log` | Le journal |

**Le journal contient tout tel quel**&nbsp;: messages, réponses, commandes et leur sortie. Un mot de passe écrit dans une commande y est visible. Seul le propriétaire du fichier peut le lire. Ne joignez jamais le journal complet à un ticket public.

`logging.max_size_mb` fixe la taille du fichier journal (5 par défaut), `logging.backup_count` fixe le nombre d’anciennes copies (3 par défaut).

---

[Sommaire](README.md) · Page suivante&nbsp;: [Plans et objectifs](plans-and-goals.md)
