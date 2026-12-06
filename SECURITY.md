# Security policy

## Reporting a vulnerability

Please **do not open a public issue** for a security problem. Use GitHub's
private reporting instead: on the repository page open **Security**, then
**Report a vulnerability**. The maintainer will reply as soon as possible. Once a fix is
released, the report can be made public, with credit to you if you wish.

Only the latest release is supported with security fixes.

## What the app protects against

RustedChat lets a language model act on your computer, so the model's output is
treated as untrusted:

- **Files:** the file tools only work inside the chosen project folder. Paths
  with `..`, symlinks that lead outside and anything inside `.git` are refused.
  Every edit or new file is shown as a diff and needs your approval, and each
  change is backed up so it can be undone.
- **Commands:** `run_command` is off by default. When it is on, every command
  needs your approval and runs in the project folder inside a bubblewrap sandbox
  when bubblewrap is available, with a time limit.
- **Web:** fetching pages and searching are off by default in Code mode, and
  every request is shown for approval. Local and private network addresses are
  refused, sizes and times are limited, and fetched text is marked as untrusted
  for the model.
- **Secrets:** API keys are never written to the config; it only holds the name
  of the environment variable that contains the key.

Things that are out of scope: what a model says (it can be wrong or
misleading), commands you approve yourself, and servers you point the app at.

Reports about a way around any of the protections above are very welcome.
