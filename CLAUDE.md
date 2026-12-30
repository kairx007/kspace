## Git

### Branches

- Name branches `<type>/<issue>-<short-slug>`, in lowercase with hyphens: `feat/10-folder-scan`, `fix/42-hardlink-count`.
- Without an issue, leave the number out: `docs/readme-install`.
- Start from an up-to-date `main`. One branch and one PR per issue, with `Closes #<issue>` in the PR description.
- Push every branch to GitHub.

### Commits

- Use Conventional Commits: `<type>(<scope>): <summary>`, for example `feat(core): count hard links once`.
- Types, for both branches and commits: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `build`, `ci`, `chore`.
- Scopes: `core` or `tui`. Leave the scope out when a change covers both or neither.
- Write the summary in the imperative, in lowercase, without a full stop, and within 72 characters.
- Mark breaking changes with `!` before the colon.
- Always sign off with `git commit -s`.
- Never credit Claude or any AI tool in commit messages or PR descriptions: no `Co-Authored-By` trailer and no "Generated with" line.

## Agent skills

### Issue tracker

Issues live in GitHub Issues on `kairx007/kspace`, via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default state labels, `bug`/`feature` categories, and `tui`/`core` area labels. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.
