# Autorisations et risques

Hermes exécute des commandes sur votre ordinateur. Cette page explique quand il vous demande d’abord votre accord, ce que permet chaque bouton et quels risques demeurent.

## Quand Hermes pose la question

Avant une commande dangereuse, Hermes affiche la commande et la raison. Dans Telegram, la question reste ouverte 5 minutes, puis la commande est refusée. `approval.timeout` fixe ce délai en secondes. Dans le terminal, la question n’a pas de limite de temps.

Les sous-agents, les tâches planifiées, `chat -q` et l’API ne peuvent pas poser de question. Dans ces cas, une commande dangereuse ne s’exécute que si une règle «&nbsp;Always Allow&nbsp;» la couvre.

> **Ce n’est pas un bac à sable.** Hermes compare la commande à une liste de motifs. Une commande qu’aucun motif ne reconnaît s’exécute sans question. Pour isoler l’agent, exécutez-le dans un conteneur ou sous un utilisateur séparé.

## Ce que permet chaque choix

| Choix | Ce qu’il permet | Pour combien de temps |
|---|---|---|
| Allow Session | Exactement cette commande | Dans Telegram, jusqu’à `/new`&nbsp;; dans le terminal, jusqu’à la fermeture du programme |
| Always Allow | Toutes les commandes qui ont le même début, dans ce dossier | De façon permanente, même après un redémarrage |
| `/yolo` | Toutes les commandes sans question, sauf celles qui sont interdites | Dans Telegram, jusqu’à `/new` ou jusqu’à un redémarrage&nbsp;; dans le terminal, jusqu’à la fermeture du programme |

## Comment fonctionne Always Allow

La règle se compose du dossier et du début de la commande. La carte montre ce que Hermes va retenir, par exemple `Always Allow: rm in /home/user/work/x`.

| Votre commande | Ce que Hermes retient |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- La règle ne vaut que dans ce dossier, pas dans ses sous-dossiers.
- Hermes compare des mots entiers&nbsp;: `rm` autorise `rm x`, mais pas `rmdir x`.
- Si une ligne contient plusieurs commandes, chacune d’elles a besoin d’une règle.
- Une ligne avec une redirection (`>`) ou une substitution (`$(…)`) déclenche toujours la question.
- Un script de `execute_code` ne peut pas recevoir de règle permanente.
- Les sous-agents, les tâches planifiées, `chat -q` et l’API utilisent les mêmes règles.

## Retirer une règle

Les règles se trouvent dans `<home>/approval_allow.yaml`. Supprimez la ligne de la règle.

`approval.allow_permanent: false` retire le bouton «&nbsp;Always Allow&nbsp;». Les règles du fichier restent valables.

## Interdire une commande

Ajoutez un motif à `approval.deny` dans `config.yaml`. `*` remplace n’importe quel texte, `?` remplace un seul caractère&nbsp;:

```yaml
approval:
  deny:
    - "git push --force*"
```

Ces règles et les interdictions intégrées l’emportent sur «&nbsp;Always Allow&nbsp;» et sur `/yolo`.

## Risques connus

1. **«&nbsp;Always Allow&nbsp;» a une portée très large sur une commande qui en lance une autre.** `bash -c '…'` enregistre `bash`, `sudo -n …` enregistre `sudo`, `env A=1 …` enregistre `env`, `timeout 60 …` enregistre `timeout 60`. Ensuite, toute commande qui a ce début s’exécute dans le dossier sans question. Lisez la carte avant d’appuyer sur le bouton.
2. **Sans `admin_users`, chaque utilisateur autorisé du bot peut le faire passer dans n’importe quel dossier.** `/cd PATH` change le dossier de toutes les conversations. Définissez `admin_users` quand plus d’une personne utilise le bot.
3. **Le journal contient des mots de passe.** `<home>/logs/hermes.log` garde les commandes et leur sortie telles quelles.
4. **Les lignes `MEDIA:/path` de Hermes en Python ne fonctionnent pas.** Une telle ligne reste du texte. L’agent envoie les fichiers avec `send_message`.

Si le contrôle des compétences refuse une compétence, Hermes écrit le refus dans `<home>/failed-guards` et y masque les secrets. `HERMES_REFUSAL_DIR` désigne un autre dossier.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Réputation et leçons](honor.md)
