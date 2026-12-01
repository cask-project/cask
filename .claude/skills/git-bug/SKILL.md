---
name: git-bug
description: Workflow for tracking tickets with git-bug, a bug tracker stored in the repo's git objects — create, read, comment on, label, open/close and sync bugs with the git-bug CLI.
---

# git-bug ticket workflow

Bugs live in `refs/bugs/*` and identities in `refs/identities/*`. git-bug never syncs on its own. Every read and write goes through the `git-bug` CLI, never by editing refs or the cache under `.git/git-bug`.

## Setup

- **Check the CLI first:** `git-bug version` (tested with v0.11.0).
- **An identity is required before any write.** Run `git-bug user` to list identities. If one already matches the repo's git user, reuse it with `git-bug user adopt <id>`. Only if none exists, create one from the repo's git identity:
  `git-bug user new --non-interactive -n "$(git config user.name)" -e "$(git config user.email)"`.
  Running `user new` again creates a duplicate identity, so check first. The chosen identity is stored as `git-bug.identity` in local git config.
- **Always pass `--non-interactive`** on writes. Without it, git-bug opens an editor or prompts.

## Reading

- List open bugs: `git-bug bug -f plain status:open`. Filter with `status:closed`, `-l <label>` or `-t <text>`. Sort with `-b edit -d desc`.
- Use `-f plain` for readable lists. Use `-f json` when parsing.
- Show one bug: `git-bug bug show <id>`, or `-f json` for structured output. The 7-character short ID works.
- Read a bug's comments before starting: `git-bug bug comment <id>`.
- **Gotcha:** `git-bug bug ls` is not a subcommand. `ls` is treated as a full-text search term and returns nothing. Use `git-bug bug` with no subcommand.

## Writing

- Create: `git-bug bug new --non-interactive -t "<title>" -m "<body>"`. For a long body, keep it in a file and pass `-m "$(cat <file>)"`. The command prints the new ID.
- **Do not use `-F` for bodies.** On `bug new` it uses the first line that isn't a `#` line as the title, overriding `-t`, and removes that line from the body. On `bug new`, `comment new` and `comment edit` it also strips every line starting with `#`, including Markdown headings. `-m` stores the text unchanged.
- After creating a ticket with a long body, check the stored title and text with `git-bug bug show <id> -f json`.
- Comment: `git-bug bug comment new <id> --non-interactive -m "<text>"`.
- Edit a comment: `git-bug bug comment edit <comment-id> --non-interactive -m "<text>"`.
- Retitle: `git-bug bug title edit <id> --non-interactive -t "<title>"`.
- Labels: `git-bug bug label new <id> <label>...` and `git-bug bug label rm <id> <label>...`.
- Status: `git-bug bug status open <id>` or `git-bug bug status close <id>`.
- Selection: `git-bug bug select <id>` lets later commands omit the ID. `git-bug bug deselect` clears it. Pass IDs explicitly when in doubt.

## Syncing

- `git-bug pull [remote]` fetches bugs and identities, then merges them into the local store.
- `git-bug push [remote]` sends them to the remote.
- Sync only when the user asks. A push is visible to everyone who has the remote, so confirm the remote first.
- Do not use `git-bug bridge` (GitHub, GitLab, Jira and similar) unless the user asks. Bridges push to external trackers.

## Conduct

- **Keep tickets small.** Put a follow-up on its existing ticket rather than opening a new one.
- **Keep titles short and scannable.** Keep bodies and comments concise.
- **Comment on blockers, deviations and outcomes.** When a ticket is done, add a comment starting with `Solution:` that states the outcome.
- **Ask before closing** a ticket or changing its status, unless the user has said to.
- **Reuse existing labels.** Check `git-bug label` before adding a new one.
- **Ask before deleting.** `git-bug bug rm <id>` removes only the local copy. Confirm first, and say that the remote copy is untouched until you push.
