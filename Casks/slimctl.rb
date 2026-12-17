cask "slimctl" do
  version "3.6.0"

  if Hardware::CPU.intel?
    sha256 "3bd46eb40e6e3af0cf7eb3bee4dc02c0981bf37c8de109f1a838223b5f4b1f25"
    url "https://github.com/agntcy/slim/releases/download/slimctl-v3.6.0/slimctl-darwin-amd64.tar.gz"
  else
    sha256 "9e8021c681f1e1f6c329543f9dbec0bf51c357436ffeadfdb86e458ecb450594"
    url "https://github.com/agntcy/slim/releases/download/slimctl-v3.6.0/slimctl-darwin-arm64.tar.gz"
  end

  name "slimctl"
  desc "A CLI tool for managing SLIM Devices"
  homepage "https://github.com/agntcy/slim"

  binary "slimctl"

  postflight_steps do
    set_permissions "slimctl", "+x", recursive: false
    run "/usr/bin/xattr", args: ["-dr", "com.apple.quarantine", "{{staged_path}}/slimctl"]
  end
end
