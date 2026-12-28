# Terminal

Cette page montre comment travailler dans la conversation du terminal&nbsp;: écrire un message, joindre des fichiers, lire l’écran et corriger l’agent pendant qu’il travaille.

## Trouver un fichier avec @

Tapez `@` et une partie du chemin. Hermes parcourt toute l’arborescence en arrière-plan et affiche aussitôt les résultats.

La recherche ignore les fichiers de `.gitignore`. Pour les voir aussi, définissez `display.respect_gitignore: false`. Pour trouver un fichier caché, commencez par un point, par exemple `@.gitignore`.

## Joindre une image

| Action | Résultat |
|---|---|
| Ctrl+V ou `/paste` | Joint l’image du presse-papiers |
| `/image PATH` | Joint un fichier image |
| Déposer une image dans la fenêtre | Joint cette image |

Hermes accepte les formats PNG, JPEG, GIF et WebP. Il réduit les grandes images et en garde une copie dans `<home>/images`.

L’image apparaît dans la zone de saisie sous la forme `[Image #1]`. Un seul appui sur Backspace supprime toute la marque, et l’image n’est pas envoyée. Un long texte collé se comporte de la même façon.

Si le modèle ne sait pas lire les images, Hermes utilise l’outil `vision_analyze`. Sans cet outil, votre message reste dans la zone de saisie et Hermes vous explique pourquoi.

## Suivre le travail

Le raisonnement, le texte et les appels d’outils apparaissent dans l’ordre où ils se produisent. Chaque appel d’outil occupe une ligne&nbsp;:

```text
💻 $ cargo test  12.4s
```

Un appel en échec commence par un `✗` rouge et se termine par la raison, par exemple `[exit 1]`. La réponse finale se trouve sous l’en-tête `☤ Hermes`.

| Pour faire ceci | Utilisez |
|---|---|
| Ouvrir la sortie du dernier appel | Enter dans une zone de saisie vide pendant le travail |
| Masquer ou afficher le raisonnement | `/reasoning` |
| Masquer le raisonnement dès le lancement | `display.show_reasoning: false` |
| Masquer ou afficher les lignes d’outils | `/verbose` |
| Remplacer les emojis par des points | `display.tool_icons: false` |
| Utiliser le mode plein écran | `hermes-rs --fullscreen` |

## Lire la ligne d’état

La ligne sous la zone de saisie affiche le modèle, la taille du contexte et ces signes&nbsp;:

| Signe | Signification |
|---|---|
| `◎` | Part du prompt qui venait du cache |
| `●` ou `○ cold` | Le cache de prompt est actif (avec les minutes restantes) ou a expiré |
| `◷` | Durée moyenne des requêtes |
| `↑` | Vitesse |
| `⏲` | Durée du dernier tour |
| `✓` | Temps écoulé depuis la dernière réponse |

La ligne affiche aussi l’âge de la conversation, le dossier et la branche Git. Une fenêtre étroite montre moins d’éléments.

## Écrire pendant que l’agent travaille

Un message envoyé pendant le travail entre dans une file d’attente.

| Touche | Résultat |
|---|---|
| Enter | Met le message à la fin de la file. Le tour en cours continue. |
| ↑ dans une zone de saisie vide | Ouvre un message de la file pour le modifier. Enter le remet au début. |
| Ctrl+X, puis Ctrl+S | Envoie la file maintenant. Si un message normal attend, le tour en cours s’arrête. |
| Ctrl+Enter | Fait la même chose dans un terminal qui prend en charge le protocole clavier de kitty |
| Ctrl+X sur un message de la file | Le supprime. Ctrl+S juste après envoie d’abord le texte supprimé. |
| Esc après Ctrl+X | Annule l’attente de la seconde touche |

Hermes réunit les messages normaux en une seule requête, jusqu’à la première ligne `/command` ou `!`. Les commandes s’exécutent une par une.

L’en-tête de la file indique quelles touches fonctionnent dans votre terminal. Si Ctrl+Enter agit comme Enter, utilisez Ctrl+X, puis Ctrl+S. Dans WezTerm, définissez `enable_kitty_keyboard = true` dans `wezterm.lua`.

Pour corriger l’agent sans l’arrêter, tapez `/steer TEXT`. L’agent lit le texte après son prochain appel d’outil.

## Arrêter le travail

| Commande | Ce qui s’arrête |
|---|---|
| Ctrl+C | Le tour en cours. Les sous-agents en arrière-plan continuent. |
| `/stop` | Le tour en cours et tous les sous-agents en arrière-plan |

Hermes met fin à la requête au modèle et demande à la commande en cours de s’arrêter. Après 2 secondes, il la termine de force. La partie déjà écrite de la réponse reste dans la conversation.

## Redémarrer le programme

`/restart` relance Hermes dans le même terminal et rouvre la même conversation. Utilisez cette commande après une nouvelle compilation. Le modèle, l’objectif, la file d’attente et les sous-agents en arrière-plan continuent.

- Pendant un tour, `/restart` arrête d’abord ce tour. L’agent reçoit une note qui lui demande de vérifier l’appel interrompu.
- Une commande en arrière-plan de l’outil `terminal` reste active. Un processus dont Hermes lit la sortie s’arrête, et l’agent reçoit une note à ce sujet.
- Les lignes de la file qui commencent par `/` ou `!` sont seulement affichées, pas exécutées.
- Si le fichier du programme est absent, Hermes refuse le redémarrage et rien ne s’arrête.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Sessions et historique](sessions.md)
