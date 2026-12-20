# Install galpi

## Release installer

Run the installer from the Git worktree you want to index.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

[Release binaries](https://github.com/beenchangseo/galpi/releases/latest) are available for macOS and Linux on arm64 and x86_64. The script uses `curl` or `wget`, `tar`, and `shasum` or `sha256sum`. It verifies the archive against the release checksum and installs it under your user account.

The default binary path is `~/.local/bin/galpi`. The installer uses the absolute path for direct MCP registrations. For terminal use, run it by that path or add the directory to your `PATH`.

| Variable | Purpose | Default |
| --- | --- | --- |
| `GALPI_VERSION` | Release tag | Latest release |
| `GALPI_BIN_DIR` | Binary directory | `$HOME/.local/bin` |
| `GALPI_BASE_URL` | Release download URL, overriding the tag | GitHub release selected above |

The script runs `galpi install`. That command finds agent configurations and updates only the `galpi` entry. When it registers at least one agent inside a Git worktree, it builds `.galpi/index.sqlite`. It starts the server through each registered command and tries a lookup when the index has a symbol to query. `registered` and `unchanged` indicate a working entry. `not found` means the installer found no config for that agent. A failed registration is reported next to that agent's name.

Restart running agents in the project directory to load the server.

## Build from source

Use a stable Rust toolchain and Git.

```sh
git clone https://github.com/beenchangseo/galpi
cd galpi
cargo build --release
```

The binary is at `target/release/galpi`. From the worktree to index, run that binary by its absolute path with `install`. Use `--agent` with an agent name or a comma-separated list to register specific agents.

## Agent configuration

| Agent | `--agent` name | Default config | Config location override | Checked with |
| --- | --- | --- | --- | --- |
| Claude Code | `claude` | `~/.claude.json` | `CLAUDE_CONFIG_DIR` | `claude mcp get galpi` connected to the server (2.1.341, 2026-12-13) |
| Codex | `codex` | `~/.codex/config.toml` | `CODEX_HOME` | `codex mcp get galpi` read the entry and Codex called `find_symbol` over stdio (0.174.0, 2026-12-21) |
| Cursor | `cursor` | `~/.cursor/mcp.json` | | Config file tests |
| Gemini CLI | `gemini` | `~/.gemini/settings.json` | `GEMINI_CLI_HOME` | Config file tests |

The Codex check used Galpi v0.1.0 in a temporary Git worktree. Codex discovered `find_symbol` and returned the definition, confirmed caller, and unresolved candidates. [Codex MCP configuration](https://learn.chatgpt.com/docs/extend/mcp?surface=cli#configure-with-configtoml)

### Register with Codex only

If you installed Codex after Galpi or want to register only Codex, run these commands from the worktree you want to index.

```sh
~/.local/bin/galpi install --agent codex
codex mcp get galpi
```

Use the corresponding absolute path if you installed Galpi elsewhere. If the installer reports `codex: not found`, use `codex mcp add` as shown under [manual registration](#manual-registration).

### Manual registration

Merge the following entry into your config. Replace the command with the absolute path to your binary. The server finds the Git worktree from the directory where the agent starts it.

Claude Code (JSON)

```json
{
  "mcpServers": {
    "galpi": {
      "type": "stdio",
      "command": "/path/to/galpi",
      "args": ["serve"]
    }
  }
}
```

Codex (TOML)

```toml
[mcp_servers.galpi]
command = "/path/to/galpi"
args = ["serve"]
```

If you installed the binary in the default location, you can also register it with the Codex CLI.

```sh
codex mcp add galpi -- "$HOME/.local/bin/galpi" serve
codex mcp get galpi
```

### Claude Code marketplace plugin

The plugin launches `galpi serve` by looking up the binary on `PATH`. If `command -v galpi` returns no path and you installed Galpi to the default directory, run this in the shell where you will start Claude Code.

```sh
export PATH="$HOME/.local/bin:$PATH"
```

If you installed Galpi elsewhere, add that directory to `PATH` instead.

If the installer already registered Galpi with Claude Code, remove that direct MCP entry before installing the plugin to avoid two Galpi servers.

```sh
galpi uninstall --agent claude
```

Continue with the [Claude Code plugin quick start](../README.md#claude-code-plugin). On 2026-12-21, Claude Code 2.1.348 installed `galpi@galpi` and reported its MCP server as connected in a temporary worktree.

## Uninstall

Use `galpi uninstall` to remove its MCP entries or `galpi uninstall --agent codex` to remove just one entry.

The installer keeps a copy of an existing agent config in `*.galpi-backup` on the first edit. Treat that file like the original config because it may contain tokens. The binary, project index, and config backups have their own paths and can be removed separately.

## Installation errors

| Message | What to check |
| --- | --- |
| `checksum mismatch` | The script stopped before installing a binary. Retry the download. |
| `unsupported system` or `unsupported processor` | Check the platform and architecture listed above. |
| `<agent>: failed: <reason>` | Check that agent's config and try [manual registration](#manual-registration). For example, the installer leaves JSON with comments and TOML with CRLF line endings intact. |
| `<dir> is not on your PATH` | Call the binary by its full path or add the directory to your shell's `PATH`. Direct MCP registrations use the full path. |
