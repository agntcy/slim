# SLIM CLI Installation

`slimctl` is a command-line tool for managing SLIM Nodes and Controllers. It supports local development, route management, connection monitoring, and direct node access.

## Install

Install `slimctl` with Homebrew on macOS, WinGet on Windows, and the install script on Linux. If you cannot use the script, download the binary from the [GitHub releases page](https://github.com/agntcy/slim/releases).

=== "macOS (Homebrew)"

    ```bash
    brew tap agntcy/slim https://github.com/agntcy/slim.git
    brew trust --tap agntcy/slim
    brew install slimctl
    ```

=== "Linux / macOS (install script)"

    ```bash
    curl -fsSL https://raw.githubusercontent.com/agntcy/slim/main/install.sh | bash
    ```

    The script installs the latest release for your OS and CPU (Linux and macOS, AMD64 and ARM64). On Linux, it selects the `gnu` or `musl` build for you. It puts `slimctl` in `/usr/local/bin` when you run it as root. Otherwise, it uses `~/.local/bin`. Make sure that directory is on your `PATH`.

    To change the install, set a variable on the `bash` side of the pipe:

    | Variable | Effect |
    | --- | --- |
    | `SLIMCTL_VERSION` | Install a specific version, for example `3.5.2`. |
    | `SLIMCTL_INSTALL_DIR` | Install to this directory. |
    | `SLIMCTL_LIBC` | Set to `musl` to force the musl build. |

    ```bash
    curl -fsSL https://raw.githubusercontent.com/agntcy/slim/main/install.sh | SLIMCTL_VERSION=3.5.2 bash
    ```

    !!! note "Put the variable before `bash`"
        A variable placed before `curl` does not reach the script. The script then ignores it.

    !!! tip "macOS"
        On macOS, use Homebrew. Do not install with both methods, or you will have two copies of `slimctl`.

=== "Linux (AMD64, manual)"

    ```bash
    curl -LO https://github.com/agntcy/slim/releases/download/slimctl-v3.5.2/slimctl-linux-amd64-gnu.tar.gz
    tar -xzf slimctl-linux-amd64-gnu.tar.gz
    sudo mv slimctl /usr/local/bin/slimctl
    sudo chmod +x /usr/local/bin/slimctl
    ```

=== "Linux (ARM64, manual)"

    ```bash
    curl -LO https://github.com/agntcy/slim/releases/download/slimctl-v3.5.2/slimctl-linux-arm64-gnu.tar.gz
    tar -xzf slimctl-linux-arm64-gnu.tar.gz
    sudo mv slimctl /usr/local/bin/slimctl
    sudo chmod +x /usr/local/bin/slimctl
    ```

=== "Windows (WinGet)"

    ```powershell
    winget install AGNTCY.slimctl
    ```

## Install from an AI Coding Agent

You can ask an AI coding agent to install `slimctl` for you. The agent must have access to a shell on your machine. Paste this prompt into the agent:

```text
Install slimctl, the SLIM CLI, on this machine.
- macOS: run `brew tap agntcy/slim https://github.com/agntcy/slim.git`, then `brew install slimctl`.
  Before you run `brew trust --tap agntcy/slim`, ask me to approve it.
- Windows: run `winget install AGNTCY.slimctl`.
- Linux: run `curl -fsSL https://raw.githubusercontent.com/agntcy/slim/main/install.sh | bash`.
  If the install directory is not on my PATH, tell me.
When the install is done, run `slimctl version` and show me the output.
```

!!! warning "Trust is your decision"
    `brew trust` tells Homebrew that it can load code from a third-party tap. Do not let the agent run it without your approval.

The steps to start the prompt are different in each agent:

=== "Claude Code"

    Paste the prompt in a Claude Code session. Claude Code asks for your permission before it runs each shell command.

    To skip the agent and run a command yourself, start the line with `!`:

    ```text
    ! brew install slimctl
    ```

=== "Cursor"

    Install the plugin. The `slimctl` plugin gives Cursor an `install-slimctl` skill. The skill knows the correct install steps for your platform.

    1. Open the Plugins panel: **Customize** in the sidebar, or **Settings > Plugins** in some versions.
    2. Add a marketplace from a GitHub repository: `github.com/agntcy/slim`.
    3. Install the `slimctl` plugin from the new marketplace.
    4. In the Agent chat, type: `Install slimctl`.

    Cursor asks you to approve each terminal command before it runs. The skill asks for your approval before `brew trust`.

=== "Codex CLI"

    Paste the prompt in a Codex CLI session. Codex asks you to approve commands, based on your approval mode.

=== "Gemini CLI"

    Paste the prompt in a Gemini CLI session. Gemini CLI asks you to confirm each shell command.

    To run a command yourself, type `!` to switch to shell mode.

=== "Other agents"

    Paste the prompt in any agent that can run shell commands. If your agent cannot run commands, copy the [install commands](#install) for your platform and run them yourself.

## Building from Source

**Prerequisites**: [Rust toolchain](https://rustup.rs/) (the workspace pins a specific version via `rust-toolchain.toml`)

```bash
# From repository root
cargo build -p agntcy-slimctl --release

# Binary location: target/release/slimctl
```

Or run directly without installing:

```bash
cargo run --bin slimctl -- help
```

## Verify Installation

```bash
slimctl version
```

## Configuration

`slimctl` reads its configuration from:

- `$HOME/.slimctl/config.yaml`
- `./config.yaml` (current directory)
- Via `--config` flag

An example `config.yaml` for connecting to a Controller:

```yaml
endpoint: "127.0.0.1:46358"
connect_timeout: "10s"
request_timeout: "10s"
tls:
  insecure: false
  ca_source:
    type: file
    path: "/path/to/ca.pem"
  source:
    type: file
    cert: "/path/to/client.pem"
    key: "/path/to/client.key"
```

## Next Steps

- [Command Reference](./reference/index.md) — Full reference for all `slimctl` commands
- [SLIM Controller Overview](../controller/index.md) — Learn how the Controller manages SLIM nodes
