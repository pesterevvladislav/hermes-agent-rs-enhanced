# Plans et objectifs

Cette page montre comment approuver un plan avant que l’agent ne modifie des fichiers, et comment le laisser travailler jusqu’à la fin de la tâche.

## Commencer par un plan

```text
/plan Ajouter une recherche par titre de session
```

L’agent étudie la tâche et répond par une liste d’étapes à cocher. Hermes l’enregistre dans `.hermes/plans/<date>_<time>-<task>.md`, dans le dossier de travail. Ensuite, vous approuvez le plan, vous le renvoyez pour correction ou vous le rejetez. Un plan approuvé devient un objectif, et le travail commence.

| Commande | Résultat |
|---|---|
| `/plan use PATH` | Charge un plan existant |
| `/plan show` | Affiche le plan actuel |
| `/progress` | Affiche le pourcentage d’étapes terminées, l’étape en cours, la dernière revue et l’objectif |
| `/sync` | Compare le plan avec Git et corrige les coches |
| `/review [PATH]` | Demande à un sous-agent au contexte vierge de vérifier le travail |

## Définir un objectif

Avec un objectif, l’agent continue sans attendre vos messages. Après chaque tour, un modèle vérifie le résultat. Le travail se termine quand l’objectif est atteint, quand quelque chose le bloque ou quand la limite de tours est atteinte.

| Commande | Résultat |
|---|---|
| `/goal TEXT` | Définit un objectif sans plan |
| `/goal status` | Affiche l’état |
| `/goal pause`, `/goal resume` | Interrompt le travail et le reprend |
| `/goal clear` | Supprime l’objectif |
| `/goal add TEXT`, `/goal remove N` | Ajoute ou retire une condition de l’objectif |
| `/goal subgoals` | Affiche les conditions |

`goals.max_turns` fixe la limite&nbsp;: 20 tours par défaut, 255 au maximum. Pendant que des sous-agents travaillent en arrière-plan, l’objectif attend et ne consomme aucun tour.

## Revue automatique

Quand un plan semble terminé, la revue démarre d’elle-même. Elle répond `APPROVE` ou `REQUEST_CHANGES`. L’agent reçoit les remarques critiques et majeures et corrige son travail. Après trois refus, l’objectif passe en pause. `/goal resume` accorde trois tentatives de plus.

## Ce que l’agent ne peut pas faire pendant un plan

Pendant `/plan` et `/sync`, les outils de fichiers sont fermés. Pendant `/plan`, le noyau Linux (Landlock) bloque aussi les commandes du terminal qui créent, modifient, renomment ou suppriment des fichiers. C’est pourquoi les compilations et `cargo test` n’y fonctionnent pas.

Landlock demande Linux 6.2 ou une version plus récente. Avec un noyau plus ancien, et avec un terminal Docker, SSH ou cloud, Hermes refuse ces commandes.

La protection ne couvre **pas**&nbsp;:

- les droits et les dates des fichiers&nbsp;;
- le réseau&nbsp;;
- les sockets Unix, par exemple `docker.sock`&nbsp;;
- les outils des serveurs MCP&nbsp;;
- les sous-agents en arrière-plan lancés avant le plan.

Pendant `/sync` et `/review`, les commandes du terminal peuvent écrire des fichiers. Seule la consigne donnée au modèle l’interdit.

## Arrêter le travail avant la fin du quota

Avec un abonnement Claude ou Codex, Hermes surveille le quota de 5 heures et s’arrête à temps, pour qu’aucune étape ne soit perdue.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Réglage | Quand il reste ce pourcentage |
|---|---|
| `warn_at` | Aucun nouveau sous-agent ne démarre |
| `stop_at` | Le travail s’arrête et l’état est enregistré |

La valeur `0` désactive la limite concernée. À `stop_at`, voici ce qui se passe&nbsp;:

1. Hermes arrête tous les sous-agents et écrit l’état dans le fichier de plan de la conversation.
2. L’agent termine ses notes dans ce fichier. Il ne peut rien faire d’autre.
3. Hermes affiche le chemin du fichier dans le terminal et dans Telegram.
4. L’objectif reste en pause jusqu’à ce que vous le repreniez. La restriction prend fin quand le quota est remis à zéro.

Le fichier de plan est le dernier fichier `.md` que la conversation a modifié dans `docs/tasks` ou `docs/plans`. S’il n’y en a pas, Hermes utilise `<home>/plans/<chat>.md`.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Sous-agents](subagents.md)
