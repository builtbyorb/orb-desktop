# Orb Desktop

Orb Desktop is a Rust companion service for Linux hosts managed from [Orb](https://github.com/builtbyorb/orb-app). The service listens on a private Unix socket under `$XDG_RUNTIME_DIR`. It reports its version and manages desktop containers shared with Pip under the SSH account.

## Install and update

Find the Orb client and Orb Desktop installation instructions in [orb-lib](https://github.com/builtbyorb/orb-lib#readme).

Open a server’s SSH connection screen in Orb and choose **Install Orb Desktop**. The first install needs Python 3 and a running systemd user manager on the host. Orb installs the binary at `~/.local/bin/orb-desktop` and starts `orb-desktop.service` as the SSH account. The host needs access to GitHub Releases. Use Orb’s **Desktops** page to list, create, start, and open sessions. Orb Desktop 0.1.1 or newer is required for these desktop actions.

Use **Update Orb Desktop** in Orb or run:

```sh
~/.local/bin/orb-desktop --update
```

The updater streams the release asset into a staging file, checks its size and SHA-256 digest, and restarts the management service. It restores the previous binary if activation fails. Pip’s Podman desktops run separately and the installer and updater issue no container stop or restart commands. A host without a persistent systemd user session may need lingering enabled by its administrator.

For a private release repository, place a GitHub token limited to this repository with **Contents: Read** in `${XDG_CONFIG_HOME:-$HOME/.config}/orb-desktop/github-token` on the host and set its file mode to `600`. Orb reads it through the installer on the host. The token is never passed from the phone or forwarded to asset download hosts.

## Service and releases

- `GET /health` reports the running version.
- `GET /desktops` returns container inventory for the existing Pip desktop label.
- Orb uses the SSH connection for desktop management and the interactive viewer. New sessions use the same Podman Webtop image and desktop naming as Pip, and their Webtop endpoint is bound to the host loopback interface.
- `orb-desktop --status` shows the installed binary version and whether the management service is responding at that version.

The release workflow builds x86_64 and ARM64 Linux binaries when a matching `v<version>` tag is pushed. Local builds use `cargo build --locked --release`.
