# Security policy

## Reporting a vulnerability

Report it privately through [GitHub's private vulnerability reporting](https://github.com/beenchangseo/galpi/security/advisories/new). Do not open a public issue.

Include what you ran, what happened, and what you expected. You should get a first reply within a week.

## Supported versions

The latest release is the supported version. Fixes land on `main` and ship in the next release.

## What galpi touches

- It reads source files in the worktree it indexes and writes the index to `.galpi/` inside that worktree.
- With `root`, a question can also read another worktree of the same repository, or another repository in which someone made an index. Its index in `.galpi/` is then kept up to date too. A repository without an index is refused.
- `galpi install` and `galpi uninstall` change only the `galpi` entry in each agent's config and keep the original next to it as `*.galpi-backup`. That backup holds whatever the original held, including tokens.
- The server speaks MCP over stdio. It opens no network port and makes no network requests. `galpi upgrade` is the only command that uses the network, and nothing runs it for you.

## Checking a release

`install.sh` and `galpi upgrade` download the release archive over HTTPS and compare its SHA-256 before they install it. If `gh` is installed and logged in, they also check the build attestation, and they stop if it does not hold. To check by hand:

- The attestation shows that this repository's release workflow built the archive: `gh attestation verify galpi-<target>.tar.gz --repo beenchangseo/galpi`.
- From 0.3.0 on, the checksum file is signed too. [cosign](https://docs.sigstore.dev/cosign/system_config/installation/) checks the signature without a GitHub account:

```sh
tag=v0.3.0
base=https://github.com/beenchangseo/galpi/releases/download/$tag
curl -fsSL --remote-name-all "$base/SHA256SUMS" "$base/SHA256SUMS.sigstore.json" "$base/galpi-aarch64-apple-darwin.tar.gz"
cosign verify-blob SHA256SUMS --bundle SHA256SUMS.sigstore.json \
  --certificate-identity "https://github.com/beenchangseo/galpi/.github/workflows/release.yml@refs/tags/$tag" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
shasum -a 256 --check --ignore-missing SHA256SUMS
```
