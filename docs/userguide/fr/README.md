# Guide d’utilisation de Hermes Agent

Hermes est un agent IA écrit en Rust. Il lit et modifie des fichiers, exécute des commandes, fait des recherches sur le web et se sert d’un navigateur. Vous lui confiez une tâche dans le terminal, dans Telegram ou via une API HTTP.

Vous débutez&nbsp;? Lisez [Installation](installation.md), puis [Modèles et connexion](models.md). Après ces deux pages, vous pouvez ouvrir votre première conversation.

## Sommaire

### Premiers pas

| Page | Ce que vous y apprenez |
|---|---|
| [Installation](installation.md) | Compiler le programme, l’utiliser à côté de Hermes en Python, travailler avec des profils |
| [Modèles et connexion](models.md) | Se connecter avec un abonnement ou une clé, changer de modèle, utiliser Ollama |

### Au quotidien

| Page | Ce que vous y apprenez |
|---|---|
| [Terminal](terminal.md) | Écrire, trouver des fichiers avec `@`, joindre des images, utiliser la file d’attente des messages |
| [Sessions et historique](sessions.md) | Reprendre une conversation, l’exporter, annuler des modifications, compresser le contexte |
| [Plans et objectifs](plans-and-goals.md) | Approuver un plan avant le travail, laisser l’agent travailler jusqu’à ce que l’objectif soit atteint |
| [Sous-agents](subagents.md) | Confier des parties d’une tâche à d’autres agents et les suivre en direct |

### Telegram

| Page | Ce que vous y apprenez |
|---|---|
| [Bot Telegram](telegram.md) | Créer le bot, choisir qui peut l’utiliser, travailler dans des sujets |
| [Telegram&nbsp;: scripts et redémarrages](telegram-operations.md) | Envoyer des messages depuis un script, relier un sujet à un terminal, redémarrer le bot |

### Sécurité et contrôle

| Page | Ce que vous y apprenez |
|---|---|
| [Autorisations et risques](permissions.md) | Quelles commandes demandent votre approbation et ce que permet «&nbsp;Always Allow&nbsp;» |
| [Réputation et leçons](honor.md) | Noter l’agent et le faire apprendre de ses erreurs |

### Référence

| Page | Ce que vous y apprenez |
|---|---|
| [Commandes](commands.md) | Toutes les commandes du programme et de la conversation |
| [Intégrations](integrations.md) | API HTTP, MCP, éditeurs, hooks, terminaux Docker et SSH |
| [Développement](development.md) | Structure du code source, applications clientes, tests |

## Vocabulaire de ce guide

| Terme | Signification |
|---|---|
| `hermes-rs` | La commande qui lance le programme. La [page d’installation](installation.md) montre comment la créer. |
| `<home>` | Le dossier de vos réglages, `~/.hermes-rs` par défaut |
| Tour | Un message de votre part et tout le travail de l’agent jusqu’à sa réponse |
| Session | Une conversation avec son historique |
| Passerelle | Le processus qui relie l’agent à Telegram et à d’autres messageries |

## Autres langues

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
