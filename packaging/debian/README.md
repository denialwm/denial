# Debian package adapter

Build the Debian 13 and Ubuntu 24.04-compatible runtime packages with:

```sh
tools/denial-pc debian-package
```

The adapter consumes the shared, GLIBC 2.39-gated runtime staging tree. It
does not compile on or inspect the target distribution. `dpkg-deb` only adds
Debian control metadata; the builder extracts both resulting packages and
proves that every installed payload byte and mode matches the shared tree.
Outputs are written below `$XDG_CACHE_HOME/denial/pc-build/packages/` by
default. `DENIAL_TARGET_ARCH=aarch64` cross-builds the ARM64 packages on an
x86-64 machine.

The two required desktop packages are `denial-flutter-engine` and `denial`.
`denial-plugin-manager` is an optional third package for plugin development and
installation; it carries the Dart that Denial's engine was built with. Clean
Debian package installation, reinstall, configuration preservation, and a
real GDM session are recorded in [VALIDATION.md](VALIDATION.md).

Signed releases publish the packages for both architectures in the APT repository
at `https://packages.denialwm.org/apt`, suites `trixie` and `noble`; see
[Install Denial](../../docs/INSTALL.md). The `.deb` files and adjacent `.sig`
files are also attached to the GitHub Release. Import `denial-repo-key.asc`, then
verify a direct download with `gpg --verify PACKAGE.sig PACKAGE` before
installation.
