#!/usr/bin/env bash

# Fedora releases the DNF repositories serve. Every release gets the same RPMs:
# the payload is built for glibc 2.39 and depends on stable SONAMEs. Only the
# first release's repository holds the packages; each later one is signed
# metadata that points at them. install.sh runs alone and names the releases
# itself; tools/test-denial-repository-setup checks that it accepts each one.
# shellcheck disable=SC2034
readonly DENIAL_FEDORA_RELEASES=(44 45)
readonly DENIAL_FEDORA_PACKAGES_RELEASE="${DENIAL_FEDORA_RELEASES[0]}"
