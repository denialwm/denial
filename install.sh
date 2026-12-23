#!/bin/sh

set -eu

SIGNING_KEY='AE4108FA5E91E26BE0EE331E0F5B3AD16E023091'
PUBLIC_KEY_URL='https://packages.denialwm.org/denial-repo-key.asc'
if [ -n "${DENIAL_SETUP_PUBLIC_KEY_URL:-}" ]; then
  PUBLIC_KEY_URL="$DENIAL_SETUP_PUBLIC_KEY_URL"
fi
OS_RELEASE="${DENIAL_SETUP_OS_RELEASE:-/etc/os-release}"
PACMAN_CONFIG="${DENIAL_SETUP_PACMAN_CONFIG:-/etc/pacman.conf}"
APT_KEYRING="${DENIAL_SETUP_APT_KEYRING:-/etc/apt/keyrings/denial.asc}"
APT_SOURCES="${DENIAL_SETUP_APT_SOURCES:-/etc/apt/sources.list.d/denial.sources}"
RPM_KEY="${DENIAL_SETUP_RPM_KEY:-/etc/pki/rpm-gpg/RPM-GPG-KEY-denial}"
DNF_REPOSITORY="${DENIAL_SETUP_DNF_REPOSITORY:-/etc/yum.repos.d/denial.repo}"
# Pacman expands this architecture variable when reading pacman.conf.
# shellcheck disable=SC2016
PACMAN_SERVER='https://packages.denialwm.org/arch/$arch'
APT_SERVER='https://packages.denialwm.org/apt'
# DNF expands these variables when reading the repository configuration.
# shellcheck disable=SC2016
DNF_SERVER='https://packages.denialwm.org/rpm/fedora/$releasever/$basearch'
# The repositories' first home. A configuration this script wrote for it is
# moved to the addresses above.
# shellcheck disable=SC2016
PAGES_PACMAN_SERVER='https://denialwm.github.io/denial/$arch'
PAGES_APT_SERVER='https://denialwm.github.io/denial/apt'
# shellcheck disable=SC2016
PAGES_DNF_SERVER='https://denialwm.github.io/denial/rpm/fedora/$releasever/$basearch'

fail() {
  printf '\nError: %s\n' "$1" >&2
  exit 1
}

require_command() {
  if ! command -v "$1" >/dev/null 2>&1; then
    if [ "$1" = curl ]; then
      fail 'curl is not available.'
    fi
    fail "Required command not found: $1"
  fi
}

# Standard input contains this script when invoked through curl, so prompts
# must use the controlling terminal.
confirm() {
  printf '%s [y/N] ' "$1" > /dev/tty

  if ! IFS= read -r answer < /dev/tty; then
    return 1
  fi

  case "$answer" in
    [yY] | [yY][eE][sS]) return 0 ;;
    *) return 1 ;;
  esac
}

os_release_value() {
  key="$1"
  awk -F= -v wanted="$key" '
    $1 == wanted {
      value = substr($0, index($0, "=") + 1)
      if (value ~ /^".*"$/ || value ~ /^\047.*\047$/) {
        value = substr(value, 2, length(value) - 2)
      }
      print value
      exit
    }
  ' "$OS_RELEASE"
}

# Report whether Pacman has no Denial section, the exact supported section,
# the section this script wrote for GitHub Pages, or a conflicting section
# which must be reviewed instead of silently modified.
pacman_repository_state() {
  awk -v expected_server="$PACMAN_SERVER" -v pages_server="$PAGES_PACMAN_SERVER" '
    function trim(value) {
      sub(/^[[:space:]]+/, "", value)
      sub(/[[:space:]]+$/, "", value)
      return value
    }

    {
      line = $0
      sub(/[[:space:]]*[#;].*$/, "", line)
      line = trim(line)
      if (line == "") {
        next
      }

      if (line ~ /^\[[^]]+\]$/) {
        in_denial = line == "[denial]"
        if (in_denial) {
          sections++
        }
        next
      }

      if (!in_denial) {
        next
      }

      separator = index(line, "=")
      if (separator == 0) {
        malformed++
        next
      }
      key = trim(substr(line, 1, separator - 1))
      value = trim(substr(line, separator + 1))

      if (key == "SigLevel") {
        signature_lines++
        if (value == "Required TrustedOnly") {
          valid_signature_lines++
        }
      } else if (key == "Server") {
        server_lines++
        if (value == expected_server) {
          valid_server_lines++
        } else if (value == pages_server) {
          pages_server_lines++
        }
      }
    }

    END {
      supported = sections == 1 && malformed == 0 && signature_lines == 1 &&
                  valid_signature_lines == 1 && server_lines == 1
      if (sections == 0) {
        print "absent"
      } else if (supported && valid_server_lines == 1) {
        print "valid"
      } else if (supported && pages_server_lines == 1) {
        print "pages"
      } else {
        print "invalid"
      }
    }
  ' "$PACMAN_CONFIG"
}

# Print pacman.conf with the Denial section's Pages server replaced.
pacman_moved_config() {
  awk -v expected_server="$PACMAN_SERVER" -v pages_server="$PAGES_PACMAN_SERVER" '
    {
      line = $0
      sub(/[[:space:]]*[#;].*$/, "", line)
      gsub(/^[[:space:]]+|[[:space:]]+$/, "", line)
      if (line ~ /^\[[^]]+\]$/) {
        in_denial = line == "[denial]"
      } else if (in_denial && line ~ /^Server[[:space:]]*=/) {
        value = line
        sub(/^Server[[:space:]]*=[[:space:]]*/, "", value)
        if (value == pages_server) {
          print "Server = " expected_server
          next
        }
      }
      print
    }
  ' "$PACMAN_CONFIG"
}

exact_file_state() {
  destination="$1"
  expected="$2"

  if [ ! -e "$destination" ]; then
    printf '%s\n' absent
  elif [ -f "$destination" ] && [ ! -L "$destination" ] \
      && cmp -s -- "$destination" "$expected"; then
    printf '%s\n' valid
  else
    printf '%s\n' invalid
  fi
}

apt_config() {
  printf 'Types: deb\n'
  printf 'URIs: %s\n' "$1"
  printf 'Suites: %s\n' "$2"
  printf 'Components: main\n'
  printf 'Architectures: %s\n' "$apt_architecture"
  printf 'Signed-By: %s\n' "$APT_KEYRING"
}

dnf_config() {
  printf '[denial]\n'
  printf 'name=Denial public beta\n'
  printf 'baseurl=%s\n' "$1"
  printf 'enabled=1\n'
  printf 'gpgcheck=1\n'
  printf 'repo_gpgcheck=1\n'
  printf 'gpgkey=file://%s\n' "$RPM_KEY"
  printf 'skip_if_unavailable=0\n'
}

case "$(uname -m)" in
  x86_64) apt_architecture='amd64' ;;
  aarch64) apt_architecture='arm64' ;;
  *) fail 'Denial packages are available for x86-64 and AArch64 only.' ;;
esac
if [ ! -r "$OS_RELEASE" ]; then
  fail "Cannot read $OS_RELEASE."
fi

for command_name in awk cat cmp curl dirname gpg install mktemp rm sudo uname; do
  require_command "$command_name"
done

os_id="$(os_release_value ID)"
os_version="$(os_release_value VERSION_ID)"
os_codename="$(os_release_value VERSION_CODENAME)"
mode=''
suite=''
install_command=''
compatibility_note=''
former_suite=''
case "$os_id:$os_version:$os_codename" in
  arch:* | archarm:* | cachyos:* | endeavouros:* | manjaro:*)
    mode='pacman'
    install_command='sudo pacman -Syu denial'
    ;;
  debian:13:* | debian:*:trixie)
    mode='apt'
    suite='trixie'
    install_command='sudo apt update && sudo apt install denial'
    ;;
  debian:*:forky)
    mode='apt'
    suite='trixie'
    install_command='sudo apt update && sudo apt install denial'
    compatibility_note='Debian Forky/Sid uses the Debian 13 package repository on a best-effort basis.'
    ;;
  ubuntu:24.04:* | ubuntu:*:noble)
    mode='apt'
    suite='noble'
    install_command='sudo apt update && sudo apt install denial'
    ;;
  ubuntu:26.04:* | ubuntu:*:resolute)
    mode='apt'
    suite='noble'
    # Before this script knew 26.04, it set it up as a Debian derivative.
    former_suite='trixie'
    install_command='sudo apt update && sudo apt install denial'
    ;;
  fedora:44:* | fedora:45:*)
    mode='dnf'
    install_command='sudo dnf install denial'
    ;;
esac

# A derivative names its base in ID_LIKE. Ubuntu derivatives list debian too,
# so ubuntu is checked first; the packages need the base's glibc or newer.
if [ -z "$mode" ]; then
  os_like=" $(os_release_value ID_LIKE) "
  case "$os_like" in
    *" arch "*)
      mode='pacman'
      install_command='sudo pacman -Syu denial'
      compatibility_note="$os_id is used as an Arch derivative on a best-effort basis."
      ;;
    *" ubuntu "*)
      mode='apt'
      suite='noble'
      install_command='sudo apt update && sudo apt install denial'
      compatibility_note="$os_id uses the Ubuntu 24.04 package repository on a best-effort basis."
      ;;
    *" debian "*)
      mode='apt'
      suite='trixie'
      install_command='sudo apt update && sudo apt install denial'
      compatibility_note="$os_id uses the Debian 13 package repository on a best-effort basis."
      ;;
    *)
      fail "Unsupported distribution: ${os_id:-unknown} ${os_version:-unknown} (${os_codename:-no-codename}). Supported: Arch, Debian 13, Ubuntu 24.04 and 26.04, Fedora 44 and 45, and derivatives of Arch, Debian and Ubuntu."
      ;;
  esac
fi

case "$mode" in
  pacman)
    [ -r "$PACMAN_CONFIG" ] || fail "Cannot read $PACMAN_CONFIG."
    for command_name in pacman pacman-key tee; do
      require_command "$command_name"
    done
    ;;
  apt)
    require_command apt
    ;;
  dnf)
    for command_name in dnf rpmkeys; do
      require_command "$command_name"
    done
    ;;
esac

if ! (: </dev/tty) 2>/dev/null || ! (: >/dev/tty) 2>/dev/null; then
  fail 'Run this installer from an interactive terminal.'
fi

work_tmp="$(mktemp -d)"
cleanup() {
  if [ -n "${work_tmp:-}" ] && [ -d "$work_tmp" ]; then
    rm -rf -- "$work_tmp"
  fi
}
trap cleanup 0
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

expected_config="$work_tmp/repository.conf"
pages_config="$work_tmp/pages-repository.conf"
case "$mode" in
  pacman)
    {
      printf '[denial]\n'
      printf 'SigLevel = Required TrustedOnly\n'
      printf 'Server = %s\n' "$PACMAN_SERVER"
    } >"$expected_config"
    repository_state="$(pacman_repository_state)"
    configuration_name="[denial] entry in $PACMAN_CONFIG"
    ;;
  apt)
    apt_config "$APT_SERVER" "$suite" >"$expected_config"
    apt_config "$PAGES_APT_SERVER" "$suite" >"$pages_config"
    repository_state="$(exact_file_state "$APT_SOURCES" "$expected_config")"
    configuration_name="$APT_SOURCES"
    ;;
  dnf)
    dnf_config "$DNF_SERVER" >"$expected_config"
    dnf_config "$PAGES_DNF_SERVER" >"$pages_config"
    repository_state="$(exact_file_state "$DNF_REPOSITORY" "$expected_config")"
    configuration_name="$DNF_REPOSITORY"
    ;;
esac
if [ "$repository_state" = invalid ] && [ "$mode" != pacman ] \
    && [ "$(exact_file_state "$configuration_name" "$pages_config")" = valid ]; then
  repository_state='pages'
fi
if [ "$repository_state" = invalid ] && [ -n "$former_suite" ]; then
  apt_config "$APT_SERVER" "$former_suite" >"$work_tmp/former-suite.conf"
  if [ "$(exact_file_state "$APT_SOURCES" "$work_tmp/former-suite.conf")" = valid ]; then
    repository_state='former-suite'
  fi
fi

case "$repository_state" in
  absent | valid | pages | former-suite) ;;
  *)
    fail "The existing Denial repository configuration at $configuration_name is not the exact supported configuration. Review it manually before continuing."
    ;;
esac

printf '\nDenial repository setup\n'
printf '=======================\n\n'
if [ -n "$compatibility_note" ]; then
  printf 'Compatibility note: %s\n\n' "$compatibility_note"
fi
printf 'This setup will:\n'
printf '  1. Download the Denial public key and require this full fingerprint:\n'
printf '     %s\n' "$SIGNING_KEY"
if [ "$repository_state" = valid ]; then
  printf '  2. Keep the verified repository configuration at %s.\n' \
    "$configuration_name"
elif [ "$repository_state" = pages ]; then
  printf '  2. Move the repository at %s to packages.denialwm.org.\n' \
    "$configuration_name"
elif [ "$repository_state" = former-suite ]; then
  printf '  2. Switch the repository at %s from suite %s to %s.\n' \
    "$configuration_name" "$former_suite" "$suite"
else
  printf '  2. Add the signed repository configuration at %s.\n' \
    "$configuration_name"
fi
printf '\nNo packages will be installed. After setup, run this yourself:\n'
printf '\n  %s\n' "$install_command"
printf '\nThe script uses sudo only to trust the verified key and configure the repository.\n\n'

if ! confirm 'Continue?'; then
  printf '\nCancelled. No system changes were made.\n'
  exit 0
fi

printf '\nChecking administrator access...\n'
if ! sudo -v; then
  fail 'Administrator access is required to configure the package manager.'
fi

key_file="$work_tmp/denial-repo-key.asc"
printf '\n1/2  Downloading and verifying the Denial signing key...\n'
if ! curl \
  --proto '=https' \
  --tlsv1.2 \
  --fail \
  --silent \
  --show-error \
  --location \
  --output "$key_file" \
  "$PUBLIC_KEY_URL"; then
  fail "Could not download the Denial public key from $PUBLIC_KEY_URL."
fi

downloaded_fingerprint="$(
  gpg \
    --batch \
    --show-keys \
    --with-colons \
    --fingerprint \
    "$key_file" \
    | awk -F: '
        $1 == "pub" {
          public_keys++
        }
        $1 == "fpr" && fingerprint == "" {
          fingerprint = toupper($10)
        }
        END {
          if (public_keys != 1 || fingerprint == "") {
            exit 1
          }
          print fingerprint
        }
      '
)" || fail 'The downloaded key is not a single valid OpenPGP public key.'

if [ "$downloaded_fingerprint" != "$SIGNING_KEY" ]; then
  fail "The downloaded key fingerprint is $downloaded_fingerprint, expected $SIGNING_KEY."
fi

case "$mode" in
  pacman)
    sudo pacman-key --add "$key_file" \
      || fail 'The verified signing key could not be added to Pacman.'
    sudo pacman-key --lsign-key "$SIGNING_KEY" \
      || fail 'The verified signing key could not be locally trusted.'
    if [ "$repository_state" = valid ]; then
      printf '\n2/2  The signed Denial repository is already configured.\n'
    elif [ "$repository_state" = pages ]; then
      printf '\n2/2  Moving the Denial repository in %s...\n' "$PACMAN_CONFIG"
      pacman_moved_config >"$work_tmp/pacman.conf"
      sudo tee "$PACMAN_CONFIG" <"$work_tmp/pacman.conf" >/dev/null
    else
      printf '\n2/2  Adding the signed Denial repository to %s...\n' \
        "$PACMAN_CONFIG"
      {
        printf '\n'
        cat "$expected_config"
      } | sudo tee -a "$PACMAN_CONFIG" >/dev/null
    fi
    ;;
  apt)
    sudo install -d -m 0755 "$(dirname -- "$APT_KEYRING")" \
      "$(dirname -- "$APT_SOURCES")"
    sudo install -m 0644 "$key_file" "$APT_KEYRING"
    if [ "$repository_state" = valid ]; then
      printf '\n2/2  The signed Denial repository is already configured.\n'
    else
      printf '\n2/2  Writing the signed Denial repository to %s...\n' \
        "$APT_SOURCES"
      sudo install -m 0644 "$expected_config" "$APT_SOURCES"
    fi
    ;;
  dnf)
    sudo install -d -m 0755 "$(dirname -- "$RPM_KEY")" \
      "$(dirname -- "$DNF_REPOSITORY")"
    sudo install -m 0644 "$key_file" "$RPM_KEY"
    sudo rpmkeys --import "$RPM_KEY" \
      || fail 'The verified signing key could not be imported into RPM.'
    if [ "$repository_state" = valid ]; then
      printf '\n2/2  The signed Denial repository is already configured.\n'
    else
      printf '\n2/2  Writing the signed Denial repository to %s...\n' \
        "$DNF_REPOSITORY"
      sudo install -m 0644 "$expected_config" "$DNF_REPOSITORY"
    fi
    ;;
esac

printf '\nDenial repository setup is complete. No packages were installed.\n'
printf '\nInstall Denial when ready:\n'
printf '\n  %s\n\n' "$install_command"
printf 'The package manager will install denial-flutter-engine as a required dependency.\n\n'
