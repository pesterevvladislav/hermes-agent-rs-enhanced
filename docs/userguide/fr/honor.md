# Réputation et leçons

La réputation (Honor) est un score que vous donnez à l’agent. Un score bas limite l’agent, et chaque erreur grave devient une leçon écrite. La réputation est désactivée par défaut.

## Activer la réputation

Utilisez `/honor on` dans la conversation, ou écrivez le réglage dans `config.yaml`&nbsp;:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Mode | Résultat |
|---|---|
| `observe` | Hermes compte seulement les points et garde les leçons |
| `enforce` | Un score bas limite aussi l’agent. C’est le mode par défaut. |

## Lire le score

Le score va de −25 à +25. Une étoile vaut 5 points. La ligne au-dessus de la zone de saisie l’affiche&nbsp;:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` est le score de cette session. Une nouvelle session commence à 0. `H` est le score à long terme&nbsp;: la médiane de trois médianes, celle du projet, celle de l’agent et celle de l’effort de raisonnement.

## Comment le score change

La réputation ne vient que de vous. L’agent ne peut pas en gagner avec ses propres vérifications.

| Événement | Points |
|---|---|
| Vous envoyez `/honor +N` (N de 1 à 25) | +N |
| Votre vérification `! COMMAND` échouait et réussit après une modification qui n’a changé aucun test | +2 |
| Vous envoyez `/honor -N` (N de 1 à 25) | −N |
| Une modification de l’agent a cassé une vérification qui réussissait | −5 |
| Vous interdisez ce que l’agent a fait («&nbsp;ne refais jamais ça&nbsp;») | −5 |
| L’agent répète le même appel en échec sans rien changer | −1 |

Pour annuler un `/honor -10` envoyé par erreur, envoyez `/honor +10`.

## Ce que fait un score bas

Ces paliers ne s’appliquent que dans le mode `enforce`&nbsp;:

| Score | Résultat |
|---|---|
| −5 | L’agent voit les raisons |
| −10 | L’agent doit écrire les leçons |
| −15 | Les outils de fichiers se ferment jusqu’à ce que la leçon soit écrite |
| −20 | Les outils de fichiers restent fermés jusqu’à ce que vous remontiez aussi le score au-dessus de −15 |
| −25 | Le tour s’arrête et l’objectif reste en pause jusqu’à `/goal resume` |

Le terminal reste ouvert&nbsp;: l’agent peut donc encore chercher la cause. La réputation ne change jamais les approbations ni les règles de protection.

## Leçons

Après une pénalité de 3 points ou plus, l’agent écrit une leçon avec les parties `What:`, `Why:` et `Right:`. La ligne `Match:` est facultative. Hermes vérifie le fichier et affiche la leçon avant un appel semblable.

| Commande | Résultat |
|---|---|
| `/honor` | Affiche les scores et les raisons |
| `/honor on`, `/honor off` | Active ou désactive la réputation et enregistre le réglage |
| `/study` | Affiche les leçons |
| `/study quiz` | Interroge l’agent sur une leçon |

Dans Telegram, seul un administrateur peut changer la réputation. Si aucun administrateur n’est défini, chaque utilisateur de `allowed_users` peut le faire. Dans Telegram, `on` et `off` ne prennent effet qu’après un redémarrage du bot.

## Où se trouvent les données

- Leçons&nbsp;: le dossier `honor.lessons_dir`, par défaut `<home>/lessons`.
- Scores&nbsp;: `<home>/honor.db`.
- Journaux&nbsp;: `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` et `honor-session.jsonl` dans `/var/log/hermes-rs`. Créez ce dossier et donnez à votre utilisateur le droit d’y écrire. Sans ce dossier, les lignes attendent dans la base de données.

L’agent s’exécute sous votre utilisateur. La réputation aide contre les erreurs, pas contre un programme qui se cache volontairement.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Commandes](commands.md)
