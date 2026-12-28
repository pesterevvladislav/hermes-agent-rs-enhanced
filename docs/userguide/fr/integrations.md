# Intégrations

Cette page montre comment relier Hermes à d’autres programmes&nbsp;: par HTTP, par MCP, avec un éditeur, des messageries ou vos propres scripts.

## Lancer l’API HTTP

```bash
hermes-rs serve                         # API, passerelle et tâches planifiées
hermes-rs serve --no-gateway            # API et tâches planifiées
hermes-rs serve --no-gateway --no-cron  # API seule
```

Le serveur écoute sur `127.0.0.1:3000`. `--host` et `--port` changent l’adresse. Un autre hôte demande une clé dans `HERMES_HTTP_API_KEY`, sinon le serveur ne démarre pas. Les clients envoient cette clé sous la forme `Authorization: Bearer KEY`.

Le [panneau web et les applications clientes](development.md#applications-clientes) utilisent cette API.

## Connecter des outils par MCP

Ajoutez le serveur à `config.yaml`&nbsp;:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` affiche les serveurs et leurs outils. `/reload_mcp` relit les réglages.

`hermes-rs mcp serve` fait l’inverse&nbsp;: la commande met les outils de Hermes à la disposition d’autres programmes.

## Connecter un éditeur

`hermes-rs acp start` lance l’[Agent Client Protocol](https://agentclientprotocol.com) pour les éditeurs qui le prennent en charge.

## Choisir où s’exécutent les commandes

Par défaut, les commandes de l’agent s’exécutent sur votre ordinateur. Vous pouvez les déplacer ailleurs&nbsp;:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` peut valoir `local`, `docker`, `ssh`, `daytona`, `modal` ou `singularity`. `timeout` est en secondes.

## Lancer votre propre script sur un événement

Hermes peut lancer votre commande avant une requête au modèle, avant et après un appel d’outil, au début d’une session et à l’arrivée de votre message&nbsp;:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` s’exécute une fois par tour, y compris pour les sous-agents, mais pas pour les revues en arrière-plan. Le script répond en JSON&nbsp;:

| Réponse | Résultat |
|---|---|
| `{"context": "TEXT"}` | Ajoute le texte au message |
| `{"decision": "block", "reason": "TEXT"}` | Arrête le tour et affiche la raison |

## Connecter d’autres messageries

Le programme a des adaptateurs pour Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, l’e-mail, les SMS et Home Assistant. `hermes-rs gateway setup` vous aide à les configurer. Ce guide ne décrit en détail que [Telegram](telegram.md).

## Connecter un service de mémoire

`hermes-rs memory setup` connecte l’un de ces services&nbsp;: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB ou Supermemory.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Développement](development.md)
