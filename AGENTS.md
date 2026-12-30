# Working on Denial

Denial is a Flutter-native Wayland compositor. [README.md](README.md) and
[docs/architecture.md](docs/architecture.md) explain it;
[docs/BUILDING.md](docs/BUILDING.md) is the build reference. For plugin work
read [docs/PLUGIN_DEVELOPMENT.md](docs/PLUGIN_DEVELOPMENT.md), and
[docs/PLUGIN_SYSTEM.md](docs/PLUGIN_SYSTEM.md) before changing the plugin
system; it is a design contract, not authorization to implement or deploy it.

## Repository workflow

- Development lands on `dev`. Push directly (`git push origin dev`): do not
  manually run `tools/denial-builder arm`. When build inputs changed,
  `.github/workflows/branch-validation.yml` automatically starts, resizes,
  arms, and stops the ephemeral GCP builder VM (`denial-builder` in project
  `denialos`, zone `us-central1-a`) via Workload Identity Federation to build,
  package and verify that exact commit (Arch packages, fast Rust profile, about
  seven minutes; a push that changes no build input reuses the last validation
  and never boots the VM). Fix pipeline failures on `dev`, never on `main`, and
  promote the green commit through a merge-commit pull request whose tree is
  exactly the validated `dev` tree; never squash or alter it. The merge builds
  nothing.
- Every aarch64 build links against an Arch Linux ARM root that pacman keeps
  at the live repositories: `tools/alarm-sysroot update ROOT` installs
  `packaging/aarch64-sysroot.packages` with their dependencies and upgrades
  it (seconds when nothing changed). On the GCP builder VM, the root boot
  service (`denial-gcp-boot-arm.service`) updates
  `/srv/denial-builder/sysroot/aarch64` (read-only for the runner) before
  arming the one-shot runner; the workstation's `tools/build`, Phonewave's
  `image/pack` and Droidloom's `runner start` run it on theirs first. A
  failed update stops the build. A library the builds need goes into the list,
  never by hand into a root.
- Before a release, `tools/denial-builder validate` builds main's own
  production-mode, version-neutral candidate; never promote a `dev` binary as
  a release. Choose and sign `vMAJOR.MINOR.PATCH` only once that `main`
  candidate is green. The tag workflow promotes the
  retained `main` payloads without compiling again, and the tag is the only
  source of package and runtime versions: Cargo and Dart versions are source
  metadata, Flutter generation identifiers compatibility metadata.
- Run every `gh`, `tools/denial-builder`, `tools/denial-pc`,
  `tools/denial-plugins` and networked Git command (auth checks, fetch, pull,
  push, remote inspection) outside the sandbox; credential or network failures
  inside it prove nothing. PID and `/proc/PID/maps` checks run outside too: the
  sandbox can hide the running compositor.
- When the user asks for a commit and push, include all local changes unless
  they say otherwise.
- Settings and Welcome are not in this repository. They are one GPUI program
  in denial-apps (`apps/settings`), which `tools/denial-settings` builds from
  the denial-apps and gpui commits `settings/SOURCE_LOCK.json` names
  and every package installs. A Settings change lands in denial-apps and
  reaches Denial when the lock and the matching `flake.nix` inputs move to
  its pushed commit: `settings/README.md` has the steps.
- Copying the checkout, uncommitted work included, to `.18` and `.188` is not
  exfiltration. Run Nix lock refreshes and checks on the workstation (its Nix
  store is on `/mnt/exty`) or on `.18`.
- Commits in the Flutter fork and in temporary repositories use
  `Doctor Logix <doctor.logix@gmail.com>`, set locally; never rely on the
  global Git config.
- Agent shells are zsh: quote globs and never rely on word splitting.
- On a non-dedicated machine leave four logical CPUs free while compiling
  (`nproc - 4`): the user's own work and Synthia need them.

## Sessions, hosts and devices

The workstation's graphical session belongs to the user. Never log out, stop
its user-session targets or compositor, or reboot or power off the workstation
unless the user asks for that exact action. When a test needs a fresh local
session, say so and wait until the user has logged out to SDDM, logged back in
and confirmed it.

The lab hosts `192.168.1.18`, `.183` and `.188` and the user's phones and
tablets are agent-managed: restart their compositor or login session and
reboot them when the work needs it, announcing it, without asking. After
deploying a compositor or Flutter bundle to one, restart its Denial session and
confirm a new `deniald` is running.

- A Denial, engine or shell update is activated by restarting the Denial
  service or session, then verifying the new process, mapped engine, artifact
  hashes and service health. Reboot only when the change needs it or a restart
  cannot complete, and first confirm nothing pending changes what the device
  boots.
- Never flash an `_a` partition or switch the active slot. Flashing a kernel
  or boot image to `_b` needs no go-ahead; announce it. The device's
  Phonewave README names the `_b` partitions and the checks.
- On the greetd hosts `.183` and `.188`, restart `greetd.service` directly,
  without ending the login session first or waiting for Denial to return:
  greetd runs `initial_session` once per daemon start, otherwise its greeter.
- `.183` (AMD Raven laptop, Wi-Fi: SSH answers a minute or two after boot)
  has amdgpu GPU hangs that its reset cannot recover: a machine issue, not
  Denial. `gpu-hang-recover.service` saves the devcoredump and the named
  process to `/var/log/amdgpu/` and reboots it through SysRq; GFXOFF is off on
  its kernel command line (`amdgpu.ppfeaturemask=0xfff73fff`).
- The lab Limine entries hash the staged kernel and initramfs with
  BLAKE2b-512, not SHA-512, which has the same 128-hex shape but stops Limine
  with `hash for URI does not match!`. Generate each suffix with
  `b2sum -l 512 FILE` and recompute both against `limine.conf` right before
  rebooting.
- The Moto Edge 70 (`ssh roadstr`) restarted Denial without hanging when its
  screen was already off (user, 2026-09-08); not yet confirmed repeatedly.

## Activating plugin and shell updates

- `tools/denial-pc refresh` reloads an active composition's existing bundle and
  does not apply checkout edits. To apply them, run
  `tools/denial-plugins apply`: it compiles the checkout as it is on disk and
  switches the shell, keeping the selection. No session restart is needed.
  `tools/denial-plugins status` says what runs, why, and what to run next.
  Build the manager once with `tools/denial-pc plugin-manager`, and again only
  after changing the manager itself.
- Plugins built from the checkout load across commits, edits and engine
  rebuilds; the engine is proven by starting the shell, never compared first
  (`docs/PLUGIN_MANAGER.md`, section 22). A deniald older than the manager
  asks for one logout and login.
- For a combined compositor and shell update, apply before asking the user to
  log out, when the running deniald allows it. Applying persists the selection
  for the next login.

## Test-device deployment failures: no automatic rollback

On test devices and lab hosts, a candidate that fails to start, verify or work
is a diagnostic result. Don't switch the engine, shell bundle, compositor,
service configuration or selected revision back on your own: report the
failure and ask the Doctor first; a rollback the Doctor directs is fine.
Report separately what is installed, what the selection points to, what is
actually running (or that nothing is) and where the previous versions are. An
installed candidate is not necessarily selected or active, and a failed
activation stays as it is for diagnosis.

This overrides generic rollback advice and does not authorize unrequested
deployments. If an operation threatens
irreversible data loss or device damage, stop it and ask; never wipe a device,
delete backups or skip safety gates to keep a candidate in place.

## Visual validation

Check that a change is correct: the right things show, in the right place and
state, move as the code says, and nothing beside them broke. Taste is the
user's alone: how it looks, how a motion feels, when it is finished. Say what
is correct or wrong, never that it looks good, and hand it over for their eye.

Use the ready command. Never explore, improvise a setup or repeat a picture to
be sure:

| To check | Do | Takes |
|---|---|---|
| Something in the shell: a widget, a state, a motion | Write `dart_shell/test/scratch/NAME_test.dart` (not git; the example is in `dart_shell/test/README.md`), run `tools/denial-pc flutter-test test/scratch/NAME_test.dart` | 4 s; the first run after an engine change compiles it, up to 10 min |
| A native app | `../denial-apps/tools/app-check [--phone] APP [STEP...]`: opens it off screen, taps, scrolls and types | 7 s, and the app's build |
| What a phone shows now | `../phonewave/tools/phone-shot HOST 0.5` | 2 s |
| Notifications on a phone | `../phonewave/tools/phone-notifications HOST` | 5 s |

- Decide what would be wrong before you look, and take one picture that shows
  it: both picture tools join several moments in one small file. Prefer an
  `expect` in the test, or a pixel count, when a number answers it.
- When a command cannot show something, say so and leave it to the user. When
  one is broken or lacks a step, fix the tool, not only this check.
- Notifications may be sent while the work is about notifications. Otherwise
  ask first. Never raise or unmute a volume for one.
- The off-screen commands touch nothing the user sees. Never open an app on
  the workstation's desktop, capture it, or unlock, tap or type on a phone to
  check something: that is the user's.

## Flutter engine

[docs/BUILDING.md](docs/BUILDING.md) describes the engine workflow; these are
its rules.

- During development the engine is built from the Flutter fork as it is on disk,
  uncommitted changes included: `/mnt/exty/denial-flutter-fork-3.44.7` (with
  upstream Skia synced under `engine/src/flutter/third_party/skia`), relocated
  with `DENIAL_FLUTTER_SOURCE_ROOT`. Edit, format and commit engine source only
  there. Never make or use a lock-pinned projection or other copy of the fork on
  a development machine, and never edit the one an isolated builder keeps.
- A local engine request means only the current machine's native RELEASE
  engine (`denial_host_release` here). Reuse a matching engine after checking
  its architecture, release arguments, source provenance and local checksum;
  otherwise build just `libflutter_engine.so` with `/usr/bin/ninja` in the
  cached output (the command is in docs/BUILDING.md), running
  `tools/denial-flutter-engine prepare-graph` first only if the graph is
  missing, and building a missing compiler prerequisite as its own
  host-release target. ARM or cross builds, debug or profile engines, engine
  tests, the shell, Settings, the compositor, packages and the plugin kit each
  need their own request. `tools/denial-pc build`, `bundle` and `refresh`,
  `tools/denial-flutter-engine prepare-app-build` and `prepare-development-sdk`
  build more than the engine; don't use them for an engine-only request. Never
  get past the plugin-kit checker with forged metadata, lock changes or a
  pinned projection.
- A ready engine doesn't make a shell, Settings app or selected bundle
  compatible or active; state the actual next step instead. Preparing an
  engine authorizes no logout, restart, deployment or engine-test arming.
- Never overwrite an engine a running process maps (truncating it can crash
  the live compositor), and never copy an experimental `libflutter_engine.so`
  over the normal bundle. Installing or activating keeps the previous
  versions and rollback backups.
- Never run `flutter test` directly for `dart_shell`. Routine validation is
  `tools/denial-pc compositor-test`, `sdk-test` and `plugin-check`;
  `tools/denial-pc flutter-test PATH` runs one widget test on our own engine
  ("Visual validation"); an engine change makes its next run compile the
  engine's test tool first. Run `tools/denial-pc test` only when asked for.
- Build only the targets a change needs, such as the affected `*_unittests`, in
  `${XDG_CACHE_HOME:-~/.cache}/denial/flutter-engine/build/out/denial_host_release`.
  Engine C++ or shader changes that need visual validation, fixes included, go
  through `tools/denial-pc engine-test-build`, `engine-test-check` and
  `engine-test-arm` for every attempt; that arms the engine for the next
  `Denial (development)` login only, and `engine-test-cancel` disarms it. Only
  `dart:ui`, framework or Denial Dart changes need a new `libapp.so` and the
  full path.
- Format with the fork's
  `engine/src/flutter/buildtools/linux-x64/clang/bin/clang-format`. Keep
  `flutter/third_party/depot_tools` on `PATH` for `vpython3` and fork Git
  commands (without it the hooks make `git switch` exit 1 although it worked),
  but call `/usr/bin/ninja` explicitly.
- `prebuilt/flutter-engine/SOURCE_LOCK.json` is the only source authority for
  CI, releases and the debug-engine tests. Once the user accepts an engine
  change, and before Denial is pushed: commit in the forks, advance the lock to
  their HEADs, run `tools/denial-flutter-engine refresh-metadata` once (never
  repair checksums one mode at a time; `DENIAL_FLUTTER_ENGINE_DEVELOPMENT_MODES=1`
  only when asked), refresh the package manifests with
  `tools/refresh-denial-engine-manifests`, run
  `tools/denial-release source-audit --branch dev`, push the fork commits and
  refresh the Nix locks with `tools/denial-nix refresh-engine-lock`,
  `refresh-pub-locks` and `verify-locks`. Every locked fork commit must exist
  on its remote before Denial is pushed.
- After a lock advance, run `tools/denial-pc bundle`: the `Denial
  (development)` login loads the development bundle's own copy of the
  engine, replaced only when the bundle is built. Then check that
  `dart_shell/build/linux/x64/release/bundle/lib/libflutter_engine.so` has
  the sha256 in
  `prebuilt/flutter-engine/linux-x64-release/libflutter_engine.so.sha256`.
  The running session keeps its engine until the next login.
