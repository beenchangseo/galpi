# Security policy

## Reporting a vulnerability

Report it privately through [GitHub's private vulnerability reporting](https://github.com/beenchangseo/galpi/security/advisories/new). Do not open a public issue.

Include what you ran, what happened, and what you expected. You should get a first reply within a week.

## Supported versions

The latest release is the supported version. Fixes land on `main` and ship in the next release.

## What galpi touches

- It reads source files in the worktree it indexes and writes the index to `.galpi/` inside that worktree.
- `galpi install` and `galpi uninstall` change only the `galpi` entry in each agent's config and keep the original next to it as `*.galpi-backup`. That backup holds whatever the original held, including tokens.
- The server speaks MCP over stdio. It opens no network port and makes no network requests.
- `install.sh` downloads a release archive over HTTPS and checks its SHA-256 before installing. Each release archive carries a GitHub build provenance attestation. Check one with `gh attestation verify galpi-<target>.tar.gz --repo beenchangseo/galpi`.
