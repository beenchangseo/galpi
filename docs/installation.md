# Install galpi

## Release installer

Run the installer from the Git worktree you want to index.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

[Release binaries](https://github.com/beenchangseo/galpi/releases/latest) are available for macOS and Linux on arm64 and x86_64. The script uses `curl` or `wget`, `tar`, and `shasum` or `sha256sum`. It verifies the archive against the release checksum and installs it under your user account. If `gh` is installed and logged in, the script also checks that this repository's release workflow built the archive. It starts the new binary once before it replaces the old one.

The default binary path is `~/.local/bin/galpi`. The installer uses the absolute path for direct MCP registrations. For terminal use, run it by that path or add the directory to your `PATH`.

| Variable | Purpose | Default |
| --- | --- | --- |
| `GALPI_VERSION` | Release tag | Latest release |
| `GALPI_BIN_DIR` | Binary directory | `$HOME/.local/bin` |
| `GALPI_BASE_URL` | Release download URL, overriding the tag | GitHub release selected above |

The script runs `galpi install`. That command looks for the [33 agents it knows](#agent-configuration) and updates only the `galpi` entry of each one it finds. For Claude Code and Codex it then asks whether to write [instructions](#instructions-for-the-agent). When it registers at least one agent inside a Git worktree, it builds `.galpi/index.sqlite`. It starts the server through each registered command and tries a lookup when the index has a symbol to query. `registered` and `unchanged` indicate a working entry. Agents that are not on the machine are named in one `not found` line. A failed registration is reported next to that agent's name.

Restart running agents in the project directory to load the server.

## Upgrade

```sh
galpi upgrade
```

This replaces the binary with the newest release and leaves the agents' configs alone. [Instructions](#instructions-for-the-agent) that an install wrote are brought to the new version's text. `galpi upgrade --check` only tells whether there is a newer one. Restart running agents afterwards: their servers stay at the old version until then. If the new version stores its index in another format, the index is rebuilt on first use.

`galpi upgrade` came with 0.3.0. From an older version, run the [release installer](#release-installer) once more.

## Build from source

Use a stable Rust toolchain and Git.

```sh
git clone https://github.com/beenchangseo/galpi
cd galpi
cargo build --release
```

The binary is at `target/release/galpi`. From the worktree to index, run that binary by its absolute path with `install`. Use `--agent` with an agent name or a comma-separated list to register specific agents.

## Agent configuration

| Agent | `--agent` name | Config | Moved by |
| --- | --- | --- | --- |
| [Claude Code](https://code.claude.com/docs/en/mcp) | `claude` | `~/.claude.json` | `CLAUDE_CONFIG_DIR` |
| [Codex](https://developers.openai.com/codex/mcp) | `codex` | `~/.codex/config.toml` | `CODEX_HOME` |
| [Cursor](https://cursor.com/docs/context/mcp) | `cursor` | `~/.cursor/mcp.json` | |
| [Gemini CLI](https://github.com/google-gemini/gemini-cli/blob/main/docs/tools/mcp-server.md) | `gemini` | `~/.gemini/settings.json` | `GEMINI_CLI_HOME` |
| [GitHub Copilot CLI, VS Code](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers) | `copilot` | `~/.copilot/mcp-config.json` | `COPILOT_HOME` |
| [Amp](https://ampcode.com/docs/cli/settings) | `amp` | `~/.config/amp/settings.json` | |
| [Google Antigravity](https://antigravity.google/docs/mcp) | `antigravity` | `~/.gemini/config/mcp_config.json` | |
| [Auggie](https://docs.augmentcode.com/cli/integrations) | `auggie` | `~/.augment/settings.json` | |
| [IBM Bob](https://bob.ibm.com/docs/ide/configuration/mcp/mcp-in-bob) | `bob` | `~/.bob/settings/mcp.json` | |
| [Claude Desktop](https://modelcontextprotocol.io/docs/develop/connect-local-servers) | `claude-desktop` | `~/Library/Application Support/Claude/claude_desktop_config.json` on macOS, `~/.config/Claude/claude_desktop_config.json` on Linux | `XDG_CONFIG_HOME` on Linux |
| [Cline](https://docs.cline.bot/getting-started/config) | `cline` | `~/.cline/data/settings/cline_mcp_settings.json` | `CLINE_DIR`, `CLINE_DATA_DIR`, `CLINE_MCP_SETTINGS_PATH` |
| [CodeBuddy](https://www.codebuddy.ai/docs/cli/mcp) | `codebuddy` | `~/.codebuddy/.mcp.json` | `CODEBUDDY_CONFIG_DIR` |
| [Continue](https://github.com/continuedev/continue/blob/main/core/context/mcp/json/loadJsonMcpConfigs.ts) | `continue` | `~/.continue/mcpServers/galpi.json` | `CONTINUE_GLOBAL_DIR` |
| [Crush](https://crush.charm.land/integrations/mcps/) | `crush` | `~/.config/crush/crush.json` | `CRUSH_GLOBAL_CONFIG`, `XDG_CONFIG_HOME` |
| [Devin CLI and Desktop](https://docs.devin.ai/cli/extensibility/mcp/configuration) | `devin` | `~/.config/devin/mcp_config.json` | `XDG_CONFIG_HOME` |
| [Factory Droid](https://docs.factory.com/harness/mcp) | `droid` | `~/.factory/mcp.json` | |
| [Goose](https://goose-docs.ai/docs/guides/config-files/) | `goose` | `~/.config/goose/config.yaml` | `GOOSE_PATH_ROOT`, `XDG_CONFIG_HOME` |
| [Grok](https://docs.x.ai/build/features/mcp-servers) | `grok` | `~/.grok/config.toml` | `GROK_HOME` |
| [Hermes Agent](https://hermesagent.com/docs/user-guide/features/mcp) | `hermes` | `~/.hermes/config.yaml` | `HERMES_HOME` |
| [Junie](https://junie.jetbrains.com/docs/junie-cli-mcp-configuration.html) | `junie` | `~/.junie/mcp/mcp.json` | |
| [Kilo Code](https://kilo.ai/docs/automate/mcp/using-in-cli) | `kilo` | `~/.config/kilo/kilo.jsonc` | `XDG_CONFIG_HOME` |
| [Kimi Code](https://www.kimi.com/code/docs/en/kimi-code-cli/customization/mcp.html) | `kimi` | `~/.kimi-code/mcp.json` | `KIMI_CODE_HOME` |
| [Kiro](https://kiro.dev/docs/mcp/configuration/) | `kiro` | `~/.kiro/settings/mcp.json` | `KIRO_HOME` |
| [LM Studio](https://lmstudio.ai/blog/lmstudio-v0.3.17) | `lmstudio` | `~/.lmstudio/mcp.json` | |
| [Muse Code](https://meta-models.github.io/muse-code-sdk/next/guides/extend/mcp-servers/) | `muse` | `~/.config/muse/settings.json` | `XDG_CONFIG_HOME` |
| [Oh My Pi](https://github.com/can1357/oh-my-pi/blob/main/docs/mcp-config.md) | `omp` | `~/.omp/agent/mcp.json` | `PI_CODING_AGENT_DIR` |
| [OpenCode](https://opencode.ai/docs/migrate-v1/) | `opencode` | `~/.config/opencode/opencode.json` | `XDG_CONFIG_HOME` |
| [OpenHands](https://docs.openhands.dev/openhands/usage/cli/mcp-servers) | `openhands` | `~/.openhands/mcp.json` | `OPENHANDS_PERSISTENCE_DIR` |
| [Pi](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/mcp.md) | `pi` | `~/.pi/agent/mcp.json` | `PI_CODING_AGENT_DIR` |
| [Qoder](https://docs.qoder.com/cli/mcp-reference) | `qoder` | `~/.qoder/settings.json` | `QODER_CONFIG_DIR` |
| [Qwen Code](https://qwenlm.github.io/qwen-code-docs/en/users/features/mcp/) | `qwen` | `~/.qwen/settings.json` | `QWEN_HOME` |
| [Warp](https://docs.warp.dev/agents/capabilities/mcp/) | `warp` | `~/.warp/.mcp.json` | |
| [Zed](https://zed.dev/docs/ai/mcp) | `zed` | `~/.config/zed/settings.json` | `XDG_CONFIG_HOME` on Linux |

- The agent's name links to the page that documents its MCP config.
- Claude Code and Codex were also tried with the agent itself: `claude mcp get galpi` connected to the server (2.1.341, 2026-12-13), and Codex discovered `find_symbol` over stdio and returned a definition, its confirmed caller and the unresolved candidates (0.174.0, 2026-12-21). For the other 31, the config the installer writes was compared with the agent's documentation and the server started from it, but the agent itself was not run.
- Comments and trailing commas are kept in the configs of agents that read them. A config that holds nothing but the galpi entry the installer wrote is removed by `galpi uninstall`.
- An agent that starts its servers outside a project gets `no_project` unless the question names a repository with `root`. Claude Desktop and LM Studio work this way. Run `galpi index` in that repository once before.

### Instructions for the agent

An agent decides by itself whether it asks Galpi or searches with grep, and without instructions it mostly searches.

- `galpi install` asks once whether to write them. Without a terminal to ask on, or with `CI` set, it writes nothing. `galpi install --instructions` writes them without asking.

  | Agent | File |
  | --- | --- |
  | Claude Code | `~/.claude/rules/galpi.md`, a file of its own. Claude Code reads that folder in every project |
  | Codex | `~/.codex/AGENTS.md`, between the lines `<!-- galpi:start` and `<!-- galpi:end -->` |

  Your own text in those files is kept to the byte, and `galpi uninstall` takes the instructions out again. `CLAUDE_CONFIG_DIR` and `CODEX_HOME` move them along with the config. Codex does not read `AGENTS.md` while an `AGENTS.override.md` is next to it.
- For another agent, add this line to its instructions yourself.

  ```text
  Before you search or read code files, use galpi's `find_symbol` tool, or `galpi find <name>` in a shell, to find definitions and their callers. The answer includes a text search for the name, so do not grep for it again. To add or remove a parameter, call `change_signature` first: it edits the definition, every override and every call.
  ```

- `find_symbol` only reads. `change_signature` edits the files of the worktree, and the installer allows neither: whether your agent asks before a call is up to its own settings. If your agent may use the whole galpi server without asking, as with the rule `mcp__galpi__*` in Claude Code, that now covers a tool that edits files. Allow `mcp__galpi__find_symbol` alone to be asked before each change.
- Claude Code shows an agent only the names of most MCP tools until it looks one up. Galpi asks for its two tools to be [loaded from the start](https://code.claude.com/docs/en/mcp), so their descriptions are in every session. With the server's instructions and the guidance lines above, that is about 1,950 tokens. To have it looked up like the others, set `"alwaysLoad": false` in the `galpi` entry of your config (Claude Code 2.1.287 or later).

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

Use `galpi uninstall` to remove its MCP entries and instructions, or `galpi uninstall --agent codex` to remove those of one agent.

The installer keeps a copy of an existing agent config in `*.galpi-backup` on the first edit. Treat that file like the original config because it may contain tokens. The binary, project index, and config backups have their own paths and can be removed separately.

## Installation errors

| Message | What to check |
| --- | --- |
| `checksum mismatch` | The script stopped before installing a binary. Retry the download. |
| `unsupported system` or `unsupported processor` | Check the platform and architecture listed above. |
| `<agent>: failed: <reason>` | Check that agent's config and try [manual registration](#manual-registration). For example, the installer does not touch a JSON config with comments if the agent reads strict JSON, or a TOML config with CRLF line endings. |
| `gh did not verify the build attestation` | Nothing was installed. The archive is not the one the release workflow built, or `gh` could not reach GitHub. |
| `the downloaded galpi does not run on this machine` | Nothing was installed. Check the platform and architecture listed above, or [build from source](#build-from-source). |
| `another version of galpi rebuilt this index` | Restart the agent, so that its server runs the installed version. |
| `<dir> is not on your PATH` | Call the binary by its full path or add the directory to your shell's `PATH`. Direct MCP registrations use the full path. |
