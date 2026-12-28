# Commandes

Cette page énumère les commandes du programme et celles de la conversation. `hermes-rs --help` et `/help` affichent les mêmes informations pour votre version.

## Commandes du programme

Écrivez-les après `hermes-rs`.

### Conversation et tâches

| Commande | Rôle |
|---|---|
| aucune commande | Ouvre la conversation |
| `chat -q "TEXT"` | Exécute une seule demande et se termine |
| `send` | Envoie un message à Telegram |
| `cron` | Exécute des tâches planifiées&nbsp;: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Énumère, exporte, renomme et supprime les conversations enregistrées |

### Configuration

| Commande | Rôle |
|---|---|
| `setup` | Lance l’assistant de configuration |
| `auth` | Connecte et déconnecte&nbsp;: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Affiche les modèles avec leur accès et leur prix |
| `config` | Affiche, vérifie et change les réglages |
| `profile` | Énumère, crée et change les profils |
| `memory` | Connecte un service de mémoire&nbsp;: `setup`, `status`, `off` |

### Outils et extensions

| Commande | Rôle |
|---|---|
| `tools` | Active et désactive des outils |
| `skills` | Cherche, installe et vérifie des compétences |
| `plugins` | Installe et met à jour des plugins |
| `mcp` | Gère les serveurs MCP |

### Serveurs

| Commande | Rôle |
|---|---|
| `gateway` | Lance, arrête et redémarre le bot des messageries |
| `serve` | Lance l’API HTTP avec la passerelle et les tâches planifiées |
| `acp` | Connecte un éditeur |
| `cloud` | Exécute des agents dans le cloud |

### Maintenance

| Commande | Rôle |
|---|---|
| `doctor` | Trouve les problèmes de configuration |
| `status` | Affiche l’état |
| `logs` | Affiche le journal, `-f` le suit en continu |
| `backup`, `import` | Sauvegarde les réglages et les restaure |
| `update`, `version`, `uninstall` | Met à jour, affiche la version, supprime le programme |
| `completion` | Affiche le script de complétion pour votre shell |

### Options courantes

| Option | Rôle |
|---|---|
| `-c`, `--continue` | Ouvre la conversation la plus récente |
| `--resume ID` | Ouvre une conversation par son identifiant |
| `-m MODEL` | Choisit le modèle |
| `-p NAME` | Choisit le profil |
| `-v` | Affiche plus de détails |
| `--fullscreen` | Utilise le mode plein écran |

## Commandes de la conversation

Tapez `/` pour voir la liste. Enter exécute la commande sélectionnée.

### Conversation et historique

| Commande | Rôle |
|---|---|
| `/new`, `/clear` | Ouvre une nouvelle conversation. Dans Telegram, `/clear` vide la conversation en cours, comme `/reset` |
| `/reset` | Vide la conversation en cours |
| `/retry` | Renvoie le dernier message |
| `/undo`, `/redo`, `/rewind` | Recule et avance dans les messages |
| `/resume [ID]`, `/sessions` | Ouvre une conversation enregistrée |
| `/save`, `/load`, `/export [PATH]` | Enregistre, charge et exporte la conversation |
| `/title`, `/history`, `/copy [N]` | Titre, messages, copie d’une réponse |

### Contrôle du travail

| Commande | Rôle |
|---|---|
| `/stop [ID]` | Arrête le travail ou un sous-agent |
| `/steer [ID] TEXT` | Corrige l’agent ou un sous-agent pendant le travail |
| `/queue TEXT` | Envoie le texte après le tour en cours |
| `/background TEXT` | Lance une tâche en arrière-plan |
| `/agents` | Affiche les sous-agents |
| `/restart` | Redémarre le programme avec la même conversation |

### Plans, objectifs et réputation

| Commande | Rôle |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Gère un [plan](plans-and-goals.md) |
| `/goal` | Gère un [objectif](plans-and-goals.md#définir-un-objectif) |
| `/honor`, `/score`, `/study` | Affiche et change le [score et les leçons](honor.md). `/score` équivaut à `/honor` |

### Fichiers et images

| Commande | Rôle |
|---|---|
| `/cd [PATH]` | Affiche ou change le dossier de travail |
| `/diff` | Affiche les modifications dans Git |
| `/rollback [N]` | Restaure les fichiers des derniers tours |
| `/paste`, `/image PATH` | Joint une image |
| `/init [NOTES]` | Écrit `AGENTS.md` |

### Modèle et contexte

| Commande | Rôle |
|---|---|
| `/model [NAME]` | Affiche ou change le modèle |
| `/reasoning` | Masque ou affiche le raisonnement |
| `/usage` | Affiche les tokens, le coût et le quota |
| `/context`, `/compress` | Affiche le contexte ou le compresse |
| `/memory` | Affiche la mémoire de l’agent |
| `/personality` | Affiche ou change la personnalité |

### Réglages et outils

| Commande | Rôle |
|---|---|
| `/config` | Affiche ou change les réglages |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Affiche ce qui est connecté |
| `/reload_mcp` | Relit les serveurs MCP dans les réglages |
| `/verbose` | Masque ou affiche les lignes d’outils |
| `/yolo` | Désactive ou active les questions sur les commandes dangereuses |
| `/policy` | Gère les politiques. Cette commande demande `HERMES_POLICY_ADMIN_TOKEN`. |
| `/status`, `/help`, `/quit` | État, aide, sortie |

---

[Sommaire](README.md) · Page suivante&nbsp;: [Intégrations](integrations.md)
