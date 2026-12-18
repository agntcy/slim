---
name: install-slimctl
description: Install and verify slimctl, the SLIM CLI. Use when the user asks to install, set up, or update slimctl, or when a `slimctl` command is not found.
---

# Install slimctl

Install `slimctl` with one method for each platform. Do not use other methods.

## 1. Detect the platform

Run `uname -s` on macOS and Linux. On Windows, use PowerShell.

Then check if `slimctl` is already installed:

```bash
command -v slimctl
```

If it is, tell the user where it is and ask if they want to continue. Do not install a second copy.

## 2. Install

### macOS (Homebrew)

```bash
brew tap agntcy/slim https://github.com/agntcy/slim.git
brew trust --tap agntcy/slim
brew install slimctl
```

`brew trust` lets Homebrew load code from a third-party tap. **Ask the user to approve it before you run it.** Do not run it without approval.

On macOS, use Homebrew only. Do **not** run the install script on macOS. If you use both methods, the user gets two copies of `slimctl`.

Homebrew covers Apple silicon only. If `uname -m` prints `x86_64`, there is no prebuilt binary: install with `cargo install agntcy-slimctl` instead.

### Windows (WinGet)

```powershell
winget install AGNTCY.slimctl
```

### Linux (install script)

```bash
curl -fsSL https://raw.githubusercontent.com/agntcy/slim/main/install.sh | bash
```

The script detects the CPU (AMD64 or ARM64) and the C library (`gnu` or `musl`). It installs the latest release. It puts `slimctl` in `/usr/local/bin` when it runs as root. Otherwise, it uses `~/.local/bin`.

Optional settings. Put each variable before `bash`, not before `curl`. A variable before `curl` does not reach the script.

| Variable | Effect |
| --- | --- |
| `SLIMCTL_VERSION` | Install a specific version, for example `3.5.2`. |
| `SLIMCTL_INSTALL_DIR` | Install to this directory. |
| `SLIMCTL_LIBC` | Set to `musl` to force the musl build. |

```bash
curl -fsSL https://raw.githubusercontent.com/agntcy/slim/main/install.sh | SLIMCTL_VERSION=3.5.2 bash
```

If the script prints a warning that the install directory is not on `PATH`, tell the user. Show them the `export PATH=...` line from the warning. Do not edit their shell profile without their approval.

Do not use `sudo` unless the user asks for it.

#### Fallback: manual download

Use this only if the script cannot run, for example when `curl` or `tar` is missing. Download the binary for the CPU from the [GitHub releases page](https://github.com/agntcy/slim/releases). Use the `slimctl-linux-amd64-gnu.tar.gz` file for `x86_64` and the `slimctl-linux-arm64-gnu.tar.gz` file for `aarch64`.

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
