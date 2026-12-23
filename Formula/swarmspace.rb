class Swarmspace < Formula
  desc "Run parallel coding agents in isolated workspaces with a merge queue"
  homepage "https://github.com/derens99/swarmspace"
  url "https://codeload.github.com/derens99/swarmspace/tar.gz/refs/tags/v0.1.0"
  sha256 "c4c7dc5e04c71cc5f7dceb02ed0f664ea78132f07b5d188e7a226b070ec7be49"
  license any_of: ["MIT", "Apache-2.0"]
  head "https://github.com/derens99/swarmspace.git", branch: "main"

  depends_on "rust" => :build

  def install
    system "cargo", "install", "--locked", "--root", prefix, "--path", "crates/swarm-cli"
  end

  test do
    output = shell_output("#{bin}/swarm --version")
    assert_match "swarm ", output
    assert_equal version.to_s, output.split[1] unless build.head?
  end
end
