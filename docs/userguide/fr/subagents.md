# Sous-agents

Un sous-agent est un agent séparé qui fait une partie du travail. Cette page montre comment lancer des sous-agents, les suivre et les corriger.

## Lancer un sous-agent

Demandez-le avec des mots simples, par exemple&nbsp;: «&nbsp;Vérifie les trois modules en parallèle avec des sous-agents.&nbsp;» L’agent utilise l’outil `delegate_task`. Il peut lancer une seule tâche ou plusieurs en même temps.

Pour lancer vous-même une tâche en arrière-plan, utilisez `/background TEXT`.

Chaque sous-agent peut avoir son propre rôle, son propre modèle et son propre profil. Avec un profil, il reçoit le `SOUL.md` de ce profil. Il ne reçoit jamais le `SOUL.md` de l’agent principal. Un sous-agent ne peut pas lancer ses propres sous-agents.

## Travailler en arrière-plan

En arrière-plan, l’agent principal n’attend pas. Quand un sous-agent se termine, la conversation commence un nouveau tour avec son résultat. Si la conversation est occupée, le résultat attend.

Les tâches planifiées, l’API et `chat -q` n’ont pas de tour suivant. Dans ces cas, l’appel attend le résultat.

## Suivre les sous-agents

Ctrl+T ouvre la liste. Enter ouvre la fenêtre d’un sous-agent avec sa tâche, son raisonnement, ses appels d’outils et ses réponses.

| Touche dans la fenêtre | Résultat |
|---|---|
| Flèches, PageUp, PageDown, molette de la souris | Fait défiler |
| Tab | Passe au sous-agent suivant |
| `e` | Corrige la tâche |
| `x` | Arrête le sous-agent |

`/agents` affiche la liste avec un tri, des filtres, l’historique et une chronologie. Les listes ne montrent que les sous-agents de la conversation ouverte. Si vous quittez la conversation, ses sous-agents continuent, et vous les retrouvez à votre retour.

## Corriger ou arrêter

| Commande | Résultat |
|---|---|
| `/steer ID TEXT` | Envoie une correction à un sous-agent |
| `/stop ID` | Arrête un sous-agent |
| `/stop` | Arrête le tour en cours et tous les sous-agents en arrière-plan |

Ctrl+C n’arrête que le tour en cours. Les sous-agents en arrière-plan continuent.

## Fixer des limites

Par défaut, il n’y a aucune limite. Vous pouvez en fixer dans `config.yaml`&nbsp;:

| Réglage | Limite |
|---|---|
| `delegation.max_iterations` | Nombre d’étapes |
| `delegation.child_timeout_seconds` | Durée sans activité |

## Autorisations d’un sous-agent

Un sous-agent ne peut pas vous poser de question sur une commande dangereuse. Une telle commande ne s’exécute que si une règle «&nbsp;Always Allow&nbsp;» la couvre. Voir [Autorisations et risques](permissions.md).

## Où se trouvent les résultats

Hermes garde les étapes dans `<home>/subagents/<id>.jsonl`. Seul le propriétaire peut lire ce fichier. Après un redémarrage du programme, l’agent peut lire un rapport terminé avec l’outil `subagents`.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Bot Telegram](telegram.md)
