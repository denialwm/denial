# Owner-operated x86-64 builder

Denial's builder takes one trusted job at a time and never runs pull requests.
It is build capacity the maintainer controls, not an independent trust domain.

## The builder

Since December 2026 the builder is an x86-64 virtual machine on Google Cloud
that exists only while a job needs it. Branch validation, the Nix cache build,
builder qualification and the phone packages each begin with
[`gcp-builder-start`](../../../.github/actions/gcp-builder-start/action.yml) and
end, also after a failure, with
[`gcp-builder-stop`](../../../.github/actions/gcp-builder-stop/action.yml):

1. The hosted job signs in to Google Cloud through Workload Identity Federation,
   so no cloud key is stored in GitHub, and mints a short-lived GitHub App token.
2. It stops the machine if it still runs, removes stale runner registrations,
   and sets the machine type from the workflow's variable:
   `DENIAL_GCP_MACHINE_DEV`, `DENIAL_GCP_MACHINE_MAIN`, `DENIAL_GCP_MACHINE_NIX`
   or `DENIAL_GCP_MACHINE_PHONE` in the `denial-builder` GitHub environment.
   Each is a comma-separated list: when a type is unavailable, the next is
   tried.
3. It passes a one-time runner registration token and the ARM64 package list to
   the machine and starts it. A root service there updates the Arch Linux ARM
   root the ARM64 packages link against, then registers one ephemeral runner.
   When the runner is online, the token is removed from the machine's metadata.
4. The build job runs on it, and the stop job shuts the machine down.

Nothing has to be armed by hand: push, or dispatch a workflow with
`tools/denial-builder`. The workflows share this one machine and each start
begins with a clean restart, so let one finish before starting another.

## The manual fallback host

Until then the builder was a laptop of the maintainer's, armed by hand before
each job. `tools/denial-builder` can still use it, or another host named by
`DENIAL_BUILDER_SSH`: with `DENIAL_BUILDER_ARM_LOCAL=1` a command that
dispatches a workflow first arms a runner there over SSH. The default target is
the operator's private address `192.168.1.18`. No runner waits online there
between jobs.

That machine has:

- CachyOS, an Arch-compatible x86-64 host;
- an AMD Ryzen AI 9 HX 370 with 12 cores and 24 threads;
- 30 GiB physical RAM and 30 GiB zram;
- a 512 GB NVMe drive: a 192 GiB Btrfs system partition, the rest for the
  lab's install targets; branch validation needs 40 GiB free on it;
- Btrfs storage below `/srv`;
- the Nix store in its own Btrfs subvolume, `@nix` on `/nix`, so the snapper
  snapshots of `/` taken around pacman runs never hold store paths that
  garbage collection removed. Each branch's newest validated Nix build stays
  a GC root under `/srv/denial-builder/cache/nix-roots/`, so collecting
  garbage keeps what the next run would otherwise rebuild;
- synchronized time and an NVMe health log with no media errors.

The host operating system of neither builder is the future release build
authority. Stage 2 must build in a recreated clean Arch environment with
declared inputs. This host cross-builds the AArch64 packages, as the virtual
machine does; cross-building does not create native AArch64 release evidence.

## Runner architecture

The versioned implementation is in
[`packaging/arch/runner`](../../../packaging/arch/runner/README.md), operated through
`tools/denial-builder`.

The installed boundary is:

- a locked `denial-builder` system account with `/usr/bin/nologin`;
- no supplementary groups and no noninteractive sudo access;
- root-owned runner parents and a fresh, user-writable `current` instance;
- a root-owned Nix daemon configured with only Denial's public Cachix URL and
  signing key, and the shared engine compiler cache as a sandbox path; the
  runner remains an untrusted Nix user;
- GitHub Actions runner `2.338.2`, downloaded from the official release and
  verified against SHA-256
  `baebf204307bac6193480852732f0aba2ae97b6c5597c244f4d5558390147c40`;
- a static systemd service that cannot be enabled at boot;
- an ephemeral, repository-scoped registration with the extra label
  `denial-builder`;
- a service sandbox with no capabilities, no privilege escalation, no host
  home-directory access, a read-only host filesystem, private devices and
  temporary storage, one disposable writable runner directory, and one
  credential-free persistent build-cache root;
- automatic deletion of the writable instance when the one job exits.

The production package-signing key must never be copied to a builder.
Builds produce unsigned candidates, hashes, and evidence. Signing and
publication are separate operations.

Neither builder stores a GitHub PAT or Cachix credential. The virtual machine
gets its registration token as described above. For the fallback host,
`tools/denial-builder arm` requests a short-lived repository registration
token through the operator workstation's authenticated `gh` session, passes
it over SSH, and starts one runner. GitHub supplies the cache-scoped
`CACHIX_AUTH_TOKEN` repository secret to an authorized job. Both credentials
disappear with the writable instance.

## Trigger policy

Jobs accepted by the builder are deliberately narrow:

- owner-pushed `dev` and trusted `main` pushes, or explicit manual dispatch,
  during branch validation;
- manual dispatch for builder qualification and the Nix cache;
- manual dispatch, or a push to `main` of a repository the phone packages are
  built from, for the phone packages;
- never `pull_request`, `pull_request_target`, or fork code;
- never a job whose workflow revision has not been reviewed by the operator.

The repository currently enforces read-only default `GITHUB_TOKEN`
permissions, forbids Actions from approving pull requests, and requires every
referenced action to use a full commit SHA. The qualification workflow uses no
external action.

The repository is public. Repository rules, environment protection, action
pinning, and organization account security remain operator controls to review
whenever the release workflow or maintainer set changes. The ephemeral runner
boundary does not replace those controls.

## Host prerequisites

The host provides:

```text
aarch64-linux-gnu-gcc
actionlint
base-devel
devtools
git
jq
libarchive
nix
zstd
gnupg
namcap
diffoscope
bubblewrap
binutils
dpkg
patchelf
pax-utils
clang
lld
bpf
libclc
spirv-llvm-translator
python-ply
ninja
cmake
pkgconf
rustup
rpm-tools
shellcheck
nvme-cli
glib2-devel
```

The aarch64 packages link against an Arch Linux ARM root at
`/srv/denial-builder/sysroot/aarch64`, root-owned and read-only for the runner.
It is a pacman root (`tools/alarm-sysroot`, list in
`packaging/aarch64-sysroot.packages`). The virtual machine brings it to the live
Arch Linux ARM repositories each time it starts, before it registers a runner.
On the fallback host every `tools/denial-builder` command that arms a runner
does so first over SSH, and `tools/denial-builder sysroot` does only that. The
builder needs `pacman`, `bsdtar`, `gpg`, `curl` and `setpriv` for it; nothing
from the ARM packages runs, pacman's scriptlets, hooks and ldconfig included.

These host packages qualify the builder and produce trusted-branch
candidates. The `main` candidate supplies the exact compiled payloads later
promoted into public-beta packages. They are not the Stage 2 dependency
closure.
Compositor and Flutter build dependencies ultimately belong in the recreated
clean environment, not in undocumented ambient host state.

Do not add `NOPASSWD: ALL`. A future clean-chroot build may need a narrowly
scoped root-owned helper, but that helper does not exist yet and must be
reviewed independently.

## Operation

Install or update the pinned configuration of the fallback host:

```sh
tools/denial-builder install
```

The installer creates `/srv/denial-builder/cache` for the locked builder
account and confines the service so this credential-free cache root is its
only persistent writable state outside the disposable runner. Verified
Flutter artifacts, Cargo/Pub dependencies, Rust targets, and compatible engine
build outputs may survive jobs. Each ephemeral job resolves Flutter and Skia
from the exact commits in `SOURCE_LOCK.json`, validating any retained detached
projection before use; no cached source checkout is editable or authoritative.
A matching verified artifact entry skips the engine build entirely.
A separately checksum-verified Alpine minirootfs archive may survive below
`/srv/denial-builder/cache/alpine`; each job re-extracts it into disposable
storage and installs its declared APK build dependencies afresh.

The installer also adds a root-owned Nix configuration fragment containing
only Denial's public Cachix URL and signing key,
`/var/cache/denial-nix-ccache` as a sandbox path, and `log-lines = 200`, so a
failed build shows enough of its log without streaming every build log. Nix builds share that
directory (group `nixbld`, 40 GB): the engine derivation compiles through
ccache when it is present, so a Flutter or Skia commit recompiles only what it
changed instead of the whole engine. The unprivileged runner cannot reach it;
only the Nix build users can. The unprivileged runner can
ask the Nix daemon to realize immutable store paths, but it cannot change the
daemon configuration or install a post-build hook. CI uploads only the
explicit Denial outputs recorded by the Nix build. The Cachix CLI itself is
realized from the flake's locked Nixpkgs input and supplied directly to the
pinned action, avoiding its remote installer expression.

Audit the fallback host as the unprivileged runner account:

```sh
tools/denial-builder doctor
```

Dispatch the qualification workflow and watch it to completion:

```sh
tools/denial-builder qualify
```

Every trusted push starts the branch-validation workflow. Development work is
proven first:

```sh
git push origin dev
```

After that exact `dev` tree is green, merge it into `main`. The hosted
authorization gate checks the merge, which builds nothing. The fresh production
build from `main` runs when `tools/denial-builder validate` dispatches it before
a release.

Either branch build can also be dispatched and watched manually:

```sh
tools/denial-builder validate-dev
tools/denial-builder validate
```

Its unsigned artifact and independent verification boundary are documented in
[`BRANCH_VALIDATION.md`](BRANCH_VALIDATION.md).

Only after the `main` production candidate has passed may a version be chosen
and signed. The public-beta release controller is:

```sh
tools/denial-builder release v0.2.0
```

It refuses a missing tag, missing release-signing environment secret, or a
fingerprint mismatch. It does not use the builder: the hosted release
workflow promotes the retained exact-commit `main` payload, then signs and
publishes it without compilation.

The lower-level lifecycle commands act on the fallback host:

```sh
tools/denial-builder arm
tools/denial-builder status
tools/denial-builder logs
tools/denial-builder cancel
```

`cancel` is the recovery path for an armed runner that has not completed its
one job. It stops the listener, erases the local instance, resets the unit
state, and deletes Denial runner registrations from this repository.

The arm helper requires the fresh listener to establish an authenticated
GitHub broker session before it returns. The controller then prefers GitHub's
REST status to report that exact registration online. GitHub has a documented
[false-offline runner status bug][runner-false-offline], so after the normal
status wait it may continue only when all three local checks agree: the exact
fresh registration still exists, the broker session was established, and the
confined service remains active. A 250-minute controller timeout covers the
four-hour workflow limit while preventing a dispatched workflow from waiting
indefinitely if the status inconsistency masks a real scheduling failure.

From a clean checkout, the qualification workflow executes:

```sh
tools/denial-release source-audit
tools/denial-release doctor --ci
```

It checks the exact source revision, committed manifests and hashes, host
capacity, required tools, architecture, event, ref, and GitHub runner context,
then builds or verifies the locked Flutter Engine cache. It does not sign,
attest, or publish a package.

## Recurring release gate

Run `tools/denial-builder qualify` after any material builder or workflow
change. Run `tools/denial-builder validate-dev` for an explicit candidate
build, or `tools/denial-builder validate` for an explicit `main` production
candidate build. Both run on a fresh runner. A failed
production candidate is repaired and proven on `dev` before another merge.

Neither command authorizes publication. `tools/denial-builder release` still
requires a clean signed version tag contained in `main` and the protected
signing environment, but it consumes only the retained successful `main`
candidate and never invokes the builder. Stage 2 and Stage 3 harden that same
release channel later; they are not prerequisites for the explicitly limited
alpha.

[runner-false-offline]: https://github.com/actions/runner/issues/3892
