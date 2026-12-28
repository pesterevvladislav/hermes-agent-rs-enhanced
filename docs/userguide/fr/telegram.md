# Bot Telegram

Cette page montre comment connecter votre propre bot, choisir qui peut l’utiliser et donner des tâches depuis votre téléphone.

## Configurer le bot

1. Créez un bot dans [@BotFather](https://t.me/BotFather) et copiez son jeton.
2. Enregistrez le jeton&nbsp;: `hermes-rs auth login telegram`.
3. Ajoutez votre identifiant Telegram numérique à `<home>/config.yaml`&nbsp;:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Lancez le bot&nbsp;:

```bash
hermes-rs gateway start
```

Pour utiliser un autre modèle avec le bot, tapez `hermes-rs gateway -m MODEL start`.

`home_channel` est votre conversation. L’agent y écrit quand vous lui demandez un message dans Telegram. La variable `TELEGRAM_HOME_CHANNEL` a le même effet.

## Choisir qui peut utiliser le bot

Le bot ne répond qu’aux utilisateurs de `allowed_users` et de `admin_users`. Cette règle s’applique dans les conversations privées, dans les groupes et aux boutons d’approbation. Le bot rejette les messages des autres personnes et écrit la raison dans le journal.

**Définissez `admin_users` quand plus d’une personne utilise le bot.** Sans ce réglage, chaque utilisateur autorisé peut changer le dossier de travail de toutes les conversations.

Avec `platforms.telegram.unauthorized_dm_behavior: pair`, une personne inconnue reçoit une consigne qui explique comment demander l’accès. Le bot ne prévient pas l’administrateur. Un administrateur autorise la personne avec `/approve ID` ou refuse avec `/deny ID`. Cette autorisation est valable jusqu’au redémarrage du bot. Pour un accès permanent, ajoutez l’identifiant à `allowed_users`.

## Travailler dans des sujets

Chaque sujet est une conversation séparée avec son propre historique. Vous pouvez mener plusieurs tâches côte à côte.

Pour activer les sujets dans une conversation privée, ouvrez la Mini App de BotFather&nbsp;: My bots → votre bot → Bot Settings → Threads Settings → Threaded Mode.

- Un message normal hors d’un sujet ouvre un nouveau sujet. La première ligne devient son nom.
- `/new [NAME]` ouvre un nouveau sujet avec une nouvelle session.
- `/reset` et `/clear` vident la session dans le même sujet.
- Dans un groupe, un sujet a une seule session pour tous ses membres. Hors d’un sujet, chaque personne a une session séparée.
- Un fil de réponses dans un groupe ordinaire n’est pas un sujet.

## Suivre le travail

Pendant que l’agent travaille, le bot affiche son raisonnement, ses appels d’outils et son texte dans un seul message, qu’il met à jour. Après 3 minutes, il écrit aussi ce qu’il est en train de faire, par exemple `⏳ Working — 3 min — running terminal`.

La réponse finale arrive dans un nouveau message&nbsp;: votre téléphone affiche donc une notification. Une longue réponse arrive en plusieurs parties de 4096 caractères au maximum. Les liens, les listes et le code gardent leur mise en forme.

`/reasoning` masque ou affiche le raisonnement dans cette conversation.

## Écrire pendant que l’agent travaille

| Vous envoyez | Résultat |
|---|---|
| Un message normal | Arrête le tour en cours et commence le suivant. Le texte déjà écrit reste. |
| `/queue TEXT` | Attend la fin du tour |
| `/steer TEXT` | Corrige l’agent après son prochain appel d’outil |
| `/btw TEXT` | Pose une question à part, sans le contexte de la conversation |
| `/stop` | Arrête le tour et les sous-agents en arrière-plan, vide la file d’attente |
| `/status`, `/usage`, `/help` | Répond immédiatement |

Un message normal n’arrête pas les sous-agents en arrière-plan.

## Commandes dans la conversation

La plupart des commandes du terminal fonctionnent aussi dans Telegram, par exemple les plans, les objectifs et `/undo`. `/help` les affiche toutes. **Elles s’exécutent sur l’ordinateur du bot**, donc certaines se comportent autrement&nbsp;:

| Commande | Dans Telegram |
|---|---|
| `/copy [N]` | Envoie la réponse sous forme de bloc de code. Un appui la copie. |
| `/paste`, `/image PATH` | Prend l’image sur l’ordinateur du bot |
| `/cd PATH` | Change le dossier de toutes les conversations. Avec `admin_users`, seul un administrateur peut le faire. |
| `/export NAME` | Écrit le fichier dans `<home>/exports` et l’envoie dans la conversation. Avec `admin_users`, seul un administrateur peut le faire. |
| `/diff`, `/config` | Envoie un fichier si la sortie est longue |
| `/config set` | Refusée. Utilisez `/model`, `/personality` ou le fichier de configuration. |
| `/init [NOTES]` | Met une tâche dans la file d’attente&nbsp;: l’agent écrit `AGENTS.md` |

Vous pouvez aussi envoyer une photo au bot. Un modèle capable de lire les images la reçoit en tant qu’image.

## Approuver les commandes dangereuses

Le bot affiche une carte avec la commande, la raison et des boutons. Si personne ne répond dans les 5 minutes, la commande ne s’exécute pas. [Autorisations et risques](permissions.md) explique chaque bouton.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Telegram&nbsp;: scripts et redémarrages](telegram-operations.md)
