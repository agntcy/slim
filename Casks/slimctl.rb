cask "slimctl" do
  version "3.6.1"

  sha256 "1b5a70234e7883be2d2c97d3782d553f12ca72ced7cc05e9bff0237f6a3df512"
  url "https://github.com/agntcy/slim/releases/download/slimctl-v3.6.1/slimctl-darwin-arm64.tar.gz"

  name "slimctl"
  desc "A CLI tool for managing SLIM Devices"
  homepage "https://github.com/agntcy/slim"

  depends_on arch: :arm64

  binary "slimctl"

  postflight_steps do
    set_permissions "slimctl", "+x", recursive: false
    run "/usr/bin/xattr", args: ["-dr", "com.apple.quarantine", "{{staged_path}}/slimctl"]
  end
end
