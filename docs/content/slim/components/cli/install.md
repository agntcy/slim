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

    The cask covers macOS on Apple silicon (`arm64`). There is no Intel macOS build, use [Building from Source](#building-from-source) instead.

=== "Linux / macOS (install script)"

    ```bash
    curl -fsSL https://raw.githubusercontent.com/agntcy/slim/main/install.sh | bash
    ```

    The script installs the latest release for your OS and CPU (Linux on AMD64 and ARM64, macOS on Apple silicon). On Linux, it selects the `gnu` or `musl` build for you. It puts `slimctl` in `/usr/local/bin` when you run it as root. Otherwise, it uses `~/.local/bin`. Make sure that directory is on your `PATH`. On Intel Macs, it stops with an error, because there is no Intel macOS build.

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

## Add slimctl to Your Agent Harness

You can add `slimctl` to your agent harness, such as Claude Code, Cursor, Codex CLI, or Gemini CLI. `slimctl` is available as a plugin for each of these tools. The plugin adds one skill, `install-slimctl`. With this skill, your agent knows how to install and check `slimctl` on your system.

After you add the plugin, ask the agent to install `slimctl`. The agent uses the same methods as above: Homebrew on macOS, WinGet on Windows, and the install script on Linux. When the install is done, it runs `slimctl version` to check it.

The agent runs shell commands on your machine, so it asks for your approval first. This includes `brew trust`, which lets Homebrew load code from a third-party tap. Read each command before you approve it.

=== "Claude Code"

    1. In the terminal, add the marketplace and install the plugin:

        ```bash
        claude plugin marketplace add agntcy/slim
        claude plugin install slimctl@agntcy-slim
        ```

        You can also do this in a Claude Code session with `/plugin`.

    2. In a Claude Code session, type: `Install slimctl`.

    Claude Code asks for your permission before it runs each shell command.

=== "Cursor"

    1. Open the Plugins panel: **Customize** in the sidebar, or **Settings > Plugins** in some versions.
    2. Add a marketplace from a GitHub repository: `github.com/agntcy/slim`.
    3. Install the `slimctl` plugin from the new marketplace.
    4. In the Agent chat, type: `Install slimctl`.

    Cursor asks you to approve each terminal command before it runs.

=== "Codex CLI"

    1. In the terminal, add the marketplace and install the plugin:

        ```bash
        codex plugin marketplace add agntcy/slim
        codex plugin add slimctl@agntcy-slim
        ```

        You can also install the plugin from the `/plugins` browser in a Codex session.

    2. Start a new Codex session. Then type: `Install slimctl`.

    Codex asks you to approve commands, based on your approval mode.

=== "Gemini CLI"

    Gemini CLI uses extensions instead of plugins. The `slimctl` extension adds the same `install-slimctl` skill.

    1. In the terminal, install the extension:

        ```bash
        gemini extensions install https://github.com/agntcy/slim
        ```

        Gemini CLI copies the whole repository, so the install is large.

    2. Start a new Gemini CLI session. Then type: `Install slimctl`.

    Gemini CLI asks you to confirm each shell command.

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

You can also install the published crate with `cargo install agntcy-slimctl`.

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
