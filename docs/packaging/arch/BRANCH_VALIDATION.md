# Trusted-branch candidate validation

Every trusted push to remote `dev` or `main` runs
`.github/workflows/branch-validation.yml`. Pull requests and forks never
trigger the owner-operated builder.

`dev` is the first complete integration gate. It builds, tests, packages, and
independently verifies an installable development candidate, the Arch
packages for x86-64 and aarch64, within about ten minutes. That candidate
uses package release `0` and is explicitly ineligible for signing or
publication. Its Rust is built for speed (`compile_mode=fast-release`: the development
profile of `tools/lib/denial-architecture.sh`, no LTO, incremental, eight
codegen units), it skips the Debian, RPM and Alpine archives, and
a push whose changes since the last built, green `dev` commit touch only
files no build, test or audit step reads (most of `docs/`, the phone package
workflow and tools) reuses that validation without building.

A push to `main` builds nothing. A GitHub-hosted authorization job accepts
only a two-parent merge whose tree is exactly its validated `dev` parent,
whose first parent is the previous `main`, and whose `dev` commit has a
successful push validation. Before a release, `tools/denial-builder validate`
dispatches the production build on `main`, which has three gates. The same
authorization runs first. The owner-operated runner then independently
performs the production build from that exact `main` commit, with
release-mode Flutter AOT and Rust artifacts and every package format. A separate hosted job verifies the resulting unsigned
production candidate. Finally, GitHub-hosted jobs rehearse the release-only
Alpine path: Ubuntu 24.04 promotes the exact candidate under the no-build
guard using disposable version metadata, then a root Arch container signs the
three APKs with an ephemeral key and runs the same metadata, OpenPGP, and Alpine
dependency verifier used by publication. No rehearsal artifact is published.

The version is deliberately still undecided at this point. Only after the
production candidate is green may a maintainer choose and sign a
`vMAJOR.MINOR.PATCH` tag on that exact commit. The tag workflow downloads the
retained `main` candidate, changes only tag-derived package metadata, installs
the tag-derived runtime version file, proves that every compiled payload is
unchanged, and then signs and publishes it. It performs no compilation.

## Build boundary

For either trusted branch, the owner-operated x86-64 runner:

1. checks out the exact pushed commit in a fresh ephemeral workspace;
2. audits committed inputs and qualifies the builder;
3. bootstraps the pinned Flutter and Rust toolchains;
4. builds or reuses the native release Flutter Engine from the exact locked
   Denial Flutter fork commit and its upstream Skia commit;
5. builds the release Flutter integration bundle;
6. runs the Dart-only SDK tests, first-party plugin and Plugin Manager checks,
   release-path Rust compositor tests, and the Flutter tool's non-pausing
   adapter tests, from a worktree in the background beside the package
   builds (`tools/test-denial-candidate-source`);
7. builds and internally validates the two required runtime packages and the
   optional Plugin Manager package as Arch archives, and on `main` also as
   Debian, RPM, and Alpine archives, without the paused legacy
   UI-development package;
8. records package metadata, host inputs, checksums, toolchain versions, and
   build logs;
9. uploads the unsigned candidate artifact; and
10. cross-builds the same three packages for aarch64 (Arch, and on `main`
    also Debian and RPM archives), then records and uploads them as a second
    unsigned candidate.

The aarch64 build reruns steps 3, 4, 5 and 7 with `DENIAL_TARGET_ARCH=aarch64`
from a worktree of the same commit, in the background while the x86-64 steps
run (`tools/build-denial-aarch64-candidate`), with its own build and Rust
target folders, using the same tools against the Arch Linux ARM root in
`/srv/denial-builder/sysroot/aarch64`. That root is a pacman root of
`packaging/aarch64-sysroot.packages` and their dependencies: `tools/denial-builder`
brings it to the live Arch Linux ARM repositories with `tools/alarm-sysroot`,
as root on the builder, before it arms the runner, and arms nothing when that
fails. The runner only reads it. Its engine is the locked aarch64 engine
in `prebuilt/flutter-engine/linux-arm64-release`. Nothing runs on aarch64:
the tests stay x86-64 only, and there is no aarch64 Alpine or Nix output. Its
provenance records the build machine and a digest of the packages installed
in the root it linked against.

Routine branch validation does not build debug/profile engines or run the
development-engine Flutter shell/widget suite. Those remain separately
authorized scopes. A release-only source-lock refresh records the actual
older debug/profile input identities in the paused UI-development manifest;
it does not claim those retained binaries came from the new release lock.

A separate GitHub-hosted Arch job downloads both artifacts and independently
checks, through `tools/verify-denial-candidate`, their source identity,
checksums, every archive (on `main` twelve x86-64 and nine aarch64), package ownership
metadata, engine ABI dependencies, version bounds, and required runtime and
development payloads. The candidate also contains separately hashed neutral
and Alpine-adapted staging trees, so the verifier compares every APK file and
mode with the exact post-`gcompat`/`patchelf` payload.

For `main`, two additional hosted jobs, beside that verification job, execute
the actual APK promotion script on Ubuntu 24.04, including its Bubblewrap/AppArmor setup, and execute
the actual final APK publication verifier as root. They use the synthetic
local tag `v0.0.0` and a one-day disposable signing key, so the release-only
mechanics are proven before a public version tag exists.

The CachyOS host does not need to boot Alpine. `tools/package-denial-apk`
verifies a pinned official Alpine 3.24.1 minirootfs, enters it through rootless
Bubblewrap, installs declared build dependencies, then disables networking
while `abuild` compiles the two small musl bridges and assembles the APKs.

The artifacts are named:

```text
denial-dev-validated-candidate-RUN_ID
denial-main-validated-candidate-RUN_ID
```

Their policy fields are:

| Branch | Artifact class | Build policy | Package release | Signing |
| --- | --- | --- | ---: | --- |
| `dev` | `development-test-candidate` | Development | `0` | Ineligible |
| `main` | `production-release-candidate` | Production | `0` | Eligible only after signed-tag promotion |

Both record `publication_authorized=false`,
`signature_status=unsigned`, and the exact source and workflow identity.
Only `main` records `release_signing_eligible=true`. The release workflow
refuses a `dev` artifact even when it was built from an identical source tree.

## Development and main flow

The self-hosted runner is ephemeral. Arm one job immediately before each
`dev` push that changes build inputs:

```sh
tools/denial-builder install

tools/denial-builder arm
git push origin dev

# After dev is green, merge the exact validated dev tree into main without
# squashing or rebasing. The merge needs no runner: it builds nothing.
```

The builder host must run on mains power: on battery its power profile caps
the CPU and a validation takes twice as long.

`install` creates the credential-free persistent engine cache under
`/srv/denial-builder/cache/flutter-engine` and configures the root-owned Nix
daemon with Denial's public Cachix URL and signing key. The workflow populates
the engine cache from the committed fork source lock. The runner validates or
provisions an exact, detached Flutter/Skia projection; it never inherits an
editable source checkout. Exact artifact hits are checksum-verified no-ops,
while compatible build outputs and locked projections may still be reused.
## Nix packages

Main's Nix packages and checks (`.#denial`, `.#denial-unstable`, the engine,
and the lock, module, engine-cache and path contracts) build in their own
workflow, `.github/workflows/nix-cache.yml`, on the same builder, which
pushes the exact output paths to the public Denial Cachix cache. Nothing
starts that workflow by itself, because it costs 15 to 24 minutes of the
builder's CPU: run it by hand, on main, with `tools/denial-builder
nix-cache`, which arms a runner and watches it. It does not gate a release;
`tools/denial-builder release` only notes when the tagged commit has no
green Nix run. Until one runs, Nix users build Denial themselves. Every push
still evaluates the flake and builds the lock and module checks on a hosted
runner. Fix a failed Nix run on `dev` like any other failure. While it
runs, its runner keeps `arm` from registering another.

The Cachix write token is a repository Actions secret available only inside
the disposable Nix job. The workflow realizes its Cachix CLI from the flake's
locked Nixpkgs input and passes that exact executable to the pinned action; it
does not depend on the action's mutable remote installer expression.

Test the downloadable development artifact when a change warrants a live
session check. Do not repair a failed `main` production build directly on
`main`; fix it on `dev`, prove the fix there, and promote it again.

Either branch can also be built and watched through the controller. Both
commands arm a fresh one-job runner:

```sh
tools/denial-builder validate-dev
tools/denial-builder validate
```

After a workflow finishes, remove any unexpected remaining registration with:

```sh
tools/denial-builder cancel
```

## Release boundary

Do not choose a public version merely to obtain a production build. A green
`main` production candidate, built by `tools/denial-builder validate`, is the
versionless release decision point.

After choosing and pushing a clean signed tag on that exact commit, run:

```sh
tools/denial-builder release vMAJOR.MINOR.PATCH
```

This controller does not arm the builder. `.github/workflows/release.yml`
resolves the successful exact-commit `main` dispatched run, promotes its retained
payloads to tag-derived `pkgver`/`pkgrel` metadata, verifies payload identity,
signs in the protected `release-signing` environment, independently verifies
the signed repository and direct APK downloads, and publishes only after every
release gate passes. Alpine promotion consumes the already adapted payload and
runs only `abuild rootpkg` under the no-compilation guard; no bridge or Denial
binary is rebuilt.
