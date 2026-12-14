---
name: install-slimctl
description: Install and verify slimctl, the SLIM CLI. Use when the user asks to install, set up, or update slimctl, or when a `slimctl` command is not found.
---

# Install slimctl

Install `slimctl` with one method for each platform. Do not use other methods.

## 1. Detect the platform

Run `uname -sm` on macOS and Linux. On Windows, use PowerShell.

## 2. Install

### macOS (Homebrew)

```bash
brew tap agntcy/slim https://github.com/agntcy/slim.git
brew trust --tap agntcy/slim
brew install slimctl
```

`brew trust` lets Homebrew load code from a third-party tap. **Ask the user to approve it before you run it.** Do not run it without approval.

### Windows (WinGet)

```powershell
winget install AGNTCY.slimctl
```

### Linux

Download the binary for the CPU from the [GitHub releases page](https://github.com/agntcy/slim/releases). Use the `slimctl-linux-amd64-gnu.tar.gz` file for `x86_64` and the `slimctl-linux-arm64-gnu.tar.gz` file for `aarch64`.

```bash
tar -xzf slimctl-linux-<arch>-gnu.tar.gz
sudo mv slimctl /usr/local/bin/slimctl
sudo chmod +x /usr/local/bin/slimctl
```

## 3. Verify

```bash
slimctl version
```

Show the output to the user. If the command is not found on Windows, tell the user to open a new terminal. WinGet adds `slimctl` to `PATH` for new terminals only.

## 4. Next steps

- To start a local SLIM node, run `slimctl slim start`.
- For all commands, see https://agntcy.github.io/slim/slim/components/cli/reference/.
