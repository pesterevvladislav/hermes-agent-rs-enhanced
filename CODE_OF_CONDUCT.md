# Code of Conduct

This repository is public. A pushed commit stays readable after you delete it: forks, caches and clones keep it.
These rules protect the contributors, their users and their keys. They apply to people and to AI agents.

## 1. Behavior

- Be polite. Discuss the code, not the person.
- No insults, threats, harassment or discrimination.
- Do not publish private data of another person.
- A maintainer can edit or delete a comment, a commit or an issue that breaks these rules.

## 2. Your identity in a commit

Each commit shows a name and an e-mail address to everyone.

1. On GitHub, open Settings, then Emails. Turn on "Keep my email addresses private" and "Block command line pushes that
   expose my email".
2. Copy the `users.noreply.github.com` address from that page.
3. Set it for this repository:

   ```bash
   git config user.name "your-github-login"
   git config user.email "ID+your-github-login@users.noreply.github.com"
   ```

4. Check the result with `git log -1 --format='%an <%ae> | %cn <%ce>'`.

## 3. What never goes into the repository

This covers code, comments, tests, fixtures, documents, pictures, commit messages, branch names, issues and pull requests.

- Keys, tokens, passwords, cookies, private keys, `.env` files, and the files of a Hermes home folder (`config.yaml`,
  `auth/tokens.json`, sessions, logs).
- Real chat, user, bot, session and request ids.
- Real chats, transcripts and exports, also the ones of an AI agent.
- Names, nicknames, e-mail addresses and phone numbers of people.
- Paths under a real home folder, and real host, server and container names.
- Data of an employer, a client or another project: names, task numbers, commands, database rows.
- Pictures with a visible name, chat or path, and pictures with location data in their metadata.

Use placeholders:

| Real value | Placeholder |
|---|---|
| Home folder | `/home/user` |
| Chat or user id | `123456789` |
| Request id | `req_000000000000000000000000` |
| Container or service | `web` |
| Host or e-mail domain | `example.com` |
| Key in a test | an invented value that never worked, for example `sk-test-not-a-real-key` |

Tests must use a temporary home folder. They must not read `~/.hermes` or a real key. The only exception is an
`#[ignore]` test that a person starts by hand.

## 4. Check before each commit

1. Read every staged line. No pattern finds a name, a chat or an internal fact.

   ```bash
   git diff --staged
   ```

2. Search for keys and home paths. Some tests hold invented keys, so a few lines are normal. Look at each line that your
   change adds.

   ```bash
   git grep --cached -n -I -E -e '(sk-|ghp_|gho_|github_pat_|xox[abp]-|AKIA)[A-Za-z0-9_-]{16,}|[0-9]{8,10}:[A-Za-z0-9_-]{35}|BEGIN [A-Z ]*PRIVATE KEY|/(home|Users)/[A-Za-z]' --and --not -e '/(home|Users)/user\b'
   ```

3. Look at the list of files. Stage files by name. `git add .` also takes exports and logs.

   ```bash
   git status --short
   ```

An empty search result does not prove that the change is clean. Step 1 decides.

## 5. Commit messages

Format: `<type> (<task-id>, <scope>): <summary>`

- `type`: `feat`, `fix`, `docs`, `refactor`, `test` or `chore`.
- `task-id`: the number of the GitHub issue. Without an issue, write `<type> (<scope>): <summary>`.
- `scope`: the crate or the part, for example `cli`, `gateway`, `config`.
- `summary`: what changes for the user of the program, in the imperative, without a period at the end.
- One commit holds one change. The body tells why, if the summary does not show it.

Good:

```text
fix (42, gateway): keep the reply in the topic of the question
```

Bad, because it shows a person, a server and a chat id:

```text
fix: Bob's bot on prod-server-3 did not answer in chat 5551234567
```

## 6. Issues and logs

`hermes.log` holds the full text of messages, commands and tool results. Passwords and keys in them are not hidden.

- Never attach the whole file.
- Copy only the lines that show the problem, read them, and replace private values with placeholders.
- Do the same with `config.yaml`, terminal output, screenshots and session exports.

## 7. If a secret or private data leaked

1. Revoke the key at its provider now. Deletion of the commit does not protect the key.
2. Create a new key and keep it out of the repository.
3. Tell a maintainer that a leak occurred. Do not write the value, the file or the commit in a public issue.
4. Remove the value in a new commit. The maintainer decides if the history must be rewritten.
