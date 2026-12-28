# Modèles et connexion

Cette page montre comment connecter un modèle&nbsp;: avec un abonnement, avec une clé d’API ou sur votre propre ordinateur.

## Se connecter avec un abonnement

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic ouvre une page de connexion dans le navigateur. Codex affiche un code que vous saisissez sur son site. Hermes garde ses propres données de connexion et renouvelle les jetons.

`auth status` indique d’où vient la connexion et quand elle expire. `auth logout` y met fin.

## Utiliser une clé d’API

Mettez la clé dans `<home>/.env`&nbsp;:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` importe une clé OpenRouter.

Si le même réglage se trouve à plusieurs endroits, cet ordre s’applique&nbsp;:

1. une variable du processus&nbsp;;
2. le fichier `.env`&nbsp;;
3. `config.yaml`.

Le journal indique quand une valeur en remplace une autre.

## Choisir un modèle

| Commande | Résultat |
|---|---|
| `/model` | Affiche les modèles que vous pouvez utiliser |
| `/model gpt-4o` | Vérifie le modèle et l’active |
| `hermes-rs model` | Affiche la même liste hors de la conversation |
| `hermes-rs -m MODEL` | Ouvre la conversation avec ce modèle |

La liste vient en direct d’Anthropic, de Codex et d’OpenAI. Une étiquette indique comment vous payez&nbsp;: `[Claude plan]` ou `[Codex plan]` pour un abonnement, `[Paid $in/$out]` pour une clé. Le prix est en dollars américains pour 1 million de tokens.

## Voir la consommation et le quota

`/usage` affiche les tokens, le coût de la session et la part de la dernière requête qui venait du cache. Pour Anthropic, Codex et OpenRouter, la commande affiche aussi la consommation du compte.

Avec un abonnement Claude ou Codex, la ligne d’état montre ce qui reste&nbsp;:

```text
5 heures ▰▰▰▰▰▰▰▱▱▱ 70 % restants, remise à zéro dans 2 h 35 min │ semaine ▰▰▱▱▱▱▱▱▱▱ 25 % restants, remise à zéro dans 8 h 35 min
```

La couleur change sous 50&nbsp;%, 25&nbsp;% et 5&nbsp;%. Le signe `~` signale des chiffres anciens. Un tiret signifie que le fournisseur n’a envoyé aucune donnée. Dans une fenêtre étroite, seuls les pourcentages restent.

Hermes peut arrêter le travail avant la fin du quota. Voir [Plans et objectifs](plans-and-goals.md#arrêter-le-travail-avant-la-fin-du-quota).

## Utiliser un modèle local avec Ollama

Lancez [Ollama](https://ollama.com) et choisissez un modèle que vous avez installé&nbsp;: `/model ollama:qwen:latest`. Aucune clé n’est nécessaire.

Pour conserver ce choix, écrivez-le dans `config.yaml`&nbsp;:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Réglage | Où Hermes cherche, dans cet ordre |
|---|---|
| Adresse | `llm_providers.ollama.base_url`, puis `OLLAMA_HOST`, puis `http://127.0.0.1:11434` |
| Taille du contexte | `llm_providers.ollama.num_ctx`, puis `num_ctx` du modèle, puis la fenêtre du modèle jusqu’à 65&nbsp;536 tokens |

Un contexte plus grand demande plus de mémoire.

## Si une requête échoue

Hermes renvoie la requête après une coupure du flux, une erreur temporaire du serveur ou une limite de débit. Si le modèle n’a renvoyé que du raisonnement, Hermes lui demande de terminer la réponse. Le journal `<home>/logs/hermes.log` indique le modèle et l’identifiant de requête de chaque erreur.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Terminal](terminal.md)
