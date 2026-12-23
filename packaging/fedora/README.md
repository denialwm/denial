# Fedora package adapter

Build the Fedora runtime packages with:

```sh
tools/denial-pc fedora-package
```

The RPM spec consumes the same GLIBC 2.39-gated staging tree as the Debian
adapter. ELF stripping, debug splitting, build-id links, and post-build binary
rewrites are disabled. The builder extracts both RPMs and proves that every
installed payload byte and mode matches the shared tree.
Outputs are written below `$XDG_CACHE_HOME/denial/pc-build/packages/` by
default. `DENIAL_TARGET_ARCH=aarch64` cross-builds the ARM64 packages on an
x86-64 machine.

The two required desktop packages are `denial-flutter-engine` and `denial`.
`denial-plugin-manager` is an optional third package for plugin development and
installation; it carries the Dart that Denial's engine was built with. Clean
Fedora installation, reinstall, configuration preservation, and a real GDM
session are recorded in [VALIDATION.md](VALIDATION.md).

Signed releases publish the RPMs in the DNF repositories of every release that
`tools/lib/denial-fedora-releases.sh` lists, now Fedora 44 and 45. All of them
get the same packages: the Fedora 44 repository holds the files, and the later
ones are signed metadata that points at them.

To add a Fedora release, first install the published packages on it in a
container. When every dependency resolves, add the release to that list and to
`install.sh`. Drop a release the same way; the packages then move to the next
one in the list.

The RPMs and adjacent `.sig` files are also attached to the GitHub Release.
Import `denial-repo-key.asc`, then verify a direct download with
`gpg --verify PACKAGE.sig PACKAGE` before installation.
