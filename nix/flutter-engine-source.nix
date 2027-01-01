# Source builder shared by the pinned cache producer and host-source fallback.
{
  lib,
  pkgs,
  stdenv,
  fetchurl,
  flutterNixpkgs ? pkgs.path,
  maintenanceOnly ? false,
}:
let
  sourceLock = lib.importJSON ../prebuilt/flutter-engine/SOURCE_LOCK.json;
  nixLock = lib.importJSON ./flutter-engine-lock.json;
  sourceLockHash = builtins.hashFile "sha256" ../prebuilt/flutter-engine/SOURCE_LOCK.json;
  flutterVersion = "3.50.3";
  flutterRevision = sourceLock.flutter.revision;
  engineVersion = lib.removeSuffix "\n" (
    builtins.readFile ../prebuilt/flutter-engine/linux-x64-release/ENGINE_REVISION
  );
  dartVersion = nixLock.dart.version;
  flutterNix = flutterNixpkgs + "/pkgs/development/compilers/flutter";
  platform =
    (import ./platforms.nix).${stdenv.hostPlatform.system}
      or (throw "Denial Flutter does not support ${stdenv.hostPlatform.system}");

  dart = pkgs.dart-bin.overrideAttrs (_: {
    version = dartVersion;
    src = fetchurl {
      url = "https://storage.googleapis.com/dart-archive/channels/stable/release/${dartVersion}/sdk/dartsdk-${platform.flutter}-release.zip";
      hash = nixLock.dart.hashes.${stdenv.hostPlatform.system};
    };
  });

  # The builder's Nix daemon exposes this directory to the sandbox
  # (packaging/arch/runner/install-host), so an engine commit recompiles only
  # what it changed. Without it the wrapper compiles directly; the output is
  # the same either way.
  ccacheDir = "/var/cache/denial-nix-ccache";
  # GN calls this before every clang compile. Ninja runs below the output
  # path, which changes with every engine commit; debug info records "."
  # instead, so objects do not depend on it and the linked build-ids match
  # with or without the cache.
  engineCcache = pkgs.writeShellScriptBin "ccache" ''
    if [[ -w ${ccacheDir} ]]; then
      exec ${lib.getExe pkgs.ccache} "$@" -ffile-compilation-dir=.
    fi
    exec "$@" -ffile-compilation-dir=.
  '';
  engineCcacheSetup = ''
    export CCACHE_DIR=${ccacheDir} CCACHE_UMASK=007
    export CCACHE_NOHASHDIR=1
    export CCACHE_SLOPPINESS=include_file_ctime,include_file_mtime
    # The compiler is the wrapped clang plus the flags Nix passes through
    # the environment, less -frandom-seed: it carries the output path, and
    # clang ignores it.
    export CCACHE_COMPILERCHECK="string:$(
      {
        readlink -f src/buildtools/*/clang/bin/clang++
        env | grep -E '^NIX_(CFLAGS_COMPILE|CXXSTDLIB_COMPILE|HARDENING_ENABLE|CC)' \
          | sed -E 's/ ?-frandom-seed=[^ ]*//g' | sort
      } | sha256sum | cut -d ' ' -f 1
    )"
    export CCACHE_STATSLOG=$TMPDIR/ccache-stats
  '';

  engineTools = pkgs.callPackage (flutterNix + "/engine/tools.nix") {
    inherit (stdenv) hostPlatform buildPlatform;
    depot_toolsCommit = sourceLock.depot_tools.revision;
    depot_toolsHash = nixLock.depot_tools.hash;
  };

  # The sources differ by the system that compiles them, but any system can
  # fetch them all: the lock's hashes for every system come from one host.
  engineSourceUrl = "${sourceLock.flutter.repository}@${flutterRevision}";
  engineSourceHashes = lib.mapAttrs (system: hash: {
    ${system} = hash;
  }) nixLock.engine.source_hashes;
  engineSources = lib.mapAttrs (
    system: _:
    let
      platforms = lib.genAttrs [ "buildPlatform" "hostPlatform" "targetPlatform" ] (
        _: lib.systems.elaborate system
      );
    in
    pkgs.callPackage (flutterNix + "/engine/source.nix") (
      platforms
      // {
        inherit flutterVersion;
        version = engineVersion;
        hashes = engineSourceHashes;
        url = engineSourceUrl;
        tools = pkgs.callPackage (flutterNix + "/engine/tools.nix") {
          inherit (platforms) buildPlatform hostPlatform;
          depot_toolsCommit = sourceLock.depot_tools.revision;
          depot_toolsHash = nixLock.depot_tools.hash;
        };
      }
    )
  ) engineSourceHashes;

  enginePackageCallPackage =
    path: args:
    pkgs.callPackage path (
      args
      // lib.optionalAttrs (toString path == flutterNix + "/engine/source.nix") {
        tools = engineTools;
      }
    );
  engineCallPackage =
    path: args:
    let
      isEnginePackage = toString path == flutterNix + "/engine/package.nix";
      package = pkgs.callPackage path (
        args
        // {
          inherit dart;
        }
        // lib.optionalAttrs isEnginePackage {
          tools = engineTools;
          callPackage = enginePackageCallPackage;
        }
      );
    in
    if isEnginePackage then
      package.overrideAttrs (oldAttrs: {
        # Retain the actual configuration for the raw artifact's manifest.
        preInstall = (oldAttrs.preInstall or "") + ''
          cp $out/out/host_release/args.gn $out/denial-args.gn
        '';
        # Flutter 3.50's clang roll links libunwind by name beside its own
        # libc++. nixpkgs puts its own clang in buildtools, whose runtime is
        # libgcc, and clang refuses libgcc with libunwind (#456); libgcc's
        # unwinder serves the engine, as it did before 3.50.
        preConfigure = (oldAttrs.preConfigure or "") + ''
          substituteInPlace src/build/config/compiler/BUILD.gn \
            --replace-fail '"--unwindlib=libunwind"' '"--unwindlib=libgcc"'
          # Dart 3.14 snapshots programs whose main file is generated (dart2js),
          # and names it to its kernel compiler as a path under the source root.
          # nixpkgs builds into $out, outside that root, so the compiler
          # searches the whole filesystem after it (#490).
          for snapshot in aot_snapshot application_snapshot; do
            substituteInPlace src/flutter/third_party/dart/utils/$snapshot.gni \
              --replace-fail '"--filesystem-root=" + rebase_path("//", root_build_dir),' \
                '"--filesystem-root=" + rebase_path("//", root_build_dir), "--filesystem-root=/",'
          done
        '';
        nativeBuildInputs = (oldAttrs.nativeBuildInputs or [ ]) ++ [ engineCcache ];
        preBuild = (oldAttrs.preBuild or "") + engineCcacheSetup;
        postBuild = ''
          if [[ -s $CCACHE_STATSLOG ]]; then
            ${lib.getExe pkgs.ccache} --show-log-stats
          fi
        ''
        + (oldAttrs.postBuild or "");
        configureFlags = (oldAttrs.configureFlags or [ ]) ++ [
          "--ccache"
          "--slimpeller"
          "--gn-args=shell_enable_vulkan=false"
          "--gn-args=test_enable_vulkan=false"
          "--gn-args=skia_use_vulkan=false"
        ];
      })
    else
      package;
  flutterCallPackage =
    path: args:
    pkgs.callPackage path (
      args
      // lib.optionalAttrs (toString path == flutterNix + "/engine/default.nix") {
        # Nixpkgs passes the requested Dart version into engine/default.nix but
        # does not forward the matching bootstrap SDK to engine/package.nix.
        callPackage = engineCallPackage;
      }
    );
  rawEngine = flutterCallPackage (flutterNix + "/engine/default.nix") {
    dartSdkVersion = dart.version;
    inherit flutterVersion;
    swiftshaderRev = nixLock.swiftshader.revision;
    swiftshaderHash = nixLock.swiftshader.hash;
    version = engineVersion;
    hashes = engineSourceHashes;
    url = engineSourceUrl;
    patches = [ ];
    runtimeModes = [
      "release"
      "release"
    ];
  };
in
assert lib.assertMsg (
  maintenanceOnly
  || (
    nixLock.schema_version == 1
    && nixLock.source_lock_sha256 == sourceLockHash
    && nixLock.flutter.revision == flutterRevision
    && nixLock.skia.revision == sourceLock.skia.revision
    && nixLock.depot_tools.revision == sourceLock.depot_tools.revision
    && nixLock.engine.revision == engineVersion
  )
) "Engine source locks differ; run tools/denial-nix refresh-engine-lock";
rawEngine.overrideAttrs (oldAttrs: {
  runtimeModes = [ "release" ];
  altRuntimeMode = "release";
  installPhase = ''
    runHook preInstall
    mkdir --parents $out/out
    ln --symbolic ${rawEngine.release}/out/${rawEngine.release.outName} \
      $out/out/${rawEngine.release.outName}
    runHook postInstall
  '';
  passthru = oldAttrs.passthru // {
    sourceLockSha256 = sourceLockHash;
    depotToolsSource = engineTools.depot_tools;
    inherit engineSources;
    nativeLibc = stdenv.cc.libc;
    buildStrategy = "host-source";
  };
})
