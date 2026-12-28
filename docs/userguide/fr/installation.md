# Installation

Cette page montre comment compiler Hermes, ouvrir la première conversation et séparer ses réglages de ceux de Hermes en Python.

## Installer avec une seule commande

Le programme d’installation ne demande pas de droits d’administrateur. Il ajoute la commande `hermes-rs` pour l’utilisateur actuel et garde les réglages dans `~/.hermes-rs`.

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

Ouvrez un nouveau terminal. Connectez ensuite un modèle et lancez l’agent&nbsp;:

```bash
hermes-rs setup
hermes-rs
```

Les deux sections suivantes ne servent que si vous compilez le programme à partir du code source.

## Compiler et lancer

Il vous faut Git, Rust et Cargo. Exécutez ces commandes à la racine du dépôt&nbsp;:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` demande un modèle et une clé. La clé reste masquée pendant la saisie.

Dans la conversation, choisissez un modèle et donnez une tâche&nbsp;:

```text
/model
Trouve le point d’entrée de la CLI et explique comment une requête arrive jusqu’au modèle.
```

Pour une seule tâche depuis un script, utilisez `chat -q`&nbsp;:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Créer la commande hermes-rs

Les autres pages utilisent le nom court `hermes-rs`. Ajoutez `~/.local/bin` à votre `PATH`, puis créez le lien une seule fois&nbsp;:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

Le script lance la plus récente des deux versions compilées, `target/debug/hermes` ou `target/release/hermes`. Après une modification du code source, compilez de nouveau. `HERMES_USE_CARGO=1 hermes-rs` passe toujours par Cargo.

## Utiliser Hermes à côté de la version Python

Les deux programmes ne partagent pas leurs réglages&nbsp;:

| Programme | Dossier des réglages |
|---|---|
| `hermes` en Python | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Chaque dossier a son propre `config.yaml` et son propre `.env`. La variable `HERMES_HOME` désigne un autre dossier. Dans ce guide, `<home>` est le dossier en cours d’utilisation.

Si vous lancez le binaire directement, sans le script, il utilise `~/.hermes`. Définissez `HERMES_HOME` pour garder les réglages séparés.

## Utiliser des profils

Un profil est un ensemble de réglages séparé, dans `<home>/profiles/<name>`. Choisissez-le avec `-p`&nbsp;:

```bash
hermes-rs -p work
```

Le script de lancement reconnaît aussi deux noms de lien. Ils choisissent les profils `master-codex` et `master-opencode`&nbsp;:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Si vous copiez un profil de Hermes en Python, vérifiez la connexion, les hooks et les règles d’approbation. Un profil OpenCode Console peut utiliser l’API Responses et `key_cmd`, une commande qui affiche le jeton d’accès. Les règles de l’espace de travail de la Console s’appliquent alors à chaque appel d’outil et peuvent le bloquer.

## Compiler une version de production

```bash
cargo build --release -p hermes-cli
```

Le fichier obtenu est `target/release/hermes`. Vous pouvez le copier sur un autre ordinateur qui a le même système et le même type de processeur.

## Utiliser Docker

Le `Dockerfile` de ce dépôt compile le programme et garde toutes les données dans `/data`. Montez-y un volume permanent. Le conteneur s’exécute sous l’utilisateur `hermes`, pas sous root.

## Installer une version de Lumio Research

Ce projet se fonde sur le portage de Lumio Research. Leurs versions sont plus anciennes que ce dépôt ou ont d’autres fonctions.

Le programme d’installation détecte votre système et votre processeur&nbsp;:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo peut compiler le même projet depuis Git&nbsp;:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

Il existe aussi des [fichiers prêts à l’emploi](https://github.com/Lumio-Research/hermes-agent-rs/releases) et l’image Docker `ghcr.io/lumio-research/hermes-agent-rs`. Cette image garde ses données dans `/root/.hermes`.

---

[Sommaire](README.md) · Page suivante&nbsp;: [Modèles et connexion](models.md)
