# Native releases

Workboard 0.5.0 distributes tar.gz archives for Linux x86-64 and ARM64,
macOS Intel and Apple Silicon, and Debian packages for Linux amd64 and arm64.
Download the matching artifact and SHA256SUMS from the same GitHub release.
Verify its exact digest before extraction or installation.

Use Ubuntu 24.04 (glibc 2.39) or a newer compatible Linux distribution for
the 0.5.0 native archives. Debian package metadata declares the actual loader
and shared-library dependencies. The 0.4.0 service quickstart remains pinned
to its original Linux x86-64 release and prerequisites.

Extract an archive into a private directory and run its
soulsteads-workboard --version and --help. To install a Debian package,
use sudo apt install ./soulsteads-agent-workboard_0.5.0-1_amd64.deb
or the equivalent arm64 filename for your architecture. Copy the complete
archive's notices with its executable. No compiled package starts a service.
Use a separate SQLite database for evaluation. Stop current processes and back
up an existing database before changing versions.

The native release workflow tests the four hosted platforms and both Debian
installs with a synthetic database. Dispatch it on main with the exact tested
main commit SHA to produce the six payloads and SHA256SUMS. Stage that
verified artifact set on the intended GitHub draft before publishing. The
published-event job verifies the tagged commit and asset digests, with read-only
permissions. Native publication is separate from container qualification.

## Build a Debian package from source

Build on Debian 13 or Ubuntu 24.04. Install `build-essential`, `binutils`,
`pkg-config`, `cmake`, `libssl-dev`, `dpkg`, Python 3.11 or newer, and Rust
1.100.0 or newer.

```sh
scripts/build-deb.sh dist/debian
```

The package uses the build host’s library ABI. Prefer a native release asset
when installing rather than building the package yourself.

## Apple Silicon CI smoke test

The regular [CI workflow](../.github/workflows/ci.yml) also checks a native
archive separately from the release workflow. It verifies the checksum,
extracts the binary, and creates and reads a demo project in an isolated
database. This check does not install a service or publish a release.
