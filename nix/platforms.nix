# The systems the flake builds for: what Flutter and Dart call each one, and
# where its dynamic loader is outside NixOS.
{
  aarch64-linux = {
    flutter = "linux-arm64";
    loader = "/lib/ld-linux-aarch64.so.1";
  };
  x86_64-linux = {
    flutter = "linux-x64";
    loader = "/lib64/ld-linux-x86-64.so.2";
  };
}
