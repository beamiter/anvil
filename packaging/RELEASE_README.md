# anvil relocatable Linux bundle

This archive contains a prebuilt `anvil` binary plus its desktop entry, shell
integrations, example workflows, documented configuration, and welcome notebook.
It installs only into the current user's XDG directories; root access is not
required. Existing configs are adopted unchanged. Later installs compare the
bundled fields with `.config.toml.installed-defaults`; only template field
changes cause a private backup and replacement. Value changes keep your config.
Use `--no-config` to skip configuration updates.

The archive is relocatable before installation, but it is not statically linked
or self-contained; the compatible GTK/libadwaita runtime libraries below
must already exist on the target system.

## Runtime requirements

A graphical Linux desktop with GTK 4 and libadwaita libraries is
required. Optional integrations include `notify-send`, OpenSSH, and an AI
provider configured through environment variables.

The optional `-noble-gtk` archive carries an application-local GTK runtime.
GTK uses Cairo automatically on software Xorg with llvmpipe. This archive
requires amd64 Ubuntu Noble with the matching stock `libgtk-4-1` and
`libgtk-4-common` versions. The installer verifies both package versions, the
runtime checksum and the application-local library path before replacing the
executable. GTK modules and other dependencies use the installed system
libraries. Rebuild this archive against a newer Noble GTK base when it changes.

Build this optional archive from a system-linked Release and a matching
downstream `libgtk-4-1` .deb whose version ends in `+jterm` plus its revision.
Set `JTERM_GTK_X11_DEB` to that file when running
`scripts/package-release.sh`. The build uses `dpkg-deb`, `readelf` and
`patchelf`. The archive includes GTK's copyright notice. Distributors of the
optional archive must provide the corresponding GTK source alongside it.

## Verify, extract, and install

From the directory containing the downloaded archive and checksum:

```bash
sha256sum --check anvil-*.tar.gz.sha256
tar -xzf anvil-*.tar.gz
cd anvil-*/
./install.sh
```

The extracted `./uninstall.sh` removes the binary and installed assets while
preserving configuration and state by default. Add `--purge-config` only when
those user files should also be removed.

A running Anvil process keeps the executable and GTK libraries it already
loaded. After upgrading or returning to the standard system-GTK bundle, exit
Anvil normally and open it again to use the updated installation.

After installation:

```bash
anvil --doctor
anvil --doctor --json
anvil --check-config
anvil --safe-mode
anvil
```

For support, `anvil-support-bundle [OUTPUT_DIRECTORY]` creates a privacy-preserving
archive that excludes configuration contents, terminal history/output, and secret
values. In-app settings use revision-checked atomic writes and two rotating backups;
`anvil --restore-config-backup` restores the newest valid one while preserving the
replaced file.

The installer writes the binary to `~/.local/bin/anvil` and assets beneath
`${XDG_DATA_HOME:-$HOME/.local/share}`. Add `~/.local/bin` to `PATH` when needed.

## BUILDINFO scope

`share/doc/anvil/BUILDINFO` describes the packaging context: the declared version
and target, archive timestamp, packaging checkout commit, and `rustc` found on
the packager's PATH. It is not proof of the prebuilt binary's source revision or
build compiler. The binary is copied as supplied, not inspected for provenance.
With an explicit TARGET, packaging without an available compiler records
`rustc=unknown` and emits a warning. The existing five metadata keys are retained.

## Durable Eva handoff build profile

Normal Cargo defaults include `shared-terminal` and `eva-handoff-recovery`.
The ordinary source installer, `make build`, `make package`, `make run`, and
tagged release builds therefore retain Eva operation-to-task associations and
wait for Workspace Save acknowledgement. This does not enable the Agent Tasks
setting, approve a request, start a Provider, or change owner/admission policy.

The explicit legacy compatibility profile is
`cargo build --no-default-features --features shared-terminal --locked`; its
in-memory Eva draft path does not provide restart-safe handoff acknowledgement.
Default production and explicit compatibility profiles require separate adapter
tests. Prebuilt `--binary` installation and `package-release.sh` do not rebuild
or certify input features: retain the actual Cargo artifact receipt. Nix-built
binaries require their Nix runtime closure; portable archives require a system
GTK toolchain.
